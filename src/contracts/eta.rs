//! Shared ETA row + provider identity (plan T0.2, spec §7).
//!
//! The processor contract: every per-company normalizer outputs [`Eta`]
//! rows; renderers and the web UI never see provider JSON again.

use std::fmt;

/// Data source company. Exhaustive — adding a provider is a compile-time
/// event, not a runtime string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Transport {
    Kmb, // KMB + LWB (service_type disambiguates)
    Ctb,
    Nlb,
    Gmb,
    MtrHeavy,
    MtrLrt,
    MtrBus,
    MarDep, // cross-boundary ferry arrivals (ferry *display* providers excluded)
}

impl Transport {
    pub const ALL: &'static [Transport] = &[
        Transport::Kmb,
        Transport::Ctb,
        Transport::Nlb,
        Transport::Gmb,
        Transport::MtrHeavy,
        Transport::MtrLrt,
        Transport::MtrBus,
        Transport::MarDep,
    ];

    /// Spec §7: per-provider minimum fetch interval (seconds) — both cache
    /// floor and dedupe reference. NLB 30, `MarDep` 300, MTR 10, KMB 300,
    /// CTB 45, GMB behavior-default (60). Arms stay per-provider even where
    /// values coincide: the table is the documentation of record.
    #[allow(clippy::match_same_arms)]
    #[must_use]
    pub fn min_fetch_interval(self) -> std::time::Duration {
        use std::time::Duration;
        let secs = match self {
            Transport::Nlb => 30,
            Transport::MarDep => 300,
            Transport::MtrHeavy | Transport::MtrLrt | Transport::MtrBus => 10,
            Transport::Kmb => 300,
            Transport::Ctb => 45,
            Transport::Gmb => 60,
        };
        Duration::from_secs(secs)
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Transport::Kmb => "kmb",
            Transport::Ctb => "ctb",
            Transport::Nlb => "nlb",
            Transport::Gmb => "gmb",
            Transport::MtrHeavy => "mtr",
            Transport::MtrLrt => "lrt",
            Transport::MtrBus => "mtrbus",
            Transport::MarDep => "mardep",
        };
        f.write_str(s)
    }
}

/// Bilingual error taxonomy (ported v1 semantics). `en`/`zh` labels are
/// static so the render layer can localize without a lookup table.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EtaError {
    /// Upstream answered but the payload was unusable (`api-error`).
    ApiError { message: String },
    /// Feed answered with no rows for this stop (`empty`).
    Empty,
    /// End of service (`eos`).
    Eos,
    /// Special-service effect rows (`ss-effect`).
    SsEffect,
}

impl EtaError {
    /// Bilingual labels: `(en, zh_Hant)`.
    #[must_use]
    pub fn labels(&self) -> (&'static str, &'static str) {
        match self {
            EtaError::ApiError { .. } => ("API error", "系統錯誤"),
            EtaError::Empty => ("No upcoming departures", "暫無班次"),
            EtaError::Eos => ("End of service", "尾班車已過"),
            EtaError::SsEffect => ("Special service", "特別班次"),
        }
    }
}

impl fmt::Display for EtaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.labels().0)
    }
}

impl std::error::Error for EtaError {}

/// ETA display format (spec §6): `absolute` clock time, `relative`
/// minutes-to-go, `mixed` both. Also selects the canonical template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EtaFormat {
    Absolute,
    Relative,
    Mixed,
}

impl fmt::Display for EtaFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EtaFormat::Absolute => "absolute",
            EtaFormat::Relative => "relative",
            EtaFormat::Mixed => "mixed",
        })
    }
}

/// One normalized ETA row. `minutes` is clamped non-negative at the
/// processor ("arriving" at <= 0); `clock` is the display-ready "HH:MM"
/// string the upstream provided (already locale-free).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Eta {
    pub transport: Transport,
    /// Opaque per-agency string (KMB 2+ = special departures; NLB bitmask;
    /// GMB description-based; CTB synthesized 1..n). Never parsed (spec §3).
    pub service_type: String,
    pub minutes: Option<u32>,
    pub clock: Option<String>,
    /// e.g. NLB `routeVariantName` — drives inversion in mixed layouts.
    pub extras: Option<String>,
    /// Scheduled row inside a realtime feed (NLB `departed`/`noGPS`,
    /// LRT sentinel 108000): renderers may style differently.
    pub is_scheduled: bool,
    /// Arriving now (minutes clamped to 0 or upstream "arriving").
    pub is_arriving: bool,
    pub error: Option<EtaError>,
}

impl Eta {
    /// Convenience for processors: an arriving realtime row.
    #[must_use]
    pub fn arriving(transport: Transport, service_type: impl Into<String>) -> Self {
        Self {
            transport,
            service_type: service_type.into(),
            minutes: Some(0),
            clock: None,
            extras: None,
            is_scheduled: false,
            is_arriving: true,
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_table_matches_spec() {
        assert_eq!(Transport::Nlb.min_fetch_interval().as_secs(), 30);
        assert_eq!(Transport::MarDep.min_fetch_interval().as_secs(), 300);
        assert_eq!(Transport::MtrBus.min_fetch_interval().as_secs(), 10);
        assert_eq!(Transport::Kmb.min_fetch_interval().as_secs(), 300);
        assert_eq!(Transport::Ctb.min_fetch_interval().as_secs(), 45);
        assert!(Transport::Gmb.min_fetch_interval().as_secs() >= 30); // behavior-default
    }

    #[test]
    fn eta_serde_golden_roundtrip() {
        let eta = Eta {
            transport: Transport::Kmb,
            service_type: "1".into(),
            minutes: Some(3),
            clock: Some("14:05".into()),
            extras: None,
            is_scheduled: false,
            is_arriving: false,
            error: Some(EtaError::ApiError {
                message: "boom".into(),
            }),
        };
        let json = serde_json::to_string(&eta).unwrap();
        assert_eq!(eta, serde_json::from_str(&json).unwrap());
        // exhaustive taxonomy: every variant round-trips
        for e in [
            EtaError::ApiError {
                message: "x".into(),
            },
            EtaError::Empty,
            EtaError::Eos,
            EtaError::SsEffect,
        ] {
            let j = serde_json::to_string(&e).unwrap();
            assert_eq!(e, serde_json::from_str(&j).unwrap());
        }
    }
}
