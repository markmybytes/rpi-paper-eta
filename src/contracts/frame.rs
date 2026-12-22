//! `RenderFrame` — per-channel 1-bit image planes, panel-native orientation.
//!
//! Frozen contract (plan T0.2, spec §4). Ownership: the display runtime holds
//! `Arc<RenderFrame>` as the retained last frame; web previews and screen
//! dumps read from the retained frame, never move it. Rotation is applied by
//! the render engine *before* a frame is built, so frames are always
//! panel-native; partial-refresh RAM windows use panel-native coordinates.
//!
//! # Bit layout (MSB-first, row-stride rule)
//!
//! | field       | rule                                            |
//! |-------------|-------------------------------------------------|
//! | bit order   | MSB-first: pixel x=0 is bit 7 of byte 0        |
//! | row stride  | `stride = (width + 7) / 8` bytes per row        |
//! | pad bits    | past `width`, always 0 and ignored on read      |
//! | plane size  | `stride * height` bytes exactly                 |
//! | channels    | stored in [`Channel`] order (black first)       |
//!
//! Invalid states are unrepresentable: a frame built through this API always
//! has consistent geometry; `from_packed` rejects wrong-length planes and
//! zero dimensions.

use std::fmt;

/// Display channel. Order matters: planes are stored black-first, matching
/// Waveshare dual-buffer polarity (black plane then red plane).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Channel {
    Black,
    Red,
}

impl Channel {
    /// All channels a frame may carry, in storage order.
    pub const ALL: &'static [Channel] = &[Channel::Black, Channel::Red];

    /// Waveshare-style polarity: which buffer value means "ink".
    /// 1-bit planes use 1 = ink (set), 0 = paper.
    #[must_use]
    pub fn ink_value(self) -> u8 {
        1
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Channel::Black => "black",
            Channel::Red => "red",
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FrameError {
    #[error("frame dimensions must be nonzero (got {w}x{h})")]
    ZeroDimension { w: u16, h: u16 },
    #[error("plane for channel {channel} has {got} bytes, expected {expected}")]
    BadPlaneLength {
        channel: Channel,
        expected: usize,
        got: usize,
    },
    #[error("channel {channel} listed twice")]
    DuplicateChannel { channel: Channel },
    #[error("frame has no channel {0}")]
    MissingChannel(Channel),
    #[error("pixel ({x},{y}) outside {w}x{h} frame")]
    OutOfBounds { x: u16, y: u16, w: u16, h: u16 },
}

/// Row stride in bytes for a plane of this width (MSB-first packing).
#[must_use]
pub fn stride_bytes(width: u16) -> usize {
    usize::from(width).div_ceil(8)
}

/// One 1-bit plane. `bits.len() == stride_bytes(width) * height` is enforced
/// by [`RenderFrame`]; `Plane` alone is dumb storage.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Plane {
    pub channel: Channel,
    pub bits: Vec<u8>,
}

/// A rendered frame ready for the panel driver: one plane per channel,
/// panel-native orientation, MSB-first packed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RenderFrame {
    width: u16,
    height: u16,
    planes: Vec<Plane>, // in Channel order; never empty, never duplicated
}

impl RenderFrame {
    /// Blank frame (all paper) for the given channels.
    ///
    /// # Errors
    /// [`FrameError::ZeroDimension`] or [`FrameError::DuplicateChannel`].
    pub fn new(width: u16, height: u16, channels: &[Channel]) -> Result<Self, FrameError> {
        Self::validate_geometry(width, height)?;
        let mut seen: Vec<Channel> = Vec::new();
        for &c in channels {
            if seen.contains(&c) {
                return Err(FrameError::DuplicateChannel { channel: c });
            }
            seen.push(c);
        }
        let len = stride_bytes(width) * usize::from(height);
        let planes = seen
            .into_iter()
            .map(|channel| Plane {
                channel,
                bits: vec![0; len],
            })
            .collect();
        Ok(Self {
            width,
            height,
            planes,
        })
    }

    /// Build from pre-packed planes. Validates length, duplicates, geometry.
    ///
    /// # Errors
    /// Any [`FrameError`] — this is the parse boundary for frames coming
    /// from storage or the emulator.
    pub fn from_packed(width: u16, height: u16, planes: Vec<Plane>) -> Result<Self, FrameError> {
        Self::validate_geometry(width, height)?;
        let expected = stride_bytes(width) * usize::from(height);
        let mut out: Vec<Plane> = Vec::with_capacity(planes.len());
        for plane in planes {
            if out.iter().any(|p| p.channel == plane.channel) {
                return Err(FrameError::DuplicateChannel {
                    channel: plane.channel,
                });
            }
            if plane.bits.len() != expected {
                return Err(FrameError::BadPlaneLength {
                    channel: plane.channel,
                    expected,
                    got: plane.bits.len(),
                });
            }
            out.push(plane);
        }
        Ok(Self {
            width,
            height,
            planes: out,
        })
    }

    #[must_use]
    pub fn width(&self) -> u16 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u16 {
        self.height
    }

    /// Channels in storage order (black first).
    #[must_use]
    pub fn channels(&self) -> Vec<Channel> {
        self.planes.iter().map(|p| p.channel).collect()
    }

    /// Packed bits for a channel.
    ///
    /// # Errors
    /// [`FrameError::MissingChannel`] if the frame was not built with it.
    pub fn packed(&self, channel: Channel) -> Result<&[u8], FrameError> {
        self.plane(channel).map(|p| p.bits.as_slice())
    }

    /// Read one pixel: `true` = ink.
    ///
    /// # Errors
    /// [`FrameError::MissingChannel`] / [`FrameError::OutOfBounds`].
    pub fn get(&self, channel: Channel, x: u16, y: u16) -> Result<bool, FrameError> {
        let plane = self.plane(channel)?;
        self.check_bounds(x, y)?;
        let stride = stride_bytes(self.width);
        let byte = plane.bits[usize::from(y) * stride + usize::from(x) / 8];
        Ok(byte & mask_for(x) != 0)
    }

    /// Set one pixel: `true` = ink.
    ///
    /// # Errors
    /// [`FrameError::MissingChannel`] / [`FrameError::OutOfBounds`].
    pub fn set(&mut self, channel: Channel, x: u16, y: u16, ink: bool) -> Result<(), FrameError> {
        let w = self.width;
        self.check_bounds(x, y)?;
        let stride = stride_bytes(w);
        let idx = usize::from(y) * stride + usize::from(x) / 8;
        let plane = self.plane_mut(channel)?;
        if ink {
            plane.bits[idx] |= mask_for(x);
        } else {
            plane.bits[idx] &= !mask_for(x);
        }
        Ok(())
    }

    /// Byte-level hash input for crash-loop dedupe / screen-dump naming.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        // FNV-1a over geometry + all planes: stable, dependency-free.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x1000_0000_01b3);
            }
        };
        feed(&self.width.to_le_bytes());
        feed(&self.height.to_le_bytes());
        for plane in &self.planes {
            feed(&[plane.channel as u8]);
            feed(&plane.bits);
        }
        hash
    }

    fn validate_geometry(width: u16, height: u16) -> Result<(), FrameError> {
        if width == 0 || height == 0 {
            return Err(FrameError::ZeroDimension {
                w: width,
                h: height,
            });
        }
        Ok(())
    }

    fn check_bounds(&self, x: u16, y: u16) -> Result<(), FrameError> {
        if x >= self.width || y >= self.height {
            return Err(FrameError::OutOfBounds {
                x,
                y,
                w: self.width,
                h: self.height,
            });
        }
        Ok(())
    }

    fn plane(&self, channel: Channel) -> Result<&Plane, FrameError> {
        self.planes
            .iter()
            .find(|p| p.channel == channel)
            .ok_or(FrameError::MissingChannel(channel))
    }

    fn plane_mut(&mut self, channel: Channel) -> Result<&mut Plane, FrameError> {
        self.planes
            .iter_mut()
            .find(|p| p.channel == channel)
            .ok_or(FrameError::MissingChannel(channel))
    }
}

/// Bit mask for pixel `x` within its byte — MSB-first: x=0 -> `0b1000_0000`.
fn mask_for(x: u16) -> u8 {
    0x80u8.rotate_right(u32::from(x) % 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msb_first_layout_matches_doc_table() {
        let mut f = RenderFrame::new(1, 1, &[Channel::Black]).unwrap();
        f.set(Channel::Black, 0, 0, true).unwrap();
        // x=0 is bit 7 of byte 0 — the doc table, executable.
        assert_eq!(f.packed(Channel::Black).unwrap(), &[0x80]);
    }

    #[test]
    fn row_stride_covers_odd_widths() {
        // width 5 -> stride 1 byte; width 9 -> stride 2 bytes.
        assert_eq!(stride_bytes(5), 1);
        assert_eq!(stride_bytes(9), 2);
        let mut f = RenderFrame::new(5, 2, &[Channel::Black]).unwrap();
        f.set(Channel::Black, 4, 1, true).unwrap(); // last real pixel of row 1
        // stride 1 byte/row: row1 byte = bit4 = 0x08, pad bits stay 0
        assert_eq!(f.packed(Channel::Black).unwrap(), &[0x00, 0x08]);
        // and the pad bits past width read as paper even if set upstream:
        assert!(!f.get(Channel::Black, 0, 0).unwrap());
    }

    #[test]
    fn invalid_states_rejected() {
        assert!(matches!(
            RenderFrame::new(0, 10, &[Channel::Black]),
            Err(FrameError::ZeroDimension { .. })
        ));
        assert!(matches!(
            RenderFrame::new(10, 0, &[Channel::Black]),
            Err(FrameError::ZeroDimension { .. })
        ));
        assert!(matches!(
            RenderFrame::new(10, 10, &[Channel::Black, Channel::Black]),
            Err(FrameError::DuplicateChannel { .. })
        ));
        // from_packed: wrong plane length is a parse error, not a panic.
        let bad = vec![Plane {
            channel: Channel::Black,
            bits: vec![0; 3],
        }];
        assert!(matches!(
            RenderFrame::from_packed(16, 2, bad),
            Err(FrameError::BadPlaneLength { expected: 4, .. })
        ));
    }

    #[test]
    fn serde_roundtrip_is_golden() {
        let mut f = RenderFrame::new(12, 34, &[Channel::Black, Channel::Red]).unwrap();
        f.set(Channel::Black, 3, 5, true).unwrap();
        f.set(Channel::Red, 11, 33, true).unwrap();
        let json = serde_json::to_string(&f).unwrap();
        let back: RenderFrame = serde_json::from_str(&json).unwrap();
        assert_eq!(f, back);
    }

    #[test]
    fn content_hash_discriminates_frames() {
        let blank = RenderFrame::new(10, 10, &[Channel::Black]).unwrap();
        let mut inked = RenderFrame::new(10, 10, &[Channel::Black]).unwrap();
        inked.set(Channel::Black, 0, 0, true).unwrap();
        assert_ne!(blank.content_hash(), inked.content_hash());
        assert_eq!(blank.content_hash(), blank.content_hash()); // stable
    }
}

#[cfg(test)]
use proptest::prelude::*;
#[cfg(test)]
proptest::proptest! {
    #[test]
    fn pack_unpack_roundtrip_arbitrary_geometry(w in 1u16..=400, h in 1u16..=300,
        points in proptest::collection::vec((0u16..400, 0u16..300), 0..64)) {
        let (w, h) = (w, h);
        let mut f = RenderFrame::new(w, h, &[Channel::Black, Channel::Red]).unwrap();
        for &(x, y) in &points {
            if x < w && y < h {
                f.set(Channel::Black, x, y, true).unwrap();
                f.set(Channel::Red, x, y, x % 2 == 0).unwrap();
            }
        }
        // round-trip through packed bytes and serde
        let packed: Vec<Plane> = f.channels().into_iter()
            .map(|c| Plane { channel: c, bits: f.packed(c).unwrap().to_vec() })
            .collect();
        let back = RenderFrame::from_packed(w, h, packed).unwrap();
        prop_assert_eq!(&f, &back);
        let json = serde_json::to_string(&f).unwrap();
        prop_assert_eq!(&f, &serde_json::from_str::<RenderFrame>(&json).unwrap());
        // every set pixel survives
        for &(x, y) in &points {
            if x < w && y < h {
                prop_assert!(back.get(Channel::Black, x, y).unwrap());
                prop_assert_eq!(back.get(Channel::Red, x, y).unwrap(), x % 2 == 0);
            }
        }
    }
}
