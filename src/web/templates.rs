//! minijinja template registry + embedded static assets (M4 web lane owns).
//!
//! Dev builds load Tailwind's browser CDN and inline `assets/css/input.css`
//! for live styling; release builds serve the prebuilt `assets/app.css`.
//! Datastar drives partial updates via SSE from `/assets/datastar.js`.

use minijinja::{AutoEscape, Environment};

pub const APP_CSS: &str = include_str!("assets/app.css");
pub const DATASTAR_JS: &str = include_str!("assets/vendor/datastar.js");
pub const DEV_ASSETS: bool = cfg!(debug_assertions);

const INPUT_CSS: &str = include_str!("assets/css/input.css");

macro_rules! template {
    ($name:literal) => {
        ($name, include_str!(concat!("assets/templates/", $name)))
    };
}

/// All SSR pages and Datastar fragments. Names end in `.html` so minijinja's
/// default auto-escape callback treats them as HTML (set explicitly below).
const PAGES: &[(&str, &str)] = &[
    template!("layout/base.html"),
    template!("components/notice.html"),
    template!("index.html"),
    template!("bookmarks/index.html"),
    template!("bookmarks/new.html"),
    template!("bookmarks/edit.html"),
    template!("bookmarks/_form.html"),
    template!("bookmarks/_list.html"),
    template!("bookmarks/_row.html"),
    template!("groups/index.html"),
    template!("groups/_list.html"),
    template!("groups/_row.html"),
    template!("schedules/index.html"),
    template!("schedules/new.html"),
    template!("schedules/edit.html"),
    template!("schedules/_form.html"),
    template!("schedules/_list.html"),
    template!("schedules/_row.html"),
    template!("schedules/_cron_preview.html"),
    template!("logs/index.html"),
    template!("dumps/index.html"),
    template!("status/index.html"),
    template!("status/_status.html"),
    template!("panel/index.html"),
    template!("panel/_form.html"),
    template!("errors/not_found.html"),
];

/// Dev stylesheet body: `input.css` without build-only `@import`/`@plugin`.
///
/// shortcut: Tailwind's browser build rejects `@import` and `@plugin`, so dev
/// strips those directives (and their blocks) from `input.css` and loads
/// `DaisyUI` 5.8.3's prebuilt CDN CSS instead of the release's custom `paper`
/// theme; upgrade: browser build supports npm plugins.
#[must_use]
pub fn dev_css() -> String {
    let mut out = String::new();
    let mut block_depth: usize = 0;
    for line in INPUT_CSS.lines() {
        let trimmed = line.trim();
        if block_depth == 0 && (trimmed.starts_with("@import") || trimmed.starts_with("@plugin")) {
            if trimmed.ends_with('{') {
                block_depth = 1;
            }
            continue;
        }
        if block_depth > 0 {
            block_depth = block_depth + usize::from(trimmed.contains('{'))
                - usize::from(trimmed.contains('}'));
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Build the template environment (once, at startup).
///
/// # Errors
/// [`WebError::Template`] when any page fails to compile (a startup bug,
/// not a runtime condition).
pub fn env() -> Result<Environment<'static>, super::WebError> {
    let mut env = Environment::new();
    env.set_auto_escape_callback(|_| AutoEscape::Html);
    for (name, source) in PAGES {
        env.add_template(name, source)
            .map_err(|e| super::WebError::Template(format!("{name}: {e}")))?;
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_pages_compile() {
        env().unwrap();
        let css = dev_css();
        assert!(css.contains("@theme"), "{css}");
        assert!(!css.contains("@plugin"), "{css}");
        assert!(!css.contains("@import"), "{css}");
    }

    #[test]
    fn dev_release_asset_switch_matches_build_mode() {
        let e = env().unwrap();
        let ctx = json!({
            "t": { "app-title": "Paper ETA" },
            "lang": "en",
            "dev_assets": DEV_ASSETS,
            "dev_css": dev_css(),
            "notice": null,
            "nav": [],
            "langswitch": [],
            "clock_label": "",
            "panel_label": "",
        });
        let html = e
            .get_template("layout/base.html")
            .unwrap()
            .render(minijinja::Value::from_serialize(&ctx))
            .unwrap();
        assert_eq!(html.contains("cdn.jsdelivr.net"), DEV_ASSETS);
        if DEV_ASSETS {
            assert!(html.contains("@tailwindcss/browser@4.3.5"), "{html}");
            assert!(html.contains("daisyui@5.8.3"), "{html}");
            assert!(html.contains("<style type=\"text/tailwindcss\">"), "{html}");
        } else {
            assert!(html.contains("/assets/app.css"), "{html}");
            assert!(!html.contains("cdn."), "{html}");
        }
    }

    #[test]
    fn templates_reference_only_flt_ids() {
        // Every `t["…"]` subscript in the templates must exist in BOTH
        // locale bundles (T4.2: zero untranslated strings).
        let e = env().unwrap();
        let i18n = crate::web::i18n::I18n::load().unwrap();
        let en: std::collections::BTreeSet<String> = i18n
            .ids(crate::contracts::model::Locale::En)
            .into_iter()
            .collect();
        let zh: std::collections::BTreeSet<String> = i18n
            .ids(crate::contracts::model::Locale::ZhHantHk)
            .into_iter()
            .collect();
        for (name, _) in PAGES {
            let source = env_template_source(name);
            for id in t_subscripts(&source) {
                assert!(en.contains(&id), "{name}: missing en id {id}");
                assert!(zh.contains(&id), "{name}: missing zh id {id}");
            }
        }
        let _ = e; // template lookup sanity happens through the source scan
    }

    fn env_template_source(name: &str) -> String {
        PAGES
            .iter()
            .find(|(n, _)| *n == name)
            .map_or_else(String::new, |(_, s)| (*s).to_owned())
    }

    /// Extract `t["…"]` literals from template source.
    fn t_subscripts(source: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in source.lines() {
            let mut rest = line;
            while let Some(pos) = rest.find("t[\"") {
                let after = &rest[pos + 3..];
                if let Some(end) = after.find('"') {
                    out.push(after[..end].to_owned());
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
        }
        out
    }
}
