#!/usr/bin/env bash
# paper-eta installer — runs ON the Raspberry Pi.
# Usage: sudo bash scripts/install.sh [--target <triple>] [--bin <path>]
#   --target  release artifact triple (default: detected from uname -m)
#   --bin     install this local binary instead of downloading a release
set -euo pipefail

REPO="markmybytes/rpi-paper-eta"
INSTALL_DIR="/opt/paper-eta"
BIN_PATH="${INSTALL_DIR}/paper-eta"
CONFIG_DIR="/etc/paper-eta"
CONFIG_FILE="${CONFIG_DIR}/config.toml"
UNIT_FILE="/etc/systemd/system/paper-eta.service"

ORIG_ARGS=("$@")
TARGET=""
LOCAL_BIN=""

usage() {
  sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'
  exit "${1:-0}"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET="${2:?--target needs a value}"
      shift 2
      ;;
    --bin)
      LOCAL_BIN="${2:?--bin needs a path}"
      shift 2
      ;;
    -h|--help)
      usage 0
      ;;
    *)
      echo "install.sh: unknown argument: $1" >&2
      usage 1
      ;;
  esac
done

if [[ "${EUID}" -ne 0 ]]; then
  if [[ -f "$0" ]]; then
    exec sudo -- bash "$0" "${ORIG_ARGS[@]}"
  fi
  echo "install.sh: must run as root (pipe into: sudo bash)" >&2
  exit 1
fi

if [[ -z "$TARGET" ]]; then
  case "$(uname -m)" in
    armv6l|armv6*) TARGET="arm-unknown-linux-gnueabihf" ;;
    armv7l|armv7*) TARGET="armv7-unknown-linux-gnueabihf" ;;
    aarch64|arm64) TARGET="aarch64-unknown-linux-gnu" ;;
    *)
      echo "install.sh: unsupported machine $(uname -m); pass --target <triple>" >&2
      exit 1
      ;;
  esac
fi
case "$TARGET" in
  arm-unknown-linux-gnueabihf|armv7-unknown-linux-gnueabihf|aarch64-unknown-linux-gnu|x86_64-unknown-linux-gnu) ;;
  *)
    echo "install.sh: unknown target '$TARGET'" >&2
    exit 1
    ;;
esac

# apt deps only for the release download path; --bin must work offline.
need=()
if [[ -z "$LOCAL_BIN" ]]; then
  command -v curl >/dev/null 2>&1 || need+=(curl ca-certificates)
  command -v file >/dev/null 2>&1 || need+=(file)
fi
if (( ${#need[@]} )); then
  apt-get update -qq
  apt-get install -y --no-install-recommends "${need[@]}"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

if [[ -n "$LOCAL_BIN" ]]; then
  [[ -f "$LOCAL_BIN" ]] || { echo "install.sh: binary not found: $LOCAL_BIN" >&2; exit 1; }
  src="$LOCAL_BIN"
else
  url="https://github.com/${REPO}/releases/latest/download/paper-eta-${TARGET}"
  echo "Downloading ${url}"
  status="$(curl -sSL --retry 3 -o "${tmp}/paper-eta" -w '%{http_code}' "$url")" || {
    echo "install.sh: download failed: ${url}" >&2
    exit 1
  }
  if [[ "$status" == "404" ]]; then
    echo "install.sh: no release published yet; build from source or wait for v2.0.0" >&2
    echo "  (${url} returned HTTP 404)" >&2
    exit 1
  fi
  if [[ "$status" != 2?? ]]; then
    echo "install.sh: download failed (HTTP ${status}): ${url}" >&2
    exit 1
  fi
  src="${tmp}/paper-eta"
fi

size="$(wc -c < "$src" | tr -d ' ')"
if [[ "$size" -lt 100000 ]]; then
  echo "install.sh: artifact is suspiciously small (${size} bytes)" >&2
  exit 1
fi
if command -v file >/dev/null 2>&1; then
  desc="$(file -b "$src")"
  if [[ "$desc" != *ELF* ]]; then
    echo "install.sh: not an ELF executable: ${desc}" >&2
    exit 1
  fi
  case "$TARGET" in
    arm*|aarch64*)
      if [[ "$desc" != *ARM* ]]; then
        echo "install.sh: expected an ARM ELF for ${TARGET}, got: ${desc}" >&2
        exit 1
      fi
      ;;
  esac
else
  magic="$(od -An -tx1 -N4 "$src" | tr -d ' \n')"
  if [[ "$magic" != "7f454c46" ]]; then
    echo "install.sh: not an ELF executable (magic ${magic:-none})" >&2
    exit 1
  fi
  desc="ELF executable"
fi
echo "Binary: ${desc} (${size} bytes)"

install -d -o root -g root -m 0755 "$INSTALL_DIR"
install -o root -g root -m 0755 "$src" "$BIN_PATH"

install -d -o root -g root -m 0755 "$CONFIG_DIR"

PANEL=""
ROTATION=""
BIND=""
PORT=""
UI_LOCALE=""
ETA_LOCALE=""
STORAGE_DIR=""

if [[ -f "$CONFIG_FILE" ]]; then
  echo "Existing config kept: ${CONFIG_FILE}"
else
  echo
  echo "First run: generating ${CONFIG_FILE}"
  echo "Panels ([panel] id):"
  echo "  epd1in02      1.02in 80x128   black only, partial refresh (smallest)"
  echo "  epd1in54      1.54in 200x200  black only, full refresh only"
  echo "  epd1in54_V2   1.54in 200x200  black only, partial refresh (V2 module)"
  echo "  epd3in7       3.7in 480x280   black only, full refresh only (wide)"
  echo "  epd4in2b_V2   4.2in 400x300   black + red, full refresh only"
  if [[ -r /dev/tty ]]; then
    exec < /dev/tty
  fi
  ask() { # ask <var> <prompt> <default>
    local __var="$1" __prompt="$2" __default="$3" __answer=""
    read -r -p "${__prompt} [${__default}]: " __answer || true
    printf -v "$__var" '%s' "${__answer:-$__default}"
  }
  while true; do
    ask PANEL "Panel id" "epd3in7"
    case "$PANEL" in
      epd1in02|epd1in54|epd1in54_V2|epd3in7|epd4in2b_V2) break ;;
      *) echo "  choose one of the five ids above" ;;
    esac
  done
  while true; do
    ask ROTATION "Rotation (0/90/180/270)" "0"
    case "$ROTATION" in
      0|90|180|270) break ;;
      *) echo "  rotation must be 0, 90, 180 or 270" ;;
    esac
  done
  while true; do
    ask BIND "Web bind address" "0.0.0.0"
    [[ "$BIND" =~ ^[0-9A-Za-z.:-]+$ ]] && break
    echo "  bind address: IP/hostname characters only"
  done
  while true; do
    ask PORT "Web port" "8192"
    if [[ "$PORT" =~ ^[0-9]+$ ]] && (( PORT >= 1 && PORT <= 65535 )); then break; fi
    echo "  port must be 1-65535"
  done
  while true; do
    ask UI_LOCALE "UI locale (en/zh_Hant_HK)" "en"
    case "$UI_LOCALE" in
      en|zh_Hant_HK) break ;;
      *) echo "  locale must be en or zh_Hant_HK" ;;
    esac
  done
  while true; do
    ask ETA_LOCALE "ETA locale (en/zh_Hant_HK)" "zh_Hant_HK"
    case "$ETA_LOCALE" in
      en|zh_Hant_HK) break ;;
      *) echo "  locale must be en or zh_Hant_HK" ;;
    esac
  done
  while true; do
    ask STORAGE_DIR "Storage directory" "/var/lib/paper-eta"
    [[ "$STORAGE_DIR" =~ ^/[A-Za-z0-9._/-]*$ ]] && break
    echo "  storage directory must be an absolute path without spaces"
  done

  # Only user answers are written; the daemon generates [security] session_secret
  # and writes it back on first start (src/config.rs first-run path).
  cat > "$CONFIG_FILE" <<EOF
# paper-eta configuration — see docs/user/configure.md.
# [security] session_secret is generated and written back by the daemon on first start.
profile = "service"

[paths]
storage_dir = "${STORAGE_DIR}"
log_dir = "${STORAGE_DIR}/logs"
screen_dump_dir = "${STORAGE_DIR}/screen_dumps"

[web]
bind_address = "${BIND}"
port = ${PORT}

[panel]
id = "${PANEL}"
rotation = ${ROTATION}
dry_run = false

[locale]
ui_locale = "${UI_LOCALE}"
eta_locale = "${ETA_LOCALE}"

[log]
level = "info"
rotation = "daily"
EOF
  chmod 0600 "$CONFIG_FILE"
  echo "Wrote ${CONFIG_FILE}"
fi

if [[ -z "$STORAGE_DIR" ]]; then
  STORAGE_DIR="$(sed -n 's/^storage_dir *= *"\(.*\)"/\1/p' "$CONFIG_FILE" | head -n1)"
  STORAGE_DIR="${STORAGE_DIR:-/var/lib/paper-eta}"
fi
install -d -o root -g root -m 0755 "$STORAGE_DIR"

if [[ -z "$BIND" ]]; then
  BIND="$(sed -n 's/^bind_address *= *"\(.*\)"/\1/p' "$CONFIG_FILE" | head -n1)"
  BIND="${BIND:-0.0.0.0}"
fi
if [[ -z "$PORT" ]]; then
  PORT="$(sed -n 's/^port *= *\([0-9][0-9]*\).*/\1/p' "$CONFIG_FILE" | head -n1)"
  PORT="${PORT:-8192}"
fi

# Keep in sync with deploy/paper-eta.service (canonical repo copy).
cat > "$UNIT_FILE" <<'UNIT'
[Unit]
Description=paper-eta — Hong Kong transit e-paper ETA display daemon
Documentation=https://github.com/markmybytes/rpi-paper-eta
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/opt/paper-eta/paper-eta service --config /etc/paper-eta/config.toml
Environment=PAPER_ETA_CONFIG=/etc/paper-eta/config.toml
Restart=on-failure
RestartSec=10
# The daemon sd_notifies WATCHDOG=1 after each tick + a WATCHDOG_USEC/2
# pinger (src/daemon.rs SystemdWatchdog); 5min covers the worst-case
# render+fetch tick with margin.
WatchdogSec=300

[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl enable --now paper-eta

CONFIG_SHA="$(sha256sum "$CONFIG_FILE" | awk '{print $1}')"
echo
echo "paper-eta installed."
echo "  binary:        ${BIN_PATH} (${TARGET})"
echo "  config:        ${CONFIG_FILE}"
echo "  config sha256: ${CONFIG_SHA}"
echo "  web /healthz:  http://${BIND}:${PORT}/healthz"
echo "  logs:          journalctl -u paper-eta -f   (files under ${STORAGE_DIR}/logs)"
echo "  status:        systemctl status paper-eta"
