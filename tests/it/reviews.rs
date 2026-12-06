//! Guest reviews (0046): requests after the stay, their emails and one-click unsubscribe, the
//! summary read model and the database rules. Against a real PostgreSQL.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use mouzoun_api::{
    db::reviews::SuppressionReason,
    services::{
        email::{EmailSettings, Mailer, sender::RecordingSender},
        reviews::{emails::ReviewEmailHandler, requests, summary, suppressions},
    },
    worker::{Registry, process_batch},
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::common::{JWT_SECRET, TestApp, fixtures::*};

const SITE: &str = "https://mouzoun.test";
const API: &str = "https://mouzoun.test/api";

/// 1 January 2027, 10:00 UTC (10:00 at the camp, UTC+0 since September 2026).
pub(crate) fn t0() -> DateTime<Utc> {
    now()
}

pub(crate) fn mailer(db: &PgPool, sender: &Arc<RecordingSender>) -> Mailer {
    Mailer::new(
        db.clone(),
        sender.clone(),
        EmailSettings {
            public_site_url: SITE.into(),
            media_base_url: "https://cdn.test".into(),
            link_secret: JWT_SECRET.into(),
            reply_to: None,
            api_public_url: API.into(),
        },
    )
}

/// Sends every due outbox event through the review email handler.
async fn drain(db: &PgPool, sender: &Arc<RecordingSender>, at: DateTime<Utc>) {
    let registry = Registry::new().register(Arc::new(ReviewEmailHandler::new(
        db.clone(),
        mailer(db, sender),
    )));
    while process_batch(db, &registry, 20, 8, at)
        .await
        .unwrap()
        .claimed
        > 0
    {}
}

/// Requests are off by default (0047): the tests turn them on like the owner at go-live.
pub(crate) async fn requests_on(db: &PgPool) {
    sqlx::query("UPDATE settings SET value = 'true' WHERE key = 'reviews.request.enabled'")
        .execute(db)
        .await
        .unwrap();
}

pub(crate) async fn customer(db: &PgPool, email: &str, first: &str, locale: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO customers (email, first_name, last_name, preferred_locale, country_code)
         VALUES ($1, $2, 'Durand', $3, 'FR') RETURNING id",
    )
    .bind(email)
    .bind(first)
    .bind(locale)
    .fetch_one(db)
    .await
    .unwrap()
}

/// A booking in `status` with one item of `product` (`kind`), for `customer`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn booking(
    db: &PgPool,
    customer: Uuid,
    status: &str,
    locale: &str,
    arrival: NaiveDate,
    departure: Option<NaiveDate>,
    product: Uuid,
    kind: &str,
    slot: Option<Uuid>,
) -> Uuid {
    let reference = format!("MZ-26-{:06}", rand_ref());
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO bookings (reference, customer_id, status, locale, currency, arrival_date, departure_date, adults,
                               total_minor, amount_paid_minor)
         VALUES ($1, $2, $3, $4, 'EUR', $5, $6, 2, 10000, 10000) RETURNING id",
    )
    .bind(reference)
    .bind(customer)
    .bind(status)
    .bind(locale)
    .bind(arrival)
    .bind(departure)
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO booking_items (booking_id, product_id, product_kind, activity_slot_id, quantity)
         VALUES ($1, $2, $3, $4, 1)",
    )
    .bind(id)
    .bind(product)
    .bind(kind)
    .bind(slot)
    .execute(db)
    .await
    .unwrap();
    id
}

pub(crate) fn rand_ref() -> u32 {
    (Uuid::now_v7().as_u128() % 900_000) as u32 + 100_000
}

/// A completed two-night stay that ended on 30 December 2026.
pub(crate) async fn finished_stay(db: &PgPool, email: &str, locale: &str) -> (Uuid, Uuid) {
    let tent = product(
        db,
        "accommodation",
        "Khaïma nomade",
        &format!("k-{}", Uuid::now_v7()),
    )
    .await;
    let c = customer(db, email, "Camille", locale).await;
    let b = booking(
        db,
        c,
        "completed",
        locale,
        d(2026, 12, 28),
        Some(d(2026, 12, 30)),
        tent,
        "accommodation",
        None,
    )
    .await;
    (b, tent)
}

async fn request_of(db: &PgPool, booking_id: Uuid) -> Option<(String, Option<String>)> {
    sqlx::query_as("SELECT status, cancel_reason FROM review_requests WHERE booking_id = $1")
        .bind(booking_id)
        .fetch_optional(db)
        .await
        .unwrap()
}

async fn events(db: &PgPool, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM outbox_events WHERE event_type = $1")
        .bind(event_type)
        .fetch_one(db)
        .await
        .unwrap()
}

/// The raw token of the last email sent (taken from its form link).
fn token_in(html: &str) -> String {
    let start = html
        .find("/avis/")
        .or_else(|| html.find("/reviews/"))
        .expect("form link");
    let rest = &html[start..];
    let rest = &rest[rest.find('/').unwrap() + 1..];
    let rest = &rest[rest.find('/').unwrap() + 1..];
    rest.chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn every_finished_stay_gets_one_request_and_nothing_else_does(db: PgPool) {
    requests_on(&db).await;
    let (stay, tent) = finished_stay(&db, "camille@example.com", "fr").await;
    let quad = quad_tour(&db, 8, 4).await;
    let package = product(&db, "package", "Escapade 3 jours", "escapade").await;
    // Activity only, checked in, slot over (staff rarely check out a quad ride).
    let slot_done = slot(
        &db,
        quad.product_id,
        Utc.with_ymd_and_hms(2026, 12, 30, 8, 0, 0).unwrap(),
        8,
    )
    .await;
    let c2 = customer(&db, "yassine@example.com", "Yassine", "ar").await;
    let ride = booking(
        &db,
        c2,
        "checked_in",
        "ar",
        d(2026, 12, 30),
        None,
        quad.product_id,
        "activity",
        Some(slot_done),
    )
    .await;
    // Activity tomorrow: not over yet.
    let slot_later = slot(
        &db,
        quad.product_id,
        Utc.with_ymd_and_hms(2027, 1, 2, 8, 0, 0).unwrap(),
        8,
    )
    .await;
    let c3 = customer(&db, "later@example.com", "Lina", "fr").await;
    let ride_later = booking(
        &db,
        c3,
        "checked_in",
        "fr",
        d(2027, 1, 2),
        None,
        quad.product_id,
        "activity",
        Some(slot_later),
    )
    .await;
    let c4 = customer(&db, "pack@example.com", "Hugo", "en").await;
    let pack = booking(
        &db,
        c4,
        "completed",
        "en",
        d(2026, 12, 27),
        Some(d(2026, 12, 30)),
        package,
        "package",
        None,
    )
    .await;
    let mut none = vec![];
    for (i, status) in ["cancelled", "no_show", "expired", "confirmed"]
        .iter()
        .enumerate()
    {
        let c = customer(&db, &format!("other{i}@example.com"), "X", "fr").await;
        none.push(
            booking(
                &db,
                c,
                status,
                "fr",
                d(2026, 12, 28),
                Some(d(2026, 12, 30)),
                tent,
                "accommodation",
                None,
            )
            .await,
        );
    }
    // No email at all.
    let anonymous: Uuid =
        sqlx::query_scalar("INSERT INTO customers (first_name) VALUES ('Sans') RETURNING id")
            .fetch_one(&db)
            .await
            .unwrap();
    none.push(
        booking(
            &db,
            anonymous,
            "completed",
            "fr",
            d(2026, 12, 28),
            Some(d(2026, 12, 30)),
            tent,
            "accommodation",
            None,
        )
        .await,
    );
    // Too old: ended more than 30 days ago.
    let c5 = customer(&db, "old@example.com", "Old", "fr").await;
    none.push(
        booking(
            &db,
            c5,
            "completed",
            "fr",
            d(2026, 10, 1),
            Some(d(2026, 10, 3)),
            tent,
            "accommodation",
            None,
        )
        .await,
    );

    let report = requests::run_once(&db, t0()).await.unwrap();
    assert_eq!(report.planned, 3, "{report:?}");
    for b in [stay, ride, pack] {
        assert_eq!(request_of(&db, b).await.unwrap().0, "sent", "{b}");
    }
    assert!(request_of(&db, ride_later).await.is_none());
    for b in none {
        assert!(request_of(&db, b).await.is_none());
    }
    // Products to rate are frozen at creation (the stay, the ride, the package).
    let products: Vec<Uuid> =
        sqlx::query_scalar("SELECT unnest(product_ids) FROM review_requests WHERE booking_id = $1")
            .bind(pack)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(products, vec![package]);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_job_is_idempotent_and_sends_one_email_with_five_stars(db: PgPool) {
    requests_on(&db).await;
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    // Planned at the window opening after departure + 20 h: 31 Dec 09:00. Not before.
    let before = Utc.with_ymd_and_hms(2026, 12, 31, 8, 59, 0).unwrap();
    assert_eq!(requests::run_once(&db, before).await.unwrap().sent, 0);
    assert_eq!(request_of(&db, stay).await.unwrap().0, "scheduled");
    for _ in 0..3 {
        requests::run_once(&db, t0()).await.unwrap();
    }
    assert_eq!(events(&db, "review_request.send").await, 1);
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &sender, t0()).await;
    drain(&db, &sender, t0()).await;
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    let email = &sent[0];
    assert_eq!(email.to_email, "camille@example.com");
    assert!(email.html.contains(r#"lang="fr""#));
    for n in 1..=5 {
        assert!(email.html.contains(&format!("?rating={n}\"")), "star {n}");
    }
    assert!(email.html.contains("5 étoiles sur 5"));
    let token = token_in(&email.html);
    assert_eq!(token.len(), 43);
    // Attribute values are HTML-escaped (`/` → `&#x2f;`), which browsers decode.
    let html = email.html.replace("&#x2f;", "/");
    assert!(html.contains(&format!("{SITE}/avis/{token}/unsubscribe")));
    assert_eq!(
        email.list_unsubscribe.as_deref(),
        Some(format!("{API}/v1/public/reviews/unsubscribe/{token}").as_str())
    );
    // No Google link in the request itself (only after the review, for everyone).
    assert!(!email.html.contains("google"));
    // The raw token is not stored: only its hash, and the outbox secret is scrubbed.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE payload::text LIKE '%' || $1 || '%'",
    )
    .bind(&token)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(leaked, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_arabic_email_is_right_to_left_with_its_own_link(db: PgPool) {
    requests_on(&db).await;
    let (_, _) = finished_stay(&db, "amina@example.com", "ar").await;
    requests::run_once(&db, t0()).await.unwrap();
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &sender, t0()).await;
    let email = &sender.sent()[0];
    assert!(email.html.contains(r#"dir="rtl""#));
    assert!(
        email
            .html
            .replace("&#x2f;", "/")
            .contains("/ar/%D8%AA%D9%82%D9%8A%D9%8A%D9%85/")
    );
    assert!(email.html.contains("5 من 5 نجوم"));
    assert!(email.text.contains("?rating=1"));
}

#[sqlx::test(migrations = "./migrations")]
async fn one_reminder_at_most_and_none_after_the_review(db: PgPool) {
    requests_on(&db).await;
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    let (answered, _) = finished_stay(&db, "lea@example.com", "fr").await;
    requests::run_once(&db, t0()).await.unwrap();
    sqlx::query("UPDATE review_requests SET status = 'completed', completed_at = now() WHERE booking_id = $1")
        .bind(answered)
        .execute(&db)
        .await
        .unwrap();
    let later = t0() + Duration::days(5) + Duration::hours(1);
    for _ in 0..2 {
        requests::run_once(&db, later).await.unwrap();
        requests::run_once(&db, later + Duration::days(3))
            .await
            .unwrap();
    }
    assert_eq!(events(&db, "review_request.remind").await, 1);
    assert_eq!(request_of(&db, stay).await.unwrap().0, "reminded");
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &sender, later).await;
    let reminders: Vec<_> = sender
        .sent()
        .into_iter()
        .filter(|e| e.subject.contains("Un mot"))
        .collect();
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].to_email, "camille@example.com");
    // Both links work for the unsubscribe page (first email and reminder).
    let hashes: (Vec<u8>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT token_hash, reminder_token_hash FROM review_requests WHERE booking_id = $1",
    )
    .bind(stay)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(hashes.1.is_some_and(|h| h != hashes.0));
}

#[sqlx::test(migrations = "./migrations")]
async fn requests_expire_after_their_lifetime(db: PgPool) {
    requests_on(&db).await;
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    requests::run_once(&db, t0()).await.unwrap();
    requests::run_once(&db, t0() + Duration::days(59))
        .await
        .unwrap();
    assert_eq!(request_of(&db, stay).await.unwrap().0, "reminded");
    requests::run_once(&db, t0() + Duration::days(61))
        .await
        .unwrap();
    assert_eq!(request_of(&db, stay).await.unwrap().0, "expired");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_returning_guest_is_asked_once_per_period(db: PgPool) {
    requests_on(&db).await;
    let tent = product(&db, "accommodation", "Khaïma", "khaima").await;
    let c = customer(&db, "frequent@example.com", "Sam", "fr").await;
    let first = booking(
        &db,
        c,
        "completed",
        "fr",
        d(2026, 12, 20),
        Some(d(2026, 12, 22)),
        tent,
        "accommodation",
        None,
    )
    .await;
    requests::run_once(&db, Utc.with_ymd_and_hms(2026, 12, 23, 10, 0, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(request_of(&db, first).await.unwrap().0, "sent");
    let second = booking(
        &db,
        c,
        "completed",
        "fr",
        d(2026, 12, 28),
        Some(d(2026, 12, 30)),
        tent,
        "accommodation",
        None,
    )
    .await;
    requests::run_once(&db, t0()).await.unwrap();
    assert_eq!(
        request_of(&db, second).await.unwrap(),
        ("cancelled".into(), Some("cooldown".into()))
    );
    assert_eq!(events(&db, "review_request.send").await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn suppressed_addresses_and_opted_out_guests_are_never_emailed(db: PgPool) {
    requests_on(&db).await;
    let mut conn = db.acquire().await.unwrap();
    suppressions::add(&mut conn, "Bounced@Example.com", SuppressionReason::Bounced)
        .await
        .unwrap();
    drop(conn);
    let (bounced, _) = finished_stay(&db, "bounced@example.com", "fr").await;
    // A guest account with "review requests" turned off.
    let (opted, _) = finished_stay(&db, "optout@example.com", "fr").await;
    let user_id = crate::common::create_user(&db, "optout@example.com", "x", false, None).await;
    sqlx::query("UPDATE customers SET user_id = $1 WHERE email = 'optout@example.com'")
        .bind(user_id)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO notification_preferences (user_id, category, channel, enabled) VALUES ($1, 'reviews', 'email', false)")
        .bind(user_id)
        .execute(&db)
        .await
        .unwrap();
    requests::run_once(&db, t0()).await.unwrap();
    assert_eq!(
        request_of(&db, bounced).await.unwrap(),
        ("suppressed".into(), Some("bounced".into()))
    );
    assert_eq!(
        request_of(&db, opted).await.unwrap(),
        ("suppressed".into(), Some("preference".into()))
    );
    assert_eq!(events(&db, "review_request.send").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn one_click_unsubscribe_stops_the_reminder(db: PgPool) {
    requests_on(&db).await;
    let app = TestApp::new(db.clone()).await;
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    requests::run_once(&db, t0()).await.unwrap();
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &sender, t0()).await;
    let token = token_in(&sender.sent()[0].html);
    let uri = format!("/v1/public/reviews/unsubscribe/{token}");

    // Opening the page (or a mail scanner following the link) changes nothing.
    let (status, body) = app.request(Method::GET, &uri, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unsubscribed"], false);
    assert!(body.get("email").is_none());
    // RFC 8058: the mailbox provider POSTs, without Origin, with a form body.
    let (status, _, body) = app
        .send(
            Method::POST,
            &uri,
            None,
            &[("content-type", "application/x-www-form-urlencoded".into())],
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unsubscribed"], true);
    assert_eq!(request_of(&db, stay).await.unwrap().0, "suppressed");
    requests::run_once(&db, t0() + Duration::days(6))
        .await
        .unwrap();
    assert_eq!(events(&db, "review_request.remind").await, 0);

    // Unknown or malformed tokens look the same.
    let (status, _) = app
        .request(
            Method::POST,
            "/v1/public/reviews/unsubscribe/nope",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let fake = "a".repeat(43);
    let (status, _) = app
        .request(
            Method::GET,
            &format!("/v1/public/reviews/unsubscribe/{fake}"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_full_refund_after_the_stay_cancels_the_open_request(db: PgPool) {
    requests_on(&db).await;
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    requests::run_once(&db, t0()).await.unwrap();
    sqlx::query("UPDATE bookings SET amount_paid_minor = 0 WHERE id = $1")
        .bind(stay)
        .execute(&db)
        .await
        .unwrap();
    let mut conn = db.acquire().await.unwrap();
    requests::after_refund(&mut conn, stay).await.unwrap();
    assert_eq!(
        request_of(&db, stay).await.unwrap(),
        ("cancelled".into(), Some("refunded".into()))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_can_ask_for_a_review_only_when_the_stay_is_over(db: PgPool) {
    requests_on(&db).await;
    let (stay, tent) = finished_stay(&db, "camille@example.com", "fr").await;
    let c = customer(&db, "future@example.com", "Futur", "fr").await;
    let upcoming = booking(
        &db,
        c,
        "confirmed",
        "fr",
        d(2027, 2, 1),
        Some(d(2027, 2, 3)),
        tent,
        "accommodation",
        None,
    )
    .await;
    let err = requests::request_now(&db, upcoming, None, t0())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        requests::RequestError::NotEligible(requests::NotEligible::Status)
    ));

    // Another address typed by staff; sent at once (10:00 is inside the window).
    requests::request_now(&db, stay, Some("camille.pro@example.com"), t0())
        .await
        .unwrap();
    assert_eq!(request_of(&db, stay).await.unwrap().0, "sent");
    let sender = Arc::new(RecordingSender::default());
    drain(&db, &sender, t0()).await;
    assert_eq!(sender.sent()[0].to_email, "camille.pro@example.com");
    // The job does not send it again.
    requests::run_once(&db, t0()).await.unwrap();
    assert_eq!(events(&db, "review_request.send").await, 1);
    // Resend: once.
    let id: Uuid = sqlx::query_scalar("SELECT id FROM review_requests WHERE booking_id = $1")
        .bind(stay)
        .fetch_one(&db)
        .await
        .unwrap();
    requests::resend(&db, id, t0()).await.unwrap();
    assert!(matches!(
        requests::resend(&db, id, t0()).await.unwrap_err(),
        requests::RequestError::AlreadyResent
    ));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_database_refuses_reviews_that_break_the_rules(db: PgPool) {
    requests_on(&db).await;
    let tent = product(&db, "accommodation", "Khaïma", "khaima").await;
    let insert = |sql: &'static str| {
        let db = db.clone();
        async move { sqlx::query(sql).bind(tent).execute(&db).await }
    };
    // Rejected without a reason.
    assert!(insert("INSERT INTO reviews (author_name, display_name, locale, rating, status, product_id, subject_type) VALUES ('A B', 'A B.', 'fr', 2, 'rejected', $1, 'product')").await.is_err());
    // Approved without a publication date.
    assert!(insert("INSERT INTO reviews (author_name, display_name, locale, rating, status, product_id, subject_type) VALUES ('A B', 'A B.', 'fr', 5, 'approved', $1, 'product')").await.is_err());
    // A camp review cannot name a product, a product review must.
    assert!(insert("INSERT INTO reviews (author_name, display_name, locale, rating, product_id, subject_type) VALUES ('A B', 'A B.', 'fr', 5, $1, 'camp')").await.is_err());
    // Reviews copied from Google are never stored.
    assert!(insert("INSERT INTO reviews (author_name, display_name, locale, rating, product_id, subject_type, source) VALUES ('A B', 'A B.', 'fr', 5, $1, 'product', 'google')").await.is_err());
    // An empty public name.
    assert!(insert("INSERT INTO reviews (author_name, display_name, locale, rating, product_id, subject_type) VALUES ('A B', '  ', 'fr', 5, $1, 'product')").await.is_err());

    // One review per request and subject.
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    requests::run_once(&db, t0()).await.unwrap();
    let request: Uuid = sqlx::query_scalar("SELECT id FROM review_requests WHERE booking_id = $1")
        .bind(stay)
        .fetch_one(&db)
        .await
        .unwrap();
    let review = |product: Option<Uuid>| {
        let db = db.clone();
        async move {
            sqlx::query("INSERT INTO reviews (request_id, author_name, display_name, locale, rating, product_id, subject_type)
                         VALUES ($1, 'Camille Durand', 'Camille D.', 'fr', 4, $2, CASE WHEN $2 IS NULL THEN 'camp' ELSE 'product' END)")
                .bind(request)
                .bind(product)
                .execute(&db)
                .await
        }
    };
    review(None).await.unwrap();
    review(Some(tent)).await.unwrap();
    assert!(review(None).await.is_err(), "second camp review");
    assert!(review(Some(tent)).await.is_err(), "second product review");
    // Manual reviews (no request) are not limited.
    for _ in 0..2 {
        sqlx::query("INSERT INTO reviews (author_name, display_name, locale, rating, source) VALUES ('Livre d''or', 'Voyageur', 'fr', 5, 'manual')")
            .execute(&db)
            .await
            .unwrap();
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_summary_counts_published_reviews_without_incentives(db: PgPool) {
    requests_on(&db).await;
    let tent = product(&db, "accommodation", "Khaïma", "khaima").await;
    let add = |rating: i16,
               status: &'static str,
               sub: serde_json::Value,
               incentive: Option<&'static str>| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO reviews (author_name, display_name, locale, rating, status, sub_ratings, product_id, subject_type,
                                      published_at, rejection_reason, incentive_disclosure)
                 VALUES ('A B', 'A B.', 'fr', $1, $2, $3, $4, 'product',
                         CASE WHEN $2 = 'approved' THEN now() END, CASE WHEN $2 = 'rejected' THEN 'spam' END, $5)",
            )
            .bind(rating)
            .bind(status)
            .bind(sub)
            .bind(tent)
            .bind(incentive)
            .execute(&db)
            .await
            .unwrap();
        }
    };
    add(
        5,
        "approved",
        serde_json::json!({"comfort": 5, "value": 4}),
        None,
    )
    .await;
    add(4, "approved", serde_json::json!({"comfort": 4}), None).await;
    add(2, "approved", serde_json::json!({}), None).await;
    add(1, "rejected", serde_json::json!({"comfort": 1}), None).await;
    add(1, "pending", serde_json::json!({}), None).await;
    add(
        5,
        "approved",
        serde_json::json!({}),
        Some("Réduction de 10 % offerte"),
    )
    .await;
    let mut conn = db.acquire().await.unwrap();
    summary::rebuild(&mut conn, Some(tent)).await.unwrap();
    summary::rebuild(&mut conn, None).await.unwrap();
    let (count, avg, histogram, subs): (i32, f64, Vec<i32>, serde_json::Value) = sqlx::query_as(
        "SELECT review_count, rating_avg::float8, rating_histogram, sub_rating_avgs FROM review_summaries WHERE product_id = $1",
    )
    .bind(tent)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(count, 3);
    assert!((avg - 3.67).abs() < 0.001, "{avg}");
    assert_eq!(histogram, vec![0, 1, 0, 1, 1]);
    assert_eq!(subs["comfort"]["count"], 2);
    assert_eq!(subs["comfort"]["avg"].as_f64(), Some(4.5));
    assert_eq!(subs["value"]["count"], 1);
    // The camp has its own (empty) summary row: one row per subject, rebuilt idempotently.
    summary::rebuild(&mut conn, None).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM review_summaries")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(rows, 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn requests_are_off_until_the_owner_turns_them_on(db: PgPool) {
    let (stay, _) = finished_stay(&db, "camille@example.com", "fr").await;
    let report = requests::run_once(&db, t0()).await.unwrap();
    assert_eq!(report.planned, 0);
    assert!(request_of(&db, stay).await.is_none());
    requests_on(&db).await;
    assert_eq!(requests::run_once(&db, t0()).await.unwrap().planned, 1);
}
