# rpi-paper-eta v2 — Rewrite Specification

Status: baseline agreed with author, 2026-11-01. All breaking changes allowed.
This document is the contract of what gets built and what does not. The plan lives in `REWRITE_PLAN.md`.

## 1. Context and motivation

Current app: Python 3.10 monolith — Flask CMS + gunicorn (4 threads) + APScheduler (in-process) + SQLAlchemy/PIL + bundled Waveshare drivers (`epdcon`: 57 drivers bundled, 5 wrapped) + `hketa` provider lib (KMB, CTB, NLB, MTR bus/LRT/heavy rail).

Motivation for rewrite: run well on low-end Pis (Zero W: 512 MB, ARMv6) — today the always-on web stack is the starvation risk; renderer is hand-coded Python per panel; provider layer and config need modernization.

Key structural finding from recon: the 9 existing epd3in7 layouts are one engine with knobs (rows × ETAs-per-row × format). Renderer and provider outputs are cleanly separable already; the rewrite keeps that separation but moves both behind explicit contracts.

## 2. Targets

- Single Rust binary daemon: scheduler + providers + renderer + panel owner + embedded web UI, one process, **≤ 30 MB idle RSS measured on Zero W** (10–15 MB stretch; M0/M2 spikes verify, not M5).
- Works on Raspberry Pi Zero W and up (armv6/armv7/aarch64 cross-compiled binaries).
- Waveshare displays first-class; other vendors possible via the same param registry.
- Realtime ETA data from data.gov.hk only (no timetable-derived ETAs).
- User-friendly management web UI; en + zh_Hant_HK from day one.

## 3. Non-goals (explicit)

- Docker packaging.
- Web UI authentication (out of scope; LAN assumption, same as v1).
- DB migration/import from v1 (clean cut; fresh start on first run).
- Timetable-only agencies (Tramways, Star Ferry, traway/CKF/PCKT, raw GTFS browsing) and ferry providers entirely (Sun Ferry, HKKF deferred to phase 2 when realtime coverage is mature).
- Unified route DB, cross-operator stopMap, fares, GTFS, holidays calendar, full-sweep crawler (hkbus machinery — rejected: bookmark-driven device does not need it).
- Route-suffix parsing (P, X, etc.) — service_type stays an opaque per-agency string.

## 4. Architecture

Single process, tokio runtime, four long-lived tasks plus one actor:

```
┌────────────┐  cmd   ┌──────────────────┐
│  web (axum)│───────▶│  display runtime  │
└─────┬──────┘        │  (panel owner)    │
      │ reads state   │  rppal → registry │
      ▼               └─────────▲─────────┘
┌────────────┐   refresh tick   │
│  scheduler  │─────────────────▶ commands
└─────┬──────┘
      ▼
┌────────────┐
│providers     │   fetch → process → EtaRow frame
└────────────┘
```

- **Display runtime (panel owner)**: sole code path touching the panel; talks SPI/GPIO through a **`PanelBackend` trait** — `SpiBackend` (rppal) is the v2 backend; remote-panel streaming (e.g. ESP32 as LAN blitter, phase 2) becomes a second backend without touching the mailbox, scheduler, or web. Mailbox commands: `Render(frame)`, `Sleep`, `Clear`, `Probe`. Owns panel state (last image hash, last result, current error). Web UI and scheduler both send commands; no shared locks.
- **Scheduler**: crontab crate, real 5-field cron parsing (v1 bug — 5th field silently dropped and `day_of_week` mispositioned — fixed). Per-schedule tick = fetch → render → command.
- **Web**: axum + SSR templates (minijinja) + small JS islands; live state endpoint for status line.
- **Config**: one `config.toml` (see §8). No `.env`, no `config.json`.
- **Profiles**: two run profiles — `service` (systemd, panel attached, schedules live) and `dev` (panel emulator, binds localhost, dry-run render only).
- **Toolchain (pinned in M0)**: build authority is GitHub Actions — ubuntu runners build x86_64 natively and cross-build arm targets with **cargo-zigbuild + zig inside the workflow job** (zig supplies the cross CC for `ring`'s ARM asm and bundled sqlite3; musl static-linking keeps artifacts self-contained). Dev machines need only their host toolchain (this PC: MSVC) — no local cross-build required; the T0.1 Zero W spike consumes a CI-built artifact. Targets pinned: `arm-unknown-linux-gnueabihf` (the tier-2 Zero W target; or `arm-unknown-linux-musleabihf` static via zigbuild), `armv7-unknown-linux-gnueabihf`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`; rustls+`ring`+`webpki-roots` pinned; ban `native-tls`/openssl from the tree (CI grep on `cargo tree`). M0 exit includes the real Zero W spike: HTTPS fetch + idle RSS measured.
- **Contracts pinned in M0** (each is a cross-lane seam; exact structs + golden round-trip tests precede any lane depending on them):
  - `RenderFrame`: per-channel 1-bit planes; MSB-first bit packing with row-stride rule for odd widths; channel-order enum (black→red, matching Waveshare dual-buffer polarity); ownership `Arc<RenderFrame>` (panel owner retains as last-frame — web preview and screen dumps read from the retained frame, no move); planes in panel-native orientation (rotation applied in render engine §6); partial-refresh RAM windows are panel-native coordinates.
  - `RenderModel`: view model templates actually consume — EtaRow list with per-row bilingual strings, `is_scheduled`/`is_arriving` style hooks, status-strip payload (stale, data age, provider health), and **max rows per layout** with explicit truncation policy (clip / ellipsis / drop-row — decided per template, encoded once).
  - `PanelDescriptor`: descriptor data + optional per-model `RefreshStrategy` code hook — descriptor-pure data covers SSD16xx-class drivers (epd1in54/V2, epd4in2b-like), but epd1in02 (Pervasive waveform quirks) and epd3in7 (mode-registers + partial RAM windows) need the hook; M0/M3-entry spike expresses all 5 seed drivers and reports honestly which are data vs hook.

## 5. Panel layer

- **Access**: `rppal` (spidev + gpio-cdev). No C bindings.
- **Panel descriptor (compiled-in registry)**: width, height, channels `["black"]` / `["black","red"]` / etc., pins (reset/DC/CS/busy), SPI speed, command sequence, partial-capable flag, waveform type (full vs fast/partial).
- Seed registry from v1's 5 working drivers (epd1in02, epd1in54, epd1in54_V2, epd3in7, epd4in2b_V2) with parity on behavior; the 52 unbundled-but-dead drivers in v1 are *not* carried over.
- Other vendors later: same descriptor format, new brand entries.
- **Partial refresh**: panel capability declared in descriptor; per-schedule full-refresh cycle counter kept (v1 semantic: after switching schedule, one full refresh; partial N times, then full).
- **Shutdown & wear**: SIGTERM handler = stop accepting mailbox commands, finish in-flight `Render`, then optional `Clear`+`Sleep`; never SIGKILL mid-SPI-write (half-written panel RAM). Last-frame hash persisted to storage so restart dedupes across process lifetime — crash-loop watchdog cannot chew through the panel's ~10k full-refresh rating.
- Sleeping panel: `Clear`+`Sleep` between refresh ticks to save power; wake pin sequence on next tick.

## 6. Rendering

- Templated with Tailwind utilities compiled at build time; binary embeds plain HTML + plain CSS only. Runtime pipeline (**the glue engine is real M2 work**, pinned in M0): CSS parse via **`lightningcss`** (not `styl` — that crate is empty), selector match → computed properties → taffy `Style`; text measured with shaping during layout (CJK linebreak via `unicode-linebreak`); **swash 0.2 `scale`+`render` both shapes and rasterizes** (alpha coverage via zeno, thresholded to 1-bit at the raster boundary — no separate `ab_glyph`/`tiny-skia` needed; corrected 2026-12-22 after crate verification, swash 0.2.x does rasterize). M0 exit gate: one flexboxed CJK text row renders to a plane on x86 before M2 lanes start.
- **Fonts** (unspecified in v1 recon, budget-critical): `NotoSansTC-Variable.ttf` is 11.4 MB — embed **subset static instances** (fonttools CI job: regular+bold, common HK glyph set + route-suffix glyphs, ~1–3 MB) via `include_bytes!` (mmap rodata); missing glyph → fallback face + logged (stop names are arbitrary CJK; tofu = unreadable destination). Variable-axis control is limited via swash/skrifa — static instances, not runtime variation.
- **Channels**: panel declares its color set; engine rasterizes once per channel (black, red…), driver receives N 1-bit images — same contract as Waveshare dual-channel calls today. Channel-capability check is **two-stage**: build time checks templates against the channel *union* (black+red+white) — panels are runtime config, the compiler cannot know the device; **startup/`Render` gate** then checks the chosen panel's channel set vs the template's declared channel union (`has-red` variant class). Gate direction (clarified at the M2 gate, 2026-12-22): the template's declared union must cover the panel's set — a red-capable template renders on a black-only panel with red-styled elements degrading to black ink; refusal happens only when a template declares no channel the panel understands. (The reverse direction would make `wide.mixed` unrenderable on epd3in7, the black-only flagship panel.)
- **Aspect classes**: `wide` (1.5–2:1), `square` (~1:1), `tall` (<0.7:1). Canonical templates: 3 aspect classes × 3 ETA formats (`absolute` clock time, `relative` minutes-to-go, `mixed` both) = 9 embedded templates. Unmodeled panel → nearest class, root-unit font scaling by `min(W,H)`, flexbox distributes the remainder. Per-panel template override = one file, optional.
- **Status strip**: every canonical template reserves a single-text-line strip at the bottom for: stale badge (§7), data age, provider health; **min-height = one text line, hidden on panels too small to render it** (e.g. 1in02-class, 168 px tall). Never overlays ETA rows. Hard failure = dedicated full-screen error template (v1 behavior).
- **Determinism**: same inputs → same planes, but define the contract at the **raster boundary**: taffy does f32 math and VFPv2 (Zero W) lacks FMA — layout coordinates are **rounded to whole device pixels before rasterizing** (subpixel is meaningless on 1-bit), and golden hashes are generated **per target arch** in CI, not once on x86. Rotation (`degree`) applied post-raster by the render engine: frames delivered to the panel are panel-native, pre-rotation logic lives in one place.

## 7. Data / providers

Provider layer = hketa v2 port (per-company pattern kept; canonical design as agreed).

- **Staleness UX (a+b), one precedence rule**: if a frame exists in this boot for the schedule, **staleness grace always wins** — panel keeps last values with `~` badge until age > 3× cadence, then full-screen error. "Immediate error screen" applies only when nothing was ever fetched since startup (or the provider was never healthy). No other error-immediacy path exists; this paragraph is the single rule.
- **Clock sanity (Zero W has no RTC)**: scheduler and providers stay idle until the wall clock is sane (`year > 2025`); staleness/cadence/TTL math uses `Instant` (monotonic) inside a session, wall clock only where displayed; on wall-clock jump (NTP step), re-derive derived fields; the first refresh fires on clock sync, not on the first cron match.
- **Bundled providers v1**: KMB (+LWB), CTB, NLB, GMB (new mode — v1 lacks it), MTR heavy rail, MTR LRT, MTR Bus (broken upstream — status surfaced, auto-health-down), MarDep cross-boundary ferry arrivals. Ferry providers excluded per decision; HKKF/Sun Ferry verified-live realtime endpoints documented in phase-2 notes (both single-sailing-per-call; timetable fallback needed for pier-style display).
- **Bookmark key (unchanged shape)**: `(transport, route_no, direction, service_type, stop_id, locale)` — explicit, no merged route identity, no cross-operator joins.
- **Per-company reference cache**: provider's route/stop lists in per-provider JSON (30-day TTL default, per-provider TTL floors below), refreshed slowly, resumable; route change detection: per-entry hash → change timestamp (`route-ts` turnover from hkbus).
- **ETA fetch at tick time** — never stale longer than the display tick; no persistent ETA cache.
- **Freshness rules** (from data.gov.hk CDN recon):
  - Trust in-band `generated_timestamp` where present (KMB/CTB/GMB/HKKF/MTR classes); clamp negative remainders to "arriving".
  - Never trust CKAN metadata for caching (`frequency` is null; `update_frequency` free text).
  - **Per-provider minimum fetch interval** (replaces "TTL floors"): NLB 30 s, MarDep 300 s, MTR feeds 10 s, KMB 300 s, CTB 45 s, GMB behavior-default — minimums, both cache floors and dedupe references.
- **Staleness UX (a+b)**: `fetched_at` (monotonic within session) + provider cadence → stale flag; the §7 grace rule above is the only decision path. Web always shows data age. Never blocks.
- **Scheduled-vs-realtime flag**: first-class Eta field (per-agency scheduled rows exist even in realtime feeds — NLB `departed`/`noGPS`, LRT sentinel `108000`); renderer may style scheduled rows.
- **Cache integrity & layout**: cache files at `<storage>/cache/<provider>/<name>.json`; `schema_version` **in-file** (mismatch → discard + refetch); write = parse + sanity-check (non-empty, expected shape) → temp file **same filesystem as target** → atomic rename. Single writer: the provider task only. Refuses to overwrite good cache with empty/resumed-partial. No migrations (schema change = rebuild).
- **Reliability**: bounded retries with backoff (not hkbus's retry-forever); provider health state machine (healthy/degraded/down), surfaced in web + status strip; combined with the §7 staleness precedence rule — down-provider alone never bypasses the last-frame grace.
- **User-Agent**: explicit configurable UA string (hkbus got blocked by default httpx UA).
- **Processor contract**: per-provider normalizer producing a shared `Eta` row (route, stop, direction, minutes, clock, extras, is_scheduled, is_arriving, error). Ported v1 semantics: KMB seq+1 disambiguation (+ exact-seq for circulars), NLB `routeVariantName` → extras (drives inversion in mixed layouts), GMB stop_seq == seq+1 1-indexed rule, MTR bus/list platforms, error taxonomy (`api-error`/`empty`/`eos`/`ss-effect`, bilingual).
- **Normalization fixtures** (gh-borrowed lore, encoded as golden tests): service_type opaque (KMB 2+ = special departures; NLB bitmask; GMB description-based variants; CTB synthesized 1..n), CTB stop order garbage (no positional zip), GMB per-route stop-name heuristic.

## 8. Config (`config.toml`)
| section | contents |
|---|---|
| `[paths]` | storage dir, log dir, screen-dump dir |
| `[security]` | session secret (auto-generated, written back) |
| `[web]` | bind address/port (was hardcoded 0.0.0.0:8192) |
| `[panel]` | panel descriptor id, rotation, dry-run |
| `[locale]` | UI locale + ETA locale (split — v1 conflated them) |
| `[cache]` | per-provider TTL overrides |
| `[log]` | level, rotation |

Config path overridable via env/flag for systemd. Data (bookmarks/schedules/logs) stays in SQLite — **accessed through a small storage trait** so a stripped build (e.g. ESP32-S3 headless fork) can swap flat files without redesign; SQLite is the only shipped backend. Rules: `deny_unknown_fields` on TOML; unknown panel id / invalid cron rejected at load *and* at web-UI save; SQLite in WAL mode + `busy_timeout` (web reads never error during tick writes); startup logs a config file hash for support triage. Add `/healthz` endpoint (scheduler + panel-owner liveness bits) for systemd watchdog integration.

## 9. Data model (SQLite, fresh schema, no migrations)

- `bookmarks` (id, group_id, transport, route_no, direction, service_type, stop_id, locale, ordering, enabled, created/updated)
- `bookmark_groups` (id, name unique)
- `schedules` (id, cron string — real parsed, name nullable — human label for the schedule list, added at the M0 design review finding 3, bookmark_group_id nullable, eta_format, `layout` = **template id or NULL → auto-resolve from (panel aspect class, eta_format)**, is_partial, partial_cycle, enabled, created/updated). Template override file path: `<storage>/templates/<panel-id>.<class>.<format>.css`, precedence: explicit layout id > per-panel override file > canonical template. The 9 canonical templates are embedded, not files.
- `refresh_logs` (id, schedule_id nullable, eta_format, layout, is_partial, error_message, created/updated) — 120-row cap, trim-60 overflow (v1 semantic kept). `schedule_id` added at the M0 design review (finding 7) so logs can be filtered per schedule; `NULL` marks manual refreshes.

## 10. Web UI (management interface)

Feature set (same as v1): bookmarks/groups CRUD, schedules (new cron selector — design lane), panel configuration (descriptor pick, rotation, dry-run), manual refresh, refresh logs, screen-dump gallery, per-tick preview from render buffer (not hardware). Screen dumps keep v1 overwrite semantics (per tick, overwrite) — no unbounded dir growth.

Tech: axum — SSR minijinja templates (port of v1 Jinja templates conceptually), small vanilla JS islands, no SPA, no Node runtime on device. i18n: fluent (en + zh_Hant_HK), templates take locale. Status page reads display-runtime state (last render, panel type, provider health).

## 11. Testing / CI

- Deterministic provider fixtures (recorded upstream JSON → processors).
- Golden render tests: template × resolution × format → plane bytes hash, **generated per target arch** (integer-px rounding per §6); panel emulator (file-backed frames) so CI never touches hardware.
- Processor-contract lore fixtures (§7) — normalization regressions surface in CI.

**Verification layering (deterministic-first).** Confidence stacks bottom-up; each layer only handles what the one below cannot:
1. **Codebase** — contracts enforce invariants *by construction*: descriptors validated at parse (invalid states unrepresentable), newtype IDs, exhaustive enums; docs describe, types enforce.
2. **Static analysis** — fmt/clippy/audit gates, golden render matrices, compile-time template checks, plus **property-based tests** (`proptest`) for the sampling-blind spots: `RenderFrame` bit-packing round-trips at arbitrary widths, cron parser against a reference, cache-swap property (*no sequence of upstream failures ever replaces a good cache*), renderer determinism across repeated runs.
3. **Runtime verification** — validated-swap caches, clock sanity gate, provider health FSM, staleness precedence, crash-dedupe on restart.
4. **Prose** — spec/plan/rules only for what cannot be a check. Standing rule for every contributor and agent working this repo ("code is memory"): **when correcting a mistake, first ask whether the correction can be a test, lint, or type; prose rules are the last resort, not the first.**
- CI: GitHub Actions house format (two files: `ci.yml` gate + `release.yml` publish), per the author's established convention — see `M0`/`M5` of the plan for the codified workflow spec.

## 12. Deployment

- Installer script: apt deps (if any), binary drop-in, systemd unit (auto-restart, watchdog), `config.toml` interactively generated on first run.
- Discovered panel via config; probe on startup (`Probe` command).
- No docker.

## 13. Feature parity checklist (v1 → v2)

| v1 feature | v2 fate |
|---|---|
| Route bookmarking (KMB/CTB/NLB/MTR×3) | kept (+GMB new, ferries excluded) |
| Bookmark groups | kept |
| Cron schedules | kept (real parser; UI redesign) |
| Manual refresh/control | kept (via display runtime cmd) |
| Refresh logs 120/60 | kept |
| Screen dumps | kept — from render buffer, always |
| Dry run | kept (dev profile native) |
| Partial refresh (+cycle counter) | kept |
| Rotation degree | kept |
| Screen error render | kept (hard-failure only per §7) |
| i18n en/zh_Hant_HK | kept (fluent) |
| Web management interface | kept (rebuilt) |
| Panel driver set | 5 wrapped from v1, seeded registry; rest dropped |
| Ferry providers | dropped (v2; phase-2 decision) |
| v1 routes caches per provider | replaced by validated swap cache |
| Gunicorn | dropped (axum) |
| .env + config.json | merged into config.toml |
| NWFB dead code | dropped |

## 14. Coding standards

- **Rust, canonical (2026)**: `rust-toolchain.toml` pins toolchain; the crate declares `edition = "2024"` and an MSRV (`package.rust-version`); lint policy lives in **`Cargo.toml`'s `[lints]` table** (workspace-level `rust.unsafe_code = "forbid"`, `rust.unreachable_pub = "warn"`, curated clippy groups — not `#![deny(...)]` scatter). `cargo fmt --check` + `cargo clippy --all-targets --all-features -- -D warnings` (warnings denied on the CLI, never in source) + `cargo audit` + `cargo deny` on schedule; `--locked` builds everywhere.
- **Housekeeping (the codebase is the agents' teacher)**: `todo!`/`unimplemented!`/`unwrap`-in-non-spike paths are lint-denied — a temporary workaround must be labeled `shortcut: <the limit>, <when to upgrade>` at the moment it is written, so it reads as debt, not as house style; deprecated/dead code is deleted in the change that obsoletes it, never parked for the next agent to copy.
- **Front-end**: template/Screens authoring **must load the `frontend-design` skill** (distinctive, intentional visual direction — no default boilerplate look) before any UI work starts; i18n + status-strip constraints from §§6/10 apply to anything designed.

## 15. Open items / phase 2

- Remote-panel streaming ("render host + dumb ESP32 blitter" via a second `PanelBackend`): spec-compatible add-on, no redesign, host side ~days + separate firmware repo.
- ESP32-S3 headless fork (no web, flat-file storage via the §8 storage trait): feature-flag build of the same tree; real cost is RAM tightening + esp-idf maintenance, and it drops the web UI differentiator.

- Ferry providers (documented realtime endpoint shapes in recon notes; blocking constraint: single-sailing-per-call and timetable fallback needed for full display value).
- Other vendor brands panel descriptors.
- Auth token for web UI.
- Tramway/timetable display mode (would need a second renderer concept).
