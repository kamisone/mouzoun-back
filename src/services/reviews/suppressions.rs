//! Addresses that never get a review email again: unsubscribed (one click), bounced or marked
//! as spam (when a provider reports it), erased (GDPR / Law 09-08).

use sqlx::PgConnection;
use uuid::Uuid;

use crate::db::reviews::SuppressionReason;

pub async fn find(conn: &mut PgConnection, email: &str) -> sqlx::Result<Option<SuppressionReason>> {
    sqlx::query_scalar!(
        r#"SELECT reason AS "reason: SuppressionReason" FROM review_email_suppressions WHERE email = $1::text::citext"#,
        email
    )
    .fetch_optional(conn)
    .await
}

/// Adds `email` (first reason kept) and closes its open requests. Returns `true` when added.
pub async fn add(
    conn: &mut PgConnection,
    email: &str,
    reason: SuppressionReason,
) -> sqlx::Result<bool> {
    let added = sqlx::query!(
        "INSERT INTO review_email_suppressions (email, reason) VALUES ($1::text::citext, $2)
         ON CONFLICT (email) DO NOTHING",
        email,
        reason.as_str()
    )
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    let status = if reason == SuppressionReason::Bounced {
        "bounced"
    } else {
        "suppressed"
    };
    sqlx::query!(
        "UPDATE review_requests SET status = $2, cancel_reason = $3
         WHERE email = $1::text::citext AND status IN ('scheduled', 'sent', 'reminded', 'opened')",
        email,
        status,
        reason.as_str()
    )
    .execute(&mut *conn)
    .await?;
    Ok(added)
}

pub async fn remove(conn: &mut PgConnection, email: &str) -> sqlx::Result<bool> {
    Ok(sqlx::query!(
        "DELETE FROM review_email_suppressions WHERE email = $1::text::citext",
        email
    )
    .execute(conn)
    .await?
    .rows_affected()
        > 0)
}

/// The guest turned off "review requests" by email in their account.
pub async fn opted_out(conn: &mut PgConnection, user_id: Option<Uuid>) -> sqlx::Result<bool> {
    let Some(user_id) = user_id else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar!(
        r#"SELECT NOT enabled AS "off!" FROM notification_preferences
           WHERE user_id = $1 AND category = 'reviews' AND channel = 'email'"#,
        user_id
    )
    .fetch_optional(conn)
    .await?
    .unwrap_or(false))
}
