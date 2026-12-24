//! `4.2b_V2` 400x300 black+red - DATA driver: `SSD16xx`-class dual channel.
//! Provenance: Waveshare reference driver `epd4in2b_V2.py` and the `SSD16xx`
//! controller datasheet.
//!
//! Commands: black plane on `0x10`, red plane on `0x13`, refresh `0x12`
//! followed by `ReadBusy`. Non-partial (`PartialCapability::None`).

use crate::contracts::frame::{Channel, RenderFrame};
use crate::contracts::panel::PanelDescriptor;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};
use crate::panel::drivers::{descriptor, probe_of, validate_frame, wire_image};
use crate::panel::{PanelBackend, PanelError, PanelProbe};

/// Busy wait: send `0x71` `GET_STATUS`, then while the busy pin reads low
/// re-send `0x71` every 20 ms. LOW means busy and the poll command is `0x71`.
pub const BUSY_POLICY: BusyPolicy = BusyPolicy {
    busy_level: BusyLevel::Low,
    poll_command: Some(0x71),
    poll_delay_ms: 20,
    timeout_ms: 30_000,
};

fn seed() -> &'static PanelDescriptor {
    descriptor("epd4in2b_V2")
}

/// 4.2in 400x300 black+red driver through a [`Hal`].
pub struct Epd4in2bV2<H: Hal> {
    hal: H,
}

impl<H: Hal> Epd4in2bV2<H> {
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

    fn init(&mut self) -> Result<(), PanelError> {
        self.hal.reset(5)?;
        self.hal.command(0x04)?;
        self.hal.busy_wait(BUSY_POLICY)?;
        self.hal.command(0x00)?;
        self.hal.data(&[0x0F])?;
        Ok(())
    }

    fn display(&mut self, black: &[u8], red: &[u8]) -> Result<(), PanelError> {
        self.hal.command(0x10)?;
        self.hal.data(black)?;
        self.hal.command(0x13)?;
        self.hal.data(red)?;
        self.hal.command(0x12)?;
        self.hal.delay_ms(20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }

    fn clear_sequence(&mut self) -> Result<(), PanelError> {
        let desc = seed();
        let linewidth = usize::from(desc.width / 8);
        let byte_len = usize::from(desc.height) * linewidth;
        let blank = vec![0xFFu8; byte_len];
        self.hal.command(0x10)?;
        self.hal.data(&blank)?;
        self.hal.command(0x13)?;
        self.hal.data(&blank)?;
        self.hal.command(0x12)?;
        self.hal.delay_ms(20)?;
        self.hal.busy_wait(BUSY_POLICY)
    }
}

impl<H: Hal> PanelBackend for Epd4in2bV2<H> {
    fn probe(&mut self) -> Result<PanelProbe, PanelError> {
        self.init()?;
        Ok(probe_of(seed()))
    }

    fn full_refresh(&mut self, frame: &RenderFrame) -> Result<(), PanelError> {
        validate_frame(frame, seed())?;
        let black = wire_image(frame, Channel::Black)?;
        let red = wire_image(frame, Channel::Red)?;
        self.init()?;
        self.display(&black, &red)
    }

    fn partial_refresh(
        &mut self,
        _previous: &RenderFrame,
        _next: &RenderFrame,
    ) -> Result<(), PanelError> {
        Err(PanelError::NoPartial(seed().id.clone()))
    }

    fn clear(&mut self) -> Result<(), PanelError> {
        self.init()?;
        self.clear_sequence()
    }

    fn sleep(&mut self) -> Result<(), PanelError> {
        self.hal.command(0x50)?;
        self.hal.data(&[0xF7])?; // border floating
        self.hal.command(0x02)?; // power off
        self.hal.busy_wait(BUSY_POLICY)?;
        self.hal.command(0x07)?; // deep sleep
        self.hal.data(&[0xA5])?;
        self.hal.delay_ms(2000)
    }

    fn wake(&mut self) -> Result<(), PanelError> {
        self.init()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::drivers::hal::{HalEvent, NoopHal};

    fn dual_frame() -> RenderFrame {
        RenderFrame::new(400, 300, &[Channel::Black, Channel::Red]).unwrap()
    }

    #[test]
    fn probe_reports_seed_descriptor() {
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        let probe = drv.probe().unwrap();
        let desc = seed();
        assert_eq!(probe.id, desc.id);
        assert_eq!(probe.width, 400);
        assert_eq!(probe.height, 300);
        assert_eq!(probe.channels, vec![Channel::Black, Channel::Red]);
    }

    #[test]
    fn epd4in2b_v2_full_refresh_starts_with_init_prefix() {
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        drv.full_refresh(&dual_frame()).unwrap();
        let commands = drv.hal().commands();
        // init: 0x04, ReadBusy 0x71, 0x00; display: 0x10, 0x13 ...
        assert_eq!(&commands[..5], &[0x04, 0x71, 0x00, 0x10, 0x13]);
        assert!(
            drv.hal()
                .events()
                .iter()
                .any(|e| matches!(e, HalEvent::Reset { .. }))
        );
    }

    #[test]
    fn geometry_mismatch_errors_before_any_hal_write() {
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        let frame = RenderFrame::new(300, 400, &[Channel::Black, Channel::Red]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(
            err,
            PanelError::GeometryMismatch { w: 300, h: 400, .. }
        ));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn missing_red_channel_errors_before_any_hal_write() {
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        let frame = RenderFrame::new(400, 300, &[Channel::Black]).unwrap();
        let err = drv.full_refresh(&frame).unwrap_err();
        assert!(matches!(err, PanelError::ChannelMissing(Channel::Red)));
        assert_eq!(drv.hal().events(), []);
    }

    #[test]
    fn partial_is_no_partial() {
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        let frame = dual_frame();
        let err = drv.partial_refresh(&frame, &frame).unwrap_err();
        assert!(matches!(err, PanelError::NoPartial(_)));
    }

    #[test]
    fn epd4in2b_v2_busy_polarity_is_low_with_0x71_poll() {
        assert_eq!(BUSY_POLICY.busy_level, BusyLevel::Low);
        assert_eq!(BUSY_POLICY.poll_command, Some(0x71));
        let mut drv = Epd4in2bV2::new(NoopHal::new());
        drv.probe().unwrap();
        assert!(drv.hal().events().iter().any(|e| matches!(
            e,
            HalEvent::BusyWait(p) if p.busy_level == BusyLevel::Low
        )));
    }

    #[test]
    fn epd4in2b_v2_getbuffer_polarity_inks_clear_bits_both_channels() {
        let mut frame = dual_frame();
        frame.set(Channel::Black, 1, 0, true).unwrap(); // frame 0x40
        frame.set(Channel::Red, 2, 0, true).unwrap(); // frame 0x20
        let black = wire_image(&frame, Channel::Black).unwrap();
        let red = wire_image(&frame, Channel::Red).unwrap();
        // Wire buffer starts 0xFF, ink clears bits -> black 0xBF, red 0xDF.
        assert_eq!(black[0], 0xBF);
        assert_eq!(red[0], 0xDF);
        assert_eq!(black.len(), 400 / 8 * 300);

        let mut drv = Epd4in2bV2::new(NoopHal::new());
        drv.full_refresh(&frame).unwrap();
        assert_eq!(drv.hal().data_after_all(0x10)[0][0], 0xBF);
        assert_eq!(drv.hal().data_after_all(0x13)[0][0], 0xDF);
    }
}
