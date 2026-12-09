//! Housekeeping of the event store: monthly partitions (the current month and three ahead),
//! retention (raw events 13 months at most, daily statistics 25 months at most, consent proof
//! 12 months), the Level A salt rotation, the country database refresh and the 03:00 pass. Each job takes a
//! Postgres advisory lock, so two API instances never run it twice.

use std::future::Future;

use chrono::{DateTime, Months, Utc};
use redis::AsyncCommands;
use sqlx::PgPool;

use super::{Analytics, keys};
use crate::{camp_time, infra::cache::Cache};

/// Advisory lock ids of the analytics jobs.
pub mod locks {
    pub const MAINTENANCE: i64 = 0x6d7a_616e_0001;
    pub const ROLLUP: i64 = 0x6d7a_616e_0002;
    pub const FINAL_ROLLUP: i64 = 0x6d7a_616e_0003;
}

pub const RAW_MAX_MONTHS: i64 = 13;
pub const AGGREGATE_MAX_MONTHS: i64 = 25;
/// Consent proof: kept 6 months after the 6-month consent expired.
pub const CONSENT_RECORD_MONTHS: u32 = 12;

/// Runs `job` only if no other instance holds `lock`; `None` when it was held.
pub async fn with_lock<T, Fut>(db: &PgPool, lock: i64, job: Fut) -> anyhow::Result<Option<T>>
where
    Fut: Future<Output = anyhow::Result<T>>,
{
    let mut conn = db.acquire().await?;
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(lock)
        .fetch_one(&mut *conn)
        .await?;
    if !got {
        return Ok(None);
    }
    let result = job.await;
    if sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(lock)
        .execute(&mut *conn)
        .await
        .is_err()
    {
        // Never hand a connection still holding the lock back to the pool.
        let _ = conn.detach();
    }
    result.map(Some)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub partitions_created: i32,
    pub partitions_dropped: i32,
    pub aggregates_deleted: u64,
    pub consents_deleted: u64,
}

async fn months_setting(db: &PgPool, key: &str, max: i64) -> i64 {
    sqlx::query_scalar::<_, serde_json::Value>("SELECT value FROM settings WHERE key = $1")
        .bind(key)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_i64())
        .unwrap_or(max)
        .clamp(1, max)
}

/// Partitions ahead, then everything past its retention. Logs counts, never contents.
pub async fn run(db: &PgPool, now: DateTime<Utc>) -> anyhow::Result<Report> {
    let mut r = Report {
        partitions_created: sqlx::query_scalar("SELECT analytics_ensure_partitions(3)")
            .fetch_one(db)
            .await?,
        ..Default::default()
    };
    let raw = months_setting(db, "analytics.raw_retention_months", RAW_MAX_MONTHS).await;
    r.partitions_dropped = sqlx::query_scalar("SELECT analytics_drop_partitions($1)")
        .bind(raw as i32)
        .fetch_one(db)
        .await?;
    let agg = months_setting(
        db,
        "analytics.aggregate_retention_months",
        AGGREGATE_MAX_MONTHS,
    )
    .await;
    let today = camp_time::today(now);
    let limit = today
        .checked_sub_months(Months::new(agg as u32))
        .unwrap_or(today);
    for table in [
        "analytics_daily_traffic",
        "analytics_daily_funnel",
        "analytics_daily_dropoff",
        "analytics_daily_demand",
    ] {
        r.aggregates_deleted += sqlx::query(&format!("DELETE FROM {table} WHERE day < $1"))
            .bind(limit)
            .execute(db)
            .await?
            .rows_affected();
    }
    let consent_limit = now
        .checked_sub_months(Months::new(CONSENT_RECORD_MONTHS))
        .unwrap_or(now);
    r.consents_deleted = sqlx::query("DELETE FROM consent_records WHERE created_at < $1")
        .bind(consent_limit)
        .execute(db)
        .await?
        .rows_affected();
    tracing::info!(
        partitions_created = r.partitions_created,
        partitions_dropped = r.partitions_dropped,
        aggregates_deleted = r.aggregates_deleted,
        consents_deleted = r.consents_deleted,
        "analytics maintenance"
    );
    Ok(r)
}

/// The midnight salt rotation, checked every minute: on a new Casablanca day every other day's
/// salt is deleted and the rotation time recorded.
pub async fn rotate_salt(cache: &Cache, now: DateTime<Utc>) -> anyhow::Result<bool> {
    let day_key = cache.key("analytics:salt-day");
    let today = camp_time::today(now).format("%Y%m%d").to_string();
    let mut conn = cache.connection();
    let current: Option<String> = conn.get(&day_key).await?;
    if current.as_deref() == Some(today.as_str()) {
        return Ok(false);
    }
    keys::rotate(cache, now).await?;
    let _: () = conn.set(&day_key, &today).await?;
    Ok(true)
}

/// At start-up: partitions and retention under their lock, then the country database.
pub async fn startup(
    analytics: &Analytics,
    db: &PgPool,
    http: &reqwest::Client,
) -> anyhow::Result<()> {
    with_lock(db, locks::MAINTENANCE, run(db, Utc::now())).await?;
    if let Err(e) = analytics.geo.refresh(http).await {
        tracing::warn!(error = %e, "analytics: country database not refreshed");
    }
    Ok(())
}

/// The nightly pass starts at this Casablanca hour.
pub const NIGHTLY_HOUR: u32 = 3;

fn nightly_key(cache: &Cache) -> String {
    cache.key("analytics:nightly-day")
}

/// Checked every minute: once a day after 03:00 Casablanca, the final roll-up of yesterday
/// (late beacons and conversions folded in), partitions and retention, orphaned checkout
/// contexts, the country database. Returns whether it ran here.
pub async fn nightly(
    analytics: &Analytics,
    db: &PgPool,
    cache: &Cache,
    http: &reqwest::Client,
    now: DateTime<Utc>,
) -> anyhow::Result<bool> {
    use chrono::Timelike;
    if camp_time::local(now).hour() < NIGHTLY_HOUR {
        return Ok(false);
    }
    let today = camp_time::today(now);
    let marker = today.format("%Y%m%d").to_string();
    let mut conn = cache.connection();
    let done: Option<String> = conn.get(nightly_key(cache)).await?;
    if done.as_deref() == Some(marker.as_str()) {
        return Ok(false);
    }
    let ran = with_lock(db, locks::FINAL_ROLLUP, async {
        let yesterday = today - chrono::Duration::days(1);
        let r = super::rollup::run_day(db, yesterday).await?;
        tracing::info!(day = %yesterday, events = r.events, sessions = r.sessions, "analytics final roll-up");
        run(db, now).await?;
        let orphans = orphan_contexts(cache).await.unwrap_or(0);
        tracing::info!(orphans, "analytics: orphaned checkout contexts deleted");
        Ok(())
    })
    .await?;
    if ran.is_none() {
        return Ok(false);
    }
    let _: () = conn
        .set_ex(nightly_key(cache), &marker, 2 * 24 * 3600)
        .await?;
    super::rollup::mark_done(cache, now).await;
    if let Err(e) = analytics.geo.refresh(http).await {
        tracing::warn!(error = %e, "analytics: country database not refreshed");
    }
    Ok(true)
}

/// Checkout contexts left without an expiry (they are written with one; a key without is a
/// leftover): deleted. Returns how many.
pub async fn orphan_contexts(cache: &Cache) -> redis::RedisResult<usize> {
    let pattern = cache.key("analytics:checkout:*");
    let mut conn = cache.connection();
    let mut found: Vec<String> = vec![];
    let mut cursor = 0u64;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(&pattern)
            .arg("COUNT")
            .arg(500)
            .query_async(&mut conn)
            .await?;
        found.extend(keys);
        if next == 0 {
            break;
        }
        cursor = next;
    }
    let mut deleted = 0;
    for k in found {
        let ttl: i64 = conn.ttl(&k).await?;
        if ttl == -1 {
            let _: () = conn.del(&k).await?;
            deleted += 1;
        }
    }
    Ok(deleted)
}
