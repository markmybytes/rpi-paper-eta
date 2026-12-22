//! Canonical template registry (T2.2): 3 aspect classes × 3 ETA formats
//! (spec §6) + the full-screen error template. TEMPLATE LANE owns this
//! file and `templates/` (embedded via `include_str!`).
//!
//! Stub state: the template lane fills the registry.

use crate::contracts::frame::Channel;
use crate::contracts::model::TruncationPolicy;

use super::Template;

/// The 9 canonical templates (embedded, not files — spec §9) + the error
/// template. Template lane: fill in.
#[must_use]
pub fn canonical() -> Vec<Template> {
    Vec::new()
}

/// The full-screen hard-failure template (v1 behavior, spec §6).
#[must_use]
pub fn error_template() -> Template {
    Template {
        id: "error",
        html: "",
        css: "",
        channels: &[Channel::Black],
        max_rows: 1,
        truncation: TruncationPolicy::Clip,
    }
}
