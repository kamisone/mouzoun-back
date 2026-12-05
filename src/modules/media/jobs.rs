//! The media worker's queue (`media_jobs`): the API enqueues, the `media_worker` service claims
//! with `FOR UPDATE SKIP LOCKED` and wakes up on `NOTIFY media_jobs`. One pending job per asset
//! and kind (a unique partial index), a lease so a crashed worker's job is taken again, and
//! retries with backoff for transient failures.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub const CHANNEL: &str = "media_jobs";
/// A claimed job is taken again by another worker after this long without finishing.
const LEASE_SECS: i32 = 15 * 60;
pub const MAX_ATTEMPTS: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// A new upload or a replaced file: from `tmp/uploads/<id>/v<version>`.
    Process,
    /// Variants generated again from the stored original (`media regenerate`).
    Regenerate,
    /// The focal point moved: `og` and `square` only.
    Focal,
    /// A week after "Remplacer le fichier": the previous versions' objects are deleted.
    PurgeVersion,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Regenerate => "regenerate",
            Self::Focal => "focal",
            Self::PurgeVersion => "purge_version",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "process" => Some(Self::Process),
            "regenerate" => Some(Self::Regenerate),
            "focal" => Some(Self::Focal),
            "purge_version" => Some(Self::PurgeVersion),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub media_id: Uuid,
    pub kind: JobKind,
    pub version: i32,
    pub attempts: i32,
}

/// Queues `kind` for the asset at `version` (in the caller's transaction). A job already pending
/// for the asset and kind is kept. The worker is woken up when the transaction commits.
pub async fn enqueue(
    conn: &mut PgConnection,
    media_id: Uuid,
    kind: JobKind,
    version: i32,
) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO media_jobs (media_id, kind, version) VALUES ($1, $2, $3)
         ON CONFLICT (media_id, kind) WHERE status IN ('queued', 'running') DO NOTHING",
        media_id,
        kind.as_str(),
        version
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!("SELECT pg_notify($1, '')", CHANNEL)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Queues `kind` to run in `delay_secs` (no wake-up: the worker finds it when it is due).
pub async fn enqueue_at(
    conn: &mut PgConnection,
    media_id: Uuid,
    kind: JobKind,
    version: i32,
    delay_secs: i32,
) -> sqlx::Result<()> {
    sqlx::query!(
        "INSERT INTO media_jobs (media_id, kind, version, run_after)
         VALUES ($1, $2, $3, now() + make_interval(secs => $4))
         ON CONFLICT (media_id, kind) WHERE status IN ('queued', 'running')
         DO UPDATE SET version = EXCLUDED.version, run_after = EXCLUDED.run_after",
        media_id,
        kind.as_str(),
        version,
        f64::from(delay_secs)
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Takes the next due job (or one whose worker died) for `worker`.
pub async fn claim(pool: &PgPool, worker: &str) -> sqlx::Result<Option<Job>> {
    let row = sqlx::query!(
        "UPDATE media_jobs j
         SET status = 'running', attempts = j.attempts + 1, locked_by = $1,
             locked_until = now() + make_interval(secs => $2), updated_at = now()
         WHERE j.id = (
             SELECT id FROM media_jobs
             WHERE (status = 'queued' AND run_after <= now())
                OR (status = 'running' AND locked_until < now())
             ORDER BY run_after, id
             LIMIT 1
             FOR UPDATE SKIP LOCKED)
         RETURNING j.id, j.media_id, j.kind, j.version, j.attempts",
        worker,
        f64::from(LEASE_SECS)
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|r| {
        Some(Job {
            id: r.id,
            media_id: r.media_id,
            kind: JobKind::parse(&r.kind)?,
            version: r.version,
            attempts: r.attempts,
        })
    }))
}

pub async fn done(conn: &mut PgConnection, id: i64) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE media_jobs SET status = 'done', finished_at = now(), updated_at = now(),
                locked_until = NULL, last_error = NULL
         WHERE id = $1",
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn failed(conn: &mut PgConnection, id: i64, error: &str) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE media_jobs SET status = 'failed', finished_at = now(), updated_at = now(),
                locked_until = NULL, last_error = $2
         WHERE id = $1",
        id,
        error
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Queued again after `delay_secs` (transient failure).
pub async fn retry_later(pool: &PgPool, id: i64, error: &str, delay_secs: i32) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE media_jobs SET status = 'queued', locked_until = NULL, locked_by = NULL,
                run_after = now() + make_interval(secs => $3), last_error = $2, updated_at = now()
         WHERE id = $1",
        id,
        error,
        f64::from(delay_secs)
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Backoff before attempt `attempts + 1`: 30 s, 2 min, 8 min.
pub fn backoff_secs(attempts: i32) -> i32 {
    30 * 4_i32.pow(attempts.clamp(1, 4) as u32 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 120);
        assert_eq!(backoff_secs(3), 480);
    }
}
