//! Web UI (M4, spec §10): axum SSR with minijinja templates, small JS
//! islands, fluent i18n (en + `zh_Hant_HK`). The WEB lane owns this tree;
//! the DAEMON lane owns `src/daemon.rs` and hands over [`WebDeps`].
//!
//! Feature set (v1 parity + redesigns per plan T4.1-T4.3): bookmarks and
//! groups CRUD, schedules with the redesigned cron picker (semantic
//! selector, stores a plain 5-field cron string), panel configuration,
//! manual refresh, refresh logs, screen-dump gallery, status page
//! (stale badge, provider health, data age). Core flows MUST work with
//! JS disabled (spec §10).

pub mod i18n;
pub mod routes;
pub mod templates;

use axum::Router;

use super::daemon::WebDeps;

/// Build the full web application.
///
/// # Errors
/// See [`WebError`] (template/fluent bundle load failures at startup).
pub fn app(_deps: WebDeps) -> Result<Router, WebError> {
    Err(WebError::NotImplemented)
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebError {
    #[error("web app not yet implemented (M4 web lane)")]
    NotImplemented,
}
