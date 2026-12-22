//! Per-company processors (T1.3): 8 normalizers producing `contracts::eta::Eta`.
//!
//! Each processor is a pure function over recorded upstream JSON plus the
//! bookmark query — no network, no clock, no storage. Semantic upstream
//! conditions (`api-error`/`empty`/`eos`/`ss-effect`) are returned as a
//! single `Eta` row with `error` set; malformed payload structure is a
//! [`ProcessorError`].

pub mod ctb;
pub mod gmb;
pub mod kmb;
pub mod mardep;
pub mod mtr_bus;
pub mod mtr_heavy;
pub mod mtr_lrt;
pub mod nlb;

use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Structural payload failures (wrong shape / missing required timestamp).
/// Upstream semantic errors travel as `Eta.error`, not here.
#[derive(Debug, thiserror::Error)]
pub enum ProcessorError {
    /// Payload does not have the shape the processor expects.
    #[error("invalid upstream payload: {0}")]
    InvalidPayload(String),
}

/// Bookmark query context (spec §7 bookmark key minus locale).
#[derive(Debug, Clone, Default)]
pub struct EtaQuery {
    pub route: String,
    pub stop: String,
    pub direction: Direction,
    /// Opaque per-agency string; never parsed (spec §3).
    pub service_type: String,
    /// 0-based index into the provider's stop list (hkbus lore). KMB ETA
    /// `seq` is 1-based → matched as `stop_seq + 1`; GMB `stop_seq` is
    /// 1-based → matched as `stop_seq + 1`.
    pub stop_seq: Option<u32>,
    /// KMB circular routes match exact ETA `seq` instead of `stop_seq + 1`.
    pub circular: bool,
}

/// Route direction (inbound/outbound, v1 `Direction` enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Outbound,
    Inbound,
}

impl Direction {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "outbound" | "o" | "1" => Some(Self::Outbound),
            "inbound" | "i" | "2" => Some(Self::Inbound),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outbound => "outbound",
            Self::Inbound => "inbound",
        }
    }

    /// KMB/CTB payload direction letter.
    #[must_use]
    pub(crate) fn letter(self) -> &'static str {
        match self {
            Self::Outbound => "O",
            Self::Inbound => "I",
        }
    }

    /// GMB `route_seq` (1 = outbound, 2 = inbound).
    #[must_use]
    pub fn gmb_route_seq(self) -> u32 {
        match self {
            Self::Outbound => 1,
            Self::Inbound => 2,
        }
    }

    /// MTR heavy rail bound map ported from v1 (`inbound`→UP, `outbound`→DOWN).
    #[must_use]
    pub(crate) fn mtr_bound(self) -> &'static str {
        match self {
            Self::Inbound => "UP",
            Self::Outbound => "DOWN",
        }
    }
}

/// Seconds remainder to non-negative whole minutes ("arriving" at 0).
/// The negative clamp is the single spec §7 rule living in
/// `provider::clock::clamp_minutes`; this only adds the unit conversion.
pub(crate) fn secs_to_minutes_clamped(seconds: i64) -> u32 {
    crate::provider::clock::clamp_minutes(seconds.div_euclid(60))
}

/// Build the single error row for an upstream semantic condition.
pub(crate) fn error_row(transport: Transport, service_type: &str, error: EtaError) -> Eta {
    Eta {
        transport,
        service_type: service_type.to_string(),
        minutes: None,
        clock: None,
        extras: None,
        is_scheduled: false,
        is_arriving: false,
        error: Some(error),
    }
}

/// Query `service_type` when non-empty, else the provider default.
pub(crate) fn service_type_or(query: &EtaQuery, fallback: &str) -> String {
    if query.service_type.is_empty() {
        fallback.to_string()
    } else {
        query.service_type.clone()
    }
}

/// Parse HK-local timestamps (`YYYY-MM-DD[T ]HH:MM[:SS]`, `/` dates accepted,
/// fractional seconds and timezone suffix ignored) to seconds since epoch.
pub(crate) fn parse_ts_seconds(s: &str) -> Option<i64> {
    let (year, month, day, hour, minute, second) = parse_parts(s)?;
    Some(
        days_from_civil(year, month, day) * 86_400
            + i64::from(hour) * 3_600
            + i64::from(minute) * 60
            + i64::from(second),
    )
}

fn parse_parts(s: &str) -> Option<(i64, u32, u32, u32, u32, u32)> {
    let b = s.as_bytes();
    if b.len() < 16 {
        return None;
    }
    if (b[4] != b'-' && b[4] != b'/')
        || (b[7] != b'-' && b[7] != b'/')
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
    {
        return None;
    }
    let year = s.get(0..4)?.parse::<i64>().ok()?;
    let month = s.get(5..7)?.parse::<u32>().ok()?;
    let day = s.get(8..10)?.parse::<u32>().ok()?;
    let hour = s.get(11..13)?.parse::<u32>().ok()?;
    let minute = s.get(14..16)?.parse::<u32>().ok()?;
    let second = if b.len() >= 19 && b[16] == b':' {
        s.get(17..19)?.parse::<u32>().ok()?
    } else {
        0
    };
    Some((year, month, day, hour, minute, second))
}

/// Howard Hinnant's civil-date days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Display-ready `HH:MM` extracted from a timestamp string.
pub(crate) fn clock_hhmm(s: &str) -> Option<String> {
    let (_, _, _, hour, minute, _) = parse_parts(s)?;
    Some(format!("{hour:02}:{minute:02}"))
}

/// `HH:MM` = reference timestamp's clock plus minutes (wraps at midnight).
pub(crate) fn clock_plus_minutes(reference: &str, minutes: i64) -> Option<String> {
    let (_, _, _, hour, minute, _) = parse_parts(reference)?;
    let total = (i64::from(hour) * 60 + i64::from(minute) + minutes).rem_euclid(1440);
    Some(format!("{:02}:{:02}", total / 60, total % 60))
}

/// String or number field rendered as a string (upstream mixes both).
pub(crate) fn field_string(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_parsing_handles_variants() {
        let iso = parse_ts_seconds("2026-12-22T22:00:00+08:00").unwrap();
        let space = parse_ts_seconds("2026-12-22 22:00:00").unwrap();
        let slash = parse_ts_seconds("2026/12/22 22:00").unwrap();
        let frac = parse_ts_seconds("2026-12-22T22:00:00.943+08:00").unwrap();
        assert_eq!(iso, space);
        assert_eq!(space, slash);
        assert_eq!(slash, frac);
        assert_eq!(
            parse_ts_seconds("2026-12-22T22:01:30+08:00").unwrap() - iso,
            90
        );
    }

    #[test]
    fn clock_helpers() {
        assert_eq!(clock_hhmm("2026-12-22T22:05:00+08:00").unwrap(), "22:05");
        assert_eq!(clock_hhmm("2026/12/22 22:00").unwrap(), "22:00");
        assert_eq!(clock_plus_minutes("2026/12/22 23:50", 20).unwrap(), "00:10");
    }

    #[test]
    fn secs_to_minutes_clamped_never_negative() {
        assert_eq!(secs_to_minutes_clamped(-600), 0);
        assert_eq!(secs_to_minutes_clamped(0), 0);
        assert_eq!(secs_to_minutes_clamped(59), 0);
        assert_eq!(secs_to_minutes_clamped(60), 1);
        assert_eq!(secs_to_minutes_clamped(119), 1);
    }
}
