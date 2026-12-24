# /// script
# requires-python = ">=3.11"
# dependencies = [
#     "fonttools>=4.55",
# ]
# ///
"""Build the NotoSansTC subset fonts for the Paper ETA display.

Reproduce: uv run scripts/fonts/build_fonts.py

Outputs:
  fonts/NotoSansTC-Regular.subset.ttf
  fonts/NotoSansTC-Bold.subset.ttf
  fonts/glyph-corpus.txt

The upstream variable font (~11.4 MB) is downloaded to a temp cache and never
committed. Only the static regular/bold subsets and the glyph corpus are.
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
import urllib.request
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

REPO_ROOT = Path(__file__).resolve().parents[2]
FONTS_DIR = REPO_ROOT / "fonts"

SOURCE_URL = "https://github.com/google/fonts/raw/main/ofl/notosanstc/NotoSansTC%5Bwght%5D.ttf"
SOURCE_SHA256 = "864727d210d54f2537bbe23b3a839436c3992af72de9322af5270897246bd44f"
SOURCE_CACHE_DIR = Path(tempfile.gettempdir()) / "paper-eta-font-cache"
SOURCE_CACHE_FILE = SOURCE_CACHE_DIR / "NotoSansTC-variable.ttf"

KMB_STOPS_URL = "https://data.etabus.gov.hk/v1/transport/kmb/stop/"
# The Citybus API has no bulk CTB stop-list endpoint (only per-stop details),
# so no CTB stop names are harvested. See fonts/README.md coverage note.

STATUS_CHARS = (
    "班次即將到站預定班次尾班車已過暫無班次系統錯誤特別班次分鐘分鐘前到站"
    "即將號碼往方向及斜體逗號路綫線路未有資料"
)

# Ranges covering the UI strings and transit text rendered on the panel.
CJK_RANGES = (
    (0x3000, 0x303F),  # CJK symbols and punctuation
    (0x3400, 0x4DBF),  # CJK extension A
    (0x4E00, 0x9FFF),  # CJK unified ideographs
    (0xF900, 0xFAFF),  # CJK compatibility ideographs
    (0xFF00, 0xFFEF),  # Halfwidth/fullwidth forms
    (0x20000, 0x2FA1F),  # CJK extensions B-F / compatibility supplement
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def ensure_source_font() -> Path:
    if SOURCE_CACHE_FILE.exists() and sha256_file(SOURCE_CACHE_FILE) == SOURCE_SHA256:
        return SOURCE_CACHE_FILE
    SOURCE_CACHE_DIR.mkdir(parents=True, exist_ok=True)
    print(f"Downloading {SOURCE_URL} -> {SOURCE_CACHE_FILE}")
    req = urllib.request.Request(SOURCE_URL, headers={"User-Agent": "paper-eta-font-build"})
    with urllib.request.urlopen(req, timeout=180) as resp, open(SOURCE_CACHE_FILE, "wb") as out:
        while chunk := resp.read(1024 * 1024):
            out.write(chunk)
    got = sha256_file(SOURCE_CACHE_FILE)
    if got != SOURCE_SHA256:
        raise SystemExit(f"source font sha256 mismatch: {got} != {SOURCE_SHA256}")
    return SOURCE_CACHE_FILE


def in_cjk_ranges(ch: str) -> bool:
    cp = ord(ch)
    return any(lo <= cp <= hi for lo, hi in CJK_RANGES)


def scan_repo_text() -> set[int]:
    chars: set[int] = set()
    for sub in ("translations", "templates"):
        root = REPO_ROOT / "paper_eta" / sub
        if not root.exists():
            continue
        for path in sorted(root.rglob("*")):
            if not path.is_file():
                continue
            try:
                text = path.read_bytes().decode("utf-8")
            except (UnicodeDecodeError, OSError):
                continue  # skip binary .mo etc.
            for ch in text:
                if in_cjk_ranges(ch) or (ord(ch) > 0x7F and ch.isprintable()):
                    chars.add(ord(ch))
    return chars


def fetch_kmb_stop_names() -> list[str]:
    req = urllib.request.Request(KMB_STOPS_URL, headers={"User-Agent": "paper-eta-font-build"})
    with urllib.request.urlopen(req, timeout=60) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    names = []
    for stop in data.get("data", []):
        name = stop.get("name_tc") or ""
        if name:
            names.append(name)
    if not names:
        raise RuntimeError("KMB stop list returned no name_tc values")
    return names


def build_corpus() -> tuple[set[int], list[str]]:
    codepoints: set[int] = set(range(0x20, 0x7F))  # ASCII printable
    codepoints.update(range(0x3000, 0x3040))  # CJK punctuation
    codepoints.update(range(0xFF01, 0xFF60))  # Fullwidth forms (specified range)
    codepoints.update(ord(c) for c in STATUS_CHARS)
    codepoints.update(scan_repo_text())

    try:
        stop_names = fetch_kmb_stop_names()
    except Exception as exc:  # keep shipping the translation-derived subset
        print(f"BLOCKER: live KMB stop-name fetch failed ({exc}); "
              "building translation-derived subset without live stop names", file=sys.stderr)
        stop_names = []

    for name in stop_names:
        for ch in name:
            if ch.isprintable() and not ch.isspace():
                codepoints.add(ord(ch))

    return codepoints, stop_names


def subset_weight(source: Path, weight: int, out_path: Path, codepoints: set[int]) -> None:
    font = TTFont(source)
    font = instantiateVariableFont(font, {"wght": weight}, inplace=True, updateFontNames=True)

    options = subset.Options()
    options.hinting = False  # drop hinting to save bytes
    # keep fontTools' default layout-feature set (no need for --layout-features='*')
    subsetter = subset.Subsetter(options=options)
    subsetter.populate(unicodes=sorted(codepoints))
    subsetter.subset(font)
    font.save(out_path)
    font.close()


def cmap_codepoints(path: Path) -> set[int]:
    with TTFont(path) as font:
        return set(font.getBestCmap().keys())


def self_check(reg: Path, bold: Path, stop_names: list[str]) -> bool:
    safe_names = {n for n in stop_names if n.strip()}
    if not safe_names:
        print("SELF-CHECK SKIPPED: no live stop names harvested")
        return True
    picked = sorted(safe_names, key=lambda n: (-len(n), n))[:20]
    reg_cmap = cmap_codepoints(reg)
    bold_cmap = cmap_codepoints(bold)
    ok = True
    for name in picked:
        missing_reg = [c for c in name if ord(c) not in reg_cmap]
        missing_bold = [c for c in name if ord(c) not in bold_cmap]
        status = "PASS" if not missing_reg and not missing_bold else "FAIL"
        if status == "FAIL":
            ok = False
            detail = f" missing_reg={''.join(missing_reg)!r} missing_bold={''.join(missing_bold)!r}"
        else:
            detail = ""
        print(f"{status} {name}{detail}")
    return ok


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    FONTS_DIR.mkdir(parents=True, exist_ok=True)
    source = ensure_source_font()
    codepoints, stop_names = build_corpus()
    print(f"corpus codepoints: {len(codepoints)}")
    print(f"KMB stop names harvested: {len(stop_names)}")

    reg = FONTS_DIR / "NotoSansTC-Regular.subset.ttf"
    bold = FONTS_DIR / "NotoSansTC-Bold.subset.ttf"
    subset_weight(source, 400, reg, codepoints)
    subset_weight(source, 700, bold, codepoints)

    corpus_file = FONTS_DIR / "glyph-corpus.txt"
    corpus_file.write_text(
        "\n".join(f"{cp:04X}" for cp in sorted(codepoints)) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    reg_size = reg.stat().st_size
    bold_size = bold.stat().st_size
    total = reg_size + bold_size
    print(f"{reg.name}: {reg_size} bytes")
    print(f"{bold.name}: {bold_size} bytes")
    print(f"total: {total} bytes ({total / (1024 * 1024):.2f} MiB)")

    passed = self_check(reg, bold, stop_names)
    if not passed:
        print("SELF-CHECK FAILED", file=sys.stderr)
        return 1
    if total > 3 * 1024 * 1024:
        print(f"BUDGET EXCEEDED (3 MB): {total} bytes", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
