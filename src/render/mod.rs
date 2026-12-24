//! Render engine (plan M2, spec §6): CSS subset → taffy layout → swash
//! raster → 1-bit `RenderFrame`. Determinism is the contract: same inputs
//! → same plane bytes, integer-px rounding at the raster boundary, goldens
//! per target arch.
//!
//! Two lanes own disjoint files: `engine.rs` (pipeline) and `templates.rs`
//! (canonical template registry). Shared types live here and are frozen
//! between lanes.

pub mod engine;
pub mod templates;

use std::sync::Arc;

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::model::{RenderModel, TruncationPolicy};

/// Logical layout surface: the panel minus rotation (rotation is applied
/// post-raster, spec §6).
///
/// Channel-gate direction (clarified 2026-12-22 at the M2 gate): the
/// template declares the channel UNION it may emit; the panel declares
/// what it HAS. Red-styled template elements degrade to black ink when
/// the panel lacks red — a template is refused only if it declares a
/// channel that is neither Black nor Red, never because a black-only
/// panel met a red-capable template (that would make `wide.mixed`
/// unrenderable on epd3in7, the flagship panel — absurd).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelGeometry {
    /// Panel-native width (device pixels, rotation applied).
    pub width: u16,
    /// Panel-native height.
    pub height: u16,
    /// 0 / 90 / 180 / 270, validated at config load.
    pub rotation: u16,
    /// The panel's channel set (from its descriptor).
    pub channels: Vec<Channel>,
}

/// Layout-stage warnings that FAIL CI, not just log (plan T2.3).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum RenderWarning {
    #[error("content overflows template area by {overhang_px}px on {axis}")]
    LayoutOverflow {
        axis: &'static str,
        overhang_px: u32,
    },
    #[error("row {index} truncated by {policy:?}")]
    RowTruncated {
        index: usize,
        policy: TruncationPolicy,
    },
    #[error("status strip does not fit: dropped (panel too small, spec §6)")]
    StripDropped,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    #[error("template channel {0} not available on panel")]
    ChannelMismatch(Channel),
    #[error("rotation must be 0/90/180/270, got {0}")]
    BadRotation(u16),
    #[error("css parse error: {message}")]
    Css { message: String },
    #[error("template requires a status strip but the panel cannot fit one")]
    StripRequired,
}

/// A canonical template: embedded plain HTML + plain CSS (spec §6: the
/// binary embeds plain HTML + plain CSS only; Tailwind utility *names*
/// are the authoring convention, compiled CSS is committed).
#[derive(Debug, Clone)]
pub struct Template {
    /// Canonical id: `<class>.<format>` (e.g. `wide.mixed`).
    pub id: &'static str,
    pub html: &'static str,
    pub css: &'static str,
    /// Channels the template can emit (build-time union check, spec §6).
    pub channels: &'static [Channel],
    pub max_rows: u8,
    pub truncation: TruncationPolicy,
}

/// Render result: retained frame + warnings (empty = clean render).
pub struct RenderOutput {
    pub frame: Arc<RenderFrame>,
    pub warnings: Vec<RenderWarning>,
}

/// Render one model through one template onto one panel geometry.
///
/// # Errors
/// [`RenderError`] — channel mismatches are build/startup gates, never
/// runtime surprises (spec §6 two-stage check).
pub fn render(
    model: &RenderModel,
    template: &Template,
    panel: PanelGeometry,
) -> Result<RenderOutput, RenderError> {
    engine::render(model, template, panel)
}
