//! `/healthz` payload contract (plan T0.5, spec §8).
//!
//! The axum route lands in M4; this is the JSON payload systemd watchdog and
//! tests consume: scheduler and panel-owner liveness bits.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Healthz {
    pub scheduler_live: bool,
    pub panel_live: bool,
}

/// Snapshot both liveness bits. No runtime tasks exist yet in M0, so both
/// report live.
#[must_use]
pub fn healthz_snapshot() -> Healthz {
    Healthz {
        scheduler_live: true,
        panel_live: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthz_snapshot_reports_both_live() {
        let z = healthz_snapshot();
        assert!(z.scheduler_live);
        assert!(z.panel_live);
        let json = serde_json::to_string(&z).unwrap();
        assert_eq!(json, r#"{"scheduler_live":true,"panel_live":true}"#);
    }
}
