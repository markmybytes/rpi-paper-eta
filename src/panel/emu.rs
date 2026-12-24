//! File-backed emulator backend (T3.1): same `PanelBackend` contract,
//! frames written as `.bin` plane files instead of SPI. CI never touches
//! hardware (spec §11). DRIVERS LANE owns this file.
//!
//! Each refresh increments a per-instance counter and writes:
//! - `<dir>/<n>-<channel>.bin` — the packed plane bytes exactly as stored in
//!   [`RenderFrame`] (`RenderFrame::from_packed` reads them back unchanged);
//! - `<dir>/<n>-meta.json` — per-refresh metadata;
//! - `<dir>/meta.json` — the latest refresh metadata (overwritten).
//!
//! A partial refresh writes the previous frame then the next frame under
//! consecutive counters, so both planes are inspectable.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::{PanelDescriptor, PartialCapability, find_panel};
use crate::panel::drivers::validate_frame;
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// Metadata written next to each emulated frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmuMeta {
    pub driver: String,
    pub refresh_index: u64,
    pub content_hash: u64,
    pub channels: Vec<Channel>,
    pub is_partial: bool,
}

/// File-backed [`PanelBackend`] for the emulator / host tests.
pub struct EmuBackend<D: AsRef<Path>> {
    dir: D,
    descriptor: &'static PanelDescriptor,
    next_index: u64,
}

impl<D: AsRef<Path>> EmuBackend<D> {
    /// Open an emulator directory for a compiled-in panel id.
    ///
    /// # Errors
    /// [`PanelError::Io`] when `panel_id` is not in the seed registry.
    pub fn new(dir: D, panel_id: &str) -> Result<Self, PanelError> {
        let descriptor = find_panel(panel_id)
            .ok_or_else(|| PanelError::Io(format!("unknown panel id '{panel_id}'")))?;
        Ok(Self {
            dir,
            descriptor,
            next_index: 0,
        })
    }

    /// Number of frames written so far (also the next `<n>` prefix).
    #[must_use]
    pub fn refresh_count(&self) -> u64 {
        self.next_index
    }

    fn write_frame(&mut self, frame: &RenderFrame, is_partial: bool) -> Result<(), PanelError> {
        let dir = self.dir.as_ref();
        fs::create_dir_all(dir).map_err(|e| PanelError::Io(e.to_string()))?;
        let index = self.next_index;
        self.next_index += 1;
        let channels = frame.channels();
        for channel in &channels {
            let bits = frame
                .packed(*channel)
                .map_err(|_| PanelError::ChannelMissing(*channel))?;
            let path = dir.join(format!("{index}-{channel}.bin"));
            fs::write(path, bits).map_err(|e| PanelError::Io(e.to_string()))?;
        }
        let meta = EmuMeta {
            driver: self.descriptor.id.0.clone(),
            refresh_index: index,
            content_hash: frame.content_hash(),
            channels,
            is_partial,
        };
        let json = serde_json::to_vec_pretty(&meta).map_err(|e| PanelError::Io(e.to_string()))?;
        fs::write(dir.join(format!("{index}-meta.json")), &json)
            .map_err(|e| PanelError::Io(e.to_string()))?;
        fs::write(dir.join("meta.json"), &json).map_err(|e| PanelError::Io(e.to_string()))?;
        Ok(())
    }
}

impl<D: AsRef<Path>> PanelBackend for EmuBackend<D> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        Ok(PanelProbe {
            id: self.descriptor.id.clone(),
            width: self.descriptor.width,
            height: self.descriptor.height,
            channels: self.descriptor.channels.clone(),
        })
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, self.descriptor)?;
        self.write_frame(frame, false)
    }

    fn partial_refresh(
        &mut self,
        previous: &RenderFrame,
        next: &RenderFrame,
    ) -> Result<(), PanelError> {
        if matches!(self.descriptor.partial, PartialCapability::None) {
            return Err(PanelError::NoPartial(self.descriptor.id.clone()));
        }
        validate_frame(previous, self.descriptor)?;
        validate_frame(next, self.descriptor)?;
        self.write_frame(previous, true)?;
        self.write_frame(next, true)
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        let blank = RenderFrame::new(
            self.descriptor.width,
            self.descriptor.height,
            &self.descriptor.channels,
        )
        .map_err(|e| PanelError::Io(e.to_string()))?;
        self.write_frame(&blank, false)
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        Ok(())
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::frame::Plane;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "paper-eta-emu-{tag}-{}-{nanos}",
                std::process::id()
            ));
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn frame_with(width: u16, height: u16, channels: &[Channel], x: u16, y: u16) -> RenderFrame {
        let mut frame = RenderFrame::new(width, height, channels).unwrap();
        frame.set(channels[0], x, y, true).unwrap();
        frame
    }

    fn read_back(path: &std::path::Path, width: u16, height: u16, channel: Channel) -> RenderFrame {
        let bits = fs::read(path).unwrap();
        RenderFrame::from_packed(width, height, vec![Plane { channel, bits }]).unwrap()
    }

    #[test]
    fn probe_reports_descriptor() {
        let dir = TempDir::new("probe");
        let mut emu = EmuBackend::new(&dir.0, "epd1in54_V2").unwrap();
        let probe = emu.probe().unwrap();
        assert_eq!(probe.id.0, "epd1in54_V2");
        assert_eq!(probe.width, 200);
        assert_eq!(probe.height, 200);
        assert_eq!(probe.channels, vec![Channel::Black]);
        assert!(!dir.0.exists());
    }

    #[test]
    fn full_and_partial_roundtrip_via_from_packed() {
        let dir = TempDir::new("roundtrip");
        let mut emu = EmuBackend::new(&dir.0, "epd1in54_V2").unwrap();
        let full = frame_with(200, 200, &[Channel::Black], 3, 4);
        emu.full_refresh(&full).unwrap();
        assert_eq!(emu.refresh_count(), 1);
        let read = read_back(&dir.0.join("0-black.bin"), 200, 200, Channel::Black);
        assert_eq!(read, full);

        let meta: EmuMeta =
            serde_json::from_slice(&fs::read(dir.0.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta.driver, "epd1in54_V2");
        assert_eq!(meta.content_hash, full.content_hash());
        assert_eq!(meta.channels, vec![Channel::Black]);
        assert!(!meta.is_partial);
        assert_eq!(meta.refresh_index, 0);

        let prev = full;
        let next = frame_with(200, 200, &[Channel::Black], 5, 6);
        emu.partial_refresh(&prev, &next).unwrap();
        assert_eq!(emu.refresh_count(), 3);
        let read_prev = read_back(&dir.0.join("1-black.bin"), 200, 200, Channel::Black);
        let read_next = read_back(&dir.0.join("2-black.bin"), 200, 200, Channel::Black);
        assert_eq!(read_prev, prev);
        assert_eq!(read_next, next);
        let prev_meta: EmuMeta =
            serde_json::from_slice(&fs::read(dir.0.join("1-meta.json")).unwrap()).unwrap();
        let next_meta: EmuMeta =
            serde_json::from_slice(&fs::read(dir.0.join("meta.json")).unwrap()).unwrap();
        assert!(prev_meta.is_partial);
        assert!(next_meta.is_partial);
        assert_eq!(next_meta.content_hash, next.content_hash());
        assert_eq!(next_meta.refresh_index, 2);
    }

    #[test]
    fn dual_channel_emu_writes_both_planes() {
        let dir = TempDir::new("dual");
        let mut emu = EmuBackend::new(&dir.0, "epd4in2b_V2").unwrap();
        let mut frame = RenderFrame::new(400, 300, &[Channel::Black, Channel::Red]).unwrap();
        frame.set(Channel::Black, 1, 0, true).unwrap();
        frame.set(Channel::Red, 2, 0, true).unwrap();
        emu.full_refresh(&frame).unwrap();
        let black = fs::read(dir.0.join("0-black.bin")).unwrap();
        let red = fs::read(dir.0.join("0-red.bin")).unwrap();
        assert_eq!(black, frame.packed(Channel::Black).unwrap());
        assert_eq!(red, frame.packed(Channel::Red).unwrap());
        let meta: EmuMeta =
            serde_json::from_slice(&fs::read(dir.0.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta.channels, vec![Channel::Black, Channel::Red]);
    }

    #[test]
    fn geometry_mismatch_errors_before_write() {
        let dir = TempDir::new("geom");
        let mut emu = EmuBackend::new(&dir.0, "epd1in54").unwrap();
        let bad = RenderFrame::new(199, 200, &[Channel::Black]).unwrap();
        let err = emu.full_refresh(&bad).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 199, h: 200, .. }
        ));
        assert!(!dir.0.exists());
        assert_eq!(emu.refresh_count(), 0);
    }

    #[test]
    fn non_partial_panel_rejects_partial() {
        let dir = TempDir::new("nopartial");
        let mut emu = EmuBackend::new(&dir.0, "epd1in54").unwrap();
        let frame = frame_with(200, 200, &[Channel::Black], 0, 0);
        let err = emu.partial_refresh(&frame, &frame).unwrap_err();
        assert!(matches!(err, PanelError::NoPartial(_)));
        assert!(!dir.0.exists());
    }

    #[test]
    fn clear_writes_blank_frame() {
        let dir = TempDir::new("clear");
        let mut emu = EmuBackend::new(&dir.0, "epd1in54").unwrap();
        emu.clear().unwrap();
        let blank = read_back(&dir.0.join("0-black.bin"), 200, 200, Channel::Black);
        assert_eq!(
            blank,
            RenderFrame::new(200, 200, &[Channel::Black]).unwrap()
        );
    }
}
