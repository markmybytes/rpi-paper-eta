//! 3.7in 480x280 - HOOK driver: mode registers + 4-gray LUTs, partial RAM
//! windows. Provenance: Waveshare reference driver `epd3in7.py`.
//!
//! Descriptor geometry is 480x280 (landscape), while panel RAM is addressed
//! 280 wide x 480 high. The vertical wire mapping rotates a 480x280 frame
//! with `newx = y`, `newy = height - x - 1` and clears ink bits in a `0xFF`
//! buffer.
//!
//! Full refresh: init 4-gray mode (`0x37` mode byte `0x00`) and write the
//! image to both `0x24` and `0x26` with `LUT_4GRAY_GC`.
//! Partial refresh: init 1-gray mode (`0x37` mode byte `0xFF`) then send
//! previous and next frames with `LUT_1GRAY_A2`.
//! Descriptor `partial` is `NoPartial` per the spike footnote; the hook
//! still implements the partial flow pending hardware verification.

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::PanelDescriptor;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};
use crate::panel::drivers::{descriptor, probe_of, validate_frame};
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// Native RAM geometry of the 3.7in panel: 280 wide x 480 high.
const NATIVE_WIDTH: u16 = 280;
const NATIVE_HEIGHT: u16 = 480;

/// 4-gray full-update LUT (`0x32`, 105 bytes).
pub const LUT_4GRAY_GC: &[u8] = &[
    0x2A, 0x06, 0x15, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x06, 0x14, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x20, 0x06, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x14, 0x06,
    0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x02, 0x02, 0x0A, 0x00, 0x00, 0x00, 0x08, 0x08, 0x02, 0x00, 0x02, 0x02, 0x0A,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x22, 0x22, 0x22, 0x22, 0x22,
];

/// 1-gray GC LUT (`0x32`, 105 bytes).
pub const LUT_1GRAY_GC: &[u8] = &[
    0x2A, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x2A, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2A, 0x15, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x0A,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x02, 0x03, 0x0A, 0x00, 0x02, 0x06, 0x0A, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x22, 0x22, 0x22, 0x22, 0x22,
];

/// 1-gray DU LUT (`0x32`, 105 bytes).
pub const LUT_1GRAY_DU: &[u8] = &[
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x2A, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0A, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x05, 0x05, 0x00, 0x05, 0x03, 0x05, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x22, 0x22, 0x22, 0x22, 0x22,
];

/// 1-gray A2 partial LUT (`0x32`, 105 bytes).
pub const LUT_1GRAY_A2: &[u8] = &[
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x22, 0x22, 0x22, 0x22, 0x22,
];

/// Busy wait: high means busy; poll every 10 ms until the pin goes low.
pub const BUSY_POLICY: BusyPolicy = BusyPolicy {
    busy_level: BusyLevel::High,
    poll_command: None,
    poll_delay_ms: 10,
    timeout_ms: 30_000,
};

fn seed() -> &'static PanelDescriptor {
    descriptor("epd3in7")
}

/// 3.7in 480x280 driver through a [`Hal`].
pub struct Epd3in7<H: Hal> {
    hal: H,
}

impl<H: Hal> Epd3in7<H> {
    /// Wrap a HAL.
    #[must_use]
    pub fn new(hal: H) -> Self {
        Self { hal }
    }

    /// Inspect the underlying HAL (tests / diagnostics).
    #[must_use]
    pub fn hal(&self) -> &H {
        &self.hal
    }

    fn init(&mut self, mode: u8) -> Result<(), PanelError> {
        self.hal.reset(5)?;
        self.hal.command(0x12)?;
        self.hal.delay_ms(300)?;
        self.hal.command(0x46)?;
        self.hal.data(&[0xF7])?;
        self.hal.busy_wait(BUSY_POLICY)?;
        self.hal.command(0x47)?;
        self.hal.data(&[0xF7])?;
        self.hal.busy_wait(BUSY_POLICY)?;
        self.hal.command(0x01)?; // gate number
        self.hal.data(&[0xDF, 0x01, 0x00])?;
        self.hal.command(0x03)?; // gate voltage
        self.hal.data(&[0x00])?;
        self.hal.command(0x04)?; // source voltage
        self.hal.data(&[0x41, 0xA8, 0x32])?;
        self.hal.command(0x11)?; // data entry sequence
        self.hal.data(&[0x03])?;
        self.hal.command(0x3C)?; // border
        self.hal.data(&[0x03])?;
        self.hal.command(0x0C)?; // booster strength
        self.hal.data(&[0xAE, 0xC7, 0xC3, 0xC0, 0xC0])?;
        self.hal.command(0x18)?; // internal sensor on
        self.hal.data(&[0x80])?;
        self.hal.command(0x2C)?; // vcom value
        self.hal.data(&[0x44])?;
        self.hal.command(0x37)?; // display option
        if mode == 0 {
            self.hal.data(&[0x00; 10])?;
        } else {
            self.hal
                .data(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x4F, 0xFF, 0xFF, 0xFF, 0xFF])?;
        }
        self.hal.command(0x44)?; // X RAM window: 0..=0x117
        self.hal.data(&[0x00, 0x00, 0x17, 0x01])?;
        self.hal.command(0x45)?; // Y RAM window: 0..=0x1DF
        self.hal.data(&[0x00, 0x00, 0xDF, 0x01])?;
        self.hal.command(0x22)?; // Display Update Control 2
        self.hal.data(&[0xCF])?;
        Ok(())
    }

    fn load_lut(&mut self, lut: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x32)?;
        self.hal.data(lut)
    }

    fn reset_cursor(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x4E)?;
        self.hal.data(&[0x00, 0x00])?;
        self.hal.command(0x4F)?;
        self.hal.data(&[0x00, 0x00])
    }

    /// 4-gray packing for a 1-bit frame: both RAM planes
    /// (`0x24` and `0x26`) receive the same inverted-ink byte plane.
    fn display_4gray(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        self.reset_cursor()?;
        self.hal.command(0x24)?;
        self.hal.data(wire)?;
        self.reset_cursor()?;
        self.hal.command(0x26)?;
        self.hal.data(wire)?;
        self.load_lut(LUT_4GRAY_GC)?;
        self.hal.command(0x22)?;
        self.hal.data(&[0xC7])?;
        self.hal.command(0x20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn display_1gray(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        self.reset_cursor()?;
        self.hal.command(0x24)?;
        self.hal.data(wire)?;
        self.load_lut(LUT_1GRAY_A2)?;
        self.hal.command(0x20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn clear_sequence(&mut self, mode: u8) -> Result<(), PanelError> {
        let linewidth = usize::from(NATIVE_WIDTH / 8);
        let byte_len = usize::from(NATIVE_HEIGHT) * linewidth;
        let blank = vec![0xFFu8; byte_len];
        self.reset_cursor()?;
        self.hal.command(0x24)?;
        self.hal.data(&blank)?;
        if mode == 0 {
            self.hal.command(0x26)?;
            self.hal.data(&blank)?;
            self.load_lut(LUT_4GRAY_GC)?;
            self.hal.command(0x22)?;
            self.hal.data(&[0xC7])?;
        } else {
            self.load_lut(LUT_1GRAY_DU)?;
        }
        self.hal.command(0x20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }
}

/// Vertical wire mapping applied to a 480x280 `RenderFrame`: native RAM is
/// 280x480 with `newx = y`, `newy = 480 - x - 1`, ink clears
/// `0x80 >> (newx % 8)` in a `0xFF` buffer.
fn wire_image(frame: &RenderFrame) -> Result<Vec<u8>, PanelError> {
    let bits = frame
        .packed(Channel::Black)
        .map_err(|_| PanelError::ChannelMissing(Channel::Black))?;
    let frame_w = usize::from(frame.width());
    let frame_h = usize::from(frame.height());
    let native_w = usize::from(NATIVE_WIDTH);
    let native_h = usize::from(NATIVE_HEIGHT);
    let stride = frame_w / 8;
    let native_stride = native_w / 8;
    let mut buf = vec![0xFFu8; native_stride * native_h];
    for y in 0..frame_h {
        for x in 0..frame_w {
            let ink = bits[y * stride + x / 8] & (0x80u8 >> (x % 8)) != 0;
            if ink {
                let dst_x = y;
                let dst_y = native_h - x - 1;
                buf[dst_y * native_stride + dst_x / 8] &= !(0x80u8 >> (dst_x % 8));
            }
        }
    }
    Ok(buf)
}

impl<H: Hal> PanelBackend for Epd3in7<H> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        self.init(0)?;
        Ok(probe_of(seed()))
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, seed())?;
        let wire = wire_image(frame)?;
        self.init(0)?;
        self.display_4gray(&wire)
    }

    fn partial_refresh(
        &mut self,
        previous: &RenderFrame,
        next: &RenderFrame,
    ) -> Result<(), PanelError> {
        validate_frame(previous, seed())?;
        validate_frame(next, seed())?;
        let prev_wire = wire_image(previous)?;
        let next_wire = wire_image(next)?;
        // Partial path: init(1) (1Gray), then display_1gray(old), display_1gray(new).
        self.init(1)?;
        self.display_1gray(&prev_wire)?;
        self.display_1gray(&next_wire)
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        self.init(0)?;
        self.clear_sequence(0)
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x10)?; // deep sleep
        self.hal.data(&[0x03])?;
        self.hal.delay_ms(2000)
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        self.init(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::drivers::hal::{HalEvent, NoopHal};

    #[test]
    fn epd3in7_lut_tables_have_controller_length() {
        assert_eq!(LUT_4GRAY_GC.len(), 105);
        assert_eq!(LUT_1GRAY_GC.len(), 105);
        assert_eq!(LUT_1GRAY_DU.len(), 105);
        assert_eq!(LUT_1GRAY_A2.len(), 105);
    }

    #[test]
    fn probe_reports_seed_descriptor() {
        let mut drv = Epd3in7::new(NoopHal::new());
        let probe = drv.probe().unwrap();
        let desc = seed();
        assert_eq!(probe.id, desc.id);
        assert_eq!(probe.width, 480);
        assert_eq!(probe.height, 280);
        assert_eq!(probe.channels, vec![Channel::Black]);
    }

    #[test]
    fn epd3in7_full_refresh_starts_with_init_prefix() {
        let mut drv = Epd3in7::new(NoopHal::new());
        let frame = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        drv.full_refresh(&frame).unwrap();
        let commands = drv.hal().commands();
        // Full init (4Gray): 0x12, 0x46, 0x47, 0x01, 0x03 ...
        assert_eq!(&commands[..5], &[0x12, 0x46, 0x47, 0x01, 0x03]);
        assert!(
            drv.hal()
                .events()
                .iter()
                .any(|e| matches!(e, HalEvent::Reset { .. }))
        );
        // 4Gray path reaches both RAM planes
        assert_eq!(drv.hal().data_after_all(0x24).len(), 1);
        assert_eq!(drv.hal().data_after_all(0x26).len(), 1);
    }

    #[test]
    fn geometry_mismatch_errors_before_any_hal_write() {
        let mut drv = Epd3in7::new(NoopHal::new());
        // Native RAM is portrait 280x480; the frame input is landscape 480x280.
        let frame = RenderFrame::new(280, 480, &[Channel::Black]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 280, h: 480, .. }
        ));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn partial_switches_to_1gray_mode_and_writes_prev_then_next() {
        let mut prev = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        let mut next = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        prev.set(Channel::Black, 0, 0, true).unwrap();
        next.set(Channel::Black, 1, 0, true).unwrap();
        let mut drv = Epd3in7::new(NoopHal::new());
        drv.partial_refresh(&prev, &next).unwrap();
        let commands = drv.hal().commands();
        assert_eq!(&commands[..5], &[0x12, 0x46, 0x47, 0x01, 0x03]);
        // init(1) mode register data: second byte 0xFF (1Gray)
        let blocks = drv.hal().data_after_all(0x37);
        assert_eq!(blocks[0][1], 0xFF);
        // display_1Gray called twice (old then new): two 0x24 writes.
        let plane = drv.hal().data_after_all(0x24);
        assert_eq!(plane.len(), 2);
        assert_eq!(plane[0][479 * 35], 0x7F);
        assert_eq!(plane[1][478 * 35], 0x7F);
    }

    #[test]
    fn epd3in7_busy_polarity_is_high() {
        assert_eq!(BUSY_POLICY.busy_level, BusyLevel::High);
        assert_eq!(BUSY_POLICY.poll_command, None);
    }

    #[test]
    fn epd3in7_vertical_rotation_and_ink_polarity() {
        // Vertical branch: newx = y, newy = height - x - 1, width = 280.
        // ink at frame (0,0) -> native (0,479) -> byte 479*35 = 16765, bit 0x80 -> 0x7F.
        let mut frame = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        frame.set(Channel::Black, 0, 0, true).unwrap();
        let wire = wire_image(&frame).unwrap();
        assert_eq!(wire.len(), 280 / 8 * 480);
        assert_eq!(wire[479 * 35], 0x7F);

        // ink at frame (0,1) -> native (1,479) -> same byte, bit 0x40 -> 0xBF.
        let mut frame2 = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        frame2.set(Channel::Black, 0, 1, true).unwrap();
        let wire2 = wire_image(&frame2).unwrap();
        assert_eq!(wire2[479 * 35], 0xBF);

        // full_refresh writes that wire bytes to both 0x24 and 0x26 planes.
        let mut drv = Epd3in7::new(NoopHal::new());
        drv.full_refresh(&frame).unwrap();
        assert_eq!(drv.hal().data_after_all(0x24)[0][479 * 35], 0x7F);
        assert_eq!(drv.hal().data_after_all(0x26)[0][479 * 35], 0x7F);
    }
}
