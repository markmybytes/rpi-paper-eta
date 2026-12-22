# render-spike — M0 exit gate (spec §6)

Proves the pinned M2 dependency set renders one flexboxed CJK text row to a
1-bit MSB-first plane on x86, end to end:

- `lightningcss` (alpha.72): `StyleSheet::parse` → walk `rules.0` →
  `StyleRule` → `selectors.0` → `iter_raw_match_order()` → `Component::Class`
  → `declarations.iter()`.
- `taffy` 0.17: `new_leaf_with_context` / `new_with_children`,
  `Dimension::length`, `compute_layout_with_measure` with a text measure
  closure via `taffy::compute_leaf_layout`.
- `swash` 0.2: shape via `ShapeContext`, rasterize via
  `Render::new(&[Source::Outline]).format(Format::Alpha)`;
  **placement.left is the bearing from the pen, placement.top is the height
  above the baseline** — stamp `gy = baseline - top + row` or nothing lands
  in the plane (hard-won, do not relearn).
- `unicode-linebreak` 0.1.5: CJK break opportunities verified.

Run from the repo root:
`cargo run --manifest-path spikes/render-spike/Cargo.toml` — the font path is
resolved relative to the spike crate via `CARGO_MANIFEST_DIR`.

This spike is evidence, not the engine: M2 T2.1 builds the real glue.
Alpha pins are exact on purpose (`=1.0.0-alpha.72`, `=0.17.0`, `=0.2.11`,
`=0.1.5`) — no floating versions in the render path, goldens depend on it.
