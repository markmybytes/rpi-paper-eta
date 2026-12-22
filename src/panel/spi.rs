#![cfg(target_os = "linux")]
//! rppal SPI/GPIO backend (T3.1, spec §5: spidev + gpio-cdev, no C
//! bindings). Linux-only — compiled out elsewhere so the host (windows)
//! and CI x86 lanes build without the dep. DRIVERS LANE owns this file.
//!
//! Pin map from v1 `epdconfig.py`: RST 17, DC 25, CS 8, BUSY 24, PWR 18;
//! SPI bus 0 device 0, 4 MHz, mode 0. CS is hardware CE0 (GPIO 8) driven by
//! the SPI peripheral via `SlaveSelect::Ss0`, so it is not claimed as a GPIO.

use std::thread;
use std::time::{Duration, Instant};

use rppal::gpio::{Gpio, InputPin, Level, OutputPin};
use rppal::spi::{Bus, Mode as SpiMode, SlaveSelect, Spi};

use crate::contracts::panel::PanelDescriptor;
use crate::panel::PanelError;
use crate::panel::drivers::hal::{BusyLevel, BusyPolicy, Hal};

fn io_err(e: impl std::fmt::Display) -> PanelError {
    PanelError::Io(e.to_string())
}

fn delay(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

/// Real [`Hal`] over rppal: one SPI0 device plus the four HAT GPIO pins that
/// stay under driver control (reset, DC, BUSY, power).
pub struct SpiHal {
    reset: OutputPin,
    dc: OutputPin,
    busy: InputPin,
    busy_pin_desc: String,
    _power: OutputPin,
    spi: Spi,
}

impl SpiHal {
    /// Open GPIOs + SPI0 for a seed descriptor (v1 `module_init` pins/SPI).
    ///
    /// # Errors
    /// [`PanelError::Io`] when GPIO/SPI acquisition fails.
    pub fn open(desc: &PanelDescriptor) -> Result<Self, PanelError> {
        let gpio = Gpio::new().map_err(io_err)?;
        let mut reset = gpio.get(desc.pins.reset).map_err(io_err)?.into_output();
        let dc = gpio.get(desc.pins.dc).map_err(io_err)?.into_output();
        let busy = gpio.get(desc.pins.busy).map_err(io_err)?.into_input();
        let mut power = gpio.get(desc.pins.power).map_err(io_err)?.into_output();
        // v1 epdconfig.module_init: PWR_PIN = 1; stays powered for sleep.
        power.set_high();
        reset.set_high();
        let spi = Spi::new(
            Bus::Spi0,
            SlaveSelect::Ss0,
            desc.spi_speed_hz,
            SpiMode::Mode0,
        )
        .map_err(io_err)?;
        Ok(Self {
            reset,
            dc,
            busy,
            busy_pin_desc: format!("GPIO{}", desc.pins.busy),
            _power: power,
            spi,
        })
    }
}

impl Hal for SpiHal {
    fn reset(&mut self, low_ms: u16) -> Result<(), PanelError> {
        self.reset.set_high();
        delay(200);
        self.reset.set_low();
        delay(u64::from(low_ms));
        self.reset.set_high();
        delay(200);
        Ok(())
    }

    fn command(&mut self, byte: u8) -> Result<(), PanelError> {
        self.dc.set_low();
        self.spi.write(&[byte]).map_err(io_err)?;
        Ok(())
    }

    fn data(&mut self, bytes: &[u8]) -> Result<(), PanelError> {
        self.dc.set_high();
        self.spi.write(bytes).map_err(io_err)?;
        Ok(())
    }

    fn busy_wait(&mut self, policy: BusyPolicy) -> Result<(), PanelError> {
        if let Some(cmd) = policy.poll_command {
            self.command(cmd)?;
        }
        let started = Instant::now();
        loop {
            let busy = matches!(
                (self.busy.read(), policy.busy_level),
                (Level::High, BusyLevel::High) | (Level::Low, BusyLevel::Low)
            );
            if !busy {
                return Ok(());
            }
            if started.elapsed() >= Duration::from_millis(u64::from(policy.timeout_ms)) {
                return Err(PanelError::BusyTimeout {
                    pin_desc: self.busy_pin_desc.clone(),
                });
            }
            if let Some(cmd) = policy.poll_command {
                self.command(cmd)?;
            }
            delay(u64::from(policy.poll_delay_ms));
        }
    }

    fn delay_ms(&mut self, ms: u16) -> Result<(), PanelError> {
        delay(u64::from(ms));
        Ok(())
    }
}
