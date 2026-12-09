//! The reports of Admin › Statistiques, read from the daily tables (and from
//! `analytics_sessions` for visitors and medians, which need the raw sessions: 13 months).
//! Dates are Casablanca days. Every grouped report by country or campaign returns `"<5"` for a
//! cell under 5 sessions, so that a single visitor cannot be singled out.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, Months, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::error::AppError;

/// The threshold of the small-number protection.
pub const SMALL: i64 = 5;
/// The longest range a report covers (a little over 25 months).
pub const MAX_DAYS: i64 = 800;

/// Query parameters of every report (all optional).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Params {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// `previous_period` | `previous_year`
    pub compare: Option<String>,
    pub funnel: Option<String>,
    pub item_kind: Option<String>,
    pub item_id: Option<Uuid>,
    pub category: Option<String>,
    pub channel: Option<String>,
    pub source: Option<String>,
    pub medium: Option<String>,
    pub campaign: Option<String>,
    pub device: Option<String>,
    pub country: Option<String>,
    pub locale: Option<String>,
    /// `all` (default) | `B`
    pub level: Option<String>,
    pub group_by: Option<String>,
    /// `closed` (default) | `open`
    pub mode: Option<String>,
    pub step: Option<i16>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub arrival_from: Option<NaiveDate>,
    pub arrival_to: Option<NaiveDate>,
    /// `day` | `week` (default: by week past 92 days)
    pub interval: Option<String>,
}

fn bad(msg: &str) -> AppError {
    AppError::BadRequest(msg.to_string())
}

impl Params {
    /// Checks the values and fills the date range (default: the last 30 days).
    pub fn normalise(mut self, today: NaiveDate) -> Result<Self, AppError> {
        let to = self.to.unwrap_or(today);
        let from = self.from.unwrap_or(to - Duration::days(29));
        if from > to {
            return Err(bad("from after to"));
        }
        if (to - from).num_days() > MAX_DAYS {
            return Err(bad("range too long"));
        }
        (self.from, self.to) = (Some(from), Some(to));
        let one_of = |v: &Option<String>, allowed: &[&str]| {
            v.as_deref().is_none_or(|v| allowed.contains(&v))
        };
        if !one_of(&self.compare, &["previous_period", "previous_year", "none"])
            || !one_of(&self.funnel, &["booking", "shop"])
            || !one_of(&self.mode, &["closed", "open"])
            || !one_of(&self.level, &["all", "A", "B"])
            || !one_of(&self.interval, &["day", "week"])
            || !one_of(&self.dir, &["asc", "desc"])
            || self.step.is_some_and(|s| !(1..=3).contains(&s))
        {
            return Err(bad("invalid parameter"));
        }
        for v in [
            &mut self.item_kind,
            &mut self.category,
            &mut self.channel,
            &mut self.source,
            &mut self.medium,
            &mut self.campaign,
            &mut self.device,
            &mut self.country,
            &mut self.locale,
            &mut self.group_by,
            &mut self.sort,
        ] {
            if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
                *v = None;
            } else if v.as_deref().is_some_and(|s| s.len() > 200) {
                return Err(bad("invalid parameter"));
            }
        }
        Ok(self)
    }

    pub fn range(&self) -> (NaiveDate, NaiveDate) {
        (self.from.unwrap_or_default(), self.to.unwrap_or_default())
    }

    /// The comparison range, if asked.
    pub fn previous(&self) -> Option<(NaiveDate, NaiveDate)> {
        let (from, to) = self.range();
        match self.compare.as_deref() {
            Some("previous_period") => {
                let len = (to - from).num_days() + 1;
                Some((from - Duration::days(len), from - Duration::days(1)))
            }
            Some("previous_year") => Some((
                from.checked_sub_months(Months::new(12))?,
                to.checked_sub_months(Months::new(12))?,
            )),
            _ => None,
        }
    }

    fn with_range(&self, (from, to): (NaiveDate, NaiveDate)) -> Self {
        Self {
            from: Some(from),
            to: Some(to),
            ..self.clone()
        }
    }
}

/// The tables a report reads, with the filters each supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Table {
    Traffic,
    Funnel,
    Dropoff,
    Sessions,
}

/// Grain of the funnel tables (rollup.rs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grain {
    Session,
    Kind,
    Item,
}

fn grain(p: &Params) -> Grain {
    if p.group_by.as_deref() == Some("item") || p.item_id.is_some() || p.category.is_some() {
        Grain::Item
    } else if p.group_by.as_deref() == Some("item_kind") || p.item_kind.is_some() {
        Grain::Kind
    } else {
        Grain::Session
    }
}

fn eq<'a>(q: &mut QueryBuilder<'a, Postgres>, column: &str, value: &'a Option<String>) {
    if let Some(v) = value {
        q.push(format!(" AND {column} = ")).push_bind(v);
    }
}

/// `WHERE day BETWEEN … AND …` and the filters the table has.
fn filters<'a>(
    q: &mut QueryBuilder<'a, Postgres>,
    p: &'a Params,
    t: Table,
    (from, to): (NaiveDate, NaiveDate),
) {
    q.push(" WHERE day BETWEEN ")
        .push_bind(from)
        .push(" AND ")
        .push_bind(to);
    let sessions = t == Table::Sessions;
    eq(q, "channel", &p.channel);
    eq(
        q,
        if sessions {
            "coalesce(utm_source, referrer_domain, '')"
        } else {
            "source"
        },
        &p.source,
    );
    eq(
        q,
        if sessions {
            "coalesce(utm_medium, '')"
        } else {
            "medium"
        },
        &p.medium,
    );
    eq(
        q,
        if sessions {
            "coalesce(utm_campaign, '')"
        } else {
            "campaign"
        },
        &p.campaign,
    );
    eq(q, "device_class", &p.device);
    eq(
        q,
        if sessions {
            "coalesce(country::text, '')"
        } else {
            "country"
        },
        &p.country,
    );
    eq(
        q,
        if sessions {
            "coalesce(locale, '')"
        } else {
            "locale"
        },
        &p.locale,
    );
    if let Some(level @ ("A" | "B")) = p.level.as_deref() {
        q.push(" AND level = ").push_bind(level);
    }
    if sessions {
        q.push(" AND NOT is_bot AND NOT is_internal");
    }
    if matches!(t, Table::Funnel | Table::Dropoff) {
        eq(q, "funnel", &p.funnel);
        eq(q, "item_kind", &p.item_kind);
        eq(q, "item_category", &p.category);
        if let Some(id) = p.item_id {
            q.push(" AND item_id = ").push_bind(id);
        }
        q.push(match grain(p) {
            Grain::Session => " AND item_id IS NULL AND item_kind = ''",
            Grain::Kind => " AND item_id IS NULL AND item_kind <> ''",
            Grain::Item => " AND item_id IS NOT NULL",
        });
    }
}

/// A count, or `"<5"` when it could single out a visitor.
pub fn masked(n: i64, protect: bool) -> Value {
    if protect && n > 0 && n < SMALL {
        json!("<5")
    } else {
        json!(n)
    }
}

fn rate(num: i64, den: i64) -> Option<f64> {
    (den > 0).then(|| (num as f64 / den as f64 * 10_000.0).round() / 10_000.0)
}

// ---- Funnel totals ------------------------------------------------------------------------

#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct FunnelSums {
    pub step1: i64,
    pub step2: i64,
    pub step3: i64,
    pub step4: i64,
    pub open1: i64,
    pub open2: i64,
    pub open3: i64,
    pub open4: i64,
    pub paid: i64,
    pub requests: i64,
    pub value_minor: i64,
}

const FUNNEL_SUMS: &str =
    "coalesce(sum(step1),0)::bigint AS step1, coalesce(sum(step2),0)::bigint AS step2,
    coalesce(sum(step3),0)::bigint AS step3, coalesce(sum(step4),0)::bigint AS step4,
    coalesce(sum(open1),0)::bigint AS open1, coalesce(sum(open2),0)::bigint AS open2,
    coalesce(sum(open3),0)::bigint AS open3, coalesce(sum(open4),0)::bigint AS open4,
    coalesce(sum(paid),0)::bigint AS paid, coalesce(sum(requests),0)::bigint AS requests,
    coalesce(sum(value_minor),0)::bigint AS value_minor";

impl FunnelSums {
    pub fn steps(&self, open: bool) -> [i64; 4] {
        if open {
            [self.open1, self.open2, self.open3, self.open4]
        } else {
            [self.step1, self.step2, self.step3, self.step4]
        }
    }
}

async fn funnel_sums(
    db: &PgPool,
    p: &Params,
    funnel: &str,
    range: (NaiveDate, NaiveDate),
) -> sqlx::Result<FunnelSums> {
    let p = Params {
        funnel: Some(funnel.to_string()),
        ..p.clone()
    };
    let mut q = QueryBuilder::new(format!("SELECT {FUNNEL_SUMS} FROM analytics_daily_funnel"));
    filters(&mut q, &p, Table::Funnel, range);
    q.build_query_as().fetch_one(db).await
}

/// Steps with their rates and the drop-off between them.
pub fn steps_json(steps: [i64; 4]) -> Value {
    let mut out = vec![];
    for (i, n) in steps.iter().enumerate() {
        let prev = if i == 0 { None } else { Some(steps[i - 1]) };
        out.push(json!({
            "step": i + 1,
            "count": n,
            "rate_step": prev.and_then(|p| rate(*n, p)),
            "rate_overall": rate(*n, steps[0]),
            "dropoff": prev.map(|p| (p - n).max(0)),
            "dropoff_rate": prev.and_then(|p| rate((p - n).max(0), p)),
        }));
    }
    Value::Array(out)
}

// ---- Product names ------------------------------------------------------------------------

pub async fn item_names(
    db: &PgPool,
    ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, (String, String)>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT p.id, p.kind,
                (SELECT t.name FROM product_translations t WHERE t.product_id = p.id
                 ORDER BY (t.locale = 'fr') DESC, t.locale LIMIT 1)
         FROM products p WHERE p.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, name)| (id, (name.unwrap_or_default(), kind)))
        .collect())
}

/// "Produit supprimé" when the product is gone (events keep no foreign key).
pub const DELETED: &str = "Produit supprimé";

// ---- Overview -----------------------------------------------------------------------------

#[derive(Debug, Default, FromRow)]
struct TrafficSums {
    sessions: i64,
    sessions_b: i64,
    page_views: i64,
    bounces: i64,
    duration_seconds: i64,
}

async fn traffic_sums(
    db: &PgPool,
    p: &Params,
    range: (NaiveDate, NaiveDate),
) -> sqlx::Result<TrafficSums> {
    let mut q = QueryBuilder::new(
        "SELECT coalesce(sum(sessions),0)::bigint AS sessions,
                coalesce(sum(sessions) FILTER (WHERE level = 'B'),0)::bigint AS sessions_b,
                coalesce(sum(page_views),0)::bigint AS page_views, coalesce(sum(bounces),0)::bigint AS bounces,
                coalesce(sum(duration_seconds),0)::bigint AS duration_seconds
         FROM analytics_daily_traffic",
    );
    filters(&mut q, p, Table::Traffic, range);
    q.build_query_as().fetch_one(db).await
}

async fn visitors(db: &PgPool, p: &Params, range: (NaiveDate, NaiveDate)) -> sqlx::Result<i64> {
    let mut q = QueryBuilder::new("SELECT count(DISTINCT visitor_key) FROM analytics_sessions");
    filters(&mut q, p, Table::Sessions, range);
    q.push(" AND visitor_key IS NOT NULL");
    q.build_query_scalar().fetch_one(db).await
}

async fn kpis(db: &PgPool, p: &Params, range: (NaiveDate, NaiveDate)) -> sqlx::Result<Value> {
    let t = traffic_sums(db, p, range).await?;
    let v = visitors(db, p, range).await?;
    let b = funnel_sums(db, p, "booking", range).await?;
    let s = funnel_sums(db, p, "shop", range).await?;
    let orders = s.paid + s.requests;
    Ok(json!({
        "sessions": t.sessions,
        "visitors": v,
        "page_views": t.page_views,
        "bounce_rate": rate(t.bounces, t.sessions),
        "avg_duration_seconds": if t.sessions > 0 { t.duration_seconds / t.sessions } else { 0 },
        "level_b_share": rate(t.sessions_b, t.sessions),
        "booking_conversion": rate(b.step4, b.step1),
        "bookings_paid": b.paid,
        "booking_requests": b.requests,
        "booking_revenue_minor": b.value_minor,
        "booking_avg_minor": if b.paid > 0 { Some(b.value_minor / b.paid) } else { None },
        "shop_conversion": rate(s.step4, s.step1),
        "orders": orders,
        "shop_revenue_minor": s.value_minor,
        "shop_avg_minor": if orders > 0 { Some(s.value_minor / orders) } else { None },
    }))
}

fn bucket(day: NaiveDate, weekly: bool) -> NaiveDate {
    if weekly {
        day - Duration::days(i64::from(day.weekday().num_days_from_monday()))
    } else {
        day
    }
}

pub async fn overview(db: &PgPool, p: &Params) -> sqlx::Result<Value> {
    let range = p.range();
    let current = kpis(db, p, range).await?;
    let previous = match p.previous() {
        Some(r) => Some(kpis(db, &p.with_range(r), r).await?),
        None => None,
    };

    // Coverage: what the business tables say against what was measured.
    let (start, _) = super::rollup::bounds(range.0);
    let (_, end) = super::rollup::bounds(range.1);
    let bookings_db: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bookings WHERE confirmed_at >= $1 AND confirmed_at < $2",
    )
    .bind(start)
    .bind(end)
    .fetch_one(db)
    .await?;
    let orders_db: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM orders WHERE placed_at >= $1 AND placed_at < $2 AND status IN ('open', 'completed')",
    )
    .bind(start)
    .bind(end)
    .fetch_one(db)
    .await?;
    let measured_bookings = current["bookings_paid"].as_i64().unwrap_or(0);
    let measured_orders = current["orders"].as_i64().unwrap_or(0);

    // Sessions over time, with the booking funnel steps.
    let weekly = match p.interval.as_deref() {
        Some("week") => true,
        Some("day") => false,
        _ => (range.1 - range.0).num_days() > 92,
    };
    let mut series: BTreeMap<NaiveDate, [i64; 5]> = BTreeMap::new();
    let mut d = range.0;
    while d <= range.1 {
        series.entry(bucket(d, weekly)).or_default();
        d += Duration::days(1);
    }
    let mut q = QueryBuilder::new(
        "SELECT day, coalesce(sum(sessions),0)::bigint FROM analytics_daily_traffic",
    );
    filters(&mut q, p, Table::Traffic, range);
    q.push(" GROUP BY day");
    for (day, n) in q.build_query_as::<(NaiveDate, i64)>().fetch_all(db).await? {
        series.entry(bucket(day, weekly)).or_default()[0] += n;
    }
    let bp = Params {
        funnel: Some("booking".into()),
        ..p.clone()
    };
    let mut q = QueryBuilder::new(
        "SELECT day, sum(step1)::bigint, sum(step2)::bigint, sum(step3)::bigint, sum(step4)::bigint FROM analytics_daily_funnel",
    );
    filters(&mut q, &bp, Table::Funnel, range);
    q.push(" GROUP BY day");
    for (day, a, b, c, e) in q
        .build_query_as::<(NaiveDate, i64, i64, i64, i64)>()
        .fetch_all(db)
        .await?
    {
        let row = series.entry(bucket(day, weekly)).or_default();
        row[1] += a;
        row[2] += b;
        row[3] += c;
        row[4] += e;
    }
    let series: Vec<Value> = series
        .into_iter()
        .map(|(day, v)| json!({"date": day, "sessions": v[0], "step1": v[1], "step2": v[2], "step3": v[3], "step4": v[4]}))
        .collect();

    // Top 5s.
    let mut q = QueryBuilder::new(
        "SELECT channel, sum(sessions)::bigint AS n FROM analytics_daily_traffic",
    );
    filters(&mut q, p, Table::Traffic, range);
    q.push(" GROUP BY channel ORDER BY n DESC, channel LIMIT 5");
    let channels: Vec<(String, i64)> = q.build_query_as().fetch_all(db).await?;
    let mut q = QueryBuilder::new(
        "SELECT landing_route, sum(sessions)::bigint AS n FROM analytics_daily_traffic",
    );
    filters(&mut q, p, Table::Traffic, range);
    q.push(
        " AND landing_route <> '' GROUP BY landing_route ORDER BY n DESC, landing_route LIMIT 5",
    );
    let landings: Vec<(String, i64)> = q.build_query_as().fetch_all(db).await?;
    let ip = Params {
        funnel: Some("booking".into()),
        group_by: Some("item".into()),
        ..p.clone()
    };
    let mut q = QueryBuilder::new(
        "SELECT item_id, sum(paid + requests)::bigint AS n, sum(value_minor)::bigint FROM analytics_daily_funnel",
    );
    filters(&mut q, &ip, Table::Funnel, range);
    q.push(" GROUP BY item_id HAVING sum(paid + requests) > 0 ORDER BY n DESC LIMIT 5");
    let products: Vec<(Uuid, i64, i64)> = q.build_query_as().fetch_all(db).await?;
    let names = item_names(db, &products.iter().map(|r| r.0).collect::<Vec<_>>()).await?;

    let bots: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE is_bot), count(*) FILTER (WHERE is_internal AND NOT is_bot)
         FROM analytics_sessions WHERE day BETWEEN $1 AND $2",
    )
    .bind(range.0)
    .bind(range.1)
    .fetch_one(db)
    .await?;

    Ok(json!({
        "from": range.0, "to": range.1,
        "kpis": current,
        "previous": previous,
        "coverage": {
            "bookings": { "database": bookings_db, "measured": measured_bookings, "share": rate(measured_bookings, bookings_db) },
            "orders": { "database": orders_db, "measured": measured_orders, "share": rate(measured_orders, orders_db) },
        },
        "interval": if weekly { "week" } else { "day" },
        "series": series,
        "top_channels": channels.into_iter().map(|(k, n)| json!({"key": k, "sessions": n})).collect::<Vec<_>>(),
        "top_landing": landings.into_iter().map(|(k, n)| json!({"key": k, "sessions": n})).collect::<Vec<_>>(),
        "top_products": products.into_iter().map(|(id, n, v)| {
            let (name, kind) = names.get(&id).cloned().unwrap_or_else(|| (DELETED.into(), String::new()));
            json!({"item_id": id, "name": name, "kind": kind, "bookings": n, "revenue_minor": v})
        }).collect::<Vec<_>>(),
        "notes": { "bot_sessions_excluded": bots.0, "internal_sessions_excluded": bots.1 },
    }))
}

// ---- Funnel -------------------------------------------------------------------------------

/// The `group_by` of the funnel report → its column.
fn funnel_dimension(group_by: &str) -> Option<&'static str> {
    Some(match group_by {
        "item" => "item_id::text",
        "item_kind" => "item_kind",
        "channel" => "channel",
        "source" => "source",
        "campaign" => "campaign",
        "device" => "device_class",
        "country" => "country",
        "locale" => "locale",
        _ => return None,
    })
}

/// Country, region and campaign breakdowns are protected.
pub fn protected(group_by: &str) -> bool {
    matches!(group_by, "country" | "region" | "campaign")
}

pub async fn funnel(db: &PgPool, p: &Params) -> Result<Value, AppError> {
    let funnel = p.funnel.clone().unwrap_or_else(|| "booking".into());
    let p = &Params {
        funnel: Some(funnel.clone()),
        ..p.clone()
    };
    let open = p.mode.as_deref() == Some("open");
    let range = p.range();
    let totals = funnel_sums(db, p, &funnel, range).await?;
    let previous = match p.previous() {
        Some(r) => Some(funnel_sums(db, &p.with_range(r), &funnel, r).await?),
        None => None,
    };
    let steps = totals.steps(open);

    let group_by = p.group_by.clone().unwrap_or_else(|| "none".into());
    let mut groups = vec![];
    if let Some(column) = funnel_dimension(&group_by) {
        let protect = protected(&group_by);
        let mut q = QueryBuilder::new(format!(
            "SELECT {column} AS key, {FUNNEL_SUMS} FROM analytics_daily_funnel"
        ));
        filters(&mut q, p, Table::Funnel, range);
        q.push(" GROUP BY key ORDER BY step1 DESC, open1 DESC, key LIMIT 300");
        #[derive(FromRow)]
        struct Row {
            key: Option<String>,
            #[sqlx(flatten)]
            sums: FunnelSums,
        }
        let rows: Vec<Row> = q.build_query_as().fetch_all(db).await?;
        let ids: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.key.as_deref()?.parse().ok())
            .collect();
        let names = if group_by == "item" {
            item_names(db, &ids).await?
        } else {
            HashMap::new()
        };
        let average = rate(steps[3], steps[0]).unwrap_or(0.0);
        for r in rows {
            let s = r.sums.steps(open);
            let overall = rate(s[3], s[0]);
            let key = r.key.unwrap_or_default();
            let label = if group_by == "item" {
                key.parse::<Uuid>()
                    .ok()
                    .and_then(|id| names.get(&id))
                    .map_or(DELETED.to_string(), |(n, _)| n.clone())
            } else {
                key.clone()
            };
            let small = protect && s[0] < SMALL;
            groups.push(json!({
                "key": key,
                "label": label,
                "steps": s.iter().map(|n| masked(*n, protect)).collect::<Vec<_>>(),
                "rate_overall": if small { None } else { overall },
                "rates": if small { vec![None; 3] } else { (1..4).map(|i| rate(s[i], s[i - 1])).collect::<Vec<_>>() },
                "paid": masked(r.sums.paid, protect),
                "requests": masked(r.sums.requests, protect),
                "value_minor": if small { json!("<5") } else { json!(r.sums.value_minor) },
                // Far below the average: under half of it, with at least 30 sessions at step 1.
                "low": !small && s[0] >= 30 && overall.unwrap_or(0.0) < average / 2.0,
            }));
        }
    }

    // Medians, from the sessions (13 months; product filters do not apply).
    let prefix = if funnel == "shop" { "shop" } else { "booking" };
    let mut q = QueryBuilder::new(format!(
        "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY {prefix}_s12)::float8,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY {prefix}_s23)::float8,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY {prefix}_s34)::float8,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY date_searches)::float8
         FROM analytics_sessions"
    ));
    filters(&mut q, p, Table::Sessions, range);
    let medians: (Option<f64>, Option<f64>, Option<f64>, Option<f64>) =
        q.build_query_as().fetch_one(db).await?;

    Ok(json!({
        "from": range.0, "to": range.1,
        "funnel": funnel,
        "mode": if open { "open" } else { "closed" },
        "steps": steps_json(steps),
        "previous": previous.as_ref().map(|f| steps_json(f.steps(open))),
        "split": { "paid": totals.paid, "requests": totals.requests },
        "value_minor": totals.value_minor,
        "cart_abandonment": (funnel == "shop").then(|| rate((steps[1] - steps[3]).max(0), steps[1])).flatten(),
        "group_by": group_by,
        "groups": groups,
        "medians": {
            "seconds_1_2": medians.0, "seconds_2_3": medians.1, "seconds_3_4": medians.2,
            "date_searches": if funnel == "booking" { medians.3 } else { None },
        },
    }))
}

// ---- Drop-off -----------------------------------------------------------------------------

pub async fn dropoff(db: &PgPool, p: &Params) -> Result<Value, AppError> {
    let funnel = p.funnel.clone().unwrap_or_else(|| "booking".into());
    let step = p.step.unwrap_or(1);
    let p = &Params {
        funnel: Some(funnel.clone()),
        ..p.clone()
    };
    let range = p.range();
    let totals = funnel_sums(db, p, &funnel, range).await?;
    let closed = totals.steps(false);
    let dropped = (closed[step as usize - 1] - closed[step as usize]).max(0);
    let mut q =
        QueryBuilder::new("SELECT reason, sum(count)::bigint AS n FROM analytics_daily_dropoff");
    filters(&mut q, p, Table::Dropoff, range);
    q.push(" AND step = ").push_bind(step);
    q.push(" GROUP BY reason ORDER BY n DESC, reason LIMIT 100");
    let rows: Vec<(String, i64)> = q.build_query_as().fetch_all(db).await?;
    Ok(json!({
        "from": range.0, "to": range.1, "funnel": funnel, "step": step,
        "reached": closed[step as usize - 1],
        "dropped": dropped,
        // A session may give several reasons: shares can add up to more than 100 %.
        "reasons": rows.into_iter().map(|(r, n)| json!({"reason": r, "count": n, "share": rate(n, dropped)})).collect::<Vec<_>>(),
    }))
}

// ---- Lost demand --------------------------------------------------------------------------

const LEAD_BUCKETS: [(i64, &str); 8] = [
    (0, "0"),
    (7, "1-7"),
    (14, "8-14"),
    (30, "15-30"),
    (60, "31-60"),
    (90, "61-90"),
    (180, "91-180"),
    (i64::MAX, "181+"),
];

fn lead_bucket(days: i64) -> &'static str {
    LEAD_BUCKETS
        .iter()
        .find(|(max, _)| days <= *max)
        .map_or("181+", |(_, l)| l)
}

/// arrival, nights, party, available, reason, lead time, searches, bookings.
type DemandRow = (NaiveDate, i16, i16, bool, String, i32, i64, i64);

/// `searched`: the period of the searches, when one was given (else every search kept).
pub async fn demand(
    db: &PgPool,
    p: &Params,
    today: NaiveDate,
    searched: Option<(NaiveDate, NaiveDate)>,
) -> Result<Value, AppError> {
    let arrival_from = p.arrival_from.unwrap_or(today);
    let arrival_to = p.arrival_to.unwrap_or(today + Duration::days(365));
    if arrival_from > arrival_to || (arrival_to - arrival_from).num_days() > 731 {
        return Err(bad("invalid arrival range"));
    }
    let base = |q: &mut QueryBuilder<'_, Postgres>| {
        q.push(" WHERE arrival_date BETWEEN ")
            .push_bind(arrival_from)
            .push(" AND ")
            .push_bind(arrival_to);
        if let Some((from, to)) = searched {
            q.push(" AND day BETWEEN ")
                .push_bind(from)
                .push(" AND ")
                .push_bind(to);
        }
        if let Some(id) = p.item_id {
            q.push(" AND item_id = ").push_bind(id);
        }
        if let Some(k) = p.item_kind.clone() {
            q.push(" AND item_kind = ").push_bind(k);
        }
    };
    let mut q = QueryBuilder::new(
        "SELECT arrival_date, nights, party_size, available, reason, (arrival_date - day)::int AS lead,
                sum(searches)::bigint, sum(bookings)::bigint
         FROM analytics_daily_demand",
    );
    base(&mut q);
    q.push(" GROUP BY arrival_date, nights, party_size, available, reason, lead");
    let rows: Vec<DemandRow> = q.build_query_as().fetch_all(db).await?;

    #[derive(Default, Serialize)]
    struct Cell {
        searches: i64,
        available: i64,
        unavailable: i64,
        bookings: i64,
        reasons: BTreeMap<String, i64>,
    }
    let mut calendar: BTreeMap<NaiveDate, Cell> = BTreeMap::new();
    let mut table: BTreeMap<(NaiveDate, i16, i16), Cell> = BTreeMap::new();
    let mut lead: BTreeMap<&str, (i64, i64)> =
        LEAD_BUCKETS.iter().map(|(_, l)| (*l, (0, 0))).collect();
    let mut nights: BTreeMap<i16, (i64, i64)> = BTreeMap::new();
    let mut party: BTreeMap<i16, (i64, i64)> = BTreeMap::new();
    let mut weekday: BTreeMap<u32, (i64, i64)> = (1..=7).map(|d| (d, (0, 0))).collect();
    for (arrival, n, ps, available, reason, lead_days, searches, bookings) in rows {
        for cell in [
            calendar.entry(arrival).or_default(),
            table.entry((arrival, n, ps)).or_default(),
        ] {
            cell.searches += searches;
            cell.bookings += bookings;
            if available {
                cell.available += searches;
            } else {
                cell.unavailable += searches;
                *cell.reasons.entry(reason.clone()).or_default() += searches;
            }
        }
        let e = lead.entry(lead_bucket(i64::from(lead_days))).or_default();
        (e.0, e.1) = (e.0 + searches, e.1 + bookings);
        let e = nights.entry(n.min(14)).or_default();
        (e.0, e.1) = (e.0 + searches, e.1 + bookings);
        let e = party.entry(ps.min(10)).or_default();
        (e.0, e.1) = (e.0 + searches, e.1 + bookings);
        let e = weekday
            .entry(arrival.weekday().number_from_monday())
            .or_default();
        (e.0, e.1) = (e.0 + searches, e.1 + bookings);
    }
    let dist = |m: Vec<(String, (i64, i64))>| {
        m.into_iter()
            .map(|(k, (s, b))| json!({"key": k, "searches": s, "bookings": b}))
            .collect::<Vec<_>>()
    };
    let mut table: Vec<_> = table.into_iter().collect();
    table.sort_by(|a, b| {
        b.1.unavailable
            .cmp(&a.1.unavailable)
            .then(b.1.searches.cmp(&a.1.searches))
            .then(a.0.cmp(&b.0))
    });
    table.truncate(500);
    Ok(json!({
        "arrival_from": arrival_from, "arrival_to": arrival_to,
        "calendar": calendar.into_iter().map(|(d, c)| json!({"date": d, "searches": c.searches, "unavailable": c.unavailable, "bookings": c.bookings})).collect::<Vec<_>>(),
        "table": table.into_iter().map(|((d, n, ps), c)| json!({
            "arrival_date": d, "nights": n, "party_size": ps, "searches": c.searches, "available": c.available,
            "unavailable": c.unavailable, "reasons": c.reasons, "bookings": c.bookings,
        })).collect::<Vec<_>>(),
        "lead_time": dist(LEAD_BUCKETS.iter().map(|(_, l)| (l.to_string(), lead[l])).collect()),
        "nights": dist(nights.into_iter().map(|(k, v)| (if k >= 14 { "14+".into() } else { k.to_string() }, v)).collect()),
        "party_size": dist(party.into_iter().map(|(k, v)| (if k >= 10 { "10+".into() } else { k.to_string() }, v)).collect()),
        "weekday": dist(weekday.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
    }))
}

// ---- Products -----------------------------------------------------------------------------

pub async fn products(db: &PgPool, p: &Params) -> Result<Value, AppError> {
    let funnel = p.funnel.clone().unwrap_or_else(|| "booking".into());
    let p = &Params {
        funnel: Some(funnel.clone()),
        group_by: Some("item".into()),
        ..p.clone()
    };
    let range = p.range();
    let mut q = QueryBuilder::new(format!(
        "SELECT item_id, max(item_kind) AS kind, {FUNNEL_SUMS} FROM analytics_daily_funnel"
    ));
    filters(&mut q, p, Table::Funnel, range);
    q.push(" GROUP BY item_id");
    #[derive(FromRow)]
    struct Row {
        item_id: Uuid,
        kind: Option<String>,
        #[sqlx(flatten)]
        sums: FunnelSums,
    }
    let rows: Vec<Row> = q.build_query_as().fetch_all(db).await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.item_id).collect();
    let names = item_names(db, &ids).await?;
    let stays: HashMap<Uuid, (Option<f64>, Option<f64>)> = sqlx::query_as::<_, (Uuid, Option<f64>, Option<f64>)>(
        "SELECT item_id, (sum(nights * bookings)::float8 / nullif(sum(bookings), 0)),
                (sum(party_size * bookings)::float8 / nullif(sum(bookings), 0))
         FROM analytics_daily_demand WHERE day BETWEEN $1 AND $2 AND item_id = ANY($3) AND bookings > 0
         GROUP BY item_id",
    )
    .bind(range.0)
    .bind(range.1)
    .bind(&ids)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|(id, n, ps)| (id, (n, ps)))
    .collect();
    // The "from" price the visitors saw (last product view of the period, raw events).
    let (start, _) = super::rollup::bounds(range.0);
    let (_, end) = super::rollup::bounds(range.1);
    let prices: HashMap<Uuid, i64> = sqlx::query_as::<_, (Uuid, Option<i64>)>(
        "SELECT DISTINCT ON (item_id) item_id, (props->>'price_eur_minor')::bigint
         FROM analytics_events
         WHERE name = 'view_item' AND item_id = ANY($1) AND occurred_at >= $2 AND occurred_at < $3
           AND props ? 'price_eur_minor'
         ORDER BY item_id, occurred_at DESC",
    )
    .bind(&ids)
    .bind(start)
    .bind(end)
    .fetch_all(db)
    .await?
    .into_iter()
    .filter_map(|(id, p)| Some((id, p?)))
    .collect();

    let mut out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let (name, kind) = names.get(&r.item_id).cloned().unwrap_or_else(|| (DELETED.into(), r.kind.clone().unwrap_or_default()));
            let s = &r.sums;
            let conversions = s.paid + s.requests;
            let (avg_nights, avg_party) = stays.get(&r.item_id).copied().unwrap_or((None, None));
            json!({
                "item_id": r.item_id, "name": name, "kind": kind, "deleted": !names.contains_key(&r.item_id),
                "views": s.open1, "step2": s.open2, "checkouts": s.open3, "paid": s.paid, "requests": s.requests,
                "conversion": rate(conversions, s.open1), "revenue_minor": s.value_minor,
                "avg_nights": avg_nights.map(|v| (v * 10.0).round() / 10.0),
                "avg_party": avg_party.map(|v| (v * 10.0).round() / 10.0),
                "price_from_minor": prices.get(&r.item_id),
            })
        })
        .collect();
    let sort = p.sort.clone().unwrap_or_else(|| "views".into());
    let desc = p.dir.as_deref() != Some("asc");
    out.sort_by(|a, b| {
        let o = match (&a[&sort], &b[&sort]) {
            (Value::String(x), Value::String(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
            (x, y) => x
                .as_f64()
                .unwrap_or(-1.0)
                .total_cmp(&y.as_f64().unwrap_or(-1.0)),
        };
        if desc { o.reverse() } else { o }
    });
    Ok(json!({ "from": range.0, "to": range.1, "funnel": funnel, "sort": sort, "rows": out }))
}

// ---- Traffic / acquisition ----------------------------------------------------------------

struct TrafficDim {
    traffic: &'static str,
    sessions: &'static str,
    funnel: Option<&'static str>,
    attribution: Option<&'static str>,
}

fn traffic_dimension(group_by: &str) -> Option<TrafficDim> {
    let d = |traffic, sessions, funnel, attribution| TrafficDim {
        traffic,
        sessions,
        funnel,
        attribution,
    };
    Some(match group_by {
        "channel" => d("channel", "channel", Some("channel"), Some("channel")),
        "source" => d(
            "source",
            "coalesce(utm_source, referrer_domain, '')",
            Some("source"),
            Some("source"),
        ),
        "medium" => d(
            "medium",
            "coalesce(utm_medium, '')",
            Some("medium"),
            Some("medium"),
        ),
        "campaign" => d(
            "campaign",
            "coalesce(utm_campaign, '')",
            Some("campaign"),
            Some("campaign"),
        ),
        "landing" => d(
            "landing_route",
            "coalesce(landing_route, '')",
            None,
            Some("landing_page_route"),
        ),
        "country" => d(
            "country",
            "coalesce(country::text, '')",
            Some("country"),
            None,
        ),
        "device" => d(
            "device_class",
            "device_class",
            Some("device_class"),
            Some("device_class"),
        ),
        "locale" => d(
            "locale",
            "coalesce(locale, '')",
            Some("locale"),
            Some("locale"),
        ),
        _ => return None,
    })
}

pub async fn traffic(db: &PgPool, p: &Params) -> Result<Value, AppError> {
    let group_by = p.group_by.clone().unwrap_or_else(|| "channel".into());
    let dim = traffic_dimension(&group_by).ok_or_else(|| bad("invalid group_by"))?;
    let protect = protected(&group_by);
    let range = p.range();

    let mut q = QueryBuilder::new(format!(
        "SELECT {} AS key, sum(sessions)::bigint, sum(page_views)::bigint, sum(bounces)::bigint, sum(duration_seconds)::bigint
         FROM analytics_daily_traffic",
        dim.traffic
    ));
    filters(&mut q, p, Table::Traffic, range);
    q.push(" GROUP BY key ORDER BY 2 DESC, key LIMIT 300");
    let rows: Vec<(String, i64, i64, i64, i64)> = q.build_query_as().fetch_all(db).await?;

    let mut q = QueryBuilder::new(format!(
        "SELECT {} AS key, count(DISTINCT visitor_key)::bigint,
                count(*) FILTER (WHERE max_booking_step >= 1)::bigint, count(*) FILTER (WHERE booked)::bigint
         FROM analytics_sessions",
        dim.sessions
    ));
    filters(&mut q, p, Table::Sessions, range);
    q.push(" GROUP BY key");
    let from_sessions: HashMap<String, (i64, i64, i64)> = q
        .build_query_as::<(String, i64, i64, i64)>()
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|(k, v, a, b)| (k, (v, a, b)))
        .collect();

    // The booking funnel per key from the daily table where it has the dimension (25 months),
    // else from the sessions.
    let mut funnel: HashMap<String, (i64, i64)> = HashMap::new();
    if let Some(col) = dim.funnel {
        let fp = Params {
            funnel: Some("booking".into()),
            item_kind: None,
            item_id: None,
            category: None,
            group_by: None,
            ..p.clone()
        };
        let mut q = QueryBuilder::new(format!(
            "SELECT {col} AS key, sum(step1)::bigint, sum(step4)::bigint FROM analytics_daily_funnel"
        ));
        filters(&mut q, &fp, Table::Funnel, range);
        q.push(" GROUP BY key");
        funnel = q
            .build_query_as::<(String, i64, i64)>()
            .fetch_all(db)
            .await?
            .into_iter()
            .map(|(k, a, b)| (k, (a, b)))
            .collect();
    }

    // Paid data: the attribution snapshot of the bookings and orders (Level B only).
    let (start, _) = super::rollup::bounds(range.0);
    let (_, end) = super::rollup::bounds(range.1);
    let mut paid: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();
    if let Some(field) = dim.attribution {
        let bookings: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT coalesce(attribution->>$1, ''), count(*), coalesce(sum(total_minor), 0)::bigint FROM bookings
             WHERE attribution IS NOT NULL AND confirmed_at >= $2 AND confirmed_at < $3 GROUP BY 1",
        )
        .bind(field)
        .bind(start)
        .bind(end)
        .fetch_all(db)
        .await?;
        for (k, n, v) in bookings {
            let e = paid.entry(k).or_default();
            (e.0, e.1) = (n, v);
        }
        let orders: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT coalesce(attribution->>$1, ''), count(*), coalesce(sum(total_minor), 0)::bigint FROM orders
             WHERE attribution IS NOT NULL AND placed_at >= $2 AND placed_at < $3 AND status IN ('open', 'completed') GROUP BY 1",
        )
        .bind(field)
        .bind(start)
        .bind(end)
        .fetch_all(db)
        .await?;
        for (k, n, v) in orders {
            let e = paid.entry(k).or_default();
            (e.2, e.3) = (n, v);
        }
    }

    let out: Vec<Value> = rows
        .into_iter()
        .map(|(key, sessions, page_views, bounces, duration)| {
            let small = protect && sessions < SMALL;
            let m = |n: i64| if small { json!("<5") } else { json!(n) };
            let (visitors, s1, s4) = from_sessions.get(&key).copied().unwrap_or_default();
            let (f1, f4) = funnel.get(&key).copied().unwrap_or((s1, s4));
            let (b, bv, o, ov) = paid.get(&key).copied().unwrap_or_default();
            json!({
                "key": key,
                "sessions": masked(sessions, protect),
                "visitors": m(visitors),
                "page_views": m(page_views),
                "bounce_rate": if small { None } else { rate(bounces, sessions) },
                "avg_duration_seconds": if small || sessions == 0 { None } else { Some(duration / sessions) },
                "booking_conversion": if small { None } else { rate(f4, f1) },
                "bookings": m(b),
                "booking_revenue_minor": m(bv),
                "orders": m(o),
                "order_revenue_minor": m(ov),
            })
        })
        .collect();
    Ok(json!({
        "from": range.0, "to": range.1, "group_by": group_by, "rows": out,
        // Each column says where it comes from.
        "sources": {
            "sessions": "events", "visitors": "events (level B)", "booking_conversion": "events",
            "bookings": "bookings.attribution (level B)", "orders": "orders.attribution (level B)",
        },
    }))
}

// ---- Admin home tiles ---------------------------------------------------------------------

pub async fn home(db: &PgPool, today: NaiveDate) -> sqlx::Result<Value> {
    let monday = bucket(today, true);
    let this_week = (monday, today);
    let last_week = (monday - Duration::days(7), today - Duration::days(7));
    let p = Params::default();
    let (start, _) = super::rollup::bounds(monday);
    let (_, end) = super::rollup::bounds(today);
    let bookings_paid: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bookings WHERE confirmed_at >= $1 AND confirmed_at < $2",
    )
    .bind(start)
    .bind(end)
    .fetch_one(db)
    .await?;
    let now = funnel_sums(db, &p, "booking", this_week).await?;
    let before = funnel_sums(db, &p, "booking", last_week).await?;
    let top: Option<(i16, String, i64)> = sqlx::query_as(
        "SELECT step, reason, sum(count)::bigint AS n FROM analytics_daily_dropoff
         WHERE day BETWEEN $1 AND $2 AND funnel = 'booking' AND item_id IS NULL AND item_kind = ''
           AND reason NOT IN ('no_error', 'no_dates')
         GROUP BY step, reason ORDER BY n DESC, step LIMIT 1",
    )
    .bind(this_week.0)
    .bind(this_week.1)
    .fetch_optional(db)
    .await?;
    Ok(json!({
        "from": this_week.0, "to": this_week.1,
        "bookings_paid": bookings_paid,
        "booking_conversion": rate(now.step4, now.step1),
        "booking_conversion_previous": rate(before.step4, before.step1),
        "top_dropoff": top.map(|(step, reason, count)| json!({"step": step, "reason": reason, "count": count})),
    }))
}

// ---- CSV ----------------------------------------------------------------------------------

fn csv_cell(v: &Value) -> String {
    let s = match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    };
    // Quote when needed; neutralise spreadsheet formulas.
    let s = if s.starts_with(['=', '+', '-', '@']) && s.parse::<f64>().is_err() {
        format!("'{s}")
    } else {
        s
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

/// The rows of a report (an array of objects) as CSV, columns from the first row.
pub fn csv(rows: &[Value]) -> String {
    let Some(Value::Object(first)) = rows.first() else {
        return String::new();
    };
    let columns: Vec<&String> = first.keys().collect();
    let mut out = columns
        .iter()
        .map(|c| csv_cell(&json!(c)))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    for r in rows {
        out.push_str(
            &columns
                .iter()
                .map(|c| csv_cell(&r[c.as_str()]))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_numbers_are_masked_only_when_protected() {
        assert_eq!(masked(3, true), json!("<5"));
        assert_eq!(masked(0, true), json!(0));
        assert_eq!(masked(5, true), json!(5));
        assert_eq!(masked(3, false), json!(3));
        assert!(protected("country") && protected("campaign") && !protected("channel"));
    }

    #[test]
    fn steps_have_rates_and_gaps() {
        let s = steps_json([100, 40, 10, 5]);
        assert_eq!(s[1]["rate_step"], json!(0.4));
        assert_eq!(s[1]["dropoff"], json!(60));
        assert_eq!(s[3]["rate_overall"], json!(0.05));
        assert_eq!(s[0]["dropoff"], Value::Null);
        assert_eq!(steps_json([0, 0, 0, 0])[2]["rate_step"], Value::Null);
    }

    #[test]
    fn params_are_checked_and_ranges_derived() {
        let today: NaiveDate = "2026-12-09".parse().unwrap();
        let p = Params::default().normalise(today).unwrap();
        assert_eq!(p.range(), ("2026-11-10".parse().unwrap(), today));
        let p = Params {
            compare: Some("previous_period".into()),
            ..p
        };
        assert_eq!(
            p.previous(),
            Some(("2026-10-11".parse().unwrap(), "2026-11-09".parse().unwrap()))
        );
        let p = Params {
            compare: Some("previous_year".into()),
            ..p
        };
        assert_eq!(
            p.previous(),
            Some(("2025-11-10".parse().unwrap(), "2025-12-09".parse().unwrap()))
        );
        assert!(
            Params {
                funnel: Some("x".into()),
                ..Default::default()
            }
            .normalise(today)
            .is_err()
        );
        assert!(
            Params {
                from: Some(today),
                to: Some(today - Duration::days(1)),
                ..Default::default()
            }
            .normalise(today)
            .is_err()
        );
        assert!(
            Params {
                from: Some(today - Duration::days(900)),
                ..Default::default()
            }
            .normalise(today)
            .is_err()
        );
        assert!(
            Params {
                step: Some(4),
                ..Default::default()
            }
            .normalise(today)
            .is_err()
        );
    }

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        let rows = vec![
            json!({"key": "a,b", "n": 3}),
            json!({"key": "=HYPERLINK(\"x\")", "n": -2}),
        ];
        assert_eq!(
            csv(&rows),
            "key,n\n\"a,b\",3\n\"'=HYPERLINK(\"\"x\"\")\",-2\n"
        );
    }

    #[test]
    fn lead_time_buckets() {
        assert_eq!(lead_bucket(0), "0");
        assert_eq!(lead_bucket(7), "1-7");
        assert_eq!(lead_bucket(45), "31-60");
        assert_eq!(lead_bucket(400), "181+");
    }
}
