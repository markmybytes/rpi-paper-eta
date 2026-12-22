# rpi-paper-eta v2

A Raspberry Pi + e-paper display showing real-time Hong Kong transit ETAs
from [DATA.GOV.HK](https://data.gov.hk/en/), with a bilingual (en /
zh_Hant_HK) web management interface. v2 is a single Rust binary: scheduler
+ providers + renderer + panel owner + embedded web UI in one process, built
to run well on a Raspberry Pi Zero W (armv6) and up.

## What it is

Bookmark routes (KMB/LWB, CTB, NLB, GMB, MTR heavy rail, MTR LRT, MTR bus,
MarDep), group them, schedule refreshes with real 5-field cron, and the
panel renders the ETA rows in black / red on the Waveshare e-paper panel you
configured. Everything is managed from the web UI on your LAN — no config
file editing for daily use. Data is realtime-only from data.gov.hk; ferry
providers are out of scope for v2.

New to v2 from the Python v1 app? Read [docs/UPGRADE.md](docs/UPGRADE.md):
it is a **clean cut** — no v1 data import.

## Architecture (in prose)

One process, one tokio runtime, four long-lived tasks plus one actor:

- **Display runtime (panel owner)** — the actor and the sole code path
  touching the panel. Talks SPI/GPIO through a `PanelBackend` trait
  (`SpiBackend` for real hardware, an emulator backend for dev/CI). It owns
  a mailbox with `Render(frame)`, `Sleep`, `Clear`, and `Probe` commands,
  and owns panel state (last image hash, last result, current error). Web
  UI and scheduler send it commands; there are no shared locks.
- **Scheduler** — parses real 5-field cron expressions, holds per-schedule
  state (partial-refresh cycle counter, full-refresh on schedule switch),
  and on each tick drives fetch → render → mailbox command. It stays idle
  until the wall clock is sane (Zero W has no RTC).
- **Providers** — fetch realtime ETAs from data.gov.hk (bounded retry +
  backoff, per-provider health state machine, validated-swap reference
  caches), process them into a shared `Eta` row model.
- **Web** — axum + SSR minijinja templates + small vanilla JS islands,
  bilingual (en / zh_Hant_HK), no Node runtime on device, core flows work
  without JavaScript.
- **Renderer** — CSS-driven layout (lightningcss → taffy) with swash
  shaping/rasterization into 1-bit planes; 9 canonical templates (3 aspect
  classes × 3 ETA formats) + a full-screen error template, embedded fonts.

Config is one `config.toml` (no `.env`, no `config.json`); data lives in
SQLite.

## Quickstart

Flash Raspberry Pi OS Lite, enable SPI, and run the installer:

```sh
curl -fsSL https://raw.githubusercontent.com/markmybytes/rpi-paper-eta/main/scripts/install.sh -o install.sh
sudo bash install.sh
```

Full steps: [docs/user/install.md](docs/user/install.md).
Configuration reference: [docs/user/configure.md](docs/user/configure.md).
Troubleshooting: [docs/user/troubleshooting.md](docs/user/troubleshooting.md).

## Development

Requires a host Rust toolchain (CI cross-builds the ARM targets; dev
machines need only their host toolchain).

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

CLI harnesses:

```sh
cargo run -- doctor
cargo run -- eta kmb 1 0 --fixture tests/fixtures/providers/kmb/route_eta_1_1.json
cargo run -- render --fixture tests/fixtures/render/wide_mixed.json --template wide.mixed --out out/
cargo run -- dev --schedule tests/fixtures/sched/basic.toml --fixtures tests/fixtures/providers
```

- `doctor` — toolchain / clock / TLS fetch / RSS sanity check.
- `eta` — provider debugger (live fetch or `--fixture` replay).
- `render` — offline render viewer: fixture → 1-bit PNG previews per channel.
- `dev` — one tick per schedule into the emulator frames directory.

Project docs: [docs/REWRITE_SPEC.md](docs/REWRITE_SPEC.md) (contract of what
gets built) and [docs/REWRITE_PLAN.md](docs/REWRITE_PLAN.md) (milestones,
gates, dogfood protocol). Provider health:
[docs/provider-health.md](docs/provider-health.md). Benchmarks:
[docs/benchmarks.md](docs/benchmarks.md).

## Release gate — hardware honesty

A v2.0.0 tag is only cut after the **dogfood protocol** (plan §8) passes
9/9 on real hardware — a fresh SD card install in ≤ 5 minutes, clock-gate
check, RSS ≤ 30 MB idle, end-to-end soak, partial-refresh series, failure
UX, crash recovery, clean shutdown, and a no-JS web UI pass — on the exact
released artifact. Hardware-blocked items are tracked in
[docs/HARDWARE_HANDOVER.md](docs/HARDWARE_HANDOVER.md). If a step there is
still pending, the release has not been verified on device yet.

## License

See `LICENSE.txt` in the repository root.
