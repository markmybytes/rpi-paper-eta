# Fonts — NotoSansTC subset

Static Regular (wght=400) + Bold (wght=700) subsets of Noto Sans TC for the
Paper ETA display. The upstream variable font is ~11.4 MB; the embedded
subsets are **824,540 bytes (0.79 MiB) total**, inside the ≤3 MB budget.

## Pinned source

- URL: <https://github.com/google/fonts/raw/main/ofl/notosanstc/NotoSansTC%5Bwght%5D.ttf>
- SHA-256: `864727d210d54f2537bbe23b3a839436c3992af72de9322af5270897246bd44f`
- The variable font is downloaded to a temp cache
  (`%TEMP%/paper-eta-font-cache/NotoSansTC-variable.ttf`) and is **not** committed.
  The build script verifies the hash before instancing.

## Reproduce

```sh
uv run scripts/fonts/build_fonts.py
```

The script declares its dependency (`fonttools`) via PEP-723 inline metadata,
so no pre-install is needed. It also re-fetches the live KMB stop list (see
coverage below); if that fetch fails it prints a `BLOCKER` warning and still
builds the translation-derived subset.

## Outputs

| File | Bytes |
|---|---:|
| `NotoSansTC-Regular.subset.ttf` | 411,988 |
| `NotoSansTC-Bold.subset.ttf` | 412,552 |
| **Total** | **824,540** |

`glyph-corpus.txt` is the reproducible record of the covered codepoints
(one uppercase hex codepoint per line, 1,459 codepoints).

Build: static instances via `fontTools.varLib.instancer`, subset with
`fontTools.subset` to exactly the corpus, hinting dropped, default layout
features kept. `.notdef` missing glyph = tofu (fallback rule implemented in
the renderer).

## Corpus / coverage statement

- All ASCII printable (U+0020–U+007E).
- CJK punctuation U+3000–U+303F and fullwidth forms U+FF01–U+FF5F.
- Every CJK/fullwidth (and other printable non-ASCII) character appearing in
  the UI locale catalogs (`src/web/assets/locales/`) and the render templates
  (`src/render/templates/`).
- Route-suffix/status glyphs: A–Z, 0–9, plus chars from the transit status
  strings (`班次`, `即將到站`, `預定班次`, `尾班車已過`, `暫無班次`,
  `系統錯誤`, `特別班次`, `分鐘`, `分鐘前`, `到站`, `即將`, `號碼`, `往`,
  `方向`, `及`, `斜體`, `逗號`, `路`, `綫`, `線`, `未有資料`).
- **Live stop names harvested:** KMB Stop Data API
  `https://data.etabus.gov.hk/v1/transport/kmb/stop/` — all 6,767 `name_tc`
  values; every printable character from them is included (tofu-fallback
  guarantee for real stop names).
- **CTB:** not harvested — the CTB open-data API exposes no bulk stop-list
  endpoint (only per-stop details `.../citybus/stop/{id}` and route-stop lists
  per route). No CTB stop names are fetched.

Self-check: the script picks the 20 longest unique harvested stop names and
verifies every character is present in both subset fonts' cmaps; all 20 PASS.
