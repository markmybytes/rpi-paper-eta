//! Hardware abstraction for the seed drivers: the only surface that touches
//! pins/SPI. `NoopHal` records the exact command/data stream so v1 command
//! parity is executable on the host; `panel::spi::SpiHal` (Linux) is the real
//! rppal implementation.

use crate::panel::PanelError;

/// Which pin level means "panel busy" in a driver's v1 `ReadBusy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyLevel {
    High,
    Low,
}

/// Per-driver busy-wait shape, ported from v1 `ReadBusy`:
/// - `busy_level`: sampled level that means busy;
/// - `poll_command`: command re-issued around samples (v1 `0x71` `GET_STATUS`);
/// - `poll_delay_ms`: delay between samples;
/// - `timeout_ms`: upper bound before [`PanelError::BusyTimeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyPolicy {
    pub busy_level: BusyLevel,
    pub poll_command: Option<u8>,
    pub poll_delay_ms: u16,
    pub timeout_ms: u32,
}

/// Hardware abstraction: pins + SPI + timing only. Every method is fallible
/// so a real backend can surface I/O failures without panicking.
pub trait Hal {
    /// v1 `reset()`: RST high 200 ms, low `low_ms`, high 200 ms.
    ///
    /// # Errors
    /// Backend pin failures.
    fn reset(&mut self, low_ms: u16) -> Result<(), PanelError>;
    /// Send one command byte (DC low, one CS-framed transfer).
    ///
    /// # Errors
    /// Backend SPI/GPIO failures.
    fn command(&mut self, byte: u8) -> Result<(), PanelError>;
    /// Send data bytes under one CS frame (DC high).
    ///
    /// # Errors
    /// Backend SPI/GPIO failures.
    fn data(&mut self, bytes: &[u8]) -> Result<(), PanelError>;
    /// Wait until the busy pin releases, honouring the driver's v1 policy.
    ///
    /// # Errors
    /// [`PanelError::BusyTimeout`] or backend I/O failures.
    fn busy_wait(&mut self, policy: BusyPolicy) -> Result<(), PanelError>;
    /// Sleep `ms` milliseconds.
    ///
    /// # Errors
    /// Backend timing failures (never on real implementations).
    fn delay_ms(&mut self, ms: u16) -> Result<(), PanelError>;
}

/// One recorded HAL interaction (`NoopHal` test trace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HalEvent {
    Reset { low_ms: u16 },
    Command(u8),
    Data(Vec<u8>),
    BusyWait(BusyPolicy),
    Delay(u16),
}

/// Recording HAL for host tests: captures commands/data and is always ready
/// (busy pin already released). No hardware, no timing.
#[derive(Debug, Default, Clone)]
pub struct NoopHal {
    events: Vec<HalEvent>,
}

impl NoopHal {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every recorded event in order.
    #[must_use]
    pub fn events(&self) -> &[HalEvent] {
        &self.events
    }

    /// Recorded command bytes in order (includes `ReadBusy` poll commands,
    /// exactly as v1 `send_command` would have put them on the wire).
    #[must_use]
    pub fn commands(&self) -> Vec<u8> {
        self.events
            .iter()
            .filter_map(|ev| match ev {
                HalEvent::Command(byte) => Some(*byte),
                _ => None,
            })
            .collect()
    }

    /// All recorded data bytes concatenated in order.
    #[must_use]
    pub fn data_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for ev in &self.events {
            if let HalEvent::Data(bytes) = ev {
                out.extend_from_slice(bytes);
            }
        }
        out
    }

    /// Data bytes sent after every occurrence of `command`, up to the next
    /// command/reset. Each occurrence yields one block.
    #[must_use]
    pub fn data_after_all(&self, command: u8) -> Vec<Vec<u8>> {
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut current: Option<Vec<u8>> = None;
        for ev in &self.events {
            match ev {
                HalEvent::Command(byte) => {
                    if let Some(block) = current.take() {
                        blocks.push(block);
                    }
                    if *byte == command {
                        current = Some(Vec::new());
                    }
                }
                HalEvent::Reset { .. } => {
                    if let Some(block) = current.take() {
                        blocks.push(block);
                    }
                }
                HalEvent::Data(bytes) => {
                    if let Some(block) = current.as_mut() {
                        block.extend_from_slice(bytes);
                    }
                }
                HalEvent::BusyWait(_) | HalEvent::Delay(_) => {}
            }
        }
        if let Some(block) = current.take() {
            blocks.push(block);
        }
        blocks
    }
}

impl Hal for NoopHal {
    fn reset(&mut self, low_ms: u16) -> Result<(), PanelError> {
        self.events.push(HalEvent::Reset { low_ms });
        Ok(())
    }

    fn command(&mut self, byte: u8) -> Result<(), PanelError> {
        self.events.push(HalEvent::Command(byte));
        Ok(())
    }

    fn data(&mut self, bytes: &[u8]) -> Result<(), PanelError> {
        self.events.push(HalEvent::Data(bytes.to_vec()));
        Ok(())
    }

    fn busy_wait(&mut self, policy: BusyPolicy) -> Result<(), PanelError> {
        // v1 polled drivers re-issue GET_STATUS (0x71) before sampling.
        if let Some(cmd) = policy.poll_command {
            self.events.push(HalEvent::Command(cmd));
        }
        self.events.push(HalEvent::BusyWait(policy));
        Ok(())
    }

    fn delay_ms(&mut self, ms: u16) -> Result<(), PanelError> {
        self.events.push(HalEvent::Delay(ms));
        Ok(())
    }
}
