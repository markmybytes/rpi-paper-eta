# rpi-paper-eta v2 — Rewrite Plan

Execution document for `REWRITE_SPEC.md` (baseline 2026-11-01, review-hardened same month).
The spec is the *what/why*; this file is the *how/when/prove-it*. Where the two disagree, the spec wins and this file gets fixed.

---

## 0. How to read this plan

**Format.** Every milestone is a **gate**: entry criteria (what must already be true), work items (each with an ID, spec reference, estimate, and its own validation), exit criteria (**exact commands + expected results**, plus artifacts produced), and — where a wrong turn is expensive — kill/escalation criteria. A milestone is not "done" when the work feels done; it is done when every exit command runs green and every artifact exists on disk.

**Estimates.** `est` = ideal dev-days of AI-assisted work at the code-writing step, human review included, **hardware wait time excluded** (cross-compile round-trips, upstream feed windows, panel shipping). They size sequencing and parallelization, not calendar promises.

**IDs.** `T<milestone>.<n>` work items; `D<n>` decisions that must be made at a gate; `R<n>` risks (register, §7). Spec references are `S§n` (e.g. `S§6` = spec section 6).

**Change control.** A work item may not add product features (spec territory) or silently drop one. Deviations get recorded as a one-line note in the milestone's log section at commit time — an undocumented drift here is how rewrites rot.

**Corrections are code first ("code is memory").** When a mistake is found — by review, dogfood, or production — the fix order is: turn it into a deterministic check (test, lint, type-state, or CI gate) *before or alongside* the code repair; prose rules (spec/plan/AGENTS.md) are the last resort, only for judgment that cannot be compiled. Every corrected bug should leave behind a check that fails on the bug's reintroduction.

**Execution model.** Lanes map to delegation: A/B/C lanes within a milestone are disjoint write scopes and can run as parallel specialist sessions; the orchestrator owns reconciliation at each gate. `frontend-design` skill load is mandatory before any UI authoring (S§14). Lint/format gates (S§14) run in CI from M0 onward — nobody "adds lint later".

---

## 1. Dependency graph and critical path

```
T0.1 toolchain spike ──┬─▶ T0.2 contracts ──┬─▶ T1.x providers ──┐
   (hardware gate)     │   (schema freeze)  │                    ├─▶ T3.x panel+sched ─▶ T4.x web ─▶ T5.x ship
                      └─▶ T0.3 CI/format   └─▶ T2.x render ────┤
                                              (runs ∥ T1.x)      │
T0.4 fonts pipeline ──────────────────────────▶ T2.2 templates ──┘
```

- **Critical path**: T0.1 → T0.2 → T2.1 (render glue) → T3.1 (panel drivers) → T4.1 (screens) → T5.3 (dogfood). Every estimate below assumes the critical path is never left idle.
- **Parallel pairs**: T1 ∥ T2 (share only M0 contracts); T4 ∥ T5 tail work.
- **Hard ordering**: schema freeze (T0.2) precedes *any* M3/M4 work — schema changes after M3 start are rework by definition (this is why the designer reviews S§9 at M0 exit, not M4).

Total: **≈ 24–40 ideal dev-days** critical-path, plus hardware wait time.

---

## 2. M0 — Skeleton, contracts, toolchain (gate: *can we build & ship at all?*)

**Entry**: repo exists; nothing else.
**Est**: 2–4 days. **Blocks everything.**

### Work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T0.1 | **Toolchain + hardware spike** — CI pins build authority: release/test jobs on ubuntu runners cross-build arm targets via cargo-zigbuild (+zig as cross CC for `ring`/sqlite3); pin `rustls`+`ring`+`webpki-roots`; add `cargo tree` CI grep banning `native-tls`/openssl; run the **CI-built** spike binary on real Zero W (dev machines need host toolchain only) | S§4 | 1–2 | Binary fetches `https://data.gov.hk` on-device; idle RSS recorded to `docs/benchmarks.md` |
| T0.2 | **Contracts** — exact structs + golden round-trip tests, **enforced by construction** (validated-at-parse descriptors, newtype IDs, exhaustive enums — invalid states unrepresentable): `RenderFrame` (MSB-first packing, row-stride rule for odd widths, channel-order enum, `Arc` + last-frame retention, panel-native planes, rotation ownership), `RenderModel` (bilingual rows, scheduled/arriving hooks, status-strip payload, max-rows + truncation policy), `PanelDescriptor` (+ `RefreshStrategy` hook; spike all 5 seed drivers, report data-vs-hook split), `Eta`, `EtaFormat`, `Schedule`, `Bookmark`, `RefreshLog` | S§4 | 1 | `cargo test contracts` green **incl. proptest round-trips** (bit-packing at arbitrary widths); struct docs include a bit-layout table |
| T0.3 | **CI in house format** — `ci.yml` (PR+push main+`workflow_call`, no matrix, fmt→clippy→test; host toolchain only) + `release.yml` (tags `v*`, ref-guarded dispatch, `checks` reuses ci.yml, one build job per target — ubuntu runners + cargo-zigbuild for arm targets, artifact publish); `cargo audit`/`deny` scheduled | S§11, S§14 | 0.5 | Both workflows pass on a scratch PR; `release.yml` dry-run against a throwaway tag on a fork/branch |
| T0.4 | **Fonts pipeline** — fonttools CI job: NotoSansTC → static regular+bold instances → HK-glyph subset (~1–3 MB total), embed via `include_bytes!`, tofu-fallback rule implemented | S§6 | 0.5–1 | Subset renders the 1000 most common HK stop names w/ zero tofu (script-checked) |
| T0.5 | **Config + storage skeleton** — `config.toml` loader (`deny_unknown_fields`, env/flag override, first-run secret, service/dev profiles); storage trait with SQLite backend (WAL, `busy_timeout`); `/healthz` stub | S§8, S§9 | 0.5–1 | Config roundtrip test; unknown-key and unknown-panel-id rejected with clean errors |
| T0.6 | **Designer schema review** (gate attendee, not code): walks S§9 + `RenderModel`, flags any UX-needed field *now* | S§9 | — | Review notes filed; schema changes land before T0.2 is declared frozen |

### Exit criteria (all must pass, in this order)

```
cargo build --locked --all-targets                 # zero warnings (CI parity)
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test                                          # includes contract round-trips
# on the real Zero W, from the cross-built artifact:
./paper-eta doctor      # prints: toolchain OK, TLS fetch OK, clock sane, RSS < 40 MB
```
Artifacts: `docs/benchmarks.md` (Zero W RSS + fetch timing), descriptor-spike report (5 drivers: data vs hook), frozen-contract module with doc-comment bit-layout tables.

### Kill / escalation (D1 — the only go/no-go in the plan)

If neither armv6-glibc nor zigbuild-musl produces a working TLS binary on Zero W: escalate **before any other lane starts**. Options in order: (a) zig-cc shim with pinned `ring` version; (b) `rustls` with pure-Rust provider + reduced cert set; (c) target swap (armv7 minimum, Zero 2 W). Whatever is chosen gets a one-paragraph decision note appended to the spec. **Do not proceed on a target that was never booted.**

---

## 3. M1 — Provider layer (gate: *data is trustworthy without hardware*)

**Entry**: M0 exit. **Est**: 5–8 days. Runs parallel with M2 (disjoint scopes: `provider/` vs `render/`; shared contracts only).

### Work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T1.1 | Transport client — bounded retry + backoff, health state machine (healthy/degraded/down), configurable UA, **replay proxy** (record/replay mode so tests never hit network) | S§7 | 1–2 | Unit tests drive the FSM through up/down transitions; replay mode byte-identical |
| T1.2 | Reference caches — `<storage>/cache/<provider>/<name>.json`, in-file `schema_version`, validated-swap writes (parse+sanity → temp **same filesystem** → atomic rename), single-writer rule, per-provider minimum fetch interval table, route change timestamps (per-entry hash) | S§7 | 1–2 | **proptest**: no sequence of upstream failures/corrupt payloads ever replaces a good cache; clock-jump property: TTL never goes backwards |
| T1.3 | Processors ×8 (KMB/LWB, CTB, NLB, GMB, MTR heavy, MTR LRT, MTR bus, MarDep) — ported lore: service_type opaque, KMB seq+1 + exact-seq-circular, GMB 1-indexed seq, NLB bitmask + `routeVariantName`→extras, CTB bound synthesis + no-positional-zip, scheduled-vs-realtime flag, error taxonomy (bilingual) | S§7 | 2–3 | Each provider: recorded-fixture → golden `Eta` rows |
| T1.4 | Staleness/clock rules — `generated_timestamp` trust, minimum-interval dedupe, clamp-negative, clock sanity gate (`year > 2025` + `Instant` math + re-derive on jump, first refresh on sync) | S§7 | 1 | Simulated clock-jump tests; frozen-timestamp fixture → stale flag, not error |
| T1.5 | CLI provider debugger — `paper-eta eta <provider> <route> <stop>` replaying fixtures or live, printing `Eta` rows; this is the M1 exit harness and stays the dev tool forever | S§11 | 0.5 | Demo in exit log |

### Exit criteria

```
cargo test provider            # all 8 golden processor suites green, zero network
cargo run -- eta kmb <fixture-args>   # human-readable rows match golden file
# network quarantine proof: CI job runs tests with network disabled at runner level
```
Artifacts: fixture corpus per provider (`tests/fixtures/providers/…`, with capture date + upstream URL noted per file), provider health docs page.

---

## 4. M2 — Render engine & templates (gate: *pixels are deterministic and look right*)

**Entry**: M0 exit (contracts + fonts). **Est**: 6–10 days. Parallel with M1.

### Work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T2.1 | **Render glue engine** — `lightningcss` parse → selector match/computed props → taffy `Style`; text measured via shaping **during** layout (`unicode-linebreak`); swash shapes, `ab_glyph`/tiny-skia rasterizes → 1-bit planes; integer-px rounding at the raster boundary; rotation post-raster; per-channel raster | S§6 | 3–4 | Determinism: same input → identical plane bytes across 3 runs |
| T2.2 | Canonical templates — 3 aspect classes × 3 formats + full-screen error template; Tailwind compile step (dev machine) producing plain CSS; status strip (min-height one text line, **hidden on panels too small**); en/zh typography; route logos; `has-red` variant class | S§6 | 2–3 | Visual review against v1 screen dumps + new designer mockups |
| T2.3 | Golden render tests — template × resolution × channel matrix; goldens generated **per target arch**; out-of-channel color = template compile error; layout-overflow warnings fail CI (not just log) | S§11 | 1–2 | Matrix green on x86 + arm targets |
| T2.4 | Render bench + offline viewer — `paper-eta render --fixture <file> --out dir/` writes PNG previews of every channel; RSS + render-time recorded on x86 and Zero W | S§6, S§2 | 0.5–1 | Numbers appended to `docs/benchmarks.md`; ≤ 30 MB idle confirmed or escalated |

### Exit criteria

```
cargo test render                     # golden matrix green per arch
cargo run -- render --fixture tests/fixtures/render/wide_mixed.json --out out/
# diff out/*.png against reviewed mockups; sha256 of plane files stable across runs
```
**Gate review (designer + orchestrator)**: status-strip real estate, truncation behavior at `row_6_eta_3` density, zh linebreaking. Conflicts resolved **here**, before M4 invests in screens.
Artifacts: 10 templates, golden corpus, benchmarks update, viewer tool.

---

## 5. M3 — Panel runtime & scheduler (gate: *end-to-end without humans*)

**Entry**: M1 ∨ M2 both exited (needs fixtures + renderer). **Est**: 4–6 days.

### Work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T3.1 | Panel drivers — registry from T0.2 spike report: descriptors + `RefreshStrategy` hooks (epd1in02, epd3in7 expected); partial capability flags; `PanelBackend` trait: `SpiBackend` (rppal) + `EmuBackend` (frames→files, same contract) | S§5, S§4 | 1.5–2 | Emulator round-trip per driver; on hardware: fresh + partial render on ≥1 physical panel |
| T3.2 | Display runtime actor — mailbox (`Render/Sleep/Clear/Probe`), state surface (last result, panel type, error, health), single SPI/GPIO owner; SIGTERM handler finishes in-flight render; last-frame hash persisted (crash-loop dedupe) | S§4, S§5 | 1 | Kill -9 mid-render → restart dedupes (no re-flash) test |
| T3.3 | Scheduler — real 5-field cron (`crontab` crate), partial-cycle counter, schedule-switch full-refresh semantics, layout resolution (explicit id > per-panel override file > canonical) | S§7, S§9 | 1 | Cron semantics tests incl. the v1 bug case (5th field honored); switch-semantics test |
| T3.4 | Refresh pipeline assembly — tick = clock gate → fetch (M1) → render (M2) → mailbox (T3.2); refresh-log writes (120/60 trim); screen dumps from retained frame; staleness precedence rule as the only error path | S§7, S§9 | 0.5–1 | Emulator end-to-end: schedule tick with mocked fetch produces the exact frame file |

### Exit criteria

```
cargo test --features emu     # end-to-end: cron tick → mock fetch → render → frame file
cargo run --features emu -- dev --schedule tests/fixtures/sched/basic.toml
# on hardware: one fresh + one partial render, photographed, filed in docs/hardware/
```
Artifacts: driver parity notes (vs v1 behavior), end-to-end test, hardware smoke photos.

---

## 6. M4 — Web UI (designer lane) ∥ M5 — Ship (gate: *friendly + installable*)

**Entry M4**: M3 exit + M0 schema freeze intact. **Entry M5**: M3 exit. **Est M4**: 4–7 days; **M5**: 3–5 days. Lanes below run concurrently.

### M4 work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T4.1 | Designer lane (loads `frontend-design` skill first): bookmarks/groups CRUD, schedules with **redesigned cron-picker** (semantic selector, stores plain 5-field cron), panel config (descriptor/rotation/dry-run), manual refresh, refresh logs, screen-dump gallery, status page (stale badge, provider health, data age) | S§10, S§14 | 2–3 | Designer acceptance checklist; save-time validation mirrors config rules |
| T4.2 | i18n — fluent en + zh_Hant_HK; UI vs ETA-data locale split honored in templates | S§10 | 1 | Zero untranslated strings (CI grep); locale-switch screenshot set |
| T4.3 | JS islands + no-JS degradation — core flows (view bookmarks/schedule, trigger refresh) work without JS | S§10 | 1–2 | Manual pass with JS disabled, scripted where possible |

### M5 work items

| ID | Work | Spec ref | est | Validation |
|---|---|---|---|---|
| T5.1 | Installer + systemd unit (Restart=on-failure, watchdog via `/healthz`), first-run interactive config bootstrap | S§12 | 1–2 | `systemd-analyze verify`; fresh-sd-card install drill |
| T5.2 | User docs — install/configure/troubleshoot; S§13 parity table becomes the "what changed vs v1" upgrade note (clean cut, no import) | S§12, S§13 | 1 | Docs render check; a stranger-follows-it test on the fresh install |
| T5.3 | **Dogfood protocol** (§8 below) on Zero W + one faster Pi with real panels | S§12 | 1–2 | Protocol checklist fully ticked, numbers filed |

### Exit (both)

```
cargo test                       # full suite
# M4: designer sign-off recorded; no-JS pass noted
# M5: dogfood protocol all green; tag v2.0.0 pushed → release.yml publishes artifacts
```

---

## 7. Risk register

| ID | Risk | Trigger signal | Contingency | Owner | Status |
|---|---|---|---|---|---|
| R1 | armv6 toolchain/TLS fails both triplets | T0.1 spike fails | D1 escalation ladder (zig-cc → pure-Rust rustls → target swap) | orchestrator | gated at M0 |
| R2 | Render glue exceeds complexity budget (measurement/clip edge cases) | T2.1 slips >2× est | Reduce CSS subset (drop selectors beyond class) — spec'd subset is a *ceiling*, shrinking is allowed, widening is not | orchestrator | calibration pass budgeted in T2.1 |
| R3 | Zero W RSS > 30 MB idle | T2.4 bench | Font subset re-cut; drop `red` channel raster for mono panels (lazy); last resort raise the published ceiling with justification | orchestrator | measured at M0 + M2 |
| R4 | Upstream feed drift (KMB service_type, GMB IDs, MTR bus 404) | fixture replay diverges from live smoke | Health-down marking; re-record fixture; never a release blocker unless a *major* provider breaks | M1 owner | fixtures dated; drift visible via route-ts |
| R5 | Designer/template conflict (status strip, density) | M2 gate review | Resolution recorded at M2 exit **before** M4 screens exist | designer | checkpoint at M2 |
| R6 | Schedule rework from late schema change | any schema edit after T0.2 freeze | Freeze rule: post-freeze schema edits need a written rework note + affected-item list | orchestrator | standing rule |
| R7 | E-ink wear from crash loops | watchdog restart storm observed | Persisted last-frame hash dedupe (T3.2); watchdog timeout ≥ 2× worst render time | M3 owner | designed in |

---

## 8. Dogfood protocol (T5.3 — the release rehearsal)

Run once per release candidate, on real hardware, results filed in `docs/hardware/`:

1. **Fresh install**: flash blank sd-card OS Lite → run installer → ≤ 5 min to a booted service (`systemctl status` active, `/healthz` 200).
2. **Clock sanity**: boot with no network → verify no render fires until NTP sync (log shows clock gate), then first refresh lands within one cron tick of sync.
3. **Memory**: idle RSS ≤ 30 MB sustained 1 h (`ps` log); render peak recorded.
4. **End-to-end**: bookmark a KMB route + an MTR route via web UI from a phone; cron every 2 min; 1 h soak — zero errors in refresh logs, frames advance, screen dumps rotate correctly.
5. **Partial refresh**: partial-capable panel, partial cycle 5 — observe 4 partials + 1 full per 5 ticks (photo series).
6. **Failure UX**: block the API endpoint via firewall → stale badge appears ≤ 3 ticks, error screen only past 3× cadence, recovery auto-returns.
7. **Crash recovery**: `kill -9` mid-render → restart dedupes (no re-flash), logs show retained-frame hit.
8. **Shutdown**: `systemctl stop` mid-tick → clean finish, panel slept, no half-write artifacts on next start.
9. **Web UI no-JS pass** on the phone (M4 exit re-verified on-device).

All nine green = release. Any red = fix, restart protocol from the failed step.

---

## 9. Release checklist (definition of done for the whole rewrite)

- [ ] M0–M5 gates all exited; D1 decision note on file if triggered.
- [ ] `docs/benchmarks.md` has Zero W + secondary Pi numbers (idle, render, fetch).
- [ ] Dogfood protocol 9/9 green on the exact released artifact.
- [ ] Tag `v2.0.0` → release workflow published 4 artifacts, notes generated.
- [ ] User docs complete; upgrade note states clean cut explicitly.
- [ ] Phase-2 backlog reviewed once: ferries, ESP32 backends, auth, timetable mode, wider panel registry — each explicitly kept or dropped, not silently forgotten.

---

## 10. Phase 2 backlog (reviewed 2026-12-23 at code-complete — release checklist §9)

Each item is explicitly KEPT or DROPPED, none silently forgotten:

- Ferry providers (Sun Ferry, HKKF): **KEPT for phase 2.** Endpoints verified live in recon; blocking constraints unchanged (single-sailing-per-call, timetable fallback needed for pier-style display).
- `StreamBackend` remote panel (ESP32 blitter) + ESP32-S3 headless fork: **KEPT as a possible phase 2.** Seams already exist and were honored all through M3/M4 (`PanelBackend` in src/panel/mod.rs, storage trait, web deps passed by value); no commitment until a user asks.
- Extended panel registry beyond the parity five: **DROPPED until a user names a panel.** The descriptor/Hal split makes adding one cheap; carrying unbundled drivers was v1's mistake.
- Optional web auth token: **DROPPED.** LAN assumption held through v1 and the v2 design (spec §3); revisit only if a deployment exposure is reported.
- Timetable display mode: **DROPPED.** Needs a second renderer concept (spec §15); no user signal since baseline.

---

## 11. Execution deviations log (one-liners per change-control rule)

- M0/T0.1: ureq+rustls/ring chosen over reqwest/hyper (RSS; spec pinned rustls+ring only). ureq's `rustls` feature forces aws-lc — pinned via rustls-no-provider + explicit ring install.
- M0/T0.3: origin/main is an unrelated squashed v1 history; default branch moved to rewrite-baseline, milestone PRs target it.
- M0/T0.2: schema amended pre-freeze per the T0.6 designer gate (RenderModel locale+title, Schedule.name, RefreshLog.schedule_id, EtaRow transport+stop_label, Health labels); rework note for epd1in54_V2 needs_previous_frame landed in-contract.
- M0/T0.4: CTB stop names not harvested (no bulk stop-list endpoint; KMB corpus carried the tofu check).
- M2/T2.2: Tailwind compile step replaced by hand-authored plain CSS under utility class names (same output class, one less build dependency).
- M2: swash 0.2 rasterizes — ab_glyph/tiny-skia dropped from spec 6; armv6 target triple corrected to arm-unknown-linux-gnueabihf in spec 4 + CI.
- M3/T3.3: `crontab` crate rejected (its 5th-field bug is the v1 bug) — `cron` 0.17 + 5-field adapter with regression pins.
- M3/T3.4: `--features emu` replaced by a runtime backend choice (EmuBackend compiles everywhere); FrameHashStore sidecar for the persisted last-frame hash (storage trait lacks a kv slot — labeled shortcut); per-panel CSS override detected but canonical renders (Template is `&'static` — labeled shortcut); live MTR bus ETA is POST-only vs GET transport (reference names fall back to raw ids).
- M5/T5.1: WatchdogSec=300 enabled after the daemon's sd_notify landed (unit + installer kept in sync).
