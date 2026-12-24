# paper-eta — Product Specification

This document is the contract of what the product does and what it does not. It is the authority after code and before `AGENTS.md`.

## 1. Product goals

- Single-binary Rust appliance for e-paper transit ETA displays on Raspberry Pi, with a management web UI.
- Runs well on low-end boards (Zero W: 512 MB, ARMv6) where an always-on general-purpose web stack would be the starvation risk.
- Panel layouts are one engine with knobs (rows × ETAs-per-row × format); renderer and provider outputs are separated behind explicit contracts.
- Realtime ETA data only, from data.gov.hk.

## 2. Targets

- Single Rust binary daemon: scheduler + providers + renderer + panel owner + embedded web UI, one process, **≤ 30 MB idle RSS measured on Zero W** (10–15 MB stretch).
- Works on Raspberry Pi Zero W and up (armv6/armv7/aarch64 cross-compiled binaries).
- Waveshare displays first-class; other vendors possible via the same param registry.
- User-friendly management web UI; en + zh_Hant_HK from day one.

## 3. Non-goals (explicit)

- Docker packaging.
- Web UI authentication (LAN assumption, no login).
- No import path for existing data; first run starts empty.
- Timetable-only agencies (Tramways, Star Ferry, traway/CKF/PCKT, raw GTFS browsing) and ferry providers entirely (Sun Ferry, HKKF deferred to phase 2 when realtime coverage is mature).
- Unified route DB, cross-operator stopMap, fares, GTFS, holidays calendar, full-sweep crawler (bookmark-driven device does not need it).
- Route-suffix parsing (P, X, etc.) — `service_type` stays an opaque per-agency string.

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

- **Display runtime (panel owner)**: sole code path touching the panel; talks SPI/GPIO through a **`PanelBackend` trait** — `SpiBackend` (rppal) is the on-device backend; remote-panel streaming (e.g. ESP32 as LAN blitter, phase 2) becomes a second backend without touching the mailbox, scheduler, or web. Mailbox commands: `Render(frame)`, `Sleep`, `Clear`, `Probe`. Owns panel state (last image hash, last result, current error). Web UI and scheduler both send commands; no shared locks.
- **Scheduler**: `cron` 0.17 with a 5-field adapter; all five cron fields are honored and day-of-week is evaluated. Per-schedule tick = fetch → render → command.
- **Web**: axum + SSR templates (minijinja) + Datastar 1.0.5 (vendored, served by the binary, no CDN on device) for live updates; Tailwind 4.3.5 + DaisyUI 5.8.3 styling (Tailwind browser CDN in dev builds, compiled CSS embedded in release builds); Datastar SSE status patch for the status line.
- **Config**: one `config.toml` (see §8). No `.env`, no `config.json`.
- **Profiles**: two run profiles — `service` (systemd, panel attached, schedules live) and `dev` (panel emulator, binds localhost, dry-run render only).
- **Toolchain**: build authority is GitHub Actions — ubuntu runners build x86_64 natively and cross-build arm targets with **cargo-zigbuild + zig inside the workflow job** (zig supplies the cross CC for `ring`'s ARM asm and bundled sqlite3; musl static-linking keeps artifacts self-contained). Dev machines need only their host toolchain — no local cross-build required. Targets pinned: `arm-unknown-linux-gnueabihf` (the tier-2 Zero W target; or `arm-unknown-linux-musleabihf` static via zigbuild), `armv7-unknown-linux-gnueabihf`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`; rustls + `ring` + `webpki-roots` pinned; `native-tls`/openssl banned from the tree (CI grep on `cargo tree`).
- **Contracts** (cross-lane seams; exact structs with golden round-trip tests precede any lane depending on them):
  - `RenderFrame`: per-channel 1-bit planes; MSB-first bit packing with row-stride rule for odd widths; channel-order enum (black→red, matching Waveshare dual-buffer polarity); ownership `Arc<RenderFrame>` (panel owner retains as last-frame — web preview and screen dumps read from the retained frame, no move); planes in panel-native orientation (rotation applied in render engine §6); partial-refresh RAM windows are panel-native coordinates.
  - `RenderModel`: view model templates actually consume — EtaRow list with per-row bilingual strings, `is_scheduled`/`is_arriving` style hooks, status-strip payload (stale, data age, provider health), and **max rows per layout** with explicit truncation policy (clip / ellipsis / drop-row — decided per template, encoded once).
  - `PanelDescriptor`: descriptor data + optional per-model `RefreshStrategy` code hook — descriptor-pure data covers SSD16xx-class drivers (epd1in54/V2, epd4in2b-like), but epd1in02 (Pervasive waveform quirks) and epd3in7 (mode-registers + partial RAM windows) need the hook.

## 5. Panel layer

- **Access**: `rppal` (spidev + gpio-cdev). No C bindings.
- **Panel descriptor (compiled-in registry)**: width, height, channels `["black"]` / `["black","red"]` / etc., pins (reset/DC/CS/busy), SPI speed, command sequence, partial-capable flag, waveform type (full vs fast/partial).
- **Seed registry**: `epd1in02`, `epd1in54`, `epd1in54_V2`, `epd3in7`, `epd4in2b_V2`. Only these five ship; unbundled drivers are never carried.
- **Other vendors**: same descriptor format, new brand entries.
- **Partial refresh**: panel capability declared in descriptor; per-schedule full-refresh cycle counter — after switching schedule, one full refresh, then partial N times, then full.
- **Shutdown & wear**: SIGTERM handler = stop accepting mailbox commands, finish in-flight `Render`, then optional `Clear`+`Sleep`; never SIGKILL mid-SPI-write (half-written panel RAM). Last-frame hash persisted to storage so restart dedupes across process lifetime — crash-loop watchdog cannot chew through the panel's ~10k full-refresh rating.
- **Sleeping panel**: `Clear`+`Sleep` between refresh ticks to save power; wake pin sequence on next tick.

## 6. Rendering

- Templated with Tailwind utilities compiled at build time; binary embeds plain HTML + plain CSS only. Runtime pipeline: CSS parse via **`lightningcss`** (not `styl` — that crate is empty), selector match → computed properties → taffy `Style`; text measured with shaping during layout (CJK linebreak via `unicode-linebreak`); **swash 0.2 `scale`+`render` both shapes and rasterizes** (alpha coverage via zeno, thresholded to 1-bit at the raster boundary — no separate `ab_glyph`/`tiny-skia` needed).
- **Fonts** (budget-critical): `NotoSansTC-Variable.ttf` is 11.4 MB — embed **subset static instances** (fonttools job: regular+bold, common HK glyph set + route-suffix glyphs, ~1–3 MB) via `include_bytes!` (mmap rodata); missing glyph → fallback face + logged (stop names are arbitrary CJK; tofu = unreadable destination). Variable-axis control is limited via swash/skrifa — static instances, not runtime variation.
- **Channels**: panel declares its color set; engine rasterizes once per channel (black, red…), driver receives N 1-bit images — same contract as Waveshare dual-channel calls. Channel-capability check is **two-stage**: build time checks templates against the channel *union* (black+red+white) — panels are runtime config, the compiler cannot know the device; **startup/`Render` gate** then checks the chosen panel's channel set vs the template's declared channel union (`has-red` variant class). Gate direction: the template's declared union must cover the panel's set — a red-capable template renders on a black-only panel with red-styled elements degrading to black ink; refusal happens only when a template declares no channel the panel understands.
- **Aspect classes**: `wide` (1.5–2:1), `square` (~1:1), `tall` (<0.7:1). Canonical templates: 3 aspect classes × 3 ETA formats (`absolute` clock time, `relative` minutes-to-go, `mixed` both) = 9 embedded templates. Unmodeled panel → nearest class, root-unit font scaling by `min(W,H)`, flexbox distributes the remainder. Per-panel template override = one file, optional.
- **Status strip**: every canonical template reserves a single-text-line strip at the bottom for: stale badge (§7), data age, provider health; **min-height = one text line, hidden on panels too small to render it** (e.g. 1in02-class, 168 px tall). Never overlays ETA rows. Hard failure = dedicated full-screen error template.
- **Determinism**: same inputs → same planes, but define the contract at the **raster boundary**: taffy does f32 math and VFPv2 (Zero W) lacks FMA — layout coordinates are **rounded to whole device pixels before rasterizing** (subpixel is meaningless on 1-bit), and golden hashes are generated **per target arch** in CI, not once on x86. Rotation (`degree`) applied post-raster by the render engine: frames delivered to the panel are panel-native, pre-rotation logic lives in one place.

## 7. Data / providers

Provider layer: per-agency processors behind one transport/cache contract.

- **Staleness precedence, one rule**: if a frame exists in this boot for the schedule, **staleness grace always wins** — panel keeps last values with `~` badge until age > 3× cadence, then full-screen error. "Immediate error screen" applies only when nothing was ever fetched since startup (or the provider was never healthy). No other error-immediacy path exists; this paragraph is the single rule.
- **Clock sanity (Zero W has no RTC)**: scheduler and providers stay idle until the wall clock is sane (`year > 2025`); staleness/cadence/TTL math uses `Instant` (monotonic) inside a session, wall clock only where displayed; on wall-clock jump (NTP step), re-derive derived fields; the first refresh fires on clock sync, not on the first cron match.
- **Bundled providers**: KMB (+LWB), CTB, NLB, GMB, MTR heavy rail, MTR LRT, MTR bus (broken upstream — status surfaced, auto-health-down), MarDep cross-boundary ferry arrivals. HKKF and Sun Ferry are excluded: their realtime endpoints return one sailing per call and need a timetable fallback to be useful for a pier-style display.
- **Bookmark key**: `(transport, route_no, direction, service_type, stop_id, locale)` — explicit, no merged route identity, no cross-operator joins.
- **Per-company reference cache**: provider's route/stop lists in per-provider JSON (30-day TTL default, per-provider TTL floors below), refreshed slowly, resumable; route change detection: per-entry hash → change timestamp.
- **ETA fetch at tick time** — never stale longer than the display tick; no persistent ETA cache.
- **Freshness rules** (data.gov.hk CDN behavior):
  - Trust in-band `generated_timestamp` where present (KMB/CTB/GMB/HKKF/MTR classes); clamp negative remainders to "arriving".
  - Never trust CKAN metadata for caching (`frequency` is null; `update_frequency` free text).
  - **Per-provider minimum fetch interval**: NLB 30 s, MarDep 300 s, MTR feeds 10 s, KMB 300 s, CTB 45 s, GMB 60 s (behavior default) — minimums, both cache floors and dedupe references.
- **Staleness metadata**: `fetched_at` (monotonic within session) + provider cadence → stale flag; the §7 precedence rule above is the only decision path. Web always shows data age. Never blocks.
- **Scheduled-vs-realtime flag**: first-class Eta field (per-agency scheduled rows exist even in realtime feeds — NLB `departed`/`noGPS`, LRT sentinel `108000`); renderer may style scheduled rows.
- **Cache integrity & layout**: cache files at `<storage>/cache/<provider>/<name>.json`; `schema_version` **in-file** (mismatch → discard + refetch); write = parse + sanity-check (non-empty, expected shape) → temp file **same filesystem as target** → atomic rename. Single writer: the provider task only. Refuses to overwrite good cache with empty/resumed-partial. No migration path (schema change = rebuild).
- **Reliability**: bounded retries with backoff (never retry forever); provider health state machine (healthy/degraded/down), surfaced in web + status strip; combined with the §7 staleness precedence rule — down-provider alone never bypasses the last-frame grace.
- **User-Agent**: explicit configurable UA string (default HTTP client UAs get blocked by upstream).
- **Processor contract**: per-provider normalizer producing a shared `Eta` row (route, stop, direction, minutes, clock, extras, is_scheduled, is_arriving, error). Processor semantics: KMB seq+1 disambiguation (+ exact-seq for circulars), NLB `routeVariantName` → extras (drives inversion in mixed layouts), GMB stop_seq == seq+1 1-indexed rule, MTR bus/list platforms, error taxonomy (`api-error`/`empty`/`eos`/`ss-effect`, bilingual).
- **Normalization fixtures** (encoded as golden tests): service_type opaque (KMB 2+ = special departures; NLB bitmask; GMB description-based variants; CTB synthesized 1..n), CTB stop order garbage (no positional zip), GMB per-route stop-name heuristic.

## 8. Config (`config.toml`)
| section | contents |
|---|---|
| `[paths]` | storage dir, log dir, screen-dump dir |
| `[security]` | session secret (auto-generated, written back) |
| `[web]` | bind address/port (default 0.0.0.0:8192) |
| `[panel]` | panel descriptor id, rotation, dry-run |
| `[locale]` | UI locale + ETA locale (independent) |
| `[cache]` | per-provider TTL overrides |
| `[log]` | level, rotation |

Config path overridable via env/flag for systemd. Data (bookmarks/schedules/logs) stays in SQLite — **accessed through a small storage trait** so a stripped build (e.g. ESP32-S3 headless fork) can swap flat files without redesign; SQLite is the only shipped backend. Rules: `deny_unknown_fields` on TOML; unknown panel id / invalid cron rejected at load *and* at web-UI save; SQLite in WAL mode + `busy_timeout` (web reads never error during tick writes); startup logs a config file hash for support triage. Add `/healthz` endpoint (scheduler + panel-owner liveness bits) for systemd watchdog integration.

## 9. Data model (SQLite, no migrations)

- `bookmarks` (id, group_id, transport, route_no, direction, service_type, stop_id, locale, ordering, enabled, created/updated)
- `bookmark_groups` (id, name unique)
- `schedules` (id, cron string — parsed 5-field cron, name nullable — human label for the schedule list, bookmark_group_id nullable, eta_format, `layout` = **template id or NULL → auto-resolve from (panel aspect class, eta_format)**, is_partial, partial_cycle, enabled, created/updated). Template override file path: `<storage>/templates/<panel-id>.<class>.<format>.css`, precedence: explicit layout id > per-panel override file > canonical template. The 9 canonical templates are embedded, not files.
- `refresh_logs` (id, schedule_id nullable, eta_format, layout, is_partial, error_message, created/updated) — 120-row cap, trim-60 overflow. `NULL` marks manual refreshes.

## 10. Web UI (management interface)

Feature set: bookmarks/groups CRUD, schedules (semantic 5-field cron picker), panel configuration (descriptor pick, rotation, dry-run), manual refresh, refresh logs, screen-dump gallery, per-tick preview from render buffer (not hardware). Screen dumps overwrite per tick from the retained frame — no unbounded dir growth.

Tech: axum — SSR minijinja templates + Datastar 1.0.5 (vendored, served by the binary, no CDN on device) for live updates; Tailwind 4.3.5 + DaisyUI 5.8.3 styling. Dev builds (debug) load the Tailwind browser CDN; release builds embed CSS compiled by the release workflow, and release pages reference no external CDN. No SPA, no Node runtime on device. i18n: fluent (en + zh_Hant_HK), templates take locale. Status page reads display-runtime state (last render, panel type, provider health).

## 11. Testing / CI

- Deterministic provider fixtures (recorded upstream JSON → processors).
- Golden render tests: template × resolution × format → plane bytes hash, **generated per target arch** (integer-px rounding per §6); panel emulator (file-backed frames) so CI never touches hardware.
- Processor-contract lore fixtures (§7) — normalization regressions surface in CI.

**Verification layering (deterministic-first).** Confidence stacks bottom-up; each layer only handles what the one below cannot:
1. **Codebase** — contracts enforce invariants *by construction*: descriptors validated at parse (invalid states unrepresentable), newtype IDs, exhaustive enums; docs describe, types enforce.
2. **Static analysis** — fmt/clippy/audit/deny gates, golden render matrices, compile-time template checks, plus **property-based tests** (`proptest`) for the sampling-blind spots: `RenderFrame` bit-packing round-trips at arbitrary widths, cron parser against a reference, cache-swap property (*no sequence of upstream failures ever replaces a good cache*), renderer determinism across repeated runs.
3. **Runtime verification** — validated-swap caches, clock sanity gate, provider health FSM, staleness precedence, crash-dedupe on restart.
4. **Prose** — spec and rules only for what cannot be a check. Standing rule for every contributor and agent working this repo ("code is memory"): **when correcting a mistake, first ask whether the correction can be a test, lint, or type; prose rules are the last resort, not the first.**
- CI: GitHub Actions (two files: `ci.yml` gate + `release.yml` publish) — `ci.yml` runs fmt, clippy, locked tests, dependency ban, network-quarantined tests, ARM cross-build smoke, and x86_64 golden matrix; `release.yml` publishes tagged artifacts for all four targets.

## 12. Deployment

- Installer script: apt deps (if any), binary drop-in, systemd unit (auto-restart, watchdog), `config.toml` interactively generated on first run.
- Discovered panel via config; probe on startup (`Probe` command).
- No docker.

## 13. Coding standards

- **Rust, canonical**: `rust-toolchain.toml` pins toolchain; the crate declares `edition = "2024"` and an MSRV (`package.rust-version`); lint policy lives in **`Cargo.toml`'s `[lints]` table** (workspace-level `rust.unsafe_code = "forbid"`, `rust.unreachable_pub = "warn"`, curated clippy groups — not `#![deny(...)]` scatter). `cargo fmt --check` + `cargo clippy --all-targets --all-features -- -D warnings` (warnings denied on the CLI, never in source) + `cargo audit` + `cargo deny` on schedule; `--locked` builds everywhere.
- **Housekeeping (the codebase is the agents' teacher)**: `todo!`/`unimplemented!`/`unwrap`-in-production paths are lint-denied — a temporary workaround must be labeled `shortcut: <the limit>, <when to upgrade>` at the moment it is written, so it reads as debt, not as house style; deprecated/dead code is deleted in the change that obsoletes it, never parked for the next agent to copy.
- **Front-end**: template/screen authoring **must load the `frontend-design` skill** (distinctive, intentional visual direction — no default boilerplate look) before any UI work starts; i18n + status-strip constraints from §§6/10 apply to anything designed.

## 14. Open items / phase 2

- Remote-panel streaming ("render host + dumb ESP32 blitter" via a second `PanelBackend`): spec-compatible add-on, no redesign, host side ~days + separate firmware repo.
- ESP32-S3 headless fork (no web, flat-file storage via the §8 storage trait): feature-flag build of the same tree; real cost is RAM tightening + esp-idf maintenance, and it drops the web UI differentiator.
- Ferry providers (HKKF, Sun Ferry): documented realtime endpoint shapes; blocking constraint: single-sailing-per-call and timetable fallback needed for full display value.
- Other vendor brands panel descriptors.
- Auth token for web UI.
- Tramway/timetable display mode (would need a second renderer concept).
