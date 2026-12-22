//! Canonical template registry (T2.2): 3 aspect classes × 3 ETA formats
//! (spec §6) + the full-screen error template. TEMPLATE LANE owns this
//! file and `templates/` (embedded via `include_str!`).
//!
//! # Tailwind deviation
//! Spec §6 says Tailwind utilities compile to plain CSS at build time. This
//! crate ships hand-authored plain CSS under the same Tailwind-style utility
//! class names (`.flex`, `.flex-col`, `.items-center`, …) embedded directly
//! with `include_str!`. Tailwind toolchain skipped: same output class, one
//! less build dependency. CSS uses only the engine's documented property
//! subset (see `templates/base.css`); `css_uses_only_supported_properties`
//! enforces it.
//!
//! # Density and truncation (spec §4: decided per template, encoded once)
//!
//! | class | panel geometry | `max_rows` | truncation | channels |
//! |-------|----------------|----------|------------|----------|
//! | wide (1.5–2:1) | 480x280 (`epd3in7`) | 6 | `Ellipsis` | `[Black]` (`wide.mixed`: `[Black, Red]`) |
//! | square (~1:1) | 400x300 (`epd4in2b_V2`), 200x200 (`epd1in54`) | 4 | `Ellipsis` | `[Black]` (`square.mixed`: `[Black, Red]`) |
//! | tall (<0.7:1) | 80x128 (`epd1in02`) | 3 | `DropRow` | `[Black]` |
//!
//! Rationale: wide has the horizontal room for v1's `row_6_eta_*` density
//! (6 rows; 38px row budget fits title + strip in 280px); square gives up
//! two rows so row height stays legible at 200x200; tall (80x128) drops
//! excess rows at model construction (`DropRow` is enforced in
//! `RenderModel::new`) and uses two text lines per 30px row (route+ETA on
//! one line, destination below; `.stop`/`.extras` are hidden on 80px width)
//! so title + 3 rows + rule + strip total 125px and the strip stays visible.
//! The strip is present in every canonical template's markup and CSS
//! (`min-height` one text line); hiding it on panels too small to fit it is
//! the engine's runtime decision, never an overlay (spec §6).
//!
//! # Channels / has-red
//! The only dual-channel seed panel is `epd4in2b_V2` (400x300, black+red),
//! a square panel. Per spec §6 the `has-red` variant class is expressed as
//! the template's channel palette: `wide.mixed` and `square.mixed` emit
//! `[Black, Red]` — red carries arriving emphasis (`eta-arriving`) and the
//! rail operator accent (`route-mtr`, `route-lrt`); arriving rows keep the
//! black route badge so badges encode operator identity only. All other
//! canonical templates and the error template emit `[Black]` only.
//!
//! Note: `wide.mixed` therefore requires a red-capable panel at the startup
//! channel gate; `epd3in7` (480x280) is black-only and will be refused for
//! `wide.mixed` unless its palette changes to `[Black]` (black-only arriving
//! emphasis already exists in the shared state rules).
//!
//! # HTML binding contract (engine lane)
//! Tokens `{{...}}` are plain-text slots. The single `.row` element is a
//! prototype: the engine clones it once per model row, up to `max_rows`.
//!
//! - Optional blocks: `.title` omitted when `title` is `None`; `.stop`
//!   omitted when `stop_label` is `None`; `.extras` omitted when `extras` is
//!   `None`; `.strip` (and the `.rule` above it) omitted when `status` is
//!   `None` or the panel cannot fit its `min-height`.
//! - Row slots: `{{route_label}}`, `{{destination}}`, `{{stop_label}}`,
//!   `{{extras}}`, `{{eta_primary}}`, `{{eta_secondary}}`, `{{msg}}`.
//!   Formats: `absolute` -> primary = clock, secondary unused; `relative` ->
//!   primary = minutes, secondary = unit; `mixed` -> primary = minutes,
//!   secondary = clock. Error rows replace `.eta` with `.msg` (the
//!   `EtaError::labels()` side picked by `locale`).
//! - State hooks added as extra classes by the engine: `scheduled` on
//!   `.route`/`.dest`/`.eta-primary` (quieter weight); `eta-arriving` on
//!   `.eta-primary`; `route-arriving` on `.route`; `route-<transport>` on
//!   `.route` (`Transport` `Display`: kmb/ctb/nlb/gmb/mtr/lrt/mtrbus/mardep).
//! - Strip slots: `{{stale}}` (`~` when stale), `{{age}}` (e.g. "3m"),
//!   `{{health}}` (`Health::labels()` side picked by `locale`).
//! - Error template slots: `{{error_en}}`, `{{error_zh}}`,
//!   `{{error_detail}}` (optional detail line).

use crate::contracts::frame::Channel;
use crate::contracts::model::TruncationPolicy;

use super::Template;

const BLACK: &[Channel] = &[Channel::Black];
const BLACK_RED: &[Channel] = &[Channel::Black, Channel::Red];

const fn entry(
    id: &'static str,
    html: &'static str,
    css: &'static str,
    channels: &'static [Channel],
    max_rows: u8,
    truncation: TruncationPolicy,
) -> Template {
    Template {
        id,
        html,
        css,
        channels,
        max_rows,
        truncation,
    }
}

macro_rules! css {
    ($class:literal, $format:literal) => {
        concat!(
            include_str!("templates/base.css"),
            "\n",
            include_str!(concat!("templates/", $class, "_", $format, ".css")),
            "\n",
            include_str!("templates/states.css"),
        )
    };
    ($class:literal, $format:literal, red) => {
        concat!(
            css!($class, $format),
            "\n",
            include_str!("templates/has_red.css"),
        )
    };
}

macro_rules! tpl {
    ($id:literal, $class:literal, $format:literal, $channels:expr, $rows:literal, $trunc:expr) => {
        entry(
            $id,
            include_str!(concat!("templates/", $class, "_", $format, ".html")),
            css!($class, $format),
            $channels,
            $rows,
            $trunc,
        )
    };
    ($id:literal, $class:literal, $format:literal, $channels:expr, $rows:literal, $trunc:expr, red) => {
        entry(
            $id,
            include_str!(concat!("templates/", $class, "_", $format, ".html")),
            css!($class, $format, red),
            $channels,
            $rows,
            $trunc,
        )
    };
}

/// The 9 canonical templates (embedded, not files — spec §9), sorted by id
/// for determinism.
#[must_use]
pub fn canonical() -> Vec<Template> {
    vec![
        tpl!(
            "square.absolute",
            "square",
            "absolute",
            BLACK,
            4,
            TruncationPolicy::Ellipsis
        ),
        tpl!(
            "square.mixed",
            "square",
            "mixed",
            BLACK_RED,
            4,
            TruncationPolicy::Ellipsis,
            red
        ),
        tpl!(
            "square.relative",
            "square",
            "relative",
            BLACK,
            4,
            TruncationPolicy::Ellipsis
        ),
        tpl!(
            "tall.absolute",
            "tall",
            "absolute",
            BLACK,
            3,
            TruncationPolicy::DropRow
        ),
        tpl!(
            "tall.mixed",
            "tall",
            "mixed",
            BLACK,
            3,
            TruncationPolicy::DropRow
        ),
        tpl!(
            "tall.relative",
            "tall",
            "relative",
            BLACK,
            3,
            TruncationPolicy::DropRow
        ),
        tpl!(
            "wide.absolute",
            "wide",
            "absolute",
            BLACK,
            6,
            TruncationPolicy::Ellipsis
        ),
        tpl!(
            "wide.mixed",
            "wide",
            "mixed",
            BLACK_RED,
            6,
            TruncationPolicy::Ellipsis,
            red
        ),
        tpl!(
            "wide.relative",
            "wide",
            "relative",
            BLACK,
            6,
            TruncationPolicy::Ellipsis
        ),
    ]
}

/// The full-screen hard-failure template (v1 behavior, spec §6/§7):
/// centered bilingual no-data block, black channel only.
#[must_use]
pub fn error_template() -> Template {
    entry(
        "error",
        include_str!("templates/error.html"),
        concat!(
            include_str!("templates/base.css"),
            "\n",
            include_str!("templates/error.css"),
        ),
        BLACK,
        1,
        TruncationPolicy::Clip,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::eta::EtaFormat;
    use crate::contracts::model::{Locale, RenderModel};

    const SUPPORTED_PROPERTIES: &[&str] = &[
        "display",
        "flex-direction",
        "gap",
        "padding",
        "margin",
        "width",
        "height",
        "min-height",
        "font-size",
        "font-weight",
        "color",
        "background-color",
        "text-align",
        "justify-content",
        "align-items",
        "line-height",
    ];

    fn class_of(id: &str) -> &str {
        id.split_once('.').expect("id is class.format").0
    }

    fn format_of(id: &str) -> &str {
        id.split_once('.').expect("id is class.format").1
    }

    #[test]
    fn canonical_is_nine_sorted_and_well_formed() {
        let templates = canonical();
        assert_eq!(templates.len(), 9);
        let ids: Vec<&str> = templates.iter().map(|t| t.id).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted, "canonical() sorted by id");

        let mut seen: Vec<(&str, &str)> = Vec::new();
        for id in &ids {
            let (class, format) = id
                .split_once('.')
                .unwrap_or_else(|| panic!("id {id} is not class.format"));
            assert!(
                matches!(class, "wide" | "square" | "tall"),
                "bad aspect class in {id}"
            );
            assert!(
                matches!(format, "absolute" | "relative" | "mixed"),
                "bad format in {id}"
            );
            assert!(!seen.contains(&(class, format)), "duplicate pair in {id}");
            seen.push((class, format));
        }
        assert_eq!(seen.len(), 9, "all 3x3 pairs present exactly once");
    }

    #[test]
    fn assets_are_embedded_and_non_empty() {
        for t in canonical().iter().chain(std::iter::once(&error_template())) {
            assert!(!t.html.trim().is_empty(), "{} html empty", t.id);
            assert!(!t.css.trim().is_empty(), "{} css empty", t.id);
        }
    }

    #[test]
    fn density_table_per_class() {
        for t in canonical() {
            let (rows, truncation) = match class_of(t.id) {
                "wide" => (6, TruncationPolicy::Ellipsis),
                "square" => (4, TruncationPolicy::Ellipsis),
                "tall" => (3, TruncationPolicy::DropRow),
                other => panic!("unknown class {other}"),
            };
            assert_eq!(t.max_rows, rows, "{} max_rows", t.id);
            assert_eq!(t.truncation, truncation, "{} truncation", t.id);
        }
    }

    #[test]
    fn channels_match_has_red_variant() {
        for t in canonical() {
            let red = matches!(t.id, "wide.mixed" | "square.mixed");
            if red {
                assert_eq!(t.channels, BLACK_RED, "{} is has-red", t.id);
                assert!(t.css.contains("#f00"), "{} uses red ink", t.id);
            } else {
                assert_eq!(t.channels, BLACK, "{} is black-only", t.id);
                assert!(!t.css.contains("#f00"), "{} must not use red ink", t.id);
            }
        }
        assert_eq!(error_template().channels, BLACK);
    }

    #[test]
    fn every_canonical_has_status_strip_and_min_height() {
        for t in canonical() {
            assert!(t.html.contains("class=\"strip"), "{} html strip", t.id);
            assert!(t.css.contains(".strip"), "{} css strip", t.id);
            let strip_rule = t.css.split(".strip").nth(1).expect("strip rule present");
            assert!(
                strip_rule.contains("min-height"),
                "{} strip reserves one text line",
                t.id
            );
        }
    }

    #[test]
    fn every_canonical_binds_model_slots() {
        for t in canonical() {
            for token in [
                "{{title}}",
                "{{route_label}}",
                "{{destination}}",
                "{{stop_label}}",
                "{{extras}}",
                "{{eta_primary}}",
                "{{eta_secondary}}",
                "{{msg}}",
                "{{stale}}",
                "{{age}}",
                "{{health}}",
            ] {
                assert!(t.html.contains(token), "{} missing {token}", t.id);
            }
        }
    }

    #[test]
    fn error_template_contract() {
        let t = error_template();
        assert_eq!(t.id, "error");
        assert_eq!(t.channels, BLACK);
        assert_eq!(t.max_rows, 1);
        assert_eq!(t.truncation, TruncationPolicy::Clip);
        assert!(t.html.contains("{{error_en}}"));
        assert!(t.html.contains("{{error_zh}}"));
        assert!(t.html.contains("{{error_detail}}"));
        assert!(t.css.contains("text-align"));
    }

    #[test]
    fn css_uses_only_supported_properties() {
        let mut declarations = 0usize;
        for t in canonical().iter().chain(std::iter::once(&error_template())) {
            let mut in_comment = false;
            for line in t.css.lines() {
                let trimmed = line.trim();
                if in_comment {
                    if trimmed.contains("*/") {
                        in_comment = false;
                    }
                    continue;
                }
                if trimmed.starts_with("/*") {
                    if !trimmed.contains("*/") {
                        in_comment = true;
                    }
                    continue;
                }
                if trimmed.is_empty()
                    || trimmed.starts_with('*')
                    || trimmed.ends_with('{')
                    || trimmed.ends_with('}')
                {
                    continue;
                }
                let (property, rest) = trimmed
                    .split_once(':')
                    .unwrap_or_else(|| panic!("{} bad declaration: {trimmed}", t.id));
                assert!(rest.contains(';'), "{} unterminated: {trimmed}", t.id);
                assert!(
                    SUPPORTED_PROPERTIES.contains(&property.trim()),
                    "{} uses unsupported property {:?}",
                    t.id,
                    property.trim()
                );
                declarations += 1;
            }
        }
        assert!(declarations > 0);
    }

    #[test]
    fn wide_overflow_fixture_has_50_cjk_destination() {
        let json = include_str!("../../tests/fixtures/render/wide_overflow.json");
        let model: RenderModel =
            serde_json::from_str(json).expect("wide_overflow.json is a valid RenderModel");
        assert_eq!(model.format, EtaFormat::Mixed);
        assert_eq!(model.truncation, TruncationPolicy::Ellipsis);
        assert_eq!(model.rows.len(), 1);
        assert_eq!(model.rows[0].destination.zh_hant.chars().count(), 50);
    }

    #[test]
    fn wide_mixed_fixture_parses_and_exercises_the_model() {
        let json = include_str!("../../tests/fixtures/render/wide_mixed.json");
        let model: RenderModel =
            serde_json::from_str(json).expect("wide_mixed.json is a valid RenderModel");
        assert_eq!(model.locale, Locale::ZhHantHk);
        assert_eq!(model.format, EtaFormat::Mixed);
        assert_eq!(model.max_rows, 6);
        assert_eq!(model.truncation, TruncationPolicy::Ellipsis);
        assert!(model.title.is_some());
        assert_eq!(model.rows.len(), 6);
        let status = model.status.expect("status strip present");
        assert!(status.stale);
        assert_eq!(status.data_age_secs, Some(180));

        // Real HK content exercising every row hook.
        assert!(model.rows.iter().any(|r| r.route_label == "1A"));
        assert!(model.rows.iter().any(|r| r.route_label == "荃灣綫"));
        assert!(model.rows.iter().any(|r| r.stop_label.is_some()));
        assert!(model.rows.iter().any(|r| r.is_arriving));
        assert!(model.rows.iter().any(|r| r.is_scheduled));
        assert!(model.rows.iter().any(|r| r.error.is_some()));
        assert!(
            model
                .rows
                .iter()
                .all(|r| !r.destination.en.is_empty() && !r.destination.zh_hant.is_empty())
        );
        // Format check used in format_of elsewhere stays exercised.
        assert_eq!(format_of("wide.mixed"), "mixed");
    }
}
