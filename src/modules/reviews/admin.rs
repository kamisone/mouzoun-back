//! Admin › Avis clients (`/v1/admin/reviews...`, permission `reviews.moderate` on every route):
//! the moderation queue and its tabs, the detail, decisions, replies, photos, manual reviews,
//! reports, review requests, the suppression list, the dashboard figures and the staff alert
//! preference. Hard delete is for super admins only. The review token is never exposed (only its
//! hash is stored).

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    auth::Staff,
    db::reviews::RejectionReason,
    error::{AppError, AppResult},
    services::{
        audit,
        reviews::{
            form,
            moderation::{self, Action, ManualReview, PhotoPatch},
            notify, requests,
            settings::ReviewSettings,
            suppressions,
        },
    },
    state::AppState,
};

const PERMISSION: &str = "reviews.moderate";
const PER_PAGE: i64 = 25;

fn page_of(page: Option<i64>, per_page: Option<i64>) -> (i64, i64) {
    let per = per_page.unwrap_or(PER_PAGE).clamp(1, 100);
    let page = page.unwrap_or(1).max(1);
    (per, (page - 1) * per)
}

fn reason_of(code: Option<&str>, field: &str) -> AppResult<Option<RejectionReason>> {
    match code.filter(|c| !c.is_empty()) {
        None => Ok(None),
        Some(c) => RejectionReason::ALL
            .iter()
            .find(|r| r.as_str() == c)
            .copied()
            .map(Some)
            .ok_or_else(|| invalid(field)),
    }
}

fn invalid(field: &str) -> AppError {
    let mut e = BTreeMap::new();
    e.insert(field.to_string(), "invalid");
    form::invalid_fields(e)
}

fn required(field: &str) -> AppError {
    let mut e = BTreeMap::new();
    e.insert(field.to_string(), "required");
    form::invalid_fields(e)
}

// ---- Queue ----------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    /// pending (default) | approved | rejected | reported | all
    pub tab: Option<String>,
    /// 1..5, or `low` (≤ 3)
    pub rating: Option<String>,
    /// camp | product
    pub subject: Option<String>,
    pub product_id: Option<Uuid>,
    pub lang: Option<String>,
    pub photos: Option<bool>,
    /// with | without
    pub reply: Option<String>,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub source: Option<String>,
    pub q: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

pub async fn list(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let tab = q.tab.as_deref().unwrap_or("pending");
    if !matches!(
        tab,
        "pending" | "approved" | "rejected" | "reported" | "all" | "spam"
    ) {
        return Err(invalid("tab"));
    }
    let (rating, low) = match q.rating.as_deref() {
        Some("low") => (None, true),
        Some(r) => (r.parse::<i16>().ok().filter(|r| (1..=5).contains(r)), false),
        None => (None, false),
    };
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
    let (limit, offset) = page_of(q.page, q.per_page);
    let rows = sqlx::query!(
        r#"SELECT r.id, r.status, r.rating, r.subject_type, r.product_id, p.kind AS "product_kind?",
                  pt.name AS "product_name?", r.title, r.body, r.display_name, r.author_country, r.locale,
                  r.verified AS "verified!", r.source, r.created_at, r.experience_date, r.is_featured,
                  r.reply_body IS NOT NULL AS "has_reply!",
                  (SELECT count(*) FROM review_media m WHERE m.review_id = r.id) AS "photo_count!",
                  (SELECT count(*) FROM review_reports rp WHERE rp.review_id = r.id AND rp.status = 'open') AS "open_reports!",
                  count(*) OVER () AS "total!"
           FROM reviews r
           LEFT JOIN products p ON p.id = r.product_id
           LEFT JOIN product_translations pt ON pt.product_id = r.product_id AND pt.locale = 'fr'
           WHERE ($1 = 'all'
                  OR ($1 = 'reported' AND EXISTS (SELECT 1 FROM review_reports rp WHERE rp.review_id = r.id AND rp.status = 'open'))
                  OR r.status = $1)
             AND ($2::int2 IS NULL OR r.rating = $2)
             AND (NOT $3 OR r.rating <= 3)
             AND ($4::text IS NULL OR r.subject_type = $4)
             AND ($5::uuid IS NULL OR r.product_id = $5)
             AND ($6::text IS NULL OR r.locale = $6)
             AND (NOT $7 OR EXISTS (SELECT 1 FROM review_media m WHERE m.review_id = r.id))
             AND ($8::text IS NULL OR ($8 = 'with') = (r.reply_body IS NOT NULL))
             AND ($9::date IS NULL OR r.created_at >= $9::date)
             AND ($10::date IS NULL OR r.created_at < $10::date + 1)
             AND ($11::text IS NULL OR r.source = $11)
             AND ($12::text IS NULL OR r.body ILIKE $12 OR r.title ILIKE $12 OR r.display_name ILIKE $12
                  OR r.author_name ILIKE $12)
           ORDER BY CASE WHEN $1 = 'pending' THEN r.created_at END ASC, r.created_at DESC, r.id
           LIMIT $13 OFFSET $14"#,
        tab,
        rating,
        low,
        q.subject.as_deref().filter(|s| *s == "camp" || *s == "product"),
        q.product_id,
        q.lang.as_deref().filter(|s| !s.is_empty()),
        q.photos.unwrap_or(false),
        q.reply.as_deref().filter(|s| *s == "with" || *s == "without"),
        q.from,
        q.to,
        q.source.as_deref().filter(|s| !s.is_empty()),
        search,
        limit,
        offset
    )
    .fetch_all(&state.db)
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let text = r.body.or(r.title).unwrap_or_default();
            let mut excerpt: String = text.chars().take(160).collect();
            if text.chars().count() > 160 {
                excerpt.push('…');
            }
            json!({
                "id": r.id, "status": r.status, "rating": r.rating, "subject": r.subject_type,
                "product_id": r.product_id, "product_kind": r.product_kind, "product_name": r.product_name,
                "excerpt": excerpt, "display_name": r.display_name, "country": r.author_country,
                "locale": r.locale, "verified": r.verified, "source": r.source, "created_at": r.created_at,
                "experience_date": r.experience_date, "is_featured": r.is_featured, "has_reply": r.has_reply,
                "photo_count": r.photo_count, "open_reports": r.open_reports,
            })
        })
        .collect();
    Ok(Json(
        json!({ "items": items, "total": total, "counts": counts_value(&state).await? }),
    ))
}

async fn counts_value(state: &AppState) -> AppResult<Value> {
    let c = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE status = 'pending') AS "pending!",
                  count(*) FILTER (WHERE status = 'approved') AS "approved!",
                  count(*) FILTER (WHERE status = 'rejected') AS "rejected!",
                  count(*) FILTER (WHERE status = 'spam') AS "spam!",
                  count(*) AS "all!",
                  (SELECT count(DISTINCT review_id) FROM review_reports WHERE status = 'open') AS "reported!"
           FROM reviews"#
    )
    .fetch_one(&state.db)
    .await?;
    Ok(json!({
        "pending": c.pending, "approved": c.approved, "rejected": c.rejected, "spam": c.spam,
        "all": c.all, "reported": c.reported,
    }))
}

/// The menu badge: reviews to moderate and open reports.
pub async fn counts(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    Ok(Json(counts_value(&state).await?))
}

// ---- Detail ---------------------------------------------------------------------------------------

pub async fn show(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let r = sqlx::query!(
        r#"SELECT r.id, r.status, r.subject_type, r.product_id, p.kind AS "product_kind?", pt.name AS "product_name?",
                  r.rating, r.sub_ratings, r.title, r.body, r.display_name, r.author_name, r.author_country,
                  r.traveller_type, r.locale, r.verified AS "verified!", r.source, r.experience_date, r.created_at,
                  r.updated_at, r.published_at, r.moderated_at, mu.full_name AS "moderated_by?", r.rejection_reason,
                  r.rejection_note, r.moderation_note, r.is_featured, r.reply_body, r.reply_locale, r.replied_at,
                  r.reply_updated_at, r.reply_notified_at, r.published_notified_at, r.incentive_disclosure,
                  r.consent_publish_at, r.edit_until, r.booking_id, r.order_id, r.customer_id, r.request_id,
                  r.ip_hash IS NOT NULL AS "has_ip!", o.number AS "order_number?"
           FROM reviews r
           LEFT JOIN products p ON p.id = r.product_id
           LEFT JOIN product_translations pt ON pt.product_id = r.product_id AND pt.locale = 'fr'
           LEFT JOIN users mu ON mu.id = r.moderated_by
           LEFT JOIN orders o ON o.id = r.order_id
           WHERE r.id = $1"#,
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;

    // Photos: private ones through short-lived signed URLs (moderators only).
    let media = sqlx::query!(
        r#"SELECT rm.media_id, rm.status, rm.sort_order, m.origin, m.visibility,
                  t.alt_text AS "alt?"
           FROM review_media rm JOIN media_assets m ON m.id = rm.media_id
           LEFT JOIN media_asset_translations t ON t.media_asset_id = m.id AND t.locale = $2
           WHERE rm.review_id = $1 ORDER BY rm.sort_order"#,
        id,
        r.locale
    )
    .fetch_all(&state.db)
    .await?;
    let r_locale = r.locale.clone();
    let ids: Vec<Uuid> = media.iter().map(|m| m.media_id).collect();
    let dtos = state.media.statuses(&ids).await?;
    let month = r.experience_date;
    let photos: Vec<Value> = media
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let dto = dtos.iter().find(|d| d.id == m.media_id);
            json!({
                "id": m.media_id,
                "status": m.status,
                "url": dto.map(|d| d.url.clone()),
                "thumb_url": dto.and_then(|d| d.thumb_url.clone()),
                "processing": dto.map(|d| d.status),
                "deleted": dto.is_none_or(|d| d.deleted_at.is_some()),
                "visibility": m.visibility,
                "reusable": m.origin == "library",
                "alt": m.alt,
                "default_alt": crate::services::reviews::texts::photo_alt(&r.display_name, month, &r.locale, i),
            })
        })
        .collect();

    // The booking (staff with bookings.read only).
    let booking = match (r.booking_id, staff.can("bookings.read")) {
        (Some(b), true) => sqlx::query!(
            r#"SELECT b.id, b.reference, b.arrival_date, b.departure_date, b.status,
                      ARRAY(SELECT COALESCE(pt.name, '') FROM booking_items bi
                            LEFT JOIN product_translations pt ON pt.product_id = bi.product_id AND pt.locale = 'fr'
                            WHERE bi.booking_id = b.id AND bi.parent_item_id IS NULL AND bi.status = 'active') AS "products!"
               FROM bookings b WHERE b.id = $1"#,
            b
        )
        .fetch_optional(&state.db)
        .await?
        .map(|b| {
            json!({ "id": b.id, "reference": b.reference, "arrival": b.arrival_date,
                     "departure": b.departure_date, "status": b.status, "products": b.products })
        }),
        (Some(_), false) => Some(json!({ "hidden": true })),
        _ => None,
    };

    let request = match r.request_id {
        Some(req) => sqlx::query!(
            r#"SELECT id, status, email::text AS "email!", locale, scheduled_for, sent_at, reminded_at, opened_at,
                      completed_at, expires_at, cancel_reason
               FROM review_requests WHERE id = $1"#,
            req
        )
        .fetch_optional(&state.db)
        .await?
        .map(|q| {
            json!({ "id": q.id, "status": q.status, "email": q.email, "locale": q.locale,
                     "scheduled_for": q.scheduled_for, "sent_at": q.sent_at, "reminded_at": q.reminded_at,
                     "opened_at": q.opened_at, "completed_at": q.completed_at, "expires_at": q.expires_at,
                     "cancel_reason": q.cancel_reason })
        }),
        None => None,
    };

    // Duplicate / fake signals: other reviews from the same customer, IP hash or email.
    let related = sqlx::query!(
        r#"SELECT o.id, o.status, o.rating, o.created_at, o.display_name, o.subject_type, o.request_id,
                  (o.customer_id IS NOT NULL AND o.customer_id = r.customer_id) AS "same_customer!",
                  (o.ip_hash IS NOT NULL AND o.ip_hash = r.ip_hash) AS "same_ip!",
                  (oq.email IS NOT NULL AND oq.email = rq.email) AS "same_email!"
           FROM reviews r
           LEFT JOIN review_requests rq ON rq.id = r.request_id
           JOIN reviews o ON o.id <> r.id
           LEFT JOIN review_requests oq ON oq.id = o.request_id
           WHERE r.id = $1
             AND ((o.customer_id IS NOT NULL AND o.customer_id = r.customer_id)
                  OR (o.ip_hash IS NOT NULL AND o.ip_hash = r.ip_hash)
                  OR (oq.email IS NOT NULL AND oq.email = rq.email))
           ORDER BY o.created_at DESC LIMIT 20"#,
        id
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|o| {
        let same_request = o.request_id.is_some() && o.request_id == r.request_id;
        json!({ "id": o.id, "status": o.status, "rating": o.rating, "created_at": o.created_at,
                 "display_name": o.display_name, "subject": o.subject_type, "same_request": same_request,
                 "same_customer": o.same_customer, "same_ip": o.same_ip, "same_email": o.same_email })
    })
    .collect::<Vec<_>>();

    let history = sqlx::query!(
        r#"SELECT a.action, a.created_at, a.changes, u.full_name AS "user?"
           FROM audit_logs a LEFT JOIN users u ON u.id = a.actor_user_id
           WHERE a.entity_type = 'review' AND a.entity_id = $1
           ORDER BY a.created_at DESC, a.id DESC LIMIT 100"#,
        id.to_string()
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(
        |a| json!({ "action": a.action, "at": a.created_at, "user": a.user, "changes": a.changes }),
    )
    .collect::<Vec<_>>();

    let reports = sqlx::query!(
        r#"SELECT rp.id, rp.reason, rp.details, rp.reporter_email::text AS "email?", rp.status, rp.created_at,
                  rp.handled_at, rp.handling_note, u.full_name AS "handled_by?"
           FROM review_reports rp LEFT JOIN users u ON u.id = rp.handled_by
           WHERE rp.review_id = $1 ORDER BY rp.created_at DESC"#,
        id
    )
    .fetch_all(&state.db)
    .await?
    .into_iter()
    .map(|p| json!({ "id": p.id, "reason": p.reason, "details": p.details, "email": p.email, "status": p.status,
                      "created_at": p.created_at, "handled_at": p.handled_at, "note": p.handling_note,
                      "handled_by": p.handled_by }))
    .collect::<Vec<_>>();

    let settings = ReviewSettings::load(&state.db).await?;
    Ok(Json(json!({
        "review": {
            "id": r.id, "status": r.status, "subject": r.subject_type, "product_id": r.product_id,
            "product_kind": r.product_kind, "product_name": r.product_name, "rating": r.rating,
            "sub_ratings": r.sub_ratings, "title": r.title, "body": r.body, "display_name": r.display_name,
            "author_name": r.author_name, "country": r.author_country, "traveller_type": r.traveller_type,
            "locale": r.locale, "verified": r.verified, "source": r.source, "experience_date": r.experience_date,
            "created_at": r.created_at, "updated_at": r.updated_at, "published_at": r.published_at,
            "moderated_at": r.moderated_at, "moderated_by": r.moderated_by,
            "rejection_reason": r.rejection_reason, "rejection_note": r.rejection_note,
            "moderation_note": r.moderation_note, "is_featured": r.is_featured,
            "reply": r.reply_body.as_ref().map(|b| json!({ "body": b, "locale": r.reply_locale, "replied_at": r.replied_at,
                                                         "updated_at": r.reply_updated_at, "notified_at": r.reply_notified_at })),
            "published_notified_at": r.published_notified_at, "incentive_disclosure": r.incentive_disclosure,
            "consent_publish_at": r.consent_publish_at, "edit_until": r.edit_until,
            "order": r.order_id.map(|o| json!({ "id": o, "number": r.order_number })),
            "customer_id": r.customer_id, "has_ip_hash": r.has_ip,
        },
        "photos": photos,
        "booking": booking,
        "request": request,
        "related": related,
        "history": history,
        "reports": reports,
        "reply_templates": settings_reply_templates(&state).await?,
        // The reject dialog prefills the note in the author's language.
        "rejection_notes": crate::db::reviews::RejectionReason::ALL
            .iter()
            .map(|r| (r.as_str().to_string(), json!(crate::services::reviews::texts::rejection_note(*r, &r_locale))))
            .collect::<serde_json::Map<String, Value>>(),
        "reply_email_enabled": settings.reply_email_enabled,
        "can_delete": is_super_admin(&state, staff.id).await?,
    })))
}

async fn settings_reply_templates(state: &AppState) -> AppResult<Value> {
    Ok(
        sqlx::query_scalar!("SELECT value FROM settings WHERE key = 'reviews.reply_templates'")
            .fetch_optional(&state.db)
            .await?
            .unwrap_or_else(|| json!([])),
    )
}

async fn is_super_admin(state: &AppState, user_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM user_roles ur JOIN roles ro ON ro.id = ur.role_id
                          WHERE ur.user_id = $1 AND ro.code = 'super_admin') AS "e!""#,
        user_id
    )
    .fetch_one(&state.db)
    .await?)
}

// ---- Decisions -------------------------------------------------------------------------------------

/// Fields of the guest's review that staff can never change.
const READ_ONLY: &[&str] = &[
    "rating",
    "sub_ratings",
    "title",
    "body",
    "display_name",
    "author_name",
    "country",
    "author_country",
    "traveller_type",
    "locale",
    "experience_date",
];

#[derive(Debug, Default, Deserialize)]
pub struct ReviewPatch {
    /// approved | rejected | spam
    pub status: Option<String>,
    pub rejection_reason: Option<String>,
    pub rejection_note: Option<String>,
    pub is_featured: Option<bool>,
    /// Internal note (never shown to the guest).
    pub moderation_note: Option<String>,
}

pub async fn update(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(body): Json<Value>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let fields: BTreeMap<String, &'static str> = body
        .as_object()
        .map(|o| {
            o.keys()
                .filter(|k| READ_ONLY.contains(&k.as_str()))
                .map(|k| (k.clone(), "read_only"))
                .collect()
        })
        .unwrap_or_default();
    if !fields.is_empty() {
        return Err(form::invalid_fields(fields));
    }
    let p: ReviewPatch = serde_json::from_value(body)
        .map_err(|e| AppError::BadRequest(format!("invalid body: {e}")))?;
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    let mut outcome = None;
    if let Some(status) = p.status.as_deref() {
        let current: String = sqlx::query_scalar!("SELECT status FROM reviews WHERE id = $1", id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
        let action = match status {
            "approved" => Action::Publish,
            "spam" => Action::Spam,
            "rejected" => {
                let reason = reason_of(p.rejection_reason.as_deref(), "rejection_reason")?
                    .ok_or_else(|| required("rejection_reason"))?;
                let note = p.rejection_note.clone();
                if current == "approved" {
                    Action::Unpublish { reason, note }
                } else {
                    Action::Reject { reason, note }
                }
            }
            _ => return Err(invalid("status")),
        };
        outcome = Some(
            moderation::apply(&mut tx, &staff.actor(), Some(staff.id), id, &action, now).await?,
        );
    }
    if let Some(on) = p.is_featured {
        outcome = Some(
            moderation::apply(
                &mut tx,
                &staff.actor(),
                Some(staff.id),
                id,
                &Action::Feature(on),
                now,
            )
            .await?,
        );
    }
    if let Some(note) = &p.moderation_note {
        let note = note.trim();
        let before: Option<String> = sqlx::query_scalar!(
            "UPDATE reviews r SET moderation_note = NULLIF($2, '')
             FROM (SELECT moderation_note FROM reviews WHERE id = $1 FOR UPDATE) old
             WHERE r.id = $1 RETURNING old.moderation_note",
            id,
            note
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
        audit::record(
            &mut tx,
            &staff.actor(),
            "review.noted",
            "review",
            &id.to_string(),
            json!({ "before": before, "after": note }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "outcome": outcome })))
}

#[derive(Debug, Deserialize)]
pub struct Bulk {
    pub ids: Vec<Uuid>,
    /// publish | reject | feature
    pub action: String,
    pub rejection_reason: Option<String>,
    pub rejection_note: Option<String>,
}

/// One decision for many reviews; each review is done or skipped on its own (the report says
/// which and why), in one transaction.
pub async fn bulk(
    State(state): State<AppState>,
    staff: Staff,
    Json(b): Json<Bulk>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    if b.ids.is_empty() || b.ids.len() > 200 {
        return Err(invalid("ids"));
    }
    let action = match b.action.as_str() {
        "publish" => Action::Publish,
        "feature" => Action::Feature(true),
        "reject" => Action::Reject {
            reason: reason_of(b.rejection_reason.as_deref(), "rejection_reason")?
                .ok_or_else(|| required("rejection_reason"))?,
            note: b.rejection_note.clone(),
        },
        _ => return Err(invalid("action")),
    };
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    let mut done = vec![];
    let mut skipped = vec![];
    for id in &b.ids {
        let mut sp = sqlx::Connection::begin(&mut *tx).await?;
        // Rejecting a published review in bulk is an unpublish (the author is informed).
        let action = match &action {
            Action::Reject { reason, note } => {
                let status: Option<String> =
                    sqlx::query_scalar!("SELECT status FROM reviews WHERE id = $1", id)
                        .fetch_optional(&mut *sp)
                        .await?;
                if status.as_deref() == Some("approved") {
                    Action::Unpublish {
                        reason: *reason,
                        note: note.clone(),
                    }
                } else {
                    action.clone()
                }
            }
            a => a.clone(),
        };
        match moderation::apply(&mut sp, &staff.actor(), Some(staff.id), *id, &action, now).await {
            Ok(o) => {
                sp.commit().await?;
                done.push(o);
            }
            Err(e) => {
                sp.rollback().await?;
                skipped.push(json!({ "id": id, "error": error_code(&e) }));
            }
        }
    }
    tx.commit().await?;
    Ok(Json(json!({ "done": done, "skipped": skipped })))
}

fn error_code(e: &AppError) -> String {
    match e {
        AppError::NotFound => "not_found".into(),
        AppError::Domain { code, .. } => (*code).to_string(),
        _ => "error".into(),
    }
}

// ---- Reply -------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ReplyBody {
    pub body: String,
    pub locale: Option<String>,
}

pub async fn put_reply(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(b): Json<ReplyBody>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let settings = ReviewSettings::load(&state.db).await?;
    let mut tx = state.db.begin().await?;
    let emailed = moderation::reply(
        &mut tx,
        &staff.actor(),
        staff.id,
        id,
        &b.body,
        b.locale.as_deref(),
        &settings,
        state.clock.now(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "emailed": emailed })))
}

pub async fn delete_reply(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    staff.require(PERMISSION)?;
    let mut tx = state.db.begin().await?;
    moderation::delete_reply(&mut tx, &staff.actor(), id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Photos --------------------------------------------------------------------------------------

pub async fn patch_photo(
    State(state): State<AppState>,
    staff: Staff,
    Path((id, media_id)): Path<(Uuid, Uuid)>,
    Json(p): Json<PhotoPatch>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    if p.reusable.is_some() && !staff.can("media.write") {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.db.begin().await?;
    let out = moderation::photo(&mut tx, &staff.actor(), id, media_id, &p).await?;
    tx.commit().await?;
    Ok(Json(out))
}

// ---- Manual review, hard delete --------------------------------------------------------------------

pub async fn create(
    State(state): State<AppState>,
    staff: Staff,
    Json(m): Json<ManualReview>,
) -> AppResult<(StatusCode, Json<Value>)> {
    staff.require(PERMISSION)?;
    let settings = ReviewSettings::load(&state.db).await?;
    let mut tx = state.db.begin().await?;
    let id = moderation::create_manual(
        &mut tx,
        &staff.actor(),
        staff.can("bookings.read"),
        &m,
        &settings,
        state.clock.now(),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// "Supprimer définitivement" (the author asked for it): super admins only.
pub async fn destroy(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    staff.require(PERMISSION)?;
    if !is_super_admin(&state, staff.id).await? {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.db.begin().await?;
    moderation::delete(&mut tx, &staff.actor(), id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Reports -------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct ReportsQuery {
    /// open (default) | dismissed | actioned | all
    pub status: Option<String>,
    pub page: Option<i64>,
}

pub async fn reports(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<ReportsQuery>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let status = q.status.as_deref().unwrap_or("open");
    let (limit, offset) = page_of(q.page, None);
    let rows = sqlx::query!(
        r#"SELECT rp.id, rp.review_id, rp.reason, rp.details, rp.reporter_email::text AS "email?", rp.status,
                  rp.created_at, rp.handled_at, rp.handling_note, u.full_name AS "handled_by?",
                  r.rating, r.display_name, r.status AS review_status, r.body, r.title,
                  count(*) OVER () AS "total!"
           FROM review_reports rp
           JOIN reviews r ON r.id = rp.review_id
           LEFT JOIN users u ON u.id = rp.handled_by
           WHERE ($1 = 'all' OR rp.status = $1)
           ORDER BY rp.created_at DESC LIMIT $2 OFFSET $3"#,
        status,
        limit,
        offset
    )
    .fetch_all(&state.db)
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let text = r.body.or(r.title).unwrap_or_default();
            json!({ "id": r.id, "review_id": r.review_id, "reason": r.reason, "details": r.details, "email": r.email,
                     "status": r.status, "created_at": r.created_at, "handled_at": r.handled_at,
                     "note": r.handling_note, "handled_by": r.handled_by,
                     "review": { "rating": r.rating, "display_name": r.display_name, "status": r.review_status,
                                 "excerpt": text.chars().take(160).collect::<String>() } })
        })
        .collect();
    Ok(Json(json!({ "items": items, "total": total })))
}

#[derive(Debug, Deserialize)]
pub struct ReportPatch {
    /// dismissed | actioned
    pub status: String,
    pub note: Option<String>,
    /// When acting: the reason given to the author (default: from the report's reason).
    pub rejection_reason: Option<String>,
}

pub async fn patch_report(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(b): Json<ReportPatch>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let act = match b.status.as_str() {
        "actioned" => true,
        "dismissed" => false,
        _ => return Err(invalid("status")),
    };
    let reason = reason_of(b.rejection_reason.as_deref(), "rejection_reason")?;
    let mut tx = state.db.begin().await?;
    let out = moderation::handle_report(
        &mut tx,
        &staff.actor(),
        staff.id,
        id,
        act,
        reason,
        b.note.as_deref(),
        state.clock.now(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(out))
}

// ---- Requests ("Demandes d'avis") ------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct RequestsQuery {
    pub status: Option<String>,
    pub q: Option<String>,
    pub page: Option<i64>,
}

pub async fn requests_list(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<RequestsQuery>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let (limit, offset) = page_of(q.page, None);
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
    let rows = sqlx::query!(
        r#"SELECT rq.id, rq.status, rq.email::text AS "email!", rq.locale, rq.booking_id, b.reference AS "reference?",
                  rq.order_id, o.number AS "order_number?",
                  NULLIF(btrim(concat_ws(' ', c.first_name, c.last_name)), '') AS "customer?",
                  rq.scheduled_for, rq.sent_at, rq.reminded_at, rq.opened_at, rq.completed_at, rq.expires_at,
                  rq.cancel_reason, rq.created_at,
                  EXISTS (SELECT 1 FROM review_email_suppressions s WHERE s.email = rq.email) AS "suppressed!",
                  count(*) OVER () AS "total!"
           FROM review_requests rq
           LEFT JOIN bookings b ON b.id = rq.booking_id
           LEFT JOIN orders o ON o.id = rq.order_id
           LEFT JOIN customers c ON c.id = rq.customer_id
           WHERE ($1::text IS NULL OR rq.status = $1)
             AND ($2::text IS NULL OR rq.email::text ILIKE $2 OR b.reference ILIKE $2 OR o.number ILIKE $2
                  OR concat_ws(' ', c.first_name, c.last_name) ILIKE $2)
           ORDER BY rq.created_at DESC LIMIT $3 OFFSET $4"#,
        q.status.as_deref().filter(|s| !s.is_empty() && *s != "all"),
        search,
        limit,
        offset
    )
    .fetch_all(&state.db)
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let can_resend = !r.suppressed
                && r.reminded_at.is_none()
                && !matches!(r.status.as_str(), "completed" | "suppressed" | "cancelled");
            json!({ "id": r.id, "status": r.status, "email": r.email, "locale": r.locale, "booking_id": r.booking_id,
                     "reference": r.reference, "order_id": r.order_id, "order_number": r.order_number,
                     "customer": r.customer, "scheduled_for": r.scheduled_for, "sent_at": r.sent_at,
                     "reminded_at": r.reminded_at, "opened_at": r.opened_at, "completed_at": r.completed_at,
                     "expires_at": r.expires_at, "cancel_reason": r.cancel_reason, "created_at": r.created_at,
                     "suppressed": r.suppressed, "can_resend": can_resend })
        })
        .collect();
    Ok(Json(json!({ "items": items, "total": total })))
}

pub async fn resend(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    requests::resend(&state.db, id, state.clock.now()).await?;
    let mut conn = state.db.acquire().await?;
    audit::record(
        &mut conn,
        &staff.actor(),
        "review_request.resent",
        "review_request",
        &id.to_string(),
        json!({}),
    )
    .await?;
    Ok(Json(json!({ "resent": true })))
}

#[derive(Debug, Default, Deserialize)]
pub struct RequestNow {
    /// Another address typed by staff (else the booking's).
    pub email: Option<String>,
}

/// "Demander un avis" on a booking.
pub async fn request_for_booking(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    body: Option<Json<RequestNow>>,
) -> AppResult<(StatusCode, Json<Value>)> {
    staff.require(PERMISSION)?;
    staff.require("bookings.read")?;
    let email = body.as_ref().and_then(|b| b.email.clone());
    let request_id = requests::request_now(
        &state.db,
        id,
        email.as_deref().map(str::trim).filter(|e| !e.is_empty()),
        state.clock.now(),
    )
    .await?;
    let mut conn = state.db.acquire().await?;
    audit::record(
        &mut conn,
        &staff.actor(),
        "review_request.requested",
        "booking",
        &id.to_string(),
        json!({ "request_id": request_id, "other_email": email.is_some() }),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "request_id": request_id })),
    ))
}

// ---- Suppression list --------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct SuppressionsQuery {
    pub q: Option<String>,
    pub page: Option<i64>,
}

pub async fn suppressions_list(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<SuppressionsQuery>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let (limit, offset) = page_of(q.page, None);
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
    let rows = sqlx::query!(
        r#"SELECT email::text AS "email!", reason, created_at, count(*) OVER () AS "total!"
           FROM review_email_suppressions
           WHERE $1::text IS NULL OR email::text ILIKE $1
           ORDER BY created_at DESC LIMIT $2 OFFSET $3"#,
        search,
        limit,
        offset
    )
    .fetch_all(&state.db)
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    Ok(Json(json!({
        "items": rows.into_iter().map(|r| json!({ "email": r.email, "reason": r.reason, "created_at": r.created_at })).collect::<Vec<_>>(),
        "total": total,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct SuppressionRemove {
    /// Staff confirm the person asked to receive review emails again.
    #[serde(default)]
    pub person_asked: bool,
}

pub async fn suppression_get(
    State(state): State<AppState>,
    staff: Staff,
    Path(email): Path<String>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let mut conn = state.db.acquire().await?;
    let reason = suppressions::find(&mut conn, &email)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(json!({ "email": email, "reason": reason })))
}

pub async fn suppression_remove(
    State(state): State<AppState>,
    staff: Staff,
    Path(email): Path<String>,
    body: Option<Json<SuppressionRemove>>,
) -> AppResult<StatusCode> {
    staff.require(PERMISSION)?;
    if !body.is_some_and(|b| b.person_asked) {
        return Err(required("person_asked"));
    }
    let mut tx = state.db.begin().await?;
    let reason = suppressions::find(&mut tx, &email)
        .await?
        .ok_or(AppError::NotFound)?;
    // An erased customer stays erased.
    if reason == crate::db::reviews::SuppressionReason::Erasure {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "suppression_erasure",
            "this address belongs to an erased customer",
        ));
    }
    suppressions::remove(&mut tx, &email).await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "review_suppression.removed",
        "review_suppression",
        &email,
        json!({ "reason": reason, "person_asked": true }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Dashboard -----------------------------------------------------------------------------------

pub async fn stats(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    let now = state.clock.now();
    Ok(Json(stats_value(&state.db, now).await?))
}

pub async fn stats_value(db: &sqlx::PgPool, now: DateTime<Utc>) -> AppResult<Value> {
    let year = now - Duration::days(365);
    let quarter = now - Duration::days(90);
    let s = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE status = 'approved' AND published_at >= $1) AS "count!",
                  round(avg(rating) FILTER (WHERE status = 'approved' AND published_at >= $1), 1)::float8 AS "average?",
                  count(*) FILTER (WHERE status = 'pending') AS "pending!",
                  count(*) FILTER (WHERE status = 'approved' AND published_at >= $1 AND reply_body IS NOT NULL) AS "replied!",
                  (SELECT count(DISTINCT review_id) FROM review_reports WHERE status = 'open') AS "reports!"
           FROM reviews"#,
        year
    )
    .fetch_one(db)
    .await?;
    let f = sqlx::query!(
        r#"SELECT count(*) AS "sent!", count(opened_at) AS "opened!", count(completed_at) AS "completed!"
           FROM review_requests WHERE sent_at >= $1"#,
        quarter
    )
    .fetch_one(db)
    .await?;
    let low: Vec<Value> = sqlx::query!(
        r#"SELECT id, rating, display_name, status, created_at, COALESCE(body, title, '') AS "text!"
           FROM reviews WHERE rating <= 2 AND status <> 'spam' ORDER BY created_at DESC LIMIT 5"#
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|r| json!({ "id": r.id, "rating": r.rating, "display_name": r.display_name, "status": r.status,
                      "created_at": r.created_at, "excerpt": r.text.chars().take(120).collect::<String>() }))
    .collect();
    let rate = |a: i64, b: i64| {
        if b > 0 {
            Some(a as f64 / b as f64)
        } else {
            None
        }
    };
    Ok(json!({
        "last_12_months": { "count": s.count, "average": s.average },
        "pending": s.pending,
        "open_reports": s.reports,
        "response_rate": rate(s.replied, s.count),
        "funnel_90_days": { "sent": f.sent, "opened": f.opened, "completed": f.completed },
        "latest_low": low,
    }))
}

// ---- The signed-in staff member's alert preference --------------------------------------------

pub async fn alerts(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    Ok(Json(
        json!({ "enabled": notify::staff_alerts_on(&state.db, staff.id).await? }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct AlertsBody {
    pub enabled: bool,
}

pub async fn set_alerts(
    State(state): State<AppState>,
    staff: Staff,
    Json(b): Json<AlertsBody>,
) -> AppResult<Json<Value>> {
    staff.require(PERMISSION)?;
    notify::set_staff_alerts(&state.db, staff.id, b.enabled).await?;
    Ok(Json(json!({ "enabled": b.enabled })))
}
