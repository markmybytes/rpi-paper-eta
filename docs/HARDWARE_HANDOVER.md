# Hardware handover — items blocked on a human + a booted Raspberry Pi Zero W

The v2 rewrite proceeded autonomously through the codeable plan. These items
are deferred because they need physical hardware or a human decision. Work
through them top to bottom when you're back; they gate the v2.0.0 tag, nothing
else.

## 1. Zero W toolchain spike (plan T0.1 / D1 go-no-go)

1. Download the CI-built `armv6` (or musl) artifact from the release workflow
   run on branch/tag `m0-skeleton` (see `.github/workflows/release.yml` output).
2. Copy to the Zero W, run: `./paper-eta doctor`
   Expected: toolchain OK, TLS fetch OK (HTTP 200 from https://data.gov.hk),
   clock year sane, RSS < 40 MB.
3. Record numbers (idle RSS + fetch timing) in `docs/benchmarks.md`.
4. If TLS fails: this triggers **D1 escalation** (REWRITE_PLAN §2, options
   a/b/c in order). Do not ship on a target that never booted.

## 2. M2 render bench on Zero W (plan T2.4)

`paper-eta render --fixture tests/fixtures/render/wide_mixed.json --out out/`
on-device: render time + RSS peak into `docs/benchmarks.md`. Ceiling 30 MB
idle; escalate per R3 if blown.

## 3. Panel hardware smoke (plan M3 exit)

One fresh + one partial render on at least one physical panel (any of the
seed five), photographed, filed under `docs/hardware/`.

## 4. Dogfood protocol (plan §8, T5.3) — the release rehearsal

The nine-step checklist is in `docs/REWRITE_PLAN.md` §8. All nine steps on
the exact release artifact; results to `docs/hardware/`. Any red = fix,
restart from the failed step. 9/9 green is the definition of "ready to tag
v2.0.0". User-facing versions of the install/clock/crash/shutdown steps live
in `docs/user/install.md` and `docs/user/troubleshooting.md`.

## 5. Release

Tag `v2.0.0` only after 1–4 are green; release.yml publishes 4 artifacts.

---
Status log:
- 2026-12-22: file created; nothing above has run yet (hardware not touched
  during the autonomous pass).
