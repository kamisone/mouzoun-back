//! First-party analytics, phase 1: the collector and its privacy rules (Level A without consent,
//! Level B only with the consent cookie, opt-outs, no personal data stored), bots and limits,
//! the daily salt, partitions and retention, consent proof.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use chrono::{DateTime, Duration, Months, NaiveDate, Utc};
use http_body_util::BodyExt;
use mouzoun_api::{
    camp_time,
    services::analytics::{channel, collector, ingest, keys, maintenance},
};
use redis::AsyncCommands;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use crate::common::TestApp;

const IP: &str = "196.200.131.77";
const UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1";

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

/// A booking funnel batch: landing page from Instagram, product view, a sold-out answer, plus a
/// browser `purchase` (server-only) and an unknown event.
fn batch(level: &str, sid: Option<&str>, now: DateTime<Utc>, product: Uuid) -> Value {
    let t = ms(now);
    json!({
        "level": level, "sid": sid, "locale": "fr", "sent_at": t,
        "events": [
            { "name": "page_view", "t": t - 2000, "route_name": "stays-slug___fr",
              "path": "/fr/stays/tente-nomade?utm_source=instagram&utm_medium=social&email=ahmed%40gmail.com#x",
              "referrer": "https://l.instagram.com/" },
            { "name": "view_item", "t": t - 1500, "funnel": "booking", "item_id": product,
              "item_kind": "accommodation", "item_category": "tentes", "props": { "price_eur_minor": 4500 } },
            { "name": "availability_result", "t": t - 1000, "item_id": product, "item_kind": "accommodation",
              "props": { "available": false, "reason": "sold_out", "arrival_date": "2027-03-14",
                         "nights": 2, "party_size": 2, "guest_email": "x@y.zz" } },
            { "name": "availability_result", "t": t - 500, "item_id": product, "item_kind": "accommodation",
              "props": { "available": true, "arrival_date": "2027-03-21", "nights": 2 } },
            { "name": "purchase", "t": t, "funnel": "booking", "value_minor": 9000 },
            { "name": "no_such_event", "t": t }
        ]
    })
}

async fn collect(
    app: &TestApp,
    body: &Value,
    extra: &[(&str, String)],
) -> (StatusCode, axum::http::HeaderMap) {
    let mut headers: Vec<(&str, String)> = vec![("x-forwarded-for", IP.to_string())];
    if !extra.iter().any(|(k, _)| *k == "user-agent") {
        headers.push(("user-agent", UA.to_string()));
    }
    headers.extend(extra.iter().cloned());
    let (status, h, _) = app
        .send(Method::POST, "/v1/collect", Some(body.clone()), &headers)
        .await;
    (status, h)
}

async fn drain(app: &TestApp) -> usize {
    ingest::drain(&app.db, &app.state.cache).await.unwrap()
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    name: String,
    level: String,
    has_visitor: bool,
    session_key: Vec<u8>,
    funnel: Option<String>,
    step: Option<i16>,
    path: Option<String>,
    channel: String,
    referrer_domain: Option<String>,
    utm_source: Option<String>,
    device_class: String,
    os_family: String,
    props: Value,
    is_bot: bool,
}

async fn rows(db: &PgPool) -> Vec<Row> {
    sqlx::query_as(
        "SELECT name, level::text AS level, visitor_key IS NOT NULL AS has_visitor, session_key, funnel,
                step, path, channel, referrer_domain, utm_source, device_class, os_family, props, is_bot
         FROM analytics_events ORDER BY occurred_at, name",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

fn consent_cookie(flags: &str, now: DateTime<Utc>) -> String {
    format!(
        "mz_consent=1.{}.{flags}.{}",
        Uuid::new_v4(),
        now.timestamp() - 60
    )
}

#[sqlx::test(migrations = "./migrations")]
async fn without_consent_events_are_anonymous_and_nothing_is_set(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let product = Uuid::new_v4();
    // Even a browser claiming Level B is stored at Level A without the consent cookie.
    let (status, headers) = collect(
        &app,
        &batch("B", Some(&Uuid::new_v4().to_string()), now, product),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        headers.get(header::SET_COOKIE).is_none(),
        "the collector never sets a cookie"
    );
    assert_eq!(drain(&app).await, 4);

    let r = rows(&db).await;
    let names: Vec<&str> = r.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "page_view",
            "view_item",
            "availability_result",
            "availability_result"
        ]
    );
    assert!(
        r.iter()
            .all(|e| e.level == "A" && !e.has_visitor && !e.is_bot)
    );
    assert!(
        r.windows(2).all(|w| w[0].session_key == w[1].session_key),
        "one session"
    );
    // Page: path cleaned (UTM kept, email and fragment gone), referrer domain only, channel.
    assert_eq!(
        r[0].path.as_deref(),
        Some("/fr/stays/tente-nomade?utm_medium=social&utm_source=instagram")
    );
    assert_eq!(r[0].referrer_domain.as_deref(), Some("l.instagram.com"));
    assert_eq!(r[0].utm_source.as_deref(), Some("instagram"));
    assert_eq!(r[0].channel, "social");
    assert_eq!(
        (r[0].device_class.as_str(), r[0].os_family.as_str()),
        ("mobile", "ios")
    );
    // Funnel steps: view = 1, an unavailable answer is no step (its reason is kept), an
    // available one = 2. Undeclared properties are dropped.
    assert_eq!(
        (r[1].funnel.as_deref(), r[1].step),
        (Some("booking"), Some(1))
    );
    assert_eq!(r[2].step, None);
    assert_eq!(r[2].props["reason"], "sold_out");
    assert!(r[2].props.get("guest_email").is_none());
    assert_eq!(r[3].step, Some(2));

    // The browser's `purchase` and the unknown event were refused, and counted.
    let m = collector::metrics(&app.state.cache, now).await;
    assert_eq!(m.get("received"), Some(&6));
    assert_eq!(m.get("invalid"), Some(&2));
    assert_eq!(m.get("written"), Some(&4));
}

#[sqlx::test(migrations = "./migrations")]
async fn level_b_needs_the_consent_cookie_and_gpc_downgrades(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let sid = Uuid::new_v4().to_string();
    let vid = Uuid::new_v4();
    let accepted = format!("{}; mz_vid={vid}", consent_cookie("101", now));
    let one = |level: &str| {
        json!({ "level": level, "sid": sid, "sent_at": ms(now),
                "events": [{ "name": "page_view", "t": ms(now), "path": "/fr" }] })
    };

    collect(&app, &one("B"), &[("cookie", accepted.clone())]).await;
    // Global Privacy Control: Level A whatever the cookie says.
    collect(
        &app,
        &one("B"),
        &[("cookie", accepted.clone()), ("sec-gpc", "1".into())],
    )
    .await;
    // Analytics refused in the cookie (anonymous measurement kept).
    let refused = format!("{}; mz_vid={vid}", consent_cookie("001", now));
    collect(&app, &one("B"), &[("cookie", refused)]).await;
    // Accepted, but no visitor cookie: Level A.
    collect(&app, &one("B"), &[("cookie", consent_cookie("101", now))]).await;
    drain(&app).await;

    let r = rows(&db).await;
    let levels: Vec<(&str, bool)> = r
        .iter()
        .map(|e| (e.level.as_str(), e.has_visitor))
        .collect();
    assert_eq!(
        levels,
        [("B", true), ("A", false), ("A", false), ("A", false)]
    );
    // The raw ids are never stored: the keys are hashes.
    let raw: Vec<u8> = sid.as_bytes().to_vec();
    assert!(
        r.iter()
            .all(|e| e.session_key != raw && e.session_key.len() == 32)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn opt_outs_and_staff_traffic_store_nothing(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let body = batch("A", None, now, Uuid::new_v4());
    // The anonymous measurement switched off in the preferences: nothing at all.
    collect(&app, &body, &[("cookie", consent_cookie("000", now))]).await;
    // "Ne pas me compter" and a signed-in staff browser.
    collect(&app, &body, &[("cookie", "mz_noanalytics=1".into())]).await;
    collect(
        &app,
        &body,
        &[("cookie", "__Host-mouzoun_session=abc".into())],
    )
    .await;
    drain(&app).await;
    assert!(rows(&db).await.is_empty());

    // The exemption turned off by the owner: no consent, nothing.
    sqlx::query("UPDATE settings SET value = 'false' WHERE key = 'analytics.exempt_mode'")
        .execute(&db)
        .await
        .unwrap();
    app.state.analytics.forget_settings();
    collect(&app, &body, &[]).await;
    drain(&app).await;
    assert!(rows(&db).await.is_empty());
    // ... but consent still allows Level B.
    let vid = Uuid::new_v4();
    let b = json!({ "level": "B", "sid": Uuid::new_v4(), "sent_at": ms(now),
                    "events": [{ "name": "page_view", "t": ms(now), "path": "/fr" }] });
    collect(
        &app,
        &b,
        &[(
            "cookie",
            format!("{}; mz_vid={vid}", consent_cookie("101", now)),
        )],
    )
    .await;
    drain(&app).await;
    assert_eq!(rows(&db).await.len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn bots_are_kept_but_flagged(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let one = |webdriver: bool| {
        json!({ "level": "A", "webdriver": webdriver, "sent_at": ms(now),
                "events": [{ "name": "page_view", "t": ms(now), "path": "/" }] })
    };
    collect(&app, &one(false), &[]).await;
    collect(
        &app,
        &one(false),
        &[(
            "user-agent",
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)".into(),
        )],
    )
    .await;
    collect(&app, &one(false), &[("x-mouzoun-test", "bot".into())]).await;
    collect(&app, &one(true), &[]).await;
    drain(&app).await;
    let bots: Vec<bool> = rows(&db).await.iter().map(|e| e.is_bot).collect();
    assert_eq!(bots.iter().filter(|b| **b).count(), 3);
    assert_eq!(bots.len(), 4);
}

#[sqlx::test(migrations = "./migrations")]
async fn bodies_are_bounded_and_clients_rate_limited(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    // sendBeacon posts text/plain: accepted.
    let body = json!({ "level": "A", "sent_at": ms(now),
                       "events": [{ "name": "page_view", "t": ms(now), "path": "/" }] });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/collect")
        .header(header::CONTENT_TYPE, "text/plain;charset=UTF-8")
        .header("user-agent", UA)
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    // Over 16 KB: refused.
    let big = "x".repeat(17 * 1024);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/collect")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(format!("{{\"events\":[],\"pad\":\"{big}\"}}")))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let _ = res.into_body().collect().await;
    // Garbage: still 204.
    let (status, _, _) = app
        .send(Method::POST, "/v1/collect", Some(json!("garbage")), &[])
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    drain(&app).await;
    assert_eq!(rows(&db).await.len(), 1);

    // One client: at most 600 events per 10 minutes; batches capped at 20 events.
    let events: Vec<Value> = (0..25)
        .map(|i| json!({ "name": "page_view", "t": ms(now) - i, "path": "/" }))
        .collect();
    let many = json!({ "level": "A", "sent_at": ms(now), "events": events });
    for _ in 0..31 {
        collect(
            &app,
            &many,
            &[(
                "user-agent",
                "Mozilla/5.0 (Windows NT 10.0) Firefox/125.0".into(),
            )],
        )
        .await;
    }
    drain(&app).await;
    let stored = rows(&db).await.len() - 1;
    assert_eq!(stored, 600);
    let m = collector::metrics(&app.state.cache, now).await;
    assert_eq!(m.get("rate_limited"), Some(&20));
}

#[sqlx::test(migrations = "./migrations")]
async fn no_personal_data_reaches_the_store(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let t = ms(now);
    let body = json!({
        "level": "A", "locale": "fr", "sent_at": t,
        "events": [
            { "name": "page_view", "t": t, "path": "/fr/booking/MZ-26-000123?token=Ayv2PJ9CK8QcJzBxB1KkZ_un3jgLVi2&utm_source=ahmed%40gmail.com" },
            { "name": "page_view", "t": t, "path": "/fr/account/ahmed.benali@gmail.com", "route_name": "account" },
            { "name": "search", "t": t, "path": "/fr/stays", "props": { "search_term": "appelez moi 06 12 34 56 78" } },
            { "name": "search", "t": t, "path": "/fr/stays", "props": { "search_term": "Ahmed.Benali@gmail.com" } },
            { "name": "checkout_error", "t": t, "funnel": "booking", "props": { "error_code": "hold_expired", "stage": "ahmed@x.fr" } },
            { "name": "select_item", "t": t, "funnel": "booking", "item_id": Uuid::new_v4(), "props": { "item_list_name": "MZ-26-000123" } }
        ]
    });
    collect(&app, &body, &[]).await;
    assert_eq!(drain(&app).await, 6);
    let dump: Vec<String> =
        sqlx::query_scalar("SELECT row_to_json(e)::text FROM analytics_events e")
            .fetch_all(&db)
            .await
            .unwrap();
    let all = dump.join("\n");
    for needle in [
        IP,
        "196.200.131",
        "iPhone",
        "Mozilla",
        "gmail",
        "ahmed",
        "MZ-26-000123",
        "06 12 34",
        "Ayv2PJ9CK8",
    ] {
        assert!(!all.contains(needle), "{needle} found in {all}");
    }
    let paths: Vec<String> = sqlx::query_scalar(
        "SELECT path FROM analytics_events WHERE name = 'page_view' ORDER BY path",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(paths, ["/fr/account/{redacted}", "/fr/booking/{ref}"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_level_a_salt_changes_at_midnight_and_the_old_one_is_gone(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let cache = &app.state.cache;
    let day = NaiveDate::from_ymd_opt(2027, 3, 14).unwrap();
    let before = camp_time::to_utc(day.and_hms_opt(23, 59, 0).unwrap());
    let after = before + Duration::minutes(2);

    let one = |t: DateTime<Utc>| {
        json!({ "level": "A", "sent_at": ms(t),
        "events": [{ "name": "page_view", "t": ms(t), "path": "/" }] })
    };
    app.state.clock.set(Some(before));
    collect(&app, &one(before), &[]).await;
    let salt_before = keys::daily_salt(cache, before).await.unwrap();
    app.state.clock.set(Some(after));
    assert!(maintenance::rotate_salt(cache, after).await.unwrap());
    collect(&app, &one(after), &[]).await;
    let salt_after = keys::daily_salt(cache, after).await.unwrap();
    assert_ne!(salt_before, salt_after);
    // Yesterday's salt no longer exists anywhere: its keys cannot be recomputed.
    let mut conn = cache.connection();
    let old: bool = conn
        .exists(cache.key(&format!("analytics:salt:{}", day.format("%Y%m%d"))))
        .await
        .unwrap();
    assert!(!old);
    assert!(keys::last_rotation(cache).await.is_some());
    drain(&app).await;
    let r = rows(&db).await;
    assert_eq!(r.len(), 2);
    assert_ne!(
        r[0].session_key, r[1].session_key,
        "a new session after midnight"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn partitions_ahead_and_retention(db: PgPool) {
    let now = Utc::now();
    let partitions = |db: PgPool| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
             JOIN pg_class p ON p.oid = i.inhparent WHERE p.relname = 'analytics_events' ORDER BY 1",
        )
        .fetch_all(&db)
        .await
        .unwrap()
    };
    // The current month and three ahead exist after the migration.
    let have = partitions(db.clone()).await;
    for i in 0..4 {
        let m = now.checked_add_months(Months::new(i)).unwrap();
        assert!(
            have.contains(&format!("analytics_events_{}", m.format("%Y%m"))),
            "{have:?}"
        );
    }
    // An old month, old aggregates and old consent proof.
    let old = now.checked_sub_months(Months::new(15)).unwrap();
    let old_month = old.format("%Y%m").to_string();
    let start = format!("{}-01 00:00:00+00", old.format("%Y-%m"));
    let end = format!(
        "{}-01 00:00:00+00",
        old.checked_add_months(Months::new(1))
            .unwrap()
            .format("%Y-%m")
    );
    sqlx::query(&format!(
        "CREATE TABLE analytics_events_{old_month} PARTITION OF analytics_events FOR VALUES FROM ('{start}') TO ('{end}')"
    ))
    .execute(&db)
    .await
    .unwrap();
    let old_day = camp_time::today(now)
        .checked_sub_months(Months::new(26))
        .unwrap();
    sqlx::query(
        "INSERT INTO analytics_daily_traffic (day, level, channel, device_class, sessions, page_views, bounces)
         VALUES ($1, 'A', 'direct', 'mobile', 1, 1, 1), (CURRENT_DATE, 'A', 'direct', 'mobile', 1, 1, 1)",
    )
    .bind(old_day)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO consent_records (id, consent_id, policy_version, choices, source, created_at)
         VALUES ($1, $2, '2026-12', '{}', 'banner', now() - interval '13 months'),
                ($3, $2, '2026-12', '{}', 'banner', now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::new_v4())
    .bind(Uuid::now_v7())
    .execute(&db)
    .await
    .unwrap();

    let report = maintenance::run(&db, now).await.unwrap();
    assert_eq!(report.partitions_dropped, 1);
    assert_eq!(report.aggregates_deleted, 1);
    assert_eq!(report.consents_deleted, 1);
    assert!(
        !partitions(db.clone())
            .await
            .contains(&format!("analytics_events_{old_month}"))
    );

    // Retention above the maxima is refused by the database itself.
    for (key, value) in [
        ("analytics.raw_retention_months", "14"),
        ("analytics.aggregate_retention_months", "26"),
    ] {
        let r = sqlx::query("UPDATE settings SET value = $2::jsonb WHERE key = $1")
            .bind(key)
            .bind(value)
            .execute(&db)
            .await;
        assert!(r.is_err(), "{key} = {value} accepted");
    }
    // The job never runs twice at once.
    let lock = maintenance::with_lock(&db, maintenance::locks::MAINTENANCE, async {
        maintenance::with_lock(&db, maintenance::locks::MAINTENANCE, async { Ok(()) }).await
    })
    .await
    .unwrap();
    assert_eq!(lock, Some(None));
}

#[sqlx::test(migrations = "./migrations")]
async fn consent_choices_are_recorded_without_ip_or_user_agent(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let id = Uuid::new_v4();
    let (status, _, _) = app
        .send(
            Method::POST,
            "/v1/consent",
            Some(json!({ "consent_id": id, "policy_version": "2026-12", "source": "preferences", "locale": "ar",
                         "choices": { "analytics": false, "marketing": false, "exempt_measurement": false } })),
            &[("x-forwarded-for", IP.to_string()), ("user-agent", UA.to_string())],
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (source, locale, choices): (String, Option<String>, Value) =
        sqlx::query_as("SELECT source, locale, choices FROM consent_records WHERE consent_id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        (source.as_str(), locale.as_deref()),
        ("preferences", Some("ar"))
    );
    assert_eq!(choices["exempt_measurement"], false);
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_name IN ('consent_records', 'analytics_events', 'analytics_sessions')",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(
        !columns
            .iter()
            .any(|c| c.contains("ip") && c != "is_bot" || c.contains("agent")),
        "{columns:?}"
    );
    // A bad source is refused.
    let (status, _, _) = app
        .send(
            Method::POST,
            "/v1/consent",
            Some(json!({ "consent_id": id, "policy_version": "2026-12", "source": "other",
                         "choices": { "analytics": true, "marketing": false, "exempt_measurement": true } })),
            &[],
        )
        .await;
    assert!(status.is_client_error());
}

#[sqlx::test(migrations = "./migrations")]
async fn the_seeded_channel_rules_are_the_shipped_defaults(db: PgPool) {
    let seeded: Value =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'analytics.channel_rules'")
            .fetch_one(&db)
            .await
            .unwrap();
    let rules: Vec<channel::Rule> = serde_json::from_value(seeded).unwrap();
    assert_eq!(rules, channel::default_rules());
}

/// A TCP relay to the test Redis that the test can cut (Redis down while the app runs).
async fn redis_relay() -> (String, tokio::task::JoinHandle<()>) {
    dotenvy::dotenv().ok();
    let target = std::env::var("REDIS_URL").expect("REDIS_URL");
    let url = reqwest::Url::parse(&target).unwrap();
    let upstream = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap_or(6379));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let relay = tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        while let Ok((mut inbound, _)) = listener.accept().await {
            let upstream = upstream.clone();
            tasks.spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(upstream).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    });
    let mut relayed = url.clone();
    relayed.set_host(Some("127.0.0.1")).unwrap();
    relayed.set_port(Some(port)).unwrap();
    (relayed.to_string(), relay)
}

/// Redis down: the collector still answers 204 at once, the drop is counted in memory, and the
/// rest of the site keeps working.
#[sqlx::test(migrations = "./migrations")]
async fn redis_down_the_collector_answers_204_and_nothing_breaks(db: PgPool) {
    let (url, relay) = redis_relay().await;
    let app = TestApp::with_config(db, |c| c.redis_url = url).await;
    let product = Uuid::now_v7();
    let (status, _) = collect(&app, &batch("A", None, Utc::now(), product), &[]).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Redis goes away (the relay and every connection through it are closed).
    relay.abort();
    let _ = relay.await;
    let before = collector::REDIS_DOWN.load(std::sync::atomic::Ordering::Relaxed);
    let started = std::time::Instant::now();
    let (status, headers) = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        collect(&app, &batch("A", None, Utc::now(), product), &[]),
    )
    .await
    .expect("the collector does not hang when Redis is down");
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(collector::REDIS_DOWN.load(std::sync::atomic::Ordering::Relaxed) > before);

    // The rest of the API (Postgres) still answers.
    let (status, _, config) = app
        .send(Method::GET, "/v1/analytics/config", None, &[])
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["enabled"], json!(true));
}
