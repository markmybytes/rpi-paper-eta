//! Engine pipeline (T2.1): CSS parse → selector match → computed props →
//! taffy `Style` → layout with shaped-text measure closure → swash
//! raster → 1-bit planes → post-raster rotation.
//!
//! # Template subset (the contract `templates.rs` authors against)
//!
//! The engine does not parse arbitrary HTML. `Template.html` uses a tiny
//! subset: elements with an optional `class="..."` attribute only (no other
//! attributes, no entities, no self-closing needed; comments are skipped),
//! text nodes (whitespace collapsed), and `{{name}}` placeholders inside
//! text nodes:
//!
//! - global: `title`, `error_en`, `error_zh`, `error_detail`;
//! - row scope: `route_label`/`route`, `destination`/`dest`,
//!   `stop_label`/`stop`, `extras`, `eta_primary`, `eta_secondary`, `msg`;
//! - status strip scope: `stale`, `age`, `health`.
//!
//! Format mapping: `absolute` → primary = clock, secondary empty;
//! `relative` → primary = minutes, secondary = localized unit (`min`/`分`);
//! `mixed` → primary = minutes, secondary = clock. Error rows carry `msg`
//! (`EtaError::labels()` side picked by `model.locale`) and no `eta`.
//!
//! Structural conventions (reserved class names):
//! - `.rows`: its first child element with class `row` is the row prototype,
//!   cloned once per model row up to `template.max_rows`.
//! - Optional blocks removed when absent: `.title` (no title), row `.stop`
//!   (no stop label), row `.extras` (no extras), row `.eta` (error row),
//!   row `.msg` (non-error row), row `.eta-secondary` (empty secondary),
//!   `.strip`/`.status` and `.rule` (no status or strip dropped).
//! - State classes added on row elements: `scheduled` on `.route`/`.dest`/
//!   `.eta-primary`; `eta-arriving` on `.eta-primary`; `route-arriving` and
//!   `route-<transport>` on `.route`.
//!
//! CSS subset (class-only selectors; source order wins — utility order is
//! compiled CSS order): `display` (`flex`/`block`/`none`),
//! `flex-direction`, `gap` (+ `row-gap`/`column-gap`), `padding`/`margin`
//! (+ per-side longhands), `width`, `height`, `min-height`, `font-size`,
//! `font-weight`, `color`, `background-color`, `text-align`,
//! `justify-content`, `align-items`, `line-height`. Unknown properties or
//! values fail loud with `RenderError::Css`. `block` maps to a taffy flex
//! column (the build only enables taffy's flexbox feature); taffy's default
//! `box-sizing: border-box` is kept.
//!
//! # Channel gate (M2 gate decision, 2026-12-22)
//!
//! A template declares the channel UNION it may emit; a panel declares the
//! channels it HAS. The engine emits `template.channels ∩ panel.channels`
//! and degrades red ink to black when the panel lacks red: red is an accent,
//! not a requirement. The other direction would make `wide.mixed`
//! unrenderable on `epd3in7` (black-only flagship) — absurd.
//! `RenderError::ChannelMismatch` only fires for a template declaring a
//! channel that is neither Black nor Red (compile-time registry guard).
//!
//! # Determinism (spec §6)
//!
//! Layout stays f32 (taffy rounding disabled) and every coordinate is
//! rounded half-away-from-zero to whole device pixels at the raster
//! boundary before any pixel is written: subpixel is meaningless on 1-bit
//! and f32 differs per arch. Rotation is applied post-raster on packed
//! planes. The pipeline uses no clock, UUID or randomness.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lightningcss::printer::PrinterOptions;
use lightningcss::properties::Property;
use lightningcss::rules::CssRule;
use lightningcss::selector::Component;
use lightningcss::stylesheet::{ParserOptions, StyleSheet};
use swash::scale::{Render, ScaleContext, Source};
use swash::shape::ShapeContext;
use swash::zeno::Format;

use super::{PanelGeometry, RenderError, RenderOutput, RenderWarning, Template};
use crate::contracts::eta::EtaFormat;
use crate::contracts::frame::{Channel, Plane, RenderFrame, stride_bytes};
use crate::contracts::model::{Locale, RenderModel, TruncationPolicy};

/// Render one model through one template onto one panel geometry.
///
/// # Errors
/// [`RenderError`] — channel mismatches are build/startup gates, never
/// runtime surprises (spec §6 two-stage check).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]
pub fn render(
    model: &RenderModel,
    template: &Template,
    panel: PanelGeometry,
) -> Result<RenderOutput, RenderError> {
    if !matches!(panel.rotation, 0 | 90 | 180 | 270) {
        return Err(RenderError::BadRotation(panel.rotation));
    }
    let template_channels = validated_template_channels(template)?;
    let emitted = emitted_channels(&template_channels, &panel.channels);
    let (logical_w, logical_h) = logical_dims(&panel);
    if logical_w == 0 || logical_h == 0 {
        return Err(css_err("panel dimensions must be nonzero"));
    }

    let rules = parse_css(template.css)?;
    let doc = bind_template(template.html, template.id, model, template.max_rows)?;
    let mut styles = compute_styles(&doc, &rules);
    styles[doc.root] = root_style(styles[doc.root], logical_w, logical_h);

    let mut warnings: Vec<RenderWarning> = Vec::new();
    let mut engine = TextEngine::new();
    // Status strip fit: measure the main block (title + rows) with the strip
    // and the rule above it hidden, then keep the strip only when the
    // remaining space in the template's flex column fits the strip block.
    let layout = if let Some(strip_idx) = doc.nodes.iter().position(|n| n.strip) {
        let hidden: Vec<usize> = doc
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.strip || has_class(&n.classes, "rule"))
            .map(|(i, _)| i)
            .collect();
        let saved: Vec<(usize, CssDisplay)> =
            hidden.iter().map(|&i| (i, styles[i].display)).collect();
        for &i in &hidden {
            styles[i].display = CssDisplay::None;
        }
        let main_layout = compute_layout(
            &doc,
            &styles,
            logical_w,
            logical_h,
            template.truncation,
            &mut engine,
        )?;
        if strip_fits(&doc, &styles, &main_layout, strip_idx, logical_h) {
            for (i, display) in saved {
                styles[i].display = display;
            }
            compute_layout(
                &doc,
                &styles,
                logical_w,
                logical_h,
                template.truncation,
                &mut engine,
            )?
        } else {
            warnings.push(RenderWarning::StripDropped);
            main_layout
        }
    } else {
        compute_layout(
            &doc,
            &styles,
            logical_w,
            logical_h,
            template.truncation,
            &mut engine,
        )?
    };

    let mut canvas = Canvas::new(logical_w, logical_h, &emitted);
    let panel_clip = (0, 0, canvas.w, canvas.h);
    let mut raster = Raster {
        doc: &doc,
        styles: &styles,
        tree: &layout.tree,
        taffy_ids: &layout.taffy_ids,
        canvas: &mut canvas,
        engine: &mut engine,
        policy: template.truncation,
        row_truncated: HashSet::new(),
        overflow_x: 0.0,
        overflow_y: 0.0,
    };
    raster.draw_node(doc.root, 0.0, 0.0, panel_clip)?;
    let truncated = raster.row_truncated;
    let (overflow_x, overflow_y) = (raster.overflow_x, raster.overflow_y);
    let mut indices: Vec<usize> = truncated.into_iter().collect();
    indices.sort_unstable();
    for index in indices {
        warnings.push(RenderWarning::RowTruncated {
            index,
            policy: template.truncation,
        });
    }
    if overflow_x > 0.5 {
        warnings.push(RenderWarning::LayoutOverflow {
            axis: "x",
            overhang_px: ceil_px(overflow_x),
        });
    }
    if overflow_y > 0.5 {
        warnings.push(RenderWarning::LayoutOverflow {
            axis: "y",
            overhang_px: ceil_px(overflow_y),
        });
    }

    // Rotation post-raster: planes are logical until this point.
    let mut planes = Vec::with_capacity(canvas.channels.len());
    for (ci, channel) in canvas.channels.iter().enumerate() {
        let (_, _, bits) = rotate_bits(logical_w, logical_h, &canvas.bits[ci], panel.rotation);
        planes.push(Plane {
            channel: *channel,
            bits,
        });
    }
    let frame = RenderFrame::from_packed(panel.width, panel.height, planes)
        .map_err(|e| css_err(format!("frame construction failed: {e}")))?;
    Ok(RenderOutput {
        frame: Arc::new(frame),
        warnings,
    })
}

fn logical_dims(panel: &PanelGeometry) -> (u16, u16) {
    if matches!(panel.rotation, 90 | 270) {
        (panel.height, panel.width)
    } else {
        (panel.width, panel.height)
    }
}

fn validated_template_channels(template: &Template) -> Result<Vec<Channel>, RenderError> {
    if template.channels.is_empty() {
        return Err(css_err("template declares no channels"));
    }
    for &c in template.channels {
        if !matches!(c, Channel::Black | Channel::Red) {
            return Err(RenderError::ChannelMismatch(c));
        }
    }
    Ok(template.channels.to_vec())
}

/// Emitted channel set: `template.channels ∩ panel.channels` in storage
/// order. If the intersection is empty (degenerate descriptors), fall back
/// to the panel's usable channels so ink always has somewhere to land.
fn emitted_channels(template_channels: &[Channel], panel_channels: &[Channel]) -> Vec<Channel> {
    let mut out = Vec::new();
    for &c in Channel::ALL {
        if template_channels.contains(&c) && panel_channels.contains(&c) {
            out.push(c);
        }
    }
    if out.is_empty() {
        for &c in Channel::ALL {
            if panel_channels.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

fn css_err(message: impl Into<String>) -> RenderError {
    RenderError::Css {
        message: message.into(),
    }
}

// ---------------------------------------------------------------------------
// CSS subset
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Rule {
    classes: Vec<String>,
    decls: Vec<Decl>,
}

#[derive(Debug, Clone, Copy)]
struct Sides {
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
}

impl Sides {
    const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };
    const fn all(v: f32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Len {
    Px(f32),
    Percent(f32),
}

#[derive(Debug, Clone, Copy)]
enum LineHeight {
    Normal,
    Number(f32),
    Px(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ink {
    Black,
    Red,
    White,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CssDisplay {
    Flex,
    Block,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlexDir {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Justify {
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy)]
enum Decl {
    Display(CssDisplay),
    FlexDirection(FlexDir),
    Gap {
        row: f32,
        column: f32,
    },
    RowGap(f32),
    ColumnGap(f32),
    Padding(Sides),
    Margin(Sides),
    PaddingSide {
        top: bool,
        right: bool,
        bottom: bool,
        left: bool,
        px: f32,
    },
    MarginSide {
        top: bool,
        right: bool,
        bottom: bool,
        left: bool,
        px: f32,
    },
    Width(Option<Len>),
    Height(Option<Len>),
    MinHeight(Option<Len>),
    FontSize(f32),
    FontWeight(u16),
    Color(Ink),
    Background(Option<Ink>),
    TextAlign(TextAlign),
    Justify(Justify),
    Align(Align),
    LineHeight(LineHeight),
}

fn bad_value(prop: &str, value: &str) -> RenderError {
    css_err(format!("property {prop}: unsupported value {value:?}"))
}

fn parse_css(css: &str) -> Result<Vec<Rule>, RenderError> {
    let sheet = StyleSheet::parse(css, ParserOptions::default())
        .map_err(|e| css_err(format!("css parse: {e}")))?;
    let mut rules = Vec::new();
    for rule in sheet.rules.0 {
        let CssRule::Style(style) = rule else {
            return Err(css_err("css: only plain style rules are supported"));
        };
        if !style.rules.0.is_empty() {
            return Err(css_err("css: nested rules are not supported"));
        }
        let decls = parse_declarations(&style.declarations)?;
        for selector in &style.selectors.0 {
            let mut classes = Vec::new();
            for component in selector.iter_raw_match_order() {
                match component {
                    Component::Class(class) => classes.push(class.0.as_ref().to_string()),
                    _ => {
                        return Err(css_err(
                            "css: only class selectors are supported (got non-class component)",
                        ));
                    }
                }
            }
            if classes.is_empty() {
                return Err(css_err("css: empty selector"));
            }
            rules.push(Rule {
                classes: classes.clone(),
                decls: decls.clone(),
            });
        }
    }
    Ok(rules)
}

fn parse_declarations(
    block: &lightningcss::declaration::DeclarationBlock<'_>,
) -> Result<Vec<Decl>, RenderError> {
    let mut out = Vec::new();
    for (prop, _important) in block.iter() {
        let full = prop
            .to_css_string(false, PrinterOptions::default())
            .map_err(|e| css_err(format!("css value serialization: {e}")))?;
        let (name, value) = full
            .split_once(':')
            .map_or((full.as_str(), full.as_str()), |(n, v)| (n, v));
        out.push(parse_decl(prop, name.trim(), value.trim())?);
    }
    Ok(out)
}

#[allow(clippy::too_many_lines)]
fn parse_decl(prop: &Property<'_>, name: &str, value: &str) -> Result<Decl, RenderError> {
    match prop {
        Property::Display(_) => Ok(Decl::Display(match value {
            "flex" => CssDisplay::Flex,
            "block" => CssDisplay::Block,
            "none" => CssDisplay::None,
            _ => return Err(bad_value("display", value)),
        })),
        Property::FlexDirection(..) => Ok(Decl::FlexDirection(match value {
            "row" => FlexDir::Row,
            "row-reverse" => FlexDir::RowReverse,
            "column" => FlexDir::Column,
            "column-reverse" => FlexDir::ColumnReverse,
            _ => return Err(bad_value("flex-direction", value)),
        })),
        Property::Gap(_) => {
            let vals = px_tokens("gap", value)?;
            let (row, column) = match vals.as_slice() {
                [a] => (*a, *a),
                [a, b] => (*a, *b),
                _ => return Err(bad_value("gap", value)),
            };
            Ok(Decl::Gap { row, column })
        }
        Property::RowGap(_) => Ok(Decl::RowGap(parse_px("row-gap", value)?)),
        Property::ColumnGap(_) => Ok(Decl::ColumnGap(parse_px("column-gap", value)?)),
        Property::Padding(_) => Ok(Decl::Padding(parse_sides("padding", value)?)),
        Property::Margin(_) => Ok(Decl::Margin(parse_sides("margin", value)?)),
        Property::PaddingTop(_) => Ok(Decl::PaddingSide {
            top: true,
            right: false,
            bottom: false,
            left: false,
            px: parse_px("padding-top", value)?,
        }),
        Property::PaddingRight(_) => Ok(Decl::PaddingSide {
            top: false,
            right: true,
            bottom: false,
            left: false,
            px: parse_px("padding-right", value)?,
        }),
        Property::PaddingBottom(_) => Ok(Decl::PaddingSide {
            top: false,
            right: false,
            bottom: true,
            left: false,
            px: parse_px("padding-bottom", value)?,
        }),
        Property::PaddingLeft(_) => Ok(Decl::PaddingSide {
            top: false,
            right: false,
            bottom: false,
            left: true,
            px: parse_px("padding-left", value)?,
        }),
        Property::MarginTop(_) => Ok(Decl::MarginSide {
            top: true,
            right: false,
            bottom: false,
            left: false,
            px: parse_px("margin-top", value)?,
        }),
        Property::MarginRight(_) => Ok(Decl::MarginSide {
            top: false,
            right: true,
            bottom: false,
            left: false,
            px: parse_px("margin-right", value)?,
        }),
        Property::MarginBottom(_) => Ok(Decl::MarginSide {
            top: false,
            right: false,
            bottom: true,
            left: false,
            px: parse_px("margin-bottom", value)?,
        }),
        Property::MarginLeft(_) => Ok(Decl::MarginSide {
            top: false,
            right: false,
            bottom: false,
            left: true,
            px: parse_px("margin-left", value)?,
        }),
        Property::Width(_) => Ok(Decl::Width(parse_len_or_auto("width", value)?)),
        Property::Height(_) => Ok(Decl::Height(parse_len_or_auto("height", value)?)),
        Property::MinHeight(_) => Ok(Decl::MinHeight(parse_len_or_auto("min-height", value)?)),
        Property::FontSize(_) => Ok(Decl::FontSize(parse_px("font-size", value)?)),
        Property::FontWeight(_) => Ok(Decl::FontWeight(parse_font_weight(value)?)),
        Property::Color(_) => Ok(Decl::Color(
            parse_color("color", value)?.unwrap_or(Ink::White),
        )),
        Property::BackgroundColor(_) => {
            Ok(Decl::Background(parse_color("background-color", value)?))
        }
        Property::TextAlign(_) => Ok(Decl::TextAlign(match value {
            "left" | "start" => TextAlign::Left,
            "center" => TextAlign::Center,
            "right" | "end" => TextAlign::Right,
            _ => return Err(bad_value("text-align", value)),
        })),
        Property::JustifyContent(..) => Ok(Decl::Justify(match value {
            "flex-start" | "start" | "normal" => Justify::Start,
            "center" => Justify::Center,
            "flex-end" | "end" => Justify::End,
            "space-between" => Justify::SpaceBetween,
            "space-around" => Justify::SpaceAround,
            "space-evenly" => Justify::SpaceEvenly,
            _ => return Err(bad_value("justify-content", value)),
        })),
        Property::AlignItems(..) => Ok(Decl::Align(match value {
            "stretch" | "normal" => Align::Stretch,
            "flex-start" | "start" => Align::Start,
            "center" => Align::Center,
            "flex-end" | "end" => Align::End,
            _ => return Err(bad_value("align-items", value)),
        })),
        Property::LineHeight(_) => Ok(Decl::LineHeight(parse_line_height(value)?)),
        other => {
            let _ = other.property_id();
            Err(css_err(format!("unsupported css property: {name}")))
        }
    }
}

fn parse_px(prop: &str, value: &str) -> Result<f32, RenderError> {
    let trimmed = value.trim();
    // CSS allows a bare zero length; lightningcss serializes `0px` as `0`.
    let num = if let Some(n) = trimmed.strip_suffix("px") {
        n
    } else if trimmed.parse::<f32>().is_ok_and(|v| v == 0.0) {
        "0"
    } else {
        return Err(bad_value(prop, value));
    };
    let v = num
        .trim()
        .parse::<f32>()
        .map_err(|_| bad_value(prop, value))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(bad_value(prop, value))
    }
}

fn px_tokens(prop: &str, value: &str) -> Result<Vec<f32>, RenderError> {
    value
        .split_whitespace()
        .map(|tok| parse_px(prop, tok))
        .collect()
}

fn parse_sides(prop: &str, value: &str) -> Result<Sides, RenderError> {
    let vals = px_tokens(prop, value)?;
    Ok(match vals.as_slice() {
        [a] => Sides::all(*a),
        [a, b] => Sides {
            top: *a,
            right: *b,
            bottom: *a,
            left: *b,
        },
        [a, b, c] => Sides {
            top: *a,
            right: *b,
            bottom: *c,
            left: *b,
        },
        [a, b, c, d] => Sides {
            top: *a,
            right: *b,
            bottom: *c,
            left: *d,
        },
        _ => return Err(bad_value(prop, value)),
    })
}

fn parse_len_or_auto(prop: &str, value: &str) -> Result<Option<Len>, RenderError> {
    if value == "auto" {
        return Ok(None);
    }
    if let Some(pct) = value.strip_suffix('%') {
        let v = pct
            .trim()
            .parse::<f32>()
            .map_err(|_| bad_value(prop, value))?;
        if !v.is_finite() {
            return Err(bad_value(prop, value));
        }
        return Ok(Some(Len::Percent(v / 100.0)));
    }
    Ok(Some(Len::Px(parse_px(prop, value)?)))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_font_weight(value: &str) -> Result<u16, RenderError> {
    match value {
        "normal" => Ok(400),
        "bold" => Ok(700),
        other => other
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 1.0 && *v <= 1000.0)
            .map(|v| v.round() as u16)
            .ok_or_else(|| bad_value("font-weight", value)),
    }
}

fn parse_line_height(value: &str) -> Result<LineHeight, RenderError> {
    if value == "normal" {
        return Ok(LineHeight::Normal);
    }
    if value.ends_with("px") {
        return Ok(LineHeight::Px(parse_px("line-height", value)?));
    }
    let n = value
        .parse::<f32>()
        .map_err(|_| bad_value("line-height", value))?;
    if !n.is_finite() || n <= 0.0 {
        return Err(bad_value("line-height", value));
    }
    Ok(LineHeight::Number(n))
}

fn parse_color(prop: &str, value: &str) -> Result<Option<Ink>, RenderError> {
    let v = value.trim().to_ascii_lowercase();
    let rgb = match v.as_str() {
        "transparent" => return Ok(None),
        "black" => (0u8, 0u8, 0u8),
        "red" => (255, 0, 0),
        "white" => (255, 255, 255),
        s if s.starts_with('#') => parse_hex_color(s).ok_or_else(|| bad_value(prop, value))?,
        s if s.starts_with("rgb(") && s.ends_with(')') => {
            parse_rgb_color(&s[4..s.len() - 1]).ok_or_else(|| bad_value(prop, value))?
        }
        _ => return Err(bad_value(prop, value)),
    };
    match rgb {
        (0, 0, 0) => Ok(Some(Ink::Black)),
        (255, 0, 0) => Ok(Some(Ink::Red)),
        (255, 255, 255) => Ok(Some(Ink::White)),
        _ => Err(bad_value(prop, value)),
    }
}

fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.strip_prefix('#')?;
    let byte = |pair: &str| u8::from_str_radix(pair, 16).ok();
    match hex.len() {
        3 => {
            let mut out = [0u8; 3];
            for (i, ch) in hex.chars().enumerate() {
                let d = ch.to_digit(16)?;
                out[i] = u8::try_from(d * 17).ok()?;
            }
            Some((out[0], out[1], out[2]))
        }
        6 => Some((byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?)),
        _ => None,
    }
}

fn parse_rgb_color(s: &str) -> Option<(u8, u8, u8)> {
    let mut parts = s.split(',').map(|p| p.trim().parse::<u8>().ok());
    let r = parts.next()??;
    let g = parts.next()??;
    let b = parts.next()??;
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b))
}

// ---------------------------------------------------------------------------
// HTML subset + template binding
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Raw {
    Element {
        classes: Vec<String>,
        children: Vec<Raw>,
    },
    Text(String),
}

#[derive(Debug)]
struct Node {
    classes: Vec<String>,
    text: Option<String>,
    children: Vec<usize>,
    row: Option<usize>,
    strip: bool,
}

#[derive(Debug)]
struct Doc {
    nodes: Vec<Node>,
    root: usize,
}

fn parse_html(html: &str) -> Result<Raw, RenderError> {
    enum Tok<'a> {
        Open(&'a str, Vec<String>, bool),
        Close(&'a str),
        Text(String),
    }
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < html.len() {
        let rest = &html[i..];
        if !rest.starts_with('<') {
            let next = rest.find('<').map_or(html.len(), |n| i + n);
            let text = collapse_ws(&html[i..next]);
            if !text.is_empty() {
                tokens.push(Tok::Text(text));
            }
            i = next;
            continue;
        }
        if rest.starts_with("<!--") {
            let end = rest
                .find("-->")
                .ok_or_else(|| css_err("html: unterminated comment"))?;
            i += end + 3;
            continue;
        }
        let Some(gt) = rest.find('>') else {
            return Err(css_err("html: unterminated tag"));
        };
        if let Some(closing) = rest.strip_prefix("</") {
            let name = closing[..gt - 2].trim();
            tokens.push(Tok::Close(name));
        } else {
            let inner = rest[1..gt].trim();
            let self_close = inner.ends_with('/');
            let inner = inner.trim_end_matches('/').trim();
            let (tag, attrs) = match inner.find(char::is_whitespace) {
                Some(pos) => (&inner[..pos], inner[pos..].trim()),
                None => (inner, ""),
            };
            if tag.is_empty() {
                return Err(css_err("html: empty tag"));
            }
            let classes = parse_class_attr(attrs)?;
            tokens.push(Tok::Open(tag, classes, self_close));
        }
        i += gt + 1;
    }
    let mut stack: Vec<(String, Vec<String>, Vec<Raw>)> =
        vec![(String::new(), Vec::new(), Vec::new())];
    for tok in tokens {
        match tok {
            Tok::Text(text) => {
                let (_, _, children) = stack
                    .last_mut()
                    .ok_or_else(|| css_err("html: stack underflow"))?;
                children.push(Raw::Text(text));
            }
            Tok::Open(tag, classes, self_close) => {
                if self_close {
                    let (_, _, children) = stack
                        .last_mut()
                        .ok_or_else(|| css_err("html: stack underflow"))?;
                    children.push(Raw::Element {
                        classes,
                        children: Vec::new(),
                    });
                } else {
                    stack.push((tag.to_string(), classes, Vec::new()));
                }
            }
            Tok::Close(name) => {
                if stack.len() <= 1 {
                    return Err(css_err("html: unexpected closing tag"));
                }
                let (open_name, classes, children) = stack
                    .pop()
                    .ok_or_else(|| css_err("html: stack underflow"))?;
                if !open_name.eq_ignore_ascii_case(name) {
                    return Err(css_err(format!(
                        "html: closing tag </{name}> does not match <{open_name}>"
                    )));
                }
                let (_, _, parent_children) = stack
                    .last_mut()
                    .ok_or_else(|| css_err("html: stack underflow"))?;
                parent_children.push(Raw::Element { classes, children });
            }
        }
    }
    if stack.len() != 1 {
        return Err(css_err("html: unclosed element"));
    }
    let (_, _, children) = stack
        .pop()
        .ok_or_else(|| css_err("html: stack underflow"))?;
    Ok(Raw::Element {
        classes: Vec::new(),
        children,
    })
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_class_attr(attrs: &str) -> Result<Vec<String>, RenderError> {
    if attrs.is_empty() {
        return Ok(Vec::new());
    }
    let Some(rest) = attrs.strip_prefix("class") else {
        return Err(css_err("html: only the class attribute is supported"));
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return Err(css_err("html: malformed class attribute"));
    };
    let rest = rest.trim_start();
    let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return Err(css_err("html: class attribute must be quoted"));
    };
    let rest = &rest[1..];
    let Some(end) = rest.find(quote) else {
        return Err(css_err("html: unterminated class attribute"));
    };
    let value = &rest[..end];
    let tail = rest[end + 1..].trim();
    if !tail.is_empty() {
        return Err(css_err("html: only one class attribute is supported"));
    }
    Ok(value.split_whitespace().map(str::to_string).collect())
}

struct ResolvedRow {
    route: String,
    destination: String,
    stop: Option<String>,
    extras: Option<String>,
    eta_primary: String,
    eta_secondary: String,
    msg: String,
    transport_class: String,
    scheduled: bool,
    arriving: bool,
}

struct ResolvedStatus {
    stale: String,
    age: String,
    health: String,
}

struct Resolved {
    title: Option<String>,
    rows: Vec<ResolvedRow>,
    status: Option<ResolvedStatus>,
    error_en: String,
    error_zh: String,
    error_detail: String,
}

fn template_format(id: &str) -> Option<EtaFormat> {
    match id.rsplit_once('.')?.1 {
        "absolute" => Some(EtaFormat::Absolute),
        "relative" => Some(EtaFormat::Relative),
        "mixed" => Some(EtaFormat::Mixed),
        _ => None,
    }
}

fn resolve_model(model: &RenderModel, template_id: &str, declares_secondary: bool) -> Resolved {
    let locale = model.locale;
    // The template's declared format drives slot binding; a Mixed model
    // rendered through an absolute template must not leak secondary content.
    let format = template_format(template_id).unwrap_or(model.format);
    let pick_label = |en: &'static str, zh: &'static str| match locale {
        Locale::En => en.to_string(),
        Locale::ZhHantHk => zh.to_string(),
    };
    let unit = match locale {
        Locale::En => "min",
        Locale::ZhHantHk => "分",
    };
    let rows = model
        .rows
        .iter()
        .map(|row| {
            let destination = row.destination.pick(locale).to_string();
            let stop = row.stop_label.as_ref().map(|b| b.pick(locale).to_string());
            let extras = row.extras.as_ref().map(|b| b.pick(locale).to_string());
            let msg = row.error.as_ref().map_or_else(String::new, |e| {
                let (en, zh) = e.labels();
                pick_label(en, zh)
            });
            let minutes = if row.is_arriving {
                "0".to_string()
            } else {
                row.minutes
                    .map_or_else(|| "--".to_string(), |m| m.to_string())
            };
            let clock = row.clock.clone().unwrap_or_else(|| "--".to_string());
            let (eta_primary, eta_secondary) = match format {
                EtaFormat::Absolute => (clock, String::new()),
                EtaFormat::Relative => (minutes, unit.to_string()),
                EtaFormat::Mixed => (minutes, row.clock.clone().unwrap_or_default()),
            };
            let eta_secondary = if declares_secondary {
                eta_secondary
            } else {
                String::new()
            };
            ResolvedRow {
                route: row.route_label.clone(),
                destination,
                stop,
                extras,
                eta_primary,
                eta_secondary,
                msg,
                transport_class: format!("route-{}", row.transport),
                scheduled: row.is_scheduled,
                arriving: row.is_arriving,
            }
        })
        .collect();
    let status = model.status.map(|s| ResolvedStatus {
        stale: if s.stale {
            "~".to_string()
        } else {
            String::new()
        },
        age: format_age(s.data_age_secs),
        health: {
            let (en, zh) = s.health.labels();
            pick_label(en, zh)
        },
    });
    // Error template slots: first row carrying an EtaError supplies the
    // bilingual labels; otherwise the generic no-data pair with the model
    // title as the optional detail line.
    let first_error = model.rows.iter().find_map(|r| r.error.as_ref());
    let (error_en, error_zh, error_detail) = match first_error {
        Some(e) => {
            let (en, zh) = e.labels();
            let detail = match e {
                crate::contracts::eta::EtaError::ApiError { message } => message.clone(),
                _ => String::new(),
            };
            (en.to_string(), zh.to_string(), detail)
        }
        None => (
            "No data".to_string(),
            "暫無資料".to_string(),
            model.title.clone().unwrap_or_default(),
        ),
    };
    Resolved {
        title: model.title.clone(),
        rows,
        status,
        error_en,
        error_zh,
        error_detail,
    }
}

fn format_age(age: Option<u64>) -> String {
    match age {
        None => "--".to_string(),
        Some(secs) if secs < 60 => format!("{secs}s"),
        Some(secs) if secs < 3600 => format!("{}m", secs / 60),
        Some(secs) => format!("{}h", secs / 3600),
    }
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Global,
    Row(&'a ResolvedRow, usize),
    Strip(&'a ResolvedStatus),
}

impl Scope<'_> {
    fn row_index(self) -> Option<usize> {
        match self {
            Scope::Row(_, idx) => Some(idx),
            _ => None,
        }
    }
}

fn has_class(classes: &[String], name: &str) -> bool {
    classes.iter().any(|c| c == name)
}

fn is_strip_classes(classes: &[String]) -> bool {
    has_class(classes, "strip") || has_class(classes, "status")
}

fn bind_template(
    html: &str,
    template_id: &str,
    model: &RenderModel,
    max_rows: u8,
) -> Result<Doc, RenderError> {
    let raw = parse_html(html)?;
    let declares_secondary = html.contains("{{eta_secondary}}");
    let resolved = resolve_model(model, template_id, declares_secondary);
    let mut nodes = vec![Node {
        classes: Vec::new(),
        text: None,
        children: Vec::new(),
        row: None,
        strip: false,
    }];
    let raw_children = match raw {
        Raw::Element { children, .. } => children,
        Raw::Text(_) => Vec::new(),
    };
    let children = bind_children(
        &raw_children,
        Scope::Global,
        &resolved,
        usize::from(max_rows),
        &mut nodes,
    )?;
    nodes[0].children = children;
    Ok(Doc { nodes, root: 0 })
}

fn bind_children(
    raw: &[Raw],
    scope: Scope<'_>,
    resolved: &Resolved,
    max_rows: usize,
    nodes: &mut Vec<Node>,
) -> Result<Vec<usize>, RenderError> {
    let mut out = Vec::new();
    for node in raw {
        if let Some(id) = bind_one(node, scope, resolved, max_rows, nodes)? {
            out.push(id);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_lines)]
fn bind_one(
    raw: &Raw,
    scope: Scope<'_>,
    resolved: &Resolved,
    max_rows: usize,
    nodes: &mut Vec<Node>,
) -> Result<Option<usize>, RenderError> {
    match raw {
        Raw::Text(text) => {
            let bound = substitute(text, scope, resolved)?;
            if bound.trim().is_empty() {
                return Ok(None);
            }
            let id = nodes.len();
            nodes.push(Node {
                classes: Vec::new(),
                text: Some(bound),
                children: Vec::new(),
                row: scope.row_index(),
                strip: false,
            });
            Ok(Some(id))
        }
        Raw::Element { classes, children } => {
            if optional_element_kept(classes, scope, resolved) == Some(false) {
                return Ok(None);
            }
            let strip_here = is_strip_classes(classes);
            let child_scope = if strip_here {
                match resolved.status.as_ref() {
                    Some(status) => Scope::Strip(status),
                    None => return Ok(None),
                }
            } else {
                scope
            };
            let mut node_classes = classes.clone();
            if let Scope::Row(row, _) = scope {
                if has_class(classes, "route") {
                    node_classes.push(row.transport_class.clone());
                    if row.arriving {
                        node_classes.push("route-arriving".to_string());
                    }
                }
                if (has_class(classes, "route")
                    || has_class(classes, "dest")
                    || has_class(classes, "eta-primary"))
                    && row.scheduled
                {
                    node_classes.push("scheduled".to_string());
                }
                if has_class(classes, "eta-primary") && row.arriving {
                    node_classes.push("eta-arriving".to_string());
                }
            }
            let child_ids = if has_class(classes, "rows") {
                if let Some(proto) = children.iter().find(
                    |child| matches!(child, Raw::Element { classes: c, .. } if has_class(c, "row")),
                ) {
                    let mut ids = Vec::new();
                    for (idx, row) in resolved.rows.iter().take(max_rows).enumerate() {
                        if let Some(id) =
                            bind_one(proto, Scope::Row(row, idx), resolved, max_rows, nodes)?
                        {
                            ids.push(id);
                        }
                    }
                    ids
                } else {
                    bind_children(children, child_scope, resolved, max_rows, nodes)?
                }
            } else {
                bind_children(children, child_scope, resolved, max_rows, nodes)?
            };
            let id = nodes.len();
            nodes.push(Node {
                classes: node_classes,
                text: None,
                children: child_ids,
                row: scope.row_index(),
                strip: strip_here,
            });
            Ok(Some(id))
        }
    }
}

/// Optional blocks from the template contract. Returns `Some(false)` to drop
/// the element, `Some(true)` to keep it, `None` when it is not optional.
fn optional_element_kept(
    classes: &[String],
    scope: Scope<'_>,
    resolved: &Resolved,
) -> Option<bool> {
    if has_class(classes, "title") && matches!(scope, Scope::Global) {
        return Some(resolved.title.is_some());
    }
    if matches!(scope, Scope::Global)
        && (has_class(classes, "rule") || is_strip_classes(classes))
        && resolved.status.is_none()
    {
        return Some(false);
    }
    if let Scope::Row(row, _) = scope {
        if has_class(classes, "stop") {
            return Some(row.stop.is_some());
        }
        if has_class(classes, "extras") {
            return Some(row.extras.is_some());
        }
        if has_class(classes, "eta") {
            return Some(row.msg.is_empty());
        }
        if has_class(classes, "eta-primary") && !row.msg.is_empty() {
            return Some(false);
        }
        if has_class(classes, "eta-secondary") {
            return Some(row.msg.is_empty() && !row.eta_secondary.is_empty());
        }
        if has_class(classes, "msg") {
            return Some(!row.msg.is_empty());
        }
    }
    None
}

fn substitute(text: &str, scope: Scope<'_>, resolved: &Resolved) -> Result<String, RenderError> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(css_err("html: unterminated {{ placeholder"));
        };
        let name = after[..end].trim();
        out.push_str(&resolve_placeholder(name, scope, resolved)?);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn resolve_placeholder(
    name: &str,
    scope: Scope<'_>,
    resolved: &Resolved,
) -> Result<String, RenderError> {
    match name {
        "title" => Ok(resolved.title.clone().unwrap_or_default()),
        "error_en" => Ok(resolved.error_en.clone()),
        "error_zh" => Ok(resolved.error_zh.clone()),
        "error_detail" => Ok(resolved.error_detail.clone()),
        _ => match scope {
            Scope::Row(row, _) => match name {
                "route_label" | "route" => Ok(row.route.clone()),
                "destination" | "dest" => Ok(row.destination.clone()),
                "stop_label" | "stop" => Ok(row.stop.clone().unwrap_or_default()),
                "extras" => Ok(row.extras.clone().unwrap_or_default()),
                "eta_primary" => Ok(row.eta_primary.clone()),
                "eta_secondary" => Ok(row.eta_secondary.clone()),
                "msg" => Ok(row.msg.clone()),
                _ => Err(css_err(format!(
                    "html: unknown or out-of-scope placeholder {name:?}"
                ))),
            },
            Scope::Strip(status) => match name {
                "stale" => Ok(status.stale.clone()),
                "age" => Ok(status.age.clone()),
                "health" => Ok(status.health.clone()),
                _ => Err(css_err(format!(
                    "html: unknown or out-of-scope placeholder {name:?}"
                ))),
            },
            Scope::Global => Err(css_err(format!(
                "html: unknown or out-of-scope placeholder {name:?}"
            ))),
        },
    }
}

// ---------------------------------------------------------------------------
// Computed styles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Style {
    display: CssDisplay,
    flex_direction: FlexDir,
    row_gap: f32,
    column_gap: f32,
    padding: Sides,
    margin: Sides,
    width: Option<Len>,
    height: Option<Len>,
    min_height: Option<Len>,
    font_size: f32,
    font_weight: u16,
    color: Ink,
    background: Option<Ink>,
    text_align: TextAlign,
    justify: Justify,
    align: Align,
    line_height: LineHeight,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            display: CssDisplay::Block,
            flex_direction: FlexDir::Column,
            row_gap: 0.0,
            column_gap: 0.0,
            padding: Sides::ZERO,
            margin: Sides::ZERO,
            width: None,
            height: None,
            min_height: None,
            font_size: 16.0,
            font_weight: 400,
            color: Ink::Black,
            background: None,
            text_align: TextAlign::Left,
            justify: Justify::Start,
            align: Align::Stretch,
            line_height: LineHeight::Normal,
        }
    }
}

fn root_style(mut style: Style, logical_w: u16, logical_h: u16) -> Style {
    style.display = CssDisplay::Flex;
    style.flex_direction = FlexDir::Column;
    style.align = Align::Stretch;
    style.justify = Justify::Start;
    style.padding = Sides::ZERO;
    style.margin = Sides::ZERO;
    style.background = None;
    style.width = Some(Len::Px(f32::from(logical_w)));
    style.height = Some(Len::Px(f32::from(logical_h)));
    style
}

fn apply_decl(style: &mut Style, decl: &Decl) {
    match *decl {
        Decl::Display(v) => style.display = v,
        Decl::FlexDirection(v) => style.flex_direction = v,
        Decl::Gap { row, column } => {
            style.row_gap = row;
            style.column_gap = column;
        }
        Decl::RowGap(v) => style.row_gap = v,
        Decl::ColumnGap(v) => style.column_gap = v,
        Decl::Padding(v) => style.padding = v,
        Decl::Margin(v) => style.margin = v,
        Decl::PaddingSide {
            top,
            right,
            bottom,
            left,
            px,
        } => {
            if top {
                style.padding.top = px;
            }
            if right {
                style.padding.right = px;
            }
            if bottom {
                style.padding.bottom = px;
            }
            if left {
                style.padding.left = px;
            }
        }
        Decl::MarginSide {
            top,
            right,
            bottom,
            left,
            px,
        } => {
            if top {
                style.margin.top = px;
            }
            if right {
                style.margin.right = px;
            }
            if bottom {
                style.margin.bottom = px;
            }
            if left {
                style.margin.left = px;
            }
        }
        Decl::Width(v) => style.width = v,
        Decl::Height(v) => style.height = v,
        Decl::MinHeight(v) => style.min_height = v,
        Decl::FontSize(v) => style.font_size = v,
        Decl::FontWeight(v) => style.font_weight = v,
        Decl::Color(v) => style.color = v,
        Decl::Background(v) => style.background = v,
        Decl::TextAlign(v) => style.text_align = v,
        Decl::Justify(v) => style.justify = v,
        Decl::Align(v) => style.align = v,
        Decl::LineHeight(v) => style.line_height = v,
    }
}

fn compute_styles(doc: &Doc, rules: &[Rule]) -> Vec<Style> {
    fn walk_node(
        doc: &Doc,
        rules: &[Rule],
        styles: &mut [Style],
        idx: usize,
        parent: Option<Style>,
    ) {
        let node = &doc.nodes[idx];
        let mut style = Style::default();
        if let Some(p) = parent {
            style.font_size = p.font_size;
            style.font_weight = p.font_weight;
            style.color = p.color;
            style.text_align = p.text_align;
            style.line_height = p.line_height;
        }
        for rule in rules {
            if rule
                .classes
                .iter()
                .all(|required| node.classes.iter().any(|c| c == required))
            {
                for decl in &rule.decls {
                    apply_decl(&mut style, decl);
                }
            }
        }
        styles[idx] = style;
        for &child in &node.children {
            walk_node(doc, rules, styles, child, Some(style));
        }
    }
    let mut styles = vec![Style::default(); doc.nodes.len()];
    walk_node(doc, rules, &mut styles, doc.root, None);
    styles
}

fn resolved_line_height(style: &Style) -> f32 {
    match style.line_height {
        LineHeight::Normal => style.font_size * 1.2,
        LineHeight::Number(n) => style.font_size * n,
        LineHeight::Px(px) => px,
    }
}

// ---------------------------------------------------------------------------
// Text shaping, wrapping, measurement (memoized)
// ---------------------------------------------------------------------------

struct Line {
    text: String,
    width: f32,
}

/// How taffy is probing a text leaf: max-content, min-content or a
/// definite available width.
#[derive(Clone, Copy)]
enum MeasureMode {
    MaxContent,
    MinContent,
    Definite(f32),
}

#[derive(PartialEq, Eq, Hash)]
struct TextKey {
    text: String,
    bold: bool,
    size: u32,
    line_height: u32,
    mode_tag: u8,
    mode_bits: u32,
    single_line: bool,
}

struct TextEngine {
    shape: ShapeContext,
    scale: ScaleContext,
    memo: HashMap<TextKey, (f32, f32)>,
}

impl TextEngine {
    fn new() -> Self {
        Self {
            shape: ShapeContext::new(),
            scale: ScaleContext::new(),
            memo: HashMap::new(),
        }
    }

    /// Measure a text block. `single_line` is the ellipsis/nowrap contract:
    /// intrinsic height is one line, max-content probes get the natural run
    /// width, min-content probes get the widest break segment (so flex rows
    /// can shrink with min-width:0 semantics), and definite probes clamp the
    /// natural width to the assigned width. Without `single_line`, text
    /// wraps honestly at the probed width.
    #[allow(clippy::cast_precision_loss)]
    fn measure(
        &mut self,
        text: &str,
        bold: bool,
        size: f32,
        line_height: f32,
        mode: MeasureMode,
        single_line: bool,
    ) -> Result<(f32, f32), RenderError> {
        let (mode_tag, mode_bits) = match mode {
            MeasureMode::MaxContent => (0u8, 0u32),
            MeasureMode::MinContent => (1u8, 0u32),
            MeasureMode::Definite(w) => (2u8, w.to_bits()),
        };
        let key = TextKey {
            text: text.to_string(),
            bold,
            size: size.to_bits(),
            line_height: line_height.to_bits(),
            mode_tag,
            mode_bits,
            single_line,
        };
        if let Some(&cached) = self.memo.get(&key) {
            return Ok(cached);
        }
        let result = if single_line {
            let natural = self.run_width(text, bold, size)?;
            let width = match mode {
                MeasureMode::MaxContent => natural,
                MeasureMode::MinContent => self.min_content_width(text, bold, size)?,
                MeasureMode::Definite(w) => natural.min(w.max(0.0)),
            };
            (width, line_height)
        } else {
            let max_w = match mode {
                MeasureMode::MaxContent => None,
                MeasureMode::MinContent => Some(0.0),
                MeasureMode::Definite(w) => Some(w.max(0.0)),
            };
            let lines = self.wrap(text, bold, size, max_w)?;
            let width = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
            let height = lines.len() as f32 * line_height;
            (width, height)
        };
        self.memo.insert(key, result);
        Ok(result)
    }

    fn min_content_width(&mut self, text: &str, bold: bool, size: f32) -> Result<f32, RenderError> {
        let mut max_w = 0.0f32;
        for seg in break_segments(text) {
            let trimmed = seg.trim_matches(' ');
            if trimmed.is_empty() {
                continue;
            }
            max_w = max_w.max(self.run_width(trimmed, bold, size)?);
        }
        Ok(max_w)
    }

    fn shape_run(
        &mut self,
        text: &str,
        bold: bool,
        size: f32,
    ) -> Result<Vec<(u16, f32)>, RenderError> {
        let font = font_ref(bold)?;
        let mut shaper = self.shape.builder(font).size(size).build();
        let mut glyphs = Vec::new();
        shaper.add_str(text);
        shaper.shape_with(|cluster| {
            for glyph in cluster.glyphs {
                glyphs.push((glyph.id, glyph.advance));
            }
        });
        Ok(glyphs)
    }

    fn run_width(&mut self, text: &str, bold: bool, size: f32) -> Result<f32, RenderError> {
        Ok(self
            .shape_run(text, bold, size)?
            .iter()
            .map(|(_, advance)| *advance)
            .sum())
    }

    fn wrap(
        &mut self,
        text: &str,
        bold: bool,
        size: f32,
        max_w: Option<f32>,
    ) -> Result<Vec<Line>, RenderError> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        // Split at UAX14 break opportunities; each segment is shaped on its
        // own (consistent between measure and raster, no cross-break kerning).
        let mut raw_lines: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut current_w = 0.0f32;
        for seg in break_segments(text) {
            let mut candidate = seg;
            if current.is_empty() {
                candidate = candidate.trim_start_matches(' ');
            }
            if candidate.is_empty() {
                continue;
            }
            let mut seg_w = self.run_width(candidate, bold, size)?;
            if let Some(max) = max_w
                && !current.is_empty()
                && current_w + seg_w > max + 0.001
            {
                raw_lines.push(std::mem::take(&mut current));
                current_w = 0.0;
                candidate = candidate.trim_start_matches(' ');
                if candidate.is_empty() {
                    continue;
                }
                seg_w = self.run_width(candidate, bold, size)?;
            }
            current.push_str(candidate);
            current_w += seg_w;
        }
        if !current.is_empty() {
            raw_lines.push(current);
        }
        let mut lines = Vec::with_capacity(raw_lines.len());
        for raw in raw_lines {
            let trimmed = raw.trim_end_matches(' ');
            if trimmed.is_empty() {
                continue;
            }
            let width = self.run_width(trimmed, bold, size)?;
            lines.push(Line {
                text: trimmed.to_string(),
                width,
            });
        }
        Ok(lines)
    }

    fn ellipsize(
        &mut self,
        text: &str,
        bold: bool,
        size: f32,
        max_w: f32,
    ) -> Result<String, RenderError> {
        if self.run_width(text, bold, size)? <= max_w + 0.001 {
            return Ok(text.to_string());
        }
        let suffix = ellipsis_suffix(bold)?;
        let mut boundaries: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        boundaries.push(text.len());
        for &b in boundaries.iter().rev() {
            let mut cand = String::with_capacity(b + suffix.len());
            cand.push_str(&text[..b]);
            cand.push_str(suffix);
            if self.run_width(&cand, bold, size)? <= max_w + 0.001 {
                return Ok(cand);
            }
        }
        Ok(suffix.to_string())
    }
}

fn break_segments(text: &str) -> Vec<&str> {
    let mut segments: Vec<&str> = Vec::new();
    let mut prev = 0usize;
    for (idx, _) in unicode_linebreak::linebreaks(text) {
        if idx > prev && idx <= text.len() {
            segments.push(&text[prev..idx]);
            prev = idx;
        }
    }
    if prev < text.len() {
        segments.push(&text[prev..]);
    }
    segments
}

fn font_ref(bold: bool) -> Result<swash::FontRef<'static>, RenderError> {
    let bytes = if bold {
        crate::fonts::bold()
    } else {
        crate::fonts::regular()
    };
    swash::FontRef::from_index(bytes, 0).ok_or_else(|| css_err("embedded font failed to parse"))
}

fn ellipsis_suffix(bold: bool) -> Result<&'static str, RenderError> {
    let font = font_ref(bold)?;
    // Prefer the typographic ellipsis when the subset carries it; fall back
    // to three dots rather than a tofu glyph.
    if font.charmap().map('…') != 0 {
        Ok("…")
    } else {
        Ok("...")
    }
}

// ---------------------------------------------------------------------------
// Layout (taffy)
// ---------------------------------------------------------------------------

struct LayoutResult {
    tree: taffy::TaffyTree<usize>,
    taffy_ids: Vec<Option<taffy::NodeId>>,
}

fn collect_abs_boxes(
    doc: &Doc,
    tree: &taffy::TaffyTree<usize>,
    taffy_ids: &[Option<taffy::NodeId>],
    node_idx: usize,
    origin_x: f32,
    origin_y: f32,
    out: &mut [Option<(f32, f32, f32, f32)>],
) -> Result<(), RenderError> {
    let Some(taffy_id) = taffy_ids[node_idx] else {
        return Err(css_err("layout: missing taffy node"));
    };
    let layout = tree
        .layout(taffy_id)
        .map_err(|e| css_err(format!("layout read: {e}")))?;
    let x = origin_x + layout.location.x;
    let y = origin_y + layout.location.y;
    let w = layout.size.width;
    let h = layout.size.height;
    out[node_idx] = Some((x, y, w, h));
    for &child in &doc.nodes[node_idx].children {
        collect_abs_boxes(doc, tree, taffy_ids, child, x, y, out)?;
    }
    Ok(())
}

fn resolve_len_px(len: Len, logical_h: u16) -> f32 {
    match len {
        Len::Px(px) => px,
        Len::Percent(p) => p * f32::from(logical_h),
    }
}

/// The strip is kept only when the main block above it plus the strip block
/// (rule + gap + strip) fits inside the parent's content box.
#[allow(clippy::cast_precision_loss)]
fn strip_fits(
    doc: &Doc,
    styles: &[Style],
    layout: &LayoutResult,
    strip_idx: usize,
    logical_h: u16,
) -> bool {
    let Some(parent_idx) = doc
        .nodes
        .iter()
        .position(|n| n.children.contains(&strip_idx))
    else {
        return false;
    };
    let mut boxes = vec![None; doc.nodes.len()];
    if collect_abs_boxes(
        doc,
        &layout.tree,
        &layout.taffy_ids,
        doc.root,
        0.0,
        0.0,
        &mut boxes,
    )
    .is_err()
    {
        return false;
    }
    let Some((parent_x, parent_y, parent_w, parent_h)) = boxes[parent_idx] else {
        return false;
    };
    let _ = (parent_x, parent_w);
    let parent_style = styles[parent_idx];
    let mut main_bottom = parent_y + parent_style.padding.top;
    for (idx, rect) in boxes.iter().enumerate() {
        if idx == doc.root || idx == parent_idx || styles[idx].display == CssDisplay::None {
            continue;
        }
        if let Some((_, y, _, h)) = rect {
            main_bottom = main_bottom.max(y + h);
        }
    }
    let rule_idx = doc.nodes[parent_idx]
        .children
        .iter()
        .copied()
        .find(|&c| has_class(&doc.nodes[c].classes, "rule"));
    let rule_h = rule_idx.map_or(0.0, |r| {
        let st = styles[r];
        let h = st.height.map_or(0.0, |len| resolve_len_px(len, logical_h));
        let min_h = st
            .min_height
            .map_or(0.0, |len| resolve_len_px(len, logical_h));
        h.max(min_h)
    });
    let strip_style = styles[strip_idx];
    let strip_h = strip_style
        .min_height
        .map_or(0.0, |len| resolve_len_px(len, logical_h))
        .max(resolved_line_height(&strip_style));
    let gap = if parent_style.flex_direction == FlexDir::Column {
        parent_style.row_gap
    } else {
        0.0
    };
    let gaps = if rule_idx.is_some() { 2.0 } else { 1.0 } * gap;
    let required = strip_h + rule_h + gaps;
    let content_bottom = parent_y + parent_h - parent_style.padding.bottom;
    main_bottom + required <= content_bottom + 0.5
}

#[allow(clippy::cast_precision_loss)]
fn compute_layout(
    doc: &Doc,
    styles: &[Style],
    logical_w: u16,
    logical_h: u16,
    policy: TruncationPolicy,
    engine: &mut TextEngine,
) -> Result<LayoutResult, RenderError> {
    let mut tree: taffy::TaffyTree<usize> = taffy::TaffyTree::new();
    // Keep f32 layout; rounding happens once at the raster boundary.
    tree.disable_rounding();
    let mut taffy_ids: Vec<Option<taffy::NodeId>> = vec![None; doc.nodes.len()];
    let root = build_taffy(doc, styles, doc.root, &mut tree, &mut taffy_ids)?;

    let mut measure_err: Option<RenderError> = None;
    let compute = tree.compute_layout_with_measure(
        root,
        taffy::Size {
            width: taffy::AvailableSpace::Definite(f32::from(logical_w)),
            height: taffy::AvailableSpace::Definite(f32::from(logical_h)),
        },
        |inputs, _node, ctx, taffy_style| {
            let Some(ctx) = ctx else {
                return taffy::compute_leaf_layout(
                    inputs,
                    taffy_style,
                    |_, v| v,
                    |_, _| taffy::Size::ZERO,
                );
            };
            let node_idx = *ctx;
            let text = doc.nodes[node_idx].text.clone();
            let style = styles[node_idx];
            let in_row = doc.nodes[node_idx].row.is_some();
            let bold = style.font_weight >= 600;
            let size = style.font_size;
            let line_h = resolved_line_height(&style);
            taffy::compute_leaf_layout(
                inputs,
                taffy_style,
                |_, v| v,
                |known, avail| {
                    let Some(text) = text.as_deref() else {
                        return taffy::Size::ZERO;
                    };
                    let mode = if let Some(w) = known.width {
                        MeasureMode::Definite(w)
                    } else {
                        match avail.width {
                            taffy::AvailableSpace::Definite(w) if w.is_finite() && w >= 0.0 => {
                                MeasureMode::Definite(w)
                            }
                            taffy::AvailableSpace::MinContent => MeasureMode::MinContent,
                            _ => MeasureMode::MaxContent,
                        }
                    };
                    let single_line = policy == TruncationPolicy::Ellipsis && in_row;
                    match engine.measure(text, bold, size, line_h, mode, single_line) {
                        Ok((width, height)) => taffy::Size { width, height },
                        Err(err) => {
                            measure_err = Some(err);
                            taffy::Size::ZERO
                        }
                    }
                },
            )
        },
    );
    if let Some(err) = measure_err {
        return Err(err);
    }
    compute.map_err(|e| css_err(format!("layout failed: {e}")))?;
    Ok(LayoutResult { tree, taffy_ids })
}

fn build_taffy(
    doc: &Doc,
    styles: &[Style],
    node_idx: usize,
    tree: &mut taffy::TaffyTree<usize>,
    taffy_ids: &mut [Option<taffy::NodeId>],
) -> Result<taffy::NodeId, RenderError> {
    let style = to_taffy_style(&styles[node_idx]);
    let node = &doc.nodes[node_idx];
    let id = if node.children.is_empty() {
        tree.new_leaf_with_context(style, node_idx)
    } else {
        let mut child_ids = Vec::with_capacity(node.children.len());
        for &child in &node.children {
            child_ids.push(build_taffy(doc, styles, child, tree, taffy_ids)?);
        }
        tree.new_with_children(style, &child_ids)
    }
    .map_err(|e| css_err(format!("layout tree build: {e}")))?;
    taffy_ids[node_idx] = Some(id);
    Ok(id)
}

fn to_dim(len: Option<Len>) -> taffy::Dimension {
    match len {
        None => taffy::Dimension::auto(),
        Some(Len::Px(px)) => taffy::Dimension::length(px),
        Some(Len::Percent(p)) => taffy::Dimension::percent(p),
    }
}

fn to_lpa(len: Option<Len>) -> taffy::LengthPercentageAuto {
    match len {
        None => taffy::LengthPercentageAuto::auto(),
        Some(Len::Px(px)) => taffy::LengthPercentageAuto::length(px),
        Some(Len::Percent(p)) => taffy::LengthPercentageAuto::percent(p),
    }
}

fn to_taffy_style(style: &Style) -> taffy::Style {
    let display = match style.display {
        CssDisplay::None => taffy::Display::None,
        CssDisplay::Flex | CssDisplay::Block => taffy::Display::Flex,
    };
    let flex_direction = match style.display {
        CssDisplay::Flex => match style.flex_direction {
            FlexDir::Row => taffy::FlexDirection::Row,
            FlexDir::RowReverse => taffy::FlexDirection::RowReverse,
            FlexDir::Column => taffy::FlexDirection::Column,
            FlexDir::ColumnReverse => taffy::FlexDirection::ColumnReverse,
        },
        // taffy build enables flexbox only: CSS block stacks as a flex column.
        CssDisplay::Block | CssDisplay::None => taffy::FlexDirection::Column,
    };
    let justify_content = match style.justify {
        Justify::Start => taffy::JustifyContent::FLEX_START,
        Justify::Center => taffy::JustifyContent::CENTER,
        Justify::End => taffy::JustifyContent::FLEX_END,
        Justify::SpaceBetween => taffy::JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => taffy::JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => taffy::JustifyContent::SPACE_EVENLY,
    };
    let align_items = match style.align {
        Align::Start => taffy::AlignItems::FLEX_START,
        Align::Center => taffy::AlignItems::CENTER,
        Align::End => taffy::AlignItems::FLEX_END,
        Align::Stretch => taffy::AlignItems::STRETCH,
    };
    taffy::Style {
        display,
        flex_direction,
        gap: taffy::Size {
            width: taffy::LengthPercentage::length(style.column_gap),
            height: taffy::LengthPercentage::length(style.row_gap),
        },
        padding: taffy::Rect {
            left: taffy::LengthPercentage::length(style.padding.left),
            right: taffy::LengthPercentage::length(style.padding.right),
            top: taffy::LengthPercentage::length(style.padding.top),
            bottom: taffy::LengthPercentage::length(style.padding.bottom),
        },
        margin: taffy::Rect {
            left: taffy::LengthPercentageAuto::length(style.margin.left),
            right: taffy::LengthPercentageAuto::length(style.margin.right),
            top: taffy::LengthPercentageAuto::length(style.margin.top),
            bottom: taffy::LengthPercentageAuto::length(style.margin.bottom),
        },
        size: taffy::Size {
            width: to_dim(style.width),
            height: to_dim(style.height),
        },
        min_size: taffy::Size {
            width: taffy::LengthPercentageAuto::auto(),
            height: to_lpa(style.min_height),
        },
        justify_content,
        align_items,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Raster + rotation
// ---------------------------------------------------------------------------

/// Round half away from zero to whole device pixels (spec §6: rounding
/// happens at the raster boundary, never in layout).
#[allow(clippy::cast_possible_truncation)]
fn round_px(v: f32) -> i32 {
    let r = if v >= 0.0 {
        (v + 0.5).floor()
    } else {
        (v - 0.5).ceil()
    };
    r as i32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn ceil_px(v: f32) -> u32 {
    if v <= 0.0 { 0 } else { v.ceil() as u32 }
}

struct Canvas {
    w: i32,
    h: i32,
    stride: usize,
    channels: Vec<Channel>,
    bits: Vec<Vec<u8>>,
}

impl Canvas {
    fn new(w: u16, h: u16, channels: &[Channel]) -> Self {
        let stride = stride_bytes(w);
        let len = stride * usize::from(h);
        Self {
            w: i32::from(w),
            h: i32::from(h),
            stride,
            channels: channels.to_vec(),
            bits: channels.iter().map(|_| vec![0u8; len]).collect(),
        }
    }

    fn channel_index(&self, channel: Channel) -> Option<usize> {
        self.channels.iter().position(|c| *c == channel)
    }

    /// Ink routing with red→black degradation on black-only panels.
    fn ink_index(&self, ink: Ink) -> Option<usize> {
        match ink {
            Ink::White => None,
            Ink::Black => self
                .channel_index(Channel::Black)
                .or_else(|| self.channel_index(Channel::Red)),
            Ink::Red => self
                .channel_index(Channel::Red)
                .or_else(|| self.channel_index(Channel::Black)),
        }
    }

    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    fn set_px(&mut self, ci: usize, x: i32, y: i32, ink: bool) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let ux = x as usize;
        let uy = y as usize;
        let idx = uy * self.stride + ux / 8;
        let mask = 0x80u8 >> (ux % 8);
        if let Some(bits) = self.bits.get_mut(ci) {
            if ink {
                bits[idx] |= mask;
            } else {
                bits[idx] &= !mask;
            }
        }
    }

    fn fill_rect(&mut self, ci: usize, x0: i32, y0: i32, x1: i32, y1: i32, ink: bool) {
        let x0 = x0.max(0);
        let y0 = y0.max(0);
        let x1 = x1.min(self.w);
        let y1 = y1.min(self.h);
        for y in y0..y1 {
            for x in x0..x1 {
                self.set_px(ci, x, y, ink);
            }
        }
    }

    fn clear_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        for ci in 0..self.channels.len() {
            self.fill_rect(ci, x0, y0, x1, y1, false);
        }
    }
}

struct Raster<'a> {
    doc: &'a Doc,
    styles: &'a [Style],
    tree: &'a taffy::TaffyTree<usize>,
    taffy_ids: &'a [Option<taffy::NodeId>],
    canvas: &'a mut Canvas,
    engine: &'a mut TextEngine,
    policy: TruncationPolicy,
    row_truncated: HashSet<usize>,
    overflow_x: f32,
    overflow_y: f32,
}

impl Raster<'_> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::too_many_lines
    )]
    fn draw_node(
        &mut self,
        node_idx: usize,
        abs_x: f32,
        abs_y: f32,
        clip: (i32, i32, i32, i32),
    ) -> Result<(), RenderError> {
        let style = self.styles[node_idx];
        if style.display == CssDisplay::None {
            return Ok(());
        }
        let Some(taffy_id) = self.taffy_ids[node_idx] else {
            return Err(css_err("layout: missing taffy node"));
        };
        let layout = self
            .tree
            .layout(taffy_id)
            .map_err(|e| css_err(format!("layout read: {e}")))?;
        let x = abs_x + layout.location.x;
        let y = abs_y + layout.location.y;
        let w = layout.size.width;
        let h = layout.size.height;

        let rx0 = round_px(x);
        let ry0 = round_px(y);
        let rx1 = round_px(x + w);
        let ry1 = round_px(y + h);

        // Box overflow against the inherited clip (parent box / panel).
        self.overflow_x = self.overflow_x.max((rx1 - clip.2) as f32);
        self.overflow_y = self.overflow_y.max((ry1 - clip.3) as f32);

        // Every box clips its own paint and its children (overflow: hidden
        // semantics — the CSS subset has no overflow property).
        let cx0 = rx0.max(clip.0);
        let cy0 = ry0.max(clip.1);
        let cx1 = rx1.min(clip.2);
        let cy1 = ry1.min(clip.3);
        let clip_eff = (cx0, cy0, cx1, cy1);

        if let Some(ink) = style.background {
            match ink {
                Ink::White => self.canvas.clear_rect(cx0, cy0, cx1, cy1),
                Ink::Black | Ink::Red => {
                    if let Some(ci) = self.canvas.ink_index(ink) {
                        self.canvas.fill_rect(ci, cx0, cy0, cx1, cy1, true);
                    }
                }
            }
        }

        if let Some(text) = self.doc.nodes[node_idx].text.clone() {
            self.draw_text(node_idx, &text, style, x, y, w, h, clip_eff)?;
        }

        for &child in &self.doc.nodes[node_idx].children {
            self.draw_node(child, x, y, clip_eff)?;
        }
        Ok(())
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    fn draw_text(
        &mut self,
        node_idx: usize,
        text: &str,
        style: Style,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        clip: (i32, i32, i32, i32),
    ) -> Result<(), RenderError> {
        let content_x = x + style.padding.left;
        let content_y = y + style.padding.top;
        let content_w = (w - style.padding.left - style.padding.right).max(0.0);
        let content_h = (h - style.padding.top - style.padding.bottom).max(0.0);
        let text_left = round_px(content_x).max(clip.0);
        let text_top = round_px(content_y).max(clip.1);
        let text_right = round_px(content_x + content_w).min(clip.2);
        let text_bottom = round_px(content_y + content_h).min(clip.3);
        let visible_h = (text_bottom - text_top).max(0) as f32;

        let bold = style.font_weight >= 600;
        let size = style.font_size;
        let line_h = resolved_line_height(&style);
        let row_idx = self.doc.nodes[node_idx].row;
        let ellipsis = self.policy == TruncationPolicy::Ellipsis && row_idx.is_some();
        let display = if ellipsis {
            self.engine.ellipsize(text, bold, size, content_w)?
        } else {
            text.to_string()
        };
        let lines = self.engine.wrap(&display, bold, size, Some(content_w))?;
        let natural_h = lines.len() as f32 * line_h;
        if natural_h > visible_h + 0.5 {
            self.overflow_y = self.overflow_y.max(natural_h - visible_h);
        }
        if let Some(idx) = row_idx {
            match self.policy {
                TruncationPolicy::Ellipsis => {
                    if display != text {
                        self.row_truncated.insert(idx);
                    }
                }
                TruncationPolicy::Clip => {
                    if natural_h > visible_h + 0.5
                        || lines.iter().any(|l| l.width > content_w + 0.5)
                    {
                        self.row_truncated.insert(idx);
                    }
                }
                TruncationPolicy::DropRow => {}
            }
        }

        let white_ink = style.color == Ink::White;
        let ink_idx = self.canvas.ink_index(style.color);
        let font = font_ref(bold)?;
        let metrics = font.metrics(&[]);
        let ascent_px = if metrics.units_per_em != 0 {
            size * metrics.ascent / f32::from(metrics.units_per_em)
        } else {
            size * 0.88
        };
        for (line_no, line) in lines.iter().enumerate() {
            if !white_ink && ink_idx.is_none() {
                continue;
            }
            let line_x = match style.text_align {
                TextAlign::Left => content_x,
                TextAlign::Center => content_x + (content_w - line.width) / 2.0,
                TextAlign::Right => content_x + content_w - line.width,
            };
            let line_top = content_y + line_no as f32 * line_h;
            let baseline = round_px(line_top + ascent_px);
            let glyphs = self.engine.shape_run(&line.text, bold, size)?;
            let mut pen_x = 0.0f32;
            for (gid, advance) in glyphs {
                let origin_x = round_px(line_x + pen_x);
                let mut scaler = self.engine.scale.builder(font).size(size).build();
                if let Some(image) = Render::new(&[Source::Outline])
                    .format(Format::Alpha)
                    .render(&mut scaler, gid)
                {
                    let gw = image.placement.width;
                    let gh = image.placement.height;
                    for row in 0..gh {
                        for col in 0..gw {
                            let alpha = image.data[(row * gw + col) as usize];
                            if alpha < 128 {
                                continue;
                            }
                            let px = origin_x + image.placement.left + col as i32;
                            let py = baseline - image.placement.top + row as i32;
                            if px < text_left
                                || px >= text_right
                                || py < text_top
                                || py >= text_bottom
                            {
                                continue;
                            }
                            if white_ink {
                                // White ink on a 1-bit plane punches paper back out.
                                for ci in 0..self.canvas.channels.len() {
                                    self.canvas.set_px(ci, px, py, false);
                                }
                            } else if let Some(ci) = ink_idx {
                                self.canvas.set_px(ci, px, py, true);
                            }
                        }
                    }
                }
                pen_x += advance;
            }
        }
        Ok(())
    }
}

fn get_bit(bits: &[u8], stride: usize, x: usize, y: usize) -> bool {
    let idx = y * stride + x / 8;
    bits.get(idx).is_some_and(|b| b & (0x80u8 >> (x % 8)) != 0)
}

fn set_bit(bits: &mut [u8], stride: usize, x: usize, y: usize) {
    let idx = y * stride + x / 8;
    if let Some(b) = bits.get_mut(idx) {
        *b |= 0x80u8 >> (x % 8);
    }
}

/// Rotate a packed MSB-first plane from logical to panel-native orientation.
/// 90/180/270 are clockwise rotations; odd widths keep the native stride.
fn rotate_bits(logical_w: u16, logical_h: u16, bits: &[u8], rotation: u16) -> (u16, u16, Vec<u8>) {
    let (native_w, native_h) = match rotation {
        90 | 270 => (logical_h, logical_w),
        _ => (logical_w, logical_h),
    };
    if rotation == 0 {
        return (native_w, native_h, bits.to_vec());
    }
    let src_stride = stride_bytes(logical_w);
    let dst_stride = stride_bytes(native_w);
    let mut out = vec![0u8; dst_stride * usize::from(native_h)];
    let lw = usize::from(logical_w);
    let lh = usize::from(logical_h);
    for ny in 0..usize::from(native_h) {
        for nx in 0..usize::from(native_w) {
            let (sx, sy) = match rotation {
                90 => (ny, lh - 1 - nx),
                180 => (lw - 1 - nx, lh - 1 - ny),
                270 => (lw - 1 - ny, nx),
                _ => (nx, ny),
            };
            if get_bit(bits, src_stride, sx, sy) {
                set_bit(&mut out, dst_stride, nx, ny);
            }
        }
    }
    (native_w, native_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::eta::{EtaError, Transport};
    use crate::contracts::model::{Bilingual, EtaRow, Health, StatusStrip};

    fn panel(w: u16, h: u16, rotation: u16, channels: &[Channel]) -> PanelGeometry {
        PanelGeometry {
            width: w,
            height: h,
            rotation,
            channels: channels.to_vec(),
        }
    }

    fn row(route: &str, en: &str, zh: &str) -> EtaRow {
        EtaRow {
            route_label: route.into(),
            destination: Bilingual {
                en: en.into(),
                zh_hant: zh.into(),
            },
            transport: Transport::Kmb,
            stop_label: None,
            minutes: Some(3),
            clock: Some("14:05".into()),
            extras: None,
            is_scheduled: false,
            is_arriving: false,
            error: None,
        }
    }

    const T_HTML: &str = r#"<div class="root flex flex-col">
  <div class="title">{{title}}</div>
  <div class="rows flex flex-col">
    <div class="row flex flex-row items-center justify-between">
      <div class="left flex flex-row items-center">
        <div class="route">{{route_label}}</div>
        <div class="body flex flex-col">
          <div class="dest">{{destination}}</div>
          <div class="stop">{{stop_label}}</div>
          <div class="extras">{{extras}}</div>
        </div>
      </div>
      <div class="eta flex flex-col items-end justify-center">
        <div class="eta-primary">{{eta_primary}}</div>
        <div class="eta-secondary">{{eta_secondary}}</div>
      </div>
      <div class="msg">{{msg}}</div>
    </div>
  </div>
  <div class="rule"></div>
  <div class="strip flex flex-row items-center justify-between">
    <div class="stale">{{stale}}</div>
    <div class="age">{{age}}</div>
    <div class="health">{{health}}</div>
  </div>
</div>"#;

    const T_CSS: &str = r"
.root { display: flex; flex-direction: column; width: 100%; height: 100%; padding: 2px; gap: 1px; background-color: #fff; color: #000; }
.title { font-size: 12px; font-weight: 700; line-height: 14px; }
.rows { display: flex; flex-direction: column; gap: 0px; }
.row { display: flex; flex-direction: row; align-items: center; justify-content: space-between; gap: 2px; min-height: 18px; }
.left { display: flex; flex-direction: row; align-items: center; gap: 2px; }
.route { width: 20px; height: 14px; line-height: 14px; font-size: 11px; font-weight: 700; text-align: center; background-color: #000; color: #fff; }
.body { display: flex; flex-direction: column; gap: 0px; }
.dest { font-size: 12px; font-weight: 700; line-height: 14px; }
.stop { font-size: 10px; font-weight: 400; line-height: 12px; }
.extras { font-size: 10px; font-weight: 400; line-height: 12px; }
.eta { display: flex; flex-direction: column; align-items: flex-end; justify-content: center; gap: 0px; }
.eta-primary { font-size: 16px; font-weight: 700; line-height: 18px; text-align: right; }
.eta-secondary { font-size: 10px; font-weight: 400; line-height: 12px; text-align: right; }
.msg { font-size: 10px; font-weight: 400; line-height: 12px; text-align: right; }
.rule { height: 1px; min-height: 1px; background-color: #000; }
.strip { display: flex; flex-direction: row; align-items: center; justify-content: space-between; min-height: 12px; font-size: 10px; font-weight: 400; line-height: 12px; }
.stale { font-weight: 700; }
.age { font-weight: 400; }
.health { font-weight: 400; }
.eta-arriving { background-color: #f00; color: #fff; }
.route-arriving { background-color: #f00; color: #fff; }
.route-mtr { background-color: #f00; color: #fff; }
";

    fn test_template() -> Template {
        Template {
            id: "test.rows",
            html: T_HTML,
            css: T_CSS,
            channels: &[Channel::Black, Channel::Red],
            max_rows: 6,
            truncation: TruncationPolicy::Ellipsis,
        }
    }

    fn rich_model(locale: Locale) -> RenderModel {
        let mut r1 = row("1A", "Central", "中環");
        r1.stop_label = Some(Bilingual {
            en: "Sai Yeung Choi Street".into(),
            zh_hant: "西洋菜街".into(),
        });
        let mut r2 = row("荃灣綫", "Central", "中環");
        r2.transport = Transport::MtrHeavy;
        r2.is_arriving = true;
        r2.minutes = Some(0);
        r2.clock = Some("14:02".into());
        let mut r3 = row("101", "Kennedy Town", "堅尼地城");
        r3.minutes = None;
        r3.clock = None;
        r3.error = Some(EtaError::Empty);
        RenderModel::new(
            locale,
            Some("Test title".into()),
            EtaFormat::Mixed,
            vec![r1, r2, r3],
            Some(StatusStrip {
                stale: true,
                data_age_secs: Some(180),
                health: Health::Degraded,
            }),
            6,
            TruncationPolicy::Ellipsis,
        )
        .unwrap()
    }

    #[test]
    fn determinism_three_runs_identical_plane_bytes() {
        let model = rich_model(Locale::ZhHantHk);
        let template = test_template();
        let p = panel(160, 100, 0, &[Channel::Black, Channel::Red]);
        let mut first: Option<(Vec<u8>, Vec<u8>, u64)> = None;
        for _ in 0..3 {
            let out = render(&model, &template, p.clone()).unwrap();
            let black = out.frame.packed(Channel::Black).unwrap().to_vec();
            let red = out.frame.packed(Channel::Red).unwrap().to_vec();
            let hash = out.frame.content_hash();
            assert!(black.iter().any(|b| *b != 0), "black plane has ink");
            assert!(red.iter().any(|b| *b != 0), "red plane has ink");
            if let Some((fb, fr, fh)) = &first {
                assert_eq!(&black, fb, "black plane bytes stable across runs");
                assert_eq!(&red, fr, "red plane bytes stable across runs");
                assert_eq!(&hash, fh, "content hash stable across runs");
            } else {
                first = Some((black, red, hash));
            }
        }
    }

    #[test]
    fn red_degrades_to_black_on_black_only_panel() {
        let model = rich_model(Locale::ZhHantHk);
        let template = test_template();
        let out = render(&model, &template, panel(160, 100, 0, &[Channel::Black])).unwrap();
        assert_eq!(out.frame.channels(), vec![Channel::Black]);
        let black = out.frame.packed(Channel::Black).unwrap();
        assert!(black.iter().any(|b| *b != 0));
    }

    const BOX_HTML: &str = r#"<div class="screen"><div class="box"></div></div>"#;
    const BOX_CSS: &str = r"
.screen { display: flex; flex-direction: column; width: 100%; height: 100%; }
.box { width: 10px; height: 2px; background-color: #000; }
";

    #[test]
    fn hand_computed_box_plane_bytes() {
        let template = Template {
            id: "test.box",
            html: BOX_HTML,
            css: BOX_CSS,
            channels: &[Channel::Black],
            max_rows: 1,
            truncation: TruncationPolicy::Clip,
        };
        let model = RenderModel::new(
            Locale::En,
            None,
            EtaFormat::Mixed,
            vec![],
            None,
            1,
            TruncationPolicy::Clip,
        )
        .unwrap();
        let out = render(&model, &template, panel(16, 2, 0, &[Channel::Black])).unwrap();
        // 16x2, stride 2; box covers x=0..9 on both rows:
        // byte0 = 0xFF, byte1 bits 7,6 = 0xC0.
        assert_eq!(
            out.frame.packed(Channel::Black).unwrap(),
            &[0xFF, 0xC0, 0xFF, 0xC0]
        );
        assert!(out.warnings.is_empty(), "no warnings: {:?}", out.warnings);
    }

    #[test]
    fn single_ascii_row_paints_ink_in_known_box() {
        let html = r#"<div class="root"><div class="line">{{title}}</div></div>"#;
        let css = r"
.root { display: flex; flex-direction: column; width: 100%; height: 100%; }
.line { font-size: 16px; line-height: 20px; }
";
        let template = Template {
            id: "test.line",
            html,
            css,
            channels: &[Channel::Black],
            max_rows: 1,
            truncation: TruncationPolicy::Clip,
        };
        let model = RenderModel::new(
            Locale::En,
            Some("A".into()),
            EtaFormat::Relative,
            vec![],
            None,
            1,
            TruncationPolicy::Clip,
        )
        .unwrap();
        let out = render(&model, &template, panel(32, 20, 0, &[Channel::Black])).unwrap();
        let bits = out.frame.packed(Channel::Black).unwrap();
        assert!(bits.iter().any(|b| *b != 0), "ASCII glyph rendered ink");
        // Ink confined to the line box (top 20 rows, left 32 cols).
        let mut ink_pixels = 0usize;
        for y in 0..20u16 {
            for x in 0..32u16 {
                if out.frame.get(Channel::Black, x, y).unwrap() {
                    ink_pixels += 1;
                }
            }
        }
        assert!(ink_pixels > 10, "got {ink_pixels} ink pixels");
    }

    #[test]
    fn bilingual_picked_once_by_model_locale() {
        let en = rich_model(Locale::En);
        let zh = rich_model(Locale::ZhHantHk);
        let doc_en = bind_template(T_HTML, "test.rows", &en, 6).unwrap();
        let doc_zh = bind_template(T_HTML, "test.rows", &zh, 6).unwrap();
        let texts = |doc: &Doc| -> Vec<String> {
            doc.nodes.iter().filter_map(|n| n.text.clone()).collect()
        };
        let en_texts = texts(&doc_en);
        let zh_texts = texts(&doc_zh);
        assert!(en_texts.iter().any(|t| t == "Central"));
        assert!(zh_texts.iter().any(|t| t == "中環"));
        assert!(en_texts.iter().any(|t| t == "No upcoming departures"));
        assert!(zh_texts.iter().any(|t| t == "暫無班次"));
        assert!(en_texts.iter().any(|t| t == "180m" || t == "3m"));
        assert!(en_texts.iter().any(|t| t == "degraded"));
        assert!(zh_texts.iter().any(|t| t == "不穩定"));
        // Error row drops .eta and keeps .msg; two of three rows keep .eta.
        let eta_nodes = doc_zh
            .nodes
            .iter()
            .filter(|n| has_class(&n.classes, "eta"))
            .count();
        assert_eq!(eta_nodes, 2);
        let msg_nodes = doc_zh
            .nodes
            .iter()
            .filter(|n| has_class(&n.classes, "msg"))
            .count();
        assert_eq!(msg_nodes, 1);
    }

    #[test]
    fn state_hooks_added_to_row_elements() {
        let model = rich_model(Locale::En);
        let doc = bind_template(T_HTML, "test.rows", &model, 6).unwrap();
        let has = |class: &str, extra: &str| {
            doc.nodes
                .iter()
                .any(|n| has_class(&n.classes, class) && has_class(&n.classes, extra))
        };
        assert!(has("route", "route-kmb"));
        assert!(has("route", "route-mtr"));
        assert!(has("eta-primary", "eta-arriving"));
        assert!(has("route", "route-arriving"));
    }

    #[test]
    fn strip_omitted_when_status_none_and_dropped_when_too_small() {
        let mut model = rich_model(Locale::En);
        model.status = None;
        let doc = bind_template(T_HTML, "test.rows", &model, 6).unwrap();
        assert!(
            !doc.nodes
                .iter()
                .any(|n| has_class(&n.classes, "strip") || has_class(&n.classes, "rule"))
        );

        let model = rich_model(Locale::En);
        let out = render(
            &model,
            &test_template(),
            panel(160, 8, 0, &[Channel::Black]),
        )
        .unwrap();
        assert!(out.warnings.contains(&RenderWarning::StripDropped));
    }

    const TRUNC_HTML: &str = r#"<div class="root"><div class="rows"><div class="row"><div class="dest">{{destination}}</div></div></div></div>"#;
    const TRUNC_CSS: &str = r"
.root { display: flex; flex-direction: column; width: 100%; height: 100%; }
.rows { display: flex; flex-direction: column; }
.row { display: flex; flex-direction: row; }
.dest { width: 40px; height: 16px; font-size: 12px; line-height: 14px; }
";

    fn trunc_model() -> RenderModel {
        let mut r = row("1", "Central Central Central", "中環站出口中環站出口");
        r.minutes = Some(2);
        RenderModel::new(
            Locale::ZhHantHk,
            None,
            EtaFormat::Relative,
            vec![r],
            None,
            1,
            TruncationPolicy::Ellipsis,
        )
        .unwrap()
    }

    #[test]
    fn clip_and_ellipsis_truncate_long_cjk_destination() {
        let model = trunc_model();
        let clip_tpl = Template {
            id: "test.clip",
            html: TRUNC_HTML,
            css: TRUNC_CSS,
            channels: &[Channel::Black],
            max_rows: 1,
            truncation: TruncationPolicy::Clip,
        };
        let ell_tpl = Template {
            id: "test.ell",
            html: TRUNC_HTML,
            css: TRUNC_CSS,
            channels: &[Channel::Black],
            max_rows: 1,
            truncation: TruncationPolicy::Ellipsis,
        };
        let p = panel(80, 40, 0, &[Channel::Black]);
        let clip = render(&model, &clip_tpl, p.clone()).unwrap();
        let ell = render(&model, &ell_tpl, p).unwrap();
        assert!(clip.warnings.iter().any(|w| matches!(
            w,
            RenderWarning::RowTruncated {
                index: 0,
                policy: TruncationPolicy::Clip
            }
        )));
        assert!(
            clip.warnings
                .iter()
                .any(|w| matches!(w, RenderWarning::LayoutOverflow { axis: "y", .. }))
        );
        assert!(ell.warnings.iter().any(|w| matches!(
            w,
            RenderWarning::RowTruncated {
                index: 0,
                policy: TruncationPolicy::Ellipsis
            }
        )));
        assert!(
            !ell.warnings
                .iter()
                .any(|w| matches!(w, RenderWarning::LayoutOverflow { .. }))
        );
        assert_ne!(
            clip.frame.packed(Channel::Black).unwrap(),
            ell.frame.packed(Channel::Black).unwrap(),
            "ellipsis changes the raster vs clip"
        );
    }

    #[test]
    fn css_unknown_property_and_value_fail_loud() {
        let err = parse_css(".a { border: 1px solid #000; }").unwrap_err();
        let RenderError::Css { message } = err else {
            panic!("expected Css error");
        };
        assert!(
            message.contains("border"),
            "message names property: {message}"
        );

        let err = parse_css(".a { display: grid; }").unwrap_err();
        let RenderError::Css { message } = err else {
            panic!("expected Css error");
        };
        assert!(
            message.contains("display"),
            "message names property: {message}"
        );

        assert!(parse_css("#id { color: #000; }").is_err());
        assert!(parse_css(".a { color: ; }").is_err());
        assert!(parse_css(".a { color: #123456; }").is_err());
    }

    #[test]
    fn html_parser_subset() {
        let raw = parse_html(r#"<!-- c --><div class="a b"><span class="c">hi</span><br/></div>"#)
            .unwrap();
        let Raw::Element { children, .. } = raw else {
            panic!("root element");
        };
        assert_eq!(children.len(), 1);
        let Raw::Element { classes, children } = &children[0] else {
            panic!("div");
        };
        assert_eq!(classes, &vec!["a".to_string(), "b".to_string()]);
        assert_eq!(children.len(), 2);
        assert!(parse_html("<div id=\"x\"></div>").is_err());
        assert!(parse_html("<div><span></div>").is_err());
        assert!(parse_html("<div>").is_err());
    }

    #[test]
    #[allow(clippy::many_single_char_names)]
    fn rotation_odd_width_hand_computed() {
        // 5x3 logical plane, stride 1: pixels (0,0), (1,0), (4,2).
        let mut src = vec![0u8; 3];
        set_bit(&mut src, 1, 0, 0);
        set_bit(&mut src, 1, 1, 0);
        set_bit(&mut src, 1, 4, 2);
        assert_eq!(src, vec![0xC0, 0x00, 0x08]);

        let (w, h, r90) = rotate_bits(5, 3, &src, 90);
        assert_eq!((w, h), (3, 5));
        assert_eq!(r90, vec![0x20, 0x20, 0x00, 0x00, 0x80]);

        let (w, h, r180) = rotate_bits(5, 3, &src, 180);
        assert_eq!((w, h), (5, 3));
        assert_eq!(r180, vec![0x80, 0x00, 0x18]);

        let (w, h, r270) = rotate_bits(5, 3, &src, 270);
        assert_eq!((w, h), (3, 5));
        assert_eq!(r270, vec![0x20, 0x00, 0x00, 0x80, 0x80]);

        // Four 90-degree turns are the identity at odd width.
        let (_, _, a) = rotate_bits(5, 3, &src, 90);
        let (_, _, b) = rotate_bits(3, 5, &a, 90);
        let (_, _, c) = rotate_bits(5, 3, &b, 90);
        let (w, h, d) = rotate_bits(3, 5, &c, 90);
        assert_eq!((w, h), (5, 3));
        assert_eq!(d, src);
    }

    #[test]
    fn rotation_is_applied_post_raster() {
        let template = Template {
            id: "test.box",
            html: BOX_HTML,
            css: BOX_CSS,
            channels: &[Channel::Black],
            max_rows: 1,
            truncation: TruncationPolicy::Clip,
        };
        let model = RenderModel::new(
            Locale::En,
            None,
            EtaFormat::Mixed,
            vec![],
            None,
            1,
            TruncationPolicy::Clip,
        )
        .unwrap();
        // Panel-native 2x16 rotated 90 => logical 16x2, box at top-left of
        // logical surface lands top-right of native surface after 90 CW.
        let out = render(&model, &template, panel(2, 16, 90, &[Channel::Black])).unwrap();
        assert_eq!((out.frame.width(), out.frame.height()), (2, 16));
        assert!(out.frame.get(Channel::Black, 0, 0).unwrap());
        assert!(out.frame.get(Channel::Black, 1, 0).unwrap());
        assert!(out.frame.get(Channel::Black, 0, 9).unwrap());
        assert!(!out.frame.get(Channel::Black, 0, 10).unwrap());
    }

    #[test]
    fn template_format_drives_eta_slots_not_model_format() {
        let model = rich_model(Locale::En);
        let abs = resolve_model(&model, "wide.absolute", true);
        assert!(abs.rows.iter().all(|r| r.eta_secondary.is_empty()));
        let mix = resolve_model(&model, "wide.mixed", true);
        assert_eq!(mix.rows[0].eta_secondary, "14:05");
        let no_slot = resolve_model(&model, "wide.mixed", false);
        assert!(no_slot.rows.iter().all(|r| r.eta_secondary.is_empty()));
    }

    #[test]
    fn text_measure_is_memoized() {
        let mut engine = TextEngine::new();
        let a = engine
            .measure(
                "ABC",
                false,
                12.0,
                14.0,
                MeasureMode::Definite(100.0),
                false,
            )
            .unwrap();
        assert_eq!(engine.memo.len(), 1);
        let b = engine
            .measure(
                "ABC",
                false,
                12.0,
                14.0,
                MeasureMode::Definite(100.0),
                false,
            )
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(engine.memo.len(), 1, "second measure hit the memo");
        let _ = engine
            .measure("ABC", true, 12.0, 14.0, MeasureMode::Definite(100.0), false)
            .unwrap();
        assert_eq!(engine.memo.len(), 2, "bold is a distinct key");
    }

    #[test]
    fn canonical_templates_render_on_their_panels() {
        let fixture = include_str!("../../tests/fixtures/render/wide_mixed.json");
        let model: RenderModel = serde_json::from_str(fixture).unwrap();
        let templates = crate::render::templates::canonical();
        for t in &templates {
            let (w, h, chans): (u16, u16, &[Channel]) = match t.id.split_once('.').unwrap().0 {
                "wide" => (480, 280, &[Channel::Black, Channel::Red]),
                "square" => (400, 300, &[Channel::Black, Channel::Red]),
                _ => (80, 128, &[Channel::Black]),
            };
            let out = render(&model, t, panel(w, h, 0, chans))
                .unwrap_or_else(|e| panic!("{} failed: {e}", t.id));
            assert_eq!((out.frame.width(), out.frame.height()), (w, h));
        }
        let err_tpl = crate::render::templates::error_template();
        let out = render(&model, &err_tpl, panel(200, 200, 0, &[Channel::Black]))
            .unwrap_or_else(|e| panic!("error template failed: {e}"));
        assert_eq!(out.frame.width(), 200);
    }
}
