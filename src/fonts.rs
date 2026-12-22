//! Embedded fonts (plan T0.4, spec §6): `NotoSansTC` static instances,
//! subset via `scripts/fonts/build_fonts.py` (fonttools). Embedded with
//! `include_bytes!` so they live in rodata (mmap) — never loaded from disk.
//!
//! Coverage is guaranteed by the pipeline's self-check (20/20 longest live
//! KMB stop names, zero tofu) against `fonts/glyph-corpus.txt`. The
//! renderer's missing-glyph fallback rule is M2 work; this module is only
//! the bytes.

/// Regular (wght 400) subset, 411,988 bytes.
#[must_use]
pub fn regular() -> &'static [u8] {
    include_bytes!("../fonts/NotoSansTC-Regular.subset.ttf").as_slice()
}

/// Bold (wght 700) subset, 412,552 bytes.
#[must_use]
pub fn bold() -> &'static [u8] {
    include_bytes!("../fonts/NotoSansTC-Bold.subset.ttf").as_slice()
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_fonts_are_real_ttf_bytes() {
        // 0x00010000 = TTF sfnt version; guards against embedding an
        // empty or HTML-error file by accident.
        for font in [super::regular(), super::bold()] {
            assert!(
                font.len() > 100_000,
                "subset suspiciously small: {}",
                font.len()
            );
            assert_eq!(
                &font[..4],
                &[0x00, 0x01, 0x00, 0x00],
                "not a TTF sfnt header"
            );
        }
    }
}
