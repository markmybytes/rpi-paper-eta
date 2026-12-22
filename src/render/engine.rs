//! Engine pipeline (T2.1): CSS parse → selector match → computed props →
//! taffy `Style` → layout with shaped-text measure closure → swash
//! raster → 1-bit planes → post-raster rotation. ENGINE LANE owns this
//! file; proven API patterns live in `spikes/render-spike` (read it first).
//!
//! Stub state: the engine lane replaces this entire file's contents.

use crate::contracts::model::RenderModel;

use super::{PanelGeometry, RenderOutput, Template};

/// # Errors
/// See [`super::RenderError`].
pub fn render(
    _model: &RenderModel,
    _template: &Template,
    _panel: PanelGeometry,
) -> Result<RenderOutput, super::RenderError> {
    // Engine lane: replace. Typed stub so the seam compiles and the
    // template lane can code against it from the first commit.
    Err(super::RenderError::Css {
        message: "engine not yet implemented".into(),
    })
}
