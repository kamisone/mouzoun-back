//! The `locales` table as the rest of the code asks about it (back/docs/i18n/README.md):
//!
//! - `is_active`: editable in the admin (translation tabs);
//! - `is_public`: served on the public site (routes, switcher, sitemap, hreflang);
//! - `strict`: content shows in that language only once complete and published there, never
//!   filled from another language; otherwise (`fallback`) a missing field shows the default
//!   locale's value, as before;
//! - `fallback_code`: language of what is not content (an email template or a UI string missing
//!   at runtime). Never used to fill a strict locale's content.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LocaleInfo {
    pub code: String,
    pub name: String,
    pub native_name: String,
    pub is_rtl: bool,
    pub is_default: bool,
    pub is_active: bool,
    pub is_public: bool,
    pub strict: bool,
    pub fallback_code: Option<String>,
    pub hreflang: String,
    pub intl_locale: String,
    pub sort_order: i32,
    pub launched_at: Option<DateTime<Utc>>,
}

/// Every locale, default first then by sort order.
#[derive(Debug, Clone)]
pub struct Locales(pub Vec<LocaleInfo>);

impl Locales {
    pub async fn load(conn: &mut PgConnection) -> sqlx::Result<Self> {
        let rows = sqlx::query_as!(
            LocaleInfo,
            r#"SELECT code, name, native_name, is_rtl, is_default, is_active, is_public,
                      publish_mode = 'strict' AS "strict!", fallback_code, hreflang, intl_locale,
                      sort_order, launched_at
               FROM locales ORDER BY is_default DESC, sort_order, code"#
        )
        .fetch_all(conn)
        .await?;
        Ok(Self(rows))
    }

    pub fn get(&self, code: &str) -> Option<&LocaleInfo> {
        self.0.iter().find(|l| l.code == code)
    }

    pub fn default_code(&self) -> &str {
        self.0
            .iter()
            .find(|l| l.is_default)
            .map_or("fr", |l| l.code.as_str())
    }

    /// Editable in the admin.
    pub fn active(&self) -> impl Iterator<Item = &LocaleInfo> {
        self.0.iter().filter(|l| l.is_active)
    }

    /// Served on the public site.
    pub fn public(&self) -> impl Iterator<Item = &LocaleInfo> {
        self.0.iter().filter(|l| l.is_public)
    }

    pub fn active_codes(&self) -> Vec<String> {
        self.active().map(|l| l.code.clone()).collect()
    }

    pub fn public_codes(&self) -> Vec<String> {
        self.public().map(|l| l.code.clone()).collect()
    }

    pub fn is_strict(&self, code: &str) -> bool {
        self.get(code).is_some_and(|l| l.strict)
    }

    /// Strict locales editable in the admin (those with per-locale publication).
    pub fn strict_active(&self) -> impl Iterator<Item = &LocaleInfo> {
        self.active().filter(|l| l.strict)
    }

    /// The locale whose values fill missing content fields: the default locale for a fallback
    /// locale, the locale itself for a strict one (same rule as SQL `content_fallback()`).
    pub fn content_fallback<'a>(&'a self, code: &'a str) -> &'a str {
        if self.is_strict(code) {
            code
        } else {
            self.default_code()
        }
    }

    /// Languages to try, in order, for what is not content (email templates, UI strings):
    /// the locale, its `fallback_code` chain, then the default locale.
    pub fn non_content_chain(&self, code: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut next = Some(code.to_string());
        while let Some(c) = next {
            if out.contains(&c) {
                break;
            }
            next = self.get(&c).and_then(|l| l.fallback_code.clone());
            out.push(c);
        }
        let d = self.default_code().to_string();
        if !out.contains(&d) {
            out.push(d);
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn sample() -> Locales {
        let l = |code: &str, default: bool, public: bool, strict: bool, fb: Option<&str>, sort| {
            LocaleInfo {
                code: code.into(),
                name: code.into(),
                native_name: code.into(),
                is_rtl: code == "ar",
                is_default: default,
                is_active: true,
                is_public: public,
                strict,
                fallback_code: fb.map(str::to_string),
                hreflang: code.into(),
                intl_locale: code.into(),
                sort_order: sort,
                launched_at: None,
            }
        };
        Locales(vec![
            l("fr", true, true, false, None, 1),
            l("en", false, true, false, Some("fr"), 2),
            l("ar", false, true, false, Some("fr"), 3),
            l("es", false, true, true, Some("en"), 4),
            l("de", false, false, true, Some("en"), 5),
        ])
    }

    #[test]
    fn strict_locales_never_fill_content_from_another_language() {
        let ls = sample();
        assert_eq!(ls.content_fallback("en"), "fr");
        assert_eq!(ls.content_fallback("es"), "es");
        assert_eq!(ls.content_fallback("de"), "de");
        assert_eq!(ls.public_codes(), ["fr", "en", "ar", "es"]);
        assert_eq!(ls.active_codes().len(), 5);
    }

    #[test]
    fn non_content_chain_follows_fallback_codes_then_default() {
        let ls = sample();
        assert_eq!(ls.non_content_chain("de"), ["de", "en", "fr"]);
        assert_eq!(ls.non_content_chain("fr"), ["fr"]);
        assert_eq!(ls.non_content_chain("xx"), ["xx", "fr"]);
    }
}
