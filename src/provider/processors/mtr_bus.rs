//! MTR bus processor (platform list; upstream broken — health-down surfaced
//! by the transport layer, processor still ports v1 semantics).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, clock_plus_minutes, error_row, secs_to_minutes_clamped,
    service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize an MTR bus `getSchedule` payload into `Eta` rows.
///
/// Ported v1/hkbus rules: `routeStatusRemarkTitle` maps non-service hours to
/// `eos`; per-stop rows; `arrivalTimeInSecond == "108000"` falls back to
/// `departureTimeInSecond`; text with digits gives minutes, otherwise
/// arriving; `busLocation.longitude == 0` marks scheduled.
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_mtr_bus(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_bus: expected object".into()))?;
    let svc = service_type_or(query, "default");

    if let Some(title) = obj.get("routeStatusRemarkTitle").and_then(Value::as_str) {
        if title == "停止服務" || title == "Non-service hours" {
            return Ok(vec![error_row(Transport::MtrBus, &svc, EtaError::Eos)]);
        }
        return Ok(vec![error_row(
            Transport::MtrBus,
            &svc,
            EtaError::ApiError {
                message: title.to_string(),
            },
        )]);
    }
    let route_time = obj
        .get("routeStatusTime")
        .and_then(Value::as_str)
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_bus: missing routeStatusTime".into()))?;
    let stops = obj
        .get("busStop")
        .and_then(Value::as_array)
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_bus: missing busStop".into()))?;

    let mut out = Vec::new();
    for stop in stops {
        if stop.get("busStopId").and_then(Value::as_str) != Some(query.stop.as_str()) {
            continue;
        }
        let stop_remark = stop
            .get("busStopRemark")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let Some(buses) = stop.get("bus").and_then(Value::as_array) {
            for bus in buses {
                out.push(build_bus_eta(bus, stop_remark, route_time, &svc));
            }
        }
        break;
    }
    if out.is_empty() {
        return Ok(vec![error_row(Transport::MtrBus, &svc, EtaError::Empty)]);
    }
    Ok(out)
}

fn build_bus_eta(bus: &Value, stop_remark: Option<&str>, route_time: &str, svc: &str) -> Eta {
    let arr_sec = bus
        .get("arrivalTimeInSecond")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (sec_text, time_text) = if arr_sec == "108000" {
        (
            bus.get("departureTimeInSecond")
                .and_then(Value::as_str)
                .unwrap_or(""),
            bus.get("departureTimeText")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
    } else {
        (
            arr_sec,
            bus.get("arrivalTimeText")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
    };
    let longitude = bus
        .get("busLocation")
        .and_then(|l| l.get("longitude"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let is_scheduled = longitude == 0.0 || arr_sec == "108000";
    let remark = bus
        .get("busRemark")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(stop_remark);
    let has_digit = time_text.chars().any(|c| c.is_ascii_digit());
    let (minutes, clock, is_arriving, extras) = if has_digit {
        let secs = sec_text.parse::<i64>().unwrap_or(0);
        let mins = secs_to_minutes_clamped(secs);
        (
            Some(mins),
            clock_plus_minutes(route_time, i64::from(mins)),
            false,
            remark.map(str::to_string),
        )
    } else {
        let fallback = if time_text.is_empty() {
            None
        } else {
            Some(time_text)
        };
        (
            Some(0),
            clock_hhmm(route_time),
            true,
            remark.or(fallback).map(str::to_string),
        )
    };
    Eta {
        transport: Transport::MtrBus,
        service_type: svc.to_string(),
        minutes,
        clock,
        extras,
        is_scheduled,
        is_arriving,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::processors::Direction;
    use serde_json::json;

    fn query() -> EtaQuery {
        EtaQuery {
            route: "K12".into(),
            stop: "K12-U030".into(),
            direction: Direction::Outbound,
            service_type: String::new(),
            stop_seq: None,
            circular: false,
        }
    }

    #[test]
    fn sentinel_uses_departure_and_non_service_hours() {
        let p = json!({
            "routeStatusTime": "2026/12/22 22:00",
            "busStop": [{
                "busStopId": "K12-D010",
                "bus": [{
                    "arrivalTimeInSecond": "108000",
                    "arrivalTimeText": "",
                    "departureTimeInSecond": "314",
                    "departureTimeText": "5 minutes",
                    "busLocation": {"longitude": 0},
                    "busRemark": null
                }]
            }]
        });
        let mut q = query();
        q.stop = "K12-D010".into();
        let out = process_mtr_bus(&p, &q).unwrap();
        assert_eq!(out[0].minutes, Some(5));
        assert_eq!(out[0].clock.as_deref(), Some("22:05"));
        assert!(out[0].is_scheduled);

        let eos = json!({"routeStatusRemarkTitle": "Non-service hours"});
        assert_eq!(
            process_mtr_bus(&eos, &q).unwrap()[0].error,
            Some(EtaError::Eos)
        );
        let api = json!({"routeStatusRemarkTitle": "Something else"});
        assert!(matches!(
            process_mtr_bus(&api, &q).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/mtr_bus/schedule_K12.json"
        ))
        .unwrap();
        let etas = process_mtr_bus(&payload, &query()).unwrap();
        let expected = vec![Eta {
            transport: Transport::MtrBus,
            service_type: "default".into(),
            minutes: Some(4),
            clock: Some("22:06".into()),
            extras: None,
            is_scheduled: false,
            is_arriving: false,
            error: None,
        }];
        assert_eq!(etas, expected);
    }
}
