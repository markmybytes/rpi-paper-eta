# Install paper-eta on a Raspberry Pi

Target: **≤ 5 minutes from a blank SD card to a booted service** — the device
is an appliance, and install should feel like one.

You need:

- Raspberry Pi Zero W or newer (armv6 / armv7 / aarch64; the installer detects
  the target from `uname -m`).
- One supported Waveshare e-paper panel wired on the HAT header (RST 17,
  DC 25, CS 8, BUSY 24, PWR 18; SPI bus 0 device 0).
  Supported ids: `epd1in02`, `epd1in54`, `epd1in54_V2`, `epd3in7`,
  `epd4in2b_V2` (see [configure.md](configure.md)).
- A microSD card (8 GB+) and a 2.4 GHz Wi-Fi network.
- Internet access on the Pi (the installer downloads the release binary and
  the daemon fetches ETAs from data.gov.hk).

## 1. Flash Raspberry Pi OS Lite

1. Open Raspberry Pi Imager. Choose **Raspberry Pi OS Lite** (no desktop) —
   32-bit for Zero W / Pi 1-class boards, 64-bit for Pi 3/4/5.
2. In the Imager settings (gear icon), set: hostname (e.g. `paper-eta`),
   username/password, Wi-Fi SSID + password + country, and enable SSH.
3. Write the card, insert it, boot the Pi. Wait ~1 minute, then
   `ssh <user>@paper-eta.local` (or the IP from your router).

## 2. Enable SPI

The panel driver talks SPI through `spidev`; SPI is off by default on a
fresh OS Lite image.

```sh
sudo raspi-config nonint do_spi 0
```

(Reboot is not required before install, but the panel only works once SPI is
enabled; reboot if the panel is silent on first render.)

## 3. Run the installer

From the Pi:

```sh
curl -fsSL https://raw.githubusercontent.com/markmybytes/rpi-paper-eta/main/scripts/install.sh -o install.sh && sudo bash install.sh
```

Or from a repo checkout: `sudo bash scripts/install.sh`.

The installer:

1. Detects the target triple (`armv6l` → `arm-unknown-linux-gnueabihf`,
   `armv7l` → `armv7-unknown-linux-gnueabihf`, `aarch64` →
   `aarch64-unknown-linux-gnu`). Override with `--target <triple>`.
2. Downloads `paper-eta-<target>` from the latest GitHub release, checks its
   size and ELF header, and installs it to `/opt/paper-eta/paper-eta`
   (root:root, 0755). If no release has been published yet, the download
   reports HTTP 404 with `no release published yet; build from source or wait
   for v2.0.0`. To install a locally built binary instead (no download):
   `sudo bash install.sh --bin ./paper-eta`. The `--bin` path needs no network.
3. On **first run only** (no `/etc/paper-eta/config.toml` yet), asks a few
   questions and writes `/etc/paper-eta/config.toml`:

   | prompt | default | notes |
   |---|---|---|
   | Panel id | `epd3in7` | one of the five ids; one-line description printed |
   | Rotation | `0` | `0`, `90`, `180`, `270` |
   | Web bind address | `0.0.0.0` | LAN access, no auth |
   | Web port | `8192` | |
   | UI locale | `en` | `en` or `zh_Hant_HK` |
   | ETA locale | `zh_Hant_HK` | `en` or `zh_Hant_HK` |
   | Storage directory | `/var/lib/paper-eta` | |

   The session secret is **not** written by the installer — the daemon
   generates it and writes it back on first start.
4. Creates the storage directory, installs
   `/etc/systemd/system/paper-eta.service`, then runs
   `systemctl daemon-reload && systemctl enable --now paper-eta`.
5. Prints a support block: the config file sha256, the `/healthz` URL, and
   the log location hint.

## 4. Verify (the fresh-SD-card drill)

1. `systemctl status paper-eta` — expect `active (running)`.
2. `curl http://localhost:8192/healthz` — expect HTTP 200 with
   `{"scheduler_live":true,"panel_live":true}`.
3. `journalctl -u paper-eta -n 50 --no-pager` — expect startup lines
   including the config hash and, once the clock is synced, the first
   refresh.
4. Open `http://<pi-address>:8192/` on a phone or PC on the same network.
   Add a bookmark, a schedule, and trigger a manual refresh.

The whole sequence from step 1 to a booted service is the ≤ 5-minute budget
(dogfood step 1 in [../HARDWARE_HANDOVER.md](../HARDWARE_HANDOVER.md)).

## Re-running the installer

Re-run the installer with a newer release (or a new `--bin` binary) — an
existing `/etc/paper-eta/config.toml` is kept untouched.

## Troubleshooting

See [troubleshooting.md](troubleshooting.md), or `paper-eta doctor` on the
device for toolchain / clock / TLS sanity checks.
