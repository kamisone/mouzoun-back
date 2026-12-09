//! `POST /v1/collect`: a batch of browser events is checked, reduced to what the event store may
//! keep, and pushed to the Redis stream `analytics:events` (written to Postgres by
//! [`super::ingest`]). It never fails the caller: every refusal is a silent drop, counted.
//!
//! What is derived here and then forgotten: the IP address (country, Level A session hash, rate
//! limit) and the user agent (device, browser and OS family, bot check, Level A session hash).

use std::{
    net::IpAddr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use chrono::{DateTime, Utc};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{
    Analytics, channel, clean,
    consent::{self, Level},
    keys::{self, Key},
    schema::{Funnel, SCHEMA},
    ua,
};
use crate::{camp_time, infra::cache::Cache};

pub const STREAM: &str = "analytics:events";
/// The stream is capped (approximately): if the writer is down for long, the oldest unread
/// events go first rather than Redis memory.
const STREAM_MAXLEN: usize = 200_000;
pub const MAX_EVENTS: usize = 20;
pub const MAX_BODY: usize = 16 * 1024;
const MAX_FUTURE_MS: i64 = 10 * 60 * 1000;
const MAX_AGE_MS: i64 = 60 * 60 * 1000;
/// Per client (daily hash), per 10 minutes, and for the whole site per minute.
const CLIENT_LIMIT: u64 = 600;
const GLOBAL_LIMIT: u64 = 20_000;
/// More events than this in one second from one session: an automated client.
const BURST_PER_SECOND: u64 = 20;

/// Events dropped because Redis was unreachable (it cannot count them itself).
pub static REDIS_DOWN: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Deserialize)]
pub struct Batch {
    #[serde(default)]
    pub level: Option<String>,
    /// The `mz_sid` session id (Level B only).
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    /// `navigator.webdriver`: an automated browser.
    #[serde(default)]
    pub webdriver: bool,
    /// When the browser sent the batch (ms): event times are offsets from it.
    #[serde(default)]
    pub sent_at: Option<i64>,
    #[serde(default)]
    pub events: Vec<RawEvent>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RawEvent {
    pub name: String,
    #[serde(default)]
    pub t: Option<i64>,
    #[serde(default)]
    pub funnel: Option<String>,
    #[serde(default)]
    pub route_name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// `document.referrer`, on the first page view of a page load.
    #[serde(default)]
    pub referrer: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub item_kind: Option<String>,
    #[serde(default)]
    pub item_category: Option<String>,
    #[serde(default)]
    pub value_minor: Option<i64>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub props: Map<String, Value>,
}

/// What the HTTP layer knows about the request (never stored as such).
#[derive(Debug, Default)]
pub struct Context<'a> {
    pub ip: Option<IpAddr>,
    pub user_agent: &'a str,
    pub consent_cookie: Option<&'a str>,
    /// The `mz_vid` cookie (Level B visitor id).
    pub visitor_cookie: Option<&'a str>,
    /// `mz_noanalytics=1` (staff browser, "Ne pas me compter").
    pub no_analytics: bool,
    /// A back-office session cookie came with the request.
    pub staff_session: bool,
    /// `Sec-GPC: 1` or `DNT: 1`.
    pub opt_out_signal: bool,
    /// The full-stack tests' header: always bot traffic.
    pub test_bot: bool,
}

/// One event as the store keeps it (also the stream payload).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Stored {
    pub id: Uuid,
    pub occurred_at: DateTime<Utc>,
    pub name: String,
    pub level: char,
    pub session_key: String,
    pub visitor_key: Option<String>,
    pub funnel: Option<String>,
    pub step: Option<i16>,
    pub route_name: Option<String>,
    pub path: Option<String>,
    pub locale: Option<String>,
    pub country: Option<String>,
    pub device_class: String,
    pub browser_family: String,
    pub os_family: String,
    pub referrer_domain: Option<String>,
    pub channel: String,
    pub utm_source: Option<String>,
    pub utm_medium: Option<String>,
    pub utm_campaign: Option<String>,
    pub utm_content: Option<String>,
    pub utm_term: Option<String>,
    pub item_id: Option<Uuid>,
    pub item_kind: Option<String>,
    pub item_category: Option<String>,
    pub value_minor: Option<i64>,
    pub currency: Option<String>,
    pub props: Value,
    pub is_bot: bool,
    pub is_internal: bool,
}

/// Counters of the day, shown in Statistiques › Réglages ("Vérifier la configuration").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub stored: u64,
    pub invalid: u64,
    pub dropped: u64,
}

pub fn metrics_key(cache: &Cache, now: DateTime<Utc>) -> String {
    cache.key(&format!(
        "analytics:metrics:{}",
        camp_time::today(now).format("%Y%m%d")
    ))
}

async fn count(cache: &Cache, now: DateTime<Utc>, field: &str, n: u64) {
    if n == 0 {
        return;
    }
    let key = metrics_key(cache, now);
    let mut conn = cache.connection();
    let r: redis::RedisResult<()> = redis::pipe()
        .hincr(&key, field, n)
        .ignore()
        .expire(&key, 8 * 24 * 3600)
        .ignore()
        .query_async(&mut conn)
        .await;
    if r.is_err() {
        REDIS_DOWN.fetch_add(n, Ordering::Relaxed);
    }
}

/// Adds `n` to a fixed window; `None` when Redis is unreachable.
async fn window(cache: &Cache, key: &str, n: u64, ttl: Duration) -> Option<u64> {
    let key = cache.key(key);
    let mut conn = cache.connection();
    let (total,): (u64,) = redis::pipe()
        .incr(&key, n)
        .expire(&key, ttl.as_secs() as i64)
        .ignore()
        .query_async(&mut conn)
        .await
        .ok()?;
    Some(total)
}

fn item_kind(s: &str) -> Option<String> {
    matches!(
        s,
        "accommodation" | "activity" | "package" | "extra" | "shop_product"
    )
    .then(|| s.to_string())
}

fn slug(s: &str) -> Option<String> {
    let ok = (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    ok.then(|| s.to_string())
}

pub async fn collect(
    analytics: &Analytics,
    db: &sqlx::PgPool,
    cache: &Cache,
    ctx: Context<'_>,
    batch: Batch,
    now: DateTime<Utc>,
) -> Outcome {
    let mut out = Outcome::default();
    let received = batch.events.len().min(MAX_EVENTS) as u64;
    let settings = analytics.settings(db).await;
    if !settings.enabled || received == 0 {
        return out;
    }
    count(cache, now, "received", received).await;
    if ctx.no_analytics || (ctx.staff_session && settings.exclude_admins) {
        out.dropped = received;
        count(cache, now, "internal", received).await;
        return out;
    }

    // ---- Level, re-checked against the consent cookie -----------------------------------------
    let choice = ctx.consent_cookie.and_then(|v| consent::parse(v, now));
    let sid = batch.sid.as_deref().filter(|s| Uuid::parse_str(s).is_ok());
    let vid = ctx.visitor_cookie.filter(|s| Uuid::parse_str(s).is_ok());
    let asked_b = batch.level.as_deref() == Some("B") && sid.is_some() && vid.is_some();
    let level = consent::level(
        asked_b,
        choice.as_ref(),
        ctx.opt_out_signal,
        settings.exempt_mode,
    );
    if level == Level::None {
        out.dropped = received;
        count(cache, now, "opted_out", received).await;
        return out;
    }

    // ---- Keys and limits ----------------------------------------------------------------------
    let Some(salt) = keys::daily_salt(cache, now).await else {
        REDIS_DOWN.fetch_add(received, Ordering::Relaxed);
        out.dropped = received;
        return out;
    };
    let level_a = keys::level_a(&salt, analytics.site(), ctx.ip, ctx.user_agent);
    let (session_key, visitor_key): (Key, Option<Key>) = match (level, sid, vid) {
        (Level::B, Some(sid), Some(vid)) => (
            keys::level_b(&analytics.pepper, b"s", sid),
            Some(keys::level_b(&analytics.pepper, b"v", vid)),
        ),
        _ => (level_a, None),
    };
    let client = keys::hex(&level_a[..8]);
    let minute = now.timestamp() / 60;
    let client_n = window(
        cache,
        &format!("analytics:rl:{client}"),
        received,
        Duration::from_secs(600),
    )
    .await;
    let global_n = window(
        cache,
        &format!("analytics:rl:all:{minute}"),
        received,
        Duration::from_secs(120),
    )
    .await;
    match (client_n, global_n) {
        (Some(c), Some(g)) if c <= CLIENT_LIMIT && g <= GLOBAL_LIMIT => {}
        (Some(_), Some(_)) => {
            out.dropped = received;
            count(cache, now, "rate_limited", received).await;
            return out;
        }
        _ => {
            REDIS_DOWN.fetch_add(received, Ordering::Relaxed);
            out.dropped = received;
            return out;
        }
    }
    let burst = window(
        cache,
        &format!(
            "analytics:burst:{}:{}",
            keys::hex(&session_key[..8]),
            now.timestamp()
        ),
        received,
        Duration::from_secs(2),
    )
    .await
    .unwrap_or(0);

    // ---- Derived once per batch, then the IP and user agent are forgotten ---------------------
    let agent = ua::parse(ctx.user_agent);
    let is_bot = agent.is_bot || batch.webdriver || ctx.test_bot || burst > BURST_PER_SECOND;
    let country = ctx.ip.and_then(|ip| analytics.geo.country(ip));
    let locale = batch
        .locale
        .as_deref()
        .filter(|l| l.len() == 2 && l.bytes().all(|b| b.is_ascii_lowercase()))
        .map(str::to_string);
    let session_hex = keys::hex(&session_key);
    let visitor_hex = visitor_key.map(|k| keys::hex(&k));
    let level_char = if level == Level::B { 'B' } else { 'A' };
    let is_internal = ctx.staff_session;

    let mut stored: Vec<Stored> = Vec::new();
    let mut invalid = 0u64;
    for raw in batch.events.into_iter().take(MAX_EVENTS) {
        let Some(def) = SCHEMA.event(&raw.name) else {
            invalid += 1;
            continue;
        };
        if def.server_only {
            invalid += 1;
            continue;
        }
        // Time: the browser's clock only gives the offset from its send time.
        let offset = match (raw.t, batch.sent_at) {
            (Some(t), Some(sent)) => sent - t,
            _ => 0,
        };
        if !(-MAX_FUTURE_MS..=MAX_AGE_MS).contains(&offset) {
            invalid += 1;
            continue;
        }
        let Some((props, _dropped_props)) = def.clean_props(&raw.props) else {
            invalid += 1;
            continue;
        };
        let funnel = def.funnel(raw.funnel.as_deref());
        if !def.funnels.is_empty() && funnel.is_none() && def.funnels.len() > 1 {
            invalid += 1;
            continue;
        }
        let item_id = raw.item_id.as_deref().and_then(|s| Uuid::parse_str(s).ok());
        if def.item.as_deref() == Some("required") && item_id.is_none() {
            invalid += 1;
            continue;
        }
        let step = def.step(funnel, &props);
        let page = raw.path.as_deref().and_then(clean::path);
        let referrer = raw
            .referrer
            .as_deref()
            .filter(|r| !r.is_empty())
            .and_then(|r| clean::referrer(r, &analytics.own_hosts));
        let (utm, clicks) = page
            .as_ref()
            .map(|p| (p.utm.clone(), p.clicks))
            .unwrap_or_default();
        let channel = channel::classify(&settings.rules, referrer.as_ref(), &utm, clicks);
        let carries_item = def.item.is_some();
        stored.push(Stored {
            id: Uuid::now_v7(),
            occurred_at: now - chrono::Duration::milliseconds(offset.max(0)),
            name: def.name.clone(),
            level: level_char,
            session_key: session_hex.clone(),
            visitor_key: visitor_hex.clone(),
            funnel: funnel.map(|f: Funnel| f.as_str().to_string()),
            step,
            route_name: raw
                .route_name
                .as_deref()
                .and_then(|r| super::schema::PropType::Route.clean(&Value::from(r)))
                .and_then(|v| v.as_str().map(str::to_string)),
            path: page.map(|p| p.path),
            locale: locale.clone(),
            country: country.clone(),
            device_class: agent.device_class.to_string(),
            browser_family: agent.browser_family.to_string(),
            os_family: agent.os_family.to_string(),
            referrer_domain: referrer.map(|r| r.host),
            channel: channel.as_str().to_string(),
            utm_source: utm.source,
            utm_medium: utm.medium,
            utm_campaign: utm.campaign,
            utm_content: utm.content,
            utm_term: utm.term,
            item_id: item_id.filter(|_| carries_item),
            item_kind: raw
                .item_kind
                .as_deref()
                .filter(|_| carries_item)
                .and_then(item_kind),
            item_category: raw
                .item_category
                .as_deref()
                .filter(|_| carries_item)
                .and_then(slug),
            value_minor: raw.value_minor.filter(|v| (0..=10_000_000_000).contains(v)),
            currency: raw
                .currency
                .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase())),
            props: Value::Object(props),
            is_bot,
            is_internal,
        });
    }
    out.invalid = invalid;
    count(cache, now, "invalid", invalid).await;
    if is_bot {
        count(cache, now, "bot", stored.len() as u64).await;
    }
    out.stored = push(cache, &stored).await;
    out.dropped = stored.len() as u64 - out.stored;
    count(cache, now, "queued", out.stored).await;
    out
}

/// Adds events to the stream; returns how many were queued.
pub async fn push(cache: &Cache, events: &[Stored]) -> u64 {
    if events.is_empty() {
        return 0;
    }
    let key = cache.key(STREAM);
    let mut pipe = redis::pipe();
    for e in events {
        let Ok(json) = serde_json::to_string(e) else {
            continue;
        };
        pipe.xadd_maxlen(
            &key,
            redis::streams::StreamMaxlen::Approx(STREAM_MAXLEN),
            "*",
            &[("e", json)],
        )
        .ignore();
    }
    let mut conn = cache.connection();
    match pipe.query_async::<()>(&mut conn).await {
        Ok(()) => events.len() as u64,
        Err(e) => {
            tracing::warn!(error = %e, "analytics: event stream unavailable, events dropped");
            REDIS_DOWN.fetch_add(events.len() as u64, Ordering::Relaxed);
            0
        }
    }
}

/// Today's counters (`received`, `queued`, `invalid`, `rate_limited`, `bot`, `internal`,
/// `opted_out`, `written`), plus `redis_down` from this process.
pub async fn metrics(cache: &Cache, now: DateTime<Utc>) -> std::collections::BTreeMap<String, u64> {
    let mut conn = cache.connection();
    let mut m: std::collections::BTreeMap<String, u64> = conn
        .hgetall(metrics_key(cache, now))
        .await
        .unwrap_or_default();
    m.insert("redis_down".into(), REDIS_DOWN.load(Ordering::Relaxed));
    m
}

/// Who is measured, for a conversion recorded later by the server (checkout): the same level
/// and session rules as a browser batch, reduced the same way (no IP, no user agent kept).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Visit {
    pub level: char,
    pub session_key: String,
    pub visitor_key: Option<String>,
    pub device_class: String,
    pub browser_family: String,
    pub os_family: String,
    pub country: Option<String>,
    pub locale: Option<String>,
    pub is_bot: bool,
    pub is_internal: bool,
}

/// `None` when nothing may be measured (disabled, opted out, staff, Redis down).
#[allow(clippy::too_many_arguments)]
pub async fn visit(
    analytics: &Analytics,
    db: &sqlx::PgPool,
    cache: &Cache,
    ctx: &Context<'_>,
    asked_level: Option<&str>,
    sid: Option<&str>,
    locale: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Visit> {
    let settings = analytics.settings(db).await;
    if !settings.enabled || ctx.no_analytics || (ctx.staff_session && settings.exclude_admins) {
        return None;
    }
    let choice = ctx.consent_cookie.and_then(|v| consent::parse(v, now));
    let sid = sid.filter(|s| Uuid::parse_str(s).is_ok());
    let vid = ctx.visitor_cookie.filter(|s| Uuid::parse_str(s).is_ok());
    let asked_b = asked_level == Some("B") && sid.is_some() && vid.is_some();
    let level = consent::level(
        asked_b,
        choice.as_ref(),
        ctx.opt_out_signal,
        settings.exempt_mode,
    );
    let (session_key, visitor_key) = match (level, sid, vid) {
        (Level::None, _, _) => return None,
        (Level::B, Some(sid), Some(vid)) => (
            keys::level_b(&analytics.pepper, b"s", sid),
            Some(keys::level_b(&analytics.pepper, b"v", vid)),
        ),
        _ => {
            let salt = keys::daily_salt(cache, now).await?;
            (
                keys::level_a(&salt, analytics.site(), ctx.ip, ctx.user_agent),
                None,
            )
        }
    };
    let agent = ua::parse(ctx.user_agent);
    Some(Visit {
        level: if level == Level::B { 'B' } else { 'A' },
        session_key: keys::hex(&session_key),
        visitor_key: visitor_key.map(|k| keys::hex(&k)),
        device_class: agent.device_class.to_string(),
        browser_family: agent.browser_family.to_string(),
        os_family: agent.os_family.to_string(),
        country: ctx.ip.and_then(|ip| analytics.geo.country(ip)),
        locale: locale
            .filter(|l| l.len() == 2 && l.bytes().all(|b| b.is_ascii_lowercase()))
            .map(str::to_string),
        is_bot: agent.is_bot || ctx.test_bot,
        is_internal: ctx.staff_session,
    })
}
