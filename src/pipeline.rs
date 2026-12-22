//! Refresh pipeline (T3.4, spec §7/§9): one tick =
//! clock gate → fetch (M1) → model → render (M2) → display mailbox (T3.2)
//! → refresh-log row. Also hosts the `dev` single-shot harness.
//!
//! # One error path (spec §7)
//! Staleness grace always wins while a frame exists this boot:
//! [`staleness_decision`] is the only function that chooses keep-last-frame
//! vs full-screen error. [`FrameChoice::Keep`] + [`Freshness::Stale`] sets
//! the `~` badge; the immediate error template exists only when nothing was
//! ever fetched this boot.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config::Config;
use crate::contracts::eta::{Eta, EtaFormat, Transport};
use crate::contracts::model::{Bilingual, EtaRow, Health, Locale, RenderModel, StatusStrip};
use crate::contracts::panel::{PanelDescriptor, find_panel};
use crate::contracts::schedule::{Bookmark, BookmarkGroup, BookmarkKey, RefreshLog, Schedule};
use crate::display::{ActorConfig, DisplayError, DisplayHandle, RefreshKind, TickContext};
use crate::panel::emu::EmuBackend;
use crate::provider::clock::{Freshness, TimeSource, classify_age, wall_clock_sane};
use crate::provider::processors::ctb::process_ctb;
use crate::provider::processors::gmb::process_gmb;
use crate::provider::processors::kmb::process_kmb;
use crate::provider::processors::mardep::process_mardep;
use crate::provider::processors::mtr_bus::process_mtr_bus;
use crate::provider::processors::mtr_heavy::process_mtr_heavy;
use crate::provider::processors::mtr_lrt::process_mtr_lrt;
use crate::provider::processors::nlb::process_nlb;
use crate::provider::processors::{Direction, EtaQuery, ProcessorError};
use crate::provider::transport::{
    ProviderHealth, ReplayTransport, Transport as HttpTransport, TransportError,
};
use crate::render::templates;
use crate::render::{PanelGeometry, RenderError, Template, render};
use crate::scheduler::{self, ResolvedLayout, SchedulerError};
use crate::storage::{SqliteStorage, Storage, StorageError};

/// Pipeline configuration (renderer side: panel geometry, locale, storage).
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub panel: PanelDescriptor,
    pub rotation: u16,
    pub eta_locale: Locale,
    pub storage_dir: PathBuf,
}

/// Outcome of one tick.
#[derive(Debug, Clone)]
pub enum TickOutcome {
    /// Wall clock unsane (spec §7): no fetch, no render, no log row.
    ClockUnsane,
    Rendered {
        schedule_id: i64,
        template_id: String,
        layout: String,
        frame_hash: Option<u64>,
        is_partial: bool,
        stale: bool,
        error_message: Option<String>,
        refresh_log_id: i64,
    },
}

/// Which frame to show — the single staleness decision (spec §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameChoice {
    Keep,
    Error,
}

/// The one error-immediacy rule: a frame that exists this boot always keeps
/// last values (with `~` badge when stale) until age > 3× cadence; the
/// error template fires immediately only when nothing was ever fetched.
#[must_use]
pub fn staleness_decision(has_frame_this_boot: bool, age_class: Freshness) -> FrameChoice {
    match (has_frame_this_boot, age_class) {
        (true, Freshness::Fresh | Freshness::Stale) => FrameChoice::Keep,
        (false, Freshness::Fresh | Freshness::Stale | Freshness::Expired)
        | (true, Freshness::Expired) => FrameChoice::Error,
    }
}

struct LastGood {
    rows: Vec<EtaRow>,
    fetched_at: Instant,
}

/// Stateful refresh pipeline (one instance per process; per-schedule last
/// good frame + provider health).
pub struct Pipeline {
    config: PipelineConfig,
    last_good: HashMap<i64, LastGood>,
    health: crate::provider::transport::HealthFsm,
}

impl Pipeline {
    #[must_use]
    pub fn new(config: PipelineConfig) -> Self {
        Self {
            config,
            last_good: HashMap::new(),
            health: crate::provider::transport::HealthFsm::default(),
        }
    }

    /// Execute one schedule tick end to end.
    ///
    /// # Errors
    /// Storage, layout, model, render, or display-mailbox failures.
    pub async fn tick(
        &mut self,
        schedule: &Schedule,
        storage: &mut dyn Storage,
        transport: &dyn HttpTransport,
        handle: &DisplayHandle,
        clock: &dyn TimeSource,
    ) -> Result<TickOutcome, PipelineError> {
        let now_wall = clock.system_now();
        if !wall_clock_sane(now_wall) {
            return Ok(TickOutcome::ClockUnsane);
        }
        let mono_now = clock.monotonic_now();
        let bookmarks: Vec<Bookmark> = storage
            .list_bookmarks(schedule.group_id)?
            .into_iter()
            .filter(|b| b.enabled)
            .collect();
        let title = group_title(storage, schedule.group_id)?;

        let fetched = fetch_all(transport, &bookmarks);
        let prepared = self.prepare_model(schedule, &bookmarks, fetched, title, mono_now)?;

        let geometry = PanelGeometry {
            width: self.config.panel.width,
            height: self.config.panel.height,
            rotation: self.config.rotation,
            channels: self.config.panel.channels.clone(),
        };
        let output = render(&prepared.model, &prepared.template, geometry)?;
        let frame_hash = output.frame.content_hash();
        let ctx = TickContext {
            schedule: schedule.clone(),
            model: prepared.model,
            is_partial: schedule.is_partial,
        };
        handle.render_tick(Arc::clone(&output.frame), &ctx).await?;
        let actual_partial = matches!(handle.state().last_refresh_kind, Some(RefreshKind::Partial));
        let log = RefreshLog {
            id: 0,
            schedule_id: Some(schedule.id),
            eta_format: schedule.eta_format,
            layout: prepared.layout.clone(),
            is_partial: actual_partial,
            error_message: prepared.error_message.clone(),
            created_at: None,
        };
        let refresh_log_id = storage.append_refresh_log(&log)?;
        Ok(TickOutcome::Rendered {
            schedule_id: schedule.id,
            template_id: prepared.template_id,
            layout: prepared.layout,
            frame_hash: Some(frame_hash),
            is_partial: actual_partial,
            stale: prepared.stale,
            error_message: prepared.error_message,
            refresh_log_id,
        })
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn prepare_model(
        &mut self,
        schedule: &Schedule,
        bookmarks: &[Bookmark],
        fetched: Result<Vec<EtaRow>, String>,
        title: Option<String>,
        mono_now: Instant,
    ) -> Result<PreparedModel, PipelineError> {
        match fetched {
            Ok(rows) => {
                self.health.record_success();
                self.last_good.insert(
                    schedule.id,
                    LastGood {
                        rows: rows.clone(),
                        fetched_at: mono_now,
                    },
                );
                let resolved = scheduler::resolve_layout(
                    &schedule.layout,
                    &self.config.panel,
                    schedule.eta_format,
                    &self.config.storage_dir,
                )?;
                let status = Some(StatusStrip {
                    stale: false,
                    data_age_secs: Some(0),
                    health: Health::Healthy,
                });
                let model = RenderModel::new(
                    self.config.eta_locale,
                    title,
                    schedule.eta_format,
                    rows,
                    status,
                    resolved.template.max_rows,
                    resolved.template.truncation,
                )?;
                Ok(PreparedModel::from_resolved(resolved, model, None, false))
            }
            Err(message) => {
                self.health.record_failure();
                let health = map_health(self.health.state());
                let has_frame = self.last_good.contains_key(&schedule.id);
                let (freshness, age_secs) = if has_frame {
                    let Some(last) = self.last_good.get(&schedule.id) else {
                        return Err(PipelineError::Invariant("last good frame vanished"));
                    };
                    let age = mono_now.saturating_duration_since(last.fetched_at);
                    let cadence = schedule_cadence(bookmarks);
                    (classify_age(age, cadence), Some(age.as_secs()))
                } else {
                    (Freshness::Fresh, None)
                };
                match staleness_decision(has_frame, freshness) {
                    FrameChoice::Keep => {
                        let Some(last) = self.last_good.get(&schedule.id) else {
                            return Err(PipelineError::Invariant("last good frame vanished"));
                        };
                        let rows = last.rows.clone();
                        let stale = freshness == Freshness::Stale;
                        let resolved = scheduler::resolve_layout(
                            &schedule.layout,
                            &self.config.panel,
                            schedule.eta_format,
                            &self.config.storage_dir,
                        )?;
                        let status = Some(StatusStrip {
                            stale,
                            data_age_secs: age_secs,
                            health,
                        });
                        let model = RenderModel::new(
                            self.config.eta_locale,
                            title,
                            schedule.eta_format,
                            rows,
                            status,
                            resolved.template.max_rows,
                            resolved.template.truncation,
                        )?;
                        Ok(PreparedModel::from_resolved(
                            resolved,
                            model,
                            Some(message),
                            stale,
                        ))
                    }
                    FrameChoice::Error => {
                        let template = templates::error_template();
                        let model = RenderModel::new(
                            self.config.eta_locale,
                            Some(message.clone()),
                            schedule.eta_format,
                            vec![],
                            None,
                            template.max_rows,
                            template.truncation,
                        )?;
                        Ok(PreparedModel {
                            template,
                            template_id: "error".to_owned(),
                            layout: "error".to_owned(),
                            model,
                            error_message: Some(message),
                            stale: false,
                        })
                    }
                }
            }
        }
    }
}

struct PreparedModel {
    template: Template,
    template_id: String,
    layout: String,
    model: RenderModel,
    error_message: Option<String>,
    stale: bool,
}

impl PreparedModel {
    fn from_resolved(
        resolved: ResolvedLayout,
        model: RenderModel,
        error_message: Option<String>,
        stale: bool,
    ) -> Self {
        Self {
            template_id: resolved.template.id.to_owned(),
            layout: resolved.label,
            template: resolved.template,
            model,
            error_message,
            stale,
        }
    }
}

fn map_health(health: ProviderHealth) -> Health {
    match health {
        ProviderHealth::Healthy => Health::Healthy,
        ProviderHealth::Degraded => Health::Degraded,
        ProviderHealth::Down => Health::Down,
    }
}

fn schedule_cadence(bookmarks: &[Bookmark]) -> Duration {
    bookmarks
        .iter()
        .map(|b| b.key.transport.min_fetch_interval())
        .min()
        .unwrap_or_else(|| Duration::from_secs(60))
}

fn group_title(
    storage: &dyn Storage,
    group_id: Option<i64>,
) -> Result<Option<String>, PipelineError> {
    let Some(id) = group_id else {
        return Ok(None);
    };
    Ok(storage
        .list_groups()?
        .into_iter()
        .find(|g| g.id == id)
        .map(|g| g.name))
}

fn fetch_all(transport: &dyn HttpTransport, bookmarks: &[Bookmark]) -> Result<Vec<EtaRow>, String> {
    let mut rows = Vec::new();
    for bookmark in bookmarks {
        let etas = fetch_bookmark(transport, bookmark).map_err(|e| {
            format!(
                "{} {} @ {}: {e}",
                bookmark.key.transport, bookmark.key.route_no, bookmark.key.stop_id
            )
        })?;
        rows.extend(
            etas.iter()
                .map(|eta| eta_to_row(&bookmark.key.route_no, eta)),
        );
    }
    Ok(rows)
}

fn fetch_bookmark(transport: &dyn HttpTransport, bookmark: &Bookmark) -> Result<Vec<Eta>, String> {
    let query = query_from_bookmark(bookmark);
    let url = build_url(query.transport, &query.query);
    let body = transport
        .fetch(&url)
        .map_err(|e| format!("fetch {url}: {e}"))?;
    let payload: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("invalid upstream JSON: {e}"))?;
    dispatch_processor(query.transport, &payload, &query.query).map_err(|e| e.to_string())
}

struct BookmarkQuery {
    transport: Transport,
    query: EtaQuery,
}

fn query_from_bookmark(bookmark: &Bookmark) -> BookmarkQuery {
    let key = &bookmark.key;
    let direction = Direction::parse(&key.direction.to_string()).unwrap_or_default();
    let stop_seq = match key.transport {
        Transport::Kmb | Transport::Gmb => key.stop_id.parse::<u32>().ok(),
        _ => None,
    };
    BookmarkQuery {
        transport: key.transport,
        query: EtaQuery {
            route: key.route_no.clone(),
            stop: key.stop_id.clone(),
            direction,
            service_type: key.service_type.clone(),
            stop_seq,
            circular: false,
        },
    }
}

fn build_url(transport: Transport, query: &EtaQuery) -> String {
    match transport {
        Transport::Kmb => {
            let st = if query.service_type.is_empty() {
                "1"
            } else {
                &query.service_type
            };
            format!(
                "https://data.etabus.gov.hk/v1/transport/kmb/route-eta/{}/{st}",
                query.route
            )
        }
        Transport::Ctb => format!(
            "https://rt.data.gov.hk/v1.1/transport/citybus-nwfb/eta/ctb/{}/{}",
            query.stop, query.route
        ),
        Transport::Nlb => format!(
            "https://rt.data.gov.hk/v2/transport/nlb/stop.php?action=estimatedArrivals&routeId={}&stopId={}&language=en",
            query.route, query.stop
        ),
        Transport::Gmb => {
            let stop_seq = query.stop_seq.map_or(1, |s| s.saturating_add(1));
            format!(
                "https://data.etagmb.gov.hk/eta/route-stop/{}/{}/{}",
                query.route,
                query.direction.gmb_route_seq(),
                stop_seq
            )
        }
        Transport::MtrHeavy => format!(
            "https://rt.data.gov.hk/v1/transport/mtr/getSchedule.php?line={}&sta={}&lang=en",
            query.route, query.stop
        ),
        Transport::MtrLrt => format!(
            "https://rt.data.gov.hk/v1/transport/mtr/lrt/getSchedule?station_id={}",
            query.stop
        ),
        // shortcut: MTR bus upstream is POST with a JSON body; Transport::fetch
        // is GET-only, so live path needs a POST-capable transport.
        Transport::MtrBus => "https://rt.data.gov.hk/v1/transport/mtr/bus/getSchedule".to_owned(),
        Transport::MarDep => {
            "https://crossboundaryferryservices.mardep.gov.hk/api/sd/?arrdep=1&terminal=2"
                .to_owned()
        }
    }
}

fn dispatch_processor(
    transport: Transport,
    payload: &serde_json::Value,
    query: &EtaQuery,
) -> Result<Vec<Eta>, ProcessorError> {
    match transport {
        Transport::Kmb => process_kmb(payload, query),
        Transport::Ctb => process_ctb(payload, query),
        Transport::Nlb => process_nlb(payload, query),
        Transport::Gmb => process_gmb(payload, query),
        Transport::MtrHeavy => process_mtr_heavy(payload, query),
        Transport::MtrLrt => process_mtr_lrt(payload, query),
        Transport::MtrBus => process_mtr_bus(payload, query),
        Transport::MarDep => process_mardep(payload, query),
    }
}

fn eta_to_row(route_label: &str, eta: &Eta) -> EtaRow {
    // shortcut: Eta/Bookmark contracts carry no destination or stop-name
    // strings yet (v1 read them from route caches); render blank destination
    // and no stop label until the M4 route-reference integration.
    EtaRow {
        route_label: route_label.to_owned(),
        destination: Bilingual {
            en: String::new(),
            zh_hant: String::new(),
        },
        transport: eta.transport,
        stop_label: None,
        minutes: eta.minutes,
        clock: eta.clock.clone(),
        extras: eta.extras.as_ref().map(|text| Bilingual {
            en: text.clone(),
            zh_hant: text.clone(),
        }),
        is_scheduled: eta.is_scheduled,
        is_arriving: eta.is_arriving,
        error: eta.error.clone(),
    }
}

/// Build a [`ReplayTransport`] from the recorded provider fixture corpus
/// (`tests/fixtures/providers/<provider>/*.json` + `*.meta.json`), keyed by
/// each fixture's `upstream_url`.
///
/// # Errors
/// [`PipelineError::Io`] / [`PipelineError::DevFile`] for unreadable or
/// malformed fixture metadata.
pub fn replay_transport_from_provider_fixtures(
    dir: &Path,
) -> Result<ReplayTransport, PipelineError> {
    fn visit(
        dir: &Path,
        out: &mut Vec<crate::provider::transport::ReplayEnvelope>,
    ) -> Result<(), PipelineError> {
        let entries = std::fs::read_dir(dir).map_err(|source| PipelineError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| PipelineError::Io {
                path: dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.is_dir() {
                visit(&path, out)?;
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".meta.json") else {
                continue;
            };
            let meta_text = std::fs::read_to_string(&path).map_err(|source| PipelineError::Io {
                path: path.display().to_string(),
                source,
            })?;
            let meta: serde_json::Value = serde_json::from_str(&meta_text)
                .map_err(|e| PipelineError::DevFile(format!("{}: {e}", path.display())))?;
            let url = meta
                .get("upstream_url")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    PipelineError::DevFile(format!("{}: missing upstream_url", path.display()))
                })?
                .to_owned();
            let status = meta
                .get("http_status")
                .and_then(serde_json::Value::as_u64)
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or(200);
            let body_path = path.with_file_name(format!("{stem}.json"));
            let body = std::fs::read(&body_path).map_err(|source| PipelineError::Io {
                path: body_path.display().to_string(),
                source,
            })?;
            out.push(crate::provider::transport::ReplayEnvelope { url, status, body });
        }
        Ok(())
    }
    let mut envelopes = Vec::new();
    visit(dir, &mut envelopes)?;
    Ok(ReplayTransport::from_envelopes(envelopes))
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PipelineError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("render error: {0}")]
    Render(#[from] RenderError),
    #[error("model error: {0}")]
    Model(#[from] crate::contracts::model::ModelError),
    #[error("scheduler/layout error: {0}")]
    Scheduler(#[from] SchedulerError),
    #[error("display error: {0}")]
    Display(#[from] DisplayError),
    #[error("transport/fixture error: {0}")]
    Transport(#[from] TransportError),
    #[error("panel error: {0}")]
    Panel(String),
    #[error("dev schedule file error: {0}")]
    DevFile(String),
    #[error("i/o error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("internal pipeline invariant violated: {0}")]
    Invariant(&'static str),
}

/// One dev-harness tick report for printing.
#[derive(Debug, Clone)]
pub struct DevReport {
    pub schedule_id: i64,
    pub outcome: TickOutcome,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevFile {
    #[serde(default)]
    groups: Vec<DevGroup>,
    #[serde(default)]
    bookmarks: Vec<DevBookmark>,
    schedules: Vec<DevSchedule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevGroup {
    id: i64,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevBookmark {
    id: i64,
    #[serde(default)]
    group_id: Option<i64>,
    transport: String,
    route_no: String,
    #[serde(default = "default_direction")]
    direction: u8,
    #[serde(default)]
    service_type: String,
    #[serde(default)]
    stop_id: String,
    #[serde(default = "default_eta_locale_str")]
    locale: String,
    #[serde(default)]
    ordering: i64,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DevSchedule {
    id: i64,
    cron: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    group_id: Option<i64>,
    eta_format: String,
    #[serde(default = "default_auto")]
    layout: String,
    #[serde(default)]
    is_partial: bool,
    #[serde(default = "default_one")]
    partial_cycle: u32,
    #[serde(default = "default_true")]
    enabled: bool,
}

const fn default_direction() -> u8 {
    1
}
fn default_auto() -> String {
    "auto".to_owned()
}
const fn default_one() -> u32 {
    1
}
const fn default_true() -> bool {
    true
}
fn default_eta_locale_str() -> String {
    "zh_Hant_HK".to_owned()
}

fn parse_transport(text: &str) -> Result<Transport, PipelineError> {
    match text.to_ascii_lowercase().as_str() {
        "kmb" => Ok(Transport::Kmb),
        "ctb" => Ok(Transport::Ctb),
        "nlb" => Ok(Transport::Nlb),
        "gmb" => Ok(Transport::Gmb),
        "mtr" | "mtr_heavy" | "mtr-heavy" | "mtrheavy" => Ok(Transport::MtrHeavy),
        "lrt" | "mtr_lrt" | "mtr-lrt" | "mtrlrt" => Ok(Transport::MtrLrt),
        "mtrbus" | "mtr_bus" | "mtr-bus" => Ok(Transport::MtrBus),
        "mardep" | "mar_dep" => Ok(Transport::MarDep),
        other => Err(PipelineError::DevFile(format!(
            "unknown provider {other:?}"
        ))),
    }
}

fn parse_eta_format(text: &str) -> Result<EtaFormat, PipelineError> {
    match text.to_ascii_lowercase().as_str() {
        "absolute" => Ok(EtaFormat::Absolute),
        "relative" => Ok(EtaFormat::Relative),
        "mixed" => Ok(EtaFormat::Mixed),
        other => Err(PipelineError::DevFile(format!(
            "unknown eta_format {other:?}"
        ))),
    }
}

fn parse_locale(text: &str) -> Result<Locale, PipelineError> {
    match text.to_ascii_lowercase().as_str() {
        "en" => Ok(Locale::En),
        "zh_hant_hk" | "zh-hant-hk" | "zh" => Ok(Locale::ZhHantHk),
        other => Err(PipelineError::DevFile(format!(
            "unknown eta_locale {other:?}"
        ))),
    }
}

type DevCorpus = (Vec<BookmarkGroup>, Vec<Bookmark>, Vec<Schedule>);

fn load_dev_file(path: &Path) -> Result<DevCorpus, PipelineError> {
    let text = std::fs::read_to_string(path).map_err(|source| PipelineError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let file: DevFile = toml::from_str(&text)
        .map_err(|e| PipelineError::DevFile(format!("{}: {e}", path.display())))?;
    let groups = file
        .groups
        .iter()
        .map(|g| BookmarkGroup {
            id: g.id,
            name: g.name.clone(),
        })
        .collect();
    let mut bookmarks = Vec::new();
    for b in &file.bookmarks {
        bookmarks.push(Bookmark {
            id: b.id,
            group_id: b.group_id,
            key: BookmarkKey {
                transport: parse_transport(&b.transport)?,
                route_no: b.route_no.clone(),
                direction: b.direction,
                service_type: b.service_type.clone(),
                stop_id: b.stop_id.clone(),
                locale: b.locale.clone(),
            },
            ordering: b.ordering,
            enabled: b.enabled,
            created_at: None,
            updated_at: None,
        });
    }
    let mut schedules = Vec::new();
    for s in &file.schedules {
        scheduler::translate_cron_5field(&s.cron)?;
        schedules.push(Schedule {
            id: s.id,
            cron: s.cron.clone(),
            name: s.name.clone(),
            group_id: s.group_id,
            eta_format: parse_eta_format(&s.eta_format)?,
            layout: scheduler::parse_layout(&s.layout)?,
            is_partial: s.is_partial,
            partial_cycle: s.partial_cycle,
            enabled: s.enabled,
            created_at: None,
            updated_at: None,
        });
    }
    Ok((groups, bookmarks, schedules))
}

/// `paper-eta dev` harness (M3 exit): load the schedule TOML, materialize
/// groups/bookmarks/schedules into `<storage>/dev.db`, spin the display
/// actor with the file-backed emulator, run ONE tick per schedule (no cron
/// wait), then shut the actor down.
///
/// # Errors
/// Config/file/storage/transport/tick failures.
pub async fn dev_run(
    schedule_file: &Path,
    panel_override: Option<&str>,
    config: &Config,
    fixtures_dir: &Path,
) -> Result<Vec<DevReport>, PipelineError> {
    let (groups, bookmarks, schedules) = load_dev_file(schedule_file)?;
    let storage_dir = PathBuf::from(&config.paths.storage_dir);
    std::fs::create_dir_all(&storage_dir).map_err(|source| PipelineError::Io {
        path: storage_dir.display().to_string(),
        source,
    })?;
    let db_path = storage_dir.join("dev.db");
    // Single-shot harness: start from a fresh DB/hash so every run paints.
    for stale in [
        db_path.clone(),
        storage_dir.join("dev.db-wal"),
        storage_dir.join("dev.db-shm"),
        storage_dir.join("last_frame_hash"),
    ] {
        let _ = std::fs::remove_file(stale);
    }
    let mut storage = SqliteStorage::open(&db_path)?;
    let mut group_ids = HashMap::new();
    for group in &groups {
        let inserted = storage.upsert_group(&BookmarkGroup {
            id: 0,
            name: group.name.clone(),
        })?;
        group_ids.insert(group.id, inserted.id);
    }
    for bookmark in &bookmarks {
        let mut inserted = bookmark.clone();
        inserted.id = 0;
        inserted.group_id = bookmark.group_id.and_then(|id| group_ids.get(&id).copied());
        storage.upsert_bookmark(&inserted)?;
    }
    let mut stored_schedules = Vec::new();
    for schedule in &schedules {
        let mut inserted = schedule.clone();
        inserted.id = 0;
        inserted.group_id = schedule.group_id.and_then(|id| group_ids.get(&id).copied());
        stored_schedules.push(storage.upsert_schedule(&inserted)?);
    }

    let panel_id = panel_override.unwrap_or(&config.panel.id);
    let descriptor = find_panel(panel_id)
        .ok_or_else(|| PipelineError::Panel(format!("unknown panel id {panel_id:?}")))?
        .clone();
    let eta_locale = parse_locale(&config.locale.eta_locale)?;
    let emu_dir = storage_dir.join("emu");
    let actor_config = ActorConfig::sidecar(&storage_dir);
    let emu =
        EmuBackend::new(emu_dir, panel_id).map_err(|e| PipelineError::Panel(e.to_string()))?;
    let handle = crate::display::spawn_display_actor(Box::new(emu), actor_config)?;

    let transport = replay_transport_from_provider_fixtures(fixtures_dir)?;
    let mut pipeline = Pipeline::new(PipelineConfig {
        panel: descriptor,
        rotation: config.panel.rotation,
        eta_locale,
        storage_dir,
    });
    let clock = crate::provider::clock::SystemClock;
    let mut reports = Vec::new();
    for schedule in &stored_schedules {
        let outcome = pipeline
            .tick(schedule, &mut storage, &transport, &handle, &clock)
            .await?;
        reports.push(DevReport {
            schedule_id: schedule.id,
            outcome,
        });
    }
    handle.shutdown().await;
    storage.close()?;
    Ok(reports)
}

/// Human-readable one-line summary of a tick outcome for the dev harness.
#[must_use]
pub fn describe_outcome(outcome: &TickOutcome) -> String {
    match outcome {
        TickOutcome::ClockUnsane => "clock-unsane: idle".to_owned(),
        TickOutcome::Rendered {
            template_id,
            layout,
            frame_hash,
            is_partial,
            stale,
            error_message,
            refresh_log_id,
            ..
        } => format!(
            "template={template_id} layout={layout} hash={} partial={is_partial} stale={stale} log={refresh_log_id} error={}",
            frame_hash.map_or_else(|| "-".to_owned(), |h| format!("{h:016x}")),
            error_message.as_deref().unwrap_or("-")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::schedule::Layout;
    use crate::provider::clock::{ManualClock, SystemClock};
    use crate::provider::transport::ReplayTransport;
    use crate::storage::SqliteStorage;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("providers")
    }

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "paper-eta-pipeline-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config(storage_dir: &Path, panel: &str, locale: Locale) -> PipelineConfig {
        PipelineConfig {
            panel: find_panel(panel).unwrap().clone(),
            rotation: 0,
            eta_locale: locale,
            storage_dir: storage_dir.to_path_buf(),
        }
    }

    fn kmb_bookmark() -> Bookmark {
        Bookmark {
            id: 0,
            group_id: Some(1),
            key: BookmarkKey {
                transport: Transport::Kmb,
                route_no: "1".into(),
                direction: 1,
                service_type: "1".into(),
                stop_id: "0".into(),
                locale: "zh_Hant_HK".into(),
            },
            ordering: 0,
            enabled: true,
            created_at: None,
            updated_at: None,
        }
    }

    fn mixed_schedule() -> Schedule {
        Schedule {
            id: 0,
            cron: "*/2 * * * *".into(),
            name: Some("Morning".into()),
            group_id: Some(1),
            eta_format: EtaFormat::Mixed,
            layout: Layout::Auto,
            is_partial: false,
            partial_cycle: 1,
            enabled: true,
            created_at: None,
            updated_at: None,
        }
    }

    #[derive(Default)]
    struct CaptureBackend {
        frames: Arc<Mutex<Vec<u64>>>,
        descriptor: Option<PanelDescriptor>,
    }

    impl crate::panel::PanelBackend for CaptureBackend {
        fn probe(&mut self) -> Result<crate::panel::PanelProbe, crate::panel::PanelError> {
            let d = self.descriptor.clone().unwrap();
            Ok(crate::panel::PanelProbe {
                id: d.id,
                width: d.width,
                height: d.height,
                channels: d.channels,
            })
        }

        fn full_refresh(
            &mut self,
            frame: &crate::contracts::frame::RenderFrame,
        ) -> Result<(), crate::panel::PanelError> {
            self.frames.lock().unwrap().push(frame.content_hash());
            Ok(())
        }

        fn partial_refresh(
            &mut self,
            _previous: &crate::contracts::frame::RenderFrame,
            next: &crate::contracts::frame::RenderFrame,
        ) -> Result<(), crate::panel::PanelError> {
            self.frames.lock().unwrap().push(next.content_hash());
            Ok(())
        }

        fn clear(&mut self) -> Result<(), crate::panel::PanelError> {
            Ok(())
        }

        fn sleep(&mut self) -> Result<(), crate::panel::PanelError> {
            Ok(())
        }

        fn wake(&mut self) -> Result<(), crate::panel::PanelError> {
            Ok(())
        }
    }

    #[test]
    fn staleness_decision_is_exhaustive_and_single_rule() {
        // Fresh/Stale with frame -> keep. Expired with frame -> error.
        assert_eq!(
            staleness_decision(true, Freshness::Fresh),
            FrameChoice::Keep
        );
        assert_eq!(
            staleness_decision(true, Freshness::Stale),
            FrameChoice::Keep
        );
        assert_eq!(
            staleness_decision(true, Freshness::Expired),
            FrameChoice::Error
        );
        // Never fetched this boot -> immediate error regardless of age class.
        for age in [Freshness::Fresh, Freshness::Stale, Freshness::Expired] {
            assert_eq!(staleness_decision(false, age), FrameChoice::Error);
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn schedule_tick_end_to_end_matches_expected_render_and_logs() {
        let storage_dir = temp_dir("e2e");
        let mut storage = SqliteStorage::open(storage_dir.join("test.db")).unwrap();
        storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Morning commute".into(),
            })
            .unwrap();
        storage.upsert_bookmark(&kmb_bookmark()).unwrap();
        let schedule = storage.upsert_schedule(&mixed_schedule()).unwrap();

        let descriptor = find_panel("epd3in7").unwrap().clone();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let backend = CaptureBackend {
            frames: Arc::clone(&frames),
            descriptor: Some(descriptor.clone()),
        };
        let handle = crate::display::spawn_display_actor(
            Box::new(backend),
            ActorConfig::sidecar(&storage_dir),
        )
        .unwrap();
        let transport = replay_transport_from_provider_fixtures(&fixtures_dir()).unwrap();
        let mut pipeline = Pipeline::new(config(&storage_dir, "epd3in7", Locale::ZhHantHk));
        let clock = SystemClock;
        let outcome = pipeline
            .tick(&schedule, &mut storage, &transport, &handle, &clock)
            .await
            .unwrap();

        // Expected frame: same processor output → same model → same render.
        let fixture: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(fixtures_dir().join("kmb/route_eta_1_1.json")).unwrap(),
        )
        .unwrap();
        let query = query_from_bookmark(&kmb_bookmark());
        let etas = dispatch_processor(Transport::Kmb, &fixture, &query.query).unwrap();
        let rows: Vec<EtaRow> = etas.iter().map(|e| eta_to_row("1", e)).collect();
        assert_ne!(rows.len(), 0);
        let template = scheduler::resolve_layout(
            &schedule.layout,
            &descriptor,
            schedule.eta_format,
            &storage_dir,
        )
        .unwrap()
        .template;
        let model = RenderModel::new(
            Locale::ZhHantHk,
            Some("Morning commute".into()),
            EtaFormat::Mixed,
            rows,
            Some(StatusStrip {
                stale: false,
                data_age_secs: Some(0),
                health: Health::Healthy,
            }),
            template.max_rows,
            template.truncation,
        )
        .unwrap();
        let expected = render(
            &model,
            &template,
            PanelGeometry {
                width: descriptor.width,
                height: descriptor.height,
                rotation: 0,
                channels: descriptor.channels.clone(),
            },
        )
        .unwrap();
        match outcome {
            TickOutcome::Rendered {
                template_id,
                frame_hash,
                layout,
                stale,
                error_message,
                refresh_log_id,
                is_partial,
                ..
            } => {
                assert_eq!(template_id, "wide.mixed");
                assert_eq!(layout, "wide.mixed");
                assert!(!stale);
                assert!(error_message.is_none());
                assert!(!is_partial);
                assert_eq!(frame_hash, Some(expected.frame.content_hash()));
                assert_eq!(
                    frames.lock().unwrap().as_slice(),
                    &[expected.frame.content_hash()]
                );
                assert!(refresh_log_id > 0);
            }
            TickOutcome::ClockUnsane => panic!("clock sane in test"),
        }
        // Refresh log row written with schedule_id.
        let conn = rusqlite::Connection::open(storage_dir.join("test.db")).unwrap();
        let (count, schedule_id): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(schedule_id) FROM refresh_logs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(schedule_id, schedule.id);

        handle.shutdown().await;
        storage.close().unwrap();
        let _ = std::fs::remove_dir_all(&storage_dir);
    }

    #[tokio::test]
    async fn failure_path_keeps_stale_frame_until_3x_then_errors() {
        let storage_dir = temp_dir("stale");
        let mut storage = SqliteStorage::open(storage_dir.join("test.db")).unwrap();
        storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Group".into(),
            })
            .unwrap();
        storage.upsert_bookmark(&kmb_bookmark()).unwrap();
        let schedule = storage.upsert_schedule(&mixed_schedule()).unwrap();
        let descriptor = find_panel("epd3in7").unwrap().clone();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let handle = crate::display::spawn_display_actor(
            Box::new(CaptureBackend {
                frames: Arc::clone(&frames),
                descriptor: Some(descriptor),
            }),
            ActorConfig::sidecar(&storage_dir),
        )
        .unwrap();
        let working = replay_transport_from_provider_fixtures(&fixtures_dir()).unwrap();
        let mut pipeline = Pipeline::new(config(&storage_dir, "epd3in7", Locale::En));
        let clock = ManualClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_hours(500_000),
            Instant::now(),
        );
        // First tick succeeds: frame exists this boot.
        let first = pipeline
            .tick(&schedule, &mut storage, &working, &handle, &clock)
            .await
            .unwrap();
        let first_hash = match &first {
            TickOutcome::Rendered { frame_hash, .. } => *frame_hash,
            TickOutcome::ClockUnsane => panic!("sane"),
        };
        // Now every fetch fails (empty replay transport).
        let broken = ReplayTransport::default();
        // Within cadence (KMB 300s): keep, not stale.
        clock.advance_mono(Duration::from_secs(120));
        let fresh = pipeline
            .tick(&schedule, &mut storage, &broken, &handle, &clock)
            .await
            .unwrap();
        match fresh {
            TickOutcome::Rendered {
                template_id,
                stale,
                frame_hash,
                error_message,
                ..
            } => {
                assert_eq!(template_id, "wide.mixed");
                assert!(!stale);
                assert!(frame_hash.is_some());
                assert!(error_message.is_some());
            }
            TickOutcome::ClockUnsane => panic!("sane"),
        }
        // Past cadence (120+200=320s > 300, <= 900): keep + stale badge.
        clock.advance_mono(Duration::from_secs(200));
        let stale = pipeline
            .tick(&schedule, &mut storage, &broken, &handle, &clock)
            .await
            .unwrap();
        match stale {
            TickOutcome::Rendered {
                template_id,
                stale,
                frame_hash,
                ..
            } => {
                assert_eq!(template_id, "wide.mixed");
                assert!(stale);
                assert!(frame_hash.is_some());
            }
            TickOutcome::ClockUnsane => panic!("sane"),
        }
        // Past 3x cadence: full-screen error template.
        clock.advance_mono(Duration::from_secs(600));
        let expired = pipeline
            .tick(&schedule, &mut storage, &broken, &handle, &clock)
            .await
            .unwrap();
        match expired {
            TickOutcome::Rendered {
                template_id,
                frame_hash,
                ..
            } => {
                assert_eq!(template_id, "error");
                assert_ne!(frame_hash, first_hash);
            }
            TickOutcome::ClockUnsane => panic!("sane"),
        }
        handle.shutdown().await;
        storage.close().unwrap();
        let _ = std::fs::remove_dir_all(&storage_dir);
    }

    #[tokio::test]
    async fn never_fetched_failure_renders_error_template_immediately() {
        let storage_dir = temp_dir("never");
        let mut storage = SqliteStorage::open(storage_dir.join("test.db")).unwrap();
        storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Group".into(),
            })
            .unwrap();
        storage.upsert_bookmark(&kmb_bookmark()).unwrap();
        let schedule = storage.upsert_schedule(&mixed_schedule()).unwrap();
        let descriptor = find_panel("epd3in7").unwrap().clone();
        let handle = crate::display::spawn_display_actor(
            Box::new(CaptureBackend {
                frames: Arc::new(Mutex::new(Vec::new())),
                descriptor: Some(descriptor),
            }),
            ActorConfig::sidecar(&storage_dir),
        )
        .unwrap();
        let broken = ReplayTransport::default();
        let mut pipeline = Pipeline::new(config(&storage_dir, "epd3in7", Locale::En));
        let clock = SystemClock;
        let outcome = pipeline
            .tick(&schedule, &mut storage, &broken, &handle, &clock)
            .await
            .unwrap();
        match outcome {
            TickOutcome::Rendered {
                template_id,
                error_message,
                ..
            } => {
                assert_eq!(template_id, "error");
                assert!(error_message.is_some());
            }
            TickOutcome::ClockUnsane => panic!("sane"),
        }
        handle.shutdown().await;
        storage.close().unwrap();
        let _ = std::fs::remove_dir_all(&storage_dir);
    }

    #[tokio::test]
    async fn unsane_clock_skips_fetch_render_and_log() {
        let storage_dir = temp_dir("unsane");
        let mut storage = SqliteStorage::open(storage_dir.join("test.db")).unwrap();
        storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Group".into(),
            })
            .unwrap();
        storage.upsert_bookmark(&kmb_bookmark()).unwrap();
        let schedule = storage.upsert_schedule(&mixed_schedule()).unwrap();
        let descriptor = find_panel("epd3in7").unwrap().clone();
        let handle = crate::display::spawn_display_actor(
            Box::new(CaptureBackend {
                frames: Arc::new(Mutex::new(Vec::new())),
                descriptor: Some(descriptor),
            }),
            ActorConfig::sidecar(&storage_dir),
        )
        .unwrap();
        let transport = replay_transport_from_provider_fixtures(&fixtures_dir()).unwrap();
        let mut pipeline = Pipeline::new(config(&storage_dir, "epd3in7", Locale::En));
        // 1970 wall clock: unsane.
        let clock = ManualClock::new(SystemTime::UNIX_EPOCH, Instant::now());
        let outcome = pipeline
            .tick(&schedule, &mut storage, &transport, &handle, &clock)
            .await
            .unwrap();
        assert!(matches!(outcome, TickOutcome::ClockUnsane));
        let conn = rusqlite::Connection::open(storage_dir.join("test.db")).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM refresh_logs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
        handle.shutdown().await;
        storage.close().unwrap();
        let _ = std::fs::remove_dir_all(&storage_dir);
    }
}
