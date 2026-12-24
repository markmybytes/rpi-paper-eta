//! 1.02in 80x128 - HOOK driver: Pervasive-style waveform, full/partial LUT
//! registers, partial refresh needs the previous frame. Provenance: Waveshare
//! reference driver `epd1in02.py`.
//!
//! Full refresh: init `0xD2, 0x00, 0x01, 0x06, 0x2A` with `lut_w1`/`lut_b1`
//! in `0x23`/`0x24`, then display (`0x12`, busy).
//! Partial refresh: partial init with `lut_w`/`lut_b`, then `0x91`/`0x90`
//! partial window, old frame to RAM `0x10` and new frame to `0x13`.
//! The reference driver's `is_partial` wrapper invokes the full init;
//! this driver keeps the two init branches distinct so each uses its own LUTs.

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::PanelDescriptor;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};
use crate::panel::drivers::{descriptor, probe_of, validate_frame, wire_image};
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// Full refresh white LUT (`0x23`, 42 bytes).
pub const LUT_W1: &[u8] = &[
    0x60, 0x5A, 0x5A, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Full refresh black LUT (`0x24`, 42 bytes).
pub const LUT_B1: &[u8] = &[
    0x90, 0x5A, 0x5A, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Partial refresh white LUT (`0x23`, 42 bytes).
pub const LUT_W: &[u8] = &[
    0x60, 0x01, 0x01, 0x00, 0x00, 0x01, 0x80, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Partial refresh black LUT (`0x24`, 42 bytes).
pub const LUT_B: &[u8] = &[
    0x90, 0x01, 0x01, 0x00, 0x00, 0x01, 0x40, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Busy wait: re-issue `0x71` `GET_STATUS` and sample the busy pin low;
/// no poll delay, 800 ms settle after release.
pub const BUSY_POLICY: BusyPolicy = BusyPolicy {
    busy_level: BusyLevel::Low,
    poll_command: Some(0x71),
    poll_delay_ms: 0,
    timeout_ms: 30_000,
};

fn seed() -> &'static PanelDescriptor {
    descriptor("epd1in02")
}

/// 1.02in 80x128 driver through a [`Hal`].
pub struct Epd1in02<H: Hal> {
    hal: H,
}

impl<H: Hal> Epd1in02<H> {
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

    fn read_busy(&mut self) -> Result<(), PanelError> {
        self.hal.busy_wait(BUSY_POLICY)?;
        self.hal.delay_ms(800)
    }

    fn common_init(&mut self) -> Result<(), PanelError> {
        self.hal.reset(2)?; // panel reset low pulse: 2 ms
        self.hal.command(0xD2)?;
        self.hal.data(&[0x3F])?;
        self.hal.command(0x00)?;
        self.hal.data(&[0x6F])?;
        self.hal.command(0x01)?; // power setting
        self.hal.data(&[0x03, 0x00, 0x2B, 0x2B])?;
        self.hal.command(0x06)?; // charge pump
        self.hal.data(&[0x3F])?;
        self.hal.command(0x2A)?; // XON and LUT options
        self.hal.data(&[0x00, 0x00])?;
        self.hal.command(0x30)?; // clock frequency 50 Hz
        self.hal.data(&[0x17])?;
        Ok(())
    }

    fn init_full(&mut self) -> Result<(), PanelError> {
        self.common_init()?;
        self.hal.command(0x50)?;
        self.hal.data(&[0x57])?;
        self.hal.command(0x60)?;
        self.hal.data(&[0x22])?;
        self.hal.command(0x61)?; // resolution setting (absent from Partial_Init)
        self.hal.data(&[0x50, 0x80])?;
        self.hal.command(0x82)?;
        self.hal.data(&[0x12])?;
        self.hal.command(0xE3)?; // power saving
        self.hal.data(&[0x33])?;
        self.set_full_reg()?;
        self.hal.command(0x04)?; // power on
        self.read_busy()
    }

    fn partial_init(&mut self) -> Result<(), PanelError> {
        self.common_init()?;
        self.hal.command(0x50)?;
        self.hal.data(&[0xF2])?;
        self.hal.command(0x60)?;
        self.hal.data(&[0x22])?;
        self.hal.command(0x82)?;
        self.hal.data(&[0x12])?;
        self.hal.command(0xE3)?;
        self.hal.data(&[0x33])?;
        self.set_part_reg()?;
        self.hal.command(0x04)?;
        self.read_busy()
    }

    fn set_full_reg(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x23)?;
        self.hal.data(LUT_W1)?;
        self.hal.command(0x24)?;
        self.hal.data(LUT_B1)
    }

    fn set_part_reg(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x23)?;
        self.hal.data(LUT_W)?;
        self.hal.command(0x24)?;
        self.hal.data(LUT_B)
    }

    fn turn_on_display(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x12)?;
        self.hal.delay_ms(10)?;
        self.read_busy()
    }

    fn display(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        let desc = seed();
        let byte_len = usize::from(desc.width / 8) * usize::from(desc.height);
        self.hal.command(0x10)?;
        self.hal.data(&vec![0xFFu8; byte_len])?;
        self.hal.command(0x13)?;
        self.hal.data(wire)?;
        self.turn_on_display()
    }

    fn display_partial(&mut self, old_wire: &[u8], new_wire: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x91)?; // enter partial mode
        self.hal.command(0x90)?; // partial window
        self.hal.data(&[0, 79, 0, 127, 0x00])?;
        self.hal.command(0x10)?;
        self.hal.data(old_wire)?;
        self.hal.command(0x13)?;
        self.hal.data(new_wire)?;
        self.turn_on_display()
    }

    fn clear_sequence(&mut self) -> Result<(), PanelError> {
        let desc = seed();
        let byte_len = usize::from(desc.width / 8) * usize::from(desc.height);
        self.hal.command(0x10)?;
        self.hal.data(&vec![0x00u8; byte_len])?;
        self.hal.command(0x13)?;
        self.hal.data(&vec![0xFFu8; byte_len])?;
        self.turn_on_display()
    }
}

impl<H: Hal> PanelBackend for Epd1in02<H> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        self.init_full()?;
        Ok(probe_of(seed()))
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, seed())?;
        let wire = wire_image(frame, Channel::Black)?;
        self.init_full()?;
        self.display(&wire)
    }

    fn partial_refresh(
        &mut self,
        previous: &RenderFrame,
        next: &RenderFrame,
    ) -> Result<(), PanelError> {
        validate_frame(previous, seed())?;
        validate_frame(next, seed())?;
        let old_wire = wire_image(previous, Channel::Black)?;
        let new_wire = wire_image(next, Channel::Black)?;
        self.partial_init()?;
        self.display_partial(&old_wire, &new_wire)
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        self.init_full()?;
        self.clear_sequence()
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x50)?;
        self.hal.data(&[0xF7])?;
        self.hal.command(0x02)?;
        self.read_busy()?;
        self.hal.command(0x07)?;
        self.hal.data(&[0xA5])?;
        self.hal.delay_ms(200)?;
        self.hal.delay_ms(2000)
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        self.init_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::drivers::hal::{HalEvent, NoopHal};

    fn ink_at(frame: &mut RenderFrame, x: u16, y: u16) {
        frame.set(Channel::Black, x, y, true).unwrap();
    }

    #[test]
    fn epd1in02_lut_tables_have_controller_length() {
        assert_eq!(LUT_W1.len(), 42);
        assert_eq!(LUT_B1.len(), 42);
        assert_eq!(LUT_W.len(), 42);
        assert_eq!(LUT_B.len(), 42);
    }

    #[test]
    fn probe_reports_seed_descriptor() {
        let mut drv = Epd1in02::new(NoopHal::new());
        let probe = drv.probe().unwrap();
        let desc = seed();
        assert_eq!(probe.id, desc.id);
        assert_eq!(probe.width, 80);
        assert_eq!(probe.height, 128);
        assert_eq!(probe.channels, vec![Channel::Black]);
    }

    #[test]
    fn epd1in02_full_refresh_starts_with_init_prefix() {
        let mut drv = Epd1in02::new(NoopHal::new());
        let frame = RenderFrame::new(80, 128, &[Channel::Black]).unwrap();
        drv.full_refresh(&frame).unwrap();
        let commands = drv.hal().commands();
        // Init(): 0xD2, 0x00, 0x01, 0x06, 0x2A ...
        assert_eq!(&commands[..5], &[0xD2, 0x00, 0x01, 0x06, 0x2A]);
        assert!(
            drv.hal()
                .events()
                .iter()
                .any(|e| matches!(e, HalEvent::Reset { low_ms: 2 }))
        );
        // ReadBusy issues GET_STATUS 0x71 before sampling the busy pin
        assert!(commands.contains(&0x71));
    }

    #[test]
    fn geometry_mismatch_errors_before_any_hal_write() {
        let mut drv = Epd1in02::new(NoopHal::new());
        let frame = RenderFrame::new(80, 127, &[Channel::Black]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 80, h: 127, .. }
        ));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn partial_uses_previous_and_next_in_ram_commands() {
        let mut prev = RenderFrame::new(80, 128, &[Channel::Black]).unwrap();
        let mut next = RenderFrame::new(80, 128, &[Channel::Black]).unwrap();
        ink_at(&mut prev, 0, 0);
        ink_at(&mut next, 3, 0);
        let mut drv = Epd1in02::new(NoopHal::new());
        drv.partial_refresh(&prev, &next).unwrap();
        let commands = drv.hal().commands();
        // Partial_Init starts 0xD2, 0x00, 0x01, 0x06, 0x2A then 0x91/0x90 window
        assert_eq!(&commands[..5], &[0xD2, 0x00, 0x01, 0x06, 0x2A]);
        let window = commands.iter().position(|c| *c == 0x90).unwrap();
        assert_eq!(&commands[window + 1..], &[0x10, 0x13, 0x12, 0x71]);
        assert_eq!(drv.hal().data_after_all(0x90)[0], vec![0, 79, 0, 127, 0x00]);
        assert_eq!(drv.hal().data_after_all(0x10)[0][0], 0x7F); // prev wire (0x80 cleared)
        assert_eq!(drv.hal().data_after_all(0x13)[0][0], 0xEF); // next wire (0x10 cleared)
    }

    #[test]
    fn epd1in02_busy_polarity_is_low_with_0x71_poll() {
        assert_eq!(BUSY_POLICY.busy_level, BusyLevel::Low);
        assert_eq!(BUSY_POLICY.poll_command, Some(0x71));
        let mut drv = Epd1in02::new(NoopHal::new());
        drv.probe().unwrap();
        assert!(drv.hal().events().iter().any(|e| matches!(
            e,
            HalEvent::BusyWait(p) if p.busy_level == BusyLevel::Low
        )));
    }

    #[test]
    fn epd1in02_getbuffer_polarity_inks_clear_bits() {
        let mut frame = RenderFrame::new(80, 128, &[Channel::Black]).unwrap();
        ink_at(&mut frame, 1, 0);
        assert_eq!(frame.packed(Channel::Black).unwrap()[0], 0x40);
        let wire = wire_image(&frame, Channel::Black).unwrap();
        assert_eq!(wire[0], 0xBF);
        assert_eq!(wire.len(), 80 / 8 * 128);

        let mut drv = Epd1in02::new(NoopHal::new());
        drv.full_refresh(&frame).unwrap();
        let white = drv.hal().data_after_all(0x10);
        assert_eq!(white[0].len(), 1280);
        assert!(white[0].iter().all(|b| *b == 0xFF));
        let image = drv.hal().data_after_all(0x13);
        assert_eq!(image[0][0], 0xBF);
    }
}
