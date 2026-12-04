//! Admin › E-mails: the transactional email templates, one tab per editable language
//! (back/docs/i18n/README.md). Customer templates are written by the owner in every language;
//! staff templates (`staff_*`) stay in the default language. Saving validates the syntax and the
//! variables (`services::email::templates::save_translation`); a language left empty is sent in
//! its fallback language (`fallback_code`: es → en → fr), never mixed.
//!
//! | Route | Permission |
//! |---|---|
//! | GET /admin/emails, GET /admin/emails/{code}, …/translations/{locale}/preview | content.read |
//! | PUT /admin/emails/{code}/translations/{locale}, POST …/test | content.publish |

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    modules::i18n::locales::Locales,
    services::email::{EmailError, EmailSettings, Mailer, admin, sender, templates},
    state::AppState,
};

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/emails", get(list))
        .route("/emails/{code}", get(detail))
        .route(
            "/emails/{code}/translations/{locale}",
            axum::routing::put(save),
        )
        .route("/emails/{code}/translations/{locale}/preview", get(preview))
        .route("/emails/{code}/translations/{locale}/test", post(test))
}

fn mailer(state: &AppState) -> AppResult<Mailer> {
    let sender = sender::from_config(&state.config.email).map_err(AppError::Internal)?;
    Ok(Mailer::new(
        state.db.clone(),
        sender,
        EmailSettings::from_config(&state.config),
    ))
}

fn email_error(e: EmailError) -> AppError {
    match e {
        EmailError::UnknownTemplate(_) => AppError::NotFound,
        other => AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "email_failed",
            other.to_string(),
        ),
    }
}

/// Every template with, per editable language, whether it is complete (subject and HTML body).
async fn list(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("content.read")?;
    let mut conn = state.db.acquire().await?;
    let ls = Locales::load(&mut conn).await?;
    let active = ls.active_codes();
    let rows = sqlx::query!(
        r#"SELECT t.code::text AS "code!", t.is_active,
                  COALESCE(array_agg(tr.locale) FILTER (WHERE btrim(tr.subject) <> '' AND btrim(tr.body_html) <> ''), '{}') AS "complete!",
                  (SELECT d.subject FROM email_template_translations d WHERE d.email_template_id = t.id AND d.locale = $1) AS subject
           FROM email_templates t
           LEFT JOIN email_template_translations tr ON tr.email_template_id = t.id
           GROUP BY t.id ORDER BY t.code"#,
        ls.default_code()
    )
    .fetch_all(&mut *conn)
    .await?;
    let data: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "code": r.code, "is_active": r.is_active, "staff": r.code.starts_with("staff_"), "subject": r.subject,
                "locales": active.iter().map(|l| (l.clone(), json!(r.complete.contains(l)))).collect::<serde_json::Map<_, _>>(),
            })
        })
        .collect();
    Ok(Json(
        json!({ "data": data, "locales": active, "default_locale": ls.default_code() }),
    ))
}

/// One template: its variables and its text in every editable language (empty when missing).
async fn detail(
    State(state): State<AppState>,
    staff: Staff,
    Path(code): Path<String>,
) -> AppResult<Json<Value>> {
    staff.require("content.read")?;
    let mut conn = state.db.acquire().await?;
    let ls = Locales::load(&mut conn).await?;
    let t = sqlx::query!(
        r#"SELECT id, code::text AS "code!", is_active, variables FROM email_templates WHERE code = $1::text::citext"#,
        code
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let rows = sqlx::query!(
        "SELECT locale, subject, body_html, body_text, updated_at FROM email_template_translations WHERE email_template_id = $1",
        t.id
    )
    .fetch_all(&mut *conn)
    .await?;
    let translations: serde_json::Map<String, Value> = ls
        .active()
        .map(|l| {
            let r = rows.iter().find(|r| r.locale == l.code);
            let value = json!({
                "subject": r.map_or("", |r| r.subject.as_str()),
                "body_html": r.map_or("", |r| r.body_html.as_str()),
                "body_text": r.map_or("", |r| r.body_text.as_str()),
                "updated_at": r.map(|r| r.updated_at),
                "complete": r.is_some_and(|r| !r.subject.trim().is_empty() && !r.body_html.trim().is_empty()),
                // The language a missing translation is sent in.
                "sent_in": ls.non_content_chain(&l.code).into_iter().find(|c| rows.iter().any(|r| &r.locale == c
                    && !r.subject.trim().is_empty() && !r.body_html.trim().is_empty())),
            });
            (l.code.clone(), value)
        })
        .collect();
    Ok(Json(json!({
        "code": t.code, "is_active": t.is_active, "staff": t.code.starts_with("staff_"), "variables": t.variables,
        "default_locale": ls.default_code(), "translations": translations,
    })))
}

#[derive(Debug, Deserialize)]
pub struct Body {
    pub subject: String,
    pub body_html: String,
    #[serde(default)]
    pub body_text: String,
}

async fn save(
    State(state): State<AppState>,
    staff: Staff,
    Path((code, locale)): Path<(String, String)>,
    Json(b): Json<Body>,
) -> AppResult<Json<Value>> {
    staff.require("content.publish")?;
    let mut conn = state.db.acquire().await?;
    let ls = Locales::load(&mut conn).await?;
    if !ls.active_codes().contains(&locale) {
        return Err(AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_locale",
            "not an editable language",
        ));
    }
    drop(conn);
    templates::save_translation(
        &state.db,
        &code,
        &locale,
        b.subject.trim(),
        &b.body_html,
        &b.body_text,
    )
    .await
    .map_err(|e| match e {
        templates::SaveError::UnknownTemplate(_) => AppError::NotFound,
        templates::SaveError::Database(d) => AppError::from(d),
        other => AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_template",
            other.to_string(),
        ),
    })?;
    let mut tx = state.db.begin().await?;
    crate::services::audit::record(
        &mut tx,
        &staff.actor(),
        "email_template.updated",
        "email_template",
        &code,
        json!({ "locale": locale }),
    )
    .await?;
    tx.commit().await?;
    // The Traductions screen and the launch checklist read emails.
    let _ = state
        .cache
        .delete_prefix(crate::services::cache_invalidation::I18N_PREFIX)
        .await;
    detail(State(state), staff, Path(code)).await
}

/// The sample rendering in `locale` (or in its fallback, said in `locale_used`).
async fn preview(
    State(state): State<AppState>,
    staff: Staff,
    Path((code, locale)): Path<(String, String)>,
) -> AppResult<Json<Value>> {
    staff.require("content.read")?;
    let m = mailer(&state)?;
    let used = templates::load(&state.db, &code, &locale)
        .await?
        .map(|t| t.locale);
    let out = admin::render_preview(&m, &code, &locale, None)
        .await
        .map_err(email_error)?;
    Ok(Json(
        json!({ "subject": out.subject, "html": out.html, "text": out.text, "locale_used": used }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TestBody {
    /// Defaults to the signed-in staff member's address.
    pub to: Option<String>,
}

/// "Envoyer un test": the sample rendering in `locale`, subject `[TEST]` (and `[DE → EN]` when the
/// language is not translated yet).
async fn test(
    State(state): State<AppState>,
    staff: Staff,
    Path((code, locale)): Path<(String, String)>,
    Json(b): Json<TestBody>,
) -> AppResult<Json<Value>> {
    staff.require("content.publish")?;
    let to = match b.to.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
        Some(to) if to.contains('@') && to.len() <= 254 => to,
        Some(_) => {
            return Err(AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_email",
                "invalid address",
            ));
        }
        None => {
            sqlx::query_scalar!(
                r#"SELECT email::text AS "e!" FROM users WHERE id = $1"#,
                staff.id
            )
            .fetch_one(&state.db)
            .await?
        }
    };
    let m = mailer(&state)?;
    admin::send_test(&m, &code, &locale, &to)
        .await
        .map_err(email_error)?;
    Ok(Json(json!({ "sent_to": to })))
}
