//! Emails after moderation and staff alerts, and the visibility of guest photos.
//!
//! | event                | what                                                              |
//! |----------------------|-------------------------------------------------------------------|
//! | review.published     | `review_published` to the author (with the Google card, for every rating) |
//! | review.rejected      | `review_rejected`: the reason in the author's language, the note, the edit link |
//! | review.replied       | `review_reply` to the author                                      |
//! | review.submitted     | `review_new_staff` at once when a rating is 1 or 2                |
//! | review.staff_digest  | `review_new_staff` for the reviews of the past hour               |
//! | review.photos        | photos public only while the photo and its review are approved    |
//!
//! Each email is sent once per event and recipient (`email_log`). The author emails answer the
//! author's own action (and the reason of a rejection is due by law): they are sent even if the
//! address unsubscribed from review requests, but never to an erased customer.

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    emails::policy_url,
    events::{ReviewEvent, ReviewPayload, types},
    links,
    settings::ReviewSettings,
    suppressions, texts, views,
};
use crate::{
    db::{
        operations::OutboxEvent,
        reviews::{RejectionReason, SuppressionReason},
    },
    infra::storage::Buckets,
    modules::media::ops::{self, VisibilityChange},
    services::{
        email::{EmailJob, Mailer, Source, templates},
        outbox,
    },
    worker::{HandlerError, OutboxHandler},
};

fn retry<E: Into<anyhow::Error>>(e: E) -> HandlerError {
    HandlerError::Retry(e.into())
}

fn payload(event: &OutboxEvent) -> Result<ReviewPayload, HandlerError> {
    serde_json::from_value(event.payload.clone()).map_err(|e| HandlerError::Permanent(e.into()))
}

async fn deliver(mailer: &Mailer, event_id: i64, job: EmailJob) -> Result<(), HandlerError> {
    match mailer.deliver(Some(event_id), &job).await {
        Ok(_) => Ok(()),
        Err(e) if e.is_transient() => Err(HandlerError::Retry(e.into())),
        Err(e) => Err(HandlerError::Permanent(e.into())),
    }
}

// ---- Author emails -------------------------------------------------------------------------------

pub async fn author_email(
    pool: &PgPool,
    mailer: &Mailer,
    event: &OutboxEvent,
) -> Result<(), HandlerError> {
    let p = payload(event)?;
    let Some(id) = p.review_id else {
        return Ok(());
    };
    let r = sqlx::query!(
        r#"SELECT r.locale, r.status, r.rejection_reason, r.rejection_note, r.reply_body, r.display_name,
                  COALESCE(rr.email::text, c.email::text) AS "email?", c.first_name AS "first_name?"
           FROM reviews r
           LEFT JOIN review_requests rr ON rr.id = r.request_id
           LEFT JOIN customers c ON c.id = r.customer_id
           WHERE r.id = $1"#,
        id
    )
    .fetch_optional(pool)
    .await
    .map_err(retry)?;
    // Deleted since, or nobody to write to (manual review without an address).
    let Some(r) = r else { return Ok(()) };
    let Some(email) = r.email else { return Ok(()) };
    let mut conn = pool.acquire().await.map_err(retry)?;
    if suppressions::find(&mut conn, &email).await.map_err(retry)?
        == Some(SuppressionReason::Erasure)
    {
        return Ok(());
    }
    drop(conn);
    let (template, wanted_status) = match event.event_type.as_str() {
        types::PUBLISHED => ("review_published", "approved"),
        types::REJECTED => ("review_rejected", "rejected"),
        types::REPLIED => ("review_reply", "approved"),
        _ => return Ok(()),
    };
    // Changed since the decision (published again, unpublished...): that email is stale.
    if r.status != wanted_status {
        return Ok(());
    }
    let active = templates::active_locales(pool).await.map_err(retry)?;
    let locale = templates::resolve_locale(&[Some(r.locale.clone())], &active);
    let default_locale = templates::resolve_locale(&[], &active);
    let site = mailer.settings().public_site_url.clone();
    let policy = policy_url(pool, &site, &locale, &default_locale)
        .await
        .map_err(retry)?;
    let url = format!(
        "{}#review-{id}",
        links::reviews_page(&site, &locale, &default_locale)
    );
    let first_name = r
        .first_name
        .filter(|f| !f.trim().is_empty())
        .or_else(|| r.display_name.split_whitespace().next().map(str::to_string))
        .unwrap_or_default();
    let review = match template {
        "review_published" => {
            let settings = ReviewSettings::load(pool).await.map_err(retry)?;
            let mut v = json!({ "url": url, "policy_url": policy });
            let google = views::google_card(settings.google.share_url().as_deref(), &locale);
            if let (Some(o), Some(g)) = (v.as_object_mut(), google.as_object()) {
                o.extend(g.clone());
            }
            v
        }
        "review_rejected" => {
            let reason = r
                .rejection_reason
                .as_deref()
                .and_then(|x| RejectionReason::ALL.iter().find(|k| k.as_str() == x))
                .copied()
                .unwrap_or(RejectionReason::Other);
            let edit_url = p
                .secret
                .map(|s| links::form(&site, &locale, &default_locale, &s.token));
            json!({
                "reason_label": texts::reason_label(reason, &locale),
                "note": r.rejection_note,
                "edit_url": edit_url,
                "policy_url": policy,
            })
        }
        _ => {
            let Some(reply) = r.reply_body else {
                return Ok(());
            };
            json!({ "url": url, "reply": reply })
        }
    };
    let job = EmailJob {
        template: template.into(),
        to_email: email,
        to_name: Some(first_name.clone()).filter(|n| !n.is_empty()),
        locales: vec![Some(locale)],
        booking_id: None,
        source: Source::Review {
            vars: json!({ "guest": { "first_name": first_name }, "review": review }),
            unsubscribe_url: None,
        },
    };
    deliver(mailer, event.id, job).await
}

// ---- Staff alerts --------------------------------------------------------------------------------

/// Staff told about new reviews: active users with `reviews.moderate` whose "Nouveaux avis"
/// preference is on (default on for super admins and managers, off for the others).
pub async fn staff_recipients(pool: &PgPool) -> sqlx::Result<Vec<(String, String)>> {
    let rows = sqlx::query!(
        r#"SELECT u.email::text AS "email!", u.full_name
           FROM users u
           WHERE u.status = 'active' AND u.is_staff AND u.deleted_at IS NULL
             AND EXISTS (SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role_id = ur.role_id
                         WHERE ur.user_id = u.id AND rp.permission_code = 'reviews.moderate')
             AND COALESCE(
                   (SELECT np.enabled FROM notification_preferences np
                     WHERE np.user_id = u.id AND np.category = 'review_alerts' AND np.channel = 'email'),
                   EXISTS (SELECT 1 FROM user_roles ur JOIN roles ro ON ro.id = ur.role_id
                           WHERE ur.user_id = u.id AND ro.code IN ('super_admin', 'manager')))
           ORDER BY u.email"#
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| (r.email, r.full_name)).collect())
}

/// Whether the signed-in staff member gets the alerts (their own setting, else the default).
pub async fn staff_alerts_on(pool: &PgPool, user_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT COALESCE(
                 (SELECT np.enabled FROM notification_preferences np
                   WHERE np.user_id = $1 AND np.category = 'review_alerts' AND np.channel = 'email'),
                 EXISTS (SELECT 1 FROM user_roles ur JOIN roles ro ON ro.id = ur.role_id
                         WHERE ur.user_id = $1 AND ro.code IN ('super_admin', 'manager'))) AS "on!""#,
        user_id
    )
    .fetch_one(pool)
    .await
}

pub async fn set_staff_alerts(pool: &PgPool, user_id: Uuid, on: bool) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO notification_preferences (user_id, category, channel, enabled)
         VALUES ($1, 'review_alerts', 'email', $2)
         ON CONFLICT (user_id, category, channel) DO UPDATE SET enabled = EXCLUDED.enabled",
        user_id,
        on
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn send_staff(
    pool: &PgPool,
    mailer: &Mailer,
    event_id: i64,
    ids: &[Uuid],
) -> Result<(), HandlerError> {
    if ids.is_empty() {
        return Ok(());
    }
    let items = sqlx::query!(
        r#"SELECT r.rating, r.display_name, r.body, pt.name AS "product?"
           FROM reviews r
           LEFT JOIN products p ON p.id = r.product_id
           LEFT JOIN product_translations pt ON pt.product_id = p.id AND pt.locale = 'fr'
           WHERE r.id = ANY($1) ORDER BY r.rating, r.created_at"#,
        ids
    )
    .fetch_all(pool)
    .await
    .map_err(retry)?;
    if items.is_empty() {
        return Ok(());
    }
    let items: Vec<Value> = items
        .into_iter()
        .map(|i| {
            let body = i.body.unwrap_or_default();
            let mut excerpt: String = body.chars().take(140).collect();
            if body.chars().count() > 140 {
                excerpt.push('…');
            }
            json!({
                "rating": i.rating,
                "subject": i.product.unwrap_or_else(|| "Camp".into()),
                "display_name": i.display_name,
                "excerpt": excerpt,
            })
        })
        .collect();
    let admin_url = format!(
        "{}/admin/reviews",
        mailer.settings().public_site_url.trim_end_matches('/')
    );
    for (email, name) in staff_recipients(pool).await.map_err(retry)? {
        let job = EmailJob {
            template: "review_new_staff".into(),
            to_email: email,
            to_name: Some(name),
            // The back office is in French.
            locales: vec![Some("fr".into())],
            booking_id: None,
            source: Source::Review {
                vars: json!({
                    "reviews": { "count": items.len(), "items": items },
                    "admin_url": admin_url,
                }),
                unsubscribe_url: None,
            },
        };
        deliver(mailer, event_id, job).await?;
    }
    Ok(())
}

/// `review.submitted`: at once for a rating of 1 or 2 (attention, not a different treatment of
/// the review), else the hourly digest takes it.
pub async fn submitted(
    pool: &PgPool,
    mailer: &Mailer,
    event: &OutboxEvent,
) -> Result<(), HandlerError> {
    let p = payload(event)?;
    if p.min_rating.is_none_or(|r| r > 2) {
        return Ok(());
    }
    // Sent first, marked after: a retry resends nothing (email log per event and recipient).
    let ids: Vec<Uuid> = sqlx::query_scalar!(
        "SELECT id FROM reviews WHERE id = ANY($1) AND status = 'pending'",
        &p.review_ids
    )
    .fetch_all(pool)
    .await
    .map_err(retry)?;
    send_staff(pool, mailer, event.id, &ids).await?;
    sqlx::query!(
        "UPDATE reviews SET staff_notified_at = now() WHERE id = ANY($1) AND staff_notified_at IS NULL",
        &ids
    )
    .execute(pool)
    .await
    .map_err(retry)?;
    Ok(())
}

pub async fn digest(
    pool: &PgPool,
    mailer: &Mailer,
    event: &OutboxEvent,
) -> Result<(), HandlerError> {
    let p = payload(event)?;
    send_staff(pool, mailer, event.id, &p.review_ids).await
}

/// Hourly: the reviews submitted since the last digest and not announced yet, in one event.
pub async fn queue_digest(pool: &PgPool) -> sqlx::Result<usize> {
    let mut tx = pool.begin().await?;
    let ids: Vec<Uuid> = sqlx::query_scalar!(
        "UPDATE reviews SET staff_notified_at = now()
         WHERE id IN (SELECT id FROM reviews WHERE status = 'pending' AND staff_notified_at IS NULL
                      ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED)
         RETURNING id"
    )
    .fetch_all(&mut *tx)
    .await?;
    if !ids.is_empty() {
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::StaffDigest {
                review_ids: ids.clone(),
            }
            .into(),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ids.len())
}

// ---- Guest photos: public only while approved ----------------------------------------------------

pub struct ReviewPhotoHandler {
    pool: PgPool,
    buckets: Option<Buckets>,
}

impl ReviewPhotoHandler {
    pub fn new(pool: PgPool, buckets: Option<Buckets>) -> Self {
        Self { pool, buckets }
    }
}

/// Whether a guest photo may be public right now.
pub async fn may_be_public(pool: &PgPool, media_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM review_media rm
               JOIN reviews r ON r.id = rm.review_id
               JOIN media_assets m ON m.id = rm.media_id
               WHERE rm.media_id = $1 AND rm.status = 'approved' AND r.status = 'approved'
                 AND m.deleted_at IS NULL) AS "ok!""#,
        media_id
    )
    .fetch_one(pool)
    .await
}

/// Brings every listed photo in line with its moderation. A photo is made public only after the
/// state is read again here: a review rejected or deleted in between keeps its photos private.
pub async fn sync_photos(
    pool: &PgPool,
    buckets: &Buckets,
    media_ids: &[Uuid],
) -> anyhow::Result<SyncReport> {
    let mut report = SyncReport::default();
    for id in media_ids {
        let public = may_be_public(pool, *id).await?;
        match ops::set_visibility(pool, buckets, *id, public).await? {
            VisibilityChange::Changed if public => report.published.push(*id),
            VisibilityChange::Changed => report.withdrawn.push(*id),
            VisibilityChange::NotReady if public => report.waiting.push(*id),
            _ => {}
        }
    }
    if !report.published.is_empty() || !report.withdrawn.is_empty() {
        let changed: Vec<Uuid> = report
            .published
            .iter()
            .chain(&report.withdrawn)
            .copied()
            .collect();
        let reviews: Vec<Uuid> = sqlx::query_scalar!(
            "SELECT DISTINCT review_id FROM review_media WHERE media_id = ANY($1)",
            &changed
        )
        .fetch_all(pool)
        .await?;
        let mut tx = pool.begin().await?;
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::Updated {
                review_ids: reviews,
            }
            .into(),
        )
        .await?;
        tx.commit().await?;
    }
    Ok(report)
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub published: Vec<Uuid>,
    pub withdrawn: Vec<Uuid>,
    /// Approved but still being processed: tried again later.
    pub waiting: Vec<Uuid>,
}

#[async_trait]
impl OutboxHandler for ReviewPhotoHandler {
    fn name(&self) -> &'static str {
        "review_photos"
    }

    fn event_types(&self) -> &'static [&'static str] {
        &[types::PHOTOS]
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        let p = payload(event)?;
        let Some(buckets) = &self.buckets else {
            // No storage configured (some tests and tools): nothing to move.
            return Ok(());
        };
        let report = sync_photos(&self.pool, buckets, &p.media_ids)
            .await
            .map_err(HandlerError::Retry)?;
        if !report.waiting.is_empty() {
            return Err(HandlerError::Retry(anyhow::anyhow!(
                "{} approved photo(s) still processing",
                report.waiting.len()
            )));
        }
        Ok(())
    }
}
