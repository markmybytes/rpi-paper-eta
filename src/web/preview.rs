//! Per-tick preview (spec §10): the display actor's retained frame — the
//! exact bytes the panel last wrote — rasterized to a PNG for the web.
//! Black plane → black ink, red plane → red ink, otherwise paper white
//! (matching how the physical panel composites its channels, M2 gate note).

use std::sync::Arc;

use crate::contracts::frame::{Channel, RenderFrame};

/// Encode a retained frame as 8-bit RGB PNG bytes.
///
/// # Errors
/// [`WebError::Png`] when the png encoder fails (cannot happen for valid
/// frame geometry, but the encoder returns `Result`).
pub fn frame_to_png(frame: &Arc<RenderFrame>) -> Result<Vec<u8>, super::WebError> {
    let (width, height) = (u32::from(frame.width()), u32::from(frame.height()));
    let channels = frame.channels();
    let has_red = channels.contains(&Channel::Red);

    let pixel_count = usize::from(frame.width()) * usize::from(frame.height());
    let mut raw = Vec::with_capacity(pixel_count * 3);
    for y in 0..frame.height() {
        for x in 0..frame.width() {
            let ink = |c: Channel| frame.get(c, x, y).unwrap_or(false);
            let (r, g, b) = if has_red && ink(Channel::Red) {
                (0xC2, 0x2A, 0x1E) // the web's ink red, same family as the panel's red channel
            } else if ink(Channel::Black) {
                (0x1C, 0x1A, 0x15) // web ink black
            } else {
                (0xFB, 0xFA, 0xF6) // web paper
            };
            raw.extend_from_slice(&[r, g, b]);
        }
    }

    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    {
        let mut writer = encoder
            .write_header()
            .map_err(|e| super::WebError::Png(e.to_string()))?;
        writer
            .write_image_data(&raw)
            .map_err(|e| super::WebError::Png(e.to_string()))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_to_png_emits_png_signature_and_size() {
        let mut frame = RenderFrame::new(4, 3, &[Channel::Black, Channel::Red]).unwrap();
        frame.set(Channel::Black, 0, 0, true).unwrap();
        frame.set(Channel::Red, 3, 2, true).unwrap();
        let bytes = frame_to_png(&Arc::new(frame)).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert!(bytes.len() > 60);
    }
}
