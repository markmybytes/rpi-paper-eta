//! Daemon assembly (M4, spec §4 profiles): the `service` profile —
//! config load, storage open, display actor, scheduler loop (clock
//! gated), axum web server, SIGTERM handling. The `dev` profile is the
//! CLI harness in `pipeline`/`main`.
//!
//! Frozen seam between the M4 lanes: the DAEMON lane owns this file;
//! the WEB lane owns `src/web/**` and receives the handles it needs via
//! `WebDeps`. Neither lane edits the other's files.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::extract::State;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::contracts::model::Locale;
use crate::contracts::panel::find_panel;
use crate::contracts::schedule::Schedule;
use crate::display::{ActorConfig, DisplayCommand, DisplayHandle, spawn_display_actor};
use crate::health::Healthz;
use crate::panel::PanelBackend;
use crate::panel::emu::EmuBackend;
use crate::pipeline::{Pipeline, PipelineConfig, TickOutcome};
use crate::provider::clock::{SystemClock, TimeSource};
use crate::provider::transport::{
    DEFAULT_TIMEOUT, DEFAULT_USER_AGENT, Transport, TransportError, UreqTransport,
};
use crate::scheduler::{Scheduler, TickPlan, next_fire};
use crate::storage::{SqliteStorage, Storage, StorageError};

/// Everything the web app needs from the running daemon. Wrap in an
/// `Arc` when multiple handlers need it.
pub struct WebDeps {
    pub display: DisplayHandle,
    pub scheduler: Scheduler,
    // shortcut: Arc<dyn Storage> requires Storage: Send+Sync — SqliteStorage
    // is Send but rusqlite::Connection is !Sync, so the daemon hands over a
    // SharedStorage (Mutex<SqliteStorage>) which is Send+Sync; upgrade: a
    // connection-pool handle type if web contention ever shows up.
    pub storage: std::sync::Arc<dyn Storage + Send + Sync>,
}

/// Run the `service` profile to completion (blocks until shutdown).
///
/// # Errors
/// See [`DaemonError`].
pub fn run_service(config: Config) -> Result<(), DaemonError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let handle = ServiceParts::start(config).await?;
        wait_for_shutdown_signal().await;
        handle.shutdown().await
    })
}

/// Shared handle to the sqlite store: `SqliteStorage` is `Send` but not
/// `Sync` (rusqlite connection), so the web side's
/// `Arc<dyn Storage + Send + Sync>` gets this mutex wrapper; the scheduler
/// loop holds a clone of the same inner `Arc<Mutex<_>>`.
#[derive(Clone)]
struct SharedStorage(Arc<Mutex<SqliteStorage>>);

impl SharedStorage {
    fn new(storage: SqliteStorage) -> Self {
        Self(Arc::new(Mutex::new(storage)))
    }

    fn with<R>(
        &self,
        f: impl FnOnce(&mut SqliteStorage) -> Result<R, StorageError>,
    ) -> Result<R, StorageError> {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard)
    }
}

impl Storage for SharedStorage {
    fn list_groups(&self) -> Result<Vec<crate::contracts::schedule::BookmarkGroup>, StorageError> {
        self.with(|s| s.list_groups())
    }

    fn upsert_group(
        &mut self,
        group: &crate::contracts::schedule::BookmarkGroup,
    ) -> Result<crate::contracts::schedule::BookmarkGroup, StorageError> {
        self.with(|s| s.upsert_group(group))
    }

    fn delete_group(&mut self, id: i64) -> Result<(), StorageError> {
        self.with(|s| s.delete_group(id))
    }

    fn list_bookmarks(
        &self,
        group: Option<i64>,
    ) -> Result<Vec<crate::contracts::schedule::Bookmark>, StorageError> {
        self.with(|s| s.list_bookmarks(group))
    }

    fn upsert_bookmark(
        &mut self,
        bookmark: &crate::contracts::schedule::Bookmark,
    ) -> Result<crate::contracts::schedule::Bookmark, StorageError> {
        self.with(|s| s.upsert_bookmark(bookmark))
    }

    fn delete_bookmark(&mut self, id: i64) -> Result<(), StorageError> {
        self.with(|s| s.delete_bookmark(id))
    }

    fn move_bookmark(
        &mut self,
        id: i64,
        group: Option<i64>,
        ordering: i64,
    ) -> Result<(), StorageError> {
        self.with(|s| s.move_bookmark(id, group, ordering))
    }

    fn list_schedules(&self) -> Result<Vec<Schedule>, StorageError> {
        self.with(|s| s.list_schedules())
    }

    fn upsert_schedule(&mut self, schedule: &Schedule) -> Result<Schedule, StorageError> {
        self.with(|s| s.upsert_schedule(schedule))
    }

    fn delete_schedule(&mut self, id: i64) -> Result<(), StorageError> {
        self.with(|s| s.delete_schedule(id))
    }

    fn append_refresh_log(
        &mut self,
        log: &crate::contracts::schedule::RefreshLog,
    ) -> Result<i64, StorageError> {
        self.with(|s| s.append_refresh_log(log))
    }

    fn close(&mut self) -> Result<(), StorageError> {
        self.with(Storage::close)
    }
}

/// Watchdog notifier seam: systemd `WATCHDOG=1` on linux, no-op elsewhere.
pub trait Watchdog: Send + Sync {
    fn ping(&self);
}

/// Production watchdog notifier. On linux it sends `WATCHDOG=1` via
/// `sd_notify`; on other hosts (and when `NOTIFY_SOCKET` is unset) it is a
/// no-op.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemdWatchdog;

impl Watchdog for SystemdWatchdog {
    fn ping(&self) {
        #[cfg(target_os = "linux")]
        {
            // `NotifyState::Watchdog` formats as "WATCHDOG=1"; the crate returns
            // Ok(()) when NOTIFY_SOCKET is unset.
            let _ = sd_notify::notify(&[sd_notify::NotifyState::Watchdog]);
        }
    }
}

/// Adapter so the scheduler loop can hold an `Arc<dyn Transport + Send + Sync>`
/// and hand `&dyn Transport` to `Pipeline::tick`.
struct SharedTransport(Arc<dyn Transport + Send + Sync>);

impl Transport for SharedTransport {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, TransportError> {
        self.0.fetch(url)
    }
}

struct LoopState {
    config: Config,
    storage: SharedStorage,
    display: DisplayHandle,
    transport: SharedTransport,
    watchdog: Arc<dyn Watchdog>,
    pings: Arc<AtomicU64>,
}

/// Non-blocking service assembly: splits startup from the blocking wait so
/// tests can start/stop the daemon without owning the process lifetime.
pub struct ServiceParts;

/// Running service handles (loop, web server, watchdog, display actor).
pub struct ServiceHandle {
    shutdown_tx: watch::Sender<bool>,
    manual_tx: mpsc::Sender<()>,
    loop_thread: std::thread::JoinHandle<Result<(), DaemonError>>,
    web_task: JoinHandle<()>,
    watchdog_task: Option<JoinHandle<()>>,
    display: DisplayHandle,
    web_addr: std::net::SocketAddr,
    watchdog_pings: Arc<AtomicU64>,
}

impl ServiceParts {
    /// Start the service profile with the live HTTP transport.
    ///
    /// # Errors
    /// See [`DaemonError`].
    pub async fn start(config: Config) -> Result<ServiceHandle, DaemonError> {
        let transport: Arc<dyn Transport + Send + Sync> =
            Arc::new(UreqTransport::new(DEFAULT_USER_AGENT, DEFAULT_TIMEOUT));
        Self::start_with(config, transport, Arc::new(SystemdWatchdog)).await
    }

    /// Start the service profile with injected transport + watchdog (tests).
    ///
    /// # Errors
    /// See [`DaemonError`].
    pub async fn start_with(
        config: Config,
        transport: Arc<dyn Transport + Send + Sync>,
        watchdog: Arc<dyn Watchdog>,
    ) -> Result<ServiceHandle, DaemonError> {
        let storage_dir = PathBuf::from(&config.paths.storage_dir);
        std::fs::create_dir_all(&storage_dir)?;
        let sqlite = SqliteStorage::open(storage_dir.join("paper-eta.db"))?;
        let shared = SharedStorage::new(sqlite);

        let bind = format!("{}:{}", config.web.bind_address, config.web.port);
        let listener = TcpListener::bind(&bind)
            .await
            .map_err(|source| DaemonError::Bind {
                addr: bind.clone(),
                source,
            })?;
        let web_addr = listener.local_addr()?;

        let backend = build_backend(&config, &storage_dir)?;
        let display = spawn_display_actor(backend, ActorConfig::sidecar(&storage_dir))?;

        let scheduler_alive = Arc::new(AtomicBool::new(true));
        let watchdog_pings = Arc::new(AtomicU64::new(0));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (manual_tx, manual_rx) = mpsc::channel::<()>(4);

        let watchdog_task = spawn_watchdog_pinger(
            Arc::clone(&watchdog),
            Arc::clone(&watchdog_pings),
            shutdown_rx.clone(),
        );

        let storage_dyn: Arc<dyn Storage + Send + Sync> = Arc::new(shared.clone());
        let deps = WebDeps {
            display: display.clone(),
            // The frozen WebDeps takes Scheduler by value; the loop keeps its
            // own stateful instance (clock gate + next-fire map).
            scheduler: Scheduler::new(),
            storage: storage_dyn,
        };
        let router = match crate::web::app(deps) {
            Ok(router) => router,
            Err(err) => {
                // shortcut: /healthz-only fallback while web::app() is a stub;
                // upgrade: drop once the web app is always Ok and mounts
                // /healthz itself.
                eprintln!("daemon: web app unavailable ({err}); serving /healthz only");
                healthz_router(display.clone(), Arc::clone(&scheduler_alive))
            }
        };
        let mut web_shutdown = shutdown_rx.clone();
        let web_task = tokio::spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(async move {
                shutdown_requested(&mut web_shutdown).await;
            });
            if let Err(err) = server.await {
                eprintln!("daemon: web server error: {err}");
            }
        });

        let state = LoopState {
            config,
            storage: shared,
            display: display.clone(),
            transport: SharedTransport(transport),
            watchdog,
            pings: Arc::clone(&watchdog_pings),
        };
        let loop_thread = std::thread::Builder::new()
            .name("paper-eta-scheduler".into())
            // Pipeline::tick takes &mut dyn Storage / &dyn Transport without
            // Send+Sync bounds, so its future is !Send; the loop runs on a
            // dedicated OS thread with a current-thread runtime.
            .spawn(move || -> Result<(), DaemonError> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                runtime.block_on(scheduler_loop(
                    state,
                    shutdown_rx,
                    manual_rx,
                    scheduler_alive,
                ))
            })
            .map_err(|err| DaemonError::Task(err.to_string()))?;

        Ok(ServiceHandle {
            shutdown_tx,
            manual_tx,
            loop_thread,
            web_task,
            watchdog_task,
            display,
            web_addr,
            watchdog_pings,
        })
    }
}

impl ServiceHandle {
    /// Bound web address (useful when `web.port = 0` in tests).
    #[must_use]
    pub fn web_addr(&self) -> std::net::SocketAddr {
        self.web_addr
    }

    /// Display actor handle (liveness checks / tests).
    #[must_use]
    pub fn display(&self) -> DisplayHandle {
        self.display.clone()
    }

    /// Total watchdog pings issued so far (loop ticks + periodic pinger).
    #[must_use]
    pub fn watchdog_pings(&self) -> u64 {
        self.watchdog_pings.load(Ordering::Relaxed)
    }

    /// Ask the loop to tick every enabled schedule now (manual refresh).
    ///
    /// # Errors
    /// [`DaemonError::Task`] when the scheduler loop is gone.
    pub async fn manual_refresh(&self) -> Result<(), DaemonError> {
        self.manual_tx
            .send(())
            .await
            .map_err(|_| DaemonError::Task("scheduler loop stopped".into()))
    }

    /// Graceful stop: signal the loop and web server, wait for the display
    /// actor to drain/clear/sleep and storage to close.
    ///
    /// # Errors
    /// Loop/shutdown errors (the display actor is always shut down first).
    pub async fn shutdown(self) -> Result<(), DaemonError> {
        let ServiceHandle {
            shutdown_tx,
            manual_tx: _,
            loop_thread,
            web_task,
            watchdog_task,
            display: _,
            web_addr: _,
            watchdog_pings: _,
        } = self;
        let _ = shutdown_tx.send(true);
        let loop_result = match tokio::task::spawn_blocking(move || loop_thread.join()).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(DaemonError::Task("scheduler loop panicked".into())),
            Err(err) => Err(DaemonError::Task(err.to_string())),
        };
        if let Some(task) = watchdog_task {
            let _ = task.await;
        }
        let _ = web_task.await;
        loop_result
    }
}

async fn shutdown_requested(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    let _ = rx.changed().await;
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut term) = term {
                    term.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn scheduler_loop(
    mut state: LoopState,
    mut shutdown_rx: watch::Receiver<bool>,
    mut manual_rx: mpsc::Receiver<()>,
    scheduler_alive: Arc<AtomicBool>,
) -> Result<(), DaemonError> {
    let result = scheduler_loop_inner(&mut state, &mut shutdown_rx, &mut manual_rx).await;
    if let Err(err) = &result {
        eprintln!("daemon: scheduler loop exited with error: {err}");
    }
    scheduler_alive.store(false, Ordering::Relaxed);
    // Never leave the panel awake on the way out (spec §5).
    state.display.shutdown().await;
    let close_result = state.storage.close();
    result?;
    close_result?;
    Ok(())
}

async fn scheduler_loop_inner(
    state: &mut LoopState,
    shutdown_rx: &mut watch::Receiver<bool>,
    manual_rx: &mut mpsc::Receiver<()>,
) -> Result<(), DaemonError> {
    let descriptor = find_panel(&state.config.panel.id)
        .ok_or_else(|| {
            DaemonError::Config(format!("unknown panel id {:?}", state.config.panel.id))
        })?
        .clone();
    let eta_locale = parse_locale(&state.config.locale.eta_locale)?;
    let screen_dump_dir = PathBuf::from(&state.config.paths.screen_dump_dir);
    let mut pipeline = Pipeline::new(PipelineConfig {
        panel: descriptor,
        rotation: state.config.panel.rotation,
        eta_locale,
        storage_dir: PathBuf::from(&state.config.paths.storage_dir),
    });
    let mut planner = Scheduler::new();
    let clock = SystemClock;
    loop {
        let schedules = state.storage.list_schedules()?;
        let now = clock.system_now();
        let plan = match planner.observe(now, clock.monotonic_now(), &schedules) {
            Ok(plan) => plan,
            Err(err) => {
                eprintln!("daemon: scheduler error: {err}");
                TickPlan::Fire(Vec::new())
            }
        };
        let (ids, unsane) = match plan {
            TickPlan::Unsane => (Vec::new(), true),
            TickPlan::Resync(ids) | TickPlan::Fire(ids) => (ids, false),
        };
        for id in ids {
            if let Some(schedule) = schedules.iter().find(|s| s.id == id) {
                tick_schedule(schedule, &mut pipeline, state, &clock, &screen_dump_dir).await;
            }
        }
        let wait = if unsane {
            Duration::from_secs(5)
        } else {
            next_wait(&schedules, clock.system_now())
        };
        tokio::select! {
            () = shutdown_requested(shutdown_rx) => break,
            Some(()) = manual_rx.recv() => {
                let schedules = state.storage.list_schedules()?;
                for schedule in schedules.iter().filter(|s| s.enabled) {
                    tick_schedule(schedule, &mut pipeline, state, &clock, &screen_dump_dir).await;
                }
            }
            () = tokio::time::sleep(wait) => {}
        }
    }
    Ok(())
}

async fn tick_schedule(
    schedule: &Schedule,
    pipeline: &mut Pipeline,
    state: &mut LoopState,
    clock: &dyn TimeSource,
    screen_dump_dir: &Path,
) {
    match pipeline
        .tick(
            schedule,
            &mut state.storage,
            &state.transport,
            &state.display,
            clock,
        )
        .await
    {
        Ok(TickOutcome::ClockUnsane) => {}
        Ok(TickOutcome::Rendered { schedule_id, .. }) => {
            if matches!(state.display.state().last_result, Some(Ok(())))
                && let Some(frame) = state.display.retained_frame()
                && let Err(err) = write_screen_dump(screen_dump_dir, Some(schedule_id), &frame)
            {
                eprintln!("daemon: screen dump failed: {err}");
            }
        }
        Err(err) => {
            eprintln!("daemon: tick for schedule {} failed: {err}", schedule.id);
        }
    }
    state.watchdog.ping();
    state.pings.fetch_add(1, Ordering::Relaxed);
    if let Err(err) = state.display.send(DisplayCommand::Sleep).await {
        eprintln!("daemon: panel sleep failed: {err}");
    }
}

/// Max idle wait between scheduler observations (picks up clock jumps and
/// schedule edits from the web lane).
const SCHEDULER_POLL: Duration = Duration::from_secs(30);

fn next_wait(schedules: &[Schedule], now: SystemTime) -> Duration {
    let mut best = SCHEDULER_POLL;
    for schedule in schedules.iter().filter(|s| s.enabled) {
        if let Ok(at) = next_fire(&schedule.cron, now) {
            let wait = at.duration_since(now).unwrap_or(Duration::ZERO);
            if wait < best {
                best = wait;
            }
        }
    }
    best.max(Duration::from_millis(100))
}

fn parse_locale(text: &str) -> Result<Locale, DaemonError> {
    match text.to_ascii_lowercase().as_str() {
        "en" => Ok(Locale::En),
        "zh_hant_hk" | "zh-hant-hk" | "zh" => Ok(Locale::ZhHantHk),
        other => Err(DaemonError::Config(format!("unknown eta_locale {other:?}"))),
    }
}

fn build_backend(
    config: &Config,
    storage_dir: &Path,
) -> Result<Box<dyn PanelBackend + Send>, DaemonError> {
    #[cfg(target_os = "linux")]
    if !config.panel.dry_run {
        let desc = find_panel(&config.panel.id)
            .ok_or_else(|| DaemonError::Panel(format!("unknown panel id {:?}", config.panel.id)))?;
        return spi_backend(desc);
    }
    let emu_dir = storage_dir.join("emu");
    let reason = if config.panel.dry_run {
        "dry_run"
    } else {
        "non-linux host"
    };
    eprintln!(
        "daemon: emulator backend at {} ({reason}); no SPI writes",
        emu_dir.display()
    );
    let emu = EmuBackend::new(emu_dir, &config.panel.id)
        .map_err(|e| DaemonError::Panel(e.to_string()))?;
    Ok(Box::new(emu))
}

#[cfg(target_os = "linux")]
fn spi_backend(
    desc: &crate::contracts::panel::PanelDescriptor,
) -> Result<Box<dyn PanelBackend + Send>, DaemonError> {
    use crate::panel::drivers::epd1in02::Epd1in02;
    use crate::panel::drivers::epd1in54::Epd1in54;
    use crate::panel::drivers::epd1in54_v2::Epd1in54V2;
    use crate::panel::drivers::epd3in7::Epd3in7;
    use crate::panel::drivers::epd4in2b_v2::Epd4in2bV2;
    let hal =
        crate::panel::spi::SpiHal::open(desc).map_err(|e| DaemonError::Panel(e.to_string()))?;
    let backend: Box<dyn PanelBackend + Send> = match desc.id.0.as_str() {
        "epd1in02" => Box::new(Epd1in02::new(hal)),
        "epd1in54" => Box::new(Epd1in54::new(hal)),
        "epd1in54_V2" => Box::new(Epd1in54V2::new(hal)),
        "epd3in7" => Box::new(Epd3in7::new(hal)),
        "epd4in2b_V2" => Box::new(Epd4in2bV2::new(hal)),
        other => {
            return Err(DaemonError::Panel(format!(
                "no SPI driver wired for panel {other:?}"
            )));
        }
    };
    Ok(backend)
}

fn spawn_watchdog_pinger(
    watchdog: Arc<dyn Watchdog>,
    pings: Arc<AtomicU64>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    // systemd exports WATCHDOG_USEC to the service; ping at half the timeout.
    let usec: u64 = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
    if usec == 0 {
        return None;
    }
    let interval = Duration::from_micros((usec / 2).max(1000));
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    watchdog.ping();
                    pings.fetch_add(1, Ordering::Relaxed);
                }
                () = shutdown_requested(&mut shutdown_rx) => break,
            }
        }
    }))
}

#[derive(Clone)]
struct HealthzState {
    display: DisplayHandle,
    scheduler_alive: Arc<AtomicBool>,
}

/// Liveness check: `Probe` does not write pixels (backend contract), so it is
/// a cheap actor-alive test; a stopped actor drops its receiver -> Err.
async fn healthz_handler(State(state): State<HealthzState>) -> axum::Json<Healthz> {
    let scheduler_live = state.scheduler_alive.load(Ordering::Relaxed);
    let panel_live = state.display.send(DisplayCommand::Probe).await.is_ok();
    axum::Json(Healthz {
        scheduler_live,
        panel_live,
    })
}

fn healthz_router(display: DisplayHandle, scheduler_alive: Arc<AtomicBool>) -> Router {
    Router::new()
        .route("/healthz", axum::routing::get(healthz_handler))
        .with_state(HealthzState {
            display,
            scheduler_alive,
        })
}

fn write_screen_dump(
    dir: &Path,
    schedule_id: Option<i64>,
    frame: &crate::contracts::frame::RenderFrame,
) -> Result<(), DaemonError> {
    std::fs::create_dir_all(dir)?;
    let name = schedule_id.map_or_else(|| "manual".to_owned(), |id| id.to_string());
    let path = dir.join(format!("{name}.png"));
    let channel = frame
        .channels()
        .into_iter()
        .next()
        .ok_or_else(|| DaemonError::Png {
            path: path.clone(),
            message: "frame has no channels".into(),
        })?;
    let bits = frame.packed(channel).map_err(|e| DaemonError::Png {
        path: path.clone(),
        message: e.to_string(),
    })?;
    write_plane_png(&path, frame.width(), frame.height(), bits)
}

/// Write one packed MSB-first plane as a 1-bit grayscale PNG. Plane bits are
/// 1 = ink, PNG 1-bit grayscale is 0 = black / 1 = white, so invert each byte
/// (pad bits invert from 0 to 1 = white, which is what the margin should be).
///
/// # Errors
/// [`DaemonError::Png`] when the file cannot be created or encoded.
pub fn write_plane_png(
    path: &Path,
    width: u16,
    height: u16,
    bits: &[u8],
) -> Result<(), DaemonError> {
    let png_err = |e: &dyn std::fmt::Display| DaemonError::Png {
        path: path.to_path_buf(),
        message: e.to_string(),
    };
    let file = std::fs::File::create(path).map_err(|e| png_err(&e))?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        u32::from(width),
        u32::from(height),
    );
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::One);
    let mut writer = encoder.write_header().map_err(|e| png_err(&e))?;
    let inverted: Vec<u8> = bits.iter().map(|b| !b).collect();
    writer
        .write_image_data(&inverted)
        .map_err(|e| png_err(&e))?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonError {
    #[error("daemon assembly not yet implemented (M4 daemon lane)")]
    NotImplemented,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("pipeline error: {0}")]
    Pipeline(#[from] crate::pipeline::PipelineError),
    #[error("scheduler error: {0}")]
    Scheduler(#[from] crate::scheduler::SchedulerError),
    #[error("display error: {0}")]
    Display(#[from] crate::display::DisplayError),
    #[error("panel error: {0}")]
    Panel(String),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("failed to bind web server to {addr}: {source}")]
    Bind {
        addr: String,
        #[source]
        source: std::io::Error,
    },
    #[error("png write failed for {path}: {message}")]
    Png { path: PathBuf, message: String },
    #[error("daemon task failed: {0}")]
    Task(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;
    use crate::contracts::eta::{EtaFormat, Transport as Agency};
    use crate::contracts::schedule::{
        AspectClass, Bookmark, BookmarkGroup, BookmarkKey, Layout, Schedule,
    };
    use std::net::SocketAddr;

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "paper-eta-daemon-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("providers")
    }

    fn test_config(dir: &Path) -> Config {
        let mut cfg: Config = toml::from_str("").unwrap();
        cfg.profile = Profile::Dev;
        cfg.panel.id = "epd3in7".into();
        cfg.panel.dry_run = true;
        cfg.paths.storage_dir = dir.join("storage").display().to_string();
        cfg.paths.screen_dump_dir = dir.join("screen_dumps").display().to_string();
        cfg.web.bind_address = "127.0.0.1".into();
        cfg.web.port = 0;
        cfg
    }

    fn seed_db(config: &Config) -> i64 {
        let dir = PathBuf::from(&config.paths.storage_dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut storage = SqliteStorage::open(dir.join("paper-eta.db")).unwrap();
        let group = storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Morning commute".into(),
            })
            .unwrap();
        storage
            .upsert_bookmark(&Bookmark {
                id: 0,
                group_id: Some(group.id),
                key: BookmarkKey {
                    transport: Agency::Kmb,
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
            })
            .unwrap();
        let schedule = storage
            .upsert_schedule(&Schedule {
                id: 0,
                cron: "*/2 * * * *".into(),
                name: Some("Every 2 minutes".into()),
                group_id: Some(group.id),
                eta_format: EtaFormat::Mixed,
                // storage::sqlite currently rejects NULL layout (Auto) on read;
                // seed an explicit canonical layout until the storage lane fixes it.
                layout: Layout::Canonical {
                    class: AspectClass::Wide,
                    format: EtaFormat::Mixed,
                },
                is_partial: false,
                partial_cycle: 1,
                enabled: true,
                created_at: None,
                updated_at: None,
            })
            .unwrap();
        storage.close().unwrap();
        schedule.id
    }

    fn replay_transport() -> Arc<dyn Transport + Send + Sync> {
        let replay =
            crate::pipeline::replay_transport_from_provider_fixtures(&fixtures_dir()).unwrap();
        Arc::new(replay)
    }

    async fn wait_until(mut check: impl FnMut() -> bool) {
        for _ in 0..100 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("condition not met within 5s");
    }

    fn http_get(addr: SocketAddr, path: &str) -> std::io::Result<String> {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr)?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response)
    }

    #[tokio::test]
    async fn service_boots_healthz_reports_both_live_and_shutdown_is_clean() {
        let dir = temp_dir("healthz");
        let config = test_config(&dir);
        seed_db(&config);
        let handle =
            ServiceParts::start_with(config, replay_transport(), Arc::new(SystemdWatchdog))
                .await
                .unwrap();
        let addr = handle.web_addr();
        let response = tokio::task::spawn_blocking(move || http_get(addr, "/healthz"))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains("\"scheduler_live\":true"),
            "scheduler live bit: {response}"
        );
        assert!(
            response.contains("\"panel_live\":true"),
            "panel live bit: {response}"
        );

        let display = handle.display();
        handle.shutdown().await.unwrap();
        assert!(
            display.send(DisplayCommand::Probe).await.is_err(),
            "display actor stopped after shutdown"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn screen_dump_written_and_overwritten_on_second_tick() {
        let dir = temp_dir("dumps");
        let config = test_config(&dir);
        let schedule_id = seed_db(&config);
        let handle = ServiceParts::start_with(
            config.clone(),
            replay_transport(),
            Arc::new(SystemdWatchdog),
        )
        .await
        .unwrap();
        let dump = PathBuf::from(&config.paths.screen_dump_dir).join(format!("{schedule_id}.png"));
        wait_until(|| dump.is_file()).await;
        let first_bytes = std::fs::read(&dump).unwrap();
        let first_modified = std::fs::metadata(&dump).unwrap().modified().unwrap();
        wait_until(|| handle.watchdog_pings() >= 1).await;

        // Change the schedule layout so the second render differs.
        let db = PathBuf::from(&config.paths.storage_dir).join("paper-eta.db");
        let mut storage = SqliteStorage::open(&db).unwrap();
        let mut schedule = storage
            .list_schedules()
            .unwrap()
            .into_iter()
            .find(|s| s.id == schedule_id)
            .unwrap();
        schedule.layout = Layout::Canonical {
            class: AspectClass::Wide,
            format: EtaFormat::Relative,
        };
        storage.upsert_schedule(&schedule).unwrap();
        storage.close().unwrap();

        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.manual_refresh().await.unwrap();
        wait_until(|| {
            std::fs::metadata(&dump)
                .ok()
                .and_then(|m| m.modified().ok())
                .is_some_and(|m| m > first_modified)
        })
        .await;
        let second_bytes = std::fs::read(&dump).unwrap();
        assert_ne!(
            first_bytes, second_bytes,
            "second tick overwrites the same dump path with the new frame"
        );
        assert!(
            handle.watchdog_pings() >= 2,
            "watchdog ping counter increments per tick"
        );
        handle.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watchdog_noop_ping_is_safe_off_linux() {
        let watchdog = SystemdWatchdog;
        watchdog.ping();
    }
}
