//! Review requests: one per booking (or shop order), ever.
//!
//! ```text
//! scheduled ──(due, in the send window)──► sent ──(opened)──► opened ──(submitted)──► completed
//!     │                                      └──(reminder_due, once)──► reminded ──┘
//!     ├──► suppressed (address unsubscribed / bounced / guest opted out)
//!     ├──► cancelled  (cooldown, refunded, erased, staff)
//!     └──► expired    (ttl_days after sending)
//! ```
//!
//! Every guest whose stay ended gets the same request, whatever we think of the stay: nothing
//! here looks at a rating, a complaint or a staff opinion (no review gating, Google policy).
//!
//! The job (`run_once`, every 15 minutes) is idempotent and safe on several instances: due rows
//! are taken with `FOR UPDATE SKIP LOCKED`, and the status change, the token and the outbox
//! event commit together, so a request is never emailed twice.

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{events::ReviewEvent, settings::ReviewSettings, suppressions, tokens};
use crate::{camp_time, services::outbox};

/// Stays (or orders) that ended longer ago than this are never asked (e.g. after the first
/// deployment, old completed bookings are left alone).
pub const LOOKBACK_DAYS: i64 = 30;
/// Camp time a stay is considered over on its departure day.
pub const CHECK_OUT_TIME: (u32, u32) = (11, 0);
const BATCH: i64 = 50;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct JobReport {
    pub planned: u64,
    pub skipped: u64,
    pub sent: u64,
    pub reminded: u64,
    pub expired: u64,
    pub deferred: u64,
}

/// The next moment inside the daily send window at or after `at` (camp time).
pub fn in_window(at: DateTime<Utc>, (start, end): (NaiveTime, NaiveTime)) -> DateTime<Utc> {
    let local = camp_time::local(at);
    let (day, time) = (local.date(), local.time());
    if time < start {
        camp_time::to_utc(day.and_time(start))
    } else if time >= end {
        camp_time::to_utc((day + Duration::days(1)).and_time(start))
    } else {
        at
    }
}

/// When the request of an experience that ended at `ended_at` goes out.
pub fn scheduled_for(ended_at: DateTime<Utc>, s: &ReviewSettings) -> DateTime<Utc> {
    in_window(ended_at + Duration::hours(s.delay_hours), s.window)
}

/// End of the experience: departure day at check-out time, else the last activity slot, else
/// the check-out moment, else the evening of the arrival day.
pub fn experience_end(
    departure: Option<NaiveDate>,
    last_slot_end: Option<DateTime<Utc>>,
    checked_out_at: Option<DateTime<Utc>>,
    arrival: Option<NaiveDate>,
) -> Option<DateTime<Utc>> {
    let at = |d: NaiveDate, (h, m): (u32, u32)| {
        camp_time::to_utc(d.and_time(NaiveTime::from_hms_opt(h, m, 0).expect("valid")))
    };
    match (departure, last_slot_end) {
        (Some(d), slot) => {
            Some(at(d, CHECK_OUT_TIME).max(slot.unwrap_or(DateTime::<Utc>::MIN_UTC)))
        }
        (None, Some(slot)) => Some(slot),
        (None, None) => checked_out_at.or_else(|| arrival.map(|d| at(d, (20, 0)))),
    }
}

/// Why a booking cannot get a request now (manual "Demander un avis" shows it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotEligible {
    /// Cancelled, no-show, expired, or not finished yet.
    Status,
    NotFinished,
    NoEmail,
    Suppressed,
    AlreadyCompleted,
}

struct Candidate {
    booking_id: Option<Uuid>,
    order_id: Option<Uuid>,
    customer_id: Uuid,
    user_id: Option<Uuid>,
    email: String,
    locale: String,
    ended_at: DateTime<Utc>,
    product_ids: Vec<Uuid>,
}

/// Runs one pass of the request job.
pub async fn run_once(pool: &PgPool, now: DateTime<Utc>) -> anyhow::Result<JobReport> {
    let s = ReviewSettings::load(pool).await?;
    let mut report = JobReport::default();
    if s.request_enabled {
        plan(pool, &s, now, &mut report).await?;
        send_due(pool, &s, now, &mut report).await?;
        if s.reminder_enabled {
            remind_due(pool, &s, now, &mut report).await?;
        }
    }
    report.expired = expire(pool, now).await?;
    if report != JobReport::default() {
        tracing::info!(?report, "review requests");
    }
    Ok(report)
}

/// Bookings (and, when enabled, shop orders) that ended and have no request yet.
async fn candidates(
    pool: &PgPool,
    s: &ReviewSettings,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<Candidate>> {
    let since = camp_time::today(now) - Duration::days(LOOKBACK_DAYS);
    let rows = sqlx::query!(
        r#"SELECT b.id, b.status, b.customer_id, c.user_id, c.email::text AS "email!", b.locale,
                  b.arrival_date, b.departure_date, b.checked_out_at,
                  (SELECT max(s.ends_at) FROM booking_items bi JOIN activity_slots s ON s.id = bi.activity_slot_id
                    WHERE bi.booking_id = b.id AND bi.status = 'active') AS last_slot_end,
                  ARRAY(SELECT DISTINCT bi.product_id FROM booking_items bi
                        WHERE bi.booking_id = b.id AND bi.status = 'active' AND bi.parent_item_id IS NULL
                          AND bi.product_kind IN ('accommodation', 'activity', 'package')) AS "product_ids!"
           FROM bookings b
           JOIN customers c ON c.id = b.customer_id
           WHERE b.status IN ('completed', 'checked_in')
             AND c.email IS NOT NULL AND c.anonymized_at IS NULL AND c.deleted_at IS NULL
             AND COALESCE(b.departure_date, b.arrival_date) >= $1
             AND NOT EXISTS (SELECT 1 FROM review_requests r WHERE r.booking_id = b.id)
           ORDER BY COALESCE(b.departure_date, b.arrival_date)
           LIMIT 200"#,
        since
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let Some(ended_at) = experience_end(
            r.departure_date,
            r.last_slot_end,
            r.checked_out_at,
            r.arrival_date,
        ) else {
            continue;
        };
        // `checked_in` counts only for activity-only bookings whose last slot is over (staff
        // rarely "check out" a quad ride); stays wait for `completed` (staff check-out, or the
        // hourly job the day after departure).
        let finished = match r.status.as_str() {
            "completed" => true,
            _ => r.departure_date.is_none() && r.last_slot_end.is_some_and(|e| e <= now),
        };
        if !finished {
            continue;
        }
        out.push(Candidate {
            booking_id: Some(r.id),
            order_id: None,
            customer_id: r.customer_id,
            user_id: r.user_id,
            email: r.email,
            locale: r.locale,
            ended_at,
            product_ids: r.product_ids,
        });
    }
    if s.shop_orders {
        let orders = sqlx::query!(
            r#"SELECT o.id, o.customer_id, c.user_id, o.email::text AS "email!", o.locale, o.completed_at AS "completed_at!",
                      ARRAY(SELECT DISTINCT oi.product_id FROM order_items oi
                            WHERE oi.order_id = o.id AND oi.product_id IS NOT NULL) AS "product_ids!"
               FROM orders o
               JOIN customers c ON c.id = o.customer_id
               WHERE o.status = 'completed' AND o.fulfillment_status = 'fulfilled'
                 AND o.completed_at IS NOT NULL AND o.completed_at >= $1
                 AND c.anonymized_at IS NULL AND c.deleted_at IS NULL
                 AND o.email NOT LIKE '%@deleted.invalid'
                 AND NOT EXISTS (SELECT 1 FROM review_requests r WHERE r.order_id = o.id)
               ORDER BY o.completed_at LIMIT 200"#,
            now - Duration::days(LOOKBACK_DAYS)
        )
        .fetch_all(pool)
        .await?;
        out.extend(orders.into_iter().map(|o| Candidate {
            booking_id: None,
            order_id: Some(o.id),
            customer_id: o.customer_id,
            user_id: o.user_id,
            email: o.email,
            locale: o.locale,
            ended_at: o.completed_at,
            product_ids: o.product_ids,
        }));
    }
    Ok(out)
}

/// `Some(status, reason)` when the request must be created already closed.
async fn blocked(
    conn: &mut PgConnection,
    s: &ReviewSettings,
    c: &Candidate,
    now: DateTime<Utc>,
) -> sqlx::Result<Option<(&'static str, &'static str)>> {
    if let Some(reason) = suppressions::find(&mut *conn, &c.email).await? {
        return Ok(Some(("suppressed", reason.as_str())));
    }
    if suppressions::opted_out(&mut *conn, c.user_id).await? {
        return Ok(Some(("suppressed", "preference")));
    }
    // A returning guest is asked once per period (another request sent recently, or already
    // waiting to be sent).
    let recent = sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM review_requests
               WHERE (email = $1::text::citext OR customer_id = $2)
                 AND (sent_at > $3 OR status = 'scheduled')
           ) AS "recent!""#,
        c.email,
        c.customer_id,
        now - Duration::days(s.cooldown_days)
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok((s.cooldown_days > 0 && recent).then_some(("cancelled", "cooldown")))
}

async fn plan(
    pool: &PgPool,
    s: &ReviewSettings,
    now: DateTime<Utc>,
    report: &mut JobReport,
) -> anyhow::Result<()> {
    for c in candidates(pool, s, now).await? {
        let mut tx = pool.begin().await?;
        let closed = blocked(&mut tx, s, &c, now).await?;
        // A late planner (job down, stay completed late by staff) never plans in the past.
        let due = match scheduled_for(c.ended_at, s) {
            due if due < now => in_window(now, s.window),
            due => due,
        };
        let (status, reason) = closed.map_or(("scheduled", None), |(s, r)| (s, Some(r)));
        let inserted = sqlx::query!(
            "INSERT INTO review_requests (booking_id, order_id, customer_id, email, locale, token_hash, product_ids,
                                          status, scheduled_for, expires_at, cancel_reason, experience_ended_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT DO NOTHING",
            c.booking_id,
            c.order_id,
            c.customer_id,
            c.email as _,
            c.locale,
            tokens::hash(&tokens::new_token()),
            &c.product_ids,
            status,
            due,
            due + Duration::days(s.ttl_days),
            reason,
            c.ended_at
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        if closed.is_some() {
            report.skipped += inserted;
        } else {
            report.planned += inserted;
        }
    }
    Ok(())
}

/// Still a valid moment to email this request? Re-checked when sending: the address may have
/// been unsubscribed or the booking refunded since planning.
async fn still_sendable(
    conn: &mut PgConnection,
    email: &str,
    customer_id: Option<Uuid>,
    booking_id: Option<Uuid>,
) -> sqlx::Result<Option<(&'static str, &'static str)>> {
    if let Some(reason) = suppressions::find(&mut *conn, email).await? {
        return Ok(Some(("suppressed", reason.as_str())));
    }
    let user_id = match customer_id {
        Some(id) => sqlx::query_scalar!("SELECT user_id FROM customers WHERE id = $1", id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten(),
        None => None,
    };
    if suppressions::opted_out(&mut *conn, user_id).await? {
        return Ok(Some(("suppressed", "preference")));
    }
    if let Some(id) = booking_id {
        let ok = sqlx::query_scalar!(
            r#"SELECT status IN ('completed', 'checked_in') AS "ok!" FROM bookings WHERE id = $1"#,
            id
        )
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or(false);
        if !ok {
            return Ok(Some(("cancelled", "booking_status")));
        }
    }
    Ok(None)
}

async fn send_due(
    pool: &PgPool,
    s: &ReviewSettings,
    now: DateTime<Utc>,
    report: &mut JobReport,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let due = sqlx::query!(
        r#"SELECT id, email::text AS "email!", customer_id, booking_id FROM review_requests
           WHERE status = 'scheduled' AND scheduled_for <= $1
           ORDER BY scheduled_for LIMIT $2 FOR UPDATE SKIP LOCKED"#,
        now,
        BATCH
    )
    .fetch_all(&mut *tx)
    .await?;
    for r in due {
        if let Some((status, reason)) =
            still_sendable(&mut tx, &r.email, r.customer_id, r.booking_id).await?
        {
            close(&mut tx, r.id, status, reason).await?;
            report.skipped += 1;
            continue;
        }
        // A late worker (outside the window) waits for the next morning.
        let at = in_window(now, s.window);
        if at > now {
            sqlx::query!(
                "UPDATE review_requests SET scheduled_for = $2 WHERE id = $1",
                r.id,
                at
            )
            .execute(&mut *tx)
            .await?;
            report.deferred += 1;
            continue;
        }
        let token = tokens::new_token();
        sqlx::query!(
            "UPDATE review_requests
             SET status = 'sent', token_hash = $2, sent_at = $3::timestamptz, expires_at = $4,
                 reminder_due_at = CASE WHEN $5 THEN $3::timestamptz + make_interval(days => $6::int) END
             WHERE id = $1",
            r.id,
            tokens::hash(&token),
            now,
            now + Duration::days(s.ttl_days),
            s.reminder_enabled,
            s.reminder_days as i32
        )
        .execute(&mut *tx)
        .await?;
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::RequestSend {
                request_id: r.id,
                token,
            }
            .into(),
        )
        .await?;
        report.sent += 1;
    }
    tx.commit().await?;
    Ok(())
}

async fn remind_due(
    pool: &PgPool,
    s: &ReviewSettings,
    now: DateTime<Utc>,
    report: &mut JobReport,
) -> anyhow::Result<()> {
    if in_window(now, s.window) > now {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    // One reminder at most, never once the guest answered (`completed`).
    let due = sqlx::query!(
        r#"SELECT id, email::text AS "email!", customer_id, booking_id FROM review_requests
           WHERE status IN ('sent', 'opened') AND reminded_at IS NULL AND reminder_due_at <= $1 AND expires_at > $1
           ORDER BY reminder_due_at LIMIT $2 FOR UPDATE SKIP LOCKED"#,
        now,
        BATCH
    )
    .fetch_all(&mut *tx)
    .await?;
    for r in due {
        if let Some((status, reason)) =
            still_sendable(&mut tx, &r.email, r.customer_id, r.booking_id).await?
        {
            close(&mut tx, r.id, status, reason).await?;
            report.skipped += 1;
            continue;
        }
        let token = tokens::new_token();
        sqlx::query!(
            "UPDATE review_requests SET status = 'reminded', reminder_token_hash = $2, reminded_at = $3 WHERE id = $1",
            r.id,
            tokens::hash(&token),
            now
        )
        .execute(&mut *tx)
        .await?;
        outbox::enqueue(
            &mut tx,
            &ReviewEvent::RequestRemind {
                request_id: r.id,
                token,
            }
            .into(),
        )
        .await?;
        report.reminded += 1;
    }
    tx.commit().await?;
    Ok(())
}

async fn expire(pool: &PgPool, now: DateTime<Utc>) -> sqlx::Result<u64> {
    Ok(sqlx::query!(
        "UPDATE review_requests SET status = 'expired'
         WHERE status IN ('scheduled', 'sent', 'reminded', 'opened') AND expires_at <= $1",
        now
    )
    .execute(pool)
    .await?
    .rows_affected())
}

async fn close(conn: &mut PgConnection, id: Uuid, status: &str, reason: &str) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE review_requests SET status = $2, cancel_reason = $3 WHERE id = $1",
        id,
        status,
        reason
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Statuses of a request still waiting for the guest.
pub const OPEN: [&str; 4] = ["scheduled", "sent", "reminded", "opened"];

/// Cancels the open request of a booking (cancelled, no-show, fully refunded after the stay).
pub async fn cancel_for_booking(
    conn: &mut PgConnection,
    booking_id: Uuid,
    reason: &str,
) -> sqlx::Result<u64> {
    Ok(sqlx::query!(
        "UPDATE review_requests SET status = 'cancelled', cancel_reason = $2
         WHERE booking_id = $1 AND status = ANY($3)",
        booking_id,
        reason,
        &OPEN.map(String::from)
    )
    .execute(conn)
    .await?
    .rows_affected())
}

/// After a refund: a booking refunded in full (nothing left paid) is not asked for a review.
pub async fn after_refund(conn: &mut PgConnection, booking_id: Uuid) -> sqlx::Result<()> {
    let refunded = sqlx::query_scalar!(
        r#"SELECT total_minor > 0 AND amount_paid_minor <= 0 AS "r!" FROM bookings WHERE id = $1"#,
        booking_id
    )
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or(false);
    if refunded {
        cancel_for_booking(conn, booking_id, "refunded").await?;
    }
    Ok(())
}

/// Cancels every open request of these customers (erasure).
pub async fn cancel_for_customers(
    conn: &mut PgConnection,
    customer_ids: &[Uuid],
) -> sqlx::Result<u64> {
    Ok(sqlx::query!(
        "UPDATE review_requests SET status = 'cancelled', cancel_reason = 'erased'
         WHERE customer_id = ANY($1) AND status = ANY($2)",
        customer_ids,
        &OPEN.map(String::from)
    )
    .execute(conn)
    .await?
    .rows_affected())
}

/// Staff "Demander un avis" on a booking: sends now (inside the window: else at the next window
/// opening), to `email` when staff typed another address. One request per booking: an existing
/// one is reused (its new link replaces the old one).
pub async fn request_now(
    pool: &PgPool,
    booking_id: Uuid,
    email: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Uuid, RequestError> {
    let s = ReviewSettings::load(pool).await?;
    let mut tx = pool.begin().await?;
    let b = sqlx::query!(
        r#"SELECT b.status, b.customer_id, c.email::text AS email, b.locale, b.arrival_date, b.departure_date,
                  b.checked_out_at,
                  (SELECT max(s.ends_at) FROM booking_items bi JOIN activity_slots s ON s.id = bi.activity_slot_id
                    WHERE bi.booking_id = b.id AND bi.status = 'active') AS last_slot_end,
                  ARRAY(SELECT DISTINCT bi.product_id FROM booking_items bi
                        WHERE bi.booking_id = b.id AND bi.status = 'active' AND bi.parent_item_id IS NULL
                          AND bi.product_kind IN ('accommodation', 'activity', 'package')) AS "product_ids!"
           FROM bookings b JOIN customers c ON c.id = b.customer_id
           WHERE b.id = $1 FOR UPDATE OF b"#,
        booking_id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RequestError::NotFound)?;
    let finished = match b.status.as_str() {
        "completed" => true,
        "checked_in" => b.departure_date.is_none() && b.last_slot_end.is_some_and(|e| e <= now),
        _ => return Err(RequestError::NotEligible(NotEligible::Status)),
    };
    if !finished {
        return Err(RequestError::NotEligible(NotEligible::NotFinished));
    }
    let email = email
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .or(b.email)
        .ok_or(RequestError::NotEligible(NotEligible::NoEmail))?;
    if !email.contains('@') || email.len() > 254 {
        return Err(RequestError::InvalidEmail);
    }
    if suppressions::find(&mut tx, &email).await?.is_some() {
        return Err(RequestError::NotEligible(NotEligible::Suppressed));
    }
    let ended_at = experience_end(
        b.departure_date,
        b.last_slot_end,
        b.checked_out_at,
        b.arrival_date,
    )
    .unwrap_or(now);
    let due = in_window(now, s.window);
    let existing = sqlx::query!(
        "SELECT id, status FROM review_requests WHERE booking_id = $1 FOR UPDATE",
        booking_id
    )
    .fetch_optional(&mut *tx)
    .await?;
    let id = match existing {
        Some(r) if r.status == "completed" => {
            return Err(RequestError::NotEligible(NotEligible::AlreadyCompleted));
        }
        Some(r) => {
            sqlx::query!(
                "UPDATE review_requests
                 SET email = $2, status = 'scheduled', scheduled_for = $3, expires_at = $4, cancel_reason = NULL,
                     sent_at = NULL, reminder_due_at = NULL, reminded_at = NULL, reminder_token_hash = NULL
                 WHERE id = $1",
                r.id,
                email as _,
                due,
                due + Duration::days(s.ttl_days)
            )
            .execute(&mut *tx)
            .await?;
            r.id
        }
        None => sqlx::query_scalar!(
            "INSERT INTO review_requests (booking_id, customer_id, email, locale, token_hash, product_ids,
                                          status, scheduled_for, expires_at, experience_ended_at)
             VALUES ($1, $2, $3, $4, $5, $6, 'scheduled', $7, $8, $9) RETURNING id",
            booking_id,
            b.customer_id,
            email as _,
            b.locale,
            tokens::hash(&tokens::new_token()),
            &b.product_ids,
            due,
            due + Duration::days(s.ttl_days),
            ended_at
        )
        .fetch_one(&mut *tx)
        .await?,
    };
    tx.commit().await?;
    // Sent by the same path as the job (window, token, outbox), right away when in the window.
    if due <= now {
        let mut report = JobReport::default();
        send_due(pool, &s, now, &mut report).await?;
    }
    Ok(id)
}

/// "Renvoyer" in Admin › Demandes d'avis: once, only for a request not completed and not
/// suppressed. A new link is emailed (the old one stops working).
pub async fn resend(
    pool: &PgPool,
    request_id: Uuid,
    now: DateTime<Utc>,
) -> Result<(), RequestError> {
    let s = ReviewSettings::load(pool).await?;
    let mut tx = pool.begin().await?;
    let r = sqlx::query!(
        r#"SELECT status, email::text AS "email!", reminded_at FROM review_requests WHERE id = $1 FOR UPDATE"#,
        request_id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RequestError::NotFound)?;
    if r.status == "completed" {
        return Err(RequestError::NotEligible(NotEligible::AlreadyCompleted));
    }
    if r.status == "suppressed" || suppressions::find(&mut tx, &r.email).await?.is_some() {
        return Err(RequestError::NotEligible(NotEligible::Suppressed));
    }
    // Once: a resent request counts its resend as the reminder.
    if r.reminded_at.is_some() {
        return Err(RequestError::AlreadyResent);
    }
    let token = tokens::new_token();
    sqlx::query!(
        "UPDATE review_requests
         SET status = 'reminded', reminder_token_hash = $2, reminded_at = $3, expires_at = GREATEST(expires_at, $4),
             sent_at = COALESCE(sent_at, $3), cancel_reason = NULL
         WHERE id = $1",
        request_id,
        tokens::hash(&token),
        now,
        now + Duration::days(s.ttl_days)
    )
    .execute(&mut *tx)
    .await?;
    outbox::enqueue(
        &mut tx,
        &ReviewEvent::RequestRemind { request_id, token }.into(),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error("not found")]
    NotFound,
    #[error("not eligible: {0:?}")]
    NotEligible(NotEligible),
    #[error("invalid email")]
    InvalidEmail,
    #[error("already resent")]
    AlreadyResent,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<RequestError> for crate::error::AppError {
    fn from(e: RequestError) -> Self {
        use crate::error::AppError;
        use axum::http::StatusCode;
        match e {
            RequestError::NotFound => AppError::NotFound,
            RequestError::NotEligible(reason) => AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "review_request_not_eligible",
                format!("this booking cannot be asked for a review: {reason:?}"),
            )
            .with_details(serde_json::json!({ "reason": reason })),
            RequestError::InvalidEmail => AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_field",
                "email: invalid",
            )
            .with_details(serde_json::json!({ "field": "email", "reason": "invalid" })),
            RequestError::AlreadyResent => AppError::domain(
                StatusCode::CONFLICT,
                "review_request_already_resent",
                "this request was already sent again once",
            ),
            RequestError::Db(e) => e.into(),
            RequestError::Other(e) => e.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn window() -> (NaiveTime, NaiveTime) {
        (
            NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            NaiveTime::from_hms_opt(20, 0, 0).unwrap(),
        )
    }

    #[test]
    fn requests_wait_for_the_send_window_in_camp_time() {
        // 2026-02-10: Morocco at UTC+1 (before Ramadan). 07:30 UTC = 08:30 local → 09:00 local.
        let early = Utc.with_ymd_and_hms(2026, 2, 10, 7, 30, 0).unwrap();
        assert_eq!(
            in_window(early, window()),
            Utc.with_ymd_and_hms(2026, 2, 10, 8, 0, 0).unwrap()
        );
        // 2026-02-25: Ramadan, UTC+0. 07:30 UTC = 07:30 local → 09:00 local = 09:00 UTC.
        let ramadan = Utc.with_ymd_and_hms(2026, 2, 25, 7, 30, 0).unwrap();
        assert_eq!(
            in_window(ramadan, window()),
            Utc.with_ymd_and_hms(2026, 2, 25, 9, 0, 0).unwrap()
        );
        // 19:30 UTC during Ramadan = 19:30 local: inside; 20:00 local: next morning.
        let evening = Utc.with_ymd_and_hms(2026, 2, 25, 19, 30, 0).unwrap();
        assert_eq!(in_window(evening, window()), evening);
        let late = Utc.with_ymd_and_hms(2026, 2, 25, 20, 0, 0).unwrap();
        assert_eq!(
            in_window(late, window()),
            Utc.with_ymd_and_hms(2026, 2, 26, 9, 0, 0).unwrap()
        );
        // Same UTC instant, before Ramadan: 19:30 UTC = 20:30 local → next day 09:00 (08:00 UTC).
        let late_winter = Utc.with_ymd_and_hms(2026, 2, 10, 19, 30, 0).unwrap();
        assert_eq!(
            in_window(late_winter, window()),
            Utc.with_ymd_and_hms(2026, 2, 11, 8, 0, 0).unwrap()
        );
    }

    #[test]
    fn the_end_of_a_stay_is_check_out_time_on_departure_day() {
        let dep = NaiveDate::from_ymd_opt(2026, 11, 3).unwrap();
        // Since 2026-09-20 Morocco is at UTC+0 all year.
        assert_eq!(
            experience_end(Some(dep), None, None, None),
            Some(Utc.with_ymd_and_hms(2026, 11, 3, 11, 0, 0).unwrap())
        );
        let slot = Utc.with_ymd_and_hms(2026, 11, 4, 18, 0, 0).unwrap();
        assert_eq!(experience_end(None, Some(slot), None, None), Some(slot));
        assert_eq!(experience_end(None, None, None, None), None);
        let s = ReviewSettings::default();
        // 11:00 + 20 h = 07:00 next day → 09:00 window opening.
        assert_eq!(
            scheduled_for(Utc.with_ymd_and_hms(2026, 11, 3, 11, 0, 0).unwrap(), &s),
            Utc.with_ymd_and_hms(2026, 11, 4, 9, 0, 0).unwrap()
        );
    }
}
