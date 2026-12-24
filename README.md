# paper-eta

A single Rust binary that renders live Hong Kong transit ETAs onto Waveshare
e-paper panels on a Raspberry Pi. A bilingual (en / zh_Hant_HK) web UI on the
LAN manages bookmarks, refresh schedules, and panel configuration — no config
file editing for daily use. ETA data is realtime-only from data.gov.hk, covering
KMB, CTB, NLB, GMB, MTR heavy rail, MTR LRT, MTR bus, and MarDep.

## Hardware

- Raspberry Pi Zero W, Pi 3, Pi 4, or Pi 5 (armv6 / armv7 / aarch64).
- One supported Waveshare SPI e-paper panel on the HAT header:

| Config `[panel] id` | Model | Resolution | Colour |
|---|---|---|---|
| `epd1in02` | 1.02in | 80x128 | black |
| `epd1in54` | 1.54in | 200x200 | black |
| `epd1in54_V2` | 1.54in V2 | 200x200 | black |
| `epd3in7` | 3.7in | 480x280 | black |
| `epd4in2b_V2` | 4.2in V2 | 400x300 | black + red |

## Install

Flash Raspberry Pi OS Lite, enable SPI, then run the installer on the Pi:

```sh
curl -fsSL https://raw.githubusercontent.com/markmybytes/rpi-paper-eta/main/scripts/install.sh -o install.sh && sudo bash install.sh
```

From a checkout of this repository:

```sh
sudo bash scripts/install.sh
```

The installer asks for panel, rotation, web bind/port, locales, and storage
directory on first run, then installs the binary, writes
`/etc/paper-eta/config.toml`, and enables the systemd service. Full steps,
including installing a locally built binary with `--bin <path>`:
[docs/user/install.md](docs/user/install.md).

## Configuration

All settings live in one `config.toml` at `/etc/paper-eta/config.toml`.
Reference: [docs/user/configure.md](docs/user/configure.md).
Troubleshooting: [docs/user/troubleshooting.md](docs/user/troubleshooting.md).

## Architecture

One process, one tokio runtime. The **display runtime** is the sole owner of the
panel: it receives `Render`, `Sleep`, `Clear`, and `Probe` commands over a
mailbox, tracks the last frame hash, and drives SPI/GPIO through a backend
trait (real hardware or an emulator for development). The **scheduler loop**
parses 5-field cron expressions, drives fetch → render → mailbox on each tick,
and stays idle until the wall clock is sane on RTC-less boards. The **provider
pipeline** fetches upstream ETAs with bounded retry/backoff and validated-swap
reference caches, then normalizes them into the shared `Eta` row model. The
**web UI** (axum, server-rendered templates, Datastar 1.0.5 vendored by the binary, Tailwind 4.3.5 + DaisyUI 5.8.3) sends
commands to the display actor and reads state from **SQLite** storage.
Configuration is one `config.toml`; bookmarks, schedules, and refresh history
live in SQLite under `storage_dir`.

## Development

Requires a Rust toolchain on the host.

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

CLI harnesses (verified against `src/main.rs`):

```sh
cargo run -- eta kmb 1 0 --fixture tests/fixtures/providers/kmb/route_eta_1_1.json
cargo run -- render --fixture tests/fixtures/render/wide_mixed.json --template wide.mixed --out out/
cargo run -- dev --schedule tests/fixtures/sched/basic.toml --fixtures tests/fixtures/providers
```

- `paper-eta eta` — provider debugger (live fetch or `--fixture` replay).
- `paper-eta render` — offline render viewer: fixture → 1-bit PNG previews.
- `paper-eta dev` — one tick per schedule into the emulator frames directory.

Project docs: [docs/SPEC.md](docs/SPEC.md) and
[docs/HARDWARE_HANDOVER.md](docs/HARDWARE_HANDOVER.md).

Hardware-verification status is in
[docs/HARDWARE_HANDOVER.md](docs/HARDWARE_HANDOVER.md); the first tagged release
is pending on-device verification.

## License

GNU Affero General Public License v3.0 only — see [LICENSE](LICENSE).
