//! CTB processor (bound synthesis 1..n, no positional zip of stop order).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, error_row, parse_ts_seconds, secs_to_minutes_clamped,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize a Citybus `eta` payload into `Eta` rows.
///
/// Ported v1 rules: filter rows by direction letter only (never zip with a
/// stop list — CTB stop order is garbage); empty `eta` is a scheduled row;
/// `service_type` is synthesized per bound ("1" outbound, "2" inbound).
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_ctb(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("ctb: expected object".into()))?;
    let generated = obj
        .get("generated_timestamp")
        .and_then(Value::as_str)
        .ok_or_else(|| ProcessorError::InvalidPayload("ctb: missing generated_timestamp".into()))?;
    let svc = query.direction.gmb_route_seq().to_string();

    let Some(data) = obj.get("data") else {
        return Ok(vec![error_row(
            Transport::Ctb,
            &svc,
            EtaError::ApiError {
                message: "missing data".into(),
            },
        )]);
    };
    if data.is_null() {
        return Ok(vec![error_row(
            Transport::Ctb,
            &svc,
            EtaError::ApiError {
                message: "missing data".into(),
            },
        )]);
    }
    let rows = data
        .as_array()
        .ok_or_else(|| ProcessorError::InvalidPayload("ctb: data not array".into()))?;
    if rows.is_empty() {
        return Ok(vec![error_row(Transport::Ctb, &svc, EtaError::Empty)]);
    }

    let dir = query.direction.letter();
    let mut out = Vec::new();
    for row in rows {
        if row.get("dir").and_then(Value::as_str) != Some(dir) {
            continue;
        }
        let rmk_en = row.get("rmk_en").and_then(Value::as_str).unwrap_or("");
        let rmk_tc = row.get("rmk_tc").and_then(Value::as_str).unwrap_or("");
        let remark = if rmk_en.is_empty() { rmk_tc } else { rmk_en };
        let eta = row
            .get("eta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(eta) = eta else {
            // v1: empty eta is a scheduled/untimed row (e.g. KMB service window).
            out.push(Eta {
                transport: Transport::Ctb,
                service_type: svc.clone(),
                minutes: None,
                clock: None,
                extras: if remark.is_empty() {
                    None
                } else {
                    Some(remark.to_string())
                },
                is_scheduled: true,
                is_arriving: false,
                error: None,
            });
            continue;
        };
        let (Some(eta_sec), Some(gen_sec)) = (parse_ts_seconds(eta), parse_ts_seconds(generated))
        else {
            return Err(ProcessorError::InvalidPayload(format!(
                "ctb: unparseable timestamp {eta}"
            )));
        };
        let diff = eta_sec - gen_sec;
        out.push(Eta {
            transport: Transport::Ctb,
            service_type: svc.clone(),
            minutes: Some(secs_to_minutes_clamped(diff)),
            clock: clock_hhmm(eta),
            extras: if remark.is_empty() {
                None
            } else {
                Some(remark.to_string())
            },
            is_scheduled: false,
            is_arriving: diff < 60,
            error: None,
        });
    }
    if out.is_empty() {
        return Ok(vec![error_row(Transport::Ctb, &svc, EtaError::Empty)]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::processors::Direction;
    use serde_json::json;

    fn query(direction: Direction) -> EtaQuery {
        EtaQuery {
            route: "1".into(),
            stop: "001027".into(),
            direction,
            service_type: String::new(),
            stop_seq: None,
            circular: false,
        }
    }

    #[test]
    fn no_positional_zip_and_bound_synthesis() {
        // Rows intentionally out of stop order with duplicate/garbage seq values:
        // matching is by dir only and payload rows pass through untouched.
        let p = json!({
            "generated_timestamp": "2026-12-22T22:00:00+08:00",
            "data": [
                {"dir": "O", "seq": 99, "eta": "2026-12-22T22:05:00+08:00", "rmk_en": ""},
                {"dir": "I", "seq": 1, "eta": "2026-12-22T22:07:00+08:00", "rmk_en": ""},
                {"dir": "O", "seq": 3, "eta": "", "rmk_en": "Scheduled"},
                {"dir": "O", "seq": 1, "eta": "2026-12-22T22:10:00+08:00", "rmk_en": ""},
            ],
        });
        let out = process_ctb(&p, &query(Direction::Outbound)).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].service_type, "1");
        assert_eq!(out[0].minutes, Some(5));
        assert!(out[1].is_scheduled);
        assert_eq!(out[1].minutes, None);
        assert_eq!(out[1].extras.as_deref(), Some("Scheduled"));
        assert_eq!(out[2].minutes, Some(10));

        let inbound = process_ctb(&p, &query(Direction::Inbound)).unwrap();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].service_type, "2");
        assert_eq!(inbound[0].minutes, Some(7));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/ctb/eta_stop_001027_route_1.json"
        ))
        .unwrap();
        let etas = process_ctb(&payload, &query(Direction::Outbound)).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::Ctb,
                service_type: "1".into(),
                minutes: Some(2),
                clock: Some("22:05".into()),
                extras: None,
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::Ctb,
                service_type: "1".into(),
                minutes: Some(27),
                clock: Some("22:30".into()),
                extras: None,
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::Ctb,
                service_type: "1".into(),
                minutes: Some(47),
                clock: Some("22:50".into()),
                extras: None,
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
