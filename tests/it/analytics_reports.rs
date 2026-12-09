//! Analytics, phase 3: the roll-ups (funnel maths, idempotence, late events folded in by the
//! 03:00 pass, bots and internal traffic left out), the admin reports (small-number protection,
//! deleted products), permissions and the audit of exports and settings, the live counters.

use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use mouzoun_api::{
    auth::jwt,
    camp_time,
    services::analytics::{ingest, maintenance, realtime, rollup},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::{JWT_SECRET, TestApp, create_user};

const STAY: Uuid = Uuid::from_u128(0x1111);
const TOUR: Uuid = Uuid::from_u128(0x2222);

/// An event of `session` at `at`. `extra`: (column, SQL literal) overrides.
#[allow(clippy::too_many_arguments)]
async fn ev(
    db: &PgPool,
    session: &str,
    at: DateTime<Utc>,
    name: &str,
    funnel: Option<&str>,
    step: Option<i16>,
    item: Option<Uuid>,
    props: Value,
    extra: &[(&str, &str)],
) {
    let get = |k: &str, d: &str| {
        extra
            .iter()
            .find(|(c, _)| *c == k)
            .map_or(d.to_string(), |(_, v)| v.to_string())
    };
    let kind = item.map(|i| {
        if i == TOUR {
            "activity"
        } else {
            "accommodation"
        }
    });
    let value: Option<i64> = props.get("value_minor").and_then(Value::as_i64);
    sqlx::query(&format!(
        "INSERT INTO analytics_events (id, occurred_at, name, level, session_key, funnel, step, route_name, locale,
             country, device_class, browser_family, os_family, channel, utm_campaign, item_id, item_kind, value_minor,
             props, is_bot, is_internal)
         VALUES ($1, $2, $3, {level}, $4, $5, $6, 'index___fr', 'fr', {country}, {device}, 'Safari', 'iOS', {channel},
                 {campaign}, $7, $8, $9, $10, {bot}, {internal})",
        level = get("level", "'A'"),
        country = get("country", "'FR'"),
        device = get("device", "'mobile'"),
        channel = get("channel", "'direct'"),
        campaign = get("campaign", "NULL"),
        bot = get("is_bot", "false"),
        internal = get("is_internal", "false"),
    ))
    .bind(Uuid::now_v7())
    .bind(at)
    .bind(name)
    .bind(session.as_bytes())
    .bind(funnel)
    .bind(step)
    .bind(item)
    .bind(kind)
    .bind(value)
    .bind(props)
    .execute(db)
    .await
    .unwrap();
}

fn today() -> NaiveDate {
    camp_time::today(Utc::now())
}

/// `minutes` after 08:00 Casablanca on `day`.
fn at(day: NaiveDate, minutes: i64) -> DateTime<Utc> {
    camp_time::to_utc(day.and_hms_opt(8, 0, 0).unwrap()) + Duration::minutes(minutes)
}

/// Known paths for one day:
/// - s1: stay viewed → sold out → available → checkout → paid 6000 (instagram, campaign "hiver");
/// - s2: stay viewed → unavailable (min stay) → leaves;
/// - s3: lands on the checkout (email link) → request sent (open funnel only);
/// - s4: activity viewed → slot available → checkout → hold expired + card declined;
/// - bot: a full purchase, flagged; staff: a view, flagged internal.
async fn fixture(db: &PgPool, day: NaiveDate) {
    let b = Some("booking");
    let insta = [
        ("channel", "'social'"),
        ("campaign", "'hiver'"),
        ("country", "'MA'"),
    ];
    let s = |m| at(day, m);
    ev(
        db,
        "s1",
        s(0),
        "page_view",
        None,
        None,
        None,
        json!({}),
        &insta,
    )
    .await;
    ev(
        db,
        "s1",
        s(1),
        "view_item",
        b,
        Some(1),
        Some(STAY),
        json!({}),
        &insta,
    )
    .await;
    ev(db, "s1", s(2), "availability_result", b, None, Some(STAY),
        json!({"available": false, "reason": "sold_out", "arrival_date": "2027-03-13", "nights": 2, "party_size": 2}), &insta).await;
    ev(
        db,
        "s1",
        s(3),
        "availability_result",
        b,
        Some(2),
        Some(STAY),
        json!({"available": true, "arrival_date": "2027-03-20", "nights": 2, "party_size": 2}),
        &insta,
    )
    .await;
    ev(
        db,
        "s1",
        s(5),
        "begin_checkout",
        b,
        Some(3),
        Some(STAY),
        json!({}),
        &insta,
    )
    .await;
    ev(
        db,
        "s1",
        s(9),
        "purchase",
        b,
        Some(4),
        Some(STAY),
        json!({"value_minor": 6000, "arrival_date": "2027-03-20", "nights": 2, "party_size": 2}),
        &insta,
    )
    .await;

    ev(
        db,
        "s2",
        s(10),
        "view_item",
        b,
        Some(1),
        Some(STAY),
        json!({}),
        &[],
    )
    .await;
    ev(db, "s2", s(11), "availability_result", b, None, Some(STAY),
        json!({"available": false, "reason": "min_stay", "arrival_date": "2027-03-13", "nights": 1, "party_size": 4}), &[]).await;

    ev(
        db,
        "s3",
        s(20),
        "begin_checkout",
        b,
        Some(3),
        Some(STAY),
        json!({}),
        &[],
    )
    .await;
    ev(
        db,
        "s3",
        s(21),
        "booking_request_submitted",
        b,
        Some(4),
        Some(STAY),
        json!({"value_minor": 9000}),
        &[],
    )
    .await;

    ev(
        db,
        "s4",
        s(30),
        "view_item",
        b,
        Some(1),
        Some(TOUR),
        json!({}),
        &[("device", "'desktop'")],
    )
    .await;
    ev(
        db,
        "s4",
        s(31),
        "availability_result",
        b,
        Some(2),
        Some(TOUR),
        json!({"available": true}),
        &[("device", "'desktop'")],
    )
    .await;
    ev(
        db,
        "s4",
        s(32),
        "begin_checkout",
        b,
        Some(3),
        Some(TOUR),
        json!({}),
        &[("device", "'desktop'")],
    )
    .await;
    ev(
        db,
        "s4",
        s(40),
        "hold_expired",
        b,
        None,
        Some(TOUR),
        json!({}),
        &[("device", "'desktop'")],
    )
    .await;
    ev(
        db,
        "s4",
        s(41),
        "payment_failed",
        b,
        None,
        Some(TOUR),
        json!({"error_code": "card_declined"}),
        &[("device", "'desktop'")],
    )
    .await;

    let bot = [("is_bot", "true")];
    ev(
        db,
        "bot",
        s(50),
        "view_item",
        b,
        Some(1),
        Some(STAY),
        json!({}),
        &bot,
    )
    .await;
    ev(
        db,
        "bot",
        s(51),
        "availability_result",
        b,
        Some(2),
        Some(STAY),
        json!({"available": true}),
        &bot,
    )
    .await;
    ev(
        db,
        "bot",
        s(52),
        "begin_checkout",
        b,
        Some(3),
        Some(STAY),
        json!({}),
        &bot,
    )
    .await;
    ev(
        db,
        "bot",
        s(53),
        "purchase",
        b,
        Some(4),
        Some(STAY),
        json!({"value_minor": 100}),
        &bot,
    )
    .await;
    ev(
        db,
        "staff",
        s(60),
        "view_item",
        b,
        Some(1),
        Some(STAY),
        json!({}),
        &[("is_internal", "true")],
    )
    .await;
}

async fn snapshot(db: &PgPool) -> Vec<String> {
    let mut out = vec![];
    for table in [
        "analytics_sessions",
        "analytics_daily_traffic",
        "analytics_daily_funnel",
        "analytics_daily_dropoff",
        "analytics_daily_demand",
    ] {
        let rows: Vec<String> =
            sqlx::query_scalar(&format!("SELECT t::text FROM {table} t ORDER BY 1"))
                .fetch_all(db)
                .await
                .unwrap();
        out.push(format!("{table}: {}", rows.join("\n")));
    }
    out
}

#[sqlx::test(migrations = "./migrations")]
async fn the_rollup_gives_the_known_funnel_and_is_idempotent(db: PgPool) {
    let day = today();
    fixture(&db, day).await;
    rollup::run_day(&db, day).await.unwrap();
    let first = snapshot(&db).await;
    rollup::run_day(&db, day).await.unwrap();
    assert_eq!(
        snapshot(&db).await,
        first,
        "running twice gives the same rows"
    );

    // Sessions: all six kept, the bot and the staff flagged.
    let flags: Vec<(Vec<u8>, bool, bool, i16, bool)> = sqlx::query_as(
        "SELECT session_key, is_bot, is_internal, max_booking_step, booked FROM analytics_sessions ORDER BY session_key",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(flags.len(), 6);
    let s1 = flags.iter().find(|f| f.0 == b"s1").unwrap();
    assert_eq!((s1.3, s1.4), (4, true));
    assert!(flags.iter().find(|f| f.0 == b"bot").unwrap().1);

    // Session grain, booking funnel: bots and staff out.
    let (c, o, paid, requests, value): ([i64; 4], [i64; 4], i64, i64, i64) = {
        let r: (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT sum(step1), sum(step2), sum(step3), sum(step4), sum(open1), sum(open2), sum(open3), sum(open4),
                    sum(paid), sum(requests), sum(value_minor)::bigint
             FROM analytics_daily_funnel WHERE funnel = 'booking' AND item_id IS NULL AND item_kind = ''",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        ([r.0, r.1, r.2, r.3], [r.4, r.5, r.6, r.7], r.8, r.9, r.10)
    };
    assert_eq!(
        c,
        [3, 2, 2, 1],
        "closed: s1, s2, s4 viewed; s3 skipped to the checkout"
    );
    assert_eq!(o, [3, 2, 3, 2], "open: s3 counts at steps 3 and 4");
    assert_eq!(
        (paid, requests),
        (1, 0),
        "s3's request is outside the closed funnel"
    );
    assert_eq!(value, 6000, "no bot money");

    // Drop-off reasons.
    let reasons: Vec<(i16, String, i32)> = sqlx::query_as(
        "SELECT step, reason, count FROM analytics_daily_dropoff
         WHERE funnel = 'booking' AND item_id IS NULL AND item_kind = '' ORDER BY step, reason",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        reasons,
        vec![
            (1, "min_stay".into(), 1),
            (3, "hold_expired".into(), 1),
            (3, "payment_failed:card_declined".into(), 1),
        ]
    );
    // Per product: the activity's funnel stops at step 3.
    let tour: (i32, i32, i32, i32) = sqlx::query_as(
        "SELECT step1, step2, step3, step4 FROM analytics_daily_funnel WHERE item_id = $1",
    )
    .bind(TOUR)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(tour, (1, 1, 1, 0));

    // Medians from the sessions: s1 took 2 min to an available date (two answers), s4 1 min.
    let medians: (Option<f64>, Option<f64>) = sqlx::query_as(
        "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY booking_s12)::float8,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY date_searches)::float8
         FROM analytics_sessions WHERE NOT is_bot AND NOT is_internal",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(medians, (Some(90.0), Some(1.5)));

    // Look-to-book.
    let demand: Vec<(String, bool, String, i32, i32)> = sqlx::query_as(
        "SELECT arrival_date::text, available, reason, sum(searches)::int, sum(bookings)::int FROM analytics_daily_demand
         GROUP BY 1, 2, 3 ORDER BY 1, 2",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        demand,
        vec![
            ("2027-03-13".into(), false, "min_stay".into(), 1, 0),
            ("2027-03-13".into(), false, "sold_out".into(), 1, 0),
            ("2027-03-20".into(), true, String::new(), 1, 1),
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn late_events_are_folded_into_yesterday_by_the_nightly_pass(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let yesterday = today() - Duration::days(1);
    ev(
        &db,
        "late",
        at(yesterday, 600),
        "view_item",
        Some("booking"),
        Some(1),
        Some(STAY),
        json!({}),
        &[],
    )
    .await;
    rollup::run_day(&db, yesterday).await.unwrap();
    // A conversion recorded after the last 5-minute pass (a minute after payment).
    ev(
        &db,
        "late",
        at(yesterday, 601),
        "availability_result",
        Some("booking"),
        Some(2),
        Some(STAY),
        json!({"available": true}),
        &[],
    )
    .await;
    let step2 = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(sum(step2), 0)::bigint FROM analytics_daily_funnel WHERE day = $1 AND item_id IS NULL AND item_kind = ''",
        )
        .bind(yesterday)
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(step2().await, 0);
    // 03:10 today: the nightly pass runs once.
    let night = camp_time::to_utc(today().and_hms_opt(3, 10, 0).unwrap());
    let ran = maintenance::nightly(
        &app.state.analytics,
        &db,
        &app.state.cache,
        &reqwest::Client::new(),
        night,
    )
    .await
    .unwrap();
    assert!(ran);
    assert_eq!(step2().await, 1);
    let again = maintenance::nightly(
        &app.state.analytics,
        &db,
        &app.state.cache,
        &reqwest::Client::new(),
        night,
    )
    .await
    .unwrap();
    assert!(!again, "once a day");
    // Before 03:00 it waits.
    let early = camp_time::to_utc((today() + Duration::days(1)).and_hms_opt(2, 0, 0).unwrap());
    assert!(
        !maintenance::nightly(
            &app.state.analytics,
            &db,
            &app.state.cache,
            &reqwest::Client::new(),
            early
        )
        .await
        .unwrap()
    );
    assert!(rollup::last_done(&app.state.cache).await.is_some());
}

async fn token(db: &PgPool, role: &str) -> String {
    let id = create_user(db, &format!("{role}@mouzoun.test"), "x", true, Some(role)).await;
    jwt::issue(JWT_SECRET, id, true, 60).unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_protect_small_numbers_and_name_deleted_products(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let day = today();
    fixture(&db, day).await;
    // Six more sessions from France to pass the threshold there.
    for i in 0..6 {
        ev(
            &db,
            &format!("fr{i}"),
            at(day, 100 + i),
            "view_item",
            Some("booking"),
            Some(1),
            Some(STAY),
            json!({}),
            &[],
        )
        .await;
    }
    rollup::run_day(&db, day).await.unwrap();

    let (status, f) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/funnel?funnel=booking&group_by=country",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{f}");
    assert_eq!(f["steps"][0]["count"], 9);
    assert_eq!(f["steps"][3]["rate_overall"], json!(0.1111));
    let ma = f["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == "MA")
        .unwrap();
    assert_eq!(ma["steps"][0], "<5", "one Moroccan session: masked");
    assert_eq!(ma["rate_overall"], Value::Null);
    let fr = f["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == "FR")
        .unwrap();
    assert_eq!(fr["steps"][0], 8);

    let (_, open) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/funnel?funnel=booking&mode=open",
            None,
        )
        .await;
    assert_eq!(open["steps"][2]["count"], 3);

    let (_, items) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/funnel?funnel=booking&group_by=item",
            None,
        )
        .await;
    assert!(
        items["groups"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["label"] == "Produit supprimé")
    );

    let (_, d) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/dropoff?funnel=booking&step=3",
            None,
        )
        .await;
    assert_eq!(d["dropped"], 1);
    assert_eq!(d["reasons"].as_array().unwrap().len(), 2);

    let (_, t) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/traffic?group_by=campaign",
            None,
        )
        .await;
    let hiver = t["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "hiver")
        .unwrap();
    assert_eq!(hiver["sessions"], "<5");
    let (_, t) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/traffic?group_by=channel",
            None,
        )
        .await;
    let social = t["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "social")
        .unwrap();
    assert_eq!(social["sessions"], 1, "channels are not protected");

    let (_, o) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/overview?compare=previous_period",
            None,
        )
        .await;
    assert_eq!(o["kpis"]["sessions"], 10);
    assert_eq!(o["kpis"]["bookings_paid"], 1);
    assert_eq!(o["kpis"]["booking_revenue_minor"], 6000);
    assert_eq!(o["previous"]["sessions"], 0);
    assert_eq!(o["notes"]["bot_sessions_excluded"], 1);
    assert_eq!(o["series"].as_array().unwrap().len(), 30);

    let (_, dm) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/demand?arrival_from=2027-03-01&arrival_to=2027-03-31",
            None,
        )
        .await;
    let first = &dm["calendar"][0];
    assert_eq!(
        (first["date"].as_str(), first["unavailable"].as_i64()),
        (Some("2027-03-13"), Some(2))
    );

    let (_, p) = app
        .admin(
            Method::GET,
            "/v1/admin/analytics/products?funnel=booking&sort=paid",
            None,
        )
        .await;
    assert_eq!(p["rows"][0]["item_id"], json!(STAY));
    assert_eq!(p["rows"][0]["avg_nights"], json!(2.0));

    let (status, _) = app
        .admin(Method::GET, "/v1/admin/analytics/funnel?funnel=nope", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
async fn permissions_exports_and_settings(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let manager = token(&db, "manager").await;
    let editor = token(&db, "editor").await;
    let reception = token(&db, "reception").await;

    for t in [&editor, &reception] {
        let (status, _) = app
            .request(Method::GET, "/v1/admin/analytics/overview", None, Some(t))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = app
            .request(
                Method::GET,
                "/v1/admin/analytics/export.csv?report=traffic",
                None,
                Some(t),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _) = app
        .request(
            Method::GET,
            "/v1/admin/analytics/overview",
            None,
            Some(&manager),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = app
        .request(
            Method::GET,
            "/v1/admin/analytics/settings",
            None,
            Some(&manager),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .request(
            Method::PUT,
            "/v1/admin/analytics/settings",
            Some(json!({"analytics.enabled": false})),
            Some(&manager),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Export: CSV, audit-logged.
    let (status, headers, _) = app
        .send(
            Method::GET,
            "/v1/admin/analytics/export.csv?report=dropoff&funnel=booking&step=1",
            None,
            &[("authorization", format!("Bearer {manager}"))],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/csv")
    );
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_logs WHERE action = 'analytics.exported' AND entity_id = 'dropoff'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(audited, 1);

    // Settings: maxima refused, changes audited.
    let (status, body) = app
        .admin(
            Method::PUT,
            "/v1/admin/analytics/settings",
            Some(json!({"analytics.raw_retention_months": 14})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = app
        .admin(
            Method::PUT,
            "/v1/admin/analytics/settings",
            Some(json!({"analytics.aggregate_retention_months": 26})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, body) = app
        .admin(
            Method::PUT,
            "/v1/admin/analytics/settings",
            Some(json!({"analytics.raw_retention_months": 6, "analytics.ga4_measurement_id": "G-TEST1234"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["values"]["analytics.raw_retention_months"], 6);
    assert_eq!(body["checks"]["cookie_policy_lists_cookies"], true);
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_logs WHERE action = 'setting.updated' AND entity_id LIKE 'analytics.%'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(audited, 2);
    // The database refuses a value above the maximum even without the API.
    assert!(
        sqlx::query(
            "UPDATE settings SET value = '14' WHERE key = 'analytics.raw_retention_months'"
        )
        .execute(&db)
        .await
        .is_err()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn live_counters_count_sessions_without_identifiers(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    let now = Utc::now();
    let t = now.timestamp_millis();
    let body = json!({"level": "A", "locale": "fr", "sent_at": t, "events": [
        {"name": "page_view", "t": t, "route_name": "index___fr", "path": "/fr"},
        {"name": "view_item", "t": t, "funnel": "booking", "item_id": STAY, "item_kind": "accommodation"},
    ]});
    for ip in ["196.200.131.77", "41.250.10.3"] {
        let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1";
        let (status, _, _) = app
            .send(
                Method::POST,
                "/v1/collect",
                Some(body.clone()),
                &[("x-forwarded-for", ip.into()), ("user-agent", ua.into())],
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    ingest::drain(&db, &app.state.cache).await.unwrap();
    let live = realtime::read(&app.state.cache, Utc::now()).await.unwrap();
    assert_eq!(live.visitors, 2);
    assert_eq!(live.pages, vec![("index___fr".to_string(), 2)]);
    assert_eq!(live.steps["booking"], [2, 0, 0, 0]);
    let (status, v) = app
        .admin(Method::GET, "/v1/admin/analytics/realtime", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["visitors"], 2);
}
