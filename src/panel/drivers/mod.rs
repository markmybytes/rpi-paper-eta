//! Driver registry (T3.1): the 5 seed drivers ported from v1's `epd_lib`
//! (command sequences + waveform/LUT tables as data where possible,
//! `RefreshStrategy` code hooks for epd1in02 and epd3in7 per the T0.2
//! spike report in `contracts/panel.rs`). DRIVERS LANE owns this tree.
//!
//! Porting sources (v1): `paper_eta/src/libs/epdcon/waveshare/epd_lib/`
//! files `epd1in02.py`, `epd1in54.py`, `epd1in54_V2.py`, `epd3in7.py`,
//! `epd4in2b_V2.py` — command-for-command parity with the Python.

pub mod epd1in02;
pub mod epd1in54;
pub mod epd1in54_v2;
pub mod epd3in7;
pub mod epd4in2b_v2;
pub mod hal;

pub use hal::{BusyLevel, BusyPolicy, Hal, HalEvent, NoopHal};

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::{PanelDescriptor, find_panel};
use crate::panel::{PanelError, PanelProbe};

/// Seed descriptor lookup. The registry is compiled in and pinned by
/// `contracts::panel` tests, so a miss here is an unreachable invariant.
pub(crate) fn descriptor(id: &str) -> &'static PanelDescriptor {
    match find_panel(id) {
        Some(desc) => desc,
        None => panic!("compiled-in panel descriptor missing: {id}"),
    }
}

/// Probe result built from the compiled-in descriptor.
pub(crate) fn probe_of(desc: &PanelDescriptor) -> PanelProbe {
    PanelProbe {
        id: desc.id.clone(),
        width: desc.width,
        height: desc.height,
        channels: desc.channels.clone(),
    }
}

pub(crate) fn low_byte(value: u16) -> u8 {
    value.to_le_bytes()[0]
}

pub(crate) fn high_byte(value: u16) -> u8 {
    value.to_le_bytes()[1]
}

/// Validate frame geometry and channel set BEFORE any Hal write (spec §5:
/// never half-write panel RAM on a mismatch).
pub(crate) fn validate_frame(
    frame: &RenderFrame,
    desc: &PanelDescriptor,
) -> Result<(), PanelError> {
    if frame.width() != desc.width || frame.height() != desc.height {
        return Err(PanelError::GeometryMismatch {
            panel: desc.id.clone(),
            w: frame.width(),
            h: frame.height(),
        });
    }
    let channels = frame.channels();
    for ch in &channels {
        if !desc.channels.contains(ch) {
            return Err(PanelError::ChannelMissing(*ch));
        }
    }
    for ch in &desc.channels {
        if !channels.contains(ch) {
            return Err(PanelError::ChannelMissing(*ch));
        }
    }
    Ok(())
}

/// v1 `getbuffer` polarity for the seed panels: the driver wire buffer is
/// initialized to `0xFF` (paper) and ink clears bit `0x80 >> (x % 8)`;
/// `RenderFrame` instead stores `1 = ink` MSB-first. Every seed width is a
/// multiple of 8, so the v1 `(x + y * width) / 8` byte index equals
/// `y * stride + x / 8` and the conversion is a bytewise NOT.
pub(crate) fn wire_image(frame: &RenderFrame, channel: Channel) -> Result<Vec<u8>, PanelError> {
    let bits = frame
        .packed(channel)
        .map_err(|_| PanelError::ChannelMissing(channel))?;
    Ok(bits.iter().map(|b| !b).collect())
}
