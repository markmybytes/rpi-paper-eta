# Troubleshooting

First stop: `paper-eta doctor` on the Pi — it prints toolchain, clock sanity,
TLS fetch to data.gov.hk, and idle RSS.

## The panel stays blank after boot (clock gate)

The Pi Zero W has no real-time clock, so on boot the system clock is wrong
until NTP syncs. The scheduler and providers **stay idle until the wall
clock is sane** (`year > 2025`), then the first refresh fires on clock sync —
not on the first cron match. This is expected behavior, not a fault.

- Check: `date` should show the current year. If it shows 1970, wait for
  network/NTP; `paper-eta doctor` prints `clock: year=... OK/FAIL`.
- The log shows the clock gate holding refreshes until sync.
- If the Pi has no network, the clock never becomes sane and nothing renders.

## Provider down vs stale data

- **Stale** means the last fetch is older than the schedule cadence. The
  panel keeps the last values and adds a `~` badge in the status strip; the
  web status page always shows data age. After 3× cadence with no fresh
  data, the error path applies.
- **Provider down** is a separate health state (healthy → degraded → down
  after 3 consecutive failed attempts), shown in the status strip and the
  web status page. A down provider alone never bypasses the last-frame
  grace — the panel shows stale values with `~` until age > 3× cadence.
- A full-screen error appears only when nothing was ever fetched since
  startup, or past the 3× grace. Recovery is automatic on the next
  successful fetch.
- Retry/backoff and minimum-interval rules are enforced per provider in the
  provider pipeline.

## Panel not detected / wrong panel

- At boot, the configured `[panel] id` must be one of the five supported
  ids; an unknown id is rejected at load with the valid list in the error.
- The panel is probed on startup (`Probe`). Check that:
  - SPI is enabled (`sudo raspi-config nonint do_spi 0`, then reboot).
  - The HAT wiring matches: RST 17, DC 25, CS 8, BUSY 24, PWR 18, SPI bus 0
    device 0.
  - `[panel] id` matches the physical module — e.g. `epd1in54` and
    `epd1in54_V2` are different modules; `epd4in2b_V2` is the dual-channel
    (black + red) panel.
- Test without hardware: set `dry_run = true` in `[panel]` (or run the dev
  profile / emulator) and check the web preview or screen dumps.

## Reading logs and refresh logs

- **Refresh logs** (per-tick history): web UI → Refresh logs. The last 120
  rows are kept; when the table overflows the oldest 60 are trimmed. Rows
  with no schedule id are manual refreshes.
- **Daemon logs**: `journalctl -u paper-eta -f` for live output, or files
  under the configured `log_dir` (default `/var/lib/paper-eta/logs`). Set
  `[log] level = "debug"` for verbose output, then restart the service.
- Startup logs include a hash of `config.toml` for support triage — compare
  it with `sha256sum /etc/paper-eta/config.toml` when reporting an issue
  (note: the hash changes once on first start when the daemon writes the
  generated session secret).

## Crash-loop dedupe (why restarts don't flash the panel)

The last rendered frame's hash is persisted in storage. If the process
crashes and systemd restarts it (`Restart=on-failure`, `RestartSec=10`), a
restart that would produce the same frame is skipped — the panel is not
re-flashed. This protects the panel's limited full-refresh lifetime (~10k
full refreshes) from restart storms. Seeing "retained frame" in the log after
a `kill -9` test is the dedupe working.

## Reading `/healthz`

```sh
curl -i http://localhost:8192/healthz
```

Returns HTTP 200 with JSON:

```json
{"scheduler_live":true,"panel_live":true}
```

- `scheduler_live`: the scheduler task is alive.
- `panel_live`: the display runtime (panel owner) is alive.

If the request fails or a bit is false, check `systemctl status paper-eta`
and `journalctl -u paper-eta -n 100`. A `Restart=on-failure` loop points at a
config or hardware error — read the first error in the journal.
