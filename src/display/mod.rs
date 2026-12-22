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

use std::sync::Arc;

use crate::contracts::frame::RenderFrame;
use crate::contracts::model::RenderModel;
use crate::contracts::schedule::Schedule;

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

/// RUNTIME LANE: replace with the real actor.
///
/// # Errors
/// Stub seam — see `DisplayError`.
pub fn spawn_display_actor() -> Result<DisplayHandle, DisplayError> {
    Err(DisplayError::NotImplemented)
}

/// Handle for sending commands (clone-able, Send).
#[derive(Debug, Clone)]
pub struct DisplayHandle {
    _private: (),
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DisplayError {
    #[error("display actor not yet implemented (M3 runtime lane)")]
    NotImplemented,
}
