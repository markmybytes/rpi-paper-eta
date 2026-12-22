//! NLB processor (bitmask service variants, `routeVariantName` extras,
//! `departed`/`noGPS` scheduled flag).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, error_row, field_string, parse_ts_seconds,
    secs_to_minutes_clamped, service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize an NLB `estimatedArrivals` payload into `Eta` rows.
///
/// Ported v1 rules: `is_scheduled` is false only when `departed == 1` and
/// `noGPS == 1`; `routeVariantName` becomes `extras`; `service_type` is an
/// opaque bitmask string echoed from the query (never parsed).
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_nlb(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let svc = service_type_or(query, "1");
    let Some(obj) = payload.as_object() else {
        return Ok(vec![error_row(
            Transport::Nlb,
            &svc,
            EtaError::ApiError {
                message: "expected object".into(),
            },
        )]);
    };
    let Some(arrivals) = obj.get("estimatedArrivals").and_then(Value::as_array) else {
        return Ok(vec![error_row(Transport::Nlb, &svc, EtaError::Empty)]);
    };
    if arrivals.is_empty() {
        return Ok(vec![error_row(Transport::Nlb, &svc, EtaError::Empty)]);
    }
    let generated = obj
        .get("estimatedArrivals")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|row| row.get("generateTime"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("generateTime").and_then(Value::as_str));

    let mut out = Vec::new();
    for row in arrivals {
        let Some(time) = row.get("estimatedArrivalTime").and_then(Value::as_str) else {
            return Err(ProcessorError::InvalidPayload(
                "nlb: missing estimatedArrivalTime".into(),
            ));
        };
        let diff = match (generated, parse_ts_seconds(time)) {
            (Some(g), Some(t)) => parse_ts_seconds(g).map(|gs| t - gs),
            _ => None,
        };
        let departed = field_string(row, "departed").as_deref() == Some("1");
        let no_gps = field_string(row, "noGPS").as_deref() == Some("1");
        let variant = row
            .get("routeVariantName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        out.push(Eta {
            transport: Transport::Nlb,
            service_type: svc.clone(),
            minutes: diff.map(secs_to_minutes_clamped),
            clock: clock_hhmm(time),
            extras: variant.map(str::to_string),
            is_scheduled: !(departed && no_gps),
            is_arriving: diff.is_some_and(|d| d < 60),
            error: None,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::processors::Direction;
    use serde_json::json;

    fn query(service_type: &str) -> EtaQuery {
        EtaQuery {
            route: "1".into(),
            stop: "1".into(),
            direction: Direction::Outbound,
            service_type: service_type.into(),
            stop_seq: None,
            circular: false,
        }
    }

    fn payload(arrivals: &[Value]) -> Value {
        json!({
            "estimatedArrivals": arrivals,
            "message": "x"
        })
    }

    fn arrival(departed: i64, no_gps: i64, variant: &str) -> Value {
        json!({
            "estimatedArrivalTime": "2026-12-22 22:10:00",
            "routeVariantName": variant,
            "departed": departed,
            "noGPS": no_gps,
            "generateTime": "2026-12-22 22:00:00"
        })
    }

    #[test]
    fn scheduled_flag_requires_both_departed_and_nogps() {
        let p = payload(&[
            arrival(1, 1, "Via: A"),
            arrival(1, 0, "Via: B"),
            arrival(0, 0, ""),
        ]);
        let out = process_nlb(&p, &query("1")).unwrap();
        assert!(!out[0].is_scheduled);
        assert_eq!(out[0].extras.as_deref(), Some("Via: A"));
        assert!(out[1].is_scheduled);
        assert!(out[2].is_scheduled);
        assert_eq!(out[2].extras, None);
        assert_eq!(out[0].minutes, Some(10));
    }

    #[test]
    fn bitmask_service_type_is_opaque_passthrough() {
        let p = payload(&[arrival(0, 0, "")]);
        // 0b101 = 5: opaque, echoed untouched, never parsed.
        assert_eq!(process_nlb(&p, &query("5")).unwrap()[0].service_type, "5");
        assert_eq!(process_nlb(&p, &query("")).unwrap()[0].service_type, "1");
    }

    #[test]
    fn empty_feed_is_empty_error() {
        let p = payload(&[]);
        assert_eq!(
            process_nlb(&p, &query("1")).unwrap()[0].error,
            Some(EtaError::Empty)
        );
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/nlb/eta_route_1_stop_1.json"
        ))
        .unwrap();
        let etas = process_nlb(&payload, &query("1")).unwrap();
        let expected = vec![Eta {
            transport: Transport::Nlb,
            service_type: "1".into(),
            minutes: Some(37),
            clock: Some("22:40".into()),
            extras: Some("Via: Mui Wo Old Town".into()),
            is_scheduled: true,
            is_arriving: false,
            error: None,
        }];
        assert_eq!(etas, expected);
    }
}
