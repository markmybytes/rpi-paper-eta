# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Capture one representative upstream payload per provider into
tests/fixtures/providers/<provider>/<name>.json with a sibling .meta.json.

Run from the repo root: `uv run scripts/fixtures/capture.py`.
Live capture is recorded verbatim (including HTTP error bodies for dead
endpoints); nothing is synthesized here.
"""

from __future__ import annotations

import json
import sys
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "providers"

# (provider, name, method, url, body, note)
CAPTURES = [
    (
        "kmb",
        "route_eta_1_1",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/route-eta/1/1",
        None,
        "KMB route 1 service_type 1, route-eta feed (all stops, both directions).",
    ),
    (
        "ctb",
        "eta_stop_001027_route_1",
        "GET",
        "https://rt.data.gov.hk/v1.1/transport/citybus-nwfb/eta/ctb/001027/1",
        None,
        "CTB stop 001027 route 1 (both directions present in one payload).",
    ),
    (
        "nlb",
        "eta_route_1_stop_1",
        "GET",
        "https://rt.data.gov.hk/v2/transport/nlb/stop.php?action=estimatedArrivals&routeId=1&stopId=1&language=en",
        None,
        "NLB routeId 1 stopId 1; single estimatedArrivals row with routeVariantName.",
    ),
    (
        "gmb",
        "eta_route_2006408_seq_1_stop_2",
        "GET",
        "https://data.etagmb.gov.hk/eta/route-stop/2006408/1/2",
        None,
        "GMB HKI route 1 (route_id 2006408) route_seq 1 stop_seq 2; mixed realtime + Scheduled remarks.",
    ),
    (
        "mtr_heavy",
        "schedule_TWL_TST",
        "GET",
        "https://rt.data.gov.hk/v1/transport/mtr/getSchedule.php?line=TWL&sta=TST&lang=en",
        None,
        "MTR heavy rail Tsuen Wan Line at Tsim Sha Tsui, both UP and DOWN.",
    ),
    (
        "mtr_lrt",
        "schedule_station_100",
        "GET",
        "https://rt.data.gov.hk/v1/transport/mtr/lrt/getSchedule?station_id=100",
        None,
        "MTR Light Rail station_id 100 (multiple platforms/routes).",
    ),
    (
        "mtr_bus",
        "schedule_K12",
        "POST",
        "https://rt.data.gov.hk/v1/transport/mtr/bus/getSchedule",
        {"language": "en", "routeName": "K12"},
        "MTR bus K12. Upstream is known-broken/test feed (footerRemarks says "
        "'System testing in progress', repeated busId, all isScheduled=1); "
        "captured live as-is, not faked.",
    ),
    (
        "mardep",
        "arrivals_terminal_2",
        "GET",
        "https://crossboundaryferryservices.mardep.gov.hk/api/sd/?arrdep=1&terminal=2",
        None,
        "MarDep cross-boundary ferry arrivals, terminal 2 (HK-Macao Ferry Terminal), arrdep=1 arrivals.",
    ),
]


def fetch(method: str, url: str, body: dict | None) -> tuple[int, str]:
    data = None
    headers = {"User-Agent": "paper-eta-fixture-capture/1.0"}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return resp.status, resp.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", errors="replace")


def main() -> int:
    captured_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    failures = 0
    for provider, name, method, url, body, note in CAPTURES:
        out_dir = ROOT / provider
        out_dir.mkdir(parents=True, exist_ok=True)
        try:
            status, text = fetch(method, url, body)
        except Exception as e:  # network failure: record it, never fake data
            failures += 1
            status, text = 0, json.dumps({"capture_error": str(e)})
        try:
            parsed = json.loads(text)
            payload_text = json.dumps(parsed, ensure_ascii=False, indent=2)
        except json.JSONDecodeError:
            payload_text = text
        (out_dir / f"{name}.json").write_text(payload_text + "\n", encoding="utf-8")
        meta = {
            "provider": provider,
            "name": name,
            "method": method,
            "upstream_url": url,
            "request_body": body,
            "http_status": status,
            "captured_at_utc": captured_at,
            "note": note,
        }
        (out_dir / f"{name}.meta.json").write_text(
            json.dumps(meta, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )
        print(f"{provider}/{name}: HTTP {status}, {len(text)} bytes")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
