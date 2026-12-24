//! MTR heavy rail processor.

use super::{
    EtaQuery, ProcessorError, clock_hhmm, error_row, parse_ts_seconds, secs_to_minutes_clamped,
    service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize an MTR `getSchedule.php` payload into `Eta` rows.
///
/// Rules: `inbound`→UP / `outbound`→DOWN; status 0 with
/// "suspended" message is an api-error, with `url` is `ss-effect`; missing
/// direction is `empty`; arriving threshold 90 s; `plat` becomes extras.
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] on structurally wrong payloads.
pub fn process_mtr_heavy(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_heavy: expected object".into()))?;
    let svc = service_type_or(query, "default");

    if obj.get("status").and_then(Value::as_i64).unwrap_or(0) == 0 {
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MTR status 0");
        if message.to_ascii_lowercase().contains("suspended") {
            return Ok(vec![error_row(
                Transport::MtrHeavy,
                &svc,
                EtaError::ApiError {
                    message: message.to_string(),
                },
            )]);
        }
        if obj.get("url").is_some_and(|v| !v.is_null()) {
            return Ok(vec![error_row(
                Transport::MtrHeavy,
                &svc,
                EtaError::SsEffect,
            )]);
        }
        return Ok(vec![error_row(
            Transport::MtrHeavy,
            &svc,
            EtaError::ApiError {
                message: message.to_string(),
            },
        )]);
    }

    let curr_time = obj
        .get("curr_time")
        .and_then(Value::as_str)
        .ok_or_else(|| ProcessorError::InvalidPayload("mtr_heavy: missing curr_time".into()))?;
    let key = format!("{}-{}", query.route, query.stop);
    let direction = query.direction.mtr_bound();
    let entries = obj
        .get("data")
        .and_then(|d| d.get(&key))
        .and_then(|d| d.get(direction))
        .and_then(Value::as_array);
    let Some(entries) = entries else {
        return Ok(vec![error_row(Transport::MtrHeavy, &svc, EtaError::Empty)]);
    };
    let Some(gen_sec) = parse_ts_seconds(curr_time) else {
        return Err(ProcessorError::InvalidPayload(format!(
            "mtr_heavy: unparseable curr_time {curr_time}"
        )));
    };

    let mut out = Vec::new();
    for entry in entries {
        let Some(time) = entry.get("time").and_then(Value::as_str) else {
            return Err(ProcessorError::InvalidPayload(
                "mtr_heavy: entry missing time".into(),
            ));
        };
        let Some(eta_sec) = parse_ts_seconds(time) else {
            return Err(ProcessorError::InvalidPayload(format!(
                "mtr_heavy: unparseable time {time}"
            )));
        };
        let diff = eta_sec - gen_sec;
        let plat = entry
            .get("plat")
            .and_then(Value::as_str)
            .map(str::to_string);
        out.push(Eta {
            transport: Transport::MtrHeavy,
            service_type: svc.clone(),
            minutes: Some(secs_to_minutes_clamped(diff)),
            clock: clock_hhmm(time),
            extras: plat,
            is_scheduled: false,
            is_arriving: diff < 90,
            error: None,
        });
    }
    if out.is_empty() {
        return Ok(vec![error_row(Transport::MtrHeavy, &svc, EtaError::Empty)]);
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
            route: "TWL".into(),
            stop: "TST".into(),
            direction,
            service_type: String::new(),
            stop_seq: None,
            circular: false,
        }
    }

    #[test]
    fn error_taxonomy_status_zero() {
        let suspended = json!({"status": 0, "message": "Station suspended"});
        assert!(matches!(
            process_mtr_heavy(&suspended, &query(Direction::Inbound)).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
        let ss = json!({"status": 0, "message": "special", "url": "https://example"});
        assert_eq!(
            process_mtr_heavy(&ss, &query(Direction::Inbound)).unwrap()[0].error,
            Some(EtaError::SsEffect)
        );
        let api = json!({"status": 0, "message": "The contents are empty!"});
        assert!(matches!(
            process_mtr_heavy(&api, &query(Direction::Inbound)).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
    }

    #[test]
    fn inbound_maps_to_up_and_outbound_to_down() {
        let p = json!({
            "status": 1,
            "curr_time": "2026-12-22 22:00:00",
            "data": {"TWL-TST": {
                "UP": [{"time": "2026-12-22 22:01:00", "plat": "1"}],
                "DOWN": [{"time": "2026-12-22 22:05:00", "plat": "2"}]
            }}
        });
        let up = process_mtr_heavy(&p, &query(Direction::Inbound)).unwrap();
        assert_eq!(up[0].minutes, Some(1));
        assert_eq!(up[0].extras.as_deref(), Some("1"));
        let down = process_mtr_heavy(&p, &query(Direction::Outbound)).unwrap();
        assert_eq!(down[0].minutes, Some(5));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/mtr_heavy/schedule_TWL_TST.json"
        ))
        .unwrap();
        let etas = process_mtr_heavy(&payload, &query(Direction::Inbound)).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::MtrHeavy,
                service_type: "default".into(),
                minutes: Some(2),
                clock: Some("22:04".into()),
                extras: Some("1".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::MtrHeavy,
                service_type: "default".into(),
                minutes: Some(5),
                clock: Some("22:07".into()),
                extras: Some("1".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::MtrHeavy,
                service_type: "default".into(),
                minutes: Some(9),
                clock: Some("22:11".into()),
                extras: Some("1".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::MtrHeavy,
                service_type: "default".into(),
                minutes: Some(13),
                clock: Some("22:15".into()),
                extras: Some("1".into()),
                is_scheduled: false,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
