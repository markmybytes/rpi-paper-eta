//! `MarDep` cross-boundary ferry arrivals processor.

use super::{EtaQuery, ProcessorError, clock_hhmm, error_row, service_type_or};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize a `MarDep` arrivals payload into `Eta` rows.
///
/// Query mapping: `route` filters `origin_en`/`origin_tc` (empty = all),
/// `stop` filters `berth` (empty = all). The payload is a schedule with no
/// in-band reference timestamp, so `minutes` stays `None` and `clock` is the
/// scheduled arrival time; every row is `is_scheduled`.
///
/// `shortcut:` `MarDep` feed has no generated timestamp, so no minutes-to-go,
/// upgrade if upstream adds one (spec §7 minimum fetch interval 300 s covers
/// the staleness side).
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] when the payload is not an array.
pub fn process_mardep(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let rows = payload
        .as_array()
        .ok_or_else(|| ProcessorError::InvalidPayload("mardep: expected array".into()))?;
    let default_svc = service_type_or(query, "mardep");
    let mut out = Vec::new();
    for row in rows {
        let origin_en = row.get("origin_en").and_then(Value::as_str).unwrap_or("");
        let origin_tc = row.get("origin_tc").and_then(Value::as_str).unwrap_or("");
        if !query.route.is_empty() {
            let needle = query.route.to_lowercase();
            if !origin_en.to_lowercase().contains(&needle) && origin_tc != query.route {
                continue;
            }
        }
        let berth = row.get("berth").and_then(Value::as_str).unwrap_or("");
        if !query.stop.is_empty() && berth != query.stop {
            continue;
        }
        let time = row.get("time").and_then(Value::as_str).unwrap_or("");
        let status_en = row.get("status_en").and_then(Value::as_str).unwrap_or("");
        let operator_en = row.get("operator_en").and_then(Value::as_str).unwrap_or("");
        let service_type = if operator_en.is_empty() {
            default_svc.clone()
        } else {
            operator_en.to_string()
        };
        out.push(Eta {
            transport: Transport::MarDep,
            service_type,
            minutes: None,
            clock: clock_hhmm(time),
            extras: Some(format!(
                "origin={origin_en},berth={berth},status={status_en}"
            )),
            is_scheduled: true,
            is_arriving: status_en == "ARRIVED",
            error: None,
        });
    }
    if out.is_empty() {
        return Ok(vec![error_row(
            Transport::MarDep,
            &default_svc,
            EtaError::Empty,
        )]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::processors::Direction;
    use serde_json::json;

    fn query() -> EtaQuery {
        EtaQuery {
            route: "MACAO".into(),
            stop: "2".into(),
            direction: Direction::Outbound,
            service_type: String::new(),
            stop_seq: None,
            circular: false,
        }
    }

    #[test]
    fn filters_origin_and_berth_and_flags_status() {
        let p = json!([
            {"time": "2026-12-22 22:00", "origin_en": "MACAO", "origin_tc": "澳門",
             "operator_en": "TURBOJET", "berth": "2", "status_en": "ARRIVED"},
            {"time": "2026-12-22 22:30", "origin_en": "MACAO (TAIPA)", "origin_tc": "澳門氹仔",
             "operator_en": "COTAI WATER JET", "berth": "8", "status_en": ""},
            {"time": "2026-12-22 23:00", "origin_en": "MACAO", "origin_tc": "澳門",
             "operator_en": "TURBOJET", "berth": "2", "status_en": ""}
        ]);
        let out = process_mardep(&p, &query()).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].is_scheduled);
        assert!(out[0].is_arriving);
        assert!(!out[1].is_arriving);
        assert_eq!(out[0].service_type, "TURBOJET");
        assert_eq!(out[0].clock.as_deref(), Some("22:00"));
        assert_eq!(out[0].minutes, None);
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/mardep/arrivals_terminal_2.json"
        ))
        .unwrap();
        let etas = process_mardep(&payload, &query()).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::MarDep,
                service_type: "TURBOJET".into(),
                minutes: None,
                clock: Some("19:00".into()),
                extras: Some("origin=MACAO,berth=2,status=ARRIVED".into()),
                is_scheduled: true,
                is_arriving: true,
                error: None,
            },
            Eta {
                transport: Transport::MarDep,
                service_type: "TURBOJET".into(),
                minutes: None,
                clock: Some("22:00".into()),
                extras: Some("origin=MACAO,berth=2,status=".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::MarDep,
                service_type: "TURBOJET".into(),
                minutes: None,
                clock: Some("23:00".into()),
                extras: Some("origin=MACAO,berth=2,status=".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
