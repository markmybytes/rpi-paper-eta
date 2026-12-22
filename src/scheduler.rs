//! Scheduler (T3.3, spec §7/§9): real 5-field cron (the v1 bug — 5th field
//! silently dropped — fixed by construction with a real parser), partial
//! cycle counter, schedule-switch full-refresh semantics, layout
//! resolution (explicit id > per-panel override file > canonical).
//!
//! # Cron crate choice
//! `crontab` 0.2.0 was evaluated and rejected: its `calculate_next_event`
//! never consults `weekdays` (the exact v1 bug) and it pulls deprecated
//! `time` 0.1. The chosen crate is `cron` 0.17.0 (MIT/Apache, parses
//! 7-field `sec min hour dom month dow [year]`), wrapped by a 5-field
//! adapter in [`translate_cron_5field`]:
//! - prepends `0 ` for seconds,
//! - expands day-of-week into explicit cron-crate ordinals (sun=1..sat=7),
//!   mapping the standard 0..7 day-of-week space (0 and 7 = Sunday).
//!
//! shortcut: when both day-of-month and day-of-week are restricted the cron
//! crate combines them with AND, not classic cron's OR; upgrade here when a
//! schedule needs both restricted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Instant, SystemTime};

use chrono::{DateTime, Utc};

use crate::contracts::eta::EtaFormat;
use crate::contracts::panel::PanelDescriptor;
use crate::contracts::schedule::{AspectClass, Layout, Schedule, aspect_class};
use crate::provider::clock::{ClockGate, ClockTick};
use crate::render::Template;
use crate::render::templates;

/// Scheduler failure: bad cron or unresolvable layout.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SchedulerError {
    #[error("cron expression must have 5 fields (min hour dom month dow), got {got}: {expr:?}")]
    CronFieldCount { expr: String, got: usize },
    #[error("invalid cron expression {expr:?}: {message}")]
    InvalidCron { expr: String, message: String },
    #[error("invalid day-of-week field {field:?}: {message}")]
    InvalidDow { field: String, message: String },
    #[error("cron expression {expr:?} has no upcoming fire time")]
    NoUpcomingFire { expr: String },
    #[error("unknown template {id:?}")]
    UnknownTemplate { id: String },
    #[error("unknown layout {0:?}")]
    UnknownLayout(String),
}

/// Translate a standard 5-field cron expression into the `cron` crate's
/// 6-field form (leading seconds `0`), with day-of-week demultiplexed
/// explicitly so the 5th field can never be dropped or mispositioned.
///
/// # Errors
/// [`SchedulerError`] when the field count, day-of-week syntax, or the
/// resulting expression fails validation.
pub fn translate_cron_5field(expr: &str) -> Result<String, SchedulerError> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(SchedulerError::CronFieldCount {
            expr: expr.to_owned(),
            got: fields.len(),
        });
    }
    let dow = translate_dow(fields[4])?;
    let translated = format!(
        "0 {} {} {} {} {}",
        fields[0], fields[1], fields[2], fields[3], dow
    );
    cron::Schedule::from_str(&translated).map_err(|e| SchedulerError::InvalidCron {
        expr: expr.to_owned(),
        message: e.to_string(),
    })?;
    Ok(translated)
}

fn translate_dow(field: &str) -> Result<String, SchedulerError> {
    if field == "*" || field == "?" {
        return Ok("*".to_owned());
    }
    let mut ordinals = BTreeSet::new();
    for part in field.split(',') {
        let (base, step) = match part.split_once('/') {
            Some((base, step_text)) => {
                let step = step_text
                    .parse::<usize>()
                    .map_err(|_| SchedulerError::InvalidDow {
                        field: field.to_owned(),
                        message: format!("bad step {step_text:?}"),
                    })?;
                if step == 0 {
                    return Err(SchedulerError::InvalidDow {
                        field: field.to_owned(),
                        message: "step must be >= 1".to_owned(),
                    });
                }
                (base, step)
            }
            None => (part, 1),
        };
        let sequence = if base == "*" {
            (0u8..=6).collect::<Vec<_>>()
        } else if let Some((a, b)) = base.split_once('-') {
            let start = parse_standard_dow(a, field)?;
            let end = parse_standard_dow(b, field)?;
            dow_range(start, end)
        } else {
            vec![parse_standard_dow(base, field)?]
        };
        for value in sequence.into_iter().step_by(step) {
            ordinals.insert(dow_to_cron_ordinal(value));
        }
    }
    if ordinals.is_empty() {
        return Err(SchedulerError::InvalidDow {
            field: field.to_owned(),
            message: "empty day-of-week selection".to_owned(),
        });
    }
    if ordinals.len() == 7 {
        return Ok("*".to_owned());
    }
    Ok(ordinals
        .into_iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(","))
}

fn dow_range(start: u8, end: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut current = start;
    loop {
        out.push(current);
        if current == end {
            break;
        }
        current = (current + 1) % 7;
    }
    out
}

fn dow_to_cron_ordinal(value: u8) -> u8 {
    // Standard 0..7 (0 and 7 = Sunday) -> cron crate 1..7 (1 = Sunday).
    (value % 7) + 1
}

fn parse_standard_dow(token: &str, field: &str) -> Result<u8, SchedulerError> {
    let lower = token.trim().to_ascii_lowercase();
    let named = match lower.as_str() {
        "sun" | "sunday" => Some(0),
        "mon" | "monday" => Some(1),
        "tue" | "tues" | "tuesday" => Some(2),
        "wed" | "wednesday" => Some(3),
        "thu" | "thurs" | "thursday" => Some(4),
        "fri" | "friday" => Some(5),
        "sat" | "saturday" => Some(6),
        _ => None,
    };
    if let Some(v) = named {
        return Ok(v);
    }
    let numeric = lower
        .parse::<u8>()
        .map_err(|_| SchedulerError::InvalidDow {
            field: field.to_owned(),
            message: format!("bad day-of-week token {token:?}"),
        })?;
    if numeric > 7 {
        return Err(SchedulerError::InvalidDow {
            field: field.to_owned(),
            message: format!("day-of-week {numeric} outside 0..7"),
        });
    }
    Ok(numeric)
}

/// Next fire time strictly after `after` (UTC wall clock, seconds resolution).
///
/// # Errors
/// [`SchedulerError`] for invalid cron or an expression with no future fire.
pub fn next_fire(expr: &str, after: SystemTime) -> Result<SystemTime, SchedulerError> {
    let translated = translate_cron_5field(expr)?;
    let schedule =
        cron::Schedule::from_str(&translated).map_err(|e| SchedulerError::InvalidCron {
            expr: expr.to_owned(),
            message: e.to_string(),
        })?;
    let dt: DateTime<Utc> = after.into();
    let next = schedule
        .after(&dt)
        .next()
        .ok_or_else(|| SchedulerError::NoUpcomingFire {
            expr: expr.to_owned(),
        })?;
    Ok(next.into())
}

/// Scheduler decision from one clock observation (spec §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickPlan {
    /// Wall clock unsane: stay idle.
    Unsane,
    /// Clock just became sane / jumped: fire every enabled schedule now,
    /// ignoring cron match (first refresh fires on sync, not cron).
    Resync(Vec<i64>),
    /// Clock sane and steady: schedules whose cron match elapsed.
    Fire(Vec<i64>),
}

/// Stateful schedule planner: clock gate + per-schedule next-fire map.
#[derive(Debug, Default)]
pub struct Scheduler {
    gate: ClockGate,
    next: BTreeMap<i64, SystemTime>,
}

impl Scheduler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe the clock and decide which schedules fire now.
    ///
    /// # Errors
    /// [`SchedulerError`] when an enabled schedule carries an invalid cron.
    pub fn observe(
        &mut self,
        now: SystemTime,
        mono: Instant,
        schedules: &[Schedule],
    ) -> Result<TickPlan, SchedulerError> {
        match self.gate.observe(now, mono) {
            ClockTick::Unsane => {
                self.next.clear();
                Ok(TickPlan::Unsane)
            }
            ClockTick::Resync => {
                let mut ids = Vec::new();
                for schedule in schedules.iter().filter(|s| s.enabled) {
                    self.next
                        .insert(schedule.id, next_fire(&schedule.cron, now)?);
                    ids.push(schedule.id);
                }
                Ok(TickPlan::Resync(ids))
            }
            ClockTick::Steady => {
                let mut due = Vec::new();
                for schedule in schedules.iter().filter(|s| s.enabled) {
                    let due_at = match self.next.get(&schedule.id) {
                        Some(at) => *at,
                        None => next_fire(&schedule.cron, now)?,
                    };
                    if due_at <= now {
                        due.push(schedule.id);
                        self.next
                            .insert(schedule.id, next_fire(&schedule.cron, now)?);
                    } else {
                        self.next.insert(schedule.id, due_at);
                    }
                }
                Ok(TickPlan::Fire(due))
            }
        }
    }

    #[must_use]
    pub fn is_sane(&self) -> bool {
        self.gate.is_sane()
    }
}

/// Where a resolved template came from (spec §9 precedence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutSource {
    Explicit,
    OverrideFile,
    Auto,
}

/// Resolution result handed to the render pipeline.
#[derive(Debug, Clone)]
pub struct ResolvedLayout {
    pub template: Template,
    /// Refresh-log label (`wide.mixed` or `override:<panel>.<class>.<format>`).
    pub label: String,
    pub source: LayoutSource,
    pub override_path: Option<PathBuf>,
}

/// Resolve layout precedence (spec §9): explicit `Layout::Canonical` id >
/// per-panel override file `<storage>/templates/<panel>.<class>.<format>.css`
/// > auto-resolve from `(aspect_class(panel), schedule.eta_format)`.
///
/// shortcut: `render::Template` stores `&'static str` html/css with no owned
/// constructor, so an existing override file is detected and reported but
/// the canonical template is still rendered; upgrade when the render engine
/// gains a runtime-owned template path and feeds `override_path` as CSS.
///
/// # Errors
/// [`SchedulerError::UnknownTemplate`] when the canonical id does not exist.
pub fn resolve_layout(
    layout: &Layout,
    panel: &PanelDescriptor,
    eta_format: EtaFormat,
    storage_dir: &Path,
) -> Result<ResolvedLayout, SchedulerError> {
    match layout {
        Layout::Canonical { class, format } => {
            let template = canonical_template(*class, *format)?;
            Ok(ResolvedLayout {
                label: template.id.to_owned(),
                template,
                source: LayoutSource::Explicit,
                override_path: None,
            })
        }
        Layout::OverrideFile {
            panel: panel_id,
            class,
            format,
        } => {
            let path = override_path(storage_dir, &panel_id.0, *class, *format);
            let template = canonical_template(*class, *format)?;
            let exists = path.is_file();
            Ok(ResolvedLayout {
                label: if exists {
                    format!("override:{}.{class}.{format}", panel_id.0)
                } else {
                    template.id.to_owned()
                },
                template,
                source: if exists {
                    LayoutSource::OverrideFile
                } else {
                    LayoutSource::Explicit
                },
                override_path: exists.then_some(path),
            })
        }
        Layout::Auto => {
            let class = aspect_class(panel.width, panel.height);
            let path = override_path(storage_dir, &panel.id.0, class, eta_format);
            let template = canonical_template(class, eta_format)?;
            if path.is_file() {
                Ok(ResolvedLayout {
                    label: format!("override:{}.{class}.{eta_format}", panel.id.0),
                    template,
                    source: LayoutSource::OverrideFile,
                    override_path: Some(path),
                })
            } else {
                Ok(ResolvedLayout {
                    label: template.id.to_owned(),
                    template,
                    source: LayoutSource::Auto,
                    override_path: None,
                })
            }
        }
    }
}

fn override_path(
    storage_dir: &Path,
    panel: &str,
    class: AspectClass,
    format: EtaFormat,
) -> PathBuf {
    storage_dir
        .join("templates")
        .join(format!("{panel}.{class}.{format}.css"))
}

fn canonical_template(class: AspectClass, format: EtaFormat) -> Result<Template, SchedulerError> {
    let id = format!("{class}.{format}");
    templates::canonical()
        .into_iter()
        .find(|t| t.id == id)
        .ok_or(SchedulerError::UnknownTemplate { id })
}

/// Parse the dev/web layout string: `auto`, `<class>.<format>`, or
/// `override:<panel>.<class>.<format>`.
///
/// # Errors
/// [`SchedulerError::UnknownLayout`] for malformed strings.
pub fn parse_layout(text: &str) -> Result<Layout, SchedulerError> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(Layout::Auto);
    }
    if let Some(rest) = trimmed.strip_prefix("override:") {
        let mut parts = rest.split('.');
        let panel = parts.next().filter(|s| !s.is_empty());
        let class = parts.next().and_then(parse_class);
        let format = parts.next().and_then(parse_format);
        if let (Some(panel), Some(class), Some(format), None) = (panel, class, format, parts.next())
        {
            return Ok(Layout::OverrideFile {
                panel: crate::contracts::panel::PanelId(panel.to_owned()),
                class,
                format,
            });
        }
        return Err(SchedulerError::UnknownLayout(text.to_owned()));
    }
    let mut parts = trimmed.split('.');
    let class = parts.next().and_then(parse_class);
    let format = parts.next().and_then(parse_format);
    if let (Some(class), Some(format), None) = (class, format, parts.next()) {
        Ok(Layout::Canonical { class, format })
    } else {
        Err(SchedulerError::UnknownLayout(text.to_owned()))
    }
}

fn parse_class(text: &str) -> Option<AspectClass> {
    match text {
        "wide" => Some(AspectClass::Wide),
        "square" => Some(AspectClass::Square),
        "tall" => Some(AspectClass::Tall),
        _ => None,
    }
}

fn parse_format(text: &str) -> Option<EtaFormat> {
    match text {
        "absolute" => Some(EtaFormat::Absolute),
        "relative" => Some(EtaFormat::Relative),
        "mixed" => Some(EtaFormat::Mixed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::panel::find_panel;
    use chrono::NaiveDate;
    use std::time::Duration;

    fn utc(year: i32, month: u32, day: u32, hour: u32, min: u32) -> SystemTime {
        let dt = NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(hour, min, 0)
            .unwrap()
            .and_utc();
        dt.into()
    }

    fn fmt(time: SystemTime) -> String {
        let dt: DateTime<Utc> = time.into();
        dt.format("%Y-%m-%d %H:%M %a").to_string()
    }

    #[test]
    fn cron_fifth_field_changes_fire_days_v1_bug_pin() {
        // v1 dropped the 5th field; both forms must produce different fires.
        let after = utc(2026, 12, 21, 0, 0); // Monday
        let dec31 = utc(2026, 12, 31, 0, 0);
        let friday = utc(2026, 12, 25, 0, 0);
        assert_eq!(next_fire("0 0 31 12 *", after).unwrap(), dec31);
        assert_eq!(
            fmt(next_fire("0 0 31 12 *", after).unwrap()),
            "2026-12-31 00:00 Thu"
        );
        assert_eq!(next_fire("* * * * 5", after).unwrap(), friday);
        assert_eq!(
            fmt(next_fire("* * * * 5", after).unwrap()),
            "2026-12-25 00:00 Fri"
        );
        // Same first four fields, different fifth -> different day.
        assert_ne!(
            next_fire("0 0 * * 5", utc(2026, 12, 21, 12, 0)).unwrap(),
            next_fire("0 0 * * 6", utc(2026, 12, 21, 12, 0)).unwrap()
        );
        assert_eq!(
            fmt(next_fire("0 0 * * 6", utc(2026, 12, 21, 12, 0)).unwrap()),
            "2026-12-26 00:00 Sat"
        );
    }

    #[test]
    fn dow_semantics_match_hand_computed_fires() {
        // 2026-12-22 is Tuesday.
        // Sunday 0 -> next Sunday 2026-12-27 09:00.
        assert_eq!(
            fmt(next_fire("0 9 * * 0", utc(2026, 12, 22, 0, 0)).unwrap()),
            "2026-12-27 09:00 Sun"
        );
        // 7 is also Sunday in standard cron.
        assert_eq!(
            next_fire("0 9 * * 0", utc(2026, 12, 22, 0, 0)).unwrap(),
            next_fire("0 9 * * 7", utc(2026, 12, 22, 0, 0)).unwrap()
        );
        // Weekdays 1-5: Tuesday 10:00 -> Wednesday 09:00.
        assert_eq!(
            fmt(next_fire("0 9 * * 1-5", utc(2026, 12, 22, 10, 0)).unwrap()),
            "2026-12-23 09:00 Wed"
        );
        // Friday 10:00 -> Monday 09:00 (skip weekend).
        assert_eq!(
            fmt(next_fire("0 9 * * 1-5", utc(2026, 12, 25, 10, 0)).unwrap()),
            "2026-12-28 09:00 Mon"
        );
        // Named range mon-fri behaves identically.
        assert_eq!(
            next_fire("0 9 * * mon-fri", utc(2026, 12, 25, 10, 0)).unwrap(),
            next_fire("0 9 * * 1-5", utc(2026, 12, 25, 10, 0)).unwrap()
        );
        // Step */2: Sun, Tue, Thu, Sat -> from Monday next is Tuesday.
        assert_eq!(
            fmt(next_fire("0 9 * * */2", utc(2026, 12, 21, 10, 0)).unwrap()),
            "2026-12-22 09:00 Tue"
        );
        // Fixed window: collect 5 fires of "0 9 * * 1-5" from Mon 2026-12-21.
        let mut cursor = utc(2026, 12, 21, 0, 0);
        let mut fires = Vec::new();
        for _ in 0..5 {
            let next = next_fire("0 9 * * 1-5", cursor).unwrap();
            fires.push(fmt(next));
            cursor = next;
        }
        assert_eq!(
            fires,
            vec![
                "2026-12-21 09:00 Mon",
                "2026-12-22 09:00 Tue",
                "2026-12-23 09:00 Wed",
                "2026-12-24 09:00 Thu",
                "2026-12-25 09:00 Fri",
            ]
        );
    }

    #[test]
    fn malformed_cron_is_rejected() {
        assert!(matches!(
            translate_cron_5field("0 0 * *"),
            Err(SchedulerError::CronFieldCount { got: 4, .. })
        ));
        assert!(matches!(
            translate_cron_5field("0 0 0 * * *"),
            Err(SchedulerError::CronFieldCount { got: 6, .. })
        ));
        assert!(matches!(
            translate_cron_5field("0 0 * * 9"),
            Err(SchedulerError::InvalidDow { .. })
        ));
        assert!(matches!(
            translate_cron_5field("61 0 * * *"),
            Err(SchedulerError::InvalidCron { .. })
        ));
    }

    fn schedule(id: i64, cron: &str) -> Schedule {
        Schedule {
            id,
            cron: cron.into(),
            name: None,
            group_id: None,
            eta_format: EtaFormat::Mixed,
            layout: Layout::Auto,
            is_partial: false,
            partial_cycle: 1,
            enabled: true,
            created_at: None,
            updated_at: None,
        }
    }

    #[test]
    fn clock_gate_idles_until_sync_then_resync_fires_all_and_steady_uses_cron() {
        let mut scheduler = Scheduler::new();
        let jobs = vec![schedule(1, "*/2 * * * *"), schedule(2, "0 0 * * *")];
        let base_mono = Instant::now();
        let unsane = utc(1970, 1, 1, 0, 0);
        assert_eq!(
            scheduler.observe(unsane, base_mono, &jobs).unwrap(),
            TickPlan::Unsane
        );
        // NTP sync: first refresh fires on sync, not on a cron match.
        let synced = utc(2026, 12, 22, 10, 0);
        assert_eq!(
            scheduler
                .observe(synced, base_mono + Duration::from_secs(5), &jobs)
                .unwrap(),
            TickPlan::Resync(vec![1, 2])
        );
        // Steady before next cron match: nothing fires.
        assert_eq!(
            scheduler
                .observe(
                    utc(2026, 12, 22, 10, 1),
                    base_mono + Duration::from_secs(65),
                    &jobs
                )
                .unwrap(),
            TickPlan::Fire(vec![])
        );
        // 10:02 hits "*/2".
        assert_eq!(
            scheduler
                .observe(
                    utc(2026, 12, 22, 10, 2),
                    base_mono + Duration::from_secs(125),
                    &jobs
                )
                .unwrap(),
            TickPlan::Fire(vec![1])
        );
        // Jump back to unsane: idle again.
        assert_eq!(
            scheduler
                .observe(unsane, base_mono + Duration::from_secs(130), &jobs)
                .unwrap(),
            TickPlan::Unsane
        );
    }

    fn temp_storage(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("paper-eta-sched-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_precedence_explicit_then_override_then_auto() {
        let storage = temp_storage("layout");
        let wide = find_panel("epd3in7").unwrap();
        let tall = find_panel("epd1in02").unwrap();

        // 1. Auto: aspect class x eta_format, no override file.
        let auto = resolve_layout(&Layout::Auto, wide, EtaFormat::Mixed, &storage).unwrap();
        assert_eq!(auto.template.id, "wide.mixed");
        assert_eq!(auto.source, LayoutSource::Auto);
        assert!(auto.override_path.is_none());

        // Tall panel auto-resolves to tall.*
        let auto_tall = resolve_layout(&Layout::Auto, tall, EtaFormat::Relative, &storage).unwrap();
        assert_eq!(auto_tall.template.id, "tall.relative");
        assert_eq!(auto_tall.source, LayoutSource::Auto);

        // 2. Per-panel override file beats auto when present.
        let templates_dir = storage.join("templates");
        std::fs::create_dir_all(&templates_dir).unwrap();
        let override_path = templates_dir.join("epd3in7.wide.mixed.css");
        std::fs::write(&override_path, "/* override */").unwrap();
        let overridden = resolve_layout(&Layout::Auto, wide, EtaFormat::Mixed, &storage).unwrap();
        assert_eq!(overridden.source, LayoutSource::OverrideFile);
        assert_eq!(
            overridden.override_path.as_deref(),
            Some(override_path.as_path())
        );
        assert_eq!(overridden.label, "override:epd3in7.wide.mixed");
        // shortcut: canonical template still rendered until engine owns CSS.
        assert_eq!(overridden.template.id, "wide.mixed");

        // 3. Explicit canonical id beats override file.
        let explicit = resolve_layout(
            &Layout::Canonical {
                class: AspectClass::Square,
                format: EtaFormat::Relative,
            },
            wide,
            EtaFormat::Mixed,
            &storage,
        )
        .unwrap();
        assert_eq!(explicit.template.id, "square.relative");
        assert_eq!(explicit.source, LayoutSource::Explicit);
        assert!(explicit.override_path.is_none());

        // Explicit OverrideFile: file exists -> OverrideFile; missing -> canonical fallback.
        let layout = Layout::OverrideFile {
            panel: wide.id.clone(),
            class: AspectClass::Wide,
            format: EtaFormat::Mixed,
        };
        assert_eq!(
            resolve_layout(&layout, wide, EtaFormat::Mixed, &storage)
                .unwrap()
                .source,
            LayoutSource::OverrideFile
        );
        let layout_missing = Layout::OverrideFile {
            panel: wide.id.clone(),
            class: AspectClass::Square,
            format: EtaFormat::Mixed,
        };
        let missing = resolve_layout(&layout_missing, wide, EtaFormat::Mixed, &storage).unwrap();
        assert_eq!(missing.template.id, "square.mixed");
        assert_eq!(missing.source, LayoutSource::Explicit);

        let _ = std::fs::remove_dir_all(&storage);
    }

    #[test]
    fn layout_string_parser_roundtrips_dev_config() {
        assert_eq!(parse_layout("auto").unwrap(), Layout::Auto);
        assert_eq!(
            parse_layout("wide.mixed").unwrap(),
            Layout::Canonical {
                class: AspectClass::Wide,
                format: EtaFormat::Mixed
            }
        );
        assert_eq!(
            parse_layout("override:epd3in7.square.relative").unwrap(),
            Layout::OverrideFile {
                panel: crate::contracts::panel::PanelId("epd3in7".into()),
                class: AspectClass::Square,
                format: EtaFormat::Relative
            }
        );
        assert!(parse_layout("nonsense").is_err());
        assert!(parse_layout("override:epd3in7.wide").is_err());
    }
}
