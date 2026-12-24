//! Route handlers (M4 web lane owns). T4.1: bookmarks/groups CRUD,
//! schedules with the redesigned cron picker, panel config, manual refresh,
//! refresh logs, screen-dump gallery, status page. Datastar requests receive
//! SSE patch-elements; plain POSTs keep 303 redirects.
//!
//! Reads go through `WebDeps.storage` (the frozen seam); writes and the
//! refresh-log listing go through the web lane's own SQLite connection (see
//! `web::mod` module doc for why).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use datastar::prelude::{DatastarEvent, ElementPatchMode, PatchElements};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::contracts::eta::{EtaFormat, Transport};
use crate::contracts::model::Locale;
use crate::contracts::panel::{find_panel, seed_registry};
use crate::contracts::schedule::{Bookmark, BookmarkGroup, Layout, Schedule};
use crate::display::DisplayState;
use crate::health::Healthz;
use crate::render::templates as canonical;
use crate::scheduler;
use crate::storage::Storage;
use crate::web::cron::{self, CronMode, CronPicker};
use crate::web::i18n::{LANG_COOKIE, locale_from_cookie};
use crate::web::preview;
use crate::web::templates::{APP_CSS, DATASTAR_JS, DEV_ASSETS, dev_css};
use crate::web::{AppState, TickReport, WebError};

use crate::config::{Config, ConfigError};

const NOTICE_SAVED: &str = "saved";
const NOTICE_REFRESH_QUEUED: &str = "refresh-queued";
const NOTICE_REFRESH_UNWIRED: &str = "refresh-unwired";
const NOTICE_CONFIG_SAVED: &str = "config-saved";

/// Datastar marks its own requests with this header (SDK sends `Datastar-Request: true`).
const DATASTAR_REQUEST: &str = "datastar-request";

/// `/` route value that means "the global refresh button" (spec §9: manual
/// refreshes log with `schedule_id = NULL`).
const GLOBAL_REFRESH_ID: i64 = 0;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/assets/app.css", get(asset_css))
        .route("/assets/datastar.js", get(asset_datastar_js))
        .route("/status/events", get(status_events))
        .route("/healthz", get(healthz))
        .route("/lang", get(lang_switch))
        .route("/cron/preview", get(cron_preview))
        .route("/preview.png", get(preview_png))
        .route("/refresh", post(refresh_all))
        .route("/bookmarks", get(bookmarks_list))
        .route("/bookmarks/new", get(bookmark_new))
        .route("/bookmarks/{id}/edit", get(bookmark_edit))
        .route("/bookmarks/save", post(bookmark_save))
        .route("/bookmarks/{id}/delete", post(bookmark_delete))
        .route("/bookmarks/{id}/toggle", post(bookmark_toggle))
        .route("/bookmarks/{id}/move", post(bookmark_move))
        .route("/groups", get(groups_list))
        .route("/groups/save", post(groups_save))
        .route("/groups/delete", post(groups_delete))
        .route("/schedules", get(schedules_list))
        .route("/schedules/new", get(schedule_new))
        .route("/schedules/{id}/edit", get(schedule_edit))
        .route("/schedules/save", post(schedule_save))
        .route("/schedules/{id}/delete", post(schedule_delete))
        .route("/schedules/{id}/toggle", post(schedule_toggle))
        .route("/schedules/{id}/refresh", post(schedule_refresh))
        .route("/logs", get(logs_page))
        .route("/dumps", get(dumps_page))
        .route("/dumps/{file}", get(dump_file))
        .route("/status", get(status_page))
        .route("/panel", get(panel_page))
        .route("/panel/save", post(panel_save))
        .fallback(fallback_page)
        .with_state(state)
}

// ---------------------------------------------------------------- helpers

fn locale_for(state: &AppState, headers: &HeaderMap) -> Locale {
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value.split(';').find_map(|part| {
                let part = part.trim();
                part.strip_prefix(LANG_COOKIE)
                    .and_then(|rest| rest.strip_prefix('='))
                    .map(str::to_owned)
            })
        })
        .as_deref()
        .and_then(locale_from_cookie)
        .unwrap_or(state.default_locale)
}

fn request_path(uri: &Uri) -> String {
    uri.path_and_query()
        .map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned())
}

/// HTML-attribute-safe JSON for `data-signals` (minijinja's `tojson` filter
/// needs the optional `json` feature, which this binary does not enable).
fn html_attr_json(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_default()
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Tiny percent-encoder for the `back=` link. `/` is encoded so the value
/// survives minijinja's HTML auto-escaping un-escaped inside the attribute.
fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                out.push('%');
                let _ = write!(out, "{byte:02X}");
            }
        }
    }
    out
}

const NAV: &[(&str, &str)] = &[
    ("nav-home", "/"),
    ("nav-bookmarks", "/bookmarks"),
    ("nav-groups", "/groups"),
    ("nav-schedules", "/schedules"),
    ("nav-logs", "/logs"),
    ("nav-dumps", "/dumps"),
    ("nav-status", "/status"),
    ("nav-panel", "/panel"),
];

/// The base context every page shares: string dictionary, nav (with the
/// active stop), language switch, and the live status strip (clock state +
/// panel state — real data only; no invented health numbers).
fn base_ctx(state: &AppState, locale: Locale, path: &str, extra: &Value) -> Value {
    let t = state.i18n.strings(locale);
    let label = |id: &str| t.get(id).cloned().unwrap_or_else(|| id.to_owned());
    let nav: Vec<Value> = NAV
        .iter()
        .map(|(id, href)| {
            let active = path == *href || (*href != "/" && path.starts_with(&format!("{href}/")));
            json!({ "label": id, "href": href, "active": active })
        })
        .collect();
    let langswitch = vec![
        json!({
            "label": "language-en",
            "href": format!("/lang?to=en&back={}", url_encode(path)),
            "active": locale == Locale::En,
        }),
        json!({
            "label": "language-zh",
            "href": format!("/lang?to=zh_Hant_HK&back={}", url_encode(path)),
            "active": locale == Locale::ZhHantHk,
        }),
    ];
    let display = state.deps.display.state();
    let clock_label = if state.deps.scheduler.is_sane() {
        label("clock-sane")
    } else {
        label("clock-unsane")
    };
    let panel_label = match display.last_result {
        Some(Ok(())) => label("ok"),
        Some(Err(_)) => label("failed"),
        None => label("panel-none"),
    };
    let mut ctx = json!({
        "t": t,
        "lang": locale.to_string(),
        "path": path,
        "nav": nav,
        "langswitch": langswitch,
        "stale": false,
        "clock_label": clock_label,
        "panel_label": panel_label,
        "dev_assets": DEV_ASSETS,
        "dev_css": dev_css(),
    });
    if let (Some(base), Some(add)) = (ctx.as_object_mut(), extra.as_object()) {
        for (key, value) in add {
            base.insert(key.clone(), value.clone());
        }
    }
    ctx
}

/// Render one page with the base context merged over `extra`.
/// Owned values (json! literals at every call site) read clearer than refs.
#[allow(clippy::needless_pass_by_value)]
fn render(state: &AppState, locale: Locale, name: &str, extra: Value) -> Response {
    match render_body(state, locale, name, &extra) {
        Ok(body) => Html(body).into_response(),
        Err(message) => (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    }
}

fn render_body(
    state: &AppState,
    locale: Locale,
    name: &str,
    extra: &Value,
) -> Result<String, String> {
    let ctx = base_ctx(state, locale, extra["path"].as_str().unwrap_or("/"), extra);
    let template = state
        .env
        .get_template(name)
        .map_err(|_| String::from("template missing"))?;
    template
        .render(minijinja::Value::from_serialize(&ctx))
        .map_err(|err| format!("render: {err}"))
}

#[allow(clippy::needless_pass_by_value)]
fn render_fragment(state: &AppState, locale: Locale, name: &str, extra: Value) -> String {
    render_body(state, locale, name, &extra).unwrap_or_else(|err| format!("render: {err}"))
}

fn is_datastar(headers: &HeaderMap) -> bool {
    headers.contains_key(DATASTAR_REQUEST)
}

fn patch_event(elements: String, selector: &str, mode: ElementPatchMode) -> DatastarEvent {
    PatchElements::new(elements)
        .selector(selector)
        .mode(mode)
        .into_datastar_event()
}

fn notice_event(state: &AppState, locale: Locale, notice: Option<&str>) -> DatastarEvent {
    let body = render_fragment(
        state,
        locale,
        "components/notice.html",
        json!({ "notice": notice }),
    );
    patch_event(body, "#notice", ElementPatchMode::Inner)
}

fn sse_response(events: &[DatastarEvent]) -> Response {
    let body: String = events.iter().map(ToString::to_string).collect();
    (
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

fn mutation_response(
    headers: &HeaderMap,
    redirect: &str,
    sse: impl FnOnce() -> Response,
) -> Response {
    if is_datastar(headers) {
        sse()
    } else {
        Redirect::to(redirect).into_response()
    }
}

fn error_page(state: &AppState, locale: Locale, status: StatusCode, title_id: &str) -> Response {
    let body = render(
        state,
        locale,
        "errors/not_found.html",
        json!({ "path": "/", "title": state.i18n.tr(locale, title_id, &[]) }),
    );
    (status, body).into_response()
}

fn read_failed(locale: Locale, err: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("{locale}: {err}"),
    )
        .into_response()
}

fn notice_from_query(query: &HashMap<String, String>) -> Option<String> {
    let id = query.get("notice")?;
    let known = [
        NOTICE_SAVED,
        NOTICE_REFRESH_QUEUED,
        NOTICE_REFRESH_UNWIRED,
        NOTICE_CONFIG_SAVED,
    ];
    known.iter().any(|k| k == id).then(|| id.clone())
}

fn option(value: impl Into<String>, label: &str, selected: bool) -> Value {
    json!({ "value": value.into(), "label": label, "selected": selected })
}

fn transport_options(state: &AppState, locale: Locale, selected: Transport) -> Vec<Value> {
    Transport::ALL
        .iter()
        .map(|t| {
            option(
                t.to_string(),
                &state.i18n.tr(locale, &format!("transport-{t}"), &[]),
                *t == selected,
            )
        })
        .collect()
}

fn direction_options(state: &AppState, locale: Locale, selected: u8) -> Vec<Value> {
    [(0u8, "outbound"), (1, "inbound")]
        .iter()
        .map(|(value, id)| {
            option(
                value.to_string(),
                &state.i18n.tr(locale, id, &[]),
                *value == selected,
            )
        })
        .collect()
}

fn locale_options(state: &AppState, locale: Locale, selected: &str) -> Vec<Value> {
    [("en", "language-en"), ("zh_Hant_HK", "language-zh")]
        .iter()
        .map(|(value, id)| {
            option(
                (*value).to_owned(),
                &state.i18n.tr(locale, id, &[]),
                *value == selected,
            )
        })
        .collect()
}

fn format_label(state: &AppState, locale: Locale, format: EtaFormat) -> String {
    let id = match format {
        EtaFormat::Absolute => "fmt-absolute",
        EtaFormat::Relative => "fmt-relative",
        EtaFormat::Mixed => "fmt-mixed",
    };
    state.i18n.tr(locale, id, &[])
}

fn format_options(state: &AppState, locale: Locale, selected: EtaFormat) -> Vec<Value> {
    [
        (EtaFormat::Absolute, "fmt-absolute"),
        (EtaFormat::Relative, "fmt-relative"),
        (EtaFormat::Mixed, "fmt-mixed"),
    ]
    .iter()
    .map(|(value, id)| {
        option(
            value.to_string(),
            &state.i18n.tr(locale, id, &[]),
            *value == selected,
        )
    })
    .collect()
}

fn layout_label(state: &AppState, locale: Locale, layout: &Layout) -> String {
    match layout {
        Layout::Auto => state.i18n.tr(locale, "layout-auto", &[]),
        Layout::Canonical { class, format } => format!("{class}.{format}"),
        Layout::OverrideFile {
            panel,
            class,
            format,
        } => format!("override:{panel}.{class}.{format}"),
    }
}

fn layout_options(state: &AppState, locale: Locale, selected: &Layout) -> Vec<Value> {
    let mut out = vec![option(
        "auto",
        &state.i18n.tr(locale, "layout-auto", &[]),
        matches!(selected, Layout::Auto),
    )];
    for template in canonical::canonical() {
        out.push(option(
            template.id,
            template.id,
            matches!(selected, Layout::Canonical { class, format }
                if template.id == format!("{class}.{format}")),
        ));
    }
    out
}

fn group_options(state: &AppState, locale: Locale, selected: Option<i64>) -> Vec<Value> {
    let mut out = vec![option(
        String::new(),
        &state.i18n.tr(locale, "unassigned", &[]),
        selected.is_none(),
    )];
    if let Ok(groups) = state.deps.storage.list_groups() {
        for group in groups {
            out.push(option(
                group.id.to_string(),
                &group.name,
                selected == Some(group.id),
            ));
        }
    }
    out
}

// ---------------------------------------------------------------- logs

struct LogRow {
    time: String,
    schedule_label: Option<String>,
    format_label: String,
    layout: String,
    is_partial: bool,
    error_message: Option<String>,
}

/// Refresh-log listing. `shortcut:` the frozen Storage trait has no log
/// listing, so this reads the same SQLite file through its own read-only
/// connection; `upgrade:` storage lane adds `list_refresh_logs(filter)`.
fn read_logs(state: &AppState, locale: Locale, filter: Option<i64>, limit: i64) -> Vec<LogRow> {
    let labels = schedule_labels(state);
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &state.paths.db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return Vec::new();
    };
    let sql = match filter {
        Some(_) => {
            "SELECT id, schedule_id, eta_format, layout, is_partial, error_message, created_at \
             FROM refresh_logs WHERE schedule_id = ?1 ORDER BY id DESC LIMIT ?2"
        }
        None => {
            "SELECT id, schedule_id, eta_format, layout, is_partial, error_message, created_at \
             FROM refresh_logs ORDER BY id DESC LIMIT ?1"
        }
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let mapper = |row: &rusqlite::Row| -> rusqlite::Result<LogRow> {
        let created_at: Option<i64> = row.get(6)?;
        let schedule_id: Option<i64> = row.get(1)?;
        let format = row.get::<_, String>(2).ok().and_then(|s| parse_format(&s));
        Ok(LogRow {
            time: format_time(created_at),
            schedule_label: schedule_id
                .map(|id| labels.get(&id).cloned().unwrap_or_else(|| id.to_string())),
            format_label: format
                .map_or_else(String::new, |f| state.i18n.tr(locale, format_id(f), &[])),
            layout: row.get(3)?,
            is_partial: row.get(4)?,
            error_message: row.get(5)?,
        })
    };
    let rows = if let Some(id) = filter {
        stmt.query_map(rusqlite::params![id, limit], mapper)
    } else {
        stmt.query_map(rusqlite::params![limit], mapper)
    };
    rows.map_or_else(|_| Vec::new(), |rows| rows.filter_map(Result::ok).collect())
}

fn schedule_labels(state: &AppState) -> BTreeMap<i64, String> {
    state.deps.storage.list_schedules().map_or_else(
        |_| BTreeMap::new(),
        |schedules| {
            schedules
                .into_iter()
                .map(|s| {
                    let label = match &s.name {
                        Some(name) if !name.trim().is_empty() => name.clone(),
                        _ => s.cron.clone(),
                    };
                    (s.id, label)
                })
                .collect()
        },
    )
}

fn parse_format(text: &str) -> Option<EtaFormat> {
    match text {
        "absolute" => Some(EtaFormat::Absolute),
        "relative" => Some(EtaFormat::Relative),
        "mixed" => Some(EtaFormat::Mixed),
        _ => None,
    }
}

fn format_id(format: EtaFormat) -> &'static str {
    match format {
        EtaFormat::Absolute => "fmt-absolute",
        EtaFormat::Relative => "fmt-relative",
        EtaFormat::Mixed => "fmt-mixed",
    }
}

fn format_time(unix: Option<i64>) -> String {
    unix.and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .map_or_else(
            || String::from("—"),
            |dt| dt.format("%Y-%m-%d %H:%M").to_string(),
        )
}

// ---------------------------------------------------------------- chrome

async fn index(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    let locale = locale_for(&state, &headers);
    let logs: Vec<Value> = read_logs(&state, locale, None, 5)
        .into_iter()
        .map(|row| {
            let has_error = row.error_message.is_some();
            json!({
                "time": row.time,
                "format_label": row.format_label,
                "layout": row.layout,
                "partial_label": bool_mark(row.is_partial),
                "error_message": row.error_message.unwrap_or_default(),
                "has_error": has_error,
            })
        })
        .collect();
    let (has_preview, preview_w, preview_h) = preview_dims(&state);
    render(
        &state,
        locale,
        "index.html",
        json!({
            "path": request_path(&uri),
            "logs": logs,
            "has_preview": has_preview,
            "preview_w": preview_w,
            "preview_h": preview_h,
            "preview_alt": state.i18n.tr(locale, "preview-title", &[]),
        }),
    )
}

fn bool_mark(value: bool) -> String {
    if value {
        "✓".to_owned()
    } else {
        "—".to_owned()
    }
}

fn preview_dims(state: &AppState) -> (bool, u16, u16) {
    state
        .deps
        .display
        .retained_frame()
        .map_or((false, 0, 0), |frame| (true, frame.width(), frame.height()))
}

async fn asset_css() -> Response {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], APP_CSS).into_response()
}

async fn asset_datastar_js() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        DATASTAR_JS,
    )
        .into_response()
}

async fn healthz(State(state): State<Arc<AppState>>) -> Response {
    let panel_live = matches!(state.deps.display.state().last_result, None | Some(Ok(())));
    axum::Json(Healthz {
        scheduler_live: true,
        panel_live,
    })
    .into_response()
}

async fn lang_switch(Query(query): Query<HashMap<String, String>>) -> Response {
    let to = query.get("to").map(String::as_str);
    let valid = matches!(to, Some("en" | "zh_Hant_HK"));
    let back = query
        .get("back")
        .map(String::as_str)
        .filter(|b| b.starts_with('/') && !b.starts_with("//"))
        .unwrap_or("/");
    let mut response = Redirect::to(back).into_response();
    if valid
        && let Ok(value) = header::HeaderValue::from_str(&format!(
            "{}={}; Path=/; Max-Age=31536000; SameSite=Lax",
            LANG_COOKIE,
            to.unwrap_or("en")
        ))
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

async fn cron_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let locale = locale_for(&state, &headers);
    if is_datastar(&headers) {
        let signals = query
            .get("datastar")
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or(Value::Null);
        let form = schedule_form_from_signals(&signals);
        let (cron_display, next_run, error) = match cron::compose(&form.picker()) {
            Ok(expr) => match cron::validate(&expr) {
                Ok(valid) => (valid.clone(), cron::next_run(&valid), None),
                Err(detail) => (
                    String::new(),
                    None,
                    Some(
                        state
                            .i18n
                            .tr(locale, "invalid-cron", &[("detail", &detail)]),
                    ),
                ),
            },
            Err(field) => (
                String::new(),
                None,
                Some(state.i18n.tr(locale, &field, &[])),
            ),
        };
        let body = render_fragment(
            &state,
            locale,
            "schedules/_cron_preview.html",
            json!({ "cron_display": cron_display, "next_run": next_run, "error": error }),
        );
        return sse_response(&[patch_event(body, "#cron-preview", ElementPatchMode::Inner)]);
    }
    let Some(expr) = query.get("cron") else {
        return (StatusCode::BAD_REQUEST, "missing cron").into_response();
    };
    match cron::validate(expr) {
        Ok(valid) => axum::Json(json!({
            "cron": valid,
            "next_run": cron::next_run(&valid),
        }))
        .into_response(),
        Err(detail) => axum::Json(json!({ "error": detail })).into_response(),
    }
}

fn schedule_form_from_signals(signals: &Value) -> ScheduleForm {
    let text = |key: &str| -> String {
        signals
            .get(key)
            .map_or_else(String::new, |value| match value {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
    };
    let mut form = ScheduleForm::empty();
    form.mode = text("mode");
    form.every_n = text("everyN");
    form.at_minute = text("atMinute");
    form.hour = text("hour");
    form.minute = text("minute");
    form.custom = text("custom");
    form.weekday = signals
        .get("weekday")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |days| {
            days.iter()
                .map(|value| match value {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect()
        });
    form
}

async fn preview_png(State(state): State<Arc<AppState>>) -> Response {
    match state.deps.display.retained_frame() {
        Some(frame) => match preview::frame_to_png(&frame) {
            Ok(bytes) => (
                [
                    (header::CONTENT_TYPE, "image/png"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                bytes,
            )
                .into_response(),
            Err(WebError::Png(message)) => {
                (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
            }
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "preview failed").into_response(),
        },
        None => (StatusCode::NOT_FOUND, "no frame rendered yet").into_response(),
    }
}

// ---------------------------------------------------------------- spawn

/// Queue one manual refresh. Returns false when no runner is wired — the
/// caller renders the honest "not connected" notice instead of pretending.
fn spawn_tick(state: &Arc<AppState>, schedule_id: i64) -> bool {
    let runner = {
        state
            .runner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    };
    let Some(runner) = runner else {
        return false;
    };
    state
        .ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            schedule_id,
            TickReport {
                schedule_id,
                running: true,
                failed: false,
                message: String::new(),
            },
        );
    let state = Arc::clone(state);
    let job = runner(schedule_id);
    tokio::spawn(async move {
        let report = job.await;
        state
            .ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(report.schedule_id, report);
    });
    true
}

async fn refresh_all(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let locale = locale_for(&state, &headers);
    let notice = if spawn_tick(&state, GLOBAL_REFRESH_ID) {
        NOTICE_REFRESH_QUEUED
    } else {
        NOTICE_REFRESH_UNWIRED
    };
    mutation_response(&headers, &format!("/status?notice={notice}"), || {
        status_sse(&state, locale, Some(notice))
    })
}

// ---------------------------------------------------------------- bookmarks

#[derive(Debug, Default, Deserialize)]
struct BookmarkForm {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    group_id: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    route_no: String,
    #[serde(default)]
    direction: String,
    #[serde(default)]
    service_type: String,
    #[serde(default)]
    stop_id: String,
    #[serde(default)]
    locale: String,
    #[serde(default)]
    enabled: Option<String>,
}

impl BookmarkForm {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "group_id": self.group_id,
            "route_no": self.route_no,
            "service_type": self.service_type,
            "stop_id": self.stop_id,
            "enabled": self.enabled.is_some(),
        })
    }

    fn selected_transport(&self) -> Option<Transport> {
        Transport::ALL
            .iter()
            .copied()
            .find(|t| t.to_string() == self.transport)
    }

    fn selected_group(&self) -> Option<i64> {
        if self.group_id.trim().is_empty() {
            None
        } else {
            self.group_id.trim().parse().ok()
        }
    }
}

async fn bookmarks_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let locale = locale_for(&state, &headers);
    let mut ctx = bookmarks_list_ctx(&state, locale);
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(&uri)));
    }
    render(&state, locale, "bookmarks/index.html", ctx)
}

fn bookmarks_sse(state: &AppState, locale: Locale, notice: Option<&str>) -> Response {
    let body = render_fragment(
        state,
        locale,
        "bookmarks/_list.html",
        bookmarks_list_ctx(state, locale),
    );
    sse_response(&[
        patch_event(body, "#bookmarks", ElementPatchMode::Inner),
        notice_event(state, locale, notice),
    ])
}

fn bookmarks_list_ctx(state: &AppState, locale: Locale) -> Value {
    let bookmarks = state.deps.storage.list_bookmarks(None).unwrap_or_default();
    let mut groups = state.deps.storage.list_groups().unwrap_or_default();
    groups.sort_by_key(|g| g.id);
    let mut views: Vec<Value> = groups
        .iter()
        .map(|g| json!({ "id": g.id, "name": g.name, "bookmarks": [] }))
        .collect();
    views.push(json!({ "id": 0, "name": Value::Null, "bookmarks": [] }));
    let by_group: BTreeMap<i64, Vec<&Bookmark>> = {
        let mut map: BTreeMap<i64, Vec<&Bookmark>> = BTreeMap::new();
        for bookmark in &bookmarks {
            map.entry(bookmark.group_id.unwrap_or(0))
                .or_default()
                .push(bookmark);
        }
        map
    };
    for view in &mut views {
        let group_id = view["id"].as_i64().unwrap_or(0);
        let mut rows: Vec<Value> = by_group.get(&group_id).map_or_else(Vec::new, |list| {
            list.iter()
                .map(|b| bookmark_row(state, locale, b))
                .collect()
        });
        rows.sort_by_key(|row| row["ordering"].as_i64().unwrap_or(0));
        view["bookmarks"] = json!(rows);
    }
    json!({ "groups": views, "total": bookmarks.len() })
}

fn bookmark_row(state: &AppState, locale: Locale, bookmark: &Bookmark) -> Value {
    json!({
        "id": bookmark.id,
        "ordering": bookmark.ordering,
        "transport_label": state.i18n.tr(locale, &format!("transport-{}", bookmark.key.transport), &[]),
        "route_no": bookmark.key.route_no,
        "direction_label": state.i18n.tr(locale, if bookmark.key.direction == 1 { "inbound" } else { "outbound" }, &[]),
        "service_type": bookmark.key.service_type,
        "stop_id": bookmark.key.stop_id,
        "locale": bookmark.key.locale,
        "enabled": bookmark.enabled,
    })
}

fn bookmark_form_ctx(
    state: &AppState,
    locale: Locale,
    form: &BookmarkForm,
    errors: &BTreeMap<&'static str, String>,
    editing: bool,
) -> Value {
    let transport = form.selected_transport().unwrap_or(Transport::Kmb);
    let direction: u8 = form.direction.trim().parse().unwrap_or(0);
    let locale_value = if form.locale.is_empty() {
        "en".to_owned()
    } else {
        form.locale.clone()
    };
    let error_values: BTreeMap<String, String> = errors
        .iter()
        .map(|(key, message)| ((*key).to_owned(), message.clone()))
        .collect();
    json!({
        "editing": editing,
        "form": form.to_json(),
        "errors": error_values,
        "group_options": group_options(state, locale, form.selected_group()),
        "transport_options": transport_options(state, locale, transport),
        "direction_options": direction_options(state, locale, direction),
        "locale_options": locale_options(state, locale, &locale_value),
    })
}

async fn bookmark_new(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let locale = locale_for(&state, &headers);
    let form = BookmarkForm {
        id: 0,
        locale: locale.to_string(),
        enabled: Some(String::from("1")),
        ..BookmarkForm::default()
    };
    render(&state, locale, "bookmarks/new.html", {
        let mut ctx = bookmark_form_ctx(&state, locale, &form, &BTreeMap::new(), false);
        if let Some(obj) = ctx.as_object_mut() {
            obj.insert("path".to_owned(), json!(request_path(&uri)));
        }
        ctx
    })
}

async fn bookmark_edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let Some(bookmark) = find_bookmark(&state, id) else {
        return error_page(&state, locale, StatusCode::NOT_FOUND, "not-found");
    };
    let form = BookmarkForm {
        id: bookmark.id,
        group_id: bookmark
            .group_id
            .map_or_else(String::new, |g| g.to_string()),
        transport: bookmark.key.transport.to_string(),
        route_no: bookmark.key.route_no.clone(),
        direction: bookmark.key.direction.to_string(),
        service_type: bookmark.key.service_type.clone(),
        stop_id: bookmark.key.stop_id.clone(),
        locale: bookmark.key.locale.clone(),
        enabled: bookmark.enabled.then(|| String::from("1")),
    };
    render(&state, locale, "bookmarks/edit.html", {
        let mut ctx = bookmark_form_ctx(&state, locale, &form, &BTreeMap::new(), true);
        if let Some(obj) = ctx.as_object_mut() {
            obj.insert("path".to_owned(), json!(request_path(&uri)));
        }
        ctx
    })
}

fn find_bookmark(state: &AppState, id: i64) -> Option<Bookmark> {
    state
        .deps
        .storage
        .list_bookmarks(None)
        .ok()?
        .into_iter()
        .find(|b| b.id == id)
}

async fn bookmark_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<BookmarkForm>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let label = |id: &str| state.i18n.tr(locale, id, &[]);
    let mut errors: BTreeMap<&'static str, String> = BTreeMap::new();
    let transport = form.selected_transport();
    if transport.is_none() {
        errors.insert("transport", label("invalid-transport"));
    }
    if form.route_no.trim().is_empty() {
        errors.insert("route_no", label("empty-route"));
    }
    if form.stop_id.trim().is_empty() {
        errors.insert("stop_id", label("empty-stop"));
    }
    let direction: u8 = form.direction.trim().parse().unwrap_or(255);
    if direction > 1 {
        errors.insert("direction", label("invalid-direction"));
    }
    let key_locale = if matches!(form.locale.as_str(), "en" | "zh_Hant_HK") {
        form.locale.clone()
    } else {
        "en".to_owned()
    };
    if !errors.is_empty() {
        let ctx = bookmark_form_ctx(&state, locale, &form, &errors, form.id != 0);
        let mut body = render(&state, locale, "bookmarks/_form.html", ctx);
        *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return body;
    }

    let existing = if form.id == 0 {
        None
    } else {
        find_bookmark(&state, form.id)
    };
    let ordering = existing.as_ref().map_or_else(
        || {
            state
                .deps
                .storage
                .list_bookmarks(form.selected_group())
                .map_or(1, |list| {
                    list.iter().map(|b| b.ordering).max().unwrap_or(0) + 1
                })
        },
        |b| b.ordering,
    );
    let bookmark = Bookmark {
        id: form.id,
        group_id: form.selected_group(),
        key: crate::contracts::schedule::BookmarkKey {
            transport: transport.unwrap_or(Transport::Kmb),
            route_no: form.route_no.trim().to_owned(),
            direction,
            service_type: form.service_type.trim().to_owned(),
            stop_id: form.stop_id.trim().to_owned(),
            locale: key_locale,
        },
        ordering,
        enabled: form.enabled.is_some(),
        created_at: existing.as_ref().and_then(|b| b.created_at),
        updated_at: None,
    };
    match state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upsert_bookmark(&bookmark)
    {
        Ok(_) => mutation_response(&headers, "/bookmarks?notice=saved", || {
            bookmarks_sse(&state, locale, Some(NOTICE_SAVED))
        }),
        Err(err) => {
            errors.insert("transport", err.to_string());
            let ctx = bookmark_form_ctx(&state, locale, &form, &errors, form.id != 0);
            let mut body = render(&state, locale, "bookmarks/_form.html", ctx);
            *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            body
        }
    }
}

async fn bookmark_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    match state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .delete_bookmark(id)
    {
        Ok(()) | Err(crate::storage::StorageError::NotFound) => {
            mutation_response(&headers, "/bookmarks", || {
                bookmarks_sse(&state, locale, None)
            })
        }
        Err(err) => read_failed(locale, err),
    }
}

async fn bookmark_toggle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let Some(mut bookmark) = find_bookmark(&state, id) else {
        return Redirect::to("/bookmarks").into_response();
    };
    bookmark.enabled = !bookmark.enabled;
    let result = state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upsert_bookmark(&bookmark);
    match result {
        Ok(_) | Err(crate::storage::StorageError::NotFound) => {
            mutation_response(&headers, "/bookmarks", || {
                bookmarks_sse(&state, locale, None)
            })
        }
        Err(err) => read_failed(locale, err),
    }
}

async fn bookmark_move(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let up = uri.query().is_none_or(|q| !q.contains("dir=down"));
    let Some(bookmark) = find_bookmark(&state, id) else {
        return Redirect::to("/bookmarks").into_response();
    };
    let siblings: Vec<Bookmark> = state
        .deps
        .storage
        .list_bookmarks(bookmark.group_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|b| b.id != bookmark.id)
        .collect();
    let (lower, higher): (Vec<&Bookmark>, Vec<&Bookmark>) = siblings
        .iter()
        .partition(|b| b.ordering < bookmark.ordering);
    let (target, new_ordering) = if up {
        (
            higher.last().map(|b| (*b).clone()),
            higher.iter().map(|b| b.ordering).max(),
        )
    } else {
        (
            lower.first().map(|b| (*b).clone()),
            lower.iter().map(|b| b.ordering).min(),
        )
    };
    let Some(target) = target else {
        return Redirect::to("/bookmarks").into_response();
    };
    let Some(new_ordering) = new_ordering else {
        return Redirect::to("/bookmarks").into_response();
    };
    let mut store = state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut swapped = target;
    swapped.ordering = bookmark.ordering;
    let _ = store.upsert_bookmark(&swapped);
    let mut moved = bookmark;
    moved.ordering = new_ordering;
    let _ = store.upsert_bookmark(&moved);
    let locale = locale_for(&state, &headers);
    mutation_response(&headers, "/bookmarks", || {
        bookmarks_sse(&state, locale, None)
    })
}

// ---------------------------------------------------------------- groups

#[derive(Debug, Deserialize)]
struct GroupForm {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
}

async fn groups_list(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    let locale = locale_for(&state, &headers);
    let mut ctx = groups_list_ctx(&state);
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(&uri)));
        obj.insert("form".to_owned(), json!({ "id": 0, "name": "" }));
        obj.insert("errors".to_owned(), json!({}));
    }
    render(&state, locale, "groups/index.html", ctx)
}

fn groups_list_ctx(state: &AppState) -> Value {
    let groups = state.deps.storage.list_groups().unwrap_or_default();
    let bookmarks = state.deps.storage.list_bookmarks(None).unwrap_or_default();
    let schedules = state.deps.storage.list_schedules().unwrap_or_default();
    let rows: Vec<Value> = groups
        .iter()
        .map(|g| {
            json!({
                "id": g.id,
                "name": g.name,
                "bookmark_count": bookmarks.iter().filter(|b| b.group_id == Some(g.id)).count(),
                "schedule_count": schedules.iter().filter(|s| s.group_id == Some(g.id)).count(),
            })
        })
        .collect();
    json!({ "groups": rows })
}

fn groups_sse(state: &AppState, locale: Locale, notice: Option<&str>) -> Response {
    let body = render_fragment(state, locale, "groups/_list.html", groups_list_ctx(state));
    sse_response(&[
        patch_event(body, "#groups", ElementPatchMode::Inner),
        notice_event(state, locale, notice),
    ])
}

async fn groups_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<GroupForm>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let name = form.name.trim().to_owned();
    if name.is_empty() {
        return mutation_response(&headers, "/groups", || groups_sse(&state, locale, None));
    }
    let group = BookmarkGroup { id: form.id, name };
    match state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upsert_group(&group)
    {
        Ok(_) => mutation_response(&headers, "/groups?notice=saved", || {
            groups_sse(&state, locale, Some(NOTICE_SAVED))
        }),
        Err(crate::storage::StorageError::UniqueName) => {
            let err = state.i18n.tr(locale, "duplicate-name", &[]);
            let mut body = render(
                &state,
                locale,
                "groups/index.html",
                json!({
                    "path": request_path(&uri),
                    "groups": [],
                    "form": { "id": form.id, "name": form.name },
                    "errors": { "name": err },
                }),
            );
            *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            body
        }
        Err(err) => read_failed(locale, err),
    }
}

async fn groups_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<GroupForm>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let result = state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .delete_group(form.id);
    match result {
        Ok(()) | Err(crate::storage::StorageError::NotFound) => {
            mutation_response(&headers, "/groups", || groups_sse(&state, locale, None))
        }
        Err(err) => read_failed(locale, err),
    }
}

// ---------------------------------------------------------------- schedules

#[derive(Debug, Deserialize)]
struct ScheduleForm {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    group_id: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    every_n: String,
    #[serde(default)]
    at_minute: String,
    #[serde(default)]
    hour: String,
    #[serde(default)]
    minute: String,
    #[serde(default)]
    weekday: Vec<String>,
    #[serde(default)]
    custom: String,
    #[serde(default)]
    eta_format: String,
    #[serde(default)]
    layout: String,
    #[serde(default)]
    is_partial: Option<String>,
    #[serde(default)]
    partial_cycle: String,
    #[serde(default)]
    enabled: Option<String>,
}

impl ScheduleForm {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "group_id": self.group_id,
            "every_n": self.every_n,
            "at_minute": self.at_minute,
            "hour": self.hour,
            "minute": self.minute,
            "custom": self.custom,
            "eta_format": self.eta_format,
            "layout": self.layout,
            "is_partial": self.is_partial.is_some(),
            "partial_cycle": self.partial_cycle,
            "enabled": self.enabled.is_some(),
        })
    }

    fn picker(&self) -> CronPicker {
        let parse = |text: &str| -> Option<u32> { text.trim().parse().ok() };
        CronPicker {
            mode: CronMode::parse(&self.mode),
            every_n: parse(&self.every_n),
            at_minute: parse(&self.at_minute),
            hour: parse(&self.hour),
            minute: parse(&self.minute),
            weekdays: self
                .weekday
                .iter()
                .filter_map(|d| d.trim().parse::<u8>().ok())
                .filter(|d| *d <= 6)
                .collect(),
            custom: self.custom.clone(),
        }
    }

    fn selected_group(&self) -> Option<i64> {
        if self.group_id.trim().is_empty() {
            None
        } else {
            self.group_id.trim().parse().ok()
        }
    }
}

async fn schedules_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let locale = locale_for(&state, &headers);
    let mut ctx = schedules_list_ctx(&state, locale);
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(&uri)));
    }
    render(&state, locale, "schedules/index.html", ctx)
}

fn schedules_list_ctx(state: &AppState, locale: Locale) -> Value {
    let schedules = state.deps.storage.list_schedules().unwrap_or_default();
    let groups = schedule_labels(state);
    let rows: Vec<Value> = schedules
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "cron": s.cron,
                "group_label": s.group_id.and_then(|id| groups.get(&id).cloned()).unwrap_or_default(),
                "format_label": format_label(state, locale, s.eta_format),
                "layout_label": layout_label(state, locale, &s.layout),
                "is_partial": s.is_partial,
                "partial_label": s.partial_cycle.to_string(),
                "next_run": cron::next_run(&s.cron).unwrap_or_else(|| state.i18n.tr(locale, "never-runs", &[])),
                "enabled": s.enabled,
            })
        })
        .collect();
    json!({ "schedules": rows })
}

fn schedules_sse(state: &AppState, locale: Locale, notice: Option<&str>) -> Response {
    let body = render_fragment(
        state,
        locale,
        "schedules/_list.html",
        schedules_list_ctx(state, locale),
    );
    sse_response(&[
        patch_event(body, "#schedules", ElementPatchMode::Inner),
        notice_event(state, locale, notice),
    ])
}

fn schedule_form_ctx(
    state: &AppState,
    locale: Locale,
    form: &ScheduleForm,
    errors: &BTreeMap<&'static str, String>,
    editing: bool,
    cron_display: &str,
    next_run: Option<&str>,
) -> Value {
    let picker = form.picker();
    let mode_options: Vec<Value> = [
        (CronMode::Minutes, "mode-minutes"),
        (CronMode::Hourly, "mode-hourly"),
        (CronMode::Daily, "mode-daily"),
        (CronMode::Weekdays, "mode-weekdays"),
        (CronMode::Custom, "mode-custom"),
    ]
    .iter()
    .map(|(value, id)| {
        option(
            match value {
                CronMode::Minutes => "minutes",
                CronMode::Hourly => "hourly",
                CronMode::Daily => "daily",
                CronMode::Weekdays => "weekdays",
                CronMode::Custom => "custom",
            },
            &state.i18n.tr(locale, id, &[]),
            *value == picker.mode,
        )
    })
    .collect();
    let format = parse_format(&form.eta_format).unwrap_or(EtaFormat::Mixed);
    let layout = scheduler::parse_layout(&form.layout).unwrap_or(Layout::Auto);
    let days: Vec<Value> = (0u8..=6)
        .map(|d| {
            json!({
                "value": d,
                "label": state.i18n.tr(locale, &format!("day-{d}"), &[]),
                "checked": picker.weekdays.contains(&d),
            })
        })
        .collect();
    let error_values: BTreeMap<String, String> = errors
        .iter()
        .map(|(key, message)| ((*key).to_owned(), message.clone()))
        .collect();
    json!({
        "editing": editing,
        "form": form.to_json(),
        "errors": error_values,
        "group_options": group_options(state, locale, form.selected_group()),
        "mode_options": mode_options,
        "days": days,
        "format_options": format_options(state, locale, format),
        "layout_options": layout_options(state, locale, &layout),
        "cron_display": cron_display,
        "next_run": next_run,
        "picker_signals": html_attr_json(&json!({
            "mode": form.mode,
            "everyN": form.every_n,
            "atMinute": form.at_minute,
            "hour": form.hour,
            "minute": form.minute,
            "custom": form.custom,
            "weekday": picker.weekdays,
        })),
    })
}

fn default_schedule_form() -> ScheduleForm {
    let mut form = ScheduleForm::empty();
    form.mode = "daily".into();
    form.hour = "7".into();
    form.minute = "30".into();
    form.every_n = "2".into();
    form.at_minute = "0".into();
    form.eta_format = "mixed".into();
    form.layout = "auto".into();
    form.partial_cycle = "5".into();
    form.enabled = Some(String::from("1"));
    form
}

impl ScheduleForm {
    fn empty() -> Self {
        ScheduleForm {
            id: 0,
            name: String::new(),
            group_id: String::new(),
            mode: String::new(),
            every_n: String::new(),
            at_minute: String::new(),
            hour: String::new(),
            minute: String::new(),
            weekday: Vec::new(),
            custom: String::new(),
            eta_format: String::new(),
            layout: String::new(),
            is_partial: None,
            partial_cycle: String::new(),
            enabled: None,
        }
    }
}

async fn schedule_new(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let locale = locale_for(&state, &headers);
    let form = default_schedule_form();
    let expr = cron::compose(&form.picker()).unwrap_or_default();
    let next = cron::next_run(&expr);
    render(&state, locale, "schedules/new.html", {
        let mut ctx = schedule_form_ctx(
            &state,
            locale,
            &form,
            &BTreeMap::new(),
            false,
            &expr,
            next.as_deref(),
        );
        if let Some(obj) = ctx.as_object_mut() {
            obj.insert("path".to_owned(), json!(request_path(&uri)));
        }
        ctx
    })
}

async fn schedule_edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let Some(schedule) = state
        .deps
        .storage
        .list_schedules()
        .ok()
        .and_then(|list| list.into_iter().find(|s| s.id == id))
    else {
        return error_page(&state, locale, StatusCode::NOT_FOUND, "not-found");
    };
    let (mode, picker) = cron::detect(&schedule.cron);
    let form = ScheduleForm {
        id: schedule.id,
        name: schedule.name.clone().unwrap_or_default(),
        group_id: schedule
            .group_id
            .map_or_else(String::new, |g| g.to_string()),
        mode: match mode {
            CronMode::Minutes => "minutes",
            CronMode::Hourly => "hourly",
            CronMode::Daily => "daily",
            CronMode::Weekdays => "weekdays",
            CronMode::Custom => "custom",
        }
        .to_owned(),
        every_n: picker.every_n.map_or_else(String::new, |n| n.to_string()),
        at_minute: picker.at_minute.map_or_else(String::new, |n| n.to_string()),
        hour: picker.hour.map_or_else(String::new, |n| n.to_string()),
        minute: picker.minute.map_or_else(String::new, |n| n.to_string()),
        weekday: picker.weekdays.iter().map(u8::to_string).collect(),
        custom: picker.custom,
        eta_format: schedule.eta_format.to_string(),
        layout: layout_form_value(&schedule.layout),
        is_partial: schedule.is_partial.then(|| String::from("1")),
        partial_cycle: schedule.partial_cycle.to_string(),
        enabled: schedule.enabled.then(|| String::from("1")),
    };
    render(&state, locale, "schedules/edit.html", {
        let next = cron::next_run(&schedule.cron);
        let mut ctx = schedule_form_ctx(
            &state,
            locale,
            &form,
            &BTreeMap::new(),
            true,
            &schedule.cron,
            next.as_deref(),
        );
        if let Some(obj) = ctx.as_object_mut() {
            obj.insert("path".to_owned(), json!(request_path(&uri)));
        }
        ctx
    })
}

fn layout_form_value(layout: &Layout) -> String {
    match layout {
        Layout::Auto => "auto".to_owned(),
        Layout::Canonical { class, format } => format!("{class}.{format}"),
        Layout::OverrideFile {
            panel,
            class,
            format,
        } => format!("override:{panel}.{class}.{format}"),
    }
}

/// Parse and validate the schedule form's derived fields (cron composed
/// server-side through the scheduler's parser, format/layout/cycle);
/// field-level errors go into `errors` (spec §8: validate at save).
fn schedule_fields(
    state: &AppState,
    locale: Locale,
    form: &ScheduleForm,
    errors: &mut BTreeMap<&'static str, String>,
) -> (String, EtaFormat, Layout, u32) {
    let label = |id: &str| state.i18n.tr(locale, id, &[]);
    let picker = form.picker();
    let mut cron_expr = String::new();
    match cron::compose(&picker) {
        Ok(expr) => match cron::validate(&expr) {
            Ok(valid) => cron_expr = valid,
            Err(detail) => {
                errors.insert(
                    "cron",
                    state
                        .i18n
                        .tr(locale, "invalid-cron", &[("detail", &detail)]),
                );
            }
        },
        Err(field) => {
            errors.insert("cron", label(&field));
        }
    }
    let eta_format = if let Some(format) = parse_format(&form.eta_format) {
        format
    } else {
        errors.insert("eta_format", label("invalid-format"));
        EtaFormat::Mixed
    };
    let layout = if let Ok(layout) = scheduler::parse_layout(&form.layout) {
        layout
    } else {
        errors.insert("layout", label("invalid-layout"));
        Layout::Auto
    };
    let partial_cycle = if form.partial_cycle.trim().is_empty() {
        0
    } else if let Ok(cycle) = form.partial_cycle.trim().parse::<u32>() {
        cycle
    } else {
        errors.insert("partial_cycle", label("invalid-cycle"));
        0
    };
    (cron_expr, eta_format, layout, partial_cycle)
}

async fn schedule_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let locale = locale_for(&state, &headers);
    let form = ScheduleForm::from_body(&body);
    let mut errors: BTreeMap<&'static str, String> = BTreeMap::new();
    let (cron_expr, eta_format, layout, partial_cycle) =
        schedule_fields(&state, locale, &form, &mut errors);

    if !errors.is_empty() {
        let ctx = schedule_form_ctx(
            &state,
            locale,
            &form,
            &errors,
            form.id != 0,
            &cron_expr,
            None,
        );
        let mut body = render(&state, locale, "schedules/_form.html", ctx);
        *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return body;
    }

    let existing = if form.id == 0 {
        None
    } else {
        state
            .deps
            .storage
            .list_schedules()
            .ok()
            .and_then(|list| list.into_iter().find(|s| s.id == form.id))
    };
    let schedule = Schedule {
        id: form.id,
        cron: cron_expr,
        name: {
            let name = form.name.trim().to_owned();
            (!name.is_empty()).then_some(name)
        },
        group_id: form.selected_group(),
        eta_format,
        layout,
        is_partial: form.is_partial.is_some(),
        partial_cycle,
        enabled: form.enabled.is_some(),
        created_at: existing.as_ref().and_then(|s| s.created_at),
        updated_at: None,
    };
    match state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upsert_schedule(&schedule)
    {
        Ok(_) => mutation_response(&headers, "/schedules?notice=saved", || {
            schedules_sse(&state, locale, Some(NOTICE_SAVED))
        }),
        Err(err) => {
            errors.insert("cron", err.to_string());
            let ctx = schedule_form_ctx(
                &state,
                locale,
                &form,
                &errors,
                form.id != 0,
                &schedule.cron,
                None,
            );
            let mut body = render(&state, locale, "schedules/_form.html", ctx);
            *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            body
        }
    }
}

async fn schedule_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let result = state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .delete_schedule(id);
    match result {
        Ok(()) | Err(crate::storage::StorageError::NotFound) => {
            mutation_response(&headers, "/schedules", || {
                schedules_sse(&state, locale, None)
            })
        }
        Err(err) => read_failed(locale, err),
    }
}

async fn schedule_toggle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let mut schedule = match state.deps.storage.list_schedules() {
        Ok(list) => list.into_iter().find(|s| s.id == id),
        Err(err) => return read_failed(locale, err),
    };
    let Some(schedule) = schedule.as_mut() else {
        return Redirect::to("/schedules").into_response();
    };
    schedule.enabled = !schedule.enabled;
    let result = state
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upsert_schedule(schedule);
    match result {
        Ok(_) | Err(crate::storage::StorageError::NotFound) => {
            mutation_response(&headers, "/schedules", || {
                schedules_sse(&state, locale, None)
            })
        }
        Err(err) => read_failed(locale, err),
    }
}

async fn schedule_refresh(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let notice = if spawn_tick(&state, id) {
        NOTICE_REFRESH_QUEUED
    } else {
        NOTICE_REFRESH_UNWIRED
    };
    mutation_response(&headers, &format!("/status?notice={notice}"), || {
        status_sse(&state, locale, Some(notice))
    })
}

// ---------------------------------------------------------------- logs page

async fn logs_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let filter = query
        .get("schedule")
        .and_then(|value| value.trim().parse::<i64>().ok());
    let rows: Vec<Value> = read_logs(&state, locale, filter, 50)
        .into_iter()
        .map(|row| {
            json!({
                "time": row.time,
                "schedule_label": row.schedule_label,
                "format_label": row.format_label,
                "layout": row.layout,
                "is_partial": row.is_partial,
                "error_message": row.error_message.unwrap_or_default(),
            })
        })
        .collect();
    let labels = schedule_labels(&state);
    let schedule_options: Vec<Value> = labels
        .iter()
        .map(|(id, label)| option(id.to_string(), label.as_str(), filter == Some(*id)))
        .collect();
    render(
        &state,
        locale,
        "logs/index.html",
        json!({
            "path": request_path(&uri),
            "rows": rows,
            "schedule_options": schedule_options,
            "filter": filter,
        }),
    )
}

// ---------------------------------------------------------------- dumps

struct DumpEntry {
    file: String,
    schedule_label: String,
    mtime: String,
}

fn safe_dump_name(file: &str) -> bool {
    !file.is_empty()
        && !file.starts_with('.')
        && !file.contains("..")
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn list_dumps(state: &AppState) -> Vec<DumpEntry> {
    let labels = schedule_labels(state);
    let Ok(entries) = std::fs::read_dir(&state.paths.screen_dump_dir) else {
        return Vec::new();
    };
    let mut dumps: Vec<DumpEntry> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !safe_dump_name(&name) {
                return None;
            }
            let id: Option<i64> = name
                .split(['-', '_', '.'])
                .next()
                .and_then(|head| head.parse().ok());
            let modified = entry.metadata().and_then(|m| m.modified()).ok();
            let mtime = format_time(modified.map(|t| {
                i64::try_from(
                    t.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                )
                .unwrap_or(0)
            }));
            Some(DumpEntry {
                schedule_label: id
                    .and_then(|id| labels.get(&id).cloned())
                    .unwrap_or_else(|| name.clone()),
                file: name,
                mtime,
            })
        })
        .collect();
    dumps.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    dumps
}

async fn dumps_page(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    let locale = locale_for(&state, &headers);
    let dumps: Vec<Value> = list_dumps(&state)
        .into_iter()
        .map(|d| json!({ "file": d.file, "schedule_label": d.schedule_label, "mtime": d.mtime }))
        .collect();
    render(
        &state,
        locale,
        "dumps/index.html",
        json!({ "path": request_path(&uri), "dumps": dumps }),
    )
}

async fn dump_file(State(state): State<Arc<AppState>>, Path(file): Path<String>) -> Response {
    if !safe_dump_name(&file) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let path = state.paths.screen_dump_dir.join(&file);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let content_type = if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("png"))
            {
                "image/png"
            } else {
                "application/octet-stream"
            };
            ([(header::CONTENT_TYPE, content_type)], bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

// ---------------------------------------------------------------- status

async fn status_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let notice = notice_from_query(&query);
    let mut ctx = status_ctx(&state, locale);
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(&uri)));
        obj.insert("notice".to_owned(), json!(notice));
    }
    render(&state, locale, "status/index.html", ctx)
}

fn status_ctx(state: &AppState, locale: Locale) -> Value {
    let display: DisplayState = state.deps.display.state();
    let labels = schedule_labels(state);
    let ledger = state
        .ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let runs: Vec<Value> = ledger
        .values()
        .map(|report| {
            let schedule_label = match report.schedule_id {
                GLOBAL_REFRESH_ID => state.i18n.tr(locale, "all-schedules", &[]),
                id => labels.get(&id).cloned().unwrap_or_else(|| id.to_string()),
            };
            json!({
                "schedule_label": schedule_label,
                "running": report.running,
                "failed": report.failed,
                "message": report.message,
            })
        })
        .collect();
    json!({
        "clock_sane": state.deps.scheduler.is_sane(),
        "panel_id": display.panel_id.as_ref().map(|p| p.0.clone()),
        "panel_ok": matches!(display.last_result, Some(Ok(()))),
        "panel_error": display.last_result.as_ref().and_then(|r| r.as_ref().err()).cloned(),
        "error_count": display.error_count,
        "dedupe_hits": display.dedupe_hits,
        "refresh_runs": runs,
    })
}

fn status_sse(state: &AppState, locale: Locale, notice: Option<&str>) -> Response {
    let body = render_fragment(
        state,
        locale,
        "status/_status.html",
        status_ctx(state, locale),
    );
    sse_response(&[
        patch_event(body, "#status", ElementPatchMode::Inner),
        notice_event(state, locale, notice),
    ])
}

/// shortcut: emits one patch with `retry: 5000`; the client reconnects with
/// `@get('/status/events', {retry: 'always', retryScaler: 1})` instead of a
/// server-held stream; upgrade: add a stream combinator dep for a persistent
/// 5 s server-side interval.
async fn status_events(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let locale = locale_for(&state, &headers);
    let body = render_fragment(
        &state,
        locale,
        "status/_status.html",
        status_ctx(&state, locale),
    );
    let event = PatchElements::new(body)
        .selector("#status")
        .mode(ElementPatchMode::Inner)
        .retry(Duration::from_secs(5))
        .into_datastar_event();
    sse_response(&[event])
}

// ---------------------------------------------------------------- panel

impl ScheduleForm {
    /// Parse the form body by hand: repeated `weekday` keys must collect
    /// into a list, which `axum::Form`'s urlencoded deserializer refuses.
    fn from_body(bytes: &[u8]) -> Self {
        let mut form = ScheduleForm::empty();
        let mut weekdays = Vec::new();
        for (key, value) in form_pairs(bytes) {
            match key.as_str() {
                "id" => form.id = value.parse().unwrap_or(0),
                "name" => form.name = value,
                "group_id" => form.group_id = value,
                "mode" => form.mode = value,
                "every_n" => form.every_n = value,
                "at_minute" => form.at_minute = value,
                "hour" => form.hour = value,
                "minute" => form.minute = value,
                "weekday" => weekdays.push(value),
                "custom" => form.custom = value,
                "eta_format" => form.eta_format = value,
                "layout" => form.layout = value,
                "is_partial" => form.is_partial = Some(value),
                "partial_cycle" => form.partial_cycle = value,
                "enabled" => form.enabled = Some(value),
                _ => {}
            }
        }
        form.weekday = weekdays;
        form
    }
}

/// `application/x-www-form-urlencoded` pairs with repeated keys kept.
fn form_pairs(bytes: &[u8]) -> Vec<(String, String)> {
    let text = std::str::from_utf8(bytes).unwrap_or("");
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (url_decode(key), url_decode(value))
        })
        .collect()
}

fn url_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push(hi * 16 + lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct PanelForm {
    #[serde(default)]
    panel_id: String,
    #[serde(default)]
    rotation: String,
    #[serde(default)]
    dry_run: Option<String>,
}

fn panel_options(state: &AppState, locale: Locale, selected: &str) -> Vec<Value> {
    seed_registry()
        .iter()
        .map(|d| {
            option(
                d.id.0.clone(),
                &format!("{} · {}×{}", d.id.0, d.width, d.height),
                d.id.0 == selected,
            )
        })
        .chain(std::iter::once(option(
            String::new(),
            &state.i18n.tr(locale, "please-select", &[]),
            selected.is_empty(),
        )))
        .collect()
}

async fn panel_page(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    let locale = locale_for(&state, &headers);
    let current = Config::load(&state.paths.config_path).map_or_else(
        |_| crate::config::PanelConfig::default(),
        |config| config.panel,
    );
    let mut ctx = panel_form_ctx(
        &state,
        locale,
        &current.id,
        current.rotation,
        current.dry_run,
        &json!({}),
    );
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(&uri)));
    }
    render(&state, locale, "panel/index.html", ctx)
}

fn panel_form_ctx(
    state: &AppState,
    locale: Locale,
    selected_id: &str,
    rotation: u16,
    dry_run: bool,
    errors: &Value,
) -> Value {
    json!({
        "panel_options": panel_options(state, locale, selected_id),
        "rotation_options": rotation_options(state, locale, rotation),
        "dry_run": dry_run,
        "errors": errors,
    })
}

fn rotation_options(state: &AppState, locale: Locale, selected: u16) -> Vec<Value> {
    let _ = (state, locale);
    [0u16, 90, 180, 270]
        .iter()
        .map(|r| option(r.to_string(), &format!("{r}°"), selected == *r))
        .collect()
}

/// Save the panel configuration. Validation mirrors `Config::validate`
/// exactly (spec §8: unknown panel id / bad rotation rejected at save),
/// then the values are written back to the same file atomically.
async fn panel_save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<PanelForm>,
) -> Response {
    let locale = locale_for(&state, &headers);
    let label = |id: &str| state.i18n.tr(locale, id, &[]);
    let mut errors: BTreeMap<&'static str, String> = BTreeMap::new();
    if find_panel(&form.panel_id).is_none() {
        errors.insert("panel_id", label("unknown-panel"));
    }
    let rotation = form.rotation.trim().parse::<u16>().unwrap_or(u16::MAX);
    if !matches!(rotation, 0 | 90 | 180 | 270) {
        errors.insert("rotation", label("bad-rotation"));
    }
    if !errors.is_empty() {
        return panel_save_error(&state, locale, &uri, &form, &errors, None);
    }
    let existing = match Config::load(&state.paths.config_path) {
        Ok(config) => config,
        Err(ConfigError::Read { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            crate::web::default_config()
        }
        Err(err) => {
            return panel_save_error(&state, locale, &uri, &form, &errors, Some(err.to_string()));
        }
    };
    let mut config = existing;
    config.panel.id.clone_from(&form.panel_id);
    config.panel.rotation = rotation;
    config.panel.dry_run = form.dry_run.is_some();
    if let Err(err) = config.validate() {
        return panel_save_error(&state, locale, &uri, &form, &errors, Some(err.to_string()));
    }
    let body = match toml::to_string_pretty(&config) {
        Ok(body) => body,
        Err(err) => {
            return panel_save_error(&state, locale, &uri, &form, &errors, Some(err.to_string()));
        }
    };
    let mut tmp_os = state.paths.config_path.as_os_str().to_owned();
    tmp_os.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp_os);
    match std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &state.paths.config_path))
    {
        Ok(()) => mutation_response(&headers, "/panel?notice=config-saved", || {
            let form = render_fragment(
                &state,
                locale,
                "panel/_form.html",
                panel_form_ctx(
                    &state,
                    locale,
                    &config.panel.id,
                    config.panel.rotation,
                    config.panel.dry_run,
                    &json!({}),
                ),
            );
            sse_response(&[
                patch_event(form, "#panel-form", ElementPatchMode::Inner),
                notice_event(&state, locale, Some(NOTICE_CONFIG_SAVED)),
            ])
        }),
        Err(err) => panel_save_error(&state, locale, &uri, &form, &errors, Some(err.to_string())),
    }
}

fn panel_save_error(
    state: &AppState,
    locale: Locale,
    uri: &Uri,
    form: &PanelForm,
    errors: &BTreeMap<&'static str, String>,
    detail: Option<String>,
) -> Response {
    let mut error_values: BTreeMap<String, String> = errors
        .iter()
        .map(|(key, message)| ((*key).to_owned(), message.clone()))
        .collect();
    if let Some(detail) = detail {
        error_values.insert(
            "panel_id".to_owned(),
            state
                .i18n
                .tr(locale, "config-failed", &[("detail", &detail)]),
        );
    }
    let current = Config::load(&state.paths.config_path).map_or_else(
        |_| crate::config::PanelConfig::default(),
        |config| config.panel,
    );
    let mut ctx = panel_form_ctx(
        state,
        locale,
        &current.id,
        form.rotation.trim().parse().unwrap_or(0),
        form.dry_run.is_some(),
        &json!(error_values),
    );
    if let Some(obj) = ctx.as_object_mut() {
        obj.insert("path".to_owned(), json!(request_path(uri)));
    }
    let mut body = render(state, locale, "panel/index.html", ctx);
    *body.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    body
}

// ---------------------------------------------------------------- fallback

async fn fallback_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let locale = locale_for(&state, &headers);
    error_page(&state, locale, StatusCode::NOT_FOUND, "not-found")
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::contracts::frame::{Channel, RenderFrame};
    use crate::contracts::schedule::{Layout, RefreshLog};
    use crate::display::{ActorConfig, spawn_display_actor};
    use crate::panel::emu::EmuBackend;
    use crate::scheduler::Scheduler;
    use crate::storage::{SqliteStorage, Storage, StorageError};
    use crate::web::TickRunner;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Test adapter: `WebDeps.storage` needs `Send + Sync` but the SQLite
    /// connection is `!Sync`; the daemon lane will own the real wrapper —
    /// tests use the same mutex delegation it will need.
    struct LockedStorage(Mutex<SqliteStorage>);

    impl Storage for LockedStorage {
        fn list_groups(&self) -> Result<Vec<BookmarkGroup>, StorageError> {
            self.0.lock().unwrap().list_groups()
        }
        fn upsert_group(&mut self, group: &BookmarkGroup) -> Result<BookmarkGroup, StorageError> {
            self.0.lock().unwrap().upsert_group(group)
        }
        fn delete_group(&mut self, id: i64) -> Result<(), StorageError> {
            self.0.lock().unwrap().delete_group(id)
        }
        fn list_bookmarks(&self, group: Option<i64>) -> Result<Vec<Bookmark>, StorageError> {
            self.0.lock().unwrap().list_bookmarks(group)
        }
        fn upsert_bookmark(&mut self, bookmark: &Bookmark) -> Result<Bookmark, StorageError> {
            self.0.lock().unwrap().upsert_bookmark(bookmark)
        }
        fn delete_bookmark(&mut self, id: i64) -> Result<(), StorageError> {
            self.0.lock().unwrap().delete_bookmark(id)
        }
        fn move_bookmark(
            &mut self,
            id: i64,
            group: Option<i64>,
            ordering: i64,
        ) -> Result<(), StorageError> {
            self.0.lock().unwrap().move_bookmark(id, group, ordering)
        }
        fn list_schedules(&self) -> Result<Vec<Schedule>, StorageError> {
            self.0.lock().unwrap().list_schedules()
        }
        fn upsert_schedule(&mut self, schedule: &Schedule) -> Result<Schedule, StorageError> {
            self.0.lock().unwrap().upsert_schedule(schedule)
        }
        fn delete_schedule(&mut self, id: i64) -> Result<(), StorageError> {
            self.0.lock().unwrap().delete_schedule(id)
        }
        fn append_refresh_log(&mut self, log: &RefreshLog) -> Result<i64, StorageError> {
            self.0.lock().unwrap().append_refresh_log(log)
        }
        fn close(&mut self) -> Result<(), StorageError> {
            self.0.lock().unwrap().close()
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "paper-eta-web-{name}-{}-{}",
            std::process::id(),
            crate::web::COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_config(path: &Path) {
        std::fs::write(
            path,
            "[panel]\nid = \"epd3in7\"\nrotation = 0\ndry_run = false\n\n[locale]\nui_locale = \"en\"\neta_locale = \"zh_Hant_HK\"\n",
        )
        .unwrap();
    }

    fn test_state(dir: &Path) -> Arc<AppState> {
        write_config(&dir.join("config.toml"));
        let store = SqliteStorage::open(dir.join("paper_eta.db")).unwrap();
        let display = spawn_display_actor(
            Box::new(EmuBackend::new(dir.join("emu"), "epd3in7").unwrap()),
            ActorConfig::sidecar(dir),
        )
        .unwrap();
        let deps = crate::daemon::WebDeps {
            display,
            scheduler: Scheduler::new(),
            storage: Arc::new(LockedStorage(Mutex::new(store))),
            config: Config::load(&dir.join("config.toml")).unwrap(),
            config_path: dir.join("config.toml"),
            db_path: dir.join("paper_eta.db"),
            tick_runner: None,
        };
        let web_store = SqliteStorage::open(dir.join("paper_eta.db")).unwrap();
        Arc::new(AppState {
            deps,
            store: Mutex::new(web_store),
            i18n: crate::web::i18n::I18n::load().unwrap(),
            env: crate::web::templates::env().unwrap(),
            paths: crate::web::WebPaths {
                storage_dir: dir.to_path_buf(),
                screen_dump_dir: dir.join("dumps"),
                config_path: dir.join("config.toml"),
                db_path: dir.join("paper_eta.db"),
            },
            default_locale: Locale::En,
            ledger: Mutex::new(BTreeMap::new()),
            runner: Mutex::new(None),
        })
    }

    /// Run the router on an ephemeral port in its own runtime thread; the
    /// test thread issues plain blocking `ureq` requests (no tower dep).
    fn serve(state: Arc<AppState>) -> String {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                tx.send(addr).ok();
                axum::serve(listener, router(state)).await.unwrap();
            });
        });
        format!("http://{}", rx.recv().unwrap())
    }

    /// ureq agent: never follow redirects (we assert on Location) and never
    /// turn 4xx/5xx into call errors (we assert on those statuses too).
    fn agent() -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        ureq::Agent::new_with_config(config)
    }

    fn get(url: &str) -> (u16, String) {
        let mut res = agent().get(url).call().unwrap();
        (
            res.status().as_u16(),
            res.body_mut().read_to_string().unwrap(),
        )
    }

    fn get_status(url: &str) -> u16 {
        agent()
            .get(url)
            .call()
            .map_or(0, |res| res.status().as_u16())
    }

    fn post_form(url: &str, fields: &[(&str, &str)]) -> (u16, String, Option<String>) {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut res = agent()
            .post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .send(body.as_str())
            .unwrap();
        let location = res
            .headers()
            .get("location")
            .map(|v| v.to_str().unwrap().to_owned());
        (
            res.status().as_u16(),
            res.body_mut().read_to_string().unwrap(),
            location,
        )
    }

    fn seed_schedule(state: &AppState) -> Schedule {
        let schedule = Schedule {
            id: 0,
            cron: "*/5 * * * *".into(),
            name: Some("路線一".into()),
            group_id: None,
            eta_format: crate::contracts::eta::EtaFormat::Mixed,
            layout: Layout::Auto,
            is_partial: false,
            partial_cycle: 1,
            enabled: true,
            created_at: None,
            updated_at: None,
        };
        state
            .store
            .lock()
            .unwrap()
            .upsert_schedule(&schedule)
            .unwrap()
    }

    fn seed_logs(db: &Path, schedule_id: i64) {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute(
            "INSERT INTO refresh_logs (schedule_id, eta_format, layout, is_partial, error_message, created_at) \
             VALUES (?1, 'mixed', 'wide.mixed', 0, NULL, 1766000000)",
            rusqlite::params![schedule_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO refresh_logs (schedule_id, eta_format, layout, is_partial, error_message, created_at) \
             VALUES (NULL, 'relative', 'wide.relative', 1, 'api error', 1766000100)",
            [],
        )
        .unwrap();
    }

    fn post_form_datastar(url: &str, fields: &[(&str, &str)]) -> (u16, String, Option<String>) {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut res = agent()
            .post(url)
            .header(DATASTAR_REQUEST, "true")
            .header("content-type", "application/x-www-form-urlencoded")
            .send(body.as_str())
            .unwrap();
        let content_type = res
            .headers()
            .get("content-type")
            .map_or_default(|v| v.to_str().unwrap().to_owned());
        (
            res.status().as_u16(),
            format!(
                "{content_type}\n{}",
                res.body_mut().read_to_string().unwrap()
            ),
            None,
        )
    }

    // -- Datastar assets and SSE ------------------------------------------

    #[tokio::test]
    async fn datastar_js_is_served_with_javascript_content_type() {
        let dir = temp_dir("datastar-js");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        let mut res = agent()
            .get(&format!("{base}/assets/datastar.js"))
            .call()
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        assert!(
            res.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("javascript")),
            "datastar.js must be JavaScript"
        );
        let body = res.body_mut().read_to_string().unwrap();
        assert!(body.starts_with("// Datastar"), "{body}");
        assert_eq!(get_status(&format!("{base}/assets/app.js")), 404);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn status_events_returns_event_stream() {
        let dir = temp_dir("status-sse");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        let mut res = agent()
            .get(&format!("{base}/status/events"))
            .header(DATASTAR_REQUEST, "true")
            .call()
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        assert!(
            res.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("text/event-stream"))
        );
        let body = res.body_mut().read_to_string().unwrap();
        assert!(body.contains("event: datastar-patch-elements"), "{body}");
        assert!(body.contains("data: selector #status"), "{body}");
        assert!(body.contains("retry: 5000"), "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn datastar_save_patches_row_fragment() {
        let dir = temp_dir("ds-save");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        let (code, body, _) = post_form_datastar(
            &format!("{base}/bookmarks/save"),
            &[
                ("transport", "kmb"),
                ("route_no", "1A"),
                ("direction", "0"),
                ("service_type", "1"),
                ("stop_id", "S1"),
                ("locale", "en"),
                ("enabled", "1"),
            ],
        );
        assert_eq!(code, 200, "{body}");
        assert!(body.starts_with("text/event-stream"), "{body}");
        assert!(body.contains("event: datastar-patch-elements"), "{body}");
        assert!(body.contains("data: selector #bookmarks"), "{body}");
        assert!(body.contains("id=\"b-"), "{body}");
        assert!(body.contains("1A"), "{body}");
        assert!(body.contains("data: selector #notice"), "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cron_preview_with_header_patches_preview() {
        let dir = temp_dir("ds-cron");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        let signals = url_encode(&json!({"mode": "minutes", "everyN": "5"}).to_string());
        let mut res = agent()
            .get(&format!("{base}/cron/preview?datastar={signals}"))
            .header(DATASTAR_REQUEST, "true")
            .call()
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        assert!(
            res.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains("text/event-stream"))
        );
        let body = res.body_mut().read_to_string().unwrap();
        let body = body.replace("&#x2f;", "/");
        assert!(body.contains("event: datastar-patch-elements"), "{body}");
        assert!(body.contains("data: selector #cron-preview"), "{body}");
        assert!(body.contains("*/5 * * * *"), "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- i18n (T4.2) ------------------------------------------------------

    #[tokio::test]
    async fn no_raw_english_ui_strings_leak_into_pages() {
        let dir = temp_dir("i18n");
        let state = test_state(&dir);
        seed_schedule(&state);
        let base = serve(Arc::clone(&state));

        // The en dictionary is the whitelist: any visible English word must
        // be an FTL value (punctuation stripped) or a technical id
        // (template/panel ids).
        let mut allowed: std::collections::HashSet<String> = crate::web::i18n::EN_FTL
            .lines()
            .filter_map(|line| line.split_once(" = "))
            .flat_map(|(_, value)| {
                value
                    .split_whitespace()
                    .flat_map(|word| word.split(['-', '·', '/']))
                    .map(|word| {
                        word.trim_matches(|c: char| !c.is_ascii_alphanumeric())
                            .to_owned()
                    })
                    .filter(|word| !word.is_empty())
            })
            .collect();
        for token in [
            "wide",
            "square",
            "tall",
            "epd1in54",
            "epd1in54_V2",
            "epd3in7",
            "epd1in02",
            "epd4in2b_V2",
            "epd4in2b",
            "override:",
            "×",
        ] {
            allowed.insert(token.to_owned());
        }
        for page in [
            "/",
            "/bookmarks",
            "/groups",
            "/schedules",
            "/logs",
            "/dumps",
            "/status",
            "/panel",
        ] {
            let (_, html) = get(&format!("{base}{page}"));
            let text = strip_tags(&html);
            for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
                if word.len() >= 4
                    && word.chars().any(|c| c.is_ascii_alphabetic())
                    && word.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    assert!(
                        allowed.contains(word),
                        "{page}: untranslated word {word:?} in text: {text}"
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Strip markup and non-visible `<style>`/`<script>` contents.
    fn strip_tags(html: &str) -> String {
        let mut out = String::new();
        let mut in_raw = false;
        let mut chars = html.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '<' {
                let mut tag = String::new();
                for c in chars.by_ref() {
                    if c == '>' {
                        break;
                    }
                    tag.push(c);
                }
                let lower = tag.to_ascii_lowercase();
                if lower.starts_with("style") || lower.starts_with("script") {
                    in_raw = true;
                } else if lower.starts_with("/style") || lower.starts_with("/script") {
                    in_raw = false;
                }
                out.push(' ');
            } else if !in_raw {
                out.push(ch);
            }
        }
        out
    }

    #[tokio::test]
    async fn locale_cookie_switches_the_page() {
        let dir = temp_dir("locale");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        // cookie path
        let res = agent()
            .get(&format!("{base}/bookmarks"))
            .header("cookie", "lang=zh_Hant_HK")
            .call()
            .unwrap();
        let html = res.into_body().read_to_string().unwrap();
        assert!(html.contains("路線收藏"), "zh UI from cookie");
        assert!(html.contains("lang=\"zh_Hant_HK\""));
        // switch endpoint sets the cookie
        let res = agent()
            .get(&format!("{base}/lang?to=zh_Hant_HK&back=/bookmarks"))
            .call()
            .unwrap();
        assert_eq!(res.status().as_u16(), 303);
        let cookie = res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(cookie.starts_with("lang=zh_Hant_HK"), "{cookie}");
        // open-redirect guard: back must be local
        let res = agent()
            .get(&format!("{base}/lang?to=en&back=https://evil.example"))
            .call()
            .unwrap();
        let location = res
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(location, "/");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- bookmarks / groups CRUD ------------------------------------------

    #[tokio::test]
    async fn bookmark_group_crud_with_unique_name_error() {
        let dir = temp_dir("crud");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));

        let (code, _, _) = post_form(&format!("{base}/groups/save"), &[("name", "晨早班")]);
        assert_eq!(code, 303);
        let (_, html) = get(&format!("{base}/groups"));
        assert!(html.contains("晨早班"), "{html}");

        // duplicate name surfaces the error inline (422)
        let (code, html, _) = post_form(&format!("{base}/groups/save"), &[("name", "晨早班")]);
        assert_eq!(code, 422);
        assert!(
            html.contains("A group with this name already exists."),
            "{html}"
        );

        // bookmark create (plain POST)
        let (code, _, _) = post_form(
            &format!("{base}/bookmarks/save"),
            &[
                ("transport", "kmb"),
                ("route_no", "1A"),
                ("direction", "0"),
                ("service_type", "1"),
                ("stop_id", "S1"),
                ("locale", "zh_Hant_HK"),
                ("enabled", "1"),
            ],
        );
        assert_eq!(code, 303);
        let (_, html) = get(&format!("{base}/bookmarks"));
        assert!(html.contains("1A"));
        assert!(html.contains("KMB"));

        // validation error: empty route
        let (code, html, _) = post_form(
            &format!("{base}/bookmarks/save"),
            &[
                ("transport", "kmb"),
                ("route_no", ""),
                ("stop_id", "S1"),
                ("direction", "0"),
            ],
        );
        assert_eq!(code, 422);
        assert!(html.contains("Enter a route number."));

        // toggle -> disabled
        let bookmark = state.deps.storage.list_bookmarks(None).unwrap().remove(0);
        let (code, _, _) = post_form(&format!("{base}/bookmarks/{}/toggle", bookmark.id), &[]);
        assert_eq!(code, 303);
        let (_, html) = get(&format!("{base}/bookmarks"));
        assert!(html.contains("Disabled"));

        // delete
        let (code, _, _) = post_form(&format!("{base}/bookmarks/{}/delete", bookmark.id), &[]);
        assert_eq!(code, 303);
        assert!(
            state.deps.storage.list_bookmarks(None).unwrap().is_empty(),
            "bookmark should be gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- schedules + cron picker save-time validation ----------------------

    #[tokio::test]
    async fn schedule_cron_validated_at_save_and_stored_verbatim() {
        let dir = temp_dir("cron");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));

        // invalid custom cron: rejected with a field error, nothing stored
        let (code, html, _) = post_form(
            &format!("{base}/schedules/save"),
            &[
                ("mode", "custom"),
                ("custom", "0 0 0 * * *"),
                ("eta_format", "mixed"),
                ("layout", "auto"),
                ("partial_cycle", "5"),
            ],
        );
        assert_eq!(code, 422);
        assert!(html.contains("Not a valid schedule:"), "{html}");
        assert!(
            state.deps.storage.list_schedules().unwrap().is_empty(),
            "invalid cron must not be stored"
        );

        // valid custom cron: stored verbatim (never re-derived)
        let (code, body, _) = post_form(
            &format!("{base}/schedules/save"),
            &[
                ("mode", "custom"),
                ("custom", "*/7 * * * *"),
                ("name", "路線一"),
                ("eta_format", "mixed"),
                ("layout", "auto"),
                ("partial_cycle", "5"),
                ("enabled", "1"),
            ],
        );
        assert_eq!(code, 303, "{body}");
        let stored = &state.deps.storage.list_schedules().unwrap()[0];
        assert_eq!(stored.cron, "*/7 * * * *");
        assert_eq!(stored.name.as_deref(), Some("路線一"));

        // semantic picker: weekdays preset composes server-side
        let (code, body, _) = post_form(
            &format!("{base}/schedules/save"),
            &[
                ("mode", "weekdays"),
                ("hour", "8"),
                ("minute", "0"),
                ("weekday", "1"),
                ("weekday", "2"),
                ("weekday", "3"),
                ("eta_format", "relative"),
                ("layout", "wide.mixed"),
                ("partial_cycle", "0"),
                ("is_partial", "1"),
            ],
        );
        assert_eq!(code, 303, "{body}");
        let stored = &state.deps.storage.list_schedules().unwrap()[1];
        assert_eq!(stored.cron, "0 8 * * 1,2,3");
        assert!(stored.is_partial);
        assert_eq!(stored.partial_cycle, 0);
        assert!(matches!(stored.layout, Layout::Canonical { .. }));

        // out-of-range minute: field error
        let (code, html, _) = post_form(
            &format!("{base}/schedules/save"),
            &[
                ("mode", "hourly"),
                ("at_minute", "60"),
                ("eta_format", "mixed"),
                ("layout", "auto"),
            ],
        );
        assert_eq!(code, 422);
        assert!(html.contains("Minute must be between 0 and 59."));

        // list shows the human name + next run (slash escaping normalized)
        let (_, html) = get(&format!("{base}/schedules"));
        let html = html.replace("&#x2f;", "/");
        assert!(html.contains("路線一"));
        assert!(html.contains("*/7 * * * *"));
        assert!(html.contains("Next refresh"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn schedule_toggle_delete_and_manual_refresh_route() {
        let dir = temp_dir("schedctl");
        let state = test_state(&dir);
        let schedule = seed_schedule(&state);
        let base = serve(Arc::clone(&state));

        // no runner wired: honest notice
        let (_, _, location) = post_form(&format!("{base}/schedules/{}/refresh", schedule.id), &[]);
        assert_eq!(location.as_deref(), Some("/status?notice=refresh-unwired"));
        let (code, html) = get(&format!("{base}{}", location.unwrap()));
        assert_eq!(code, 200, "{html}");
        assert!(html.contains("not connected"), "{html}");

        // stub runner: report shows on the status page
        let runner: TickRunner = Arc::new(|id| {
            Box::pin(async move {
                crate::web::TickReport {
                    schedule_id: id,
                    running: false,
                    failed: false,
                    message: String::from("ok"),
                }
            })
        });
        state.set_tick_runner(Some(runner));
        let (_, _, location) = post_form(&format!("{base}/schedules/{}/refresh", schedule.id), &[]);
        assert_eq!(location.as_deref(), Some("/status?notice=refresh-queued"));
        // wait for the spawned job
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (_, html) = get(&format!("{base}{}", location.unwrap()));
        assert!(html.contains("路線一"));
        assert!(html.contains("ok"));

        // toggle + delete
        let (code, _, _) = post_form(&format!("{base}/schedules/{}/toggle", schedule.id), &[]);
        assert_eq!(code, 303);
        assert!(!state.deps.storage.list_schedules().unwrap()[0].enabled);
        let (code, _, _) = post_form(&format!("{base}/schedules/{}/delete", schedule.id), &[]);
        assert_eq!(code, 303);
        assert!(
            state.deps.storage.list_schedules().unwrap().is_empty(),
            "schedule should be gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- panel config save mirrors Config::load ---------------------------

    #[tokio::test]
    async fn panel_save_rejects_then_writes_config() {
        let dir = temp_dir("panel");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));

        let (code, html, _) = post_form(
            &format!("{base}/panel/save"),
            &[("panel_id", "epd3in7"), ("rotation", "45")],
        );
        assert_eq!(code, 422);
        assert!(html.contains("Rotation must be 0, 90, 180 or 270."));

        let (code, html, _) = post_form(
            &format!("{base}/panel/save"),
            &[("panel_id", "epd42wowlol"), ("rotation", "0")],
        );
        assert_eq!(code, 422);
        assert!(html.contains("Pick a panel model from the list."));

        let (code, _, _) = post_form(
            &format!("{base}/panel/save"),
            &[
                ("panel_id", "epd1in54_V2"),
                ("rotation", "180"),
                ("dry_run", "1"),
            ],
        );
        assert_eq!(code, 303);
        let config = Config::load(&state.paths.config_path).unwrap();
        assert_eq!(config.panel.id, "epd1in54_V2");
        assert_eq!(config.panel.rotation, 180);
        assert!(config.panel.dry_run);
        let (_, html) = get(&format!("{base}/panel"));
        assert!(html.contains("epd1in54_V2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- logs, dumps, preview, healthz ------------------------------------

    #[tokio::test]
    async fn logs_table_and_filter() {
        let dir = temp_dir("logs");
        let state = test_state(&dir);
        let schedule = seed_schedule(&state);
        seed_logs(&state.paths.db_path, schedule.id);
        let base = serve(Arc::clone(&state));

        let (_, html) = get(&format!("{base}/logs"));
        assert!(html.contains("wide.mixed"));
        assert!(html.contains("api error"));
        assert!(html.contains("Manual")); // NULL schedule_id row
        assert!(html.contains("路線一"));
        let (_, filtered) = get(&format!("{base}/logs?schedule={}", schedule.id));
        assert!(filtered.contains("wide.mixed"));
        assert!(!filtered.contains("api error"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dumps_gallery_lists_and_serves_files() {
        let dir = temp_dir("dumps");
        let state = test_state(&dir);
        std::fs::create_dir_all(&state.paths.screen_dump_dir).unwrap();
        let dump_file = state.paths.screen_dump_dir.join("3-tick.png");
        std::fs::write(&dump_file, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let base = serve(Arc::clone(&state));

        let (_, html) = get(&format!("{base}/dumps"));
        assert!(html.contains("3-tick.png"));
        let mut res = agent()
            .get(&format!("{base}/dumps/3-tick.png"))
            .call()
            .unwrap();
        let body = res.body_mut().read_to_vec().unwrap();
        assert_eq!(&body[..4], b"\x89PNG");
        assert_eq!(get_status(&format!("{base}/dumps/nope.png")), 404);
        let code = get_status(&format!("{base}/dumps/..%2Fsecret"));
        assert!(matches!(code, 400 | 404), "traversal rejected: {code}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn preview_png_from_retained_frame() {
        let dir = temp_dir("preview");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        assert_eq!(get_status(&format!("{base}/preview.png")), 404);

        let mut frame = RenderFrame::new(480, 280, &[Channel::Black]).unwrap();
        frame.set(Channel::Black, 7, 9, true).unwrap();
        state.deps.display.render(Arc::new(frame)).await.unwrap();
        let mut res = agent().get(&format!("{base}/preview.png")).call().unwrap();
        let body = res.body_mut().read_to_vec().unwrap();
        assert_eq!(&body[..8], b"\x89PNG\r\n\x1a\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn healthz_json_and_404_fallback() {
        let dir = temp_dir("healthz");
        let state = test_state(&dir);
        let base = serve(Arc::clone(&state));
        let (_, html) = get(&format!("{base}/healthz"));
        assert!(html.contains("\"scheduler_live\":true"));
        assert!(html.contains("\"panel_live\":true"));
        assert_eq!(get_status(&format!("{base}/nope")), 404);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
