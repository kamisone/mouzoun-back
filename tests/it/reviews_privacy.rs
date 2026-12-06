//! Guest reviews and privacy (brief §10): erasure anonymises (text and rating stay, name, links,
//! photos and addresses go), technical data is purged after its retention, published reviews are
//! archived after `reviews.retention_years`. Also the go-live items: templates and policy page
//! confirmed by the owner, then review requests (last).

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use chrono::{Duration, Months, Utc};
use mouzoun_api::services::{
    accounts::privacy::anonymize, email::sender::RecordingSender, reviews::privacy,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    common::create_user,
    reviews_admin::{
        drain, in_public_bucket, patch, pending_review, review_with_photos, visibility,
    },
    reviews_public::app,
};

/// The customer of a review, given an account (as a guest who signed up would have).
async fn account_of(db: &PgPool, review: Uuid) -> (Uuid, String) {
    let (customer, email): (Uuid, String) = sqlx::query_as(
        "SELECT c.id, c.email::text FROM reviews r JOIN customers c ON c.id = r.customer_id WHERE r.id = $1",
    )
    .bind(review)
    .fetch_one(db)
    .await
    .unwrap();
    let user = create_user(db, &email, "x", false, None).await;
    sqlx::query("UPDATE customers SET user_id = $2 WHERE id = $1")
        .bind(customer)
        .bind(user)
        .execute(db)
        .await
        .unwrap();
    (user, email)
}

#[sqlx::test(migrations = "./migrations")]
async fn erasure_keeps_the_review_but_not_the_person(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, first, _) = review_with_photos(&app).await;
    sqlx::query("UPDATE reviews SET ip_hash = '\\x0102'::bytea WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    patch(&app, id, json!({ "status": "approved" })).await;
    drain(&app, &sender).await;
    assert!(in_public_bucket(&app, first).await);
    let (user, email) = account_of(&app.db, id).await;

    let mut tx = app.db.begin().await.unwrap();
    anonymize(&mut tx, user, Utc::now()).await.unwrap();
    tx.commit().await.unwrap();
    drain(&app, &sender).await;

    let r: (String, String, Option<Uuid>, Option<Vec<u8>>, String, i16, String) = sqlx::query_as(
        "SELECT display_name, author_name, customer_id, ip_hash, body, rating, status FROM reviews WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(r.0, "Voyageur", "the public name, in the review's language");
    assert_eq!(r.1, "");
    assert_eq!(r.2, None);
    assert_eq!(r.3, None);
    assert!(r.4.contains("Une nuit magnifique"), "the text stays");
    assert_eq!(
        (r.5, r.6.as_str()),
        (5, "approved"),
        "the rating stays online"
    );
    // Photos: private and trashed, out of the public bucket.
    assert_eq!(visibility(&app.db, first).await, ("private".into(), true));
    assert!(!in_public_bucket(&app, first).await);
    // The address is suppressed for good, and the request no longer holds it.
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM review_email_suppressions WHERE email = $1")
            .bind(&email)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(reason, "erasure");
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM review_requests WHERE email = $1::text::citext")
            .bind(&email)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(left, 0);
    // Still listed publicly, under the anonymous name.
    let (_, list) = app
        .request(Method::GET, "/v1/public/reviews", None, None)
        .await;
    assert_eq!(list["items"][0]["display_name"], "Voyageur", "{list}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_arabic_review_is_signed_in_arabic_after_erasure(db: PgPool) {
    let app = app(db).await;
    let (id, _) = pending_review(&app, 4, "ar").await;
    let (user, _) = account_of(&app.db, id).await;
    let mut tx = app.db.begin().await.unwrap();
    anonymize(&mut tx, user, Utc::now()).await.unwrap();
    tx.commit().await.unwrap();
    let name: String = sqlx::query_scalar("SELECT display_name FROM reviews WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(name, "مسافر");
}

#[sqlx::test(migrations = "./migrations")]
async fn technical_data_is_purged_and_old_reviews_are_archived(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let now = Utc::now();
    let (old, _) = pending_review(&app, 5, "fr").await;
    let (recent, _) = pending_review(&app, 3, "fr").await;
    for id in [old, recent] {
        patch(&app, id, json!({ "status": "approved" })).await;
    }
    drain(&app, &sender).await;
    let long_ago = now.checked_sub_months(Months::new(12 * 5 + 1)).unwrap();
    sqlx::query(
        "UPDATE reviews SET ip_hash = '\\x01'::bytea, created_at = $2, published_at = $2 WHERE id = $1",
    )
    .bind(old)
    .bind(long_ago)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("UPDATE reviews SET ip_hash = '\\x02'::bytea WHERE id = $1")
        .bind(recent)
        .execute(&app.db)
        .await
        .unwrap();
    // The old review's request is closed and old; an old request still open keeps its address.
    sqlx::query(
        "UPDATE review_requests SET created_at = $2 WHERE id = (SELECT request_id FROM reviews WHERE id = $1)",
    )
    .bind(old)
    .bind(now - Duration::days(400))
    .execute(&app.db)
    .await
    .unwrap();
    let (_, open, _) = crate::reviews_public::open_request(&app.db, &[]).await;
    sqlx::query("UPDATE review_requests SET created_at = $2 WHERE id = $1")
        .bind(open)
        .bind(now - Duration::days(400))
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO review_reports (review_id, reason, reporter_email, ip_hash, created_at)
         VALUES ($1, 'other', 'someone@example.com', '\\x03'::bytea, $2)",
    )
    .bind(recent)
    .bind(now - Duration::days(400))
    .execute(&app.db)
    .await
    .unwrap();

    let report = privacy::retention(&app.db, now).await.unwrap();
    assert_eq!(report.archived, 1);
    assert_eq!(report.emails, 1, "only the closed request");
    assert!(report.ip_hashes >= 2);

    let rows: Vec<(Uuid, String, bool)> =
        sqlx::query_as("SELECT id, status, ip_hash IS NULL FROM reviews ORDER BY created_at")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(rows[0], (old, "archived".into(), true));
    assert_eq!(
        rows[1],
        (recent, "approved".into(), false),
        "recent data stays"
    );
    let email: String = sqlx::query_scalar("SELECT email::text FROM review_requests WHERE id = $1")
        .bind(open)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(
        !email.ends_with("@deleted.invalid"),
        "an open link keeps its address"
    );
    let report_row: (Option<String>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT reporter_email::text, ip_hash FROM review_reports")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(report_row, (None, None));
    // The summary counts only what is online.
    let count: i32 =
        sqlx::query_scalar("SELECT review_count FROM review_summaries WHERE product_id IS NULL")
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(count, 1);
    // Idempotent.
    let again = privacy::retention(&app.db, now).await.unwrap();
    assert_eq!((again.archived, again.emails), (0, 0));
}

fn review_items(list: &Value) -> Vec<(String, bool)> {
    list["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["key"].as_str().unwrap().starts_with("review_"))
        .map(|c| {
            (
                c["key"].as_str().unwrap().to_string(),
                c["ok"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn review_requests_come_last_after_templates_and_policy_are_checked(db: PgPool) {
    let app = app(db).await;
    let (status, list) = app
        .admin(Method::GET, "/v1/admin/booking/go-live", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let keys: Vec<&str> = list["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        &keys[keys.len() - 3..],
        ["review_templates", "review_policy", "review_requests"],
        "turning requests on is the last item"
    );
    assert!(
        list["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["key"].as_str().unwrap().starts_with("review_"))
            .all(|c| c["required"] == false),
        "advice: never blocks opening booking"
    );
    assert_eq!(
        review_items(&list),
        [
            ("review_templates".into(), false),
            ("review_policy".into(), false),
            ("review_requests".into(), false)
        ]
    );
    let policy = &list["checks"].as_array().unwrap()[keys.len() - 2];
    assert!(
        policy["details"]
            .as_array()
            .unwrap()
            .contains(&json!({ "missing": "page" }))
    );

    // Requests refuse to start before both confirmations.
    let on = json!({ "reviews.request.enabled": true });
    let (status, res) = app
        .admin(Method::PUT, "/v1/admin/settings/reviews", Some(on.clone()))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert_eq!(res["error"]["code"], "review_launch_checks");
    assert_eq!(
        res["error"]["details"]["missing"],
        json!(["templates", "policy"])
    );

    for item in ["templates", "policy"] {
        let (status, res) = app
            .admin(
                Method::PUT,
                "/v1/admin/booking/go-live/review-checks",
                Some(json!({ "item": item, "checked": true })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{res}");
    }
    let (status, res) = app
        .admin(Method::PUT, "/v1/admin/settings/reviews", Some(on))
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let (_, list) = app
        .admin(Method::GET, "/v1/admin/booking/go-live", None)
        .await;
    let items = review_items(&list);
    assert_eq!(items[0], ("review_templates".into(), true));
    assert_eq!(items[2], ("review_requests".into(), true));

    // Withdrawing a confirmation stops the requests again.
    let (_, list) = app
        .admin(
            Method::PUT,
            "/v1/admin/booking/go-live/review-checks",
            Some(json!({ "item": "policy", "checked": false })),
        )
        .await;
    assert_eq!(review_items(&list)[2], ("review_requests".into(), false));
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_logs WHERE entity_id = 'reviews.launch_checks'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(audit, 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_policy_page_reads_its_numbers_from_the_settings(db: PgPool) {
    let app = app(db).await;
    sqlx::query("UPDATE settings SET value = '72'::jsonb WHERE key = 'reviews.edit_hours'")
        .execute(&app.db)
        .await
        .unwrap();
    let mut conn = app.db.acquire().await.unwrap();
    let v = mouzoun_api::services::reviews::policy::token_values(&mut conn, "de")
        .await
        .unwrap();
    assert_eq!(v["reviews.edit_hours"], "72");
    assert_eq!(v["reviews.retention_years"], "5");
    assert_eq!(v["reviews.technical_days"], "365");
    assert!(v["reviews.reasons"].starts_with("<ul><li>"));
    // Every token of every template is known (else the page would show it raw).
    for (locale, _, _) in mouzoun_api::services::reviews::policy::TEXTS {
        let body = mouzoun_api::services::reviews::policy::template(locale).unwrap();
        let unknown = mouzoun_api::services::shop::legal_pages::unknown_tokens(&json!(body));
        assert!(unknown.is_empty(), "{locale}: {unknown:?}");
    }
}
