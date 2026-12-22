//! Daemon assembly (M4, spec §4 profiles): the `service` profile —
//! config load, storage open, display actor, scheduler loop (clock
//! gated), axum web server, SIGTERM handling. The `dev` profile is the
//! CLI harness in `pipeline`/`main`.
//!
//! Frozen seam between the M4 lanes: the DAEMON lane owns this file;
//! the WEB lane owns `src/web/**` and receives the handles it needs via
//! `WebDeps`. Neither lane edits the other's files.

use crate::config::Config;
use crate::display::DisplayHandle;
use crate::scheduler::Scheduler;
use crate::storage::Storage;

/// Everything the web app needs from the running daemon. Wrap in an
/// `Arc` when multiple handlers need it.
pub struct WebDeps {
    pub display: DisplayHandle,
    pub scheduler: Scheduler,
    // shortcut: Arc<dyn Storage> requires Storage: Send+Sync — confirm the
    // sqlite backend already is before wiring; upgrade: a proper handle type.
    pub storage: std::sync::Arc<dyn Storage + Send + Sync>,
}

/// Run the `service` profile to completion (blocks until shutdown).
///
/// # Errors
/// See [`DaemonError`].
pub fn run_service(_config: Config) -> Result<(), DaemonError> {
    Err(DaemonError::NotImplemented)
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonError {
    #[error("daemon assembly not yet implemented (M4 daemon lane)")]
    NotImplemented,
}
