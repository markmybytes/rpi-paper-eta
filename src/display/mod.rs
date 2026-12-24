//! Display runtime actor (T3.2, spec §4/§5): the sole owner of the panel
//! backend. Mailbox commands from web + scheduler, no shared locks.
//! RUNTIME LANE owns this file.
//!
//! Frozen command set (spec §4):
//! - `Render(frame)`: finish in-flight work first, then swap retained
//!   frame; persists last-frame hash for crash-loop dedupe (spec §5).
//! - `Sleep` / `Clear` / `Probe`: as the spec says.
//! - `Shutdown`: SIGTERM path — stop accepting commands, finish in-flight
//!   render, then optional Clear+Sleep (never SIGKILL mid-SPI).
//!
//! # Crash-loop dedupe (spec §5)
//! The last rendered frame hash survives restarts (see [`FrameHashStore`]).
//! If the first `Render` of a boot carries the persisted hash and arrives
//! within [`DEFAULT_BOOT_GRACE`], the panel write is skipped: a watchdog
//! restart storm cannot chew through the panel's ~10k full-refresh rating.
//!
//! # Partial cycle (spec §5)
//! Per schedule: after a schedule switch the first render is full; with
//! `partial_cycle = N` each cycle is N-1 partials followed by one full.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};

use crate::contracts::frame::RenderFrame;
use crate::contracts::model::RenderModel;
use crate::contracts::panel::PanelId;
use crate::contracts::schedule::Schedule;
use crate::panel::{PanelBackend, PanelError};

/// Boot window inside which a persisted-hash hit is treated as a
/// crash-loop restart (watchdog restarts quickly; a deliberate later render
/// after a long healthy boot should repaint).
pub const DEFAULT_BOOT_GRACE: Duration = Duration::from_secs(300);

/// One command to the panel owner.
#[derive(Debug)]
pub enum DisplayCommand {
    Render(Arc<RenderFrame>),
    Clear,
    Sleep,
    Probe,
    /// Graceful stop (SIGTERM): drain, finish, sleep.
    Shutdown,
}

/// Which schedule tick is asking for this render (for the refresh log).
#[derive(Debug, Clone)]
pub struct TickContext {
    pub schedule: Schedule,
    pub model: RenderModel,
    pub is_partial: bool,
}

/// Which panel refresh path was used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RefreshKind {
    Full,
    Partial,
}

/// State surface web/health read (single writer: the actor).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisplayState {
    pub last_frame_hash: Option<u64>,
    pub last_result: Option<Result<(), String>>,
    pub panel_id: Option<PanelId>,
    pub last_refresh_kind: Option<RefreshKind>,
    pub error_count: u64,
    pub dedupe_hits: u64,
}

/// Persisted last-frame-hash seam (crash-loop dedupe).
///
/// shortcut: the frozen `Storage` trait has no last-frame-hash slot, so
/// production uses a one-line sidecar `<storage>/last_frame_hash`; upgrade
/// to a storage kv/meta row when the storage lane adds one.
pub trait FrameHashStore: Send {
    fn load_last_frame_hash(&self) -> Option<u64>;
    fn save_last_frame_hash(&mut self, hash: u64);
}

/// Sidecar-file implementation of [`FrameHashStore`].
#[derive(Debug, Clone)]
pub struct FileFrameHashStore {
    path: PathBuf,
}

impl FileFrameHashStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl FrameHashStore for FileFrameHashStore {
    fn load_last_frame_hash(&self) -> Option<u64> {
        std::fs::read_to_string(&self.path)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
    }

    fn save_last_frame_hash(&mut self, hash: u64) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&self.path, hash.to_string());
    }
}

/// Startup parameters for the actor (hash store + boot grace).
pub struct ActorConfig {
    pub hash_store: Box<dyn FrameHashStore>,
    pub boot_grace: Duration,
}

impl ActorConfig {
    /// Default production wiring: sidecar store at `storage_dir/last_frame_hash`.
    #[must_use]
    pub fn sidecar(storage_dir: &std::path::Path) -> Self {
        Self {
            hash_store: Box::new(FileFrameHashStore::new(storage_dir.join("last_frame_hash"))),
            boot_grace: DEFAULT_BOOT_GRACE,
        }
    }
}

/// Spawn the display actor owning `backend`.
///
/// # Errors
/// Returns [`DisplayError`] only when the actor task cannot be started.
pub fn spawn_display_actor(
    backend: Box<dyn PanelBackend + Send>,
    config: ActorConfig,
) -> Result<DisplayHandle, DisplayError> {
    let (tx, rx) = mpsc::channel(32);
    let state = Arc::new(RwLock::new(DisplayState::default()));
    let retained = Arc::new(RwLock::new(None));
    let actor = Actor {
        backend: Some(backend),
        hash_store: config.hash_store,
        persisted_hash: None,
        boot_started: Instant::now(),
        boot_grace: config.boot_grace,
        wrote_this_boot: false,
        last_schedule: None,
        consecutive_partials: 0,
        state: Arc::clone(&state),
        retained: Arc::clone(&retained),
    };
    tokio::spawn(actor.run(rx));
    Ok(DisplayHandle {
        tx,
        state,
        retained,
    })
}

/// Handle for sending commands (clone-able, Send).
#[derive(Debug, Clone)]
pub struct DisplayHandle {
    tx: mpsc::Sender<Envelope>,
    state: Arc<RwLock<DisplayState>>,
    retained: Arc<RwLock<Option<Arc<RenderFrame>>>>,
}

impl DisplayHandle {
    /// Send one command without waiting for completion.
    ///
    /// # Errors
    /// [`DisplayError::ActorStopped`] when the actor is gone.
    pub async fn send(&self, cmd: DisplayCommand) -> Result<(), DisplayError> {
        self.tx
            .send(Envelope {
                msg: Msg::Command(cmd),
                ack: None,
            })
            .await
            .map_err(|_| DisplayError::ActorStopped)
    }

    /// Render a frame (full refresh path) and wait until the panel op ends.
    ///
    /// # Errors
    /// [`DisplayError::ActorStopped`] when the actor is gone.
    pub async fn render(&self, frame: Arc<RenderFrame>) -> Result<(), DisplayError> {
        let ack = self
            .send_with_ack(Msg::Command(DisplayCommand::Render(frame)))
            .await?;
        ack.await.map_err(|_| DisplayError::ActorStopped)
    }

    /// Render a schedule tick; the actor decides full vs partial using the
    /// partial-cycle counter.
    ///
    /// # Errors
    /// [`DisplayError::ActorStopped`] when the actor is gone.
    pub async fn render_tick(
        &self,
        frame: Arc<RenderFrame>,
        ctx: &TickContext,
    ) -> Result<(), DisplayError> {
        let msg = Msg::TickRender {
            frame,
            schedule_id: ctx.schedule.id,
            is_partial: ctx.is_partial,
            partial_cycle: ctx.schedule.partial_cycle,
        };
        let ack = self.send_with_ack(msg).await?;
        ack.await.map_err(|_| DisplayError::ActorStopped)
    }

    /// Graceful stop: drain queued commands, finish, Clear+Sleep, exit.
    /// Waits until the actor has finished the shutdown sequence.
    pub async fn shutdown(&self) {
        if let Ok(ack) = self
            .send_with_ack(Msg::Command(DisplayCommand::Shutdown))
            .await
        {
            let _ = ack.await;
        }
        self.tx.closed().await;
    }

    #[must_use]
    pub fn state(&self) -> DisplayState {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn retained_frame_hash(&self) -> Option<u64> {
        self.state().last_frame_hash
    }

    /// Retained frame for web preview / screen dumps (M4 reads deeper).
    #[must_use]
    pub fn retained_frame(&self) -> Option<Arc<RenderFrame>> {
        self.retained
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn send_with_ack(&self, msg: Msg) -> Result<oneshot::Receiver<()>, DisplayError> {
        let (ack_tx, ack_rx) = oneshot::channel();
        self.tx
            .send(Envelope {
                msg,
                ack: Some(ack_tx),
            })
            .await
            .map_err(|_| DisplayError::ActorStopped)?;
        Ok(ack_rx)
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DisplayError {
    #[error("display actor is no longer running")]
    ActorStopped,
}

enum Msg {
    Command(DisplayCommand),
    TickRender {
        frame: Arc<RenderFrame>,
        schedule_id: i64,
        is_partial: bool,
        partial_cycle: u32,
    },
}

struct Envelope {
    msg: Msg,
    ack: Option<oneshot::Sender<()>>,
}

/// Pure partial-cycle arithmetic (spec §5).
///
/// Returns the refresh kind for this render and the new consecutive-partial
/// count: schedule switch forces full, then `partial_cycle = N` yields N-1
/// partials followed by one full refresh to control ghosting. `N <= 1` or
/// `is_partial == false` is always full.
#[must_use]
pub fn next_refresh_kind(
    schedule_id: i64,
    is_partial: bool,
    partial_cycle: u32,
    last_schedule: Option<i64>,
    consecutive_partials: u32,
) -> (RefreshKind, u32) {
    if last_schedule != Some(schedule_id) {
        return (RefreshKind::Full, 0);
    }
    if !is_partial || partial_cycle <= 1 {
        return (RefreshKind::Full, 0);
    }
    if consecutive_partials + 1 < partial_cycle {
        (RefreshKind::Partial, consecutive_partials + 1)
    } else {
        (RefreshKind::Full, 0)
    }
}

struct Actor {
    backend: Option<Box<dyn PanelBackend + Send>>,
    hash_store: Box<dyn FrameHashStore>,
    persisted_hash: Option<u64>,
    boot_started: Instant,
    boot_grace: Duration,
    wrote_this_boot: bool,
    last_schedule: Option<i64>,
    consecutive_partials: u32,
    state: Arc<RwLock<DisplayState>>,
    retained: Arc<RwLock<Option<Arc<RenderFrame>>>>,
}

fn flatten<T>(result: Result<Result<T, PanelError>, String>) -> Result<T, String> {
    match result {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(err.to_string()),
        Err(message) => Err(message),
    }
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::Receiver<Envelope>) {
        self.persisted_hash = self.hash_store.load_last_frame_hash();
        self.probe_best_effort().await;
        while let Some(env) = rx.recv().await {
            let mut stop = false;
            match env.msg {
                Msg::Command(DisplayCommand::Shutdown) => {
                    self.drain_and_sleep(&mut rx).await;
                    stop = true;
                }
                Msg::Command(DisplayCommand::Render(frame)) => {
                    self.handle_render(frame, RefreshKind::Full).await;
                }
                Msg::Command(DisplayCommand::Clear) => self.handle_clear().await,
                Msg::Command(DisplayCommand::Sleep) => self.handle_sleep().await,
                Msg::Command(DisplayCommand::Probe) => self.probe_best_effort().await,
                Msg::TickRender {
                    frame,
                    schedule_id,
                    is_partial,
                    partial_cycle,
                } => {
                    let (kind, count) = next_refresh_kind(
                        schedule_id,
                        is_partial,
                        partial_cycle,
                        self.last_schedule,
                        self.consecutive_partials,
                    );
                    self.last_schedule = Some(schedule_id);
                    self.consecutive_partials = count;
                    self.handle_render(frame, kind).await;
                }
            }
            if let Some(ack) = env.ack {
                let _ = ack.send(());
            }
            if stop {
                break;
            }
        }
    }

    async fn probe_best_effort(&mut self) {
        let result = flatten(self.offload(|backend| backend.probe()).await);
        match result {
            Ok(probe) => self.update(|s| {
                s.panel_id = Some(probe.id);
                s.last_result = Some(Ok(()));
            }),
            Err(message) => {
                self.update(|s| {
                    s.error_count += 1;
                    s.last_result = Some(Err(message));
                });
            }
        }
    }

    async fn handle_clear(&mut self) {
        let result = flatten(self.offload(|backend| backend.clear()).await);
        self.record_result(result, None);
    }

    async fn handle_sleep(&mut self) {
        let result = flatten(self.offload(|backend| backend.sleep()).await);
        self.record_result(result, None);
    }

    async fn handle_render(&mut self, frame: Arc<RenderFrame>, kind: RefreshKind) {
        let hash = frame.content_hash();
        let dedupe = !self.wrote_this_boot
            && self.persisted_hash == Some(hash)
            && self.boot_started.elapsed() <= self.boot_grace;
        if dedupe {
            self.wrote_this_boot = true;
            *self
                .retained
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(frame);
            self.update(|s| {
                s.last_frame_hash = Some(hash);
                s.last_result = Some(Ok(()));
                s.dedupe_hits += 1;
            });
            eprintln!(
                "display: retained-frame dedupe hit (hash {hash:#018x}), panel write skipped"
            );
            return;
        }
        let previous = self
            .retained
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut used_kind = kind;
        let first = if let (RefreshKind::Partial, Some(prev)) = (kind, previous) {
            let next = Arc::clone(&frame);
            self.offload(move |backend| backend.partial_refresh(&prev, &next))
                .await
        } else {
            let next = Arc::clone(&frame);
            self.offload(move |backend| backend.full_refresh(&next))
                .await
        };
        let result = match first {
            Ok(Ok(())) => Ok(()),
            Ok(Err(PanelError::NoPartial(_))) => {
                // Panel cannot do partial: fall back to full, keep panel painted.
                used_kind = RefreshKind::Full;
                let next = Arc::clone(&frame);
                flatten(
                    self.offload(move |backend| backend.full_refresh(&next))
                        .await,
                )
            }
            Ok(Err(err)) => Err(err.to_string()),
            Err(message) => Err(message),
        };
        match result {
            Ok(()) => {
                self.wrote_this_boot = true;
                self.persisted_hash = Some(hash);
                self.hash_store.save_last_frame_hash(hash);
                *self
                    .retained
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(frame);
                self.update(|s| {
                    s.last_frame_hash = Some(hash);
                    s.last_result = Some(Ok(()));
                    s.last_refresh_kind = Some(used_kind);
                });
            }
            Err(message) => {
                self.update(|s| {
                    s.error_count += 1;
                    s.last_result = Some(Err(message));
                    s.last_refresh_kind = Some(used_kind);
                });
            }
        }
    }

    async fn drain_and_sleep(&mut self, rx: &mut mpsc::Receiver<Envelope>) {
        rx.close();
        while rx.try_recv().is_ok() {}
        // Best-effort Clear+Sleep (spec §5): never leave the panel awake.
        let _ = flatten(self.offload(|backend| backend.clear()).await);
        let _ = flatten(self.offload(|backend| backend.sleep()).await);
    }

    fn record_result(&mut self, result: Result<(), String>, kind: Option<RefreshKind>) {
        match result {
            Ok(()) => self.update(|s| {
                s.last_result = Some(Ok(()));
                if let Some(k) = kind {
                    s.last_refresh_kind = Some(k);
                }
            }),
            Err(message) => self.update(|s| {
                s.error_count += 1;
                s.last_result = Some(Err(message));
            }),
        }
    }

    fn update(&self, f: impl FnOnce(&mut DisplayState)) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard);
    }

    /// Run one blocking backend operation off the async lane, moving the
    /// backend in and back out (single owner, no locks).
    async fn offload<T, F>(&mut self, op: F) -> Result<Result<T, PanelError>, String>
    where
        T: Send + 'static,
        F: FnOnce(&mut dyn PanelBackend) -> Result<T, PanelError> + Send + 'static,
    {
        let Some(mut backend) = self.backend.take() else {
            return Err("panel backend unavailable after a failed task".to_owned());
        };
        let joined = tokio::task::spawn_blocking(move || {
            let result = op(&mut *backend);
            (backend, result)
        })
        .await;
        match joined {
            Ok((backend, result)) => {
                self.backend = Some(backend);
                Ok(result)
            }
            Err(err) => Err(format!("panel task failed: {err}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::frame::Channel;
    use crate::contracts::panel::{PanelDescriptor, find_panel};
    use crate::panel::{PanelBackend, PanelError, PanelProbe};
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Recorder {
        ops: Vec<String>,
        partials: Vec<(u64, u64)>,
    }

    struct FakeBackend {
        descriptor: &'static PanelDescriptor,
        recorder: Arc<Mutex<Recorder>>,
        partial_supported: bool,
    }

    impl FakeBackend {
        fn new(partial_supported: bool) -> (Self, Arc<Mutex<Recorder>>) {
            let recorder = Arc::new(Mutex::new(Recorder::default()));
            (
                Self {
                    descriptor: find_panel("epd4in2b_V2").unwrap(),
                    recorder: Arc::clone(&recorder),
                    partial_supported,
                },
                recorder,
            )
        }
    }

    impl PanelBackend for FakeBackend {
        fn probe(&mut self) -> Result<PanelProbe, PanelError> {
            self.recorder.lock().unwrap().ops.push("probe".into());
            Ok(PanelProbe {
                id: self.descriptor.id.clone(),
                width: self.descriptor.width,
                height: self.descriptor.height,
                channels: self.descriptor.channels.clone(),
            })
        }

        fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
            if frame.width() != self.descriptor.width || frame.height() != self.descriptor.height {
                return Err(PanelError::GeometryMismatch {
                    panel: self.descriptor.id.clone(),
                    w: frame.width(),
                    h: frame.height(),
                });
            }
            self.recorder
                .lock()
                .unwrap()
                .ops
                .push(format!("full:{}", frame.content_hash()));
            Ok(())
        }

        fn partial_refresh(
            &mut self,
            previous: &RenderFrame,
            next: &RenderFrame,
        ) -> Result<(), PanelError> {
            if !self.partial_supported {
                return Err(PanelError::NoPartial(self.descriptor.id.clone()));
            }
            self.recorder.lock().unwrap().ops.push("partial".into());
            self.recorder
                .lock()
                .unwrap()
                .partials
                .push((previous.content_hash(), next.content_hash()));
            Ok(())
        }

        fn clear(&mut self) -> Result<(), PanelError> {
            self.recorder.lock().unwrap().ops.push("clear".into());
            Ok(())
        }

        fn sleep(&mut self) -> Result<(), PanelError> {
            self.recorder.lock().unwrap().ops.push("sleep".into());
            Ok(())
        }

        fn wake(&mut self) -> Result<(), PanelError> {
            self.recorder.lock().unwrap().ops.push("wake".into());
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct MemoryHashStore(Arc<Mutex<Option<u64>>>);

    impl FrameHashStore for MemoryHashStore {
        fn load_last_frame_hash(&self) -> Option<u64> {
            *self.0.lock().unwrap()
        }

        fn save_last_frame_hash(&mut self, hash: u64) {
            *self.0.lock().unwrap() = Some(hash);
        }
    }

    fn frame(inked: bool) -> Arc<RenderFrame> {
        let mut f = RenderFrame::new(400, 300, &[Channel::Black]).unwrap();
        if inked {
            f.set(Channel::Black, 10, 10, true).unwrap();
        }
        Arc::new(f)
    }

    fn config(store: MemoryHashStore) -> ActorConfig {
        ActorConfig {
            hash_store: Box::new(store),
            boot_grace: DEFAULT_BOOT_GRACE,
        }
    }

    fn tick_ctx(id: i64, cycle: u32) -> TickContext {
        use crate::contracts::eta::EtaFormat;
        use crate::contracts::model::Locale;
        use crate::contracts::schedule::Layout;
        TickContext {
            schedule: Schedule {
                id,
                cron: "* * * * *".into(),
                name: None,
                group_id: None,
                eta_format: EtaFormat::Mixed,
                layout: Layout::Auto,
                is_partial: true,
                partial_cycle: cycle,
                enabled: true,
                created_at: None,
                updated_at: None,
            },
            model: RenderModel::new(
                Locale::En,
                None,
                EtaFormat::Mixed,
                vec![],
                None,
                1,
                crate::contracts::model::TruncationPolicy::Clip,
            )
            .unwrap(),
            is_partial: true,
        }
    }

    #[tokio::test]
    async fn crash_restart_dedupes_same_frame_without_backend_write() {
        let f = frame(true);
        let hash = f.content_hash();
        // Previous process persisted the hash before dying.
        let store = MemoryHashStore::default();
        *store.0.lock().unwrap() = Some(hash);
        let (backend, recorder) = FakeBackend::new(false);
        let handle = spawn_display_actor(Box::new(backend), config(store)).unwrap();
        handle.render(Arc::clone(&f)).await.unwrap();
        {
            let rec = recorder.lock().unwrap();
            assert!(
                rec.ops.iter().all(|op| !op.starts_with("full:")),
                "dedupe hit must skip the panel write: {:?}",
                rec.ops
            );
        }
        assert_eq!(handle.state().dedupe_hits, 1);
        assert_eq!(handle.retained_frame_hash(), Some(hash));
        // A different frame is a real write.
        let other = frame(false);
        handle.render(other).await.unwrap();
        {
            let rec = recorder.lock().unwrap();
            assert!(rec.ops.iter().any(|op| op.starts_with("full:")));
        }
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_drains_queued_and_finishes_with_clear_sleep() {
        let store = MemoryHashStore::default();
        let (backend, recorder) = FakeBackend::new(false);
        let handle = spawn_display_actor(Box::new(backend), config(store)).unwrap();
        handle.render(frame(true)).await.unwrap();
        handle.send(DisplayCommand::Sleep).await.unwrap();
        handle.shutdown().await;
        {
            let rec = recorder.lock().unwrap();
            let tail: Vec<&str> = rec
                .ops
                .iter()
                .rev()
                .take(2)
                .rev()
                .map(String::as_str)
                .collect();
            assert_eq!(tail, vec!["clear", "sleep"], "shutdown ends Clear+Sleep");
        }
        // Channel closed: further sends fail instead of hanging.
        assert!(handle.send(DisplayCommand::Probe).await.is_err());
    }

    #[tokio::test]
    async fn partial_cycle_acts_on_backend_and_switch_forces_full() {
        let store = MemoryHashStore::default();
        let (backend, recorder) = FakeBackend::new(true);
        let handle = spawn_display_actor(Box::new(backend), config(store)).unwrap();
        let ctx = tick_ctx(1, 3);
        // Switch to schedule 1: first is full. Then 2 partials, then full.
        for _ in 0..5 {
            handle.render_tick(frame(true), &ctx).await.unwrap();
        }
        let kinds: Vec<String> = recorder
            .lock()
            .unwrap()
            .ops
            .iter()
            .filter(|op| op.starts_with("full:") || *op == "partial")
            .map(|op| {
                if op == "partial" {
                    "P".into()
                } else {
                    "F".into()
                }
            })
            .collect();
        assert_eq!(kinds, vec!["F", "P", "P", "F", "P"]);
        // Switch schedule id: counter resets, full first.
        let ctx2 = tick_ctx(2, 3);
        handle.render_tick(frame(false), &ctx2).await.unwrap();
        let last = recorder.lock().unwrap().ops.last().cloned().unwrap();
        assert!(
            last.starts_with("full:"),
            "schedule switch forces full: {last}"
        );
        handle.shutdown().await;
    }

    #[test]
    fn partial_cycle_arithmetic_pinned() {
        // Fresh schedule -> full.
        assert_eq!(
            next_refresh_kind(1, true, 3, None, 0),
            (RefreshKind::Full, 0)
        );
        // N=3: N-1=2 partials then full, repeating.
        let mut last = Some(1);
        let mut consecutive = 0;
        let mut kinds = Vec::new();
        for _ in 0..7 {
            let (kind, next_count) = next_refresh_kind(1, true, 3, last, consecutive);
            kinds.push(kind);
            last = Some(1);
            consecutive = next_count;
        }
        assert_eq!(
            kinds,
            vec![
                RefreshKind::Partial,
                RefreshKind::Partial,
                RefreshKind::Full,
                RefreshKind::Partial,
                RefreshKind::Partial,
                RefreshKind::Full,
                RefreshKind::Partial,
            ]
        );
        // N=1 and is_partial=false always full.
        assert_eq!(
            next_refresh_kind(1, true, 1, Some(1), 0),
            (RefreshKind::Full, 0)
        );
        assert_eq!(
            next_refresh_kind(1, false, 5, Some(1), 2),
            (RefreshKind::Full, 0)
        );
        // Switch resets counter.
        assert_eq!(
            next_refresh_kind(2, true, 5, Some(1), 3),
            (RefreshKind::Full, 0)
        );
    }

    #[tokio::test]
    async fn geometry_mismatch_is_recorded_not_panicking() {
        let store = MemoryHashStore::default();
        let (backend, _recorder) = FakeBackend::new(false);
        let handle = spawn_display_actor(Box::new(backend), config(store)).unwrap();
        let wrong = Arc::new(RenderFrame::new(10, 10, &[Channel::Black]).unwrap());
        handle.render(wrong).await.unwrap();
        let state = handle.state();
        assert_eq!(state.error_count, 1);
        assert!(state.last_result.unwrap().is_err());
        handle.shutdown().await;
    }
}
