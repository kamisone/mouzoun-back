//! Reviews and privacy (brief §10).
//!
//! - **Erasure** of a customer: their reviews are anonymised, not deleted (the author consented
//!   to publication): the public name becomes "Voyageur" in the review's language, the full name,
//!   the customer link and the IP hash go, the photos are withdrawn (private, trashed), open
//!   requests are cancelled and every address we used for them goes on the suppression list with
//!   reason `erasure` (which staff can never lift). Deleting the text too is a separate admin
//!   action ("Supprimer définitivement").
//! - **Retention**, daily: IP hashes and request / reporter emails are purged after
//!   `privacy.data_retention.reviews_technical_days` (365); published reviews older than
//!   `reviews.retention_years` (5) are archived (taken offline, photos withdrawn).

use chrono::{DateTime, Duration, Months, Utc};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{events::ReviewEvent, moderation, settings::ReviewSettings, summary, texts};
use crate::services::{
    audit::{self, Actor},
    outbox,
};

/// Rebuilds the camp summary and every product summary touched by these reviews.
async fn rebuild(conn: &mut PgConnection, products: &[Option<Uuid>]) -> sqlx::Result<()> {
    summary::rebuild(conn, None).await?;
    let mut done: Vec<Uuid> = vec![];
    for p in products.iter().flatten() {
        if !done.contains(p) {
            summary::rebuild(conn, Some(*p)).await?;
            done.push(*p);
        }
    }
    Ok(())
}

/// Anonymises the reviews of erased customers. `emails`: the addresses known before erasure
/// (account, customer records); request addresses are added here. Returns the reviews touched.
pub async fn anonymize_customers(
    conn: &mut PgConnection,
    customer_ids: &[Uuid],
    emails: &[String],
) -> sqlx::Result<usize> {
    if customer_ids.is_empty() && emails.is_empty() {
        return Ok(0);
    }
    let rows = sqlx::query!(
        r#"SELECT r.id, r.locale, r.product_id, r.status FROM reviews r
           LEFT JOIN review_requests rq ON rq.id = r.request_id
           WHERE r.customer_id = ANY($1) OR rq.customer_id = ANY($1)
           FOR UPDATE OF r"#,
        customer_ids
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut photos = vec![];
    for r in &rows {
        sqlx::query!(
            "UPDATE reviews SET display_name = $2, author_name = '', customer_id = NULL, ip_hash = NULL,
                    edit_token_hash = NULL, edit_until = NULL
             WHERE id = $1",
            r.id,
            texts::anonymous_name(&r.locale)
        )
        .execute(&mut *conn)
        .await?;
        photos.extend(moderation::withdraw_photos(conn, r.id).await?);
    }
    let mut addresses: Vec<String> = sqlx::query_scalar!(
        r#"SELECT DISTINCT email::text AS "email!" FROM review_requests WHERE customer_id = ANY($1)"#,
        customer_ids
    )
    .fetch_all(&mut *conn)
    .await?;
    addresses.extend(emails.iter().filter(|e| !e.trim().is_empty()).cloned());
    addresses.sort();
    addresses.dedup();
    for email in &addresses {
        // An earlier unsubscribe becomes an erasure: never lifted by staff.
        sqlx::query!(
            "INSERT INTO review_email_suppressions (email, reason) VALUES ($1::text::citext, 'erasure')
             ON CONFLICT (email) DO UPDATE SET reason = 'erasure'",
            email
        )
        .execute(&mut *conn)
        .await?;
    }
    super::requests::cancel_for_customers(conn, customer_ids).await?;
    // The requests keep no address of an erased person either.
    sqlx::query!(
        "UPDATE review_requests SET email = ('erased-' || id || '@deleted.invalid')::citext,
                reminder_token_hash = NULL
         WHERE customer_id = ANY($1)",
        customer_ids
    )
    .execute(&mut *conn)
    .await?;
    if rows.iter().any(|r| r.status == "approved") {
        let products: Vec<Option<Uuid>> = rows.iter().map(|r| r.product_id).collect();
        rebuild(conn, &products).await?;
    }
    if !rows.is_empty() {
        let review_ids = rows.iter().map(|r| r.id).collect();
        outbox::enqueue(conn, &ReviewEvent::Updated { review_ids }.into()).await?;
    }
    if !photos.is_empty() {
        outbox::enqueue(conn, &ReviewEvent::Photos { media_ids: photos }.into()).await?;
    }
    Ok(rows.len())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub ip_hashes: u64,
    pub emails: u64,
    pub archived: usize,
}

/// Daily: purges technical data past its retention and archives reviews past theirs.
pub async fn retention(pool: &PgPool, now: DateTime<Utc>) -> anyhow::Result<RetentionReport> {
    let s = ReviewSettings::load(pool).await?;
    let technical = now - Duration::days(s.technical_retention_days);
    let mut report = RetentionReport::default();
    let mut tx = pool.begin().await?;
    report.ip_hashes += sqlx::query!(
        "UPDATE reviews SET ip_hash = NULL WHERE ip_hash IS NOT NULL AND created_at < $1",
        technical
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    report.ip_hashes += sqlx::query!(
        "UPDATE review_reports SET ip_hash = NULL, reporter_email = NULL
         WHERE (ip_hash IS NOT NULL OR reporter_email IS NOT NULL) AND created_at < $1",
        technical
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // Closed requests only (an open link still needs its address for the reminder).
    report.emails = sqlx::query!(
        "UPDATE review_requests SET email = ('purged-' || id || '@deleted.invalid')::citext,
                reminder_token_hash = NULL
         WHERE created_at < $1 AND status IN ('completed', 'expired', 'cancelled', 'suppressed', 'bounced')
           AND email::text NOT LIKE '%@deleted.invalid'",
        technical
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();

    // Published reviews past `reviews.retention_years` go offline (status `archived`).
    let limit = now
        .checked_sub_months(Months::new(12 * s.retention_years as u32))
        .unwrap_or(now);
    let old = sqlx::query!(
        "SELECT id, product_id FROM reviews WHERE status = 'approved' AND published_at < $1 FOR UPDATE",
        limit
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut photos = vec![];
    for r in &old {
        sqlx::query!(
            "UPDATE reviews SET status = 'archived', is_featured = false, moderated_at = $2 WHERE id = $1",
            r.id,
            now
        )
        .execute(&mut *tx)
        .await?;
        photos.extend(moderation::withdraw_photos(&mut tx, r.id).await?);
        audit::record(
            &mut tx,
            &Actor::system(),
            "review.archived",
            "review",
            &r.id.to_string(),
            json!({ "retention_years": s.retention_years }),
        )
        .await?;
    }
    if !old.is_empty() {
        let products: Vec<Option<Uuid>> = old.iter().map(|r| r.product_id).collect();
        rebuild(&mut tx, &products).await?;
        let review_ids = old.iter().map(|r| r.id).collect();
        outbox::enqueue(&mut tx, &ReviewEvent::Updated { review_ids }.into()).await?;
    }
    if !photos.is_empty() {
        outbox::enqueue(&mut tx, &ReviewEvent::Photos { media_ids: photos }.into()).await?;
    }
    report.archived = old.len();
    tx.commit().await?;
    Ok(report)
}
