//! Panel layer (plan M3, spec §5): the compiled-in driver registry, the
//! `PanelBackend` trait, the rppal SPI backend (Linux only) and the
//! file-backed emulator backend. The display runtime actor is the sole
//! caller of any `PanelBackend`.
//!
//! Frozen seam between the M3 lanes: the DRIVERS lane owns `drivers/**`,
//! `emu.rs`, `spi.rs`; the RUNTIME lane owns `src/display/**` and
//! `src/scheduler.rs`. Neither lane edits this file after freeze.

pub mod drivers;
pub mod emu;
#[cfg(target_os = "linux")]
pub mod spi;

use crate::contracts::frame::RenderFrame;
use crate::contracts::panel::PanelId;

/// Failure of a panel operation. Never panics: half-written panel RAM is
/// the thing this layer exists to prevent (spec §5).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PanelError {
    #[error("panel I/O error: {0}")]
    Io(String),
    #[error("busy-wait timed out on {pin_desc}")]
    BusyTimeout { pin_desc: String },
    #[error("panel {0} does not support partial refresh")]
    NoPartial(PanelId),
    #[error("frame geometry {w}x{h} does not match panel {panel}")]
    GeometryMismatch { panel: PanelId, w: u16, h: u16 },
    #[error("channel {0} not present on this panel")]
    ChannelMissing(crate::contracts::frame::Channel),
    #[error("backend not available on this platform")]
    UnsupportedPlatform,
}

/// Probe result: what the runtime knows after `Probe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelProbe {
    pub id: PanelId,
    pub width: u16,
    pub height: u16,
    /// Channels confirmed by the driver's own init.
    pub channels: Vec<crate::contracts::frame::Channel>,
}

/// The one contract between the display runtime and the hardware world
/// (spec §4: `SpiBackend` today, a LAN blitter backend in phase 2 without
/// touching the mailbox). All operations are synchronous/blocking — the
/// actor calls them off the async lane.
///
/// `partial_refresh` receives the retained previous frame: drivers that
/// need it (epd1in02-style RAM windows) use it, descriptor-pure drivers
/// ignore it.
pub trait PanelBackend {
    /// Bring the panel up; returns what it found. Never writes pixels.
    ///
    /// # Errors
    /// [`PanelError`] — init/reset/busy failures; no partial state written.
    fn probe(&mut self) -> Result<PanelProbe, PanelError>;
    /// Full refresh: writes every channel's plane and refreshes the panel.
    ///
    /// # Errors
    /// [`PanelError`] — geometry/channel mismatch checked BEFORE any write.
    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError>;
    /// Partial refresh between two retained frames (panel-native coords).
    ///
    /// # Errors
    /// [`PanelError`] — [`PanelError::NoPartial`] on non-partial panels.
    fn partial_refresh(
        &mut self,
        previous: &RenderFrame,
        next: &RenderFrame,
    ) -> Result<(), PanelError>;
    /// Blank (paper) full refresh.
    ///
    /// # Errors
    /// [`PanelError`] — same contract as [`PanelBackend::full_refresh`].
    fn clear(&mut self) -> Result<(), PanelError>;
    /// Power down for between-tick idle (spec §5 sleep semantics).
    ///
    /// # Errors
    /// [`PanelError`] — post-write pin failures; panel RAM is intact.
    fn sleep(&mut self) -> Result<(), PanelError>;
    /// Wake + re-init for the next tick (wake pin sequence is the driver's).
    ///
    /// # Errors
    /// [`PanelError`] — wake/reset failures; the next full refresh re-inits.
    fn wake(&mut self) -> Result<(), PanelError>;
}
