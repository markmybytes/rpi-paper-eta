//! `RenderModel` — the view model templates consume (plan T0.2, spec §4).
//!
//! Rows carry ready-to-render bilingual strings; `RenderModel::locale` is the
//! single selection mechanism for every `Bilingual` pair (M0 design review
//! finding 1), so the render engine still does no i18n of its own.
//! Status-strip payload is optional per panel size (spec §6: hidden on
//! panels too small to render it).

use super::eta::{EtaError, EtaFormat, Transport};

/// UI/ETA locale selector (spec §10: UI locale and ETA locale are split).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Locale {
    En,
    ZhHantHk,
}

impl std::fmt::Display for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Locale::En => "en",
            Locale::ZhHantHk => "zh_Hant_HK",
        })
    }
}

/// Ready-to-render bilingual string pair (en, `zh_Hant_HK`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Bilingual {
    pub en: String,
    pub zh_hant: String,
}

impl Bilingual {
    /// Pick the side `locale` selects.
    #[must_use]
    pub fn pick(&self, locale: Locale) -> &str {
        match locale {
            Locale::En => &self.en,
            Locale::ZhHantHk => &self.zh_hant,
        }
    }
}

/// Provider health surfaced in web + status strip (spec §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Health {
    Healthy,
    Degraded,
    Down,
}

impl Health {
    /// Bilingual labels: `(en, zh_Hant)` — parity with `EtaError::labels`.
    #[must_use]
    pub fn labels(&self) -> (&'static str, &'static str) {
        match self {
            Health::Healthy => ("OK", "正常"),
            Health::Degraded => ("degraded", "不穩定"),
            Health::Down => ("down", "離線"),
        }
    }
}

/// Status strip payload (spec §6): stale badge, data age, provider health.
/// `health` is the aggregate across the schedule's providers by design —
/// *which* provider died is a web status page question (spec §10), not a
/// one-line strip question (M0 design review finding 6).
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
    /// Operator identity — has-red panels may style rows per operator; the
    /// web UI wants it too (M0 design review finding 4).
    pub transport: Transport,
    /// Stop name when a group holds the same route at different stops —
    /// `None` when unambiguous (finding 5).
    pub stop_label: Option<Bilingual>,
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
    /// The render-side locale selector for every `Bilingual` in this model
    /// (M0 design review finding 1).
    pub locale: Locale,
    /// Group/schedule header line — `None` for single-bookmark schedules
    /// (finding 2; a user-entered single-language string, not a pair).
    pub title: Option<String>,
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
    /// [`ModelError::ZeroMaxRows`] if `max_rows == 0`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        locale: Locale,
        title: Option<String>,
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
            locale,
            title,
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
            transport: Transport::Kmb,
            stop_label: None,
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
            Locale::ZhHantHk,
            None,
            EtaFormat::Mixed,
            rows.clone(),
            None,
            6,
            TruncationPolicy::DropRow,
        )
        .unwrap();
        assert_eq!(m.rows.len(), 6);
        // other policies defer to the renderer (pinned by M2 goldens):
        let m = RenderModel::new(
            Locale::ZhHantHk,
            None,
            EtaFormat::Mixed,
            rows,
            None,
            6,
            TruncationPolicy::Ellipsis,
        )
        .unwrap();
        assert_eq!(m.rows.len(), 10);
    }

    #[test]
    fn zero_max_rows_unrepresentable() {
        let err = RenderModel::new(
            Locale::En,
            None,
            EtaFormat::Mixed,
            vec![],
            None,
            0,
            TruncationPolicy::DropRow,
        );
        assert!(matches!(err, Err(ModelError::ZeroMaxRows)));
    }

    #[test]
    fn bilingual_pick_selects_the_locale_side() {
        let b = Bilingual {
            en: "Central".into(),
            zh_hant: "中環".into(),
        };
        assert_eq!(b.pick(Locale::En), "Central");
        assert_eq!(b.pick(Locale::ZhHantHk), "中環");
        // health labels exist for both sides (strip parity with EtaError)
        assert_eq!(Health::Down.labels().1, "離線");
    }

    #[test]
    fn serde_golden_roundtrip() {
        let m = RenderModel::new(
            Locale::ZhHantHk,
            Some("屋苑循環線".into()),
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
