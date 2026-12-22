//! `RenderModel` — the view model templates consume (plan T0.2, spec §4).
//!
//! Locale resolution happens *before* the model is built: rows carry
//! ready-to-render bilingual strings so the render engine never does i18n.
//! Status-strip payload is optional per panel size (spec §6: hidden on
//! panels too small to render it).

use super::eta::{EtaError, EtaFormat};

/// Ready-to-render bilingual string pair (en, `zh_Hant_HK`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Bilingual {
    pub en: String,
    pub zh_hant: String,
}

/// Provider health surfaced in web + status strip (spec §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Health {
    Healthy,
    Degraded,
    Down,
}

/// Status strip payload (spec §6): stale badge, data age, provider health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StatusStrip {
    pub stale: bool,
    /// Seconds since last successful fetch, monotonic-derived (spec §7).
    pub data_age_secs: Option<u64>,
    pub health: Health,
}

/// How a template handles content beyond `max_rows` (spec §4: decided per
/// template, encoded once). `DropRow` is enforced here at model construction;
/// `Clip`/`Ellipsis` are per-row text policies honored by the render engine
/// and pinned by M2 golden tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TruncationPolicy {
    Clip,
    Ellipsis,
    DropRow,
}

/// One view row: ETA content with style hooks (spec §4:
/// `is_scheduled`/`is_arriving`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EtaRow {
    /// Route label as displayed (route number, possibly with variant).
    pub route_label: String,
    /// Destination, already localized both ways.
    pub destination: Bilingual,
    pub minutes: Option<u32>,
    pub clock: Option<String>,
    pub extras: Option<Bilingual>,
    pub is_scheduled: bool,
    pub is_arriving: bool,
    pub error: Option<EtaError>,
}

/// Everything a template needs. Truncation policy + max rows are part of the
/// contract so templates cannot disagree about density behavior.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RenderModel {
    pub format: EtaFormat,
    pub rows: Vec<EtaRow>,
    /// `None` = status strip hidden (small panels) — never overlaid (spec §6).
    pub status: Option<StatusStrip>,
    pub max_rows: u8,
    pub truncation: TruncationPolicy,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ModelError {
    #[error("max_rows must be at least 1")]
    ZeroMaxRows,
}

impl RenderModel {
    /// Build a model; `DropRow` truncation drops excess rows here (encoded
    /// once, spec §4). Other policies keep rows for the renderer to handle.
    ///
    /// # Errors
    /// [`ModelError::ZeroMaxRow`] if `max_rows == 0`.
    pub fn new(
        format: EtaFormat,
        mut rows: Vec<EtaRow>,
        status: Option<StatusStrip>,
        max_rows: u8,
        truncation: TruncationPolicy,
    ) -> Result<Self, ModelError> {
        if max_rows == 0 {
            return Err(ModelError::ZeroMaxRows);
        }
        if truncation == TruncationPolicy::DropRow {
            rows.truncate(usize::from(max_rows));
        }
        Ok(Self {
            format,
            rows,
            status,
            max_rows,
            truncation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: &str) -> EtaRow {
        EtaRow {
            route_label: label.into(),
            destination: Bilingual {
                en: "Somewhere".into(),
                zh_hant: "某處".into(),
            },
            minutes: Some(3),
            clock: Some("14:05".into()),
            extras: None,
            is_scheduled: false,
            is_arriving: false,
            error: None,
        }
    }

    #[test]
    fn drop_row_policy_enforced_at_construction() {
        let rows: Vec<EtaRow> = (0..10).map(|i| row(&i.to_string())).collect();
        let m = RenderModel::new(
            EtaFormat::Mixed,
            rows.clone(),
            None,
            6,
            TruncationPolicy::DropRow,
        )
        .unwrap();
        assert_eq!(m.rows.len(), 6);
        // other policies defer to the renderer (pinned by M2 goldens):
        let m =
            RenderModel::new(EtaFormat::Mixed, rows, None, 6, TruncationPolicy::Ellipsis).unwrap();
        assert_eq!(m.rows.len(), 10);
    }

    #[test]
    fn zero_max_rows_unrepresentable() {
        let err = RenderModel::new(EtaFormat::Mixed, vec![], None, 0, TruncationPolicy::DropRow);
        assert!(matches!(err, Err(ModelError::ZeroMaxRows)));
    }

    #[test]
    fn serde_golden_roundtrip() {
        let m = RenderModel::new(
            EtaFormat::Relative,
            vec![row("1A")],
            Some(StatusStrip {
                stale: true,
                data_age_secs: Some(90),
                health: Health::Degraded,
            }),
            6,
            TruncationPolicy::DropRow,
        )
        .unwrap();
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(m, serde_json::from_str(&json).unwrap());
    }
}
