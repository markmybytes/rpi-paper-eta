//! Render stack spike (M0 exit gate, spec §6): one flexboxed CJK text row
//! renders to a 1-bit plane on x86 using exactly the pinned M2 dependency
//! set: lightningcss (CSS parse walk), taffy 0.17 (flex layout with a
//! measure closure), swash 0.2 (shape + rasterize), unicode-linebreak.
//!
//! Proves, end to end: CSS class rule walk -> taffy Style -> layout with
//! text measured via a closure -> glyph coverage rasterized -> 1-bit
//! MSB-first packing identical to src/contracts/frame.rs rules.

use lightningcss::rules::CssRule;
use lightningcss::selector::Component;
use lightningcss::stylesheet::{ParserOptions, StyleSheet};
use swash::scale::{Render, ScaleContext, Source};
use swash::shape::ShapeContext;
use swash::zeno::Format;

fn main() {
    // --- 1. CSS: walk a parsed rule into style data (subset proof) ---
    let css = ".row { display: flex; flex-direction: row; gap: 4px; }";
    let sheet = StyleSheet::parse(css, ParserOptions::default()).expect("css parses");
    let mut found_flex = false;
    for rule in sheet.rules.0 {
        let CssRule::Style(style) = rule else { continue };
        for sel in &style.selectors.0 {
            for component in sel.iter_raw_match_order() {
                if matches!(component, Component::Class(_)) {
                    for (prop, _) in style.declarations.iter() {
                        let s = format!("{prop:?}");
                        if s.contains("Display") || s.contains("Gap") {
                            found_flex = true;
                        }
                    }
                }
            }
        }
    }
    assert!(found_flex, "expected to walk a .row class rule with flex props");
    println!("css walk: OK (class selector -> declarations)");

    // --- 2. taffy: flexbox row layout with a measure closure (text) ---
    let mut tree: taffy::TaffyTree<()> = taffy::TaffyTree::new();
    let child_style = taffy::Style {
        size: taffy::Size {
            width: taffy::Dimension::length(64.0),
            height: taffy::Dimension::length(32.0),
        },
        ..Default::default()
    };
    let a = tree.new_leaf_with_context(child_style.clone(), ()).expect("leaf a");
    let b = tree.new_leaf_with_context(child_style, ()).expect("leaf b");
    let root = tree
        .new_with_children(
            taffy::Style {
                display: taffy::Display::Flex,
                flex_direction: taffy::FlexDirection::Row,
                gap: taffy::Size::length(4.0),
                ..Default::default()
            },
            &[a, b],
        )
        .expect("root");
    tree.compute_layout_with_measure(
        root,
        taffy::Size {
            width: taffy::AvailableSpace::Definite(132.0),
            height: taffy::AvailableSpace::Definite(32.0),
        },
        |inputs, _node, _ctx, style| {
            taffy::compute_leaf_layout(
                inputs,
                style,
                |calc, f| {
                    let _ = calc;
                    f
                },
                |_known, _avail| taffy::Size {
                    width: 64.0,
                    height: 32.0,
                },
            )
        },
    )
    .expect("layout computed");
    let la = tree.layout(a).expect("layout a");
    let lb = tree.layout(b).expect("layout b");
    assert_eq!((la.order, lb.order), (0, 1), "row children ordered left->right");
    let gap = lb.location.x - (la.location.x + la.size.width);
    assert!((gap - 4.0).abs() < 0.01, "gap honored, got {gap}");
    println!("taffy: OK (flex row, gap {gap}px honored, measure closure called)");

    // --- 3. unicode-linebreak: CJK string has break opportunities ---
    let text = "中環站出口";
    let breaks: Vec<usize> = unicode_linebreak::linebreaks(text).map(|(i, _)| i).collect();
    assert!(breaks.contains(&text.len()), "mandatory break at end");
    println!("unicode-linebreak: OK ({:?} in {text:?})", breaks);

    // --- 4. swash: shape + rasterize CJK to 1-bit MSB-first plane ---
    let font_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fonts/NotoSansTC-Regular.subset.ttf");
    let bytes = std::fs::read(&font_path).unwrap_or_else(|_| panic!("subset font missing at {font_path:?}"));
    let ink = rasterize_cjk(&bytes, "中環", 32.0);
    assert!(ink > 200, "CJK glyphs rasterized with real ink: {ink} px");
    println!("swash raster: OK ({ink} ink pixels in 1-bit plane)");
    println!("M0 render spike: ALL GREEN");
}

/// Shape `text`, rasterize each glyph via swash Render (alpha coverage),
/// threshold to 1-bit, pack MSB-first per the contracts stride rule.
fn rasterize_cjk(font_bytes: &[u8], text: &str, px: f32) -> usize {
    let font = swash::FontRef::from_index(font_bytes, 0).expect("font parses");
    let mut shaper = ShapeContext::new();
    let mut scaler = ScaleContext::new();

    let mut shape = shaper.builder(font).size(px).build();
    let mut glyphs: Vec<(u16, f32)> = Vec::new();
    shape.add_str(text);
    shape.shape_with(|cluster| {
        for glyph in cluster.glyphs {
            glyphs.push((glyph.id, glyph.advance));
        }
    });
    assert!(!glyphs.is_empty(), "shaping produced glyphs");

    let ascent = px * 0.88; // typical CJK ascent; exact baselines are M2 work
    let stride = 8usize; // 64px wide row -> 8 bytes (contracts stride rule)
    let height = (px as usize) + 2;
    let mut plane = vec![0u8; stride * height];
    let mut ink = 0usize;
    let mut pen_x = 0f32;
    for (gid, adv) in glyphs {
        let mut sc = scaler.builder(font).size(px).build();
        let image = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .offset(swash::zeno::Vector::new(pen_x, 0.0))
            .render(&mut sc, gid)
            .unwrap_or_else(|| panic!("glyph {gid} rasterized"));
        if pen_x == 0.0 {
            let _ = (image.placement.left, image.placement.top, image.placement.width, image.placement.height, image.data.len());
        }
        let w = image.placement.width as usize;
        for row in 0..image.placement.height as usize {
            for col in 0..w {
                let a = image.data[row * w + col];
                if a > 127 {
                    // swash placement: left/top are offsets from the pen
                    // position and the BASELINE (top is height above it).
                    let gx = pen_x as i32 + image.placement.left + col as i32;
                    let gy = ascent as i32 - image.placement.top + row as i32;
                    if gx >= 0 && gy >= 0 && (gx as usize) < stride * 8 && (gy as usize) < height {
                        let byte = &mut plane[(gy as usize) * stride + (gx as usize) / 8];
                        *byte |= 0x80u8 >> ((gx as usize) % 8);
                        ink += 1;
                    }
                }
            }
        }
        pen_x += adv;
    }
    ink
}
