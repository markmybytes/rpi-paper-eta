//! SQLite data model types (plan T0.2, spec §9). First run starts with an
//! empty database; there is no migration path, so a schema change is a rebuild.
//!
//! These structs are the *storage contract*; the `storage` module maps them
//! to rows. `cron` is stored as the plain 5-field string and validated at
//! every parse boundary (config load, web save, schedule tick).

use super::eta::{EtaFormat, Transport};
use super::panel::PanelId;

/// Bookmark identity (spec §7): explicit, no merged route identity, no
/// cross-operator joins.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BookmarkKey {
    pub transport: Transport,
    pub route_no: String,
    pub direction: u8,
    /// Opaque per-agency string (spec §3).
    pub service_type: String,
    pub stop_id: String,
    pub locale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub group_id: Option<i64>,
    pub key: BookmarkKey,
    /// Sort position within the group.
    pub ordering: i64,
    pub enabled: bool,
    /// Unix seconds, set by storage.
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BookmarkGroup {
    pub id: i64,
    /// Unique name (spec §9).
    pub name: String,
}

/// Template identity: a canonical template id (`class.format`, e.g.
/// `wide.mixed`) or a per-panel override file. `None` = auto-resolve from
/// (panel aspect class, `eta_format`) (spec §9).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Layout {
    Auto,
    /// Canonical template id.
    Canonical {
        class: AspectClass,
        format: EtaFormat,
    },
    /// Per-panel override file `<storage>/templates/<panel>.<class>.<format>.css`.
    OverrideFile {
        panel: PanelId,
        class: AspectClass,
        format: EtaFormat,
    },
}

/// Panel aspect classes (spec §6): wide 1.5–2:1, square ~1:1, tall <0.7:1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AspectClass {
    Wide,
    Square,
    Tall,
}

impl std::fmt::Display for AspectClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AspectClass::Wide => "wide",
            AspectClass::Square => "square",
            AspectClass::Tall => "tall",
        })
    }
}

/// Resolve a panel's aspect class from its geometry (spec §6). Unmodeled
/// panels map to the nearest class.
#[must_use]
pub fn aspect_class(width: u16, height: u16) -> AspectClass {
    let ratio = f64::from(width) / f64::from(height);
    if ratio >= 1.5 {
        AspectClass::Wide
    } else if ratio < 0.7 {
        AspectClass::Tall
    } else {
        AspectClass::Square
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Schedule {
    pub id: i64,
    /// Plain 5-field cron string; parsed and validated at every boundary.
    pub cron: String,
    /// Human-readable display name for the schedule list / cron picker;
    /// `None` falls back to the cron string (M0 design review finding 3 —
    /// schema is created fresh on first run, so it lands now).
    pub name: Option<String>,
    pub group_id: Option<i64>,
    pub eta_format: EtaFormat,
    pub layout: Layout,
    pub is_partial: bool,
    /// Partial N-1 times then one full refresh to control ghosting (spec §5).
    pub partial_cycle: u32,
    pub enabled: bool,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

/// Refresh log row (spec §9: 120-row cap, trim-60 overflow on insert;
/// enforced by storage, not here).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RefreshLog {
    pub id: i64,
    /// Which schedule produced this tick — `None` for manual refreshes
    /// (M0 design review finding 7; spec §9 amended accordingly).
    pub schedule_id: Option<i64>,
    pub eta_format: EtaFormat,
    pub layout: String,
    pub is_partial: bool,
    pub error_message: Option<String>,
    pub created_at: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_classes_match_spec_boundaries() {
        // seed registry geometry lands where the spec says:
        assert_eq!(aspect_class(480, 280), AspectClass::Wide); // epd3in7 1.71
        assert_eq!(aspect_class(400, 300), AspectClass::Square); // epd4in2b 1.33
        assert_eq!(aspect_class(200, 200), AspectClass::Square); // epd1in54
        assert_eq!(aspect_class(80, 128), AspectClass::Tall); // epd1in02 0.625
        // boundaries: 1.5 -> wide, 0.7 -> square
        assert_eq!(aspect_class(300, 200), AspectClass::Wide);
        assert_eq!(aspect_class(140, 200), AspectClass::Square);
    }

    #[test]
    fn schedule_serde_golden_roundtrip() {
        let s = Schedule {
            id: 7,
            cron: "*/2 * * * *".into(),
            name: Some("Morning commute".into()),
            group_id: Some(3),
            eta_format: EtaFormat::Mixed,
            layout: Layout::Canonical {
                class: AspectClass::Wide,
                format: EtaFormat::Mixed,
            },
            is_partial: true,
            partial_cycle: 5,
            enabled: true,
            created_at: Some(1_760_000_000),
            updated_at: None,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(s, serde_json::from_str(&json).unwrap());

        let b = Bookmark {
            id: 1,
            group_id: None,
            key: BookmarkKey {
                transport: Transport::Kmb,
                route_no: "1A".into(),
                direction: 1,
                service_type: "1".into(),
                stop_id: "A1B2C3".into(),
                locale: "zh_Hant_HK".into(),
            },
            ordering: 0,
            enabled: true,
            created_at: None,
            updated_at: None,
        };
        let json = serde_json::to_string(&b).unwrap();
        assert_eq!(b, serde_json::from_str(&json).unwrap());

        let r = RefreshLog {
            id: 1,
            schedule_id: Some(7),
            eta_format: EtaFormat::Mixed,
            layout: "wide.mixed".into(),
            is_partial: true,
            error_message: None,
            created_at: None,
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(r, serde_json::from_str(&json).unwrap());
    }
}
