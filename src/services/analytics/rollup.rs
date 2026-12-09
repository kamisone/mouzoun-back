//! Roll-ups: the raw events of one Casablanca day → `analytics_sessions` and the four daily
//! tables, replaced as a whole in one transaction (idempotent: run twice, same rows). Every
//! 5 minutes for today (and yesterday until 03:00), then once more at 03:00 for yesterday so
//! late events (beacons, the conversions recorded a minute after payment) are folded in.
//!
//! The funnel maths are pure functions over a session's events (`outcome`), unit tested:
//!
//! - **closed funnel**: step n counts only once step n-1 was reached earlier in the same
//!   session (in order); **open funnel**: each step on its own;
//! - three grains: the whole session, the session for one kind of product, one product. An
//!   event without a product (the shop checkout, a multi-line order) applies to every product
//!   of the session; the value of a conversion goes to a product only when it names it;
//! - step 4 is split into paid (`purchase`) and request (`booking_request_submitted`,
//!   `order_placed`);
//! - drop-off reasons: the sessions that reached step n and not n+1, with the reasons seen
//!   after step n (gap 1→2 of the booking funnel: the availability answers, or `no_dates`; gap
//!   3→4: `hold_expired`, `payment_failed:<code>`; every gap: `checkout_error` codes and
//!   `promo_invalid`; nothing seen: `no_error`).
//!
//! Bot and internal sessions are kept in `analytics_sessions` (flagged) and left out of every
//! daily table.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use crate::camp_time;

pub const FUNNELS: [&str; 2] = ["booking", "shop"];

/// One raw event, as the roll-up reads it.
#[derive(Debug, Clone, FromRow, Default)]
pub struct Ev {
    pub session_key: Vec<u8>,
    pub occurred_at: DateTime<Utc>,
    pub name: String,
    pub level: String,
    pub visitor_key: Option<Vec<u8>>,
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
    pub item_id: Option<Uuid>,
    pub item_kind: Option<String>,
    pub item_category: Option<String>,
    pub value_minor: Option<i64>,
    pub props: Value,
    pub is_bot: bool,
    pub is_internal: bool,
}

impl Ev {
    fn prop_str(&self, k: &str) -> Option<&str> {
        self.props.get(k).and_then(Value::as_str)
    }
    fn prop_i64(&self, k: &str) -> Option<i64> {
        self.props.get(k).and_then(Value::as_i64)
    }
    fn prop_bool(&self, k: &str) -> Option<bool> {
        self.props.get(k).and_then(Value::as_bool)
    }
}

/// Which events of the funnel count for a grain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grain<'a> {
    Session,
    Kind(&'a str),
    Item(Uuid),
}

impl Grain<'_> {
    fn applies(self, e: &Ev) -> bool {
        match self {
            Grain::Session => true,
            Grain::Kind(k) => e.item_id.is_none() || e.item_kind.as_deref() == Some(k),
            Grain::Item(id) => e.item_id.is_none_or(|i| i == id),
        }
    }
    /// The conversion's value counts for this grain.
    fn owns_value(self, e: &Ev) -> bool {
        match self {
            Grain::Session => true,
            Grain::Kind(k) => e.item_kind.as_deref() == Some(k) || e.item_id.is_none(),
            Grain::Item(id) => e.item_id == Some(id),
        }
    }
}

/// What one session did in one funnel, at one grain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Closed funnel: when each step was reached (in order).
    pub reached: [Option<DateTime<Utc>>; 4],
    /// Open funnel: each step on its own.
    pub open: [bool; 4],
    pub paid: bool,
    pub request: bool,
    pub value_minor: i64,
    /// `(gap, reasons)`: reached step `gap` and not `gap + 1`.
    pub dropoff: Option<(i16, BTreeSet<String>)>,
    /// Availability answers up to the first available one (booking, step 2 reached).
    pub date_searches: Option<i16>,
}

impl Outcome {
    pub fn closed_step(&self) -> i16 {
        self.reached.iter().take_while(|r| r.is_some()).count() as i16
    }
    pub fn any(&self) -> bool {
        self.open.iter().any(|o| *o)
    }
    /// Seconds from step n to n+1 (n = 1..3), closed funnel.
    pub fn seconds(&self, n: usize) -> Option<i32> {
        let (a, b) = (
            self.reached.get(n - 1)?.as_ref()?,
            self.reached.get(n)?.as_ref()?,
        );
        i32::try_from((*b - *a).num_seconds()).ok()
    }
}

const PAID: &str = "purchase";

/// The funnel of one session (its events in time order) at one grain.
pub fn outcome(events: &[&Ev], funnel: &str, grain: Grain) -> Outcome {
    let mut o = Outcome::default();
    let mine: Vec<&Ev> = events
        .iter()
        .copied()
        .filter(|e| e.funnel.as_deref() == Some(funnel) && grain.applies(e))
        .collect();
    let mut at = 0usize;
    let mut searches: i16 = 0;
    for e in &mine {
        if let Some(step) = e.step.filter(|s| (1..=4).contains(s)) {
            o.open[step as usize - 1] = true;
            if step as usize == at + 1 {
                o.reached[at] = Some(e.occurred_at);
                at += 1;
                if at == 4 {
                    o.paid = e.name == PAID;
                }
            }
        }
        if funnel == "booking" && e.name == "availability_result" && o.date_searches.is_none() {
            searches = searches.saturating_add(1);
            if e.prop_bool("available") == Some(true) {
                o.date_searches = Some(searches);
            }
        }
    }
    if at == 4 {
        // Several conversions after the checkout (a booking, then another): all counted.
        let t3 = o.reached[2].unwrap_or_default();
        o.paid = mine
            .iter()
            .any(|e| e.step == Some(4) && e.occurred_at >= t3 && e.name == PAID);
        o.request = !o.paid;
        // Revenue: payments and placed orders; a booking request is not revenue yet.
        o.value_minor = mine
            .iter()
            .filter(|e| e.step == Some(4) && e.occurred_at >= t3 && grain.owns_value(e))
            .filter(|e| e.name != "booking_request_submitted")
            .filter_map(|e| e.value_minor)
            .sum();
    } else if at >= 1 {
        o.dropoff = Some((
            at as i16,
            reasons(&mine, funnel, at, o.reached[at - 1].unwrap_or_default()),
        ));
    }
    o
}

fn reasons(events: &[&Ev], funnel: &str, gap: usize, since: DateTime<Utc>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut chose_dates = false;
    for e in events.iter().filter(|e| e.occurred_at >= since) {
        match e.name.as_str() {
            "select_dates" | "select_slot" => chose_dates = true,
            "availability_result" if gap == 1 && funnel == "booking" => {
                chose_dates = true;
                if e.prop_bool("available") == Some(false) {
                    out.insert(e.prop_str("reason").unwrap_or("unavailable").to_string());
                }
            }
            "checkout_error" => {
                out.insert(e.prop_str("error_code").unwrap_or("error").to_string());
            }
            "apply_promo" if e.prop_bool("valid") == Some(false) => {
                out.insert("promo_invalid".to_string());
            }
            "hold_expired" if gap == 3 => {
                out.insert("hold_expired".to_string());
            }
            "payment_failed" if gap == 3 => {
                out.insert(format!(
                    "payment_failed:{}",
                    e.prop_str("error_code").unwrap_or("unknown")
                ));
            }
            _ => {}
        }
    }
    if out.is_empty() {
        out.insert(
            if gap == 1 && funnel == "booking" && !chose_dates {
                "no_dates"
            } else {
                "no_error"
            }
            .to_string(),
        );
    }
    out
}

/// The products (and their kind and category) a session touched in a funnel.
fn items<'a>(events: &[&'a Ev], funnel: &str) -> BTreeMap<Uuid, (&'a str, &'a str)> {
    let mut out = BTreeMap::new();
    for e in events
        .iter()
        .filter(|e| e.funnel.as_deref() == Some(funnel))
    {
        if let Some(id) = e.item_id {
            let entry = out.entry(id).or_insert(("", ""));
            if entry.0.is_empty() {
                entry.0 = e.item_kind.as_deref().unwrap_or("");
            }
            if entry.1.is_empty() {
                entry.1 = e.item_category.as_deref().unwrap_or("");
            }
        }
    }
    out
}

/// One row of `analytics_sessions`.
#[derive(Debug, Clone, Default)]
pub struct Session {
    pub session_key: Vec<u8>,
    pub level: String,
    pub visitor_key: Option<Vec<u8>>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub landing_route: Option<String>,
    pub landing_path: Option<String>,
    pub exit_route: Option<String>,
    pub channel: String,
    pub referrer_domain: Option<String>,
    pub utm_source: Option<String>,
    pub utm_medium: Option<String>,
    pub utm_campaign: Option<String>,
    pub device_class: String,
    pub browser_family: String,
    pub os_family: String,
    pub country: Option<String>,
    pub locale: Option<String>,
    pub page_views: i32,
    pub events: i32,
    pub booking: Outcome,
    pub shop: Outcome,
    pub is_bot: bool,
    pub is_internal: bool,
}

impl Session {
    /// The traffic source: the campaign's source, else the referring site.
    pub fn source(&self) -> &str {
        self.utm_source
            .as_deref()
            .or(self.referrer_domain.as_deref())
            .unwrap_or("")
    }
    pub fn counted(&self) -> bool {
        !self.is_bot && !self.is_internal
    }
}

/// Builds the session from its events (time order). The source comes from the first event.
pub fn session(events: &[&Ev]) -> Option<Session> {
    let first = *events.first()?;
    let last = *events.last()?;
    let landing = events
        .iter()
        .find(|e| e.name == "page_view")
        .copied()
        .unwrap_or(first);
    Some(Session {
        session_key: first.session_key.clone(),
        level: if events.iter().any(|e| e.level == "B") {
            "B"
        } else {
            "A"
        }
        .to_string(),
        visitor_key: events.iter().find_map(|e| e.visitor_key.clone()),
        started_at: first.occurred_at,
        ended_at: last.occurred_at,
        landing_route: landing.route_name.clone(),
        landing_path: landing.path.clone(),
        exit_route: events.iter().rev().find_map(|e| e.route_name.clone()),
        channel: first.channel.clone(),
        referrer_domain: first.referrer_domain.clone(),
        utm_source: first.utm_source.clone(),
        utm_medium: first.utm_medium.clone(),
        utm_campaign: first.utm_campaign.clone(),
        device_class: first.device_class.clone(),
        browser_family: first.browser_family.clone(),
        os_family: first.os_family.clone(),
        country: events.iter().find_map(|e| e.country.clone()),
        locale: events.iter().find_map(|e| e.locale.clone()),
        page_views: events.iter().filter(|e| e.name == "page_view").count() as i32,
        events: events.len() as i32,
        booking: outcome(events, "booking", Grain::Session),
        shop: outcome(events, "shop", Grain::Session),
        is_bot: events.iter().any(|e| e.is_bot),
        is_internal: events.iter().any(|e| e.is_internal),
    })
}

/// The dimensions shared by the daily funnel and drop-off rows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Dims {
    pub funnel: &'static str,
    pub item_id: Option<Uuid>,
    pub item_kind: String,
    pub item_category: String,
    pub channel: String,
    pub source: String,
    pub medium: String,
    pub campaign: String,
    pub device_class: String,
    pub country: String,
    pub locale: String,
    pub level: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunnelCounts {
    pub closed: [i32; 4],
    pub open: [i32; 4],
    pub paid: i32,
    pub requests: i32,
    pub value_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrafficDims {
    pub level: String,
    pub channel: String,
    pub source: String,
    pub medium: String,
    pub campaign: String,
    pub device_class: String,
    pub country: String,
    pub locale: String,
    pub landing_route: String,
}

#[derive(Debug, Clone, Default)]
pub struct TrafficCounts {
    pub sessions: i32,
    pub visitors: HashSet<Vec<u8>>,
    pub returning: HashSet<Vec<u8>>,
    pub page_views: i32,
    pub bounces: i32,
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DemandDims {
    pub arrival_date: NaiveDate,
    pub nights: i16,
    pub party_size: i16,
    pub item_id: Option<Uuid>,
    pub item_kind: String,
    pub available: bool,
    pub reason: String,
}

/// Everything one day produces.
#[derive(Debug, Default)]
pub struct Day {
    pub sessions: Vec<Session>,
    pub funnel: BTreeMap<Dims, FunnelCounts>,
    pub dropoff: BTreeMap<(Dims, i16, String), i32>,
    pub traffic: BTreeMap<TrafficDims, TrafficCounts>,
    pub demand: BTreeMap<DemandDims, (i32, i32)>,
}

fn small(n: Option<i64>) -> i16 {
    n.and_then(|v| i16::try_from(v).ok()).unwrap_or(0)
}

/// The day's figures from its events (sorted by session, then time). `returning`: the
/// visitors already seen before (Level B).
pub fn build(events: &[Ev], returning: &HashSet<Vec<u8>>) -> Day {
    let mut day = Day::default();
    let mut by_session: Vec<Vec<&Ev>> = vec![];
    for e in events {
        match by_session.last_mut() {
            Some(s) if s[0].session_key == e.session_key => s.push(e),
            _ => by_session.push(vec![e]),
        }
    }
    for evs in &mut by_session {
        evs.sort_by_key(|e| e.occurred_at);
        let Some(s) = session(evs) else { continue };
        if s.counted() {
            add(&mut day, &s, evs, returning);
        }
        day.sessions.push(s);
    }
    day
}

fn add(day: &mut Day, s: &Session, evs: &[&Ev], returning: &HashSet<Vec<u8>>) {
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    // Traffic.
    let t = day
        .traffic
        .entry(TrafficDims {
            level: s.level.clone(),
            channel: s.channel.clone(),
            source: s.source().to_string(),
            medium: text(&s.utm_medium),
            campaign: text(&s.utm_campaign),
            device_class: s.device_class.clone(),
            country: text(&s.country),
            locale: text(&s.locale),
            landing_route: text(&s.landing_route),
        })
        .or_default();
    t.sessions += 1;
    if let Some(v) = &s.visitor_key {
        t.visitors.insert(v.clone());
        if returning.contains(v) {
            t.returning.insert(v.clone());
        }
    }
    t.page_views += s.page_views;
    if s.page_views <= 1 && s.events <= 1 {
        t.bounces += 1;
    }
    t.duration_seconds += (s.ended_at - s.started_at).num_seconds().max(0);

    // Funnels, at the three grains.
    for funnel in FUNNELS {
        let base = Dims {
            funnel,
            item_id: None,
            item_kind: String::new(),
            item_category: String::new(),
            channel: s.channel.clone(),
            source: s.source().to_string(),
            medium: text(&s.utm_medium),
            campaign: text(&s.utm_campaign),
            device_class: s.device_class.clone(),
            country: text(&s.country),
            locale: text(&s.locale),
            level: s.level.clone(),
        };
        let products = items(evs, funnel);
        let kinds: BTreeSet<&str> = products
            .values()
            .map(|(k, _)| *k)
            .filter(|k| !k.is_empty())
            .collect();
        let mut grains: Vec<(Dims, Outcome)> =
            vec![(base.clone(), outcome(evs, funnel, Grain::Session))];
        for kind in kinds {
            grains.push((
                Dims {
                    item_kind: kind.to_string(),
                    ..base.clone()
                },
                outcome(evs, funnel, Grain::Kind(kind)),
            ));
        }
        for (id, (kind, category)) in &products {
            grains.push((
                Dims {
                    item_id: Some(*id),
                    item_kind: kind.to_string(),
                    item_category: category.to_string(),
                    ..base.clone()
                },
                outcome(evs, funnel, Grain::Item(*id)),
            ));
        }
        for (dims, o) in grains {
            if !o.any() {
                continue;
            }
            if let Some((gap, reasons)) = &o.dropoff {
                for r in reasons {
                    *day.dropoff
                        .entry((dims.clone(), *gap, r.clone()))
                        .or_default() += 1;
                }
            }
            let c = day.funnel.entry(dims).or_default();
            let closed = o.closed_step() as usize;
            for i in 0..4 {
                c.closed[i] += i32::from(i < closed);
                c.open[i] += i32::from(o.open[i]);
            }
            c.paid += i32::from(o.paid);
            c.requests += i32::from(o.request);
            c.value_minor += o.value_minor;
        }
    }

    // Look-to-book: each availability answer, and each booking with its stay.
    for e in evs {
        let searched = e.name == "availability_result";
        let booked = e.funnel.as_deref() == Some("booking") && e.step == Some(4);
        if !(searched || booked) {
            continue;
        }
        let Some(arrival) = e
            .prop_str("arrival_date")
            .and_then(|d| d.parse::<NaiveDate>().ok())
        else {
            continue;
        };
        let available = !searched || e.prop_bool("available") == Some(true);
        let entry = day
            .demand
            .entry(DemandDims {
                arrival_date: arrival,
                nights: small(e.prop_i64("nights")),
                party_size: small(e.prop_i64("party_size")),
                item_id: e.item_id,
                item_kind: text(&e.item_kind),
                available,
                reason: if available {
                    String::new()
                } else {
                    e.prop_str("reason").unwrap_or("unavailable").to_string()
                },
            })
            .or_default();
        if searched {
            entry.0 += 1;
        } else {
            entry.1 += 1;
        }
    }
}

/// The UTC bounds of a Casablanca day.
pub fn bounds(day: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let start = camp_time::to_utc(day.and_time(NaiveTime::MIN));
    let end = camp_time::to_utc((day + Duration::days(1)).and_time(NaiveTime::MIN));
    (start, end)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub events: usize,
    pub sessions: usize,
    pub funnel_rows: usize,
    pub traffic_rows: usize,
}

/// Replaces the day's sessions and daily rows (one transaction). Logs counts only.
pub async fn run_day(db: &PgPool, day: NaiveDate) -> anyhow::Result<Report> {
    let (start, end) = bounds(day);
    let events: Vec<Ev> = sqlx::query_as(
        "SELECT session_key, occurred_at, name, level::text AS level, visitor_key, funnel, step, route_name, path,
                locale, country::text AS country, device_class, browser_family, os_family, referrer_domain, channel,
                utm_source, utm_medium, utm_campaign, item_id, item_kind, item_category, value_minor, props,
                is_bot, is_internal
         FROM analytics_events
         WHERE occurred_at >= $1 AND occurred_at < $2
         ORDER BY session_key, occurred_at, id",
    )
    .bind(start)
    .bind(end)
    .fetch_all(db)
    .await?;
    // Returning visitors: seen in a session that started before this day.
    let visitors: Vec<Vec<u8>> = events
        .iter()
        .filter_map(|e| e.visitor_key.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let returning: HashSet<Vec<u8>> = if visitors.is_empty() {
        HashSet::new()
    } else {
        sqlx::query_scalar(
            "SELECT DISTINCT visitor_key FROM analytics_sessions WHERE visitor_key = ANY($1) AND day < $2",
        )
        .bind(&visitors)
        .bind(day)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect()
    };
    let built = build(&events, &returning);

    let mut tx = db.begin().await?;
    for table in [
        "analytics_sessions",
        "analytics_daily_traffic",
        "analytics_daily_funnel",
        "analytics_daily_dropoff",
        "analytics_daily_demand",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE day = $1"))
            .bind(day)
            .execute(&mut *tx)
            .await?;
    }
    write_sessions(&mut tx, day, &built.sessions, &returning).await?;
    write_funnel(&mut tx, day, &built).await?;
    write_traffic(&mut tx, day, &built).await?;
    write_demand(&mut tx, day, &built).await?;
    tx.commit().await?;
    let report = Report {
        events: events.len(),
        sessions: built.sessions.len(),
        funnel_rows: built.funnel.len(),
        traffic_rows: built.traffic.len(),
    };
    tracing::debug!(%day, events = report.events, sessions = report.sessions, "analytics roll-up");
    Ok(report)
}

const CHUNK: usize = 500;

async fn write_sessions(
    tx: &mut Transaction<'_, Postgres>,
    day: NaiveDate,
    sessions: &[Session],
    returning: &HashSet<Vec<u8>>,
) -> sqlx::Result<()> {
    for chunk in sessions.chunks(CHUNK) {
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO analytics_sessions (day, session_key, level, visitor_key, is_returning, started_at, ended_at,
                landing_route, landing_path, exit_route, channel, referrer_domain, utm_source, utm_medium, utm_campaign,
                device_class, browser_family, os_family, country, locale, page_views, events, max_booking_step,
                max_shop_step, booking_s12, booking_s23, booking_s34, shop_s12, shop_s23, shop_s34, date_searches,
                booked, ordered, value_minor, is_bot, is_internal) ",
        );
        q.push_values(chunk, |mut b, s| {
            b.push_bind(day)
                .push_bind(&s.session_key)
                .push_bind(&s.level)
                .push_bind(&s.visitor_key)
                .push_bind(
                    s.visitor_key
                        .as_ref()
                        .is_some_and(|v| returning.contains(v)),
                )
                .push_bind(s.started_at)
                .push_bind(s.ended_at)
                .push_bind(&s.landing_route)
                .push_bind(&s.landing_path)
                .push_bind(&s.exit_route)
                .push_bind(&s.channel)
                .push_bind(&s.referrer_domain)
                .push_bind(&s.utm_source)
                .push_bind(&s.utm_medium)
                .push_bind(&s.utm_campaign)
                .push_bind(&s.device_class)
                .push_bind(&s.browser_family)
                .push_bind(&s.os_family)
                .push_bind(&s.country)
                .push_bind(&s.locale)
                .push_bind(s.page_views)
                .push_bind(s.events)
                .push_bind(s.booking.closed_step())
                .push_bind(s.shop.closed_step())
                .push_bind(s.booking.seconds(1))
                .push_bind(s.booking.seconds(2))
                .push_bind(s.booking.seconds(3))
                .push_bind(s.shop.seconds(1))
                .push_bind(s.shop.seconds(2))
                .push_bind(s.shop.seconds(3))
                .push_bind(s.booking.date_searches)
                .push_bind(s.booking.closed_step() == 4)
                .push_bind(s.shop.closed_step() == 4)
                .push_bind(s.booking.value_minor + s.shop.value_minor)
                .push_bind(s.is_bot)
                .push_bind(s.is_internal);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}

async fn write_funnel(
    tx: &mut Transaction<'_, Postgres>,
    day: NaiveDate,
    d: &Day,
) -> sqlx::Result<()> {
    let rows: Vec<_> = d.funnel.iter().collect();
    for chunk in rows.chunks(CHUNK) {
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO analytics_daily_funnel (day, funnel, item_id, item_kind, item_category, channel, source, medium,
                campaign, device_class, country, locale, level, step1, step2, step3, step4, open1, open2, open3, open4,
                paid, requests, value_minor) ",
        );
        q.push_values(chunk, |mut b, (k, c)| {
            b.push_bind(day)
                .push_bind(k.funnel)
                .push_bind(k.item_id)
                .push_bind(&k.item_kind)
                .push_bind(&k.item_category)
                .push_bind(&k.channel)
                .push_bind(&k.source)
                .push_bind(&k.medium)
                .push_bind(&k.campaign)
                .push_bind(&k.device_class)
                .push_bind(&k.country)
                .push_bind(&k.locale)
                .push_bind(&k.level);
            for n in c.closed {
                b.push_bind(n);
            }
            for n in c.open {
                b.push_bind(n);
            }
            b.push_bind(c.paid)
                .push_bind(c.requests)
                .push_bind(c.value_minor);
        });
        q.build().execute(&mut **tx).await?;
    }
    let rows: Vec<_> = d.dropoff.iter().collect();
    for chunk in rows.chunks(CHUNK) {
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO analytics_daily_dropoff (day, funnel, step, reason, item_id, item_kind, item_category, channel,
                source, medium, campaign, device_class, country, locale, level, count) ",
        );
        q.push_values(chunk, |mut b, ((k, step, reason), n)| {
            b.push_bind(day)
                .push_bind(k.funnel)
                .push_bind(*step)
                .push_bind(reason)
                .push_bind(k.item_id)
                .push_bind(&k.item_kind)
                .push_bind(&k.item_category)
                .push_bind(&k.channel)
                .push_bind(&k.source)
                .push_bind(&k.medium)
                .push_bind(&k.campaign)
                .push_bind(&k.device_class)
                .push_bind(&k.country)
                .push_bind(&k.locale)
                .push_bind(&k.level)
                .push_bind(*n);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}

async fn write_traffic(
    tx: &mut Transaction<'_, Postgres>,
    day: NaiveDate,
    d: &Day,
) -> sqlx::Result<()> {
    let rows: Vec<_> = d.traffic.iter().collect();
    for chunk in rows.chunks(CHUNK) {
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO analytics_daily_traffic (day, level, channel, source, medium, campaign, device_class, country,
                locale, landing_route, sessions, visitors, returning_visitors, page_views, bounces, duration_seconds) ",
        );
        q.push_values(chunk, |mut b, (k, c)| {
            b.push_bind(day)
                .push_bind(&k.level)
                .push_bind(&k.channel)
                .push_bind(&k.source)
                .push_bind(&k.medium)
                .push_bind(&k.campaign)
                .push_bind(&k.device_class)
                .push_bind(&k.country)
                .push_bind(&k.locale)
                .push_bind(&k.landing_route)
                .push_bind(c.sessions)
                .push_bind(c.visitors.len() as i32)
                .push_bind(c.returning.len() as i32)
                .push_bind(c.page_views)
                .push_bind(c.bounces)
                .push_bind(c.duration_seconds);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}

async fn write_demand(
    tx: &mut Transaction<'_, Postgres>,
    day: NaiveDate,
    d: &Day,
) -> sqlx::Result<()> {
    let rows: Vec<_> = d.demand.iter().collect();
    for chunk in rows.chunks(CHUNK) {
        let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
            "INSERT INTO analytics_daily_demand (day, arrival_date, nights, party_size, item_id, item_kind, available,
                reason, searches, bookings) ",
        );
        q.push_values(chunk, |mut b, (k, (searches, bookings))| {
            b.push_bind(day)
                .push_bind(k.arrival_date)
                .push_bind(k.nights)
                .push_bind(k.party_size)
                .push_bind(k.item_id)
                .push_bind(&k.item_kind)
                .push_bind(k.available)
                .push_bind(&k.reason)
                .push_bind(*searches)
                .push_bind(*bookings);
        });
        q.build().execute(&mut **tx).await?;
    }
    Ok(())
}

/// The days the 5-minute job refreshes: today, and yesterday until the 03:00 final pass.
pub fn live_days(now: DateTime<Utc>) -> Vec<NaiveDate> {
    let today = camp_time::today(now);
    let mut days = vec![today];
    if camp_time::local(now).time() < NaiveTime::from_hms_opt(3, 0, 0).unwrap_or(NaiveTime::MIN) {
        days.push(today - Duration::days(1));
    }
    days
}

/// When the last roll-up finished (Admin › Statistiques, "Vérifier la configuration").
pub fn last_key(cache: &crate::infra::cache::Cache) -> String {
    cache.key("analytics:rollup:last")
}

pub async fn mark_done(cache: &crate::infra::cache::Cache, now: DateTime<Utc>) {
    use redis::AsyncCommands;
    let mut conn = cache.connection();
    let _: redis::RedisResult<()> = conn.set(last_key(cache), now.to_rfc3339()).await;
}

pub async fn last_done(cache: &crate::infra::cache::Cache) -> Option<DateTime<Utc>> {
    use redis::AsyncCommands;
    let mut conn = cache.connection();
    let raw: Option<String> = conn.get(last_key(cache)).await.ok()?;
    DateTime::parse_from_rfc3339(&raw?)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// The 5-minute job (under its advisory lock).
pub async fn live(
    db: &PgPool,
    cache: &crate::infra::cache::Cache,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let done = super::maintenance::with_lock(db, super::maintenance::locks::ROLLUP, async {
        for day in live_days(now) {
            run_day(db, day).await?;
        }
        Ok(())
    })
    .await?;
    if done.is_some() {
        mark_done(cache, now).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(min: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-08T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
            + Duration::minutes(min)
    }

    fn ev(
        session: u8,
        min: i64,
        name: &str,
        funnel: Option<&str>,
        step: Option<i16>,
        item: Option<u128>,
        props: Value,
    ) -> Ev {
        Ev {
            session_key: vec![session],
            occurred_at: t(min),
            name: name.into(),
            level: "A".into(),
            funnel: funnel.map(Into::into),
            step,
            route_name: Some("index".into()),
            device_class: "mobile".into(),
            browser_family: "Safari".into(),
            os_family: "iOS".into(),
            channel: "direct".into(),
            item_id: item.map(Uuid::from_u128),
            item_kind: item.map(|_| "accommodation".into()),
            props,
            ..Default::default()
        }
    }

    fn b(session: u8, min: i64, name: &str, step: Option<i16>, props: Value) -> Ev {
        ev(session, min, name, Some("booking"), step, Some(1), props)
    }

    #[test]
    fn closed_and_open_funnels() {
        // View → available dates → checkout → paid, in order.
        let full = [
            ev(1, 0, "page_view", None, None, None, json!({})),
            b(1, 1, "view_item", Some(1), json!({})),
            b(
                1,
                2,
                "availability_result",
                None,
                json!({"available": false, "reason": "sold_out", "arrival_date": "2026-12-20"}),
            ),
            b(
                1,
                3,
                "availability_result",
                Some(2),
                json!({"available": true, "arrival_date": "2026-12-21"}),
            ),
            b(1, 5, "begin_checkout", Some(3), json!({})),
            Ev {
                value_minor: Some(6000),
                ..b(
                    1,
                    9,
                    "purchase",
                    Some(4),
                    json!({"arrival_date": "2026-12-21"}),
                )
            },
        ];
        let refs: Vec<&Ev> = full.iter().collect();
        let o = outcome(&refs, "booking", Grain::Session);
        assert_eq!(o.closed_step(), 4);
        assert_eq!(o.open, [true; 4]);
        assert!(o.paid && !o.request);
        assert_eq!(o.value_minor, 6000);
        assert_eq!(o.date_searches, Some(2));
        assert_eq!(
            (o.seconds(1), o.seconds(2), o.seconds(3)),
            (Some(120), Some(120), Some(240))
        );
        assert_eq!(o.dropoff, None);

        // Lands on the checkout from an email link: open funnel only.
        let skip = [
            b(2, 0, "begin_checkout", Some(3), json!({})),
            b(2, 1, "booking_request_submitted", Some(4), json!({})),
        ];
        let refs: Vec<&Ev> = skip.iter().collect();
        let o = outcome(&refs, "booking", Grain::Session);
        assert_eq!(o.closed_step(), 0);
        assert_eq!(o.open, [false, false, true, true]);
        assert!(!o.paid && !o.request && o.dropoff.is_none());

        // Out of order: the step-2 answer before the view does not count.
        let order = [
            b(
                3,
                0,
                "availability_result",
                Some(2),
                json!({"available": true}),
            ),
            b(3, 1, "view_item", Some(1), json!({})),
        ];
        let refs: Vec<&Ev> = order.iter().collect();
        assert_eq!(outcome(&refs, "booking", Grain::Session).closed_step(), 1);
    }

    #[test]
    fn dropoff_reasons_per_gap() {
        let reasons = |evs: &[Ev]| {
            let refs: Vec<&Ev> = evs.iter().collect();
            outcome(&refs, "booking", Grain::Session).dropoff
        };
        let set = |gap: i16, r: &[&str]| {
            Some((
                gap,
                r.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
            ))
        };
        assert_eq!(
            reasons(&[b(1, 0, "view_item", Some(1), json!({}))]),
            set(1, &["no_dates"])
        );
        assert_eq!(
            reasons(&[
                b(1, 0, "view_item", Some(1), json!({})),
                b(
                    1,
                    1,
                    "availability_result",
                    None,
                    json!({"available": false, "reason": "min_stay"})
                ),
                b(
                    1,
                    2,
                    "availability_result",
                    None,
                    json!({"available": false, "reason": "sold_out"})
                ),
            ]),
            set(1, &["min_stay", "sold_out"])
        );
        assert_eq!(
            reasons(&[
                b(1, 0, "view_item", Some(1), json!({})),
                b(1, 1, "select_dates", None, json!({}))
            ]),
            set(1, &["no_error"])
        );
        let to3 = |more: Vec<Ev>| {
            let mut v = vec![
                b(1, 0, "view_item", Some(1), json!({})),
                b(
                    1,
                    1,
                    "availability_result",
                    Some(2),
                    json!({"available": true}),
                ),
                b(1, 2, "begin_checkout", Some(3), json!({})),
            ];
            v.extend(more);
            v
        };
        assert_eq!(
            reasons(&to3(vec![
                b(1, 3, "hold_expired", None, json!({})),
                b(
                    1,
                    4,
                    "payment_failed",
                    None,
                    json!({"error_code": "card_declined"})
                ),
                // An unavailable answer after step 2 is not a reason of the last gap.
                b(
                    1,
                    5,
                    "availability_result",
                    None,
                    json!({"available": false, "reason": "sold_out"})
                ),
            ])),
            set(3, &["hold_expired", "payment_failed:card_declined"])
        );
        assert_eq!(reasons(&to3(vec![])), set(3, &["no_error"]));
        assert_eq!(
            reasons(&[
                b(1, 0, "view_item", Some(1), json!({})),
                b(
                    1,
                    1,
                    "availability_result",
                    Some(2),
                    json!({"available": true})
                ),
                b(1, 2, "apply_promo", None, json!({"valid": false})),
                b(
                    1,
                    3,
                    "checkout_error",
                    None,
                    json!({"error_code": "quote_changed"})
                ),
            ]),
            set(2, &["promo_invalid", "quote_changed"])
        );
    }

    #[test]
    fn grains_share_cart_wide_events_but_not_values() {
        let shop = |s, m, name: &str, step, item: Option<u128>, value: Option<i64>| Ev {
            item_kind: item.map(|_| "shop_product".into()),
            value_minor: value,
            ..ev(s, m, name, Some("shop"), step, item, json!({}))
        };
        let evs = [
            shop(1, 0, "view_item", Some(1), Some(10), None),
            shop(1, 1, "add_to_cart", Some(2), Some(10), None),
            shop(1, 2, "view_item", Some(1), Some(11), None),
            shop(1, 3, "add_to_cart", Some(2), Some(11), None),
            shop(1, 4, "begin_checkout", Some(3), None, None),
            shop(1, 5, "purchase", Some(4), None, Some(5000)),
        ];
        let refs: Vec<&Ev> = evs.iter().collect();
        let a = outcome(&refs, "shop", Grain::Item(Uuid::from_u128(10)));
        assert_eq!(a.closed_step(), 4);
        assert_eq!(
            a.value_minor, 0,
            "a multi-line order's value is not split between products"
        );
        let whole = outcome(&refs, "shop", Grain::Session);
        assert_eq!(whole.value_minor, 5000);
        let day = build(&evs, &HashSet::new());
        let session_row = day
            .funnel
            .iter()
            .find(|(k, _)| k.funnel == "shop" && k.item_id.is_none() && k.item_kind.is_empty())
            .unwrap();
        assert_eq!(session_row.1.closed, [1, 1, 1, 1]);
        let kind_row = day
            .funnel
            .iter()
            .find(|(k, _)| k.item_id.is_none() && k.item_kind == "shop_product")
            .unwrap();
        assert_eq!(kind_row.1.closed, [1, 1, 1, 1]);
        assert_eq!(day.funnel.keys().filter(|k| k.item_id.is_some()).count(), 2);
    }

    #[test]
    fn bots_are_kept_as_sessions_but_not_counted() {
        let evs = [
            ev(1, 0, "page_view", None, None, None, json!({})),
            Ev {
                is_bot: true,
                ..ev(2, 0, "page_view", None, None, None, json!({}))
            },
            Ev {
                is_internal: true,
                ..b(3, 0, "view_item", Some(1), json!({}))
            },
        ];
        let day = build(&evs, &HashSet::new());
        assert_eq!(day.sessions.len(), 3);
        assert_eq!(day.traffic.values().map(|t| t.sessions).sum::<i32>(), 1);
        assert!(day.funnel.is_empty());
    }

    #[test]
    fn demand_records_searches_and_bookings() {
        let evs = [
            b(1, 0, "view_item", Some(1), json!({})),
            b(
                1,
                1,
                "availability_result",
                None,
                json!({"available": false, "reason": "sold_out", "arrival_date": "2026-12-24", "nights": 2, "party_size": 2}),
            ),
            b(
                1,
                2,
                "availability_result",
                Some(2),
                json!({"available": true, "arrival_date": "2026-12-26", "nights": 2, "party_size": 2}),
            ),
            b(1, 3, "begin_checkout", Some(3), json!({})),
            b(
                1,
                4,
                "purchase",
                Some(4),
                json!({"arrival_date": "2026-12-26", "nights": 2, "party_size": 2}),
            ),
        ];
        let day = build(&evs, &HashSet::new());
        let rows: Vec<_> = day
            .demand
            .iter()
            .map(|(k, v)| {
                (
                    k.arrival_date.to_string(),
                    k.available,
                    k.reason.clone(),
                    *v,
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                ("2026-12-24".into(), false, "sold_out".into(), (1, 0)),
                ("2026-12-26".into(), true, String::new(), (1, 1)),
            ]
        );
    }

    #[test]
    fn traffic_bounces_duration_and_returning() {
        let visitor = Some(vec![9u8]);
        let evs = [
            Ev {
                level: "B".into(),
                visitor_key: visitor.clone(),
                ..ev(1, 0, "page_view", None, None, None, json!({}))
            },
            Ev {
                level: "B".into(),
                visitor_key: visitor.clone(),
                ..ev(1, 3, "page_view", None, None, None, json!({}))
            },
            ev(2, 0, "page_view", None, None, None, json!({})),
        ];
        let returning: HashSet<Vec<u8>> = [vec![9u8]].into_iter().collect();
        let day = build(&evs, &returning);
        let b = day.traffic.iter().find(|(k, _)| k.level == "B").unwrap().1;
        assert_eq!(
            (
                b.sessions,
                b.visitors.len(),
                b.returning.len(),
                b.page_views,
                b.bounces,
                b.duration_seconds
            ),
            (1, 1, 1, 2, 0, 180)
        );
        let a = day.traffic.iter().find(|(k, _)| k.level == "A").unwrap().1;
        assert_eq!((a.sessions, a.bounces, a.visitors.len()), (1, 1, 0));
    }

    #[test]
    fn the_live_job_keeps_yesterday_until_three() {
        let at = |s: &str| camp_time::to_utc(s.parse().unwrap());
        assert_eq!(live_days(at("2026-12-09T02:30:00")).len(), 2);
        assert_eq!(live_days(at("2026-12-09T03:30:00")).len(), 1);
    }
}
