# M0 design review — schema/contract freeze gate (T0.6)

Reviewer: design gate attendee, 2026-12-22. Branch `m0-skeleton`.
Scope: `docs/REWRITE_SPEC.md` §§4/6/9/10 vs `src/contracts/{model,schedule,eta,panel}.rs`.
Contracts are frozen at M0; a later change needs a written rework note (AGENTS.md), and the
SQLite schema has **no migrations** — a missed column is a rebuild. So the bar for "add it now"
is low and the bar for "discover it in M2" is high.

---

## 1. Can the 3×3 template matrix be built from RenderModel alone?

**BLOCKER — RenderModel has no locale selector.**
`EtaRow.destination`/`extras` are `Bilingual` (en + zh_Hant_HK) pairs, and the module doc says
"locale resolution happens *before* the model is built … the render engine never does i18n".
Those two statements contradict: if the model carries *both* languages, *something* must pick
one at render time, and `RenderModel` carries no field to pick with. Templates are static
embedded files keyed by `(aspect class, eta_format)` — they cannot branch on locale either.
A panel rendering en-only would violate §2 ("en + zh_Hant_HK from day one").
**Proposed field**: `locale: Locale` (exhaustive enum `En | ZhHant`) on `RenderModel`.
Templates/ engine then select from the existing `Bilingual` pairs — smallest change, keeps the
pair shape, and it is the same input the status strip needs (finding 2).

**BLOCKER — RenderModel has no group/schedule title, so group headers cannot render.**
Spec §9 lets a schedule map to a whole `bookmark_group` (many routes). The 9 canonical
templates therefore need a one-line header naming the group; `EtaRow` rows give route labels
but nothing names the *set*. The group name exists in storage (`BookmarkGroup.name`) and is
known at model-build time — it is simply dropped on the floor at the seam.
**Proposed field**: `title: Option<String>` on `RenderModel` (group names are user-entered
single-language strings, not bilingual pairs). Row separators are CSS/template work — no field
needed.

**NICE — EtaRow lost `Transport` when it was narrowed from `Eta`.**
`Eta` carries `transport: Transport`; `EtaRow` does not. On the only has-red panel
(epd4in2b_V2, black+red) per-row operator color/logo hints are the natural red-channel use
beyond the `is_arriving` badge, and the web UI wants operator identity too.
Template-level workaround exists: style red purely from `is_arriving`, keep rows operator-agnostic.
**Proposed field**: `transport: Transport` on `EtaRow` (copy-through from `Eta`; costs nothing
today, rework note required if added post-freeze).

**NICE — EtaRow has no stop label.**
A group may hold two bookmarks of the same route at different stops; rows are then visually
identical (same route_label, same destination). Workaround: user orders rows so it reads
top-down; acceptable but confusing.
**Proposed field**: `stop_label: Option<Bilingual>` (resolved from the provider reference cache
at model build; `None` when unambiguous/single-stop).

## 2. Status strip payload sufficient for stale badge + data age + provider health at one line?

Payload = `stale: bool`, `data_age_secs: Option<u64>`, `health: Health`. Three scalars fit one
text line: yes, structurally sufficient — with two caveats:

- **(covered by finding 1)** the strip's *labels* ("stale", "degraded", age suffix) need the
  locale selector; `Health` has no `labels()` helper the way `EtaError` does — add one for
  parity, or pre-localize strip strings in the model builder.
- **NICE — provider identity is aggregated away.** For a multi-provider group, `health: Down`
  does not say *which* provider died; the panel strip cannot say it in one line anyway, and the
  web status page (§10) can. No field needed on the strip; document that the strip is
  aggregate-by-design.

## 3. Cron-picker UI (T4.1) needs from Schedule

**BLOCKER — Schedule has no human-readable name.**
§10 mandates a redesigned cron selector, and the schedules list will render as a wall of raw
cron strings (`*/2 * * * *`) — unusable as list entries and unsearchable. With no schema
migrations, adding `name` after freeze is a rebuild.
**Proposed field**: `name: Option<String>` on `Schedule` (nullable; UI falls back to the cron
string). Next-run preview needs **no field** — it is computed from the parsed cron string at
UI time via the crontab crate; do not store derived run times.

## 4. Truncation policy trio (Clip / Ellipsis / DropRow) at 6 rows × 3 ETAs on 480×280 with CJK

Adequate. `DropRow` is correctly enforced at `RenderModel::new` (encoded once), `Clip`/
`Ellipsis` are engine-side per-row text policies pinned by M2 goldens. CJK mid-word cutting is
an engine concern (`unicode-linebreak` + swash measurement), not a contract concern. Font
density beyond truncation is handled by root-unit scaling (§6), so no "shrink-to-fit" policy is
needed. **No change.** One pin to carry into M2: golden tests must exercise a CJK destination
longer than the row for both `Clip` and `Ellipsis`, on the wide template at 6 rows.

## 5. Bilingual: row-level en/zh_Hant_HK enough?

Row level: yes — destinations, extras, and `EtaError::labels()` cover all row text. The status
strip needs its own localized labels (stale badge text, health words, age suffix), which is
solved by the same `locale` selector as finding 1 — either template-side selection from static
labels or pre-localized strings built into the model. No separate bilingual struct on
`StatusStrip` is required if the locale field lands; prefer the single mechanism.

## 6. Spec §10 gaps (screen dumps, refresh logs, per-tick preview)

- Screen dumps: read from the retained `Arc<RenderFrame>` — no contract field needed. Gallery
  timestamps come from file mtimes.
- Per-tick preview from render buffer: same retained frame — covered.
- **NICE — RefreshLog has no `schedule_id`.** §10 shows a refresh-log view; v1's log cannot be
  filtered per schedule, and neither can v2's. Note: spec §9 pins the log columns, so this
  needs a one-line spec amendment alongside the code change — flagging now while the schema is
  still wet. **Proposed field**: `schedule_id: Option<i64>` on `RefreshLog`.
- `RefreshLog.layout: String` vs `Schedule.layout: Layout` enum is a deliberate
  normalize-at-write choice (logs survive template-set evolution) — acceptable, no change.

---

## Summary

| # | Severity | Finding |
|---|----------|---------|
| 1 | BLOCKER | `RenderModel.locale: Locale` — Bilingual pairs are unusable without a selector; strips and rows both depend on it |
| 2 | BLOCKER | `RenderModel.title: Option<String>` — group headers unrenderable for group schedules |
| 3 | BLOCKER | `Schedule.name: Option<String>` — cron-picker/schedule-list UX; no migrations later |
| 4 | NICE | `EtaRow.transport: Transport` — has-red operator styling + web consistency |
| 5 | NICE | `EtaRow.stop_label: Option<Bilingual>` — disambiguate same-route rows in groups |
| 6 | NICE | `StatusStrip` aggregate-only health: document, or add provider identity to web state only |
| 7 | NICE | `RefreshLog.schedule_id: Option<i64>` (+ spec §9 amendment) — per-schedule log filtering |

Counts: **3 blocker / 4 nice / 0 later.**

Verdict: `freeze: BLOCKED` — locale selector on RenderModel; group title on RenderModel; schedule display name.
