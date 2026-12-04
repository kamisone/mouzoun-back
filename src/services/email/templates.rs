//! Email templates in the database: loading with locale fallback, validated saving.

use sqlx::PgPool;

use super::render::{self, RenderError, TemplateSource};

/// A template translation ready to render.
#[derive(Debug, Clone)]
pub struct LoadedTemplate {
    pub code: String,
    pub variables: Vec<String>,
    /// Locale of the translation actually used.
    pub locale: String,
    /// Locale wanted (differs from `locale` when the template is not translated in it).
    pub requested: String,
    pub rtl: bool,
    pub subject: String,
    pub body_html: String,
    pub body_text: String,
}

impl LoadedTemplate {
    pub fn source(&self) -> TemplateSource<'_> {
        TemplateSource {
            subject: &self.subject,
            body_html: &self.body_html,
            body_text: &self.body_text,
            variables: &self.variables,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocaleInfo {
    pub code: String,
    pub is_default: bool,
    pub is_rtl: bool,
}

pub async fn active_locales(pool: &PgPool) -> sqlx::Result<Vec<LocaleInfo>> {
    sqlx::query_as!(
        LocaleInfo,
        "SELECT code, is_default, is_rtl FROM locales WHERE is_active ORDER BY sort_order, code"
    )
    .fetch_all(pool)
    .await
}

/// First active locale among `candidates` (in priority order), else the default locale.
pub fn resolve_locale(candidates: &[Option<String>], active: &[LocaleInfo]) -> String {
    candidates
        .iter()
        .flatten()
        .find(|c| active.iter().any(|l| &l.code == *c))
        .cloned()
        .or_else(|| active.iter().find(|l| l.is_default).map(|l| l.code.clone()))
        .unwrap_or_else(|| "fr".into())
}

/// The active template `code` in `locale`. A language whose translation is missing or
/// incomplete (empty subject or HTML body) uses the next one of its `fallback_code` chain
/// (es → en → fr, `modules::i18n::locales`), never a mix: the whole email is in the language used
/// (`requested` keeps the one wanted, for the email log). `None`: unknown or deactivated template.
pub async fn load(pool: &PgPool, code: &str, locale: &str) -> sqlx::Result<Option<LoadedTemplate>> {
    let mut conn = pool.acquire().await?;
    let chain = crate::modules::i18n::locales::Locales::load(&mut conn)
        .await?
        .non_content_chain(locale);
    let rows = sqlx::query!(
        r#"SELECT t.code::text AS "code!", t.is_active, t.variables, tr.locale, tr.subject, tr.body_html,
                  tr.body_text, l.is_rtl
           FROM email_templates t
           JOIN email_template_translations tr ON tr.email_template_id = t.id
           JOIN locales l ON l.code = tr.locale
           WHERE t.code = $1::text::citext AND tr.locale = ANY($2)
             AND btrim(tr.subject) <> '' AND btrim(tr.body_html) <> ''"#,
        code,
        &chain
    )
    .fetch_all(&mut *conn)
    .await?;
    let Some(row) = chain
        .iter()
        .find_map(|c| rows.iter().find(|r| &r.locale == c))
    else {
        return Ok(None);
    };
    if !row.is_active {
        return Ok(None);
    }
    if row.locale != locale {
        tracing::warn!(template = code, wanted = locale, used = %row.locale, "email template not translated, using the language's fallback");
    }
    Ok(Some(LoadedTemplate {
        code: row.code.clone(),
        variables: row.variables.clone(),
        locale: row.locale.clone(),
        requested: locale.to_string(),
        rtl: row.is_rtl,
        subject: row.subject.clone(),
        body_html: row.body_html.clone(),
        body_text: row.body_text.clone(),
    }))
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("unknown email template {0:?}")]
    UnknownTemplate(String),
    #[error(transparent)]
    Invalid(#[from] RenderError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the French subject and body of {0:?} are required (consumer emails)")]
    FrenchRequired(String),
}

/// Creates or replaces a translation, after checking its syntax and that it only uses the
/// template's declared variables.
pub async fn save_translation(
    pool: &PgPool,
    code: &str,
    locale: &str,
    subject: &str,
    body_html: &str,
    body_text: &str,
) -> Result<(), SaveError> {
    let template = sqlx::query!(
        "SELECT id, variables FROM email_templates WHERE code = $1::text::citext",
        code
    )
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| SaveError::UnknownTemplate(code.into()))?;
    if locale == "fr"
        && !crate::services::shop::legal::email_template_french_ok(
            code,
            Some(subject),
            Some(body_html),
        )
    {
        return Err(SaveError::FrenchRequired(code.into()));
    }
    render::validate(&TemplateSource {
        subject,
        body_html,
        body_text,
        variables: &template.variables,
    })?;
    sqlx::query!(
        "INSERT INTO email_template_translations (email_template_id, locale, subject, body_html, body_text)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (email_template_id, locale)
         DO UPDATE SET subject = EXCLUDED.subject, body_html = EXCLUDED.body_html, body_text = EXCLUDED.body_text,
                       updated_at = now()",
        template.id,
        locale,
        subject,
        body_html,
        body_text
    )
    .execute(pool)
    .await?;
    Ok(())
}
