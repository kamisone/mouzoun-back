//! "En direct": the last 5 minutes, from Redis counters that expire after 6 minutes. Sessions
//! are counted with HyperLogLogs (approximate distinct counts that keep no identifier), pages
//! with plain counters. Written by the stream writer as events reach Postgres; bot and internal
//! traffic is left out.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use redis::AsyncCommands;
use serde::Serialize;

use super::collector::Stored;
use crate::infra::cache::Cache;

const TTL_SECONDS: i64 = 360;
pub const WINDOW_MINUTES: i64 = 5;

fn minute(now: DateTime<Utc>) -> i64 {
    now.timestamp() / 60
}

fn key(cache: &Cache, minute: i64, part: &str) -> String {
    cache.key(&format!("analytics:rt:{minute}:{part}"))
}

/// Counts the events written (by the minute they were received).
pub async fn record(
    cache: &Cache,
    events: &[Stored],
    now: DateTime<Utc>,
) -> redis::RedisResult<()> {
    let m = minute(now);
    let mut pipe = redis::pipe();
    let mut touched = std::collections::BTreeSet::new();
    for e in events.iter().filter(|e| !e.is_bot && !e.is_internal) {
        let sessions = key(cache, m, "sessions");
        pipe.pfadd(&sessions, &e.session_key).ignore();
        touched.insert(sessions);
        if e.name == "page_view"
            && let Some(route) = &e.route_name
        {
            let pages = key(cache, m, "pages");
            pipe.hincr(&pages, route, 1).ignore();
            touched.insert(pages);
        }
        if let (Some(funnel), Some(step)) = (&e.funnel, e.step) {
            let steps = key(cache, m, &format!("step:{funnel}:{step}"));
            pipe.pfadd(&steps, &e.session_key).ignore();
            touched.insert(steps);
        }
    }
    if touched.is_empty() {
        return Ok(());
    }
    for k in &touched {
        pipe.expire(k, TTL_SECONDS).ignore();
    }
    let mut conn = cache.connection();
    pipe.query_async(&mut conn).await
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Live {
    pub visitors: u64,
    /// Route name → page views in the window, most viewed first.
    pub pages: Vec<(String, u64)>,
    /// `booking` / `shop` → sessions at each step (1..4) in the window.
    pub steps: BTreeMap<String, [u64; 4]>,
    pub window_minutes: i64,
}

pub async fn read(cache: &Cache, now: DateTime<Utc>) -> redis::RedisResult<Live> {
    let minutes: Vec<i64> = (0..WINDOW_MINUTES)
        .map(|i| minute(now - Duration::minutes(i)))
        .collect();
    let mut conn = cache.connection();
    let session_keys: Vec<String> = minutes.iter().map(|m| key(cache, *m, "sessions")).collect();
    let visitors: u64 = conn.pfcount(&session_keys).await?;
    let mut pages: BTreeMap<String, u64> = BTreeMap::new();
    for m in &minutes {
        let h: BTreeMap<String, u64> = conn.hgetall(key(cache, *m, "pages")).await?;
        for (route, n) in h {
            *pages.entry(route).or_default() += n;
        }
    }
    let mut pages: Vec<(String, u64)> = pages.into_iter().collect();
    pages.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    pages.truncate(20);
    let mut steps = BTreeMap::new();
    for funnel in super::rollup::FUNNELS {
        let mut counts = [0u64; 4];
        for (i, c) in counts.iter_mut().enumerate() {
            let keys: Vec<String> = minutes
                .iter()
                .map(|m| key(cache, *m, &format!("step:{funnel}:{}", i + 1)))
                .collect();
            *c = conn.pfcount(&keys).await?;
        }
        steps.insert(funnel.to_string(), counts);
    }
    Ok(Live {
        visitors,
        pages,
        steps,
        window_minutes: WINDOW_MINUTES,
    })
}
