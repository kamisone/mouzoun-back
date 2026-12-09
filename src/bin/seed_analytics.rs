//! Synthetic statistics for development (`cargo run --bin seed_analytics -- --days 60`).
//!
//! Writes realistic events for the seeded products, then runs the daily roll-up of each day, so
//! Admin › Statistiques has something to show: mostly mobile; French, Spanish and Moroccan
//! visitors first; Instagram and Google as the top sources; a sold-out weekend that creates lost
//! demand; a hold-expired spike one day; card payments failing on one method; some bot traffic.
//!
//! Never in production: refused with `APP_ENV=production`, and refused when the event store
//! already holds events (`--force` deletes every analytics row first, development only).
//! Reproducible: `--seed <n>` (default 7).

use anyhow::{Context, bail};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc, Weekday};
use mouzoun_api::{
    app, camp_time, infra,
    services::analytics::{collector::Stored, ingest, rollup},
};
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone)]
struct Product {
    id: Uuid,
    kind: String,
    /// Euro cents: per night (stays), per person (activities, packages), per unit (shop).
    price: i64,
}

/// The index of a weighted pick.
fn weighted(rng: &mut StdRng, weights: impl Iterator<Item = u32> + Clone) -> usize {
    let total: u32 = weights.clone().sum();
    let mut n = rng.random_range(0..total);
    for (i, w) in weights.enumerate() {
        if n < w {
            return i;
        }
        n -= w;
    }
    0
}

/// `(value, weight)`: a weighted pick.
fn pick<T: Copy>(rng: &mut StdRng, items: &[(T, u32)]) -> T {
    items[weighted(rng, items.iter().map(|(_, w)| *w))].0
}

/// (channel, utm source, utm medium, referrer domain, weight)
type Source = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
    u32,
);

const SOURCES: &[Source] = &[
    ("social", None, None, Some("instagram.com"), 22),
    ("social", Some("instagram"), Some("social"), None, 8),
    ("organic_search", None, None, Some("google.com"), 22),
    ("organic_search", None, None, Some("bing.com"), 2),
    ("direct", None, None, None, 16),
    ("ota", None, None, Some("tripadvisor.fr"), 6),
    ("ota", None, None, Some("getyourguide.com"), 2),
    ("maps", None, None, Some("maps.google.com"), 6),
    ("referral", None, None, Some("routard.com"), 3),
    ("email", Some("newsletter"), Some("email"), None, 3),
    ("paid_search", Some("google"), Some("cpc"), None, 3),
    ("qr", Some("flyer"), Some("qr"), None, 3),
    ("social", None, None, Some("facebook.com"), 4),
];

const COUNTRIES: &[(&str, u32)] = &[
    ("FR", 34),
    ("ES", 18),
    ("MA", 17),
    ("DE", 8),
    ("GB", 6),
    ("BE", 5),
    ("NL", 4),
    ("IT", 4),
    ("US", 4),
];

fn locale_of(country: &str, rng: &mut StdRng) -> &'static str {
    match country {
        "FR" | "BE" => "fr",
        "ES" => "es",
        "DE" => "de",
        "MA" => {
            if rng.random_bool(0.35) {
                "ar"
            } else {
                "fr"
            }
        }
        _ => "en",
    }
}

/// One visit being written.
struct Visit<'a> {
    day: NaiveDate,
    at: DateTime<Utc>,
    level: char,
    session_key: String,
    visitor_key: Option<String>,
    device: &'a str,
    browser: &'a str,
    os: &'a str,
    country: &'a str,
    locale: &'a str,
    channel: &'a str,
    utm_source: Option<&'a str>,
    utm_medium: Option<&'a str>,
    referrer: Option<&'a str>,
    campaign: Option<&'a str>,
    bot: bool,
    out: Vec<Stored>,
}

impl Visit<'_> {
    fn tick(&mut self, rng: &mut StdRng, min: i64, max: i64) {
        self.at += Duration::seconds(rng.random_range(min..=max));
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        name: &str,
        funnel: Option<&str>,
        step: Option<i16>,
        route: &str,
        item: Option<&Product>,
        value: Option<i64>,
        props: Value,
    ) {
        let first = self.out.is_empty();
        self.out.push(Stored {
            id: Uuid::now_v7(),
            occurred_at: self.at,
            name: name.into(),
            level: self.level,
            session_key: self.session_key.clone(),
            visitor_key: self.visitor_key.clone(),
            funnel: funnel.map(str::to_string),
            step,
            route_name: Some(format!("{route}___{}", self.locale)),
            path: Some(if route == "index" {
                format!("/{}", self.locale)
            } else {
                format!("/{}/{}", self.locale, route.replace('-', "/"))
            }),
            locale: Some(self.locale.into()),
            country: Some(self.country.into()),
            device_class: self.device.into(),
            browser_family: self.browser.into(),
            os_family: self.os.into(),
            // Source data on every event of the visit (the roll-up reads the first one).
            referrer_domain: if first {
                self.referrer.map(str::to_string)
            } else {
                None
            },
            channel: self.channel.into(),
            utm_source: self.utm_source.map(str::to_string),
            utm_medium: self.utm_medium.map(str::to_string),
            utm_campaign: self.campaign.map(str::to_string),
            utm_content: None,
            utm_term: None,
            item_id: item.map(|p| p.id),
            item_kind: item.map(|p| p.kind.clone()),
            item_category: None,
            value_minor: value,
            currency: value.map(|_| "EUR".into()),
            props,
            is_bot: self.bot,
            is_internal: false,
        });
    }
}

struct Plan {
    days: i64,
    today: NaiveDate,
    /// The sold-out weekend (Friday) everybody wants.
    sold_out: NaiveDate,
    /// The day holds expired en masse (a slow payment page).
    hold_spike: NaiveDate,
}

fn hex(rng: &mut StdRng) -> String {
    (0..32)
        .map(|_| format!("{:02x}", rng.random::<u8>()))
        .collect()
}

#[allow(clippy::too_many_lines)]
fn visit(
    rng: &mut StdRng,
    plan: &Plan,
    day: NaiveDate,
    bookable: &[Product],
    shop: &[Product],
    returning: &mut Vec<String>,
) -> Vec<Stored> {
    let start = camp_time::to_utc(
        day.and_hms_opt(rng.random_range(7..23), rng.random_range(0..60), 0)
            .expect("valid time"),
    );
    let (channel, utm_source, utm_medium, referrer, _) =
        SOURCES[weighted(rng, SOURCES.iter().map(|s| s.4))];
    let country = pick(rng, COUNTRIES);
    let locale = locale_of(country, rng);
    let device = pick(rng, &[("mobile", 68), ("desktop", 26), ("tablet", 6)]);
    let (browser, os) = match device {
        "desktop" => pick(
            rng,
            &[
                (("Chrome", "Windows"), 50),
                (("Safari", "macOS"), 30),
                (("Firefox", "Windows"), 20),
            ],
        ),
        _ => pick(rng, &[(("Safari", "iOS"), 55), (("Chrome", "Android"), 45)]),
    };
    let level = if rng.random_bool(0.45) { 'B' } else { 'A' };
    let visitor_key = (level == 'B').then(|| {
        if !returning.is_empty() && rng.random_bool(0.2) {
            returning[rng.random_range(0..returning.len())].clone()
        } else {
            let k = hex(rng);
            returning.push(k.clone());
            k
        }
    });
    let bot = rng.random_bool(0.04);
    let campaign = match utm_source {
        Some("instagram") => Some(if rng.random_bool(0.6) {
            "nuits-etoilees"
        } else {
            "printemps-2027"
        }),
        Some("newsletter") => Some("lettre-mensuelle"),
        Some("google") => Some("bivouac-merzouga"),
        Some("flyer") => Some("flyer-cafe"),
        _ => None,
    };
    let mut v = Visit {
        day,
        at: start,
        level,
        session_key: hex(rng),
        visitor_key,
        device,
        browser,
        os,
        country,
        locale,
        channel,
        utm_source,
        utm_medium,
        referrer,
        campaign,
        bot,
        out: vec![],
    };
    let landing = pick(
        rng,
        &[
            ("index", 45),
            ("stays-slug", 25),
            ("activities-slug", 15),
            ("shop", 15),
        ],
    );
    v.push("page_view", None, None, landing, None, None, json!({}));
    if v.bot {
        // A crawler: many pages, fast, and sometimes a whole funnel.
        for _ in 0..rng.random_range(5..25) {
            v.tick(rng, 1, 3);
            v.push("page_view", None, None, "stays-slug", None, None, json!({}));
        }
        if let Some(p) = bookable.first() {
            v.push(
                "view_item",
                Some("booking"),
                Some(1),
                "stays-slug",
                Some(p),
                None,
                json!({}),
            );
        }
        return v.out;
    }
    let pages = rng.random_range(0..4);
    for _ in 0..pages {
        v.tick(rng, 10, 90);
        let route = pick(
            rng,
            &[
                ("stays", 3),
                ("activities", 2),
                ("reviews", 1),
                ("index", 1),
            ],
        );
        v.push("page_view", None, None, route, None, None, json!({}));
    }
    let booking_interest = rng.random_bool(0.55) && !bookable.is_empty();
    let shop_interest = !booking_interest && rng.random_bool(0.3) && !shop.is_empty();
    if booking_interest {
        booking_path(rng, plan, &mut v, bookable);
    } else if shop_interest {
        shop_path(rng, &mut v, shop);
    }
    v.out
}

fn booking_path(rng: &mut StdRng, plan: &Plan, v: &mut Visit<'_>, bookable: &[Product]) {
    let p = bookable[rng.random_range(0..bookable.len())].clone();
    let route = if p.kind == "accommodation" {
        "stays-slug"
    } else {
        "activities-slug"
    };
    v.tick(rng, 15, 120);
    v.push("page_view", None, None, route, None, None, json!({}));
    v.push(
        "view_item",
        Some("booking"),
        Some(1),
        route,
        Some(&p),
        None,
        json!({ "price_eur_minor": p.price }),
    );
    if !rng.random_bool(0.45) {
        return;
    }
    // Dates: the sold-out weekend attracts a share of the searches.
    let mut searches = 0;
    let (arrival, nights, party) = loop {
        searches += 1;
        let wants_weekend = rng.random_bool(0.18) && plan.sold_out > v.day;
        let arrival = if wants_weekend {
            plan.sold_out + Duration::days(rng.random_range(0..2))
        } else {
            v.day
                + Duration::days(
                    pick(
                        rng,
                        &[(2, 10), (10, 20), (25, 25), (50, 20), (90, 15), (160, 10)],
                    ) + rng.random_range(0..7),
                )
        };
        let nights: i64 = if p.kind == "accommodation" {
            pick(rng, &[(1, 30), (2, 40), (3, 20), (5, 10)])
        } else {
            0
        };
        let party: i64 = pick(rng, &[(1, 10), (2, 50), (3, 12), (4, 20), (6, 8)]);
        let ctx = json!({
            "arrival_date": arrival.to_string(),
            "nights": nights,
            "party_size": party,
            "lead_time_days": (arrival - v.day).num_days(),
        });
        v.tick(rng, 10, 60);
        v.push(
            "select_dates",
            Some("booking"),
            None,
            route,
            Some(&p),
            None,
            ctx.clone(),
        );
        let (available, reason) = if wants_weekend {
            (false, Some("sold_out"))
        } else if p.kind == "accommodation"
            && nights == 1
            && arrival.weekday() == Weekday::Sat
            && rng.random_bool(0.6)
        {
            (false, Some("min_nights"))
        } else if rng.random_bool(0.06) {
            (false, Some("closed_to_arrival"))
        } else {
            (true, None)
        };
        let mut props = ctx;
        props["available"] = json!(available);
        if let Some(r) = reason {
            props["reason"] = json!(r);
        }
        v.tick(rng, 1, 3);
        v.push(
            "availability_result",
            Some("booking"),
            available.then_some(2),
            route,
            Some(&p),
            None,
            props,
        );
        if available {
            break (arrival, nights, party);
        }
        if searches >= 3 || !rng.random_bool(0.45) {
            return;
        }
    };
    let ctx = json!({ "arrival_date": arrival.to_string(), "nights": nights, "party_size": party });
    if !rng.random_bool(0.3) {
        return;
    }
    v.tick(rng, 30, 200);
    if rng.random_bool(0.08) {
        v.push(
            "apply_promo",
            Some("booking"),
            None,
            "checkout",
            None,
            None,
            json!({ "valid": false, "reason": "promo_invalid" }),
        );
        v.push(
            "checkout_error",
            Some("booking"),
            None,
            "checkout",
            None,
            None,
            json!({ "error_code": "promo_invalid", "stage": "quote" }),
        );
        if rng.random_bool(0.5) {
            return;
        }
    }
    v.push(
        "begin_checkout",
        Some("booking"),
        Some(3),
        "checkout",
        Some(&p),
        None,
        {
            let mut c = ctx.clone();
            c["items_count"] = json!(1);
            c
        },
    );
    v.tick(rng, 60, 400);
    if v.day == plan.hold_spike && rng.random_bool(0.55) {
        v.push(
            "hold_expired",
            Some("booking"),
            None,
            "checkout",
            None,
            None,
            json!({}),
        );
        return;
    }
    if rng.random_bool(0.1) {
        v.push(
            "hold_expired",
            Some("booking"),
            None,
            "checkout",
            None,
            None,
            json!({}),
        );
        return;
    }
    let method = pick(rng, &[("card", 70), ("paypal", 20), ("bank_transfer", 10)]);
    v.push(
        "add_payment_info",
        Some("booking"),
        None,
        "checkout",
        None,
        None,
        json!({ "payment_type": method }),
    );
    // Card payments fail far more often than the others (the "payment failures on one method").
    let fails = match method {
        "card" => 0.22,
        _ => 0.03,
    };
    if rng.random_bool(fails) {
        let code = pick(
            rng,
            &[
                ("card_declined", 60),
                ("authentication_required", 30),
                ("expired_card", 10),
            ],
        );
        v.tick(rng, 5, 30);
        v.push(
            "payment_failed",
            Some("booking"),
            None,
            "checkout",
            None,
            None,
            json!({ "error_code": code, "payment_type": method }),
        );
        if rng.random_bool(0.6) {
            return;
        }
    }
    if rng.random_bool(0.25) {
        return;
    }
    v.tick(rng, 10, 60);
    let units = if nights > 0 { nights } else { party };
    let value = p.price * units;
    if rng.random_bool(0.12) {
        v.push(
            "booking_request_submitted",
            Some("booking"),
            Some(4),
            "checkout",
            Some(&p),
            None,
            json!({ "items_count": 1 }),
        );
    } else {
        v.push(
            "purchase",
            Some("booking"),
            Some(4),
            "booking-reference",
            Some(&p),
            Some(value),
            {
                let mut c = ctx;
                c["payment_type"] = json!(method);
                c["items_count"] = json!(1);
                c
            },
        );
    }
}

fn shop_path(rng: &mut StdRng, v: &mut Visit<'_>, shop: &[Product]) {
    let p = shop[rng.random_range(0..shop.len())].clone();
    v.tick(rng, 10, 90);
    v.push(
        "page_view",
        None,
        None,
        "shop-p-slug",
        None,
        None,
        json!({}),
    );
    v.push(
        "view_item",
        Some("shop"),
        Some(1),
        "shop-p-slug",
        Some(&p),
        None,
        json!({ "price_eur_minor": p.price }),
    );
    if !rng.random_bool(0.38) {
        return;
    }
    let qty = rng.random_range(1..4);
    v.tick(rng, 10, 60);
    v.push(
        "add_to_cart",
        Some("shop"),
        Some(2),
        "shop-p-slug",
        Some(&p),
        None,
        json!({ "quantity": qty }),
    );
    v.push(
        "view_cart",
        Some("shop"),
        None,
        "shop-cart",
        None,
        None,
        json!({ "items_count": 1 }),
    );
    if !rng.random_bool(0.45) {
        return;
    }
    v.tick(rng, 30, 180);
    v.push(
        "begin_checkout",
        Some("shop"),
        Some(3),
        "shop-checkout",
        None,
        None,
        json!({ "items_count": 1 }),
    );
    if !rng.random_bool(0.62) {
        if rng.random_bool(0.3) {
            v.push(
                "checkout_error",
                Some("shop"),
                None,
                "shop-checkout",
                None,
                None,
                json!({ "error_code": "shipping_unavailable", "stage": "shipping" }),
            );
        }
        return;
    }
    v.tick(rng, 30, 120);
    let value = p.price * qty + 690;
    if rng.random_bool(0.3) {
        v.push(
            "order_placed",
            Some("shop"),
            Some(4),
            "shop-orders-number",
            None,
            Some(value),
            json!({ "payment_type": "cash_on_delivery", "items_count": 1 }),
        );
    } else {
        v.push(
            "purchase",
            Some("shop"),
            Some(4),
            "shop-orders-number",
            None,
            Some(value),
            json!({ "payment_type": "card", "items_count": 1 }),
        );
    }
}

async fn products(db: &PgPool) -> anyhow::Result<(Vec<Product>, Vec<Product>)> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, kind FROM products
         WHERE kind IN ('accommodation', 'activity', 'package', 'shop_product') ORDER BY kind, id",
    )
    .fetch_all(db)
    .await?;
    let (shop, bookable): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .enumerate()
        .map(|(i, (id, kind))| {
            let price = match kind.as_str() {
                "accommodation" => 4500 + (i as i64 % 4) * 2500,
                "activity" => 2500 + (i as i64 % 3) * 1500,
                "package" => 18000,
                _ => 900 + (i as i64 % 5) * 600,
            };
            Product { id, kind, price }
        })
        .partition(|p| p.kind == "shop_product");
    Ok((bookable, shop))
}

/// Past months need their partitions (the migration creates the current month and 3 ahead).
async fn partitions(db: &PgPool, from: NaiveDate) -> anyhow::Result<()> {
    let mut m = NaiveDate::from_ymd_opt(from.year(), from.month(), 1).context("month")?;
    let now = camp_time::today(Utc::now());
    while m <= now {
        let next = m
            .checked_add_months(chrono::Months::new(1))
            .context("month")?;
        let suffix = m.format("%Y%m");
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS analytics_events_{suffix} PARTITION OF analytics_events
             FOR VALUES FROM ('{m} 00:00:00+00') TO ('{next} 00:00:00+00')"
        ))
        .execute(db)
        .await?;
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS analytics_sessions_{suffix} PARTITION OF analytics_sessions
             FOR VALUES FROM ('{m}') TO ('{next}')"
        ))
        .execute(db)
        .await?;
        m = next;
    }
    Ok(())
}

fn args() -> anyhow::Result<(i64, u64, bool)> {
    let mut days = 60;
    let mut seed = 7;
    let mut force = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--days" => days = it.next().context("--days <n>")?.parse()?,
            "--seed" => seed = it.next().context("--seed <n>")?.parse()?,
            "--force" => force = true,
            other => bail!(
                "unknown argument {other:?} (usage: seed_analytics [--days 60] [--seed 7] [--force])"
            ),
        }
    }
    if !(1..=400).contains(&days) {
        bail!("--days must be between 1 and 400 (raw events are kept 13 months)");
    }
    Ok((days, seed, force))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    app::install_crypto_provider();
    dotenvy::dotenv().ok();
    // Development data only: never on the production database.
    if std::env::var("APP_ENV").as_deref() == Ok("production") {
        bail!("refused with APP_ENV=production");
    }
    let (days, seed, force) = args()?;
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    let db = infra::db::connect(&database_url, 4).await?;
    infra::db::migrate(&db).await?;

    let present: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM analytics_events)")
        .fetch_one(&db)
        .await?;
    if present && !force {
        bail!(
            "the event store already holds events: run with --force to replace every analytics row"
        );
    }
    if force {
        sqlx::query(
            "TRUNCATE analytics_events, analytics_sessions, analytics_daily_traffic, analytics_daily_funnel,
                      analytics_daily_dropoff, analytics_daily_demand",
        )
        .execute(&db)
        .await?;
    }
    let (bookable, shop) = products(&db).await?;
    if bookable.is_empty() {
        bail!("no products: run `cargo run --bin seed_dev` first");
    }

    let today = camp_time::today(Utc::now());
    let first = today - Duration::days(days - 1);
    // The next Friday at least 3 weeks out, and a spike of expired holds 12 days ago.
    let mut sold_out = today + Duration::days(21);
    while sold_out.weekday() != Weekday::Fri {
        sold_out += Duration::days(1);
    }
    let plan = Plan {
        days,
        today,
        sold_out,
        hold_spike: today - Duration::days(12.min(days - 1)),
    };
    partitions(&db, first).await?;

    let mut rng = StdRng::seed_from_u64(seed);
    let mut returning = vec![];
    let mut total = 0usize;
    let mut day = first;
    while day <= plan.today {
        let weekend = matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        let growth = 1.0 + 0.4 * (day - first).num_days() as f64 / plan.days as f64;
        let base = if weekend { 140.0 } else { 95.0 };
        let n = (base * growth) as usize + rng.random_range(0..30);
        let mut events = vec![];
        for _ in 0..n {
            events.extend(visit(
                &mut rng,
                &plan,
                day,
                &bookable,
                &shop,
                &mut returning,
            ));
        }
        // Today: only what already happened.
        let now = Utc::now();
        events.retain(|e| e.occurred_at <= now);
        for chunk in events.chunks(1000) {
            ingest::insert(&db, chunk).await?;
        }
        total += events.len();
        day += Duration::days(1);
    }
    // The roll-up, day by day (returning visitors need the earlier days first).
    let mut day = first;
    while day <= plan.today {
        rollup::run_day(&db, day).await?;
        day += Duration::days(1);
    }
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics_sessions")
        .fetch_one(&db)
        .await?;
    println!(
        "seed_analytics: {total} events, {sessions} sessions over {days} days ({first} → {today}); sold-out weekend {sold_out}, hold-expired spike {}",
        plan.hold_spike
    );
    Ok(())
}
