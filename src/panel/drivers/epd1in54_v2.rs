//! `1.54_V2` 200x200 - DATA driver: `WF_Full`/`WF_PARTIAL` waveform tables,
//! `is_partial` init branch. Provenance: Waveshare reference driver
//! `epd1in54_V2.py` and the `SSD16xx` controller datasheet.

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::PanelDescriptor;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};
use crate::panel::drivers::{
    descriptor, high_byte, low_byte, probe_of, validate_frame, wire_image,
};
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// Full-refresh waveform table (`0x32`, 159 bytes including 6 trailing LUT fields).
pub const WF_FULL_1IN54: &[u8] = &[
    0x80, 0x48, 0x40, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x40, 0x48, 0x80, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x80, 0x48, 0x40, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x40, 0x48, 0x80, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0xA, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x8, 0x1, 0x0, 0x8, 0x1, 0x0,
    0x2, 0xA, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x22, 0x22, 0x22, 0x22,
    0x22, 0x22, 0x0, 0x0, 0x0, 0x22, 0x17, 0x41, 0x0, 0x32, 0x20,
];

/// Fast partial-refresh waveform table (`0x32`, 159 bytes).
pub const WF_PARTIAL_1IN54_0: &[u8] = &[
    0x0, 0x40, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x80, 0x80, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x40, 0x40, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x80, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0xF, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x1, 0x1, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0,
    0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x22, 0x22, 0x22, 0x22, 0x22,
    0x22, 0x0, 0x0, 0x0, 0x02, 0x17, 0x41, 0xB0, 0x32, 0x28,
];

/// Busy wait: high means busy; poll every 20 ms until the pin goes low.
pub const BUSY_POLICY: BusyPolicy = BusyPolicy {
    busy_level: BusyLevel::High,
    poll_command: None,
    poll_delay_ms: 20,
    timeout_ms: 30_000,
};

fn seed() -> &'static PanelDescriptor {
    descriptor("epd1in54_V2")
}

/// `1.54in V2` 200x200 driver through a [`Hal`].
pub struct Epd1in54V2<H: Hal> {
    hal: H,
}

impl<H: Hal> Epd1in54V2<H> {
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

    fn set_lut(&mut self, lut: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x32)?; // WRITE_LUT_REGISTER
        self.hal.data(lut)?;
        self.hal.command(0x3F)?;
        self.hal.data(&[lut[153]])?;
        self.hal.command(0x03)?;
        self.hal.data(&[lut[154]])?;
        self.hal.command(0x04)?;
        self.hal.data(&[lut[155], lut[156], lut[157]])?;
        self.hal.command(0x2C)?;
        self.hal.data(&[lut[158]])?;
        Ok(())
    }

    fn set_windows(
        &mut self,
        x_start: u16,
        y_start: u16,
        x_end: u16,
        y_end: u16,
    ) -> Result<(), PanelError> {
        self.hal.command(0x44)?;
        self.hal
            .data(&[low_byte(x_start >> 3), low_byte(x_end >> 3)])?;
        self.hal.command(0x45)?;
        self.hal.data(&[
            low_byte(y_start),
            high_byte(y_start),
            low_byte(y_end),
            high_byte(y_end),
        ])?;
        Ok(())
    }

    fn set_cursor(&mut self, x_start: u16, y_start: u16) -> Result<(), PanelError> {
        self.hal.command(0x4E)?;
        // `0x4E` takes Xstart unshifted on this controller revision.
        self.hal.data(&[low_byte(x_start)])?;
        self.hal.command(0x4F)?;
        self.hal.data(&[low_byte(y_start), high_byte(y_start)])?;
        Ok(())
    }

    fn init(&mut self, is_partial: bool) -> Result<(), PanelError> {
        let desc = seed();
        if is_partial {
            self.hal.reset(5)?;
            self.hal.busy_wait(BUSY_POLICY)?;
            self.set_lut(WF_PARTIAL_1IN54_0)?;
            self.hal.command(0x37)?;
            self.hal
                .data(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00])?;
            self.hal.command(0x3C)?; // BorderWaveform
            self.hal.data(&[0x80])?;
            self.hal.command(0x22)?;
            self.hal.data(&[0xC0])?;
            self.hal.command(0x20)?;
            self.hal.busy_wait(BUSY_POLICY)?;
        } else {
            self.hal.reset(5)?;
            self.hal.busy_wait(BUSY_POLICY)?;
            self.hal.command(0x12)?; // SWRESET
            self.hal.busy_wait(BUSY_POLICY)?;
            self.hal.command(0x01)?; // DRIVER_OUTPUT_CONTROL
            self.hal.data(&[0xC7, 0x00, 0x01])?;
            self.hal.command(0x11)?; // data entry mode
            self.hal.data(&[0x01])?;
            self.set_windows(0, desc.height - 1, desc.width - 1, 0)?;
            self.hal.command(0x3C)?; // BorderWaveform
            self.hal.data(&[0x01])?;
            self.hal.command(0x18)?;
            self.hal.data(&[0x80])?;
            self.hal.command(0x22)?; // Load Temperature and waveform setting
            self.hal.data(&[0xB1])?;
            self.hal.command(0x20)?;
            self.set_cursor(0, desc.height - 1)?;
            self.hal.busy_wait(BUSY_POLICY)?;
            self.set_lut(WF_FULL_1IN54)?;
        }
        Ok(())
    }

    fn turn_on_display(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x22)?;
        self.hal.data(&[0xC7])?;
        self.hal.command(0x20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn turn_on_display_part(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x22)?;
        self.hal.data(&[0xCF])?;
        self.hal.command(0x20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn display(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x24)?;
        self.hal.data(wire)?;
        self.turn_on_display()
    }

    fn display_part_base_image(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x24)?;
        self.hal.data(wire)?;
        self.hal.command(0x26)?;
        self.hal.data(wire)?;
        self.turn_on_display()
    }

    fn display_part(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x24)?;
        self.hal.data(wire)?;
        self.turn_on_display_part()
    }

    fn clear_sequence(&mut self) -> Result<(), PanelError> {
        let desc = seed();
        let linewidth = usize::from(desc.width / 8);
        self.hal.command(0x24)?;
        self.hal
            .data(&vec![0xFFu8; usize::from(desc.height) * linewidth])?;
        self.turn_on_display()
    }
}

impl<H: Hal> PanelBackend for Epd1in54V2<H> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        self.init(false)?;
        Ok(probe_of(seed()))
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, seed())?;
        let wire = wire_image(frame, Channel::Black)?;
        self.init(false)?;
        self.display(&wire)
    }

    fn partial_refresh(
        &mut self,
        previous: &RenderFrame,
        next: &RenderFrame,
    ) -> Result<(), PanelError> {
        validate_frame(previous, seed())?;
        validate_frame(next, seed())?;
        let prev_wire = wire_image(previous, Channel::Black)?;
        let next_wire = wire_image(next, Channel::Black)?;
        // Partial init loads WF_PARTIAL; base image (old) goes to `0x24`/`0x26`,
        // then the new frame goes to `0x24`.
        self.init(true)?;
        self.display_part_base_image(&prev_wire)?;
        self.display_part(&next_wire)
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        self.init(false)?;
        self.clear_sequence()
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x10)?; // DEEP_SLEEP_MODE
        self.hal.data(&[0x01])?;
        self.hal.delay_ms(2000)
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        self.init(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::drivers::hal::{HalEvent, NoopHal};

    #[test]
    fn epd1in54_v2_lut_tables_have_controller_length() {
        assert_eq!(WF_FULL_1IN54.len(), 159);
        assert_eq!(WF_PARTIAL_1IN54_0.len(), 159);
        assert_eq!(
            &WF_FULL_1IN54[153..159],
            &[0x22, 0x17, 0x41, 0x0, 0x32, 0x20]
        );
        assert_eq!(
            &WF_PARTIAL_1IN54_0[153..159],
            &[0x02, 0x17, 0x41, 0xB0, 0x32, 0x28]
        );
    }

    #[test]
    fn probe_reports_seed_descriptor() {
        let mut drv = Epd1in54V2::new(NoopHal::new());
        let probe = drv.probe().unwrap();
        let desc = seed();
        assert_eq!(probe.id, desc.id);
        assert_eq!(probe.width, 200);
        assert_eq!(probe.height, 200);
        assert_eq!(probe.channels, vec![Channel::Black]);
    }

    #[test]
    fn epd1in54_v2_full_refresh_starts_with_init_prefix() {
        let mut drv = Epd1in54V2::new(NoopHal::new());
        let frame = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        drv.full_refresh(&frame).unwrap();
        let commands = drv.hal().commands();
        // Full init: 0x12, 0x01, 0x11, 0x44, 0x45 ...
        assert_eq!(&commands[..5], &[0x12, 0x01, 0x11, 0x44, 0x45]);
        assert!(
            drv.hal()
                .events()
                .iter()
                .any(|e| matches!(e, HalEvent::Reset { .. }))
        );
    }

    #[test]
    fn geometry_mismatch_errors_before_any_hal_write() {
        let mut drv = Epd1in54V2::new(NoopHal::new());
        let frame = RenderFrame::new(200, 199, &[Channel::Black]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 200, h: 199, .. }
        ));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn epd1in54_v2_partial_init_selects_partial_waveform() {
        let mut drv = Epd1in54V2::new(NoopHal::new());
        let prev = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        let next = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        drv.partial_refresh(&prev, &next).unwrap();
        let commands = drv.hal().commands();
        // Partial init: reset, busy, 0x32 (set_lut), 0x3F, 0x03, 0x04, 0x2C, 0x37, 0x3C, 0x22, 0x20
        assert_eq!(&commands[..7], &[0x32, 0x3F, 0x03, 0x04, 0x2C, 0x37, 0x3C]);
        // displayPartBaseImage writes 0x24+0x26, displayPart writes 0x24.
        let data_24 = drv.hal().data_after_all(0x24);
        assert_eq!(data_24.len(), 2);
        assert_eq!(drv.hal().data_after_all(0x26).len(), 1);
    }

    #[test]
    fn epd1in54_v2_busy_polarity_is_high() {
        assert_eq!(BUSY_POLICY.busy_level, BusyLevel::High);
        assert_eq!(BUSY_POLICY.poll_command, None);
    }

    #[test]
    fn epd1in54_v2_getbuffer_polarity_inks_clear_bits() {
        // Wire buffer starts 0xFF; ink at x=2 clears (0x80 >> 2) = 0x20 -> 0xDF.
        let mut frame = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        frame.set(Channel::Black, 2, 0, true).unwrap();
        assert_eq!(frame.packed(Channel::Black).unwrap()[0], 0x20);
        let wire = wire_image(&frame, Channel::Black).unwrap();
        assert_eq!(wire[0], 0xDF);

        let mut drv = Epd1in54V2::new(NoopHal::new());
        drv.full_refresh(&frame).unwrap();
        let blocks = drv.hal().data_after_all(0x24);
        assert_eq!(blocks.len(), 1); // display writes the whole plane at once
        assert_eq!(blocks[0][0], 0xDF);
    }
}
