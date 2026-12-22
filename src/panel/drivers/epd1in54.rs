//! 1.54in 200x200 - DATA driver: SSD16xx-class with LUT tables (v1: `epd_lib/epd1in54.py`).
//!
//! Port notes: `init` writes `LUT_FULL_UPDATE` for full/probe/wake. v1's
//! wrapper passed the two LUTs in inverted-looking order (`is_partial` got
//! `lut_full_update`) and never had a true partial op on this panel; the
//! descriptor is `PartialCapability::None`, so `partial_refresh` is
//! `PanelError::NoPartial` (the second LUT table is kept for parity).

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::PanelDescriptor;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};
use crate::panel::drivers::{
    descriptor, high_byte, low_byte, probe_of, validate_frame, wire_image,
};
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// v1 `EPD.lut_full_update`.
pub const LUT_FULL_UPDATE: &[u8] = &[
    0x02, 0x02, 0x01, 0x11, 0x12, 0x12, 0x22, 0x22, 0x66, 0x69, 0x69, 0x59, 0x58, 0x99, 0x99, 0x88,
    0x00, 0x00, 0x00, 0x00, 0xF8, 0xB4, 0x13, 0x51, 0x35, 0x51, 0x51, 0x19, 0x01, 0x00,
];

/// v1 `EPD.lut_partial_update` (kept verbatim; panel is non-partial in v2).
pub const LUT_PARTIAL_UPDATE: &[u8] = &[
    0x10, 0x18, 0x18, 0x08, 0x18, 0x18, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x13, 0x14, 0x44, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// v1 `ReadBusy`: `while digital_read(busy) == 1: delay_ms(100)`.
pub const BUSY_POLICY: BusyPolicy = BusyPolicy {
    busy_level: BusyLevel::High,
    poll_command: None,
    poll_delay_ms: 100,
    timeout_ms: 30_000,
};

fn seed() -> &'static PanelDescriptor {
    descriptor("epd1in54")
}

/// 1.54in 200x200 driver through a [`Hal`].
pub struct Epd1in54<H: Hal> {
    hal: H,
}

impl<H: Hal> Epd1in54<H> {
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

    fn init(&mut self, lut: &[u8]) -> Result<(), PanelError> {
        let desc = seed();
        let max_y = desc.height - 1;
        self.hal.reset(5)?;
        self.hal.command(0x01)?; // DRIVER_OUTPUT_CONTROL
        self.hal.data(&[low_byte(max_y), high_byte(max_y), 0x00])?;
        self.hal.command(0x0C)?; // BOOSTER_SOFT_START_CONTROL
        self.hal.data(&[0xD7, 0xD6, 0x9D])?;
        self.hal.command(0x2C)?; // WRITE_VCOM_REGISTER
        self.hal.data(&[0xA8])?;
        self.hal.command(0x3A)?; // SET_DUMMY_LINE_PERIOD
        self.hal.data(&[0x1A])?;
        self.hal.command(0x3B)?; // SET_GATE_TIME
        self.hal.data(&[0x08])?;
        self.hal.command(0x11)?; // DATA_ENTRY_MODE_SETTING
        self.hal.data(&[0x03])?;
        self.hal.command(0x32)?; // WRITE_LUT_REGISTER
        self.hal.data(lut)?;
        Ok(())
    }

    fn set_window(
        &mut self,
        x_start: u16,
        y_start: u16,
        x_end: u16,
        y_end: u16,
    ) -> Result<(), PanelError> {
        self.hal.command(0x44)?; // SET_RAM_X_ADDRESS_START_END_POSITION
        self.hal
            .data(&[low_byte(x_start >> 3), low_byte(x_end >> 3)])?;
        self.hal.command(0x45)?; // SET_RAM_Y_ADDRESS_START_END_POSITION
        self.hal.data(&[
            low_byte(y_start),
            high_byte(y_start),
            low_byte(y_end),
            high_byte(y_end),
        ])?;
        Ok(())
    }

    fn set_cursor(&mut self, x: u16, y: u16) -> Result<(), PanelError> {
        self.hal.command(0x4E)?; // SET_RAM_X_ADDRESS_COUNTER
        self.hal.data(&[low_byte(x >> 3)])?;
        self.hal.command(0x4F)?; // SET_RAM_Y_ADDRESS_COUNTER
        self.hal.data(&[low_byte(y), high_byte(y)])?;
        Ok(())
    }

    fn turn_on_display(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x22)?; // DISPLAY_UPDATE_CONTROL_2
        self.hal.data(&[0xC4])?;
        self.hal.command(0x20)?; // MASTER_ACTIVATION
        self.hal.command(0xFF)?; // TERMINATE_FRAME_READ_WRITE (v1 quirk)
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn display(&mut self, wire: &[u8]) -> Result<(), PanelError> {
        let desc = seed();
        let linewidth = usize::from(desc.width / 8);
        self.set_window(0, 0, desc.width, desc.height)?;
        for j in 0..desc.height {
            self.set_cursor(0, j)?;
            self.hal.command(0x24)?;
            let start = usize::from(j) * linewidth;
            self.hal.data(&wire[start..start + linewidth])?;
        }
        self.turn_on_display()
    }

    fn clear_sequence(&mut self) -> Result<(), PanelError> {
        let desc = seed();
        let linewidth = usize::from(desc.width / 8);
        self.set_window(0, 0, desc.width, desc.height)?;
        let row = vec![0xFFu8; linewidth];
        for j in 0..desc.height {
            self.set_cursor(0, j)?;
            self.hal.command(0x24)?;
            self.hal.data(&row)?;
        }
        self.turn_on_display()
    }
}

impl<H: Hal> PanelBackend for Epd1in54<H> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        self.init(LUT_FULL_UPDATE)?;
        Ok(probe_of(seed()))
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, seed())?;
        let wire = wire_image(frame, Channel::Black)?;
        self.init(LUT_FULL_UPDATE)?;
        self.display(&wire)
    }

    fn partial_refresh(
        &mut self,
        _previous: &RenderFrame,
        _next: &RenderFrame,
    ) -> Result<(), PanelError> {
        Err(PanelError::NoPartial(seed().id.clone()))
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        self.init(LUT_FULL_UPDATE)?;
        self.clear_sequence()
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x10)?; // DEEP_SLEEP_MODE
        self.hal.data(&[0x01])?;
        self.hal.delay_ms(2000)
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        self.init(LUT_FULL_UPDATE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::drivers::hal::{HalEvent, NoopHal};

    #[test]
    fn probe_reports_seed_descriptor() {
        let mut drv = Epd1in54::new(NoopHal::new());
        let probe = drv.probe().unwrap();
        let desc = seed();
        assert_eq!(probe.id, desc.id);
        assert_eq!(probe.width, 200);
        assert_eq!(probe.height, 200);
        assert_eq!(probe.channels, vec![Channel::Black]);
    }

    #[test]
    fn full_refresh_starts_with_v1_init_prefix() {
        let mut drv = Epd1in54::new(NoopHal::new());
        let frame = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        drv.full_refresh(&frame).unwrap();
        let commands = drv.hal().commands();
        // v1 init(): 0x01, 0x0C, 0x2C, 0x3A, 0x3B ...
        assert_eq!(&commands[..5], &[0x01, 0x0C, 0x2C, 0x3A, 0x3B]);
        assert!(
            drv.hal()
                .events()
                .iter()
                .any(|e| matches!(e, HalEvent::Reset { .. }))
        );
    }

    #[test]
    fn geometry_mismatch_errors_before_any_hal_write() {
        let mut drv = Epd1in54::new(NoopHal::new());
        let frame = RenderFrame::new(199, 200, &[Channel::Black]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 199, h: 200, .. }
        ));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn partial_is_no_partial() {
        let mut drv = Epd1in54::new(NoopHal::new());
        let frame = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        let err = drv.partial_refresh(&frame, &frame).unwrap_err();
        assert!(matches!(err, PanelError::NoPartial(_)));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn busy_polarity_is_high_as_in_v1_readbusy() {
        assert_eq!(BUSY_POLICY.busy_level, BusyLevel::High);
        assert_eq!(BUSY_POLICY.poll_command, None);
    }

    #[test]
    fn getbuffer_polarity_matches_v1_hand_case() {
        // v1 getbuffer: buf = 0xFF, ink at (1,0) clears (0x80 >> 1) = 0x40
        // -> first byte 0xBF. RenderFrame marks ink with 0x40 (MSB-first).
        let mut frame = RenderFrame::new(200, 200, &[Channel::Black]).unwrap();
        frame.set(Channel::Black, 1, 0, true).unwrap();
        assert_eq!(frame.packed(Channel::Black).unwrap()[0], 0x40);
        let wire = wire_image(&frame, Channel::Black).unwrap();
        assert_eq!(wire[0], 0xBF);
        assert_eq!(wire.len(), 200 / 8 * 200);

        let mut drv = Epd1in54::new(NoopHal::new());
        drv.full_refresh(&frame).unwrap();
        let blocks = drv.hal().data_after_all(0x24);
        assert_eq!(blocks.len(), 200); // one 0x24 write per row (v1 display)
        assert_eq!(
            blocks[0],
            vec![
                0xBF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF
            ]
        );
    }
}
