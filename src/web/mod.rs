//! Web UI (M4, spec §10): axum SSR with minijinja templates, small JS
//! islands, fluent i18n (en + `zh_Hant_HK`). The WEB lane owns this tree;
//! the DAEMON lane owns `src/daemon.rs` and hands over [`WebDeps`].
//!
//! Feature set (v1 parity + redesigns per plan T4.1-T4.3): bookmarks and
//! groups CRUD, schedules with the redesigned cron picker (semantic
//! selector, stores a plain 5-field cron string), panel configuration,
//! manual refresh, refresh logs, screen-dump gallery, status page
//! (stale badge, provider health, data age). Core flows MUST work with
//! JS disabled (spec §10).
//!
//! # Seam notes for the daemon lane (blockers, not silent workarounds)
//!
//! - `WebDeps.storage` is `Arc<dyn Storage>` — the trait's write methods
//!   take `&mut self`, which a shared `Arc` cannot provide. Web opens its
//!   own second SQLite connection (WAL + `busy_timeout`, same file) for
//!   writes and reads it for log listing. `upgrade:` `WebDeps` should carry
//!   `Arc<Mutex<dyn Storage>>` or a dedicated handle type.
//! - The tick pipeline (transport, panel geometry, provider health FSM,
//!   data age) is not reachable through `WebDeps`, so manual refresh runs a
//!   web-owned [`Pipeline`] against the same storage/display handles, and
//!   the status page cannot yet show provider health / live data age.
//!   `upgrade:` daemon lane extends `WebDeps` with a pipeline or tick-runner
//!   handle; `web::app` then wires it instead of building its own.

pub mod cron;
pub mod i18n;
pub mod preview;
pub mod routes;
pub mod templates;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::Router;
use minijinja::Environment;

use super::daemon::WebDeps;
use crate::config::{Config, ConfigError, Profile, resolve_config_path};
use crate::contracts::model::Locale;
use crate::pipeline::{Pipeline, PipelineConfig};
use crate::provider::clock::TimeSource;
use crate::provider::transport::{
    DEFAULT_TIMEOUT, DEFAULT_USER_AGENT, Transport as HttpTransport, UreqTransport,
};
use crate::storage::{SqliteStorage, Storage};
use crate::web::i18n::I18n;

/// Test counter for unique temp dirs.
#[cfg(test)]
pub(crate) static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Derived runtime paths (config file + defaults, resolved at startup).
///
/// shortcut: the daemon's live `Config` handle and the real config path are
/// not in `WebDeps`, so the web lane re-reads the config file (env-aware via
/// `resolve_config_path(None)`; a CLI `--config` flag is invisible here).
/// upgrade: daemon lane passes the loaded `Config` + its path through
/// `WebDeps`.
#[derive(Debug, Clone)]
pub struct WebPaths {
    pub storage_dir: PathBuf,
    pub screen_dump_dir: PathBuf,
    pub config_path: PathBuf,
    pub db_path: PathBuf,
}

/// One manual-refresh run as shown on the status page.
#[derive(Debug, Clone)]
pub struct TickReport {
    pub schedule_id: i64,
    pub running: bool,
    pub failed: bool,
    pub message: String,
}

/// A spawned manual-refresh job (one schedule, or all enabled when `id == 0`).
pub type TickJob = Pin<Box<dyn Future<Output = TickReport> + Send>>;
pub type TickRunner = Arc<dyn Fn(i64) -> TickJob + Send + Sync>;

/// Shared web application state.
pub struct AppState {
    pub deps: WebDeps,
    /// Second connection to the same SQLite file (see module doc).
    pub store: Mutex<SqliteStorage>,
    pub i18n: I18n,
    pub env: Environment<'static>,
    pub paths: WebPaths,
    /// Config `[locale] ui_locale` — the default when no cookie is set.
    pub default_locale: Locale,
    /// Manual-refresh ledger; key `0` is the global "refresh all" run.
    pub ledger: Mutex<BTreeMap<i64, TickReport>>,
    /// Spawned-tick seam; `None` renders the honest "not wired" state.
    pub runner: Mutex<Option<TickRunner>>,
}

impl AppState {
    /// Swap the manual-refresh runner (tests inject a stub; the daemon may
    /// use it to hand over its own pipeline).
    pub fn set_tick_runner(&self, runner: Option<TickRunner>) {
        *self
            .runner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = runner;
    }
}

/// Build the full web application.
///
/// # Errors
/// See [`WebError`] (template/fluent bundle load failures at startup).
pub fn app(deps: WebDeps) -> Result<Router, WebError> {
    let config_path = resolve_config_path(None);
    let config = match Config::load(&config_path) {
        Ok(config) => config,
        // Boot validates config loudly; the web UI falls back to defaults
        // so CRUD still works on a fresh install.
        Err(_) => default_config(),
    };
    let storage_dir = PathBuf::from(&config.paths.storage_dir);
    let screen_dump_dir = PathBuf::from(&config.paths.screen_dump_dir);
    let db_path = pick_db_path(&storage_dir);
    let store = SqliteStorage::open(&db_path).map_err(|e| WebError::Storage(e.to_string()))?;
    let i18n = I18n::load()?;
    let env = templates::env()?;
    let default_locale = parse_locale(&config.locale.ui_locale);
    let runner = build_tick_runner(&config, &deps, &db_path, &storage_dir);

    let state = Arc::new(AppState {
        deps,
        store: Mutex::new(store),
        i18n,
        env,
        paths: WebPaths {
            storage_dir,
            screen_dump_dir,
            config_path,
            db_path,
        },
        default_locale,
        ledger: Mutex::new(BTreeMap::new()),
        runner: Mutex::new(runner),
    });
    Ok(routes::router(state))
}

pub(crate) fn default_config() -> Config {
    Config {
        profile: Profile::default(),
        paths: crate::config::PathsConfig::default(),
        security: crate::config::SecurityConfig::default(),
        web: crate::config::WebConfig::default(),
        panel: crate::config::PanelConfig::default(),
        locale: crate::config::LocaleConfig::default(),
        cache: crate::config::CacheConfig::default(),
        log: crate::config::LogConfig::default(),
    }
}

/// DB file: the production name, then the dev-harness name, else the
/// production name (created on first open).
fn pick_db_path(storage_dir: &Path) -> PathBuf {
    let primary = storage_dir.join("paper_eta.db");
    let dev = storage_dir.join("dev.db");
    if primary.is_file() {
        primary
    } else if dev.is_file() {
        dev
    } else {
        primary
    }
}

#[must_use]
pub fn parse_locale(text: &str) -> Locale {
    match text {
        "en" => Locale::En,
        _ => Locale::ZhHantHk,
    }
}

/// Build the live manual-refresh runner from the config file. `None` when
/// the configured panel id is unknown (rendered honestly on the status
/// page; the daemon validates the same field at boot).
fn build_tick_runner(
    config: &Config,
    deps: &WebDeps,
    db_path: &Path,
    storage_dir: &Path,
) -> Option<TickRunner> {
    let panel = crate::contracts::panel::find_panel(&config.panel.id)?;
    let pipeline_config = PipelineConfig {
        panel: panel.clone(),
        rotation: config.panel.rotation,
        eta_locale: parse_locale(&config.locale.eta_locale),
        storage_dir: storage_dir.to_path_buf(),
    };
    let pipeline = Arc::new(tokio::sync::Mutex::new(Pipeline::new(pipeline_config)));
    let transport = Arc::new(UreqTransport::new(DEFAULT_USER_AGENT, DEFAULT_TIMEOUT));
    let clock = crate::provider::clock::SystemClock;
    let db = db_path.to_path_buf();
    let display = deps.display.clone();

    Some(Arc::new(move |schedule_id: i64| {
        let pipeline = Arc::clone(&pipeline);
        let transport = Arc::clone(&transport);
        let clock = clock;
        let db = db.clone();
        let display = display.clone();
        Box::pin(async move {
            // Pipeline::tick holds `&mut dyn Storage` across awaits, so the
            // tick future is !Send; drive it on a dedicated blocking thread
            // with its own runtime (the display mailbox works cross-runtime).
            tokio::task::spawn_blocking(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        return TickReport {
                            schedule_id,
                            running: false,
                            failed: true,
                            message: format!("runtime: {err}"),
                        };
                    }
                };
                runtime.block_on(run_ticks(
                    schedule_id,
                    &pipeline,
                    transport.as_ref(),
                    &clock,
                    &display,
                    &db,
                ))
            })
            .await
            .unwrap_or_else(|err| TickReport {
                schedule_id,
                running: false,
                failed: true,
                message: format!("refresh task: {err}"),
            })
        })
    }))
}

async fn run_ticks(
    schedule_id: i64,
    pipeline: &tokio::sync::Mutex<Pipeline>,
    transport: &dyn HttpTransport,
    clock: &dyn TimeSource,
    display: &crate::display::DisplayHandle,
    db: &Path,
) -> TickReport {
    let mut storage = match SqliteStorage::open(db) {
        Ok(storage) => storage,
        Err(e) => {
            return TickReport {
                schedule_id,
                running: false,
                failed: true,
                message: format!("storage open: {e}"),
            };
        }
    };
    let schedules = match storage.list_schedules() {
        Ok(schedules) => schedules,
        Err(e) => {
            return TickReport {
                schedule_id,
                running: false,
                failed: true,
                message: format!("list schedules: {e}"),
            };
        }
    };
    let targets: Vec<crate::contracts::schedule::Schedule> = if schedule_id == 0 {
        schedules.into_iter().filter(|s| s.enabled).collect()
    } else {
        schedules
            .into_iter()
            .filter(|s| s.id == schedule_id)
            .collect()
    };
    if targets.is_empty() {
        return TickReport {
            schedule_id,
            running: false,
            failed: true,
            message: String::from("no such schedule"),
        };
    }

    let mut guard = pipeline.lock().await;
    let mut messages: Vec<String> = Vec::new();
    let mut any_failed = false;
    for schedule in &targets {
        match guard
            .tick(schedule, &mut storage, transport, display, clock)
            .await
        {
            Ok(crate::pipeline::TickOutcome::Rendered {
                error_message: Some(message),
                ..
            }) => messages.push(format!("{}: {message}", schedule.id)),
            Ok(crate::pipeline::TickOutcome::Rendered { .. }) => {}
            Ok(crate::pipeline::TickOutcome::ClockUnsane) => {
                any_failed = true;
                messages.push(format!("{}: clock not sane yet", schedule.id));
            }
            Err(e) => {
                any_failed = true;
                messages.push(format!("{}: {e}", schedule.id));
            }
        }
    }
    TickReport {
        schedule_id,
        running: false,
        failed: any_failed,
        message: messages.join("; "),
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebError {
    #[error("web app not yet implemented (M4 web lane)")]
    NotImplemented,
    #[error("fluent bundle load failed: {0}")]
    Bundles(String),
    #[error("template error: {0}")]
    Template(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("png encode error: {0}")]
    Png(String),
}

impl From<ConfigError> for WebError {
    fn from(err: ConfigError) -> Self {
        WebError::Storage(err.to_string())
    }
}
