//! minijinja template registry + embedded static assets (M4 web lane owns).
//!
//! Plain-CSS design system (no build step, no CDN — LAN appliance, spec
//! §10): `assets/app.css` is the whole look, `assets/app.js` is one vanilla
//! island file that only *enhances* forms (cron picker, confirm dialogs);
//! every core flow is a plain POST form that works with JS disabled (T4.3).

use minijinja::{AutoEscape, Environment};

pub const APP_CSS: &str = include_str!("assets/app.css");
pub const APP_JS: &str = include_str!("assets/app.js");

macro_rules! page {
    ($name:literal) => {
        (
            concat!($name, ".html"),
            include_str!(concat!("assets/templates/", $name, ".html")),
        )
    };
}

/// All SSR pages. Names end in `.html` so minijinja's default auto-escape
/// callback treats them as HTML (set explicitly below as well).
const PAGES: &[(&str, &str)] = &[
    page!("base"),
    page!("home"),
    page!("bookmarks"),
    page!("bookmark_form"),
    page!("groups"),
    page!("schedules"),
    page!("schedule_form"),
    page!("logs"),
    page!("dumps"),
    page!("status"),
    page!("panel"),
    page!("error"),
];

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

    #[test]
    fn all_pages_compile() {
        env().unwrap();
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
