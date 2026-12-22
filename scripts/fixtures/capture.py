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
    # --- Reference caches for the model builder (destination / stop names) ---
    (
        "kmb",
        "route_list_1",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/route/",
        None,
        "KMB route list; trimmed to route '1' entries (one O + one I) from the live response.",
    ),
    (
        "kmb",
        "route_stop_1_outbound_1",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/route-stop/1/outbound/1",
        None,
        "KMB route 1 outbound service_type 1 stop sequence (stop ids per seq).",
    ),
    (
        "kmb",
        "route_stop_1_inbound_1",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/route-stop/1/inbound/1",
        None,
        "KMB route 1 inbound service_type 1 stop sequence (stop ids per seq).",
    ),
    (
        "kmb",
        "stop_18492910339410B1",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/stop/18492910339410B1",
        None,
        "KMB stop detail: route 1 outbound seq 1 stop id.",
    ),
    (
        "kmb",
        "stop_9ED7E93749ABAE67",
        "GET",
        "https://data.etabus.gov.hk/v1/transport/kmb/stop/9ED7E93749ABAE67",
        None,
        "KMB stop detail: route 1 outbound seq 2 stop id.",
    ),
    (
        "ctb",
        "route_stop_1_outbound",
        "GET",
        "https://rt.data.gov.hk/v2/transport/citybus/route-stop/ctb/1/outbound",
        None,
        "CTB route 1 outbound stop list (stop ids per seq).",
    ),
    (
        "ctb",
        "route_stop_1_inbound",
        "GET",
        "https://rt.data.gov.hk/v2/transport/citybus/route-stop/ctb/1/inbound",
        None,
        "CTB route 1 inbound stop list (stop ids per seq).",
    ),
    (
        "ctb",
        "stop_002403",
        "GET",
        "https://rt.data.gov.hk/v2/transport/citybus/stop/002403",
        None,
        "CTB stop detail: route 1 outbound terminus.",
    ),
    (
        "ctb",
        "stop_001027",
        "GET",
        "https://rt.data.gov.hk/v2/transport/citybus/stop/001027",
        None,
        "CTB stop detail: route 1 inbound terminus (also the ETA fixture stop).",
    ),
    (
        "nlb",
        "route_stops_route_1",
        "GET",
        "https://rt.data.gov.hk/v2/transport/nlb/stop.php?action=list&routeId=1",
        None,
        "NLB routeId 1 stop list (stopId + bilingual stop names).",
    ),
    (
        "gmb",
        "route_stop_2006408_seq_1",
        "GET",
        "https://data.etagmb.gov.hk/route-stop/2006408/1",
        None,
        "GMB route_id 2006408 route_seq 1 stop list with bilingual names.",
    ),
    (
        "gmb",
        "route_stop_2006408_seq_2",
        "GET",
        "https://data.etagmb.gov.hk/route-stop/2006408/2",
        None,
        "GMB route_id 2006408 route_seq 2 stop list with bilingual names.",
    ),
    (
        "mtr_heavy",
        "lines_and_stations",
        "GET",
        "https://opendata.mtr.com.hk/data/mtr_lines_and_stations.csv",
        None,
        "MTR heavy rail lines and stations CSV (raw CSV body; not JSON).",
    ),
    (
        "mtr_lrt",
        "light_rail_routes_and_stops",
        "GET",
        "https://opendata.mtr.com.hk/data/light_rail_routes_and_stops.csv",
        None,
        "MTR Light Rail routes and stops CSV (raw CSV body; not JSON).",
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


def trim_kmb_route_list(provider: str, name: str, parsed):
    """Keep only route '1' entries so the fixture stays a small snippet."""
    if provider == "kmb" and name == "route_list_1" and isinstance(parsed, dict):
        data = parsed.get("data")
        if isinstance(data, list):
            parsed = dict(parsed)
            parsed["data"] = [row for row in data if row.get("route") == "1"]
    return parsed


def main() -> int:
    captured_at = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    selected = set(sys.argv[1:])
    failures = 0
    for provider, name, method, url, body, note in CAPTURES:
        if selected and f"{provider}/{name}" not in selected:
            continue
        out_dir = ROOT / provider
        out_dir.mkdir(parents=True, exist_ok=True)
        try:
            status, text = fetch(method, url, body)
        except Exception as e:  # network failure: record it, never fake data
            failures += 1
            status, text = 0, json.dumps({"capture_error": str(e)})
        try:
            parsed = json.loads(text)
            parsed = trim_kmb_route_list(provider, name, parsed)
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
