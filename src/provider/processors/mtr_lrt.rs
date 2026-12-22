//! MTR LRT processor (sentinel `108000` scheduled rows).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, clock_plus_minutes, error_row, secs_to_minutes_clamped,
    service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize an MTR LRT `getSchedule` payload into `Eta` rows.
///
/// Ported v1 rules: filter `route_no`; `stop == 1` counts stopped trains;
/// numeric `time_*` is minutes, non-numeric is arriving; all
/// `end_service_status` → `eos`; red alert message → `api-error`; sentinel
/// `108000` is a scheduled row.
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_mtr_lrt(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_lrt: expected object".into()))?;
    let svc = service_type_or(query, "default");

    if obj.get("status").and_then(Value::as_i64).unwrap_or(0) == 0 {
        return Ok(vec![error_row(
            Transport::MtrLrt,
            &svc,
            EtaError::ApiError {
                message: "LRT status 0".into(),
            },
        )]);
    }
    let system_time = obj
        .get("system_time")
        .and_then(Value::as_str)
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_lrt: missing system_time".into()))?;
    let platforms = obj
        .get("platform_list")
        .and_then(Value::as_array)
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_lrt: missing platform_list".into()))?;
    if !platforms.is_empty()
        && platforms
            .iter()
            .all(|p| p.get("end_service_status").and_then(Value::as_bool) == Some(true))
    {
        return Ok(vec![error_row(Transport::MtrLrt, &svc, EtaError::Eos)]);
    }

    let mut out = Vec::new();
    let mut cnt_stopped = 0_u32;
    for platform in platforms {
        let platform_id = platform
            .get("platform_id")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let Some(route_list) = platform.get("route_list").and_then(Value::as_array) else {
            continue;
        };
        for eta in route_list {
            if eta.get("route_no").and_then(Value::as_str) != Some(query.route.as_str()) {
                continue;
            }
            if eta.get("stop").and_then(Value::as_i64) == Some(1) {
                cnt_stopped += 1;
                continue;
            }
            out.push(build_lrt_eta(eta, platform_id, system_time, &svc));
        }
    }
    if !out.is_empty() {
        return Ok(out);
    }
    if obj.get("red_alert_status").is_some_and(|v| !v.is_null()) {
        let message = obj
            .get("red_alert_message_en")
            .and_then(Value::as_str)
            .or_else(|| obj.get("red_alert_message_ch").and_then(Value::as_str))
            .unwrap_or("Red alert");
        return Ok(vec![error_row(
            Transport::MtrLrt,
            &svc,
            EtaError::ApiError {
                message: message.to_string(),
            },
        )]);
    }
    if cnt_stopped > 0 {
        return Ok(vec![error_row(Transport::MtrLrt, &svc, EtaError::Eos)]);
    }
    Ok(vec![error_row(Transport::MtrLrt, &svc, EtaError::Empty)])
}

fn build_lrt_eta(eta: &Value, platform_id: i64, system_time: &str, svc: &str) -> Eta {
    let train_length = eta.get("train_length").and_then(Value::as_i64).unwrap_or(0);
    let time_text = eta
        .get("time_en")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| eta.get("time_ch").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let first = time_text.split_whitespace().next().unwrap_or("");
    let base_extras = format!("platform={platform_id},car_length={train_length}");
    if first == "108000" {
        return Eta {
            transport: Transport::MtrLrt,
            service_type: svc.to_string(),
            minutes: None,
            clock: None,
            extras: Some(base_extras),
            is_scheduled: true,
            is_arriving: false,
            error: None,
        };
    }
    if let Ok(mins) = first.parse::<i64>() {
        let mins = mins.max(0);
        return Eta {
            transport: Transport::MtrLrt,
            service_type: svc.to_string(),
            minutes: Some(secs_to_minutes_clamped(mins.saturating_mul(60))),
            clock: clock_plus_minutes(system_time, mins),
            extras: Some(base_extras),
            is_scheduled: false,
            is_arriving: false,
            error: None,
        };
    }
    Eta {
        transport: Transport::MtrLrt,
        service_type: svc.to_string(),
        minutes: Some(0),
        clock: clock_hhmm(system_time),
        extras: Some(format!("{base_extras},remark={time_text}")),
        is_scheduled: false,
        is_arriving: true,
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
            route: "751".into(),
            stop: "100".into(),
            direction: Direction::Outbound,
            service_type: String::new(),
            stop_seq: None,
            circular: false,
        }
    }

    #[test]
    fn sentinel_108000_is_scheduled_row() {
        let p = json!({
            "status": 1,
            "system_time": "2026-12-22 22:00:00",
            "platform_list": [{
                "platform_id": 1,
                "route_list": [
                    {"route_no": "751", "dest_en": "Tin Yat", "train_length": 2,
                     "time_en": "108000", "stop": 0},
                    {"route_no": "751", "dest_en": "Tin Yat", "train_length": 2,
                     "time_en": "3 mins", "stop": 0}
                ]
            }]
        });
        let out = process_mtr_lrt(&p, &query()).unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].is_scheduled);
        assert_eq!(out[0].minutes, None);
        assert!(!out[1].is_scheduled);
        assert_eq!(out[1].minutes, Some(3));
        assert_eq!(out[1].clock.as_deref(), Some("22:03"));
    }

    #[test]
    fn end_service_status_and_red_alert() {
        let eos = json!({
            "status": 1,
            "system_time": "2026-12-22 22:00:00",
            "platform_list": [
                {"platform_id": 1, "end_service_status": true},
                {"platform_id": 2, "end_service_status": true}
            ]
        });
        assert_eq!(
            process_mtr_lrt(&eos, &query()).unwrap()[0].error,
            Some(EtaError::Eos)
        );
        let red = json!({
            "status": 1,
            "system_time": "2026-12-22 22:00:00",
            "platform_list": [{"platform_id": 1}],
            "red_alert_status": 1,
            "red_alert_message_en": "Alert!"
        });
        assert!(matches!(
            process_mtr_lrt(&red, &query()).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/mtr_lrt/schedule_station_100.json"
        ))
        .unwrap();
        let etas = process_mtr_lrt(&payload, &query()).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::MtrLrt,
                service_type: "default".into(),
                minutes: Some(0),
                clock: Some("22:02".into()),
                extras: Some("platform=1,car_length=2,remark=-".into()),
                is_scheduled: false,
                is_arriving: true,
                error: None,
            },
            Eta {
                transport: Transport::MtrLrt,
                service_type: "default".into(),
                minutes: Some(15),
                clock: Some("22:17".into()),
                extras: Some("platform=1,car_length=2".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::MtrLrt,
                service_type: "default".into(),
                minutes: Some(13),
                clock: Some("22:15".into()),
                extras: Some("platform=2,car_length=1".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
