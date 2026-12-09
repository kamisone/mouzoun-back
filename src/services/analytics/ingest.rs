//! The writer: reads the `analytics:events` stream in batches (consumer group, acknowledged
//! after the database commit) and inserts the events with one multi-row `INSERT`. Several API
//! instances share the work; a batch left unacknowledged by a stopped instance is claimed after
//! a minute.

use std::time::Duration;

use redis::{
    AsyncCommands,
    streams::{StreamAutoClaimOptions, StreamAutoClaimReply, StreamReadOptions, StreamReadReply},
};
use sqlx::{PgPool, Postgres, QueryBuilder};
use tokio_util::sync::CancellationToken;

use super::collector::{STREAM, Stored};
use crate::infra::cache::Cache;

const GROUP: &str = "writers";
const BATCH: usize = 500;

pub async fn ensure_group(cache: &Cache) {
    let mut conn = cache.connection();
    let r: redis::RedisResult<()> = conn
        .xgroup_create_mkstream(cache.key(STREAM), GROUP, "0")
        .await;
    if let Err(e) = r
        && e.code() != Some("BUSYGROUP")
    {
        tracing::warn!(error = %e, "analytics: stream group not created");
    }
}

fn decode(id: &redis::streams::StreamId) -> Option<Stored> {
    let raw: String = id.get("e")?;
    serde_json::from_str(&raw).ok()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

/// Inserts the events (duplicates of an already written id are ignored).
pub async fn insert(db: &PgPool, events: &[Stored]) -> sqlx::Result<u64> {
    if events.is_empty() {
        return Ok(0);
    }
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO analytics_events (id, occurred_at, name, level, session_key, visitor_key, funnel, step,
            route_name, path, locale, country, device_class, browser_family, os_family, referrer_domain,
            channel, utm_source, utm_medium, utm_campaign, utm_content, utm_term, item_id, item_kind,
            item_category, value_minor, currency, props, is_bot, is_internal) ",
    );
    q.push_values(events, |mut b, e| {
        b.push_bind(e.id)
            .push_bind(e.occurred_at)
            .push_bind(&e.name)
            .push_bind(e.level.to_string())
            .push_bind(unhex(&e.session_key))
            .push_bind(e.visitor_key.as_deref().map(unhex))
            .push_bind(&e.funnel)
            .push_bind(e.step)
            .push_bind(&e.route_name)
            .push_bind(&e.path)
            .push_bind(&e.locale)
            .push_bind(&e.country)
            .push_bind(&e.device_class)
            .push_bind(&e.browser_family)
            .push_bind(&e.os_family)
            .push_bind(&e.referrer_domain)
            .push_bind(&e.channel)
            .push_bind(&e.utm_source)
            .push_bind(&e.utm_medium)
            .push_bind(&e.utm_campaign)
            .push_bind(&e.utm_content)
            .push_bind(&e.utm_term)
            .push_bind(e.item_id)
            .push_bind(&e.item_kind)
            .push_bind(&e.item_category)
            .push_bind(e.value_minor)
            .push_bind(&e.currency)
            .push_bind(sqlx::types::Json(&e.props))
            .push_bind(e.is_bot)
            .push_bind(e.is_internal);
    });
    q.push(" ON CONFLICT DO NOTHING");
    Ok(q.build().execute(db).await?.rows_affected())
}

/// Writes one batch: first entries abandoned by a stopped consumer, then new ones. Returns how
/// many entries were handled (0: the stream is empty).
pub async fn drain_once(db: &PgPool, cache: &Cache, consumer: &str) -> anyhow::Result<usize> {
    let key = cache.key(STREAM);
    let mut conn = cache.connection();
    let claimed: StreamAutoClaimReply = conn
        .xautoclaim_options(
            &key,
            GROUP,
            consumer,
            60_000,
            "0-0",
            StreamAutoClaimOptions::default().count(BATCH),
        )
        .await?;
    let mut entries = claimed.claimed;
    if entries.is_empty() {
        let reply: StreamReadReply = conn
            .xread_options(
                &[&key],
                &[">"],
                &StreamReadOptions::default()
                    .group(GROUP, consumer)
                    .count(BATCH),
            )
            .await?;
        entries = reply.keys.into_iter().flat_map(|k| k.ids).collect();
    }
    if entries.is_empty() {
        return Ok(0);
    }
    let events: Vec<Stored> = entries.iter().filter_map(decode).collect();
    let written = insert(db, &events).await?;
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let _: () = redis::pipe()
        .xack(&key, GROUP, &ids)
        .ignore()
        .xdel(&key, &ids)
        .ignore()
        .query_async(&mut conn)
        .await?;
    let now = chrono::Utc::now();
    if let Err(e) = super::realtime::record(cache, &events, now).await {
        tracing::debug!(error = %e, "analytics: live counters not updated");
    }
    let metrics = super::collector::metrics_key(cache, now);
    let _: redis::RedisResult<()> = conn.hincr(&metrics, "written", written).await;
    Ok(entries.len())
}

/// Drains everything queued (tests, the seed).
pub async fn drain(db: &PgPool, cache: &Cache) -> anyhow::Result<usize> {
    ensure_group(cache).await;
    let mut total = 0;
    loop {
        let n = drain_once(db, cache, "drain").await?;
        if n == 0 {
            return Ok(total);
        }
        total += n;
    }
}

/// The writer loop, until shutdown. Polls (no blocking read: the Redis connection is shared).
pub async fn run(db: PgPool, cache: Cache, shutdown: CancellationToken) {
    ensure_group(&cache).await;
    let consumer = format!("api-{}", uuid::Uuid::new_v4());
    loop {
        let pause = match drain_once(&db, &cache, &consumer).await {
            Ok(n) if n >= BATCH => Duration::ZERO,
            Ok(_) => Duration::from_secs(1),
            Err(e) => {
                tracing::warn!(error = %e, "analytics: writer failed, retrying");
                ensure_group(&cache).await;
                Duration::from_secs(5)
            }
        };
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(pause) => {}
        }
    }
}

/// How many entries wait in the stream (settings › "Vérifier la configuration").
pub async fn lag(cache: &Cache) -> Option<u64> {
    let mut conn = cache.connection();
    conn.xlen(cache.key(STREAM)).await.ok()
}
