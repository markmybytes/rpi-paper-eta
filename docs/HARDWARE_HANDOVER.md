# Hardware handover — items gated on a human and a booted Raspberry Pi Zero W

These items need physical hardware or a human decision. They gate the `v2.0.0` tag, nothing else. Every item below is marked **verified** (host-side evidence on disk) or **pending** (no device touched). Work through them top to bottom; any red = fix, restart from the failed step. 9/9 green on the dogfood checklist plus items 1–3 green is the definition of "ready to tag v2.0.0".

## 1. Zero W doctor run

- **Verified (host):** `cargo build --locked --all-targets` zero warnings; CI armv6 zigbuild smoke pass; host `paper-eta doctor` printed `toolchain OK`, `clock year=2026 OK`, `TLS fetch OK: https://data.gov.hk -> HTTP 200` (rustls+ring). VmRSS is Linux-only, so no RSS number on the Windows dev host.
- **Pending (hardware):** download the CI-built `armv6` (or musl) artifact from the release workflow (see `.github/workflows/release.yml`), copy to the Zero W, run `./paper-eta doctor`. Expected: toolchain OK, TLS fetch OK (HTTP 200 from `https://data.gov.hk`), clock year sane, RSS < 40 MB. Record idle RSS + fetch timing in `docs/benchmarks.md`.
- **If TLS fails:** escalate before shipping, in order — (a) zig-cc shim with pinned `ring` version; (b) `rustls` with pure-Rust provider + reduced cert set; (c) target swap (armv7 minimum, Zero 2 W). Record the chosen option in `docs/SPEC.md`. Do not ship on a target that never booted.

## 2. Benchmarks on device

- **Verified (host):** x86_64 windows-gnu dev PC, Rust 1.100.1, `tests/fixtures/render/wide_mixed.json`, template `wide.mixed` (480×280, black+red), 10 renders after 1 warm-up (median of 10): release 2.921 ms, dev 25.133 ms, release peak `WorkingSet64` 7.9 MB (not Linux VmRSS). See `docs/benchmarks.md`.
- **Pending (hardware):** on-device render bench with `paper-eta render --fixture tests/fixtures/render/wide_mixed.json --out out/` — median render time + peak VmRSS into `docs/benchmarks.md`. Ceiling: ≤ 30 MB idle RSS (10–15 MB stretch). If blown, re-cut the font subset, drop red-channel raster for mono panels, or justify raising the published ceiling.

## 3. Panel photos per driver

- **Pending (hardware):** one fresh + one partial render on at least one physical panel for each of the five seed drivers (`epd1in02`, `epd1in54`, `epd1in54_V2`, `epd3in7`, `epd4in2b_V2`), photographed and filed under `docs/hardware/`. Partial-capable panels only need the partial render where supported.

## 4. Dogfood checklist — the release rehearsal

Run all nine steps on the exact release candidate artifact, on real hardware; results to `docs/hardware/`. All **pending** (device not touched). User-facing versions of install/clock/crash/shutdown steps live in `docs/user/install.md` and `docs/user/troubleshooting.md`.

1. **Fresh SD install ≤ 5 min** — flash blank Raspberry Pi OS Lite → run installer → booted service (`systemctl status` active, `/healthz` 200).
2. **Clock gate** — boot with no network → verify no render fires until NTP sync (log shows clock gate), then first refresh lands within one cron tick of sync.
3. **Crash/restart** — `kill -9` mid-render → restart dedupes via persisted last-frame hash (no re-flash), logs show retained-frame hit.
4. **Shutdown** — `systemctl stop` mid-tick → in-flight render finishes, panel slept, no half-write artifacts on next start.
5. **Partial refresh cycle** — partial-capable panel, partial cycle 5 → observe 4 partials + 1 full per 5 ticks (photo series).
6. **Schedule switch** — switch schedules → one full refresh on the switch, then the partial cycle restarts from full.
7. **Screen dump** — per-tick overwrite from the retained render frame; gallery rotates, directory does not grow unbounded.
8. **Web UI browser smoke (Datastar)** — on the Pi and from a desktop browser: open the UI, trigger a manual refresh, save one bookmark, see the status page update live without reload.
9. **24 h soak** — sustained idle RSS ≤ 30 MB with render peak recorded, zero errors in refresh logs, frames advance; failure UX: block the API endpoint → stale badge within 3 ticks, full-screen error only past 3× cadence, recovery automatic on next successful fetch.

## 5. Release

- **Pending:** tag `v2.0.0` only after items 1–3 and all nine dogfood steps are green; `release.yml` publishes four artifacts.
