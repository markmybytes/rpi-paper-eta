//! `KMB` + `LWB` processor (`service_type` opaque; seq+1 disambiguation,
//! exact-seq circulars).

use super::{
    EtaQuery, ProcessorError, clock_hhmm, error_row, parse_ts_seconds, secs_to_minutes_clamped,
    service_type_or,
};
use crate::contracts::eta::{Eta, EtaError, Transport};
use serde_json::Value;

/// Normalize a KMB/LWB `route-eta` payload into `Eta` rows.
///
/// Ported v1 rules: filter by direction letter and stop sequence (ETA `seq`
/// is 1-based → `query.stop_seq + 1`; circular routes match exact `seq`);
/// at most 3 rows; null-eta remarks map to `eos`/`empty`/`api-error`.
///
/// # Errors
/// Returns [`ProcessorError::InvalidPayload`] when the payload shape is
/// structurally wrong or timestamps cannot be parsed.
pub fn process_kmb(payload: &Value, query: &EtaQuery) -> Result<Vec<Eta>, ProcessorError> {
    let obj = payload
        .as_object()
        .ok_or_else(|| ProcessorError::InvalidPayload("kmb: expected object".into()))?;
    let generated = obj
        .get("generated_timestamp")
        .and_then(Value::as_str)
        .ok_or_else(|| ProcessorError::InvalidPayload("kmb: missing generated_timestamp".into()))?;
    let stop_seq = query
        .stop_seq
        .ok_or_else(|| ProcessorError::InvalidPayload("kmb: stop_seq required".into()))?;
    let svc = service_type_or(query, "1");

    let Some(data) = obj.get("data") else {
        return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Empty)]);
    };
    if data.is_null() {
        return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Empty)]);
    }
    let rows = data
        .as_array()
        .ok_or_else(|| ProcessorError::InvalidPayload("kmb: data not array".into()))?;
    if rows.is_empty() {
        return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Empty)]);
    }

    let target_seq = if query.circular {
        i64::from(stop_seq)
    } else {
        i64::from(stop_seq) + 1
    };
    let dir = query.direction.letter();
    let mut out = Vec::new();
    for row in rows {
        if row.get("dir").and_then(Value::as_str) != Some(dir) {
            continue;
        }
        if row.get("seq").and_then(Value::as_i64) != Some(target_seq) {
            continue;
        }
        let rmk_en = row.get("rmk_en").and_then(Value::as_str).unwrap_or("");
        let rmk_tc = row.get("rmk_tc").and_then(Value::as_str).unwrap_or("");
        let eta = row
            .get("eta")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(eta) = eta else {
            if rmk_en == "The final bus has departed from this stop" {
                return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Eos)]);
            }
            if rmk_en.is_empty() {
                return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Empty)]);
            }
            return Ok(vec![error_row(
                Transport::Kmb,
                &svc,
                EtaError::ApiError {
                    message: rmk_en.to_string(),
                },
            )]);
        };
        let (Some(eta_sec), Some(gen_sec)) = (parse_ts_seconds(eta), parse_ts_seconds(generated))
        else {
            return Err(ProcessorError::InvalidPayload(format!(
                "kmb: unparseable timestamp {eta}"
            )));
        };
        let diff = eta_sec - gen_sec;
        let remark = if rmk_en.is_empty() { rmk_tc } else { rmk_en };
        out.push(Eta {
            transport: Transport::Kmb,
            service_type: svc.clone(),
            minutes: Some(secs_to_minutes_clamped(diff)),
            clock: clock_hhmm(eta),
            extras: if remark.is_empty() {
                None
            } else {
                Some(remark.to_string())
            },
            is_scheduled: rmk_en == "Scheduled Bus" || rmk_tc == "原定班次",
            is_arriving: diff < 30,
            error: None,
        });
        if out.len() == 3 {
            break;
        }
    }
    if out.is_empty() {
        return Ok(vec![error_row(Transport::Kmb, &svc, EtaError::Empty)]);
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
            stop: "0".into(),
            direction: Direction::Outbound,
            service_type: "1".into(),
            stop_seq: Some(0),
            circular: false,
        }
    }

    fn row(seq: i64, dir: &str, eta: &str, rmk_en: &str) -> Value {
        json!({
            "dir": dir,
            "seq": seq,
            "eta": eta,
            "rmk_en": rmk_en,
            "rmk_tc": if rmk_en == "Scheduled Bus" { "原定班次" } else { "" },
        })
    }

    fn payload(rows: &[Value]) -> Value {
        json!({
            "generated_timestamp": "2026-12-22T22:00:00+08:00",
            "data": rows,
        })
    }

    #[test]
    fn seq_plus_one_matches_1_based_eta_seq() {
        let p = payload(&[
            row(1, "O", "2026-12-22T22:05:00+08:00", ""),
            row(2, "O", "2026-12-22T22:09:00+08:00", ""),
        ]);
        let etas = process_kmb(&p, &query()).unwrap();
        assert_eq!(etas.len(), 1);
        assert_eq!(etas[0].minutes, Some(5));
    }

    #[test]
    fn circular_matches_exact_seq() {
        let p = payload(&[
            row(0, "O", "2026-12-22T22:05:00+08:00", ""),
            row(1, "O", "2026-12-22T22:09:00+08:00", ""),
        ]);
        let mut q = query();
        q.circular = true;
        let etas = process_kmb(&p, &q).unwrap();
        assert_eq!(etas.len(), 1);
        assert_eq!(etas[0].minutes, Some(5));
    }

    #[test]
    fn negative_remainder_clamps_and_scheduled_flag_ports() {
        let p = payload(&[
            row(1, "O", "2026-12-22T21:59:00+08:00", "Scheduled Bus"),
            row(1, "O", "2026-12-22T22:10:00+08:00", ""),
            row(1, "O", "2026-12-22T22:20:00+08:00", ""),
            row(1, "O", "2026-12-22T22:30:00+08:00", ""),
        ]);
        let etas = process_kmb(&p, &query()).unwrap();
        assert_eq!(etas.len(), 3, "KMB caps at 3 rows");
        assert_eq!(etas[0].minutes, Some(0));
        assert!(etas[0].is_arriving);
        assert!(etas[0].is_scheduled);
        assert_eq!(etas[0].extras.as_deref(), Some("Scheduled Bus"));
    }

    #[test]
    fn null_eta_remarks_map_to_error_taxonomy() {
        let eos = payload(&[json!({
            "dir": "O", "seq": 1, "eta": null,
            "rmk_en": "The final bus has departed from this stop", "rmk_tc": ""
        })]);
        assert_eq!(
            process_kmb(&eos, &query()).unwrap()[0].error,
            Some(EtaError::Eos)
        );
        let empty = payload(&[json!({
            "dir": "O", "seq": 1, "eta": null, "rmk_en": "", "rmk_tc": ""
        })]);
        assert_eq!(
            process_kmb(&empty, &query()).unwrap()[0].error,
            Some(EtaError::Empty)
        );
        let other = payload(&[json!({
            "dir": "O", "seq": 1, "eta": null,
            "rmk_en": "Service adjustment", "rmk_tc": ""
        })]);
        assert!(matches!(
            process_kmb(&other, &query()).unwrap()[0].error,
            Some(EtaError::ApiError { .. })
        ));
    }

    #[test]
    fn golden_fixture() {
        let payload: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/providers/kmb/route_eta_1_1.json"
        ))
        .unwrap();
        let etas = process_kmb(&payload, &query()).unwrap();
        let expected = vec![
            Eta {
                transport: Transport::Kmb,
                service_type: "1".into(),
                minutes: Some(22),
                clock: Some("22:25".into()),
                extras: Some("Scheduled Bus".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
            Eta {
                transport: Transport::Kmb,
                service_type: "1".into(),
                minutes: Some(47),
                clock: Some("22:50".into()),
                extras: Some("Scheduled Bus".into()),
                is_scheduled: true,
                is_arriving: false,
                error: None,
            },
        ];
        assert_eq!(etas, expected);
    }
}
