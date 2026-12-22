//! `PanelDescriptor` + compiled-in seed registry (plan T0.2, spec §5).
//!
//! # T0.1/T0.2 descriptor spike report — data vs hook (honest split)
//!
//! | driver        | geometry  | channels | partial | verdict                |
//! |---------------|-----------|----------|---------|------------------------|
//! | epd1in54      | 200x200   | black    | no      | data (SSD16xx-class)   |
//! | `epd1in54_V2`   | 200x200   | black    | yes     | data (WF tables);      |
//! |               |           |          |         | needs prev frame —     |
//! |               |           |          |         | corrected post-freeze   |
//! |               |           |          |         | 2026-12-22 (rework note |
//! |               |           |          |         | below, M3 T3.1)         |
//! | epd3in7       | 480x280   | black    | no*     | **hook** (mode regs +  |
//! |               |           |          |         | 4-gray LUTs; v1 partial |
//! |               |           |          |         | is implemented but      |
//! |               |           |          |         | advertised only after   |
//! |               |           |          |         | hardware verification)  |
//! | epd1in02      | 80x128    | black    | yes     | **hook** (Pervasive-   |
//! |               |           |          |         | style waveform quirks, |
//! |               |           |          |         | full/partial LUT regs) |
//! | `epd4in2b_V2`   | 400x300   | black+red | no     | data (SSD16xx-class)   |
//!
//! \* epd3in7 partial exists in v1 only via 4-gray mode juggling; v2 keeps
//! it non-partial until hardware says otherwise.
//!
//! Data-driven drivers are fully expressible as descriptor tables; the two
//! hook drivers keep a Rust `RefreshStrategy` code hook (trait lands in M3
//! T3.1 — this module only pins the enum so the split is visible at the
//! type level today).
//!
//! Board wiring (from v1 epdconfig, Waveshare HAT, identical across the
//! seed set): RST 17, DC 25, CS 8, BUSY 24, PWR 18; SPI bus 0 device 0,
//! 4 MHz, mode 0.

use super::frame::Channel;

/// Newtype: panel identity in config.toml `[panel] id = "..."`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PanelId(pub String);

impl std::fmt::Display for PanelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// GPIO pin assignment (BCM numbering, Waveshare HAT standard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelPins {
    pub reset: u8,
    pub dc: u8,
    pub cs: u8,
    pub busy: u8,
    pub power: u8,
}

/// Standard HAT wiring shared by every seed driver.
pub const HAT_PINS: PanelPins = PanelPins {
    reset: 17,
    dc: 25,
    cs: 8,
    busy: 24,
    power: 18,
};

/// Whether this model can do partial refresh, and what kind (spec §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PartialCapability {
    /// Full refresh only.
    None,
    /// Partial refresh with panel-native RAM windows (epd1in02-style:
    /// previous + new frame both supplied).
    RamWindow { needs_previous_frame: bool },
}

/// How the descriptor is realized by the panel runtime (see spike report
/// above). The M3 `RefreshStrategy` trait hook exists only for
/// [`RefreshStrategy::HookDriven`] drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Strategy {
    /// Pure descriptor data: command sequences + LUT tables suffice
    /// (SSD16xx-class).
    DataDriven,
    /// Needs the per-model code hook (waveform quirks / mode registers).
    HookDriven,
}

/// Compiled-in panel descriptor (spec §5).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PanelDescriptor {
    pub id: PanelId,
    pub width: u16,
    pub height: u16,
    /// Channel set, storage order (black first).
    pub channels: Vec<Channel>,
    pub pins: PanelPins,
    /// SPI max speed in Hz (mode 0, bus 0 dev 0 assumed).
    pub spi_speed_hz: u32,
    pub partial: PartialCapability,
    pub strategy: Strategy,
}

use std::sync::LazyLock;

/// The 5 seed drivers ported from v1 (spec §5); the 52 dead v1 drivers are
/// deliberately not carried.
#[must_use]
pub fn seed_registry() -> &'static [PanelDescriptor] {
    use Channel::Black;
    use PartialCapability::{None as NoPartial, RamWindow};
    use Strategy::{DataDriven, HookDriven};

    static REGISTRY: LazyLock<Vec<PanelDescriptor>> = LazyLock::new(|| {
        vec![
            PanelDescriptor {
                id: PanelId("epd1in54".into()),
                width: 200,
                height: 200,
                channels: vec![Black],
                pins: HAT_PINS,
                spi_speed_hz: 4_000_000,
                partial: NoPartial,
                strategy: DataDriven,
            },
            PanelDescriptor {
                id: PanelId("epd1in54_V2".into()),
                width: 200,
                height: 200,
                channels: vec![Black],
                pins: HAT_PINS,
                spi_speed_hz: 4_000_000,
                partial: RamWindow {
                    needs_previous_frame: false,
                },
                strategy: DataDriven,
            },
            PanelDescriptor {
                id: PanelId("epd3in7".into()),
                width: 480,
                height: 280,
                channels: vec![Black],
                pins: HAT_PINS,
                spi_speed_hz: 4_000_000,
                partial: NoPartial, // *see spike report footnote
                strategy: HookDriven,
            },
            PanelDescriptor {
                id: PanelId("epd1in02".into()),
                width: 80,
                height: 128,
                channels: vec![Black],
                pins: HAT_PINS,
                spi_speed_hz: 4_000_000,
                partial: RamWindow {
                    needs_previous_frame: true,
                },
                strategy: HookDriven,
            },
            PanelDescriptor {
                id: PanelId("epd4in2b_V2".into()),
                width: 400,
                height: 300,
                channels: vec![Black, Channel::Red],
                pins: HAT_PINS,
                spi_speed_hz: 4_000_000,
                partial: NoPartial,
                strategy: DataDriven,
            },
        ]
    });
    &REGISTRY
}

/// Look up a descriptor by config id. Unknown id is a clean load error
/// (spec §8), never a default guess.
#[must_use]
pub fn find_panel(id: &str) -> Option<&'static PanelDescriptor> {
    seed_registry().iter().find(|d| d.id.0 == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_registry_is_the_parity_five() {
        let ids: Vec<String> = seed_registry().iter().map(|d| d.id.0.clone()).collect();
        assert_eq!(
            ids,
            [
                "epd1in54",
                "epd1in54_V2",
                "epd3in7",
                "epd1in02",
                "epd4in2b_V2"
            ]
        );
    }

    #[test]
    fn registry_matches_spike_report_split() {
        // The doc table above, executable:
        let get = |id: &str| find_panel(id).unwrap();
        assert_eq!(get("epd1in54").strategy, Strategy::DataDriven);
        assert_eq!(get("epd1in54_V2").strategy, Strategy::DataDriven);
        assert_eq!(get("epd4in2b_V2").strategy, Strategy::DataDriven);
        assert_eq!(get("epd3in7").strategy, Strategy::HookDriven);
        assert_eq!(get("epd1in02").strategy, Strategy::HookDriven);
        // epd1in02 partial needs the previous frame (v1 DisplayPartial semantics)
        assert!(matches!(
            get("epd1in02").partial,
            PartialCapability::RamWindow {
                needs_previous_frame: true
            }
        ));
        // only the 4in2b is dual-channel
        assert_eq!(get("epd4in2b_V2").channels.len(), 2);
    }

    #[test]
    fn unknown_panel_id_is_none() {
        assert!(find_panel("epd42wowlol").is_none());
    }
}
