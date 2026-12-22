//! `GMB` processor (`stop_seq` == seq+1, 1-indexed; description-based variants).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, error_row, field_string, secs_to_minutes_clamped,
    service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

fn is_scheduled_remark(row: &Value) -> bool {
    let en = row.get("remarks_en").and_then(Value::as_str).unwrap_or("");
    let tc = row.get("remarks_tc").and_then(Value::as_str).unwrap_or("");
    let sc = row.get("remarks_sc").and_then(Value::as_str).unwrap_or("");
    en == "Scheduled" || tc == "未開出" || sc == "未开出"
}

fn remark_of(row: &Value) -> Option<String> {
    let en = row.get("remarks_en").and_then(Value::as_str).unwrap_or("");
    let tc = row.get("remarks_tc").and_then(Value::as_str).unwrap_or("");
    let text = if en.is_empty() { tc } else { en };
    (!text.is_empty()).then(|| text.to_string())
}

fn push_eta(out: &mut Vec<Eta>, row: &Value, svc: &str) {
    let diff = row.get("diff").and_then(Value::as_i64).unwrap_or(0);
    let clock = row
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(clock_hhmm);
    out.push(Eta {
        transport: Transport::Gmb,
        service_type: svc.to_string(),
        minutes: Some(secs_to_minutes_clamped(diff.saturating_mul(60))),
        clock,
        extras: remark_of(row),
        is_scheduled: is_scheduled_remark(row),
        is_arriving: diff <= 0,
        error: None,
    });
}

/// Normalize a GMB `eta/route-stop` payload into `Eta` rows.
///
/// Accepts both response shapes: query-by-sequence (`data` object) and
/// query-by-stop-id (`data` array of occurrences, filtered by
/// `route_seq`/`stop_seq == query.stop_seq + 1`). `diff` is minutes;
/// `remarks_*` "Scheduled"/"未開出" marks a scheduled row.
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_gmb(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("gmb: expected object".into()))?;
    let svc = service_type_or(query, "1");
    let Some(data) = obj.get("data") else {
        return Ok(vec![error_row(Transport::Gmb, &svc, EtaError::Empty)]);
    };

    let entry = if let Some(array) = data.as_array() {
        let route_seq = i64::from(query.direction.gmb_route_seq());
        let Some(stop_seq) = query.stop_seq else {
            return Err(ProcessorError::InvalidPayload(
                "gmb: stop_seq required for array payload".into(),
            ));
        };
        let target = i64::from(stop_seq) + 1;
        array
            .iter()
            .find(|row| {
                row.get("route_seq").and_then(Value::as_i64) == Some(route_seq)
                    && row.get("stop_seq").and_then(Value::as_i64) == Some(target)
            })
            .ok_or_else(|| ProcessorError::InvalidPayload("gmb: no matching stop".into()))?
    } else if data.is_object() {
        data
    } else {
        return Ok(vec![error_row(Transport::Gmb, &svc, EtaError::Empty)]);
    };

    if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
        let message = field_string(entry, "description_en")
            .or_else(|| field_string(entry, "description_tc"))
            .unwrap_or_else(|| "ETA unavailable".into());
        return Ok(vec![error_row(
            Transport::Gmb,
            &svc,
            EtaError::ApiError { message },
        )]);
    }

    let mut out = Vec::new();
    if let Some(rows) = entry.get("eta").and_then(Value::as_array) {
        for row in rows {
            push_eta(&mut out, row, &svc);
        }
    }
    if out.is_empty() {
        return Ok(vec![error_row(Transport::Gmb, &svc, EtaError::Empty)]);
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
            route: "1".into(),
            stop: "20014490".into(),
            direction: Direction::Outbound,
            service_type: "1".into(),
            stop_seq: Some(1),
            circular: false,
        }
    }

    #[test]
    fn stop_seq_is_one_indexed_in_array_shape() {
        let p = json!({
            "generated_timestamp": "2026-12-22T22:00:00+08:00",
            "data": [
                {"route_seq": 1, "stop_seq": 1, "enabled": true,
                 "eta": [{"diff": 99, "timestamp": "2026-12-22T23:00:00+08:00", "remarks_en": null}]},
                {"route_seq": 1, "stop_seq": 2, "enabled": true,
                 "eta": [{"diff": 4, "timestamp": "2026-12-22T22:04:00+08:00", "remarks_en": null}]},
                {"route_seq": 2, "stop_seq": 2, "enabled": true,
                 "eta": [{"diff": 7, "timestamp": "2026-12-22T22:07:00+08:00", "remarks_en": null}]}
            ]
        });
        let out = process_gmb(&p, &query()).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].minutes, Some(4));
        assert_eq!(out[0].service_type, "1");
    }

    #[test]
    fn scheduled_remark_and_disabled_flag() {
        let p = json!({
            "generated_timestamp": "2026-12-22T22:00:00+08:00",
            "data": {
                "enabled": true,
                "eta": [
                    {"diff": 5, "timestamp": "2026-12-22T22:05:00+08:00",
                     "remarks_en": "Scheduled", "remarks_tc": "未開出"},
                    {"diff": -1, "timestamp": "2026-12-22T21:59:00+08:00",
                     "remarks_en": null, "remarks_tc": null}
                ]
            }
        });
        let out = process_gmb(&p, &query()).unwrap();
        assert!(out[0].is_scheduled);
        assert_eq!(out[0].extras.as_deref(), Some("Scheduled"));
        assert_eq!(out[1].minutes, Some(0));
        assert!(out[1].is_arriving);
        assert!(!out[1].is_scheduled);

        let disabled = json!({
            "data": {"enabled": false, "description_en": "No ETA"}
        });
        assert!(matches!(
            process_gmb(&disabled, &query()).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/gmb/eta_route_2006408_seq_1_stop_2.json"
        ))
        .unwrap();
        let etas = process_gmb(&payload, &query()).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::Gmb,
                service_type: "1".into(),
                minutes: Some(0),
                clock: Some("22:02".into()),
                extras: None,
                is_scheduled: false,
                is_arriving: true,
                error: None,
            },
            Eta {
                transport: Transport::Gmb,
                service_type: "1".into(),
                minutes: Some(15),
                clock: Some("22:17".into()),
                extras: Some("Scheduled".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::Gmb,
                service_type: "1".into(),
                minutes: Some(27),
                clock: Some("22:29".into()),
                extras: Some("Scheduled".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
