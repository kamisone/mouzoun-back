//! The tokenised review form (`/{locale}/avis/{token}`): what the page shows, the submission
//! (camp review + one review per rated product, in one transaction) and the edit window.
//!
//! The token of the request email (or of the reminder) is the only credential. It is never stored
//! (only its SHA-256), never logged (`web::redact_path`) and never shown in the admin.

use std::collections::{BTreeMap, HashSet};

use axum::http::StatusCode;
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{
    events::ReviewEvent,
    settings::{CriterionScope, ReviewSettings, validate_sub_ratings},
    summary, tokens,
};
use crate::{
    db::reviews::TravellerType,
    error::{AppError, AppResult},
    services::{email::templates, outbox},
};

pub const TITLE_MAX: usize = 100;
pub const BODY_MIN: usize = 20;
pub const BODY_MAX: usize = 3000;
pub const PRODUCT_BODY_MAX: usize = 1000;
pub const DISPLAY_NAME_MAX: usize = 60;
/// Largest guest photo (the media library's own limit applies too).
pub const PHOTO_MAX_BYTES: i64 = 15 * 1024 * 1024;

/// A request found by its token.
#[derive(Debug, Clone)]
pub struct Located {
    pub id: Uuid,
    pub status: String,
    pub booking_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub locale: String,
    pub product_ids: Vec<Uuid>,
    pub expires_at: DateTime<Utc>,
}

/// What the page can do with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FormState {
    /// The form can be filled.
    Open,
    /// Already answered: "Merci, votre avis a bien été reçu" (+ edit while the window lasts).
    Completed,
    /// Past its lifetime.
    Expired,
    /// Cancelled (refund, cancellation) or bounced.
    Closed,
}

impl Located {
    pub fn state(&self, now: DateTime<Utc>) -> FormState {
        match self.status.as_str() {
            "completed" => FormState::Completed,
            _ if self.expires_at <= now => FormState::Expired,
            // An unsubscribed guest is no longer emailed, but the link they hold still works.
            "sent" | "reminded" | "opened" | "suppressed" => FormState::Open,
            "expired" => FormState::Expired,
            _ => FormState::Closed,
        }
    }
}

/// The request of a token (email link, reminder link, or the edit link of a review rejected for
/// personal data), `None` for anything else.
pub async fn locate(
    conn: &mut PgConnection,
    token: &str,
    lock: bool,
) -> sqlx::Result<Option<Located>> {
    if !tokens::well_formed(token) {
        return Ok(None);
    }
    let hash = tokens::hash(token);
    let row = if lock {
        sqlx::query_as!(
            Located,
            "SELECT id, status, booking_id, order_id, customer_id, locale, product_ids, expires_at
             FROM review_requests
             WHERE token_hash = $1 OR reminder_token_hash = $1
                OR id = (SELECT request_id FROM reviews WHERE edit_token_hash = $1 LIMIT 1) FOR UPDATE",
            hash
        )
        .fetch_optional(conn)
        .await?
    } else {
        sqlx::query_as!(
            Located,
            "SELECT id, status, booking_id, order_id, customer_id, locale, product_ids, expires_at
             FROM review_requests
             WHERE token_hash = $1 OR reminder_token_hash = $1
                OR id = (SELECT request_id FROM reviews WHERE edit_token_hash = $1 LIMIT 1)",
            hash
        )
        .fetch_optional(conn)
        .await?
    };
    Ok(row)
}

/// Opening the page: `opened_at` once, and `sent`/`reminded` → `opened`.
pub async fn mark_opened(
    conn: &mut PgConnection,
    id: Uuid,
    now: DateTime<Utc>,
) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE review_requests
         SET opened_at = COALESCE(opened_at, $2),
             status = CASE WHEN status IN ('sent', 'reminded') THEN 'opened' ELSE status END
         WHERE id = $1",
        id,
        now
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub fn not_found() -> AppError {
    AppError::domain(
        StatusCode::NOT_FOUND,
        "review_link_invalid",
        "this review link is not valid",
    )
}

fn refused(state: FormState) -> AppError {
    match state {
        FormState::Completed => AppError::domain(
            StatusCode::CONFLICT,
            "review_already_submitted",
            "a review was already submitted with this link",
        ),
        FormState::Expired => AppError::domain(
            StatusCode::GONE,
            "review_link_expired",
            "this review link has expired",
        ),
        _ => AppError::domain(
            StatusCode::GONE,
            "review_link_closed",
            "this review link is no longer valid",
        ),
    }
}

/// Field errors in the shared problem format (`details.fields`: path → code).
pub fn invalid_fields(errors: BTreeMap<String, &'static str>) -> AppError {
    AppError::domain(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_fields",
        "some fields are not valid",
    )
    .with_details(json!({ "fields": errors }))
}

/// "Camille D." from a first and a last name.
pub fn display_name(first: &str, last: Option<&str>) -> String {
    let first = first.trim();
    match last
        .map(str::trim)
        .and_then(|l| l.split_whitespace().last())
        .and_then(|l| l.chars().next())
    {
        Some(initial) => format!("{first} {}.", initial.to_uppercase()),
        None => first.to_string(),
    }
}

/// Who and what the request is about.
struct Facts {
    first_name: String,
    last_name: Option<String>,
    country: Option<String>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
}

async fn facts(conn: &mut PgConnection, r: &Located) -> sqlx::Result<Facts> {
    let row = sqlx::query!(
        r#"SELECT c.first_name AS "first_name?", c.last_name, c.country_code AS "country?",
                  b.arrival_date AS "arrival?", b.departure_date AS "departure?",
                  o.completed_at AS "order_completed_at?"
           FROM review_requests q
           LEFT JOIN customers c ON c.id = q.customer_id
           LEFT JOIN bookings b ON b.id = q.booking_id
           LEFT JOIN orders o ON o.id = q.order_id
           WHERE q.id = $1"#,
        r.id
    )
    .fetch_one(conn)
    .await?;
    let (from, to) = match (row.arrival, row.order_completed_at) {
        (Some(a), _) => (Some(a), row.departure),
        (None, Some(at)) => (Some(crate::camp_time::today(at)), None),
        _ => (None, None),
    };
    Ok(Facts {
        first_name: row.first_name.unwrap_or_default(),
        last_name: row.last_name,
        country: row.country.map(|c| c.trim().to_string()),
        from,
        to,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct FormProduct {
    pub id: Uuid,
    pub kind: String,
    pub name: String,
    pub criteria: Vec<String>,
}

async fn products(
    conn: &mut PgConnection,
    ids: &[Uuid],
    locale: &str,
    settings: &ReviewSettings,
) -> sqlx::Result<Vec<FormProduct>> {
    let rows = sqlx::query!(
        r#"SELECT p.id, p.kind, COALESCE(NULLIF(t.name, ''), d.name, '') AS "name!"
           FROM products p
           LEFT JOIN product_translations t ON t.product_id = p.id AND t.locale = $2
           LEFT JOIN product_translations d ON d.product_id = p.id AND d.locale = (SELECT code FROM locales WHERE is_default)
           WHERE p.id = ANY($1) AND p.deleted_at IS NULL
           ORDER BY array_position($1, p.id)"#,
        ids,
        locale
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let scope = CriterionScope::of_product_kind(&r.kind)?;
            Some(FormProduct {
                id: r.id,
                criteria: settings
                    .criteria_for(scope)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                kind: r.kind,
                name: r.name,
            })
        })
        .collect())
}

/// A photo of the form: waiting in the form, or attached to the submitted review.
#[derive(Debug, Clone, Serialize)]
pub struct FormPhoto {
    pub id: Uuid,
    /// `processing`, `ready` or `failed` (the media worker refused it: not an image, too many
    /// pixels...).
    pub status: String,
    /// Short-lived signed thumbnail (the photo is private until a moderator approves it).
    pub thumb_url: Option<String>,
}

async fn photo_ids(conn: &mut PgConnection, request_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar!(
        r#"SELECT media_id AS "id!" FROM (
               SELECT u.media_id, 0 AS attached, 0 AS sort_order, u.created_at FROM review_uploads u WHERE u.request_id = $1
               UNION ALL
               SELECT m.media_id, 1, m.sort_order, m.created_at FROM review_media m
               JOIN reviews r ON r.id = m.review_id
               WHERE r.request_id = $1 AND m.status <> 'rejected'
           ) x ORDER BY attached DESC, sort_order, created_at"#,
        request_id
    )
    .fetch_all(conn)
    .await
}

/// The photos of a request, with their processing status.
pub async fn photos(
    pool: &PgPool,
    media: &crate::modules::media::MediaService,
    request_id: Uuid,
) -> AppResult<Vec<FormPhoto>> {
    let mut conn = pool.acquire().await?;
    let ids = photo_ids(&mut conn, request_id).await?;
    drop(conn);
    let dtos = media.statuses(&ids).await?;
    Ok(ids
        .iter()
        .filter_map(|id| dtos.iter().find(|d| d.id == *id))
        .filter(|d| d.deleted_at.is_none())
        .map(|d| FormPhoto {
            id: d.id,
            status: serde_json::to_value(d.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            thumb_url: d.thumb_url.clone().filter(|u| !u.is_empty()),
        })
        .collect())
}

/// A submitted review as the edit form shows it again.
#[derive(Debug, Clone, Serialize)]
pub struct Submitted {
    pub id: Uuid,
    pub product_id: Option<Uuid>,
    pub status: String,
    pub rating: i16,
    pub sub_ratings: Value,
    pub title: Option<String>,
    pub body: Option<String>,
    pub traveller_type: Option<String>,
    pub display_name: String,
    pub country: Option<String>,
}

async fn submitted(conn: &mut PgConnection, request_id: Uuid) -> sqlx::Result<Vec<Submitted>> {
    let rows = sqlx::query!(
        r#"SELECT id, product_id, status, rating, sub_ratings, title, body, traveller_type, display_name,
                  author_country
           FROM reviews WHERE request_id = $1 ORDER BY (product_id IS NOT NULL), created_at"#,
        request_id
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Submitted {
            id: r.id,
            product_id: r.product_id,
            status: r.status,
            rating: r.rating,
            sub_ratings: r.sub_ratings,
            title: r.title,
            body: r.body,
            traveller_type: r.traveller_type,
            display_name: r.display_name,
            country: r.author_country.map(|c| c.trim().to_string()),
        })
        .collect())
}

/// Until when the submitted reviews of a request can be edited (`None`: no longer). A review
/// still waiting for moderation can always be edited; a moderated one during `edit_hours`.
async fn edit_until(
    conn: &mut PgConnection,
    request_id: Uuid,
    now: DateTime<Utc>,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    let r = sqlx::query!(
        r#"SELECT status, edit_until FROM reviews
           WHERE request_id = $1 AND subject_type = 'camp'"#,
        request_id
    )
    .fetch_optional(conn)
    .await?;
    Ok(r.and_then(|r| match (r.status.as_str(), r.edit_until) {
        ("pending", until) => Some(until.unwrap_or(now).max(now)),
        ("approved" | "rejected", Some(until)) if until > now => Some(until),
        _ => None,
    }))
}

/// `GET /public/reviews/request/{token}`: everything the page needs.
pub async fn view(
    pool: &PgPool,
    media: &crate::modules::media::MediaService,
    r: &Located,
    now: DateTime<Utc>,
) -> AppResult<Value> {
    let settings = ReviewSettings::load(pool).await?;
    let state = r.state(now);
    let mut conn = pool.acquire().await?;
    let f = facts(&mut conn, r).await?;
    let products = products(&mut conn, &r.product_ids, &r.locale, &settings).await?;
    let (edit, reviews) = if state == FormState::Completed {
        (
            edit_until(&mut conn, r.id, now).await?,
            submitted(&mut conn, r.id).await?,
        )
    } else {
        (None, vec![])
    };
    let policy_path =
        super::emails::policy_url(pool, "", &r.locale, &default_locale(pool).await?).await?;
    drop(conn);
    let photos =
        if settings.photos_enabled && matches!(state, FormState::Open | FormState::Completed) {
            photos(pool, media, r.id).await?
        } else {
            vec![]
        };
    Ok(json!({
        "state": state,
        "locale": r.locale,
        "guest": {
            "first_name": f.first_name,
            "display_name": display_name(&f.first_name, f.last_name.as_deref()),
            "country": f.country,
        },
        "experience": {
            "from": f.from,
            "to": f.to,
            "month": f.from.map(|d| format!("{:04}-{:02}", d.year(), d.month())),
        },
        "criteria": settings.criteria_for(CriterionScope::Camp),
        "products": products,
        "traveller_types": TravellerType::ALL.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        "limits": {
            "title_max": TITLE_MAX, "body_min": BODY_MIN, "body_max": BODY_MAX,
            "product_body_max": PRODUCT_BODY_MAX, "display_name_max": DISPLAY_NAME_MAX,
        },
        "photos": {
            "enabled": settings.photos_enabled,
            "max": settings.photos_max,
            "max_bytes": PHOTO_MAX_BYTES,
            "items": photos,
        },
        "policy_url": policy_path,
        "edit": {
            "editable": edit.is_some(),
            "until": edit,
            "reviews": reviews,
        },
        "thanks": thanks(&settings, edit),
    }))
}

async fn default_locale(pool: &PgPool) -> sqlx::Result<String> {
    let active = templates::active_locales(pool).await?;
    Ok(templates::resolve_locale(&[], &active))
}

/// The thank-you screen. **The same for every rating** (no review gating): the Google link is
/// offered to everyone when the owner set it, never depending on the stars given.
pub fn thanks(settings: &ReviewSettings, edit_until: Option<DateTime<Utc>>) -> Value {
    json!({
        "moderation_hours": 48,
        "google_url": settings.google.share_url(),
        "edit_until": edit_until,
    })
}

// ---- Submission --------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct ProductPart {
    pub product_id: Uuid,
    pub rating: i16,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub sub_ratings: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Submission {
    pub rating: i16,
    #[serde(default)]
    pub sub_ratings: Map<String, Value>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub traveller_type: Option<TravellerType>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub consent: bool,
    /// Honeypot: hidden from people, filled by bots.
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub products: Vec<ProductPart>,
    /// Photos uploaded from this form, in display order.
    #[serde(default)]
    pub photo_ids: Vec<Uuid>,
    /// The language the form was filled in (the page locale).
    #[serde(default)]
    pub locale: Option<String>,
}

impl Submission {
    pub fn is_bot(&self) -> bool {
        self.website
            .as_deref()
            .is_some_and(|w| !w.trim().is_empty())
    }
}

/// Cleaned values, ready to store.
#[derive(Debug)]
struct Clean {
    rating: i16,
    sub_ratings: Value,
    title: Option<String>,
    body: String,
    traveller_type: Option<TravellerType>,
    display_name: String,
    country: Option<String>,
    products: Vec<(Uuid, i16, Option<String>, Value)>,
    photo_ids: Vec<Uuid>,
}

fn trimmed(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Server-side validation, mirrored by the form. `kinds` maps the request's products to their
/// criteria scope; `photos_allowed` is the number of photos the request may still hold.
fn validate(
    s: &Submission,
    settings: &ReviewSettings,
    kinds: &[(Uuid, CriterionScope)],
    photos_known: &HashSet<Uuid>,
) -> Result<Clean, AppError> {
    let mut e: BTreeMap<String, &'static str> = BTreeMap::new();
    if !(1..=5).contains(&s.rating) {
        e.insert("rating".into(), "required");
    }
    if let Err(k) = validate_sub_ratings(settings, CriterionScope::Camp, &s.sub_ratings) {
        e.insert(format!("sub_ratings.{k}"), "invalid");
    }
    let title = trimmed(s.title.as_deref());
    if title
        .as_ref()
        .is_some_and(|t| t.chars().count() > TITLE_MAX)
    {
        e.insert("title".into(), "too_long");
    }
    let body = s.body.trim().to_string();
    match body.chars().count() {
        0 => e.insert("body".into(), "required"),
        n if n < BODY_MIN => e.insert("body".into(), "too_short"),
        n if n > BODY_MAX => e.insert("body".into(), "too_long"),
        _ => None,
    };
    let display = s
        .display_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if display.is_empty() {
        e.insert("display_name".into(), "required");
    } else if display.chars().count() > DISPLAY_NAME_MAX {
        e.insert("display_name".into(), "too_long");
    }
    let country = trimmed(s.country.as_deref()).map(|c| c.to_ascii_uppercase());
    if country
        .as_ref()
        .is_some_and(|c| c.len() != 2 || !c.bytes().all(|b| b.is_ascii_uppercase()))
    {
        e.insert("country".into(), "invalid");
    }
    if !s.consent {
        e.insert("consent".into(), "required");
    }
    let mut seen = HashSet::new();
    let mut products = vec![];
    for (i, p) in s.products.iter().enumerate() {
        let Some((_, scope)) = kinds.iter().find(|(id, _)| *id == p.product_id) else {
            e.insert(format!("products.{i}.product_id"), "invalid");
            continue;
        };
        if !seen.insert(p.product_id) {
            e.insert(format!("products.{i}.product_id"), "duplicate");
        }
        if !(1..=5).contains(&p.rating) {
            e.insert(format!("products.{i}.rating"), "required");
        }
        let body = trimmed(p.body.as_deref());
        if body
            .as_ref()
            .is_some_and(|b| b.chars().count() > PRODUCT_BODY_MAX)
        {
            e.insert(format!("products.{i}.body"), "too_long");
        }
        if let Err(k) = validate_sub_ratings(settings, *scope, &p.sub_ratings) {
            e.insert(format!("products.{i}.sub_ratings.{k}"), "invalid");
        }
        products.push((
            p.product_id,
            p.rating,
            body,
            Value::Object(p.sub_ratings.clone()),
        ));
    }
    let mut photo_ids = vec![];
    for id in &s.photo_ids {
        if !photo_ids.contains(id) {
            photo_ids.push(*id);
        }
    }
    if !photo_ids.is_empty() && !settings.photos_enabled {
        e.insert("photo_ids".into(), "disabled");
    } else if photo_ids.len() as i64 > settings.photos_max {
        e.insert("photo_ids".into(), "too_many");
    } else if photo_ids.iter().any(|id| !photos_known.contains(id)) {
        e.insert("photo_ids".into(), "invalid");
    }
    if !e.is_empty() {
        return Err(invalid_fields(e));
    }
    Ok(Clean {
        rating: s.rating,
        sub_ratings: Value::Object(s.sub_ratings.clone()),
        title,
        body,
        traveller_type: s.traveller_type,
        display_name: display,
        country,
        products,
        photo_ids,
    })
}

async fn kinds(conn: &mut PgConnection, ids: &[Uuid]) -> sqlx::Result<Vec<(Uuid, CriterionScope)>> {
    Ok(sqlx::query!(
        "SELECT id, kind FROM products WHERE id = ANY($1) AND deleted_at IS NULL",
        ids
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .filter_map(|r| Some((r.id, CriterionScope::of_product_kind(&r.kind)?)))
    .collect())
}

async fn form_locale(pool: &PgPool, wanted: Option<&str>, fallback: &str) -> sqlx::Result<String> {
    let active = templates::active_locales(pool).await?;
    Ok(wanted
        .filter(|l| active.iter().any(|a| a.code == *l))
        .unwrap_or(fallback)
        .to_string())
}

/// Moves the form's photos onto the camp review (in the order given) and drops those the guest
/// removed from the form.
async fn attach_photos(
    conn: &mut PgConnection,
    request_id: Uuid,
    review_id: Uuid,
    ids: &[Uuid],
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query!(
        "INSERT INTO review_media (review_id, media_id, sort_order)
         SELECT $2, u.media_id, array_position($3::uuid[], u.media_id)
         FROM review_uploads u WHERE u.request_id = $1 AND u.media_id = ANY($3)
         ON CONFLICT (media_id) DO NOTHING",
        request_id,
        review_id,
        ids
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE review_media SET sort_order = array_position($2::uuid[], media_id)
         WHERE review_id = $1 AND media_id = ANY($2)",
        review_id,
        ids
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "DELETE FROM review_uploads WHERE request_id = $1 AND media_id = ANY($2)",
        request_id,
        ids
    )
    .execute(&mut *conn)
    .await?;
    // Photos the guest took out of the form: no longer used, to the media trash.
    let removed = sqlx::query_scalar!(
        "DELETE FROM review_media WHERE review_id = $1 AND NOT (media_id = ANY($2)) AND status <> 'rejected'
         RETURNING media_id",
        review_id,
        ids
    )
    .fetch_all(&mut *conn)
    .await?;
    trash_media(conn, &removed).await?;
    Ok(removed)
}

/// Soft-deletes guest photos (the media cleanup deletes their files later).
pub async fn trash_media(conn: &mut PgConnection, ids: &[Uuid]) -> sqlx::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query!(
        "UPDATE media_assets SET deleted_at = now() WHERE id = ANY($1) AND deleted_at IS NULL AND origin = 'review'",
        ids
    )
    .execute(conn)
    .await?;
    Ok(())
}

async fn known_photos(conn: &mut PgConnection, request_id: Uuid) -> sqlx::Result<HashSet<Uuid>> {
    Ok(photo_ids(conn, request_id).await?.into_iter().collect())
}

/// `POST /public/reviews/request/{token}`: creates the camp review and one review per rated
/// product (`pending`, `website`), attaches the photos, completes the request and tells the staff
/// (`review.submitted`), in one transaction.
pub async fn submit(
    pool: &PgPool,
    token: &str,
    s: &Submission,
    ip_hash: Option<Vec<u8>>,
    now: DateTime<Utc>,
) -> AppResult<Value> {
    let settings = ReviewSettings::load(pool).await?;
    let mut tx = pool.begin().await?;
    let r = locate(&mut tx, token, true).await?.ok_or_else(not_found)?;
    let state = r.state(now);
    if state != FormState::Open {
        return Err(refused(state));
    }
    if s.is_bot() {
        // Looks accepted, stores nothing (the link stays usable by the real guest).
        return Ok(thanks(&settings, None));
    }
    let kinds = kinds(&mut tx, &r.product_ids).await?;
    let known = known_photos(&mut tx, r.id).await?;
    let c = validate(s, &settings, &kinds, &known)?;
    let f = facts(&mut tx, &r).await?;
    let locale = form_locale(pool, s.locale.as_deref(), &r.locale).await?;
    let author = match f
        .last_name
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        Some(last) => format!("{} {last}", f.first_name.trim()),
        None => f.first_name.trim().to_string(),
    };
    let author = if author.is_empty() {
        c.display_name.clone()
    } else {
        author
    };
    let edit_until = now + Duration::hours(settings.edit_hours);
    let traveller = c.traveller_type.map(|t| t.as_str());
    let camp_id: Uuid = sqlx::query_scalar!(
        "INSERT INTO reviews (subject_type, request_id, booking_id, order_id, customer_id, author_name, display_name,
                              author_country, locale, rating, sub_ratings, title, body, experience_date,
                              traveller_type, source, status, consent_publish_at, ip_hash, edit_until, created_at)
         VALUES ('camp', $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 'website', 'pending', $15, $16, $17, $15)
         RETURNING id",
        r.id,
        r.booking_id,
        r.order_id,
        r.customer_id,
        author,
        c.display_name,
        c.country,
        locale,
        c.rating,
        c.sub_ratings,
        c.title,
        c.body,
        f.from,
        traveller,
        now,
        ip_hash,
        edit_until,
    )
    .fetch_one(&mut *tx)
    .await?;
    let mut ids = vec![camp_id];
    let mut min_rating = c.rating;
    for (product_id, rating, body, sub_ratings) in &c.products {
        let id: Uuid = sqlx::query_scalar!(
            "INSERT INTO reviews (subject_type, product_id, request_id, booking_id, order_id, customer_id, author_name,
                                  display_name, author_country, locale, rating, sub_ratings, body, experience_date,
                                  traveller_type, source, status, consent_publish_at, ip_hash, edit_until, created_at)
             VALUES ('product', $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 'website', 'pending', $15, $16, $17, $15)
             RETURNING id",
            product_id,
            r.id,
            r.booking_id,
            r.order_id,
            r.customer_id,
            author,
            c.display_name,
            c.country,
            locale,
            rating,
            sub_ratings,
            body.as_deref(),
            f.from,
            traveller,
            now,
            ip_hash,
            edit_until,
        )
        .fetch_one(&mut *tx)
        .await?;
        ids.push(id);
        min_rating = min_rating.min(*rating);
    }
    attach_photos(&mut tx, r.id, camp_id, &c.photo_ids).await?;
    sqlx::query!(
        "UPDATE review_requests SET status = 'completed', completed_at = $2,
                opened_at = COALESCE(opened_at, $2)
         WHERE id = $1",
        r.id,
        now
    )
    .execute(&mut *tx)
    .await?;
    outbox::enqueue(
        &mut tx,
        &ReviewEvent::Submitted {
            review_ids: ids.clone(),
            min_rating,
        }
        .into(),
    )
    .await?;
    tx.commit().await?;
    Ok(thanks(&settings, Some(edit_until)))
}

/// One review the edit keeps or creates: (existing review id, product, rating, title, body,
/// sub-ratings).
type Wanted = (
    Option<Uuid>,
    Option<Uuid>,
    i16,
    Option<String>,
    Option<String>,
    Value,
);

/// `PUT /public/reviews/request/{token}`: the author changes their reviews while they wait for
/// moderation, or within `reviews.edit_hours` after it. A moderated review goes back to
/// `pending`; it keeps its first publication date only if its rating and texts are unchanged.
pub async fn edit(
    pool: &PgPool,
    token: &str,
    s: &Submission,
    now: DateTime<Utc>,
) -> AppResult<Value> {
    let settings = ReviewSettings::load(pool).await?;
    let mut tx = pool.begin().await?;
    let r = locate(&mut tx, token, true).await?.ok_or_else(not_found)?;
    if r.state(now) != FormState::Completed {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "review_not_submitted",
            "no review was submitted with this link yet",
        ));
    }
    let Some(until) = edit_until(&mut tx, r.id, now).await? else {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "review_edit_closed",
            "this review can no longer be edited",
        ));
    };
    if s.is_bot() {
        return Ok(thanks(&settings, Some(until)));
    }
    let kinds = kinds(&mut tx, &r.product_ids).await?;
    let known = known_photos(&mut tx, r.id).await?;
    let c = validate(s, &settings, &kinds, &known)?;
    let locale = form_locale(pool, s.locale.as_deref(), &r.locale).await?;
    let existing = submitted(&mut tx, r.id).await?;
    let mut touched = vec![];
    let mut public_change = false;
    let mut min_rating = c.rating;
    let traveller = c.traveller_type.map(|t| t.as_str());

    let mut wanted: Vec<Wanted> = vec![(
        existing
            .iter()
            .find(|e| e.product_id.is_none())
            .map(|e| e.id),
        None,
        c.rating,
        c.title.clone(),
        Some(c.body.clone()),
        c.sub_ratings.clone(),
    )];
    for (product_id, rating, body, subs) in &c.products {
        wanted.push((
            existing
                .iter()
                .find(|e| e.product_id == Some(*product_id))
                .map(|e| e.id),
            Some(*product_id),
            *rating,
            None,
            body.clone(),
            subs.clone(),
        ));
        min_rating = min_rating.min(*rating);
    }
    let f = facts(&mut tx, &r).await?;
    for (id, product_id, rating, title, body, subs) in &wanted {
        match id.and_then(|id| existing.iter().find(|e| e.id == id)) {
            Some(old) => {
                let changed = old.rating != *rating
                    || old.title != *title
                    || old.body != *body
                    || old.sub_ratings != *subs;
                if old.status == "approved" {
                    public_change = true;
                }
                sqlx::query!(
                    "UPDATE reviews SET rating = $2, title = $3, body = $4, sub_ratings = $5, display_name = $6,
                            author_country = $7, traveller_type = $8, locale = $9, status = 'pending',
                            published_at = CASE WHEN $10 THEN NULL ELSE published_at END,
                            is_featured = false, rejection_reason = NULL, rejection_note = NULL,
                            published_notified_at = CASE WHEN $10 THEN NULL ELSE published_notified_at END,
                            moderated_at = NULL, moderated_by = NULL, staff_notified_at = NULL
                     WHERE id = $1",
                    old.id,
                    rating,
                    title.as_deref(),
                    body.as_deref(),
                    subs,
                    c.display_name,
                    c.country,
                    traveller,
                    locale,
                    changed,
                )
                .execute(&mut *tx)
                .await?;
                touched.push(old.id);
            }
            None => {
                let product = product_id.expect("the camp review exists once submitted");
                let author: String = sqlx::query_scalar!(
                    "SELECT author_name FROM reviews WHERE request_id = $1 AND subject_type = 'camp'",
                    r.id
                )
                .fetch_one(&mut *tx)
                .await?;
                let ip: Option<Vec<u8>> = sqlx::query_scalar!(
                    "SELECT ip_hash FROM reviews WHERE request_id = $1 AND subject_type = 'camp'",
                    r.id
                )
                .fetch_one(&mut *tx)
                .await?;
                let id: Uuid = sqlx::query_scalar!(
                    "INSERT INTO reviews (subject_type, product_id, request_id, booking_id, order_id, customer_id, author_name,
                                          display_name, author_country, locale, rating, sub_ratings, body, experience_date,
                                          traveller_type, source, status, consent_publish_at, ip_hash, edit_until, created_at)
                     VALUES ('product', $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 'website', 'pending', $15, $16, $17, $15)
                     RETURNING id",
                    product,
                    r.id,
                    r.booking_id,
                    r.order_id,
                    r.customer_id,
                    author,
                    c.display_name,
                    c.country,
                    locale,
                    rating,
                    subs,
                    body.as_deref(),
                    f.from,
                    traveller,
                    now,
                    ip,
                    until,
                )
                .fetch_one(&mut *tx)
                .await?;
                touched.push(id);
            }
        }
    }
    // Product reviews the author took out of the form.
    let kept: Vec<Uuid> = touched.clone();
    let dropped = sqlx::query!(
        "DELETE FROM reviews WHERE request_id = $1 AND subject_type = 'product' AND NOT (id = ANY($2))
         RETURNING id, status",
        r.id,
        &kept
    )
    .fetch_all(&mut *tx)
    .await?;
    public_change |= dropped.iter().any(|d| d.status == "approved");
    let camp_id = wanted[0].0.unwrap_or(touched[0]);
    let removed = attach_photos(&mut tx, r.id, camp_id, &c.photo_ids).await?;
    // The edited review waits for moderation again: its photos are private until then, and the
    // ones taken out of the form are private for good.
    let mut photo_sync: Vec<Uuid> = sqlx::query_scalar!(
        "SELECT media_id FROM review_media WHERE review_id = $1",
        camp_id
    )
    .fetch_all(&mut *tx)
    .await?;
    photo_sync.extend(removed);
    if !photo_sync.is_empty() {
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::Photos {
                media_ids: photo_sync,
            }
            .into(),
        )
        .await?;
    }
    if public_change {
        summary::rebuild(&mut tx, None).await?;
        for (_, product_id, ..) in &wanted {
            if let Some(p) = product_id {
                summary::rebuild(&mut tx, Some(*p)).await?;
            }
        }
        for e in existing.iter().filter(|e| e.product_id.is_some()) {
            summary::rebuild(&mut tx, e.product_id).await?;
        }
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::Updated {
                review_ids: touched.clone(),
            }
            .into(),
        )
        .await?;
    }
    outbox::enqueue(
        &mut tx,
        &ReviewEvent::Submitted {
            review_ids: touched,
            min_rating,
        }
        .into(),
    )
    .await?;
    tx.commit().await?;
    Ok(thanks(&settings, Some(until)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_names_keep_the_first_name_and_one_initial() {
        assert_eq!(display_name("Camille", Some("Durand")), "Camille D.");
        assert_eq!(
            display_name(" Yassine ", Some("Ait Benhaddou")),
            "Yassine B."
        );
        assert_eq!(display_name("Lina", None), "Lina");
        assert_eq!(display_name("Lina", Some("  ")), "Lina");
        assert_eq!(display_name("Élodie", Some("éric")), "Élodie É.");
    }

    fn submission() -> Submission {
        serde_json::from_value(json!({
            "rating": 4, "body": "Une nuit magnifique sous les étoiles, merci !",
            "display_name": "Camille D.", "consent": true,
        }))
        .unwrap()
    }

    fn fields(e: AppError) -> Value {
        match e {
            AppError::Domain { details, .. } => details.unwrap()["fields"].clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_rule_names_its_field() {
        let settings = ReviewSettings::default();
        let product = Uuid::now_v7();
        let kinds = [(product, CriterionScope::Activity)];
        let none = HashSet::new();
        assert!(validate(&submission(), &settings, &kinds, &none).is_ok());

        let mut s = submission();
        s.rating = 0;
        s.body = "Trop court".into();
        s.title = Some("x".repeat(101));
        s.display_name = "   ".into();
        s.country = Some("France".into());
        s.consent = false;
        s.sub_ratings.insert("wifi".into(), json!(5));
        s.products = vec![
            ProductPart {
                product_id: product,
                rating: 9,
                body: Some("y".repeat(1001)),
                sub_ratings: Map::new(),
            },
            ProductPart {
                product_id: Uuid::now_v7(),
                rating: 5,
                body: None,
                sub_ratings: Map::new(),
            },
        ];
        s.products[0].sub_ratings.insert("guide".into(), json!(6));
        s.photo_ids = vec![Uuid::now_v7()];
        let f = fields(validate(&s, &settings, &kinds, &none).unwrap_err());
        for key in [
            "rating",
            "body",
            "title",
            "display_name",
            "country",
            "consent",
            "sub_ratings.wifi",
            "products.0.rating",
            "products.0.body",
            "products.0.sub_ratings.guide",
            "products.1.product_id",
            "photo_ids",
        ] {
            assert!(f.get(key).is_some(), "{key}: {f}");
        }
        assert_eq!(f["body"], "too_short");

        let mut s = submission();
        s.body = "z".repeat(3001);
        assert_eq!(
            fields(validate(&s, &settings, &kinds, &none).unwrap_err())["body"],
            "too_long"
        );
    }

    #[test]
    fn the_thank_you_screen_never_depends_on_the_rating() {
        let mut settings = ReviewSettings::default();
        settings.google.place_id = Some("ChIJ123".into());
        let t = thanks(&settings, None);
        assert_eq!(
            t["google_url"],
            "https://search.google.com/local/writereview?placeid=ChIJ123"
        );
        assert!(t.get("rating").is_none());
    }
}
