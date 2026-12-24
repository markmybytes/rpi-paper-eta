# Configure paper-eta

All settings live in one TOML file, `/etc/paper-eta/config.toml` by default.
The path can be overridden with the `--config` flag or the `PAPER_ETA_CONFIG`
environment variable (the systemd unit sets both).

Rules enforced at load (not at first render):

- Unknown keys are rejected — a typo fails the boot with a clear error.
- Unknown `[panel] id` values are rejected with the list of valid ids.
- `[panel] rotation` must be `0`, `90`, `180`, or `270`.
- Every section has defaults, so a minimal file with only `[panel] id`
  loads.

The installer writes this file on first run; edit it by hand or re-run the
installer (it keeps an existing file). Restart after edits:
`sudo systemctl restart paper-eta`.

## Top-level

```toml
profile = "service"   # "service" (systemd, real panel) or "dev" (panel emulator, localhost)
```

## `[paths]`

```toml
[paths]
storage_dir = "/var/lib/paper-eta"          # SQLite DB, caches, emu frames
log_dir = "/var/lib/paper-eta/logs"
screen_dump_dir = "/var/lib/paper-eta/screen_dumps"
```

Data (bookmarks, schedules, refresh logs) lives in SQLite under
`storage_dir`. Screen dumps are overwritten per tick — the directory does
not grow without bound.

## `[security]`

```toml
[security]
session_secret = ""   # leave empty on first run
```

On first start the daemon generates a random 64-hex-character secret and
writes it back atomically. You do not need to create it yourself.

## `[web]`

```toml
[web]
bind_address = "0.0.0.0"
port = 8192
```

There is no web authentication (LAN assumption). Bind `127.0.0.1` if you only
ever use the panel. `/healthz` is served on the same port.

## `[panel]`

```toml
[panel]
id = "epd3in7"
rotation = 0
dry_run = false
```

Supported panels (config id → geometry, channels, partial refresh):

| id | size | channels | partial |
|---|---|---|---|
| `epd1in02` | 1.02in 80x128 | black | yes |
| `epd1in54` | 1.54in 200x200 | black | no |
| `epd1in54_V2` | 1.54in 200x200 | black | yes |
| `epd3in7` | 3.7in 480x280 | black | no |
| `epd4in2b_V2` | 4.2in 400x300 | black + red | no |

The panel is probed on startup (`Probe` command). `rotation` rotates the
rendered frame; `dry_run = true` renders without driving the panel (useful
for testing a configuration without a physical display).

## `[locale]`

```toml
[locale]
ui_locale = "en"          # web UI language: "en" or "zh_Hant_HK"
eta_locale = "zh_Hant_HK" # ETA row language: "en" or "zh_Hant_HK"
```

The two are split: you can read the management UI in English while the
panel shows Chinese stop names (or the reverse).

## `[cache]`

```toml
[cache.ttl_overrides]
kmb = 120
```

Per-provider TTL overrides keyed by lowercase provider name (`kmb`, `ctb`,
`nlb`, `gmb`, `mtr`, `lrt`, `mtrbus`, `mardep`). Overrides can raise TTLs
but never go below the provider's minimum fetch interval.

## `[log]`

```toml
[log]
level = "info"        # e.g. debug, info, warn
rotation = "daily"    # e.g. daily, hourly
```

## Web UI tour

The management interface is served at `http://<pi-address>:8192/`. It is
bilingual — labels shown below in English first, with 中文（繁體）where it
helps — and needs a modern browser with JavaScript enabled (Datastar). The Pi
serves its own script, so the browser needs no internet access for the UI
itself.

- **Status (狀態)**: last render result, panel type, data age, stale badge,
  provider health (healthy / degraded / down), scheduler liveness.
- **Bookmarks (路線書籤)**: add route bookmarks per transport (KMB, CTB,
  NLB, GMB, MTR heavy rail, MTR LRT, MTR bus, MarDep) and organise them in
  bookmark groups (分組).
- **Schedules (排程)**: create refresh schedules with a semantic cron picker
  (stores a plain 5-field cron string), pick a bookmark group, ETA format
  (absolute / relative / mixed), and optional partial-refresh settings.
- **Panel (面板)**: choose the panel descriptor, rotation, and dry-run.
- **Refresh logs (刷新記錄)**: the last 120 refreshes, newest first; manual
  refreshes are marked separately. Filter by schedule.
- **Screen dumps (螢幕截圖)**: the latest frame per tick from the render
  buffer (always available, not read from the panel).
- **Manual refresh (手動刷新)**: triggers a tick now via the display runtime
  and shows the per-tick preview.
