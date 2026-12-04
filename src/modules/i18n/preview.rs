//! Language preview links (back/docs/i18n/README.md): a read-only link to browse a language that
//! is not public yet, for a native-speaker reviewer without an account (and for staff, who get a
//! personal one from the Langues screen). The site sends the token in `X-Locale-Preview`; the API
//! then serves that one language as if it were public. Only the SHA-256 of the token is stored;
//! the token itself is shown once, when the link is created.

use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::error::AppResult;

/// Request header carrying a preview token.
pub const HEADER: &str = "x-locale-preview";
/// Validity of a new link when none is given.
pub const DEFAULT_DAYS: i64 = 14;
/// Longest validity accepted.
pub const MAX_DAYS: i64 = 90;

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.trim().as_bytes()).to_vec()
}

fn new_token() -> String {
    let mut raw = [0u8; 24];
    rand::rng().fill_bytes(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// The language a valid (unexpired, unrevoked) token opens, for an active language.
pub async fn locale_of(db: &PgPool, token: &str) -> sqlx::Result<Option<String>> {
    if token.len() > 128 {
        return Ok(None);
    }
    sqlx::query_scalar!(
        "UPDATE locale_preview_links p SET last_used_at = now()
         FROM locales l
         WHERE p.token_hash = $1 AND p.revoked_at IS NULL AND p.expires_at > now()
           AND l.code = p.locale AND l.is_active
         RETURNING p.locale",
        hash(token)
    )
    .fetch_optional(db)
    .await
}

#[derive(Debug, Serialize)]
pub struct PreviewLink {
    pub id: Uuid,
    pub locale: String,
    pub label: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_by: Option<String>,
    /// Usable now.
    pub active: bool,
}

pub async fn list(db: impl PgExecutor<'_>, locale: &str) -> sqlx::Result<Vec<PreviewLink>> {
    sqlx::query_as!(
        PreviewLink,
        r#"SELECT p.id, p.locale, p.label, p.expires_at, p.revoked_at, p.created_at, p.last_used_at,
                  u.email::text AS created_by,
                  (p.revoked_at IS NULL AND p.expires_at > now()) AS "active!"
           FROM locale_preview_links p LEFT JOIN users u ON u.id = p.created_by
           WHERE p.locale = $1 ORDER BY p.created_at DESC LIMIT 100"#,
        locale
    )
    .fetch_all(db)
    .await
}

/// Creates a link valid `days` days (1..=90); returns it with its token (shown once).
pub async fn create(
    db: impl PgExecutor<'_>,
    locale: &str,
    label: Option<&str>,
    days: Option<i64>,
    created_by: Uuid,
) -> AppResult<(Uuid, String, DateTime<Utc>)> {
    let token = new_token();
    let expires = Utc::now() + Duration::days(days.unwrap_or(DEFAULT_DAYS).clamp(1, MAX_DAYS));
    let label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>());
    let id = sqlx::query_scalar!(
        "INSERT INTO locale_preview_links (locale, token_hash, label, expires_at, created_by)
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
        locale,
        hash(&token),
        label,
        expires,
        created_by
    )
    .fetch_one(db)
    .await?;
    Ok((id, token, expires))
}

/// Revokes a link; `false` when it does not exist (or was already revoked).
pub async fn revoke(db: impl PgExecutor<'_>, locale: &str, id: Uuid) -> sqlx::Result<bool> {
    Ok(sqlx::query!(
        "UPDATE locale_preview_links SET revoked_at = now() WHERE id = $1 AND locale = $2 AND revoked_at IS NULL",
        id,
        locale
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_hex_and_hashed() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 48);
        assert_ne!(a, b);
        assert_eq!(
            hash(&a),
            hash(&format!(" {a} ")),
            "surrounding spaces ignored"
        );
        assert_ne!(hash(&a), hash(&b));
    }
}
