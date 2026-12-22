//! Fluent i18n bundles: `en` + `zh_Hant_HK` (T4.2, spec §10).
//!
//! Every user-visible web string lives in the FTL files under
//! `assets/locales/`; templates only reference message ids. Locale choice:
//! config `[locale] ui_locale` is the default, a `lang` cookie overrides it
//! per browser, and `?lang=` sets the cookie (see [`LocaleChoice`]).
//!
//! The two bundles are built once at startup (`Send + Sync` via
//! `new_concurrent`) and formatted per request; the whole dictionary is
//! materialized per page render ([`I18n::strings`]) so minijinja templates
//! simply subscript `t["id"]`.

use fluent::{FluentArgs, FluentResource, FluentValue};
use std::collections::BTreeMap;

use crate::contracts::model::Locale;

pub const EN_FTL: &str = include_str!("assets/locales/en.ftl");
pub const ZH_FTL: &str = include_str!("assets/locales/zh_Hant_HK.ftl");

/// `zh_Hant_HK` cookie/config spelling is `zh_Hant_HK`; Fluent's language
/// matching is not used (we select the bundle explicitly), so both bundles
/// are tagged with their canonical identifier only for Intl mechanics.
/// The concurrent specialization (`Send + Sync`), built once per process.
type Bundle = fluent::concurrent::FluentBundle<FluentResource>;

fn bundle(source: &str) -> Result<Bundle, String> {
    let resource = FluentResource::try_new(source.to_owned())
        .map_err(|(_, errs)| format!("FTL parse errors: {errs:?}"))?;
    let langid = Locale::En
        .to_string()
        .parse()
        .map_err(|_| String::from("bad langid"))?;
    let mut bundle = fluent::concurrent::FluentBundle::new_concurrent(vec![langid]);
    bundle
        .add_resource(resource)
        .map_err(|errs| format!("FTL resource errors: {errs:?}"))?;
    // No unicode-bidi isolation marks: this is a server-rendered page, the
    // marks would leak into HTML text and trip the raw-string scan test.
    bundle.set_use_isolating(false);
    Ok(bundle)
}

/// Both locale bundles, built once.
pub struct I18n {
    en: Bundle,
    zh: Bundle,
}

impl I18n {
    /// Parse and load both FTL files.
    ///
    /// # Errors
    /// [`WebError::Bundles`] when either FTL file fails to parse.
    pub fn load() -> Result<Self, super::WebError> {
        Ok(Self {
            en: bundle(EN_FTL).map_err(super::WebError::Bundles)?,
            zh: bundle(ZH_FTL).map_err(super::WebError::Bundles)?,
        })
    }

    /// Format one message id. Missing ids render as the id itself (visible
    /// in review, caught by the completeness tests).
    #[must_use]
    pub fn tr(&self, locale: Locale, id: &str, args: &[(&str, &str)]) -> String {
        let bundle = match locale {
            Locale::En => &self.en,
            Locale::ZhHantHk => &self.zh,
        };
        let Some(msg) = bundle.get_message(id) else {
            return id.to_owned();
        };
        let Some(pattern) = msg.value() else {
            return id.to_owned();
        };
        let mut fluent_args = FluentArgs::new();
        for (key, value) in args {
            fluent_args.set(key.to_owned(), FluentValue::from(value.to_owned()));
        }
        let mut errors = Vec::new();
        let out = bundle.format_pattern(pattern, Some(&fluent_args), &mut errors);
        if errors.is_empty() {
            out.into_owned()
        } else {
            format!("{out} [{errors:?}]")
        }
    }

    /// The full string dictionary for one locale, consumed by templates as
    /// `t["id"]`. Materializing per render keeps minijinja free of closure
    /// lifetimes and makes every id enumerable in tests.
    #[must_use]
    pub fn strings(&self, locale: Locale) -> BTreeMap<String, String> {
        self.ids(locale)
            .into_iter()
            .map(|id| (id.clone(), self.tr(locale, &id, &[])))
            .collect()
    }

    /// All ids present in one locale's bundle.
    #[must_use]
    pub fn ids(&self, locale: Locale) -> Vec<String> {
        // Ids come from the FTL sources; parsed per call (cheap line scan).
        let source = match locale {
            Locale::En => EN_FTL,
            Locale::ZhHantHk => ZH_FTL,
        };
        source
            .lines()
            .filter_map(|line| line.split_once(" = "))
            .filter(|(id, _)| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
            .map(|(id, _)| id.to_owned())
            .collect()
    }
}

/// Locale picked from the `lang` cookie.
#[must_use]
pub fn locale_from_cookie(cookie: &str) -> Option<Locale> {
    match cookie {
        "en" => Some(Locale::En),
        "zh_Hant_HK" => Some(Locale::ZhHantHk),
        _ => None,
    }
}

/// Cookie name the `?lang=` switch writes.
pub const LANG_COOKIE: &str = "lang";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_load_and_format() {
        let i18n = I18n::load().unwrap();
        assert_eq!(i18n.tr(Locale::En, "app-title", &[]), "Paper ETA");
        assert_eq!(i18n.tr(Locale::ZhHantHk, "app-title", &[]), "Paper ETA");
        assert_eq!(i18n.tr(Locale::ZhHantHk, "nav-home", &[]), "主頁");
        assert_eq!(
            i18n.tr(Locale::En, "invalid-cron", &[("detail", "boom")]),
            "Not a valid schedule: boom"
        );
        // missing id renders as itself (test sentinel)
        assert_eq!(i18n.tr(Locale::En, "no-such-id", &[]), "no-such-id");
    }

    #[test]
    fn both_locales_have_the_same_id_set() {
        let i18n = I18n::load().unwrap();
        let en: std::collections::BTreeSet<String> = i18n.ids(Locale::En).into_iter().collect();
        let zh: std::collections::BTreeSet<String> =
            i18n.ids(Locale::ZhHantHk).into_iter().collect();
        assert_eq!(
            en,
            zh,
            "en-only: {:?} / zh-only: {:?}",
            en.difference(&zh).collect::<Vec<_>>(),
            zh.difference(&en).collect::<Vec<_>>()
        );
        assert!(!en.is_empty());
    }
}
