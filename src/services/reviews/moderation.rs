//! Moderation of guest reviews (Admin › Avis clients, permission `reviews.moderate`).
//!
//! Moderation is about the publication policy, never about the rating: a review is rejected only
//! for a reason of the fixed list ([`RejectionReason`]), and the author is told why (L111-7-2).
//! Staff never edit the guest's text or rating: they publish, reject, mark as spam, unpublish,
//! feature, reply, and approve or hide single photos.
//!
//! Every action writes an audit row, rebuilds the affected summaries and queues its outbox events
//! in the caller's transaction:
//!
//! | action      | events                                                                 |
//! |-------------|------------------------------------------------------------------------|
//! | publish     | review.updated, review.photos, review.published (first time only)      |
//! | reject      | review.updated, review.photos, review.rejected (email with the reason) |
//! | unpublish   | same as reject (the author is informed)                                |
//! | spam        | review.updated, review.photos (no email)                               |
//! | feature     | review.updated                                                         |
//! | reply       | review.updated, review.replied (first reply only, if enabled)          |
//! | photo       | review.updated, review.photos                                          |
//! | delete      | review.updated, review.photos                                          |
//!
//! Guest photos are public only while the photo **and** its review are approved
//! (`review.photos` makes them so, after the commit): a rejected, spam, unpublished or deleted
//! review never has a public photo, and its photos go to the media trash.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

use super::{
    events::ReviewEvent,
    form::{self, BODY_MAX, DISPLAY_NAME_MAX, TITLE_MAX},
    settings::{CriterionScope, ReviewSettings},
    summary, tokens,
};
use crate::{
    db::reviews::{RejectionReason, TravellerType},
    error::{AppError, AppResult},
    services::{
        audit::{self, Actor},
        outbox,
    },
};
use axum::http::StatusCode;

/// Longest public reply.
pub const REPLY_MAX: usize = 2000;
/// Longest moderation or rejection note.
pub const NOTE_MAX: usize = 2000;
/// Days the author has to correct a review rejected for personal data (new edit link).
pub const REOPEN_DAYS: i64 = 14;

/// A moderation decision on one review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Publish,
    Reject {
        reason: RejectionReason,
        note: Option<String>,
    },
    /// No email; kept for the duplicate signals of the queue.
    Spam,
    /// A published review taken offline (reason from the same list, the author is informed).
    Unpublish {
        reason: RejectionReason,
        note: Option<String>,
    },
    Feature(bool),
}

impl Action {
    fn audit_name(&self) -> &'static str {
        match self {
            Self::Publish => "review.published",
            Self::Reject { .. } => "review.rejected",
            Self::Spam => "review.spam",
            Self::Unpublish { .. } => "review.unpublished",
            Self::Feature(true) => "review.featured",
            Self::Feature(false) => "review.unfeatured",
        }
    }
}

fn conflict(code: &'static str, message: &str) -> AppError {
    AppError::domain(StatusCode::CONFLICT, code, message.to_string())
}

fn clean_note(note: Option<&str>) -> AppResult<Option<String>> {
    let note = note.map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > NOTE_MAX) {
        let mut e = BTreeMap::new();
        e.insert("note".to_string(), "too_long");
        return Err(form::invalid_fields(e));
    }
    Ok(note.map(str::to_string))
}

struct Current {
    status: String,
    product_id: Option<Uuid>,
    body: Option<String>,
    published_at: Option<DateTime<Utc>>,
    published_notified_at: Option<DateTime<Utc>>,
    request_id: Option<Uuid>,
    is_featured: bool,
    has_author_email: bool,
}

async fn lock(conn: &mut PgConnection, id: Uuid) -> AppResult<Current> {
    let r = sqlx::query!(
        r#"SELECT r.status, r.product_id, r.body, r.published_at, r.published_notified_at, r.request_id,
                  r.is_featured,
                  (rr.email IS NOT NULL OR c.email IS NOT NULL) AS "has_author_email!"
           FROM reviews r
           LEFT JOIN review_requests rr ON rr.id = r.request_id
           LEFT JOIN customers c ON c.id = r.customer_id
           WHERE r.id = $1 FOR UPDATE OF r"#,
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok(Current {
        status: r.status,
        product_id: r.product_id,
        body: r.body,
        published_at: r.published_at,
        published_notified_at: r.published_notified_at,
        request_id: r.request_id,
        is_featured: r.is_featured,
        has_author_email: r.has_author_email,
    })
}

/// The photos of a review (every status).
async fn photo_ids(conn: &mut PgConnection, review_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar!(
        "SELECT media_id FROM review_media WHERE review_id = $1 ORDER BY sort_order",
        review_id
    )
    .fetch_all(conn)
    .await
}

/// The review's photos leave the site: rejected, to the media trash, and made private by the
/// `review.photos` handler. Never public again.
pub(crate) async fn withdraw_photos(
    conn: &mut PgConnection,
    review_id: Uuid,
) -> sqlx::Result<Vec<Uuid>> {
    let ids = photo_ids(conn, review_id).await?;
    sqlx::query!(
        "UPDATE review_media SET status = 'rejected' WHERE review_id = $1",
        review_id
    )
    .execute(&mut *conn)
    .await?;
    form::trash_media(conn, &ids).await?;
    // A photo made reusable by the owner goes back to being a guest photo.
    sqlx::query!(
        "UPDATE media_assets SET origin = 'review' WHERE id = ANY($1) AND origin = 'library'",
        &ids
    )
    .execute(&mut *conn)
    .await?;
    Ok(ids)
}

/// "Avis clients" (approved guest photos) in the media library, 0048.
async fn approved_folder(conn: &mut PgConnection) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar!(
        "SELECT id FROM media_folders WHERE parent_id IS NULL AND name = 'Avis clients' LIMIT 1"
    )
    .fetch_optional(conn)
    .await
}

/// What happened, for the HTTP answer and the bulk report.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Outcome {
    pub id: Uuid,
    pub status: String,
    pub is_featured: bool,
    pub emailed: bool,
}

/// Applies one decision. The caller owns the transaction (bulk actions share one).
pub async fn apply(
    conn: &mut PgConnection,
    actor: &Actor,
    staff_id: Option<Uuid>,
    id: Uuid,
    action: &Action,
    now: DateTime<Utc>,
) -> AppResult<Outcome> {
    let cur = lock(conn, id).await?;
    let mut emailed = false;
    let mut photos = vec![];
    let (status, featured) = match action {
        Action::Publish => {
            if cur.status == "approved" {
                return Err(conflict("review_already_published", "already published"));
            }
            sqlx::query!(
                "UPDATE reviews SET status = 'approved', published_at = COALESCE(published_at, $2),
                        rejection_reason = NULL, rejection_note = NULL, moderated_at = $2, moderated_by = $3,
                        edit_token_hash = NULL
                 WHERE id = $1",
                id,
                now,
                staff_id
            )
            .execute(&mut *conn)
            .await?;
            // Pending photos are approved with the review (unless hidden one by one before).
            sqlx::query!(
                "UPDATE review_media SET status = 'approved' WHERE review_id = $1 AND status = 'pending'",
                id
            )
            .execute(&mut *conn)
            .await?;
            if let Some(folder) = approved_folder(conn).await? {
                sqlx::query!(
                    "UPDATE media_assets m SET folder_id = $2 FROM review_media rm
                     WHERE rm.media_id = m.id AND rm.review_id = $1 AND rm.status = 'approved'
                       AND m.origin = 'review' AND m.deleted_at IS NULL",
                    id,
                    folder
                )
                .execute(&mut *conn)
                .await?;
            }
            photos = photo_ids(conn, id).await?;
            if cur.published_notified_at.is_none() && cur.has_author_email {
                sqlx::query!(
                    "UPDATE reviews SET published_notified_at = $2 WHERE id = $1",
                    id,
                    now
                )
                .execute(&mut *conn)
                .await?;
                outbox::enqueue(conn, &ReviewEvent::Published { review_id: id }.into()).await?;
                emailed = true;
            }
            ("approved", cur.is_featured)
        }
        Action::Reject { reason, note } | Action::Unpublish { reason, note } => {
            let unpublish = matches!(action, Action::Unpublish { .. });
            if unpublish && cur.status != "approved" {
                return Err(conflict("review_not_published", "not published"));
            }
            if !unpublish && cur.status == "rejected" {
                return Err(conflict("review_already_rejected", "already rejected"));
            }
            let note = clean_note(note.as_deref())?;
            // Personal data: the author can correct the review with a new edit link.
            let reopen = *reason == RejectionReason::PersonalData && cur.request_id.is_some();
            let token = reopen.then(tokens::new_token);
            sqlx::query!(
                "UPDATE reviews SET status = 'rejected', rejection_reason = $2, rejection_note = $3,
                        is_featured = false, moderated_at = $4, moderated_by = $5,
                        edit_token_hash = $6, edit_until = CASE WHEN $7 THEN $8 ELSE edit_until END
                 WHERE id = $1",
                id,
                reason.as_str(),
                note,
                now,
                staff_id,
                token.as_deref().map(tokens::hash),
                reopen,
                now + Duration::days(REOPEN_DAYS)
            )
            .execute(&mut *conn)
            .await?;
            photos = withdraw_photos(conn, id).await?;
            if cur.has_author_email {
                outbox::enqueue(
                    conn,
                    &ReviewEvent::Rejected {
                        review_id: id,
                        edit_token: token,
                    }
                    .into(),
                )
                .await?;
                emailed = true;
            }
            ("rejected", false)
        }
        Action::Spam => {
            if cur.status == "spam" {
                return Err(conflict("review_already_spam", "already marked as spam"));
            }
            sqlx::query!(
                "UPDATE reviews SET status = 'spam', is_featured = false, moderated_at = $2, moderated_by = $3,
                        edit_token_hash = NULL
                 WHERE id = $1",
                id,
                now,
                staff_id
            )
            .execute(&mut *conn)
            .await?;
            photos = withdraw_photos(conn, id).await?;
            ("spam", false)
        }
        Action::Feature(on) => {
            if *on && (cur.status != "approved" || cur.body.as_deref().is_none_or(str::is_empty)) {
                return Err(conflict(
                    "review_not_featurable",
                    "only a published review with a text can be featured",
                ));
            }
            sqlx::query!("UPDATE reviews SET is_featured = $2 WHERE id = $1", id, on)
                .execute(&mut *conn)
                .await?;
            (cur.status.as_str(), *on)
        }
    };
    let status = status.to_string();
    audit::record(
        conn,
        actor,
        action.audit_name(),
        "review",
        &id.to_string(),
        json!({
            "before": { "status": cur.status, "is_featured": cur.is_featured, "published_at": cur.published_at },
            "after": { "status": status, "is_featured": featured },
            "reason": match action { Action::Reject { reason, .. } | Action::Unpublish { reason, .. } => Some(reason.as_str()), _ => None },
            "note": match action { Action::Reject { note, .. } | Action::Unpublish { note, .. } => note.clone(), _ => None },
            "emailed": emailed,
        }),
    )
    .await?;
    if cur.status == "approved" || status == "approved" {
        summary::rebuild(conn, None).await?;
        if cur.product_id.is_some() {
            summary::rebuild(conn, cur.product_id).await?;
        }
        outbox::enqueue(
            conn,
            &ReviewEvent::Updated {
                review_ids: vec![id],
            }
            .into(),
        )
        .await?;
    }
    if !photos.is_empty() {
        outbox::enqueue(conn, &ReviewEvent::Photos { media_ids: photos }.into()).await?;
    }
    Ok(Outcome {
        id,
        status,
        is_featured: featured,
        emailed,
    })
}

// ---- Reply ---------------------------------------------------------------------------------------

/// Sets (or edits) the public reply. The author is emailed once, at the first reply, when
/// `reviews.reply_email_enabled` is on.
#[allow(clippy::too_many_arguments)]
pub async fn reply(
    conn: &mut PgConnection,
    actor: &Actor,
    staff_id: Uuid,
    id: Uuid,
    body: &str,
    locale: Option<&str>,
    settings: &ReviewSettings,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let body = body.trim().replace("\r\n", "\n");
    let mut errors = BTreeMap::new();
    if body.is_empty() {
        errors.insert("body".to_string(), "required");
    } else if body.chars().count() > REPLY_MAX {
        errors.insert("body".to_string(), "too_long");
    }
    if !errors.is_empty() {
        return Err(form::invalid_fields(errors));
    }
    let r = sqlx::query!(
        r#"SELECT r.status, r.locale, r.reply_body, r.reply_notified_at,
                  (rr.email IS NOT NULL OR c.email IS NOT NULL) AS "has_author_email!"
           FROM reviews r
           LEFT JOIN review_requests rr ON rr.id = r.request_id
           LEFT JOIN customers c ON c.id = r.customer_id
           WHERE r.id = $1 FOR UPDATE OF r"#,
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    if r.status != "approved" {
        return Err(conflict(
            "review_not_published",
            "only a published review can get a public reply",
        ));
    }
    // The review's language by default; another active language when chosen.
    let reply_locale = match locale.map(str::trim).filter(|l| !l.is_empty()) {
        Some(l) => {
            let known: bool = sqlx::query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM locales WHERE code = $1) AS "e!""#,
                l
            )
            .fetch_one(&mut *conn)
            .await?;
            if !known {
                let mut e = BTreeMap::new();
                e.insert("reply_locale".to_string(), "invalid");
                return Err(form::invalid_fields(e));
            }
            l.to_string()
        }
        None => r.locale.clone(),
    };
    let first = r.reply_body.is_none();
    let notify =
        r.reply_notified_at.is_none() && settings.reply_email_enabled && r.has_author_email;
    sqlx::query!(
        "UPDATE reviews SET reply_body = $2, reply_locale = $3, reply_updated_at = $4,
                replied_at = COALESCE(replied_at, $4), replied_by = COALESCE(replied_by, $5),
                reply_notified_at = CASE WHEN $6 THEN $4 ELSE reply_notified_at END
         WHERE id = $1",
        id,
        body,
        reply_locale,
        now,
        staff_id,
        notify
    )
    .execute(&mut *conn)
    .await?;
    audit::record(
        conn,
        actor,
        if first {
            "review.reply_created"
        } else {
            "review.reply_updated"
        },
        "review",
        &id.to_string(),
        json!({ "before": r.reply_body, "after": body, "locale": reply_locale, "emailed": notify }),
    )
    .await?;
    if notify {
        outbox::enqueue(conn, &ReviewEvent::Replied { review_id: id }.into()).await?;
    }
    outbox::enqueue(
        conn,
        &ReviewEvent::Updated {
            review_ids: vec![id],
        }
        .into(),
    )
    .await?;
    Ok(notify)
}

pub async fn delete_reply(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> AppResult<()> {
    let before: Option<String> = sqlx::query_scalar!(
        "SELECT reply_body FROM reviews WHERE id = $1 FOR UPDATE",
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    if before.is_none() {
        return Err(AppError::NotFound);
    }
    // The "already emailed" mark stays: a new reply later sends no second email.
    sqlx::query!(
        "UPDATE reviews SET reply_body = NULL, reply_locale = NULL, replied_at = NULL, replied_by = NULL,
                reply_updated_at = NULL
         WHERE id = $1",
        id
    )
    .execute(&mut *conn)
    .await?;
    audit::record(
        conn,
        actor,
        "review.reply_deleted",
        "review",
        &id.to_string(),
        json!({ "before": before }),
    )
    .await?;
    outbox::enqueue(
        conn,
        &ReviewEvent::Updated {
            review_ids: vec![id],
        }
        .into(),
    )
    .await?;
    Ok(())
}

// ---- Photos --------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct PhotoPatch {
    /// approved | rejected
    pub status: Option<String>,
    /// Alt text in the review's language (generated "Photo de …" when empty).
    pub alt: Option<String>,
    /// "Autoriser la réutilisation": offered in the media pickers of other editors.
    pub reusable: Option<bool>,
    /// The guest agreed to a use beyond their review (required to allow reuse).
    #[serde(default)]
    pub guest_agreed: bool,
}

pub async fn photo(
    conn: &mut PgConnection,
    actor: &Actor,
    review_id: Uuid,
    media_id: Uuid,
    p: &PhotoPatch,
) -> AppResult<Value> {
    let r = sqlx::query!(
        r#"SELECT rm.status, r.status AS review_status, r.locale, r.product_id, m.origin, m.deleted_at
           FROM review_media rm JOIN reviews r ON r.id = rm.review_id JOIN media_assets m ON m.id = rm.media_id
           WHERE rm.review_id = $1 AND rm.media_id = $2 FOR UPDATE OF rm"#,
        review_id,
        media_id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let mut errors = BTreeMap::new();
    let status = match p.status.as_deref() {
        None => None,
        Some(s @ ("approved" | "rejected")) => Some(s),
        Some(_) => {
            errors.insert("status".to_string(), "invalid");
            None
        }
    };
    if status == Some("approved") && (r.status == "rejected" || r.deleted_at.is_some()) {
        // A hidden photo is in the trash: it is never published again.
        errors.insert("status".to_string(), "photo_removed");
    }
    if p.alt
        .as_deref()
        .is_some_and(|a| a.trim().chars().count() > 250)
    {
        errors.insert("alt".to_string(), "too_long");
    }
    let final_status = status.unwrap_or(&r.status);
    if p.reusable == Some(true) {
        if !p.guest_agreed {
            errors.insert("guest_agreed".to_string(), "required");
        }
        if final_status != "approved" || r.review_status != "approved" {
            errors.insert("reusable".to_string(), "not_published");
        }
    }
    if !errors.is_empty() {
        return Err(form::invalid_fields(errors));
    }
    let mut changes = serde_json::Map::new();
    if let Some(s) = status.filter(|s| *s != r.status) {
        sqlx::query!(
            "UPDATE review_media SET status = $3 WHERE review_id = $1 AND media_id = $2",
            review_id,
            media_id,
            s
        )
        .execute(&mut *conn)
        .await?;
        if s == "rejected" {
            form::trash_media(conn, &[media_id]).await?;
            sqlx::query!(
                "UPDATE media_assets SET origin = 'review' WHERE id = $1",
                media_id
            )
            .execute(&mut *conn)
            .await?;
        } else if let Some(folder) = approved_folder(conn).await?
            && r.review_status == "approved"
        {
            sqlx::query!(
                "UPDATE media_assets SET folder_id = $2 WHERE id = $1",
                media_id,
                folder
            )
            .execute(&mut *conn)
            .await?;
        }
        changes.insert("status".into(), json!({ "before": r.status, "after": s }));
    }
    if let Some(alt) = &p.alt {
        let alt = alt.trim();
        sqlx::query!(
            "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text) VALUES ($1, $2, $3)
             ON CONFLICT (media_asset_id, locale) DO UPDATE SET alt_text = EXCLUDED.alt_text, updated_at = now()",
            media_id,
            r.locale,
            alt
        )
        .execute(&mut *conn)
        .await?;
        changes.insert("alt".into(), json!(alt));
    }
    if let Some(reusable) = p.reusable
        && status != Some("rejected")
    {
        let origin = if reusable { "library" } else { "review" };
        if origin != r.origin {
            sqlx::query!(
                "UPDATE media_assets SET origin = $2 WHERE id = $1",
                media_id,
                origin
            )
            .execute(&mut *conn)
            .await?;
            changes.insert(
                "reusable".into(),
                json!({ "after": reusable, "guest_agreed": p.guest_agreed }),
            );
        }
    }
    if changes.is_empty() {
        return Ok(json!({ "changed": false }));
    }
    audit::record(
        conn,
        actor,
        "review.photo_moderated",
        "review",
        &review_id.to_string(),
        json!({ "media_id": media_id, "changes": changes }),
    )
    .await?;
    if changes.contains_key("status") && r.review_status == "approved" {
        summary::rebuild(conn, None).await?;
        if r.product_id.is_some() {
            summary::rebuild(conn, r.product_id).await?;
        }
    }
    outbox::enqueue(
        conn,
        &ReviewEvent::Photos {
            media_ids: vec![media_id],
        }
        .into(),
    )
    .await?;
    outbox::enqueue(
        conn,
        &ReviewEvent::Updated {
            review_ids: vec![review_id],
        }
        .into(),
    )
    .await?;
    Ok(json!({ "changed": true }))
}

// ---- Manual review ("Ajouter un avis") -----------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct ManualReview {
    /// None: the camp.
    pub product_id: Option<Uuid>,
    pub display_name: Option<String>,
    pub country: Option<String>,
    pub locale: Option<String>,
    pub rating: Option<i16>,
    #[serde(default)]
    pub sub_ratings: Value,
    pub title: Option<String>,
    pub body: Option<String>,
    pub traveller_type: Option<String>,
    pub experience_date: Option<NaiveDate>,
    /// An existing booking (staff with `bookings.read`): the review is then "Vérifié".
    pub booking_reference: Option<String>,
    /// "Le client a accepté la publication".
    #[serde(default)]
    pub consent: bool,
}

/// Creates a review written in the guest book or given at the reception (`source = 'manual'`,
/// `pending`: it goes through moderation like any other).
pub async fn create_manual(
    conn: &mut PgConnection,
    actor: &Actor,
    can_read_bookings: bool,
    m: &ManualReview,
    settings: &ReviewSettings,
    now: DateTime<Utc>,
) -> AppResult<Uuid> {
    let mut e: BTreeMap<String, &'static str> = BTreeMap::new();
    let name = m.display_name.as_deref().map(str::trim).unwrap_or("");
    if name.is_empty() {
        e.insert("display_name".into(), "required");
    } else if name.chars().count() > DISPLAY_NAME_MAX {
        e.insert("display_name".into(), "too_long");
    }
    match m.rating {
        Some(1..=5) => {}
        Some(_) => {
            e.insert("rating".into(), "invalid");
        }
        None => {
            e.insert("rating".into(), "required");
        }
    }
    let body = m.body.as_deref().map(str::trim).unwrap_or("");
    if body.is_empty() {
        e.insert("body".into(), "required");
    } else if body.chars().count() > BODY_MAX {
        e.insert("body".into(), "too_long");
    }
    let title = m.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if title.is_some_and(|t| t.chars().count() > TITLE_MAX) {
        e.insert("title".into(), "too_long");
    }
    let country = m
        .country
        .as_deref()
        .map(|c| c.trim().to_uppercase())
        .filter(|c| !c.is_empty());
    if country
        .as_deref()
        .is_some_and(|c| c.len() != 2 || !c.chars().all(|ch| ch.is_ascii_uppercase()))
    {
        e.insert("country".into(), "invalid");
    }
    let traveller = match m.traveller_type.as_deref().filter(|t| !t.is_empty()) {
        None => None,
        Some(t) => match TravellerType::ALL.iter().find(|x| x.as_str() == t) {
            Some(x) => Some(x.as_str()),
            None => {
                e.insert("traveller_type".into(), "invalid");
                None
            }
        },
    };
    if !m.consent {
        e.insert("consent".into(), "required");
    }
    let locale = m.locale.as_deref().unwrap_or("fr");
    let known: bool = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM locales WHERE code = $1) AS "e!""#,
        locale
    )
    .fetch_one(&mut *conn)
    .await?;
    if !known {
        e.insert("locale".into(), "invalid");
    }
    let scope = match m.product_id {
        None => Some(CriterionScope::Camp),
        Some(pid) => {
            let kind: Option<String> = sqlx::query_scalar!(
                "SELECT kind FROM products WHERE id = $1 AND deleted_at IS NULL",
                pid
            )
            .fetch_optional(&mut *conn)
            .await?;
            match kind {
                Some(k) => CriterionScope::of_product_kind(&k),
                None => {
                    e.insert("product_id".into(), "invalid");
                    None
                }
            }
        }
    };
    let subs = if m.sub_ratings.is_null() {
        json!({})
    } else {
        m.sub_ratings.clone()
    };
    match (scope, subs.as_object()) {
        (Some(scope), Some(map)) => {
            if let Err(bad) = super::settings::validate_sub_ratings(settings, scope, map) {
                e.insert(format!("sub_ratings.{bad}"), "invalid");
            }
        }
        (_, None) => {
            e.insert("sub_ratings".into(), "invalid");
        }
        _ => {}
    }
    let booking = match m
        .booking_reference
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        None => None,
        Some(_) if !can_read_bookings => {
            e.insert("booking_reference".into(), "forbidden");
            None
        }
        Some(reference) => {
            let b = sqlx::query!(
                "SELECT id, customer_id FROM bookings WHERE upper(reference) = upper($1)",
                reference
            )
            .fetch_optional(&mut *conn)
            .await?;
            if b.is_none() {
                e.insert("booking_reference".into(), "not_found");
            }
            b.map(|b| (b.id, b.customer_id))
        }
    };
    if !e.is_empty() {
        return Err(form::invalid_fields(e));
    }
    let id: Uuid = sqlx::query_scalar!(
        "INSERT INTO reviews (subject_type, product_id, booking_id, customer_id, author_name, display_name,
                              author_country, locale, rating, sub_ratings, title, body, experience_date,
                              traveller_type, source, status, consent_publish_at, staff_notified_at, created_at)
         VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'manual', 'pending', $14, $14, $14)
         RETURNING id",
        if m.product_id.is_some() {
            "product"
        } else {
            "camp"
        },
        m.product_id,
        booking.map(|b| b.0),
        booking.map(|b| b.1),
        name,
        country,
        locale,
        m.rating,
        subs,
        title,
        body,
        m.experience_date,
        traveller,
        now
    )
    .fetch_one(&mut *conn)
    .await?;
    audit::record(
        conn,
        actor,
        "review.created",
        "review",
        &id.to_string(),
        json!({ "source": "manual", "rating": m.rating, "product_id": m.product_id, "booking_id": booking.map(|b| b.0), "consent": true }),
    )
    .await?;
    Ok(id)
}

// ---- Hard delete ("Supprimer définitivement") ----------------------------------------------------

/// Deletes a review for good (the author asked for it). Its photos go to the media trash and
/// are made private; the summaries are rebuilt.
pub async fn delete(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> AppResult<()> {
    let r = sqlx::query!(
        "SELECT status, product_id, rating, display_name, source FROM reviews WHERE id = $1 FOR UPDATE",
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let photos = withdraw_photos(conn, id).await?;
    sqlx::query!("DELETE FROM review_media WHERE review_id = $1", id)
        .execute(&mut *conn)
        .await?;
    sqlx::query!("DELETE FROM reviews WHERE id = $1", id)
        .execute(&mut *conn)
        .await?;
    audit::record(
        conn,
        actor,
        "review.deleted",
        "review",
        &id.to_string(),
        json!({ "status": r.status, "rating": r.rating, "display_name": r.display_name, "source": r.source, "photos": photos.len() }),
    )
    .await?;
    if r.status == "approved" {
        summary::rebuild(conn, None).await?;
        if r.product_id.is_some() {
            summary::rebuild(conn, r.product_id).await?;
        }
    }
    outbox::enqueue(
        conn,
        &ReviewEvent::Updated {
            review_ids: vec![id],
        }
        .into(),
    )
    .await?;
    if !photos.is_empty() {
        outbox::enqueue(conn, &ReviewEvent::Photos { media_ids: photos }.into()).await?;
    }
    Ok(())
}

// ---- Reports -------------------------------------------------------------------------------------

/// What a report's reason becomes when staff act on it (unpublish).
pub fn reason_for_report(report_reason: &str) -> RejectionReason {
    match report_reason {
        "fake" => RejectionReason::NotGenuine,
        "offensive" => RejectionReason::Insult,
        "personal_data" => RejectionReason::PersonalData,
        _ => RejectionReason::Other,
    }
}

/// Dismisses a report, or acts on it: the review is unpublished with `reason` (default: from
/// the report's reason) and every open report of the review is closed.
#[allow(clippy::too_many_arguments)]
pub async fn handle_report(
    conn: &mut PgConnection,
    actor: &Actor,
    staff_id: Uuid,
    report_id: Uuid,
    act: bool,
    reason: Option<RejectionReason>,
    note: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<Value> {
    let note = clean_note(note)?;
    let r = sqlx::query!(
        "SELECT review_id, reason, status FROM review_reports WHERE id = $1 FOR UPDATE",
        report_id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    if r.status != "open" {
        return Err(conflict("report_already_handled", "this report is closed"));
    }
    let mut outcome = None;
    if act {
        let status: String =
            sqlx::query_scalar!("SELECT status FROM reviews WHERE id = $1", r.review_id)
                .fetch_one(&mut *conn)
                .await?;
        if status == "approved" {
            let reason = reason.unwrap_or_else(|| reason_for_report(&r.reason));
            outcome = Some(
                apply(
                    conn,
                    actor,
                    Some(staff_id),
                    r.review_id,
                    &Action::Unpublish {
                        reason,
                        note: note.clone(),
                    },
                    now,
                )
                .await?,
            );
        }
    }
    let status = if act { "actioned" } else { "dismissed" };
    // Acting closes every open report of the review; dismissing closes this one.
    sqlx::query!(
        "UPDATE review_reports SET status = $2, handled_by = $3, handled_at = $4, handling_note = $5
         WHERE status = 'open' AND (id = $1 OR ($6 AND review_id = $7))",
        report_id,
        status,
        staff_id,
        now,
        note,
        act,
        r.review_id
    )
    .execute(&mut *conn)
    .await?;
    audit::record(
        conn,
        actor,
        if act {
            "review_report.actioned"
        } else {
            "review_report.dismissed"
        },
        "review",
        &r.review_id.to_string(),
        json!({ "report_id": report_id, "note": note }),
    )
    .await?;
    Ok(json!({ "status": status, "review": outcome }))
}
