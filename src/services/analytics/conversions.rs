//! Server-side conversions, the source of truth for step 4 ("Payé"): a browser cannot be trusted
//! with payments (blockers, closed tabs, slow webhooks).
//!
//! 1. At checkout the API keeps the visitor's measurement context ([`Visit`]: level, session and
//!    visitor hashes, device, country) in Redis only, under the new booking or order, for the
//!    hold plus 24 hours. Nothing of it is written to the booking or order row.
//! 2. When the booking is confirmed (paid, deposit paid, or confirmed at once) or sent as a
//!    request, or the order is paid or placed unpaid, the outbox handler schedules the
//!    conversion a minute later ([`DELAY`]: the browser sends its events in batches, and the
//!    session's source and bot flag are read from them). [`run_due`] (job, every 15 s) then
//!    takes that entry (read and deleted in one step: a replayed webhook records nothing more)
//!    and writes one event: funnel, products, value, payment family, stay length and party.
//!    Never a booking, order or customer id, an email or a reference.
//! 3. For Level B only, a small attribution snapshot (channel, source, medium, campaign, landing
//!    route, first-touch channel, device, locale; no visitor or session id) is written on the
//!    booking or order, so revenue by channel is read from the business tables.

use std::time::Duration;

use chrono::{DateTime, Datelike, Utc};
use redis::AsyncCommands;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    collector::{Stored, Visit},
    ingest,
};
use crate::infra::cache::Cache;

/// What the browser adds to its checkout request (`analytics` field).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FunnelBody {
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub sid: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Booking,
    Order,
}

impl Kind {
    fn key(self, cache: &Cache, id: Uuid) -> String {
        let k = match self {
            Self::Booking => "booking",
            Self::Order => "order",
        };
        cache.key(&format!("analytics:checkout:{k}:{id}"))
    }
}

/// Keeps the context until the conversion (`ttl`: the hold plus 24 hours). `None` (not measured:
/// refused, opted out, staff) is kept too, as a marker, so the conversion is skipped at once
/// instead of waiting for a context that will never come.
pub async fn remember(cache: &Cache, kind: Kind, id: Uuid, visit: Option<&Visit>, ttl: Duration) {
    let value = match visit {
        Some(v) => match serde_json::to_string(v) {
            Ok(json) => json,
            Err(_) => return,
        },
        None => NOT_MEASURED.to_string(),
    };
    let mut conn = cache.connection();
    let r: redis::RedisResult<()> = conn
        .set_ex(kind.key(cache, id), value, ttl.as_secs().max(60))
        .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "analytics: checkout context not kept");
    }
}

const NOT_MEASURED: &str = "-";

/// Read and delete in one step: only one conversion per checkout, whatever the retries.
/// `None`: already taken; `Some(None)`: the checkout was not measured.
async fn take(cache: &Cache, kind: Kind, id: Uuid) -> Option<Option<Visit>> {
    let mut conn = cache.connection();
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(kind.key(cache, id))
        .query_async(&mut conn)
        .await
        .ok()?;
    let raw = raw?;
    Some(
        (raw != NOT_MEASURED)
            .then(|| serde_json::from_str(&raw).ok())
            .flatten(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The event was written.
    Recorded,
    /// Not measured (refused, staff, phone or admin booking...) or already recorded.
    Nothing,
    /// Not converted yet (awaiting payment): the context stays.
    NotYet,
}

/// How long after the business event the conversion is recorded.
pub const DELAY: chrono::Duration = chrono::Duration::seconds(60);

fn due_key(cache: &Cache) -> String {
    cache.key("analytics:conversions:due")
}

fn member(kind: Kind, id: Uuid) -> String {
    match kind {
        Kind::Booking => format!("booking:{id}"),
        Kind::Order => format!("order:{id}"),
    }
}

/// Schedules the conversion check of a booking or order (`at` + [`DELAY`]). A second business
/// event of the same booking before then changes nothing (one check, at the earliest time).
pub async fn schedule(
    cache: &Cache,
    kind: Kind,
    id: Uuid,
    at: DateTime<Utc>,
) -> redis::RedisResult<()> {
    let mut conn = cache.connection();
    redis::cmd("ZADD")
        .arg(due_key(cache))
        .arg("NX")
        .arg((at + DELAY).timestamp_millis())
        .arg(member(kind, id))
        .query_async(&mut conn)
        .await
}

/// Records the conversions due at `now` (job). Each entry is claimed by removing it, so two API
/// instances never record the same one. Returns how many were recorded.
pub async fn run_due(db: &PgPool, cache: &Cache, now: DateTime<Utc>) -> anyhow::Result<usize> {
    let mut conn = cache.connection();
    let due: Vec<(String, i64)> = redis::cmd("ZRANGEBYSCORE")
        .arg(due_key(cache))
        .arg("-inf")
        .arg(now.timestamp_millis())
        .arg("WITHSCORES")
        .arg("LIMIT")
        .arg(0)
        .arg(200)
        .query_async(&mut conn)
        .await?;
    let mut recorded = 0;
    for (entry, score) in due {
        let claimed: i64 = conn.zrem(due_key(cache), &entry).await?;
        if claimed == 0 {
            continue;
        }
        let Some((kind, id)) = entry
            .split_once(':')
            .and_then(|(k, id)| Some((k, Uuid::parse_str(id).ok()?)))
        else {
            continue;
        };
        // When it happened: the business event, not this check.
        let at = DateTime::from_timestamp_millis(score).map_or(now, |t| t - DELAY);
        let outcome = match kind {
            "booking" => booking(db, cache, id, at).await,
            _ => order(db, cache, id, at).await,
        };
        match outcome {
            Ok(Outcome::Recorded) => recorded += 1,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "analytics: conversion not recorded, retried in a minute");
                let _: redis::RedisResult<()> = redis::cmd("ZADD")
                    .arg(due_key(cache))
                    .arg((now + DELAY).timestamp_millis())
                    .arg(&entry)
                    .query_async(&mut conn)
                    .await;
            }
        }
    }
    Ok(recorded)
}

/// The session's first event (its source) and the visitor's very first (first touch).
#[derive(Debug, Default, sqlx::FromRow)]
struct Source {
    channel: String,
    utm_source: Option<String>,
    utm_medium: Option<String>,
    utm_campaign: Option<String>,
    referrer_domain: Option<String>,
    route_name: Option<String>,
}

async fn session_source(db: &PgPool, session_key: &[u8]) -> Option<Source> {
    sqlx::query_as(
        "SELECT channel, utm_source, utm_medium, utm_campaign, referrer_domain, route_name
         FROM analytics_events WHERE session_key = $1 ORDER BY occurred_at LIMIT 1",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
}

async fn first_touch(db: &PgPool, visitor_key: &[u8]) -> Option<String> {
    sqlx::query_scalar(
        "SELECT channel FROM analytics_events WHERE visitor_key = $1 ORDER BY occurred_at LIMIT 1",
    )
    .bind(visitor_key)
    .fetch_optional(db)
    .await
    .ok()
    .flatten()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

struct Conversion {
    name: &'static str,
    funnel: &'static str,
    item_id: Option<Uuid>,
    item_kind: Option<String>,
    value_minor: i64,
    currency: String,
    props: Map<String, Value>,
}

/// Writes the event, and the Level B attribution snapshot through `attribute`.
async fn write(
    db: &PgPool,
    visit: &Visit,
    c: Conversion,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<Value>> {
    let session_key = unhex(&visit.session_key);
    // A browser flagged as automated (navigator.webdriver, bursts) makes its checkout a bot's too.
    let session_bot: bool = sqlx::query_scalar(
        "SELECT coalesce(bool_or(is_bot), false) FROM analytics_events WHERE session_key = $1",
    )
    .bind(&session_key)
    .fetch_one(db)
    .await
    .unwrap_or(false);
    let source = session_source(db, &session_key).await.unwrap_or(Source {
        channel: "direct".into(),
        ..Default::default()
    });
    let event = Stored {
        id: Uuid::now_v7(),
        occurred_at: now,
        name: c.name.into(),
        level: visit.level,
        session_key: visit.session_key.clone(),
        visitor_key: visit.visitor_key.clone(),
        funnel: Some(c.funnel.into()),
        step: Some(4),
        route_name: None,
        path: None,
        locale: visit.locale.clone(),
        country: visit.country.clone(),
        device_class: visit.device_class.clone(),
        browser_family: visit.browser_family.clone(),
        os_family: visit.os_family.clone(),
        referrer_domain: source.referrer_domain.clone(),
        channel: source.channel.clone(),
        utm_source: source.utm_source.clone(),
        utm_medium: source.utm_medium.clone(),
        utm_campaign: source.utm_campaign.clone(),
        utm_content: None,
        utm_term: None,
        item_id: c.item_id,
        item_kind: c.item_kind,
        item_category: None,
        value_minor: Some(c.value_minor),
        currency: Some(c.currency),
        props: Value::Object(c.props),
        is_bot: visit.is_bot || session_bot,
        is_internal: visit.is_internal,
    };
    ingest::insert(db, &[event]).await?;
    let Some(visitor) = visit.visitor_key.as_deref().filter(|_| visit.level == 'B') else {
        return Ok(None);
    };
    let first = first_touch(db, &unhex(visitor))
        .await
        .unwrap_or_else(|| source.channel.clone());
    Ok(Some(json!({
        "channel": source.channel,
        "source": source.utm_source.or(source.referrer_domain),
        "medium": source.utm_medium,
        "campaign": source.utm_campaign,
        "landing_page_route": source.route_name,
        "first_touch_channel": first,
        "device_class": visit.device_class,
        "locale": visit.locale,
    })))
}

#[derive(sqlx::FromRow)]
struct BookingFacts {
    status: String,
    currency: String,
    total_minor: i64,
    amount_paid_minor: i64,
    arrival_date: Option<chrono::NaiveDate>,
    departure_date: Option<chrono::NaiveDate>,
    adults: i16,
    children: i16,
    infants: i16,
    created_at: DateTime<Utc>,
    provider: Option<String>,
}

/// A booking was created or confirmed (outbox `booking.created` / `booking.confirmed`).
pub async fn booking(
    db: &PgPool,
    cache: &Cache,
    booking_id: Uuid,
    now: DateTime<Utc>,
) -> anyhow::Result<Outcome> {
    let Some(b): Option<BookingFacts> = sqlx::query_as(
        "SELECT b.status, b.currency::text AS currency, b.total_minor, b.amount_paid_minor,
                b.arrival_date, b.departure_date, b.adults, b.children, b.infants, b.created_at,
                (SELECT p.provider FROM payments p WHERE p.booking_id = b.id AND p.status = 'succeeded'
                 ORDER BY p.created_at DESC LIMIT 1) AS provider
         FROM bookings b WHERE b.id = $1",
    )
    .bind(booking_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(Outcome::Nothing);
    };
    let name = match b.status.as_str() {
        "pending" => "booking_request_submitted",
        "confirmed" | "checked_in" | "completed" => "purchase",
        "awaiting_payment" | "draft" => return Ok(Outcome::NotYet),
        _ => return Ok(Outcome::Nothing),
    };
    let Some(taken) = take(cache, Kind::Booking, booking_id).await else {
        return Ok(Outcome::Nothing); // never measured here (admin, phone), or already recorded
    };
    let Some(visit) = taken else {
        return Ok(Outcome::Nothing); // not measured
    };
    let items: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT product_id, product_kind FROM booking_items WHERE booking_id = $1 ORDER BY created_at, id",
    )
    .bind(booking_id)
    .fetch_all(db)
    .await?;
    // The product the trip was booked for: the first stay, activity or package (not an extra).
    let main = items.iter().find(|(_, k)| k != "extra").or(items.first());
    let mut kinds: Vec<&str> = items.iter().map(|(_, k)| k.as_str()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let mut props = Map::new();
    props.insert("items_count".into(), json!(items.len()));
    props.insert("item_kinds".into(), json!(kinds.join(" ")));
    let party = i64::from(b.adults) + i64::from(b.children) + i64::from(b.infants);
    props.insert("party_size".into(), json!(party));
    props.insert("party_adults".into(), json!(b.adults));
    props.insert(
        "party_children".into(),
        json!(i64::from(b.children) + i64::from(b.infants)),
    );
    if let Some(arrival) = b.arrival_date {
        props.insert("arrival_date".into(), json!(arrival.to_string()));
        props.insert(
            "arrival_weekday".into(),
            json!(arrival.weekday().number_from_monday()),
        );
        let lead = (arrival - crate::camp_time::today(b.created_at)).num_days();
        props.insert("lead_time_days".into(), json!(lead.max(0)));
        if let Some(departure) = b.departure_date {
            props.insert(
                "nights".into(),
                json!((departure - arrival).num_days().max(0)),
            );
        }
    }
    if name == "purchase" {
        let payment = b.provider.clone().unwrap_or_else(|| "on_site".into());
        props.insert("payment_type".into(), json!(payment));
        if b.amount_paid_minor > 0 && b.amount_paid_minor < b.total_minor {
            props.insert("deposit_minor".into(), json!(b.amount_paid_minor));
        }
    }
    let conversion = Conversion {
        name,
        funnel: "booking",
        item_id: main.map(|m| m.0),
        item_kind: main.map(|m| m.1.clone()),
        value_minor: b.total_minor,
        currency: b.currency,
        props,
    };
    if let Some(attribution) = write(db, &visit, conversion, now).await? {
        sqlx::query("UPDATE bookings SET attribution = $2 WHERE id = $1")
            .bind(booking_id)
            .bind(attribution)
            .execute(db)
            .await?;
    }
    Ok(Outcome::Recorded)
}

#[derive(sqlx::FromRow)]
struct OrderFacts {
    payment_status: String,
    payment_method: Option<String>,
    currency: String,
    total_minor: i64,
}

/// An order was placed unpaid or paid (outbox `order.placed` / `order.paid`).
pub async fn order(
    db: &PgPool,
    cache: &Cache,
    order_id: Uuid,
    now: DateTime<Utc>,
) -> anyhow::Result<Outcome> {
    let Some(o): Option<OrderFacts> = sqlx::query_as(
        "SELECT payment_status, payment_method, currency::text AS currency, total_minor
         FROM orders WHERE id = $1",
    )
    .bind(order_id)
    .fetch_optional(db)
    .await?
    else {
        return Ok(Outcome::Nothing);
    };
    let paid = matches!(
        o.payment_status.as_str(),
        "paid" | "partially_refunded" | "refunded"
    );
    let offline = o.payment_method.as_deref() != Some("stripe");
    let name = if paid && !offline {
        "purchase"
    } else if offline || o.total_minor == 0 {
        "order_placed"
    } else {
        return Ok(Outcome::NotYet);
    };
    let Some(taken) = take(cache, Kind::Order, order_id).await else {
        return Ok(Outcome::Nothing); // never measured here (admin, phone), or already recorded
    };
    let Some(visit) = taken else {
        return Ok(Outcome::Nothing); // not measured
    };
    let items: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT product_id, quantity FROM order_items WHERE order_id = $1 ORDER BY id",
    )
    .bind(order_id)
    .fetch_all(db)
    .await?;
    let mut props = Map::new();
    props.insert(
        "items_count".into(),
        json!(items.iter().map(|i| i64::from(i.1)).sum::<i64>()),
    );
    props.insert(
        "payment_type".into(),
        json!(o.payment_method.clone().unwrap_or_else(|| "free".into())),
    );
    let single = (items.len() == 1).then(|| items[0].0);
    let conversion = Conversion {
        name,
        funnel: "shop",
        item_id: single,
        item_kind: single.map(|_| "shop_product".to_string()),
        value_minor: o.total_minor,
        currency: o.currency,
        props,
    };
    if let Some(attribution) = write(db, &visit, conversion, now).await? {
        sqlx::query("UPDATE orders SET attribution = $2 WHERE id = $1")
            .bind(order_id)
            .bind(attribution)
            .execute(db)
            .await?;
    }
    Ok(Outcome::Recorded)
}

// ---- Outbox handler ----------------------------------------------------------------------------

use async_trait::async_trait;

use crate::{
    db::operations::OutboxEvent,
    worker::handler::{HandlerError, OutboxHandler},
};

/// Schedules the conversion check ([`schedule`]); [`run_due`] records it.
pub struct ConversionHandler {
    cache: Cache,
}

impl ConversionHandler {
    pub fn new(cache: Cache) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl OutboxHandler for ConversionHandler {
    fn name(&self) -> &'static str {
        "analytics conversions"
    }

    fn event_types(&self) -> &'static [&'static str] {
        &[
            crate::services::outbox::types::BOOKING_CREATED,
            crate::services::outbox::types::BOOKING_CONFIRMED,
            crate::services::shop::events::types::ORDER_PLACED,
            crate::services::shop::events::types::ORDER_PAID,
        ]
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<(), HandlerError> {
        let Ok(id) = Uuid::parse_str(&event.aggregate_id) else {
            return Ok(());
        };
        let kind = if event.event_type.starts_with("booking.") {
            Kind::Booking
        } else {
            Kind::Order
        };
        schedule(&self.cache, kind, id, Utc::now())
            .await
            .map_err(|e| HandlerError::Retry(e.into()))
    }
}
