# Benchmarks (plan artifacts: T0.1 / T2.4)

Measurement policy: idle RSS from `/proc/self/status` VmRSS on the target
device; fetch timing = full TLS GET wall time. Zero W numbers are hardware
items tracked in `docs/HARDWARE_HANDOVER.md` — they are filled by the
author on-device; they gate the v2.0.0 tag, not the branch.

## T0.1 — spike (2026-12-22)

| metric | value | where |
|---|---|---|
| host build | `cargo build --locked --all-targets` zero warnings | windows-gnu host, rust 1.100.1 |
| CI gate + armv6 zigbuild smoke | pass (PR #1 run 51075168150) | GitHub Actions, ubuntu runner |
| `paper-eta doctor` TLS fetch | see below (host run) | dev PC |
| idle RSS (dev PC, windows-gnu) | n/a (VmRSS is Linux-only; host number is meaningless for the target) | — |
| **Zero W: TLS fetch + idle RSS** | **HARDWARE — pending** | `./paper-eta doctor` on device |

Host doctor run (evidence line, updated at gate time): see git history of
this file for the exact values printed on the dev machine.

2026-12-22 host run (windows-gnu dev PC): `toolchain OK`, `clock year=2026
OK`, `TLS fetch OK: https://data.gov.hk -> HTTP 200` (rustls+ring), RSS
n/a on Windows (VmRSS is Linux-only).

Ceilings (spec §2): idle RSS <= 30 MB on Zero W (10-15 MB stretch);
escalation per risk R3 if blown.

## T2.4 — render bench (pending M2)

| metric | x86 dev | Zero W |
|---|---|---|
| render time (wide template, 480x280) | pending | HARDWARE — pending |
| render peak RSS | pending | HARDWARE — pending |
