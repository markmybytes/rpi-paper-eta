# rpi-paper-eta v2 — Rewrite Plan

Baseline per `REWRITE_SPEC.md` (2026-11-01). Milestones in dependency order; lanes inside a milestone parallelize. Each milestone names its validation owner. Nothing ships before the previous milestone's checks pass.

## M0 — Skeleton & contracts (foundation)
Goal: repo, types, config, CI green — no behavior yet.

- Repo: single binary crate; modules `panel` `render` `provider` `schedule` `web` `config` `state`.
- **Toolchain + hardware spike (blocking, first)**: pin target (armv6 glibc vs zigbuild musl — one CC path for `ring` + bundled sqlite3); rustls+`ring`+`webpki-roots` pinned, openssl/native-tls banned (`cargo tree` grep in CI); real Zero W spike: HTTPS fetch + idle RSS recorded. The whole rewrite targets this board — toolchain pain is M0 knowledge, not M5 discovery.
- **Cross-lane contracts (exact structs, no improvisation later)**: `RenderFrame` (bit packing, row stride, channel-order enum, `Arc` ownership + last-frame retention, panel-native planes, rotation ownership), `RenderModel` (view model incl. truncation/overflow policy per template, status-strip payload, max rows), `PanelDescriptor` (+ per-model `RefreshStrategy` hook — spike expresses all 5 seed drivers, reports data vs hook split). Golden round-trip per contract.
- Shared types: `Eta` row, `EtaFormat`, `Schedule`, `Bookmark`, `RefreshLog`.
- Fonts pipeline decision: fonttools CI subsetting of NotoSansTC (~1–3 MB static instances), embed strategy, tofu fallback rule.
- `config.toml` loader (deny-unknown, env/flag overrides), first-run secret auto-gen; service/dev run profiles.
- **Designer reviews the data model (§9) + `RenderModel` at M0 exit** — cron-picker and screens bind to this schema; catching schema friction in M0, not M4.
- CI: GitHub Actions in house format (ci.yml + one release workflow, never merged). `ci.yml`: triggers PR + push main + `workflow_call`; no `permissions:` block; no path filters; **no matrix** — jobs per ecosystem, checks ordered cheap→expensive: checkout → `dtolnay/rust-toolchain` (version from `rust-toolchain.toml`, manifest rule) → `rust-cache` → `cargo fmt --check` → `cargo clippy --all-targets --all-features -- -D warnings` → `cargo test`; bump one job per added ecosystem. Release file (`release.yml`): tag `v*` + **`workflow_dispatch` with ref guard** (bare dispatch would publish a ref named `main` — known pitfall, guarded); `concurrency: release-<ref>`, `cancel-in-progress: false`; `permissions: contents: write` at workflow top; `checks` job reuses `ci.yml@main` (the stronger form of the format's two gating options) → build jobs (no matrix — **one job per target**: armv6/armv7/aarch64/x86_64, artifact `<app>.<target>.tar.gz` via `upload-artifact`) → ubuntu publish job: `download-artifact` + merge → `ncipollo/release-action`, `generateReleaseNotes: true`, prerelease sniffed from tag substring; build version injected from `github.ref_name` at link time; zero custom secrets.
- CI also enforces `cargo audit`/`cargo deny` on schedule (spec §14).
- Exit: `cargo build && cargo test` green on all targets; config roundtrip test; **Zero W HTTPS + RSS numbers recorded; x86 CJK flex-row → plane spike renders**.

## M1 — Provider layer (highest external risk, starts earliest)
Goal: reference caches + ETA processors + freshness/health machinery for the realtime set (KMB/LWB, CTB, NLB, GMB, MTR×3, MarDep).

- Lane A: transport client (bounded retry, backoff, provider health state machine, configurable User-Agent, replay proxy for tests).
- Lane B: per-provider reference caches (validated swap writes: parse+sanity → temp file → atomic rename; schema-version int; per-provider TTL floors; route change timestamps via per-entry hash).
- Lane C: processors for the 8 providers — ported normalization lore (service_type opaque per agency, KMB seq+1 + exact-seq-for-circulars, GMB seq 1-indexed rule, NLB bitmask + routeVariantName → extras, CTB bound synthesis/stop-order caveat, scheduled-vs-realtime flag) — all recording fixtures.
- Lane D (parallel, no shared writes): CLI smoke tool — fetch via recorded fixtures, print `Eta` rows; becomes the developer's provider debugger.
- Validation owner: orchestrator. Exit: all providers produce golden `Eta` rows from fixtures; health/TTL/stale states proven in unit tests; zero live network in test suite.

## M2 — Render engine & templates
Goal: HTML(+Tailwind at build)→CSS render pipeline + canonical templates. Depends only on `Eta`/`RenderFrame` types, runs parallel to M1.

- Lane A: render glue engine — CSS parse (**`lightningcss`**, not `styl` — empty crate) → selector/computed properties → taffy, with text measured via shaping during layout (`unicode-linebreak`), and an actual 1-bit glyph rasterizer (`ab_glyph`/tiny-skia; swash only shapes). Render bench: idle + render RSS on x86; per-arch golden hashes (integer-px rounding at the raster boundary).
- Lane B: canonical templates — 3 aspect classes × 3 formats, Tailwind compile step producing plain CSS, status strip element, full-screen error template, en/zh typography, route logos.
- Lane C: golden render tests (spec §11) per template × resolution × channel, with static `EtaFrame` fixtures; template compile errors for out-of-channel colors; layout-overflow warnings surfaced in CI.
- Validation owner: designer reviews templates (status strip real estate per decision); orchestrator reviews determinism. Exit: identical planes across consecutive runs; 9 templates + error template all render fixtures correctly.

## M3 — Panel runtime & scheduler
Goal: real SPI/GPIO path + schedules driving the full refresh pipeline end to end.

- Lane A: panel registry seeded to parity with v1's 5 working drivers (epd1in02, epd1in54, epd1in54_V2, epd3in7, epd4in2b_V2): pins, channels, partial capability; emulator backend adapter from M2's frame files; `RefreshStrategy` hooks where descriptor data is insufficient (per M0 spike report); shutdown handler (finish in-flight render, persist last-frame hash, crash-loop dedupe).
- Lane B: display runtime actor — mailbox (`Render`/`Sleep`/`Clear`/`Probe`), state surface (last result, panel type, error, health); single ownership of SPI/GPIO.
- Lane C: scheduler — real 5-field cron (crontab crate), per-schedule partial-cycle counter, schedule-switch semantics, layout resolution (panel × format × template).
- Exit: emulator end-to-end test ticks a schedule → fetch (mocked) → render → mailbox → frame file; panel descriptors documented as v1-equivalent; on real hardware (smoke): one fresh + one partial render on at least one physical panel.

## M4 — Web UI (designer lane)
Goal: user-friendly management interface, en + zh_Hant_HK. **Visual + copy only against the M0-frozen schema** (designer already reviewed §9/`RenderModel` at M0 exit; schema change here = M3 rework).

- Lane A (designer): **loads the `frontend-design` skill before starting** (spec §14) — management screens per spec §10 — bookmarks/groups CRUD, schedules with redesigned cron-picker UX (semantic selector UI, plain 5-field cron stored), panel configuration (descriptor + rotation + dry run), manual refresh, refresh logs, screen-dump gallery, status page (live + stale badge + provider health + data age).
- Lane B: i18n via fluent (en + zh_Hant_HK); locale split UI vs ETA data.
- Lane C: thin JS islands; verify core flows degrade without JS.
- Exit: designer acceptance checklist pass; no untranslated strings; SSR renders identical logic to v1 features (§13 table).

## M5 — Packaging, dogfooding, release
- Lane A: installer script + systemd unit (restart policy, watchdog), release artifacts per the M0 house-format spec (armv6/armv7/aarch64/x86_64 `<app>.<target>.tar.gz`, version from tag, no signing/SBOM/attestation — house format ships artifacts + generated notes only; checksum generation is a deliberate one-line addition if wanted).
- Lane B: docs — install, configure, troubleshoot; §13 parity checklist becomes user-facing "upgrade notes" (clean cut, fresh config).
- Lane C: dogfood on Pi Zero W + one faster Pi with real panels; record RSS/CPU/idle + partial-refresh behavior.
- Exit: fresh-Pi install ≤5 min; metrics recorded; live display running as systemd service.

## Ordering
M0 → (M1 ∥ M2) → M3 → M4 ∥ M5 tail work → release. M1/M2 share only the M0 type contracts.

## Risks
- CSS-subset renderer edge cases (measurement/clip on 1-bit planes): budgeted calibration pass in M2 lane A; M0 spike pre-proves CJK flex row.
- Toolchain/crypto on armv6 (`ring` C fallback, glibc vs musl): M0 hardware spike verdict gates all other work — failing there escalates (zig-cc shim or target swap) before lanes start.
- Upstream feed changes (KMB service_type, GMB IDs): fixtures pinned; route change timestamps surface drift.
- MTR Bus feed broken upstream (404 CDN-cached): health-down marking; not a release blocker.
- Template constraints vs designer ambitions (status strip min-height, hide-on-small rule): resolved in M2 exit review, before M4 starts.

## Phase 2 backlog (not committed)
- Ferry providers (realtime endpoints verified; single-sailing-per-call semantics documented; scheduled-row fallback design if reintroduced).
- Extended panel registry beyond v1 parity set.
- Optional web auth token.
- Timetable display mode (second renderer concept for schedule-only agencies).
