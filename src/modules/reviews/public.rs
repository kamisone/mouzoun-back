//! Public review endpoints (`/v1/public/reviews/...`): the tokenised form and its photos, the
//! summary and list shown on the site, and "Signaler".
//!
//! Form routes: rate limited per IP and per token (the token is hashed before it becomes a Redis
//! key), `Cache-Control: no-store`, `Referrer-Policy: no-referrer`. No captcha on the form: the
//! token is the credential and the page loads no third-party script; a honeypot catches bots.

use std::time::Duration;

use axum::{
    Json,
    extract::{Multipart, Path, Query, State, multipart::MultipartError},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    db::reviews::ReportReason,
    error::{AppError, AppResult},
    modules::media::model::{MediaVisibility, NewUpload},
    services::{
        accounts::tokens::sha256_hex,
        reviews::{
            form::{self, Submission},
            jsonld, photos,
            public::{self, ListQuery},
            settings::ReviewSettings,
            tokens,
        },
        turnstile,
    },
    state::AppState,
    web::{
        client::{ClientInfo, RequestLocale},
        limits::{idempotency_key, idempotent, rate_limit},
    },
};

const TEN_MINUTES: Duration = Duration::from_secs(600);
const HOUR: Duration = Duration::from_secs(3600);

/// A personal page: never cached, never sends its URL (with the token) as a referrer.
fn private(body: Value, status: StatusCode) -> Response {
    let mut res = (status, Json(body)).into_response();
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    res
}

async fn limit(
    state: &AppState,
    client: &ClientInfo,
    token: &str,
    what: &str,
    per_token: u64,
) -> AppResult<()> {
    rate_limit(
        &state.cache,
        &format!("review_{what}_ip"),
        &client.key(),
        60,
        TEN_MINUTES,
    )
    .await?;
    rate_limit(
        &state.cache,
        &format!("review_{what}_token"),
        &sha256_hex(token),
        per_token,
        TEN_MINUTES,
    )
    .await
}

async fn located(state: &AppState, token: &str, lock: bool) -> AppResult<form::Located> {
    let mut conn = state.db.acquire().await?;
    form::locate(&mut conn, token, lock)
        .await?
        .ok_or_else(form::not_found)
}

/// `GET /public/reviews/request/{token}`: the form (or its "thank you" / expired state). Opening it
/// records `opened_at`.
pub async fn show(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
) -> AppResult<Response> {
    limit(&state, &client, &token, "form", 30).await?;
    let now = state.clock.now();
    let r = located(&state, &token, false).await?;
    if r.state(now) == form::FormState::Open {
        let mut conn = state.db.acquire().await?;
        form::mark_opened(&mut conn, r.id, now).await?;
    }
    let view = form::view(&state.db, &state.media, &r, now).await?;
    Ok(private(view, StatusCode::OK))
}

fn ip_hash(state: &AppState, client: &ClientInfo) -> Option<Vec<u8>> {
    client
        .ip
        .map(|ip| tokens::ip_hash(&state.config.jwt_secret, ip))
}

/// `POST /public/reviews/request/{token}` (`Idempotency-Key`): submits the reviews.
pub async fn submit(
    State(state): State<AppState>,
    client: ClientInfo,
    headers: HeaderMap,
    Path(token): Path<String>,
    Json(body): Json<Submission>,
) -> AppResult<Response> {
    limit(&state, &client, &token, "submit", 10).await?;
    let ip = ip_hash(&state, &client);
    let now = state.clock.now();
    let scope = format!("review_submit:{}", sha256_hex(&token));
    let db = state.db.clone();
    let thanks = idempotent(
        &state.cache,
        &scope,
        idempotency_key(&headers),
        || async move { form::submit(&db, &token, &body, ip, now).await },
    )
    .await?;
    Ok(private(thanks, StatusCode::CREATED))
}

/// `PUT /public/reviews/request/{token}`: edits the submitted reviews within the window.
pub async fn update(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
    Json(body): Json<Submission>,
) -> AppResult<Response> {
    limit(&state, &client, &token, "submit", 10).await?;
    let thanks = form::edit(&state.db, &token, &body, state.clock.now()).await?;
    Ok(private(thanks, StatusCode::OK))
}

fn bad_multipart(e: MultipartError) -> AppError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        AppError::domain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "the photo is too large",
        )
    } else {
        AppError::BadRequest(e.body_text())
    }
}

/// `GET /public/reviews/{token}/uploads`: the form's photos and their processing status.
pub async fn uploads(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
) -> AppResult<Response> {
    limit(&state, &client, &token, "photos_read", 120).await?;
    let r = located(&state, &token, false).await?;
    let items = form::photos(&state.db, &state.media, r.id).await?;
    Ok(private(json!({ "items": items }), StatusCode::OK))
}

/// `POST /public/reviews/{token}/uploads` (multipart `file`): one photo, `202` while processed.
pub async fn upload(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
    mut multipart: Multipart,
) -> AppResult<Response> {
    rate_limit(&state.cache, "review_upload_ip", &client.key(), 40, HOUR).await?;
    rate_limit(
        &state.cache,
        "review_upload_token",
        &sha256_hex(&token),
        20,
        HOUR,
    )
    .await?;
    let r = located(&state, &token, false).await?;
    let mut file = None;
    while let Some(field) = multipart.next_field().await.map_err(bad_multipart)? {
        if field.name() == Some("file") {
            let filename = field.file_name().unwrap_or("photo").to_string();
            let content_type = field.content_type().unwrap_or_default().to_string();
            let bytes = field.bytes().await.map_err(bad_multipart)?;
            file = Some(NewUpload {
                filename,
                content_type,
                bytes,
                visibility: MediaVisibility::Private,
                folder_id: None,
                allow_duplicate: true,
            });
        }
    }
    let file = file.ok_or_else(|| AppError::BadRequest("missing file field".into()))?;
    let id = photos::upload(&state.db, &state.media, &r, file, state.clock.now()).await?;
    Ok(private(
        json!({ "id": id, "status": "processing" }),
        StatusCode::ACCEPTED,
    ))
}

/// `DELETE /public/reviews/{token}/uploads/{id}`: takes a photo back before submitting.
pub async fn remove_upload(
    State(state): State<AppState>,
    client: ClientInfo,
    Path((token, id)): Path<(String, Uuid)>,
) -> AppResult<StatusCode> {
    limit(&state, &client, &token, "photos_delete", 30).await?;
    let r = located(&state, &token, false).await?;
    photos::remove(&state.db, &r, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub product_id: Option<Uuid>,
}

/// `GET /public/reviews/summary?subject=camp|product&product_id=`: the summary, the Google line,
/// the policy link and, for the camp, its `Campground` JSON-LD node.
pub async fn summary(
    State(state): State<AppState>,
    RequestLocale(locale): RequestLocale,
    Query(q): Query<SummaryQuery>,
) -> AppResult<Json<Value>> {
    let product = match (q.subject.as_deref(), q.product_id) {
        (Some("product"), None) => {
            return Err(AppError::BadRequest("product_id is required".into()));
        }
        (_, p) => p,
    };
    let settings = ReviewSettings::load(&state.db).await?;
    let s = public::cached_summary(&state.db, &state.cache, &settings, product).await?;
    let json_ld = match product {
        None => Some(camp_node(&state, &settings, locale.as_str(), &s).await?),
        Some(_) => None,
    };
    Ok(Json(json!({
        "summary": s,
        "google": public::google_line(&settings),
        "policy_url": public::policy_path(&state.db, locale.as_str()).await?,
        "json_ld": json_ld,
    })))
}

/// The camp's `Campground` node (home page, reviews page), from the one generator.
pub async fn camp_node(
    state: &AppState,
    settings: &ReviewSettings,
    locale: &str,
    s: &public::Summary,
) -> AppResult<Value> {
    let name: Option<String> =
        sqlx::query_scalar!("SELECT value #>> '{}' FROM settings WHERE key = 'site.name'")
            .fetch_optional(&state.db)
            .await?
            .flatten();
    let active = crate::services::email::templates::active_locales(&state.db).await?;
    let default = crate::services::email::templates::resolve_locale(&[], &active);
    let site = state.config.email.public_site_url.trim_end_matches('/');
    let url = if locale == default {
        format!("{site}/")
    } else {
        format!("{site}/{locale}")
    };
    let same_as: Vec<String> = settings.google.profile_url.clone().into_iter().collect();
    Ok(jsonld::campground(
        name.as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("Mouzoun"),
        &url,
        &same_as,
        s,
    ))
}

/// `GET /public/reviews?subject=&product_id=&sort=&rating=&lang=&page=`: published reviews.
pub async fn list(
    State(state): State<AppState>,
    RequestLocale(locale): RequestLocale,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<public::Page>> {
    let storage = state.media.storage();
    let page = public::list(&state.db, &state.cache, &storage, &q, locale.as_str()).await?;
    Ok(Json(page))
}

#[derive(Debug, Deserialize)]
pub struct ReportBody {
    pub reason: ReportReason,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub captcha_token: Option<String>,
}

/// `POST /public/reviews/{id}/report` ("Signaler", L111-7-2): anyone can report a published
/// review; the moderators handle it in the admin.
pub async fn report(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(id): Path<String>,
    Json(body): Json<ReportBody>,
) -> AppResult<(StatusCode, Json<Value>)> {
    rate_limit(&state.cache, "review_report", &client.key(), 5, HOUR).await?;
    turnstile::verify(
        &state.http,
        state.config.booking.turnstile_secret.as_deref(),
        body.captcha_token.as_deref(),
        client.ip,
    )
    .await?;
    let id: Uuid = id.parse().map_err(|_| AppError::NotFound)?;
    let details = body.details.trim();
    if details.chars().count() > 2000 {
        return Err(form::invalid_fields(
            [("details".to_string(), "too_long")].into(),
        ));
    }
    let email = body
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    if email.is_some_and(|e| !valid_email(e)) {
        return Err(form::invalid_fields(
            [("email".to_string(), "invalid")].into(),
        ));
    }
    let published = sqlx::query_scalar!(
        "SELECT 1 AS \"x!\" FROM reviews WHERE id = $1 AND status = 'approved'",
        id
    )
    .fetch_optional(&state.db)
    .await?;
    if published.is_none() {
        return Err(AppError::NotFound);
    }
    sqlx::query!(
        "INSERT INTO review_reports (review_id, reason, details, reporter_email, ip_hash)
         VALUES ($1, $2, $3, $4, $5)",
        id,
        body.reason.as_str(),
        details,
        email,
        ip_hash(&state, &client),
    )
    .execute(&state.db)
    .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "received": true }))))
}

/// Same check as the newsletter form.
fn valid_email(email: &str) -> bool {
    let email = email.trim();
    email.len() <= 254
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        })
        && !email.contains(char::is_whitespace)
}
