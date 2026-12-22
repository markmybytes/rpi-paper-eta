# M2 gate review — designer pass on rendered templates (plan §4)

Reviewer: design gate (M2), 2026-12-22. Branch `m1-provider`.
Scope: the six freshly generated 1-bit renders in `docs/renders/` vs
`src/render/templates.rs` + `src/render/templates/*.css` and spec §6.
**All six images were viewed** (wide black/red, square black/red, tall black, error).
Channel reading below maps each PNG to its CSS channel: black-plane PNGs show
`#000` content, red-plane PNGs show the `#f00` content; the physical panel
composites the two, so red-only elements are *co-located* with black content,
not floating replacements.

Render data (wide/square `mixed` fixtures) exercises: 6/4 rows incl. two
same-route `1A` bookmarks (one arriving → red badge + red numeral), an MTR row
(`荃灣綫`, badge red via `route-mtr`, numeral `0` red via `eta-arriving`),
stop_label, a scheduled row, an error row (`暫無班次`), stale strip (`~`/`3m`/health).

---

## Q1 — wide row_6_eta_3 density (38px/row on 480×280)

**KEEP.** Six 38px rows read comfortably: 20px right-aligned numeral over a
13px clock forms a clean ETA column; 15px bold destination over a 10px muted
stop/extras line keeps hierarchy obvious; nothing touches (rows show visible
leading, not cramming). Route badge 64px holds 3-CJK labels. On a 4.2"-class
panel (~115 ppi) the 15px destination is ~3.3 mm — fine; the 10px stop line is
the thinnest element and is acceptable for auxiliary text.
Follow-up nudge (optional, no gate impact): wide `.dest` 15→16px fits the
unchanged 38px budget (16+11 = 27 ≤ 38) if M4 screens want a touch more punch.

## Q2 — status strip real estate (wide/square)

**KEEP.** One 11px/12px line bottom-right/left split (`~` · `3m` · health)
fits and renders; budget check holds (wide total 277 ≤ 280). At ~2.7 mm cap
height it is auxiliary-scale, which is right — staleness is a trust signal,
not a headline, and the bold `~` reads even when the age text is small.
The wide budget has only 3px slack, so there is no room to grow it without
spending a row; not worth it.

## Q3 — zh linebreaking

**CHANGE** (verification gap, not a rendering defect). Every destination in
the render fixtures fits its line — no mid-glyph cuts, no stray gaps, parens
sit naturally — but *nothing overflows*, so the current renders verify
nothing about `Clip`/`Ellipsis` or CJK linebreaking. M0 pinned exactly this
golden coverage; the render gallery should show it too.
Instruction (template-lane fixture, engine lane owns the breaking itself):
add one row with a CJK destination longer than the line — e.g. zh
「調景嶺站將軍澳綫轉乘通道出口A」— to the `mixed` render fixtures so the
gallery shows an ellipsized/line-broken wide row. Confirm no glyph is split
and the ellipsis lands after a whole glyph.

## Q4 — red channel usage

**CHANGE** (minor, follow-up). The red content is meaningful, not noise:
red numeral = arriving now, red badge = rail operator. But two different
meanings share one visual form — `.route-arriving` and `.route-mtr`/
`.route-lrt` both render as a solid red badge, so an arriving bus route
badge is indistinguishable from an MTR badge in the red plane.
Instruction (`has_red.css`): delete the `.route-arriving` rule (it falls
back to `states.css` black badge). Arriving rows keep their red `0`
(`.eta-arriving`), badges then encode operator identity only; arriving
emphasis still outranks operator accent because it is the only red glyph.
Square red plane confirms the sparse red channel composites cleanly over
the black plane (荃灣綫 badge sits exactly on the badge-less black row).

## Q5 — tall 80×128 degradation

**CHANGE** (minor, follow-up). Three two-line rows (route+ETA / destination)
with stop/extras hidden keeps the core glanceable content and the 9px CJK
destination fits; the degradation itself is acceptable. But the current
budget is only 3px short of fitting the strip (131 vs 128), and the panel
currently shows stale-or-dead data with *zero* indication — a trust bug on
the panel most likely to outlive its data. The 12px of unused height under
the rows buys it back.
Instruction (`tall_mixed.css`): `.row { min-height: 30px }` (from 32px;
content 14+11 = 25 still fits). New total = 4 padding + 6 gaps + 14 title
+ 90 rows + 1 rule + 10 strip = 125 ≤ 128, so the engine keeps the strip
and tall regains the `~`/age/health line at no row-count cost.

## Q6 — error template

**KEEP.** Inverted headline band (24px en) over a 20px zh subline, centered,
generous whitespace, black-only: readable and calm, correctly louder than
the list templates but not alarming. (The render fixture fills it with the
benign "No upcoming departures / 暫無班次" — that is fixture content, not a
template issue; the hard-failure wording slot works the same.)

## Q7 — M0 findings landing check

All four landed as intended:

- **locale selector** — landed (`Locale` on RenderModel; fixtures render
  zh_Hant_HK end-to-end; strip/row labels localized, no mixed-language leak).
- **group title** — landed; `{{title}}` renders as the top line on wide,
  square and tall.
- **red arriving emphasis** — landed; `.eta-arriving` red numeral verified
  in both red planes (minus the badge-semantics nit in Q4).
- **stop_label/extras hidden on tall** — landed; `.stop`/`.extras` are
  `display:none` and the renders show destination-only second lines.

No M0 regressions found.

---

## Summary

| Q | Verdict | Note |
|---|---------|------|
| 1 | KEEP | density budget reads cleanly at 6×38px |
| 2 | KEEP | strip fits, right scale for auxiliary info |
| 3 | CHANGE | add an overflowing-CJK render fixture (verification gap) |
| 4 | CHANGE | drop `.route-arriving` from has_red.css; red badge = operator only |
| 5 | CHANGE | tall `.row` 32→30px so the strip fits (staleness signal) |
| 6 | KEEP | error block readable and calm |
| 7 | — | all M0 findings landed; no regressions |

Counts: **3 KEEP / 3 CHANGE** — all three changes are small, independent
follow-ups (one fixture, two CSS one-liners); none blocks M4 screen work.

m2 gate: PASS
