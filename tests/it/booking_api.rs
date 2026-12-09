//! The public booking API end to end (real router, Postgres, Redis; fake payment provider).

use crate::common::{TestApp, fixtures::*};
use axum::http::{Method, StatusCode};
use chrono::Utc;
use mouzoun_api::services::{
    booking,
    payments::{self, fake, stripe},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn open_booking(db: &PgPool) {
    sqlx::query("UPDATE settings SET value = 'true' WHERE key = 'booking.enabled'")
        .execute(db)
        .await
        .unwrap();
}

async fn rate_plan(db: &PgPool) -> Uuid {
    let policy: Uuid = sqlx::query_scalar(
        "INSERT INTO cancellation_policies (code, rules) VALUES ('flex', $1) RETURNING id",
    )
    .bind(json!([
        {"min_hours_before": 168, "refund_percent": 100},
        {"min_hours_before": 0, "refund_percent": 0}
    ]))
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO rate_plans (code, cancellation_policy_id, payment_mode, deposit_type, deposit_percent)
         VALUES ('flexible', $1, 'optional_online', 'percent', 30) RETURNING id",
    )
    .bind(policy)
    .fetch_one(db)
    .await
    .unwrap()
}

fn stay(product: Uuid, adult: Uuid) -> Value {
    json!({ "kind": "stay", "product_id": product, "arrival": "2027-02-10", "departure": "2027-02-12",
            "guests": [{ "guest_category_id": adult, "count": 2 }] })
}

fn customer() -> Value {
    json!({ "first_name": "Amina", "last_name": "Test", "email": "amina@example.com", "phone": "+212 600 000 000",
            "country_code": "MA" })
}

async fn quote(app: &TestApp, items: Value) -> Value {
    let (status, body) = app
        .request(
            Method::POST,
            "/v1/quote",
            Some(json!({ "items": items })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn checkout(
    app: &TestApp,
    items: Value,
    token: &str,
    option: &str,
    key: &str,
) -> (StatusCode, Value) {
    let (status, _, body) = app
        .send(
            Method::POST,
            "/v1/checkout",
            Some(json!({
                "items": items, "quote_token": token, "customer": customer(), "payment_option": option,
                "accept_terms": true,
            })),
            &[("idempotency-key", key.to_string())],
        )
        .await;
    (status, body)
}

#[sqlx::test(migrations = "./migrations")]
async fn deposit_checkout_payment_webhook_view_and_cancellation(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    open_booking(&db).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "unit", 1).await;
    let items = json!([stay(tent, guests.adult)]);

    let q = quote(&app, items.clone()).await;
    assert_eq!(q["quote"]["total_minor"], 6_000);
    let token = q["quote_token"].as_str().unwrap().to_string();

    let (status, first) = checkout(&app, items.clone(), &token, "deposit", "key-1").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["booking"]["status"], "awaiting_payment");
    assert_eq!(first["booking"]["due_now_minor"], 1_800);
    assert!(
        first["payment"]["client_secret"]
            .as_str()
            .unwrap()
            .starts_with("fake_pi_")
    );
    // A double click (same Idempotency-Key) never books twice.
    let (_, again) = checkout(&app, items.clone(), &token, "deposit", "key-1").await;
    assert_eq!(again["booking"]["reference"], first["booking"]["reference"]);
    let bookings: i64 = sqlx::query_scalar("SELECT count(*) FROM bookings")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(bookings, 1);

    let reference = first["booking"]["reference"].as_str().unwrap();
    let access = first["access_token"].as_str().unwrap();
    let (status, s) = app
        .request(
            Method::GET,
            &format!("/v1/bookings/{reference}/status?t={access}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        (status, s["status"].as_str()),
        (StatusCode::OK, Some("awaiting_payment"))
    );
    let (status, _) = app
        .request(
            Method::GET,
            &format!("/v1/bookings/{reference}?t=wrong"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The provider confirms the payment (fake provider = same webhook processing).
    let payment_id = first["payment"]["payment_id"].as_str().unwrap();
    let (status, _) = app
        .request(
            Method::POST,
            &format!("/v1/payments/fake/{payment_id}/succeed"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, view) = app
        .request(
            Method::GET,
            &format!("/v1/bookings/{reference}?t={access}"),
            None,
            None,
        )
        .await;
    assert_eq!(view["status"], "confirmed");
    assert_eq!(view["totals"]["paid_minor"], 1_800);
    assert_eq!(view["totals"]["balance_minor"], 4_200);
    assert_eq!(view["can"]["pay"], true);

    // A duplicate webhook delivery is processed once.
    let provider_payment_id: String =
        sqlx::query_scalar("SELECT provider_payment_id FROM payments WHERE id = $1::uuid")
            .bind(payment_id)
            .fetch_one(&db)
            .await
            .unwrap();
    let event = json!({ "id": "evt_dup", "type": "payment_intent.succeeded",
                        "data": { "object": { "id": provider_payment_id, "amount_received": 1800 } } });
    let body = serde_json::to_vec(&event).unwrap();
    for _ in 0..2 {
        let signature = stripe::sign(&body, fake::WEBHOOK_SECRET, Utc::now().timestamp());
        let (status, _, _) = app
            .send(
                Method::POST,
                "/v1/payments/webhooks/fake",
                Some(event.clone()),
                &[("stripe-signature", signature)],
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (events, confirmed): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM payment_webhook_events WHERE event_id = 'evt_dup' AND processed_at IS NOT NULL),
                (SELECT count(*) FROM booking_status_history WHERE to_status = 'confirmed')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((events, confirmed), (1, 1));
    // A forged signature is refused.
    let (status, _, _) = app
        .send(
            Method::POST,
            "/v1/payments/webhooks/fake",
            Some(event),
            &[("stripe-signature", "t=1,v1=00".into())],
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Cancelling more than 7 days ahead: everything paid comes back, shown before confirming.
    let (_, preview) = app
        .request(
            Method::GET,
            &format!("/v1/bookings/{reference}/cancellation?t={access}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        (preview["allowed"].clone(), preview["refund_minor"].clone()),
        (json!(true), json!(1_800))
    );
    let (status, cancelled) = app
        .request(
            Method::POST,
            &format!("/v1/bookings/{reference}/cancel?t={access}"),
            Some(json!({ "reason": "plans changed" })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["refund_minor"], 1_800);
    assert_eq!(cancelled["refunds"][0]["status"], "succeeded");
    assert_eq!(
        reserved_nights(&db, tent, d(2027, 2, 10), d(2027, 2, 12)).await,
        vec![0, 0]
    );
    let (_, view) = app
        .request(
            Method::GET,
            &format!("/v1/bookings/{reference}?t={access}"),
            None,
            None,
        )
        .await;
    assert_eq!(
        (
            view["status"].as_str(),
            view["totals"]["paid_minor"].as_i64()
        ),
        (Some("cancelled"), Some(0))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn stale_quotes_closed_booking_and_pay_at_camp(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "pool", 2).await;
    let items = json!([stay(tent, guests.adult)]);
    let token = quote(&app, items.clone()).await["quote_token"]
        .as_str()
        .unwrap()
        .to_string();

    // booking.enabled = false (seeded default): the funnel is closed, never broken.
    let (status, body) = checkout(&app, items.clone(), &token, "on_site", "k1").await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("booking_closed"))
    );
    open_booking(&db).await;
    app.state.cache.delete(["settings:booking"]).await;

    // A token for another basket (or tampered) is not trusted: the current price comes back.
    let other = json!([{ "kind": "stay", "product_id": tent, "arrival": "2027-02-10", "departure": "2027-02-11",
                         "guests": [{ "guest_category_id": guests.adult, "count": 2 }] }]);
    let (status, body) = checkout(&app, other, &token, "on_site", "k2").await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("quote_expired"))
    );
    assert_eq!(body["error"]["details"]["quote"]["total_minor"], 3_000);

    // Pay at the camp: confirmed at once, no payment.
    let (status, body) = checkout(&app, items, &token, "on_site", "k3").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["booking"]["status"], "confirmed");
    assert!(body["payment"].is_null());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_payment_after_the_hold_expired_is_refunded(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    open_booking(&db).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "unit", 1).await;
    let items = json!([stay(tent, guests.adult)]);
    let token = quote(&app, items.clone()).await["quote_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, created) = checkout(&app, items, &token, "full", "late").await;
    let payment_id = created["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();

    sqlx::query("UPDATE bookings SET hold_expires_at = now() - interval '1 minute'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(booking::expire_holds(&db, Utc::now(), 10).await.unwrap(), 1);
    assert_eq!(
        reserved_nights(&db, tent, d(2027, 2, 10), d(2027, 2, 12)).await,
        vec![0, 0]
    );

    let (status, _) = app
        .request(
            Method::POST,
            &format!("/v1/payments/fake/{payment_id}/succeed"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (booking_status, paid, refund, task): (String, i64, String, i64) = sqlx::query_as(
        "SELECT b.status, b.amount_paid_minor,
                (SELECT status FROM refunds LIMIT 1),
                (SELECT count(*) FROM staff_tasks WHERE kind = 'payment_after_expiry')
         FROM bookings b",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        (booking_status.as_str(), paid, refund.as_str(), task),
        ("expired", 0, "succeeded", 1)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_basket_reprices_and_reports_changes(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "pool", 2).await;
    let (status, headers, body) = app
        .send(
            Method::POST,
            "/v1/cart/items",
            Some(stay(tent, guests.adult)),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["quote"]["total_minor"], 6_000);
    let cookie = headers
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert!(cookie.starts_with("__Host-mz_cart="), "{cookie}");

    sqlx::query("UPDATE prices SET amount_minor = 3500 WHERE product_id = $1")
        .bind(tent)
        .execute(&db)
        .await
        .unwrap();
    let (_, _, body) = app
        .send(Method::GET, "/v1/cart", None, &[("cookie", cookie.clone())])
        .await;
    assert_eq!(body["quote"]["total_minor"], 7_000);
    assert_eq!(body["notices"][0]["code"], "price_changed");
    assert_eq!(
        (
            body["notices"][0]["old_minor"].as_i64(),
            body["notices"][0]["new_minor"].as_i64()
        ),
        (Some(6_000), Some(7_000))
    );
    // Seen once: no notice the next time.
    let (_, _, body) = app
        .send(Method::GET, "/v1/cart", None, &[("cookie", cookie.clone())])
        .await;
    assert_eq!(body["notices"], json!([]));

    let item = body["items"][0]["id"].as_str().unwrap().to_string();
    let (_, _, body) = app
        .send(
            Method::DELETE,
            &format!("/v1/cart/items/{item}"),
            None,
            &[("cookie", cookie)],
        )
        .await;
    assert_eq!(body["count"], 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn find_my_booking_sends_a_single_use_link(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    open_booking(&db).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "pool", 2).await;
    let items = json!([stay(tent, guests.adult)]);
    let token = quote(&app, items.clone()).await["quote_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, created) = checkout(&app, items, &token, "on_site", "find").await;
    let reference = created["booking"]["reference"].as_str().unwrap();

    // Wrong email: same answer, no email.
    let (status, _) = app
        .request(
            Method::POST,
            "/v1/bookings/find",
            Some(json!({ "reference": reference, "email": "x@y.zz" })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, _) = app
        .request(
            Method::POST,
            "/v1/bookings/find",
            Some(json!({ "reference": reference.to_lowercase(), "email": "AMINA@example.com" })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let links: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM outbox_events WHERE event_type = 'booking.access_requested'",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(links.len(), 1);
    let magic = links[0]["secret"]["token"].as_str().unwrap();

    let (status, body) = app
        .request(
            Method::POST,
            &format!("/v1/bookings/{reference}/access"),
            Some(json!({ "token": magic })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["access_token"], created["access_token"]);
    let (status, body) = app
        .request(
            Method::POST,
            &format!("/v1/bookings/{reference}/access"),
            Some(json!({ "token": magic })),
            None,
        )
        .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::GONE, Some("link_expired"))
    );
}

async fn signed_webhook(app: &TestApp, event: Value) -> StatusCode {
    let body = serde_json::to_vec(&event).unwrap();
    let signature = stripe::sign(&body, fake::WEBHOOK_SECRET, Utc::now().timestamp());
    let (status, _, _) = app
        .send(
            Method::POST,
            "/v1/payments/webhooks/fake",
            Some(event),
            &[("stripe-signature", signature)],
        )
        .await;
    status
}

#[sqlx::test(migrations = "./migrations")]
async fn expired_holds_cancel_their_payment_and_disputes_reach_staff(db: PgPool) {
    let app = TestApp::new(db.clone()).await;
    open_booking(&db).await;
    rate_plan(&db).await;
    let guests = guest_ids(&db).await;
    let tent = accommodation(&db, "unit", 2).await;
    let items = json!([stay(tent, guests.adult)]);
    let token = quote(&app, items.clone()).await["quote_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, created) = checkout(&app, items.clone(), &token, "full", "abandoned").await;
    let abandoned = created["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // The guest leaves: the hold expires and the open payment is cancelled at the provider.
    sqlx::query("UPDATE bookings SET hold_expires_at = now() - interval '1 minute'")
        .execute(&db)
        .await
        .unwrap();
    booking::expire_holds(&db, Utc::now(), 10).await.unwrap();
    assert_eq!(
        payments::cancel_abandoned(&db, &app.state.payments, 10)
            .await
            .unwrap(),
        1
    );
    let status: String = sqlx::query_scalar("SELECT status FROM payments WHERE id = $1::uuid")
        .bind(&abandoned)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
    assert_eq!(
        payments::cancel_abandoned(&db, &app.state.payments, 10)
            .await
            .unwrap(),
        0,
        "once"
    );

    // A second booking is paid, then disputed by the guest's bank.
    let token = quote(&app, items.clone()).await["quote_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, created) = checkout(&app, items, &token, "full", "paid").await;
    let paid = created["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, _) = app
        .request(
            Method::POST,
            &format!("/v1/payments/fake/{paid}/succeed"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let intent: String =
        sqlx::query_scalar("SELECT provider_payment_id FROM payments WHERE id = $1::uuid")
            .bind(&paid)
            .fetch_one(&db)
            .await
            .unwrap();
    let dispute = json!({ "id": "evt_dispute", "type": "charge.dispute.created", "data": { "object": {
        "id": "dp_1", "payment_intent": intent, "amount": 6000, "reason": "fraudulent",
        "evidence_details": { "due_by": 1_900_000_000 } } } });
    assert_eq!(signed_webhook(&app, dispute.clone()).await, StatusCode::OK);
    assert_eq!(
        signed_webhook(&app, dispute).await,
        StatusCode::OK,
        "redelivery"
    );
    let (tasks, reason): (i64, String) = sqlx::query_as(
        "SELECT count(*), max(details->>'reason') FROM staff_tasks WHERE kind = 'dispute'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((tasks, reason.as_str()), (1, "fraudulent"));

    // A payment cancelled from the provider's side is recorded as such.
    let (_, created) = {
        let items = json!([stay(tent, guests.adult)]);
        let token = quote(&app, items.clone()).await["quote_token"]
            .as_str()
            .unwrap()
            .to_string();
        checkout(&app, items, &token, "full", "canceled").await
    };
    let open = created["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let intent: String =
        sqlx::query_scalar("SELECT provider_payment_id FROM payments WHERE id = $1::uuid")
            .bind(&open)
            .fetch_one(&db)
            .await
            .unwrap();
    let canceled = json!({ "id": "evt_cancel", "type": "payment_intent.canceled", "data": { "object": { "id": intent } } });
    assert_eq!(signed_webhook(&app, canceled).await, StatusCode::OK);
    let status: String = sqlx::query_scalar("SELECT status FROM payments WHERE id = $1::uuid")
        .bind(&open)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
}

// ---- Analytics: the server records the conversion ------------------------------------------------

mod conversions {
    use super::*;
    use mouzoun_api::{
        services::analytics::{
            conversions::{self, ConversionHandler},
            ingest,
        },
        worker::{Registry, process_batch},
    };
    use std::sync::Arc;

    const UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Mobile/15E148 Safari/604.1";

    pub async fn drain_outbox(app: &TestApp) {
        let r = Registry::new().register(Arc::new(ConversionHandler::new(app.state.cache.clone())));
        let at = Utc::now() + chrono::Duration::seconds(5);
        while process_batch(&app.db, &r, 50, 8, at).await.unwrap().claimed > 0 {}
        // The conversions are recorded a minute later (the job).
        conversions::run_due(
            &app.db,
            &app.state.cache,
            Utc::now() + conversions::DELAY * 2,
        )
        .await
        .unwrap();
    }

    /// The visitor's request headers: IP, user agent, and for Level B the consent and visitor
    /// cookies.
    fn headers(level_b: Option<(&str, &str)>, key: &str) -> Vec<(&'static str, String)> {
        let mut h = vec![
            ("x-forwarded-for", "196.200.131.77".to_string()),
            ("user-agent", UA.to_string()),
            ("idempotency-key", key.to_string()),
        ];
        if let Some((consent, vid)) = level_b {
            h.push(("cookie", format!("mz_consent={consent}; mz_vid={vid}")));
        }
        h
    }

    async fn checkout_measured(
        app: &TestApp,
        items: Value,
        token: &str,
        option: &str,
        analytics: Value,
        headers: &[(&str, String)],
    ) -> Value {
        let (status, _, body) = app
            .send(
                Method::POST,
                "/v1/checkout",
                Some(json!({
                    "items": items, "quote_token": token, "customer": customer(), "payment_option": option,
                    "accept_terms": true, "analytics": analytics,
                })),
                headers,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    #[derive(Debug, sqlx::FromRow)]
    struct Conversion {
        name: String,
        level: String,
        funnel: Option<String>,
        step: Option<i16>,
        item_id: Option<Uuid>,
        value_minor: Option<i64>,
        channel: String,
        props: Value,
        row: Value,
    }

    async fn conversions(db: &PgPool) -> Vec<Conversion> {
        sqlx::query_as(
            "SELECT name, level::text AS level, funnel, step, item_id, value_minor, channel, props,
                    to_jsonb(e) - 'session_key' - 'visitor_key' AS row
             FROM analytics_events e WHERE name IN ('purchase', 'booking_request_submitted', 'order_placed')",
        )
        .fetch_all(db)
        .await
        .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_paid_booking_is_one_purchase_without_ids_and_level_b_is_attributed(db: PgPool) {
        let app = TestApp::new(db.clone()).await;
        open_booking(&db).await;
        rate_plan(&db).await;
        let guests = guest_ids(&db).await;
        let tent = accommodation(&db, "unit", 1).await;
        let items = json!([stay(tent, guests.adult)]);
        let token = quote(&app, items.clone()).await["quote_token"]
            .as_str()
            .unwrap()
            .to_string();

        // Full measurement accepted: the visit starts on an Instagram campaign link.
        let now = Utc::now();
        let consent = format!("1.{}.111.{}", Uuid::new_v4(), now.timestamp() - 60);
        let (vid, sid) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        let mut h = headers(Some((&consent, &vid)), "k-b");
        h.retain(|(k, _)| *k != "idempotency-key");
        let batch = json!({ "level": "B", "sid": sid, "locale": "fr", "sent_at": now.timestamp_millis(), "events": [
            { "name": "page_view", "t": now.timestamp_millis() - 1000, "route_name": "stays-slug___fr",
              "path": "/fr/stays/tente?utm_source=instagram&utm_medium=social&utm_campaign=printemps" } ] });
        let (status, _, _) = app.send(Method::POST, "/v1/collect", Some(batch), &h).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        ingest::drain(&app.db, &app.state.cache).await.unwrap();

        let first = checkout_measured(
            &app,
            items.clone(),
            &token,
            "deposit",
            json!({ "level": "B", "sid": sid, "locale": "fr" }),
            &headers(Some((&consent, &vid)), "k-b"),
        )
        .await;
        // Awaiting payment: nothing yet.
        drain_outbox(&app).await;
        assert!(conversions(&db).await.is_empty());

        let payment_id = first["payment"]["payment_id"].as_str().unwrap();
        let (status, _) = app
            .request(
                Method::POST,
                &format!("/v1/payments/fake/{payment_id}/succeed"),
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        drain_outbox(&app).await;

        let rows = conversions(&db).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let c = &rows[0];
        assert_eq!(
            (
                c.name.as_str(),
                c.level.as_str(),
                c.funnel.as_deref(),
                c.step
            ),
            ("purchase", "B", Some("booking"), Some(4))
        );
        assert_eq!((c.item_id, c.value_minor), (Some(tent), Some(6_000)));
        assert_eq!(c.props["deposit_minor"], 1_800);
        assert_eq!(
            (c.props["nights"].as_i64(), c.props["party_size"].as_i64()),
            (Some(2), Some(2))
        );
        // No booking, customer or payment id, no reference or email anywhere in the row.
        let (booking_id, customer_id, reference): (Uuid, Uuid, String) =
            sqlx::query_as("SELECT id, customer_id, reference FROM bookings")
                .fetch_one(&db)
                .await
                .unwrap();
        let text = c.row.to_string();
        for secret in [
            booking_id.to_string(),
            customer_id.to_string(),
            reference,
            payment_id.to_string(),
            "amina".into(),
        ] {
            assert!(
                !text.to_lowercase().contains(&secret.to_lowercase()),
                "{secret} in {text}"
            );
        }
        // Level B: the session's source is written on the booking (no visitor or session id).
        let attribution: Value = sqlx::query_scalar("SELECT attribution FROM bookings")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(attribution["channel"], c.channel.as_str());
        assert_eq!(attribution["source"], "instagram");
        assert_eq!(attribution["campaign"], "printemps");
        assert_eq!(attribution["landing_page_route"], "stays-slug___fr");
        assert_eq!(attribution["device_class"], "mobile");
        let keys: Vec<&String> = attribution.as_object().unwrap().keys().collect();
        assert!(
            keys.iter()
                .all(|k| !k.contains("session") && !k.contains("visitor")),
            "{keys:?}"
        );

        // A replayed webhook and a replayed outbox event record nothing more.
        let provider_payment_id: String =
            sqlx::query_scalar("SELECT provider_payment_id FROM payments WHERE id = $1::uuid")
                .bind(payment_id)
                .fetch_one(&db)
                .await
                .unwrap();
        let event = json!({ "id": "evt_replay", "type": "payment_intent.succeeded",
                            "data": { "object": { "id": provider_payment_id, "amount_received": 1800 } } });
        signed_webhook(&app, event).await;
        sqlx::query(
            "UPDATE outbox_events SET processed_at = NULL WHERE event_type LIKE 'booking.%'",
        )
        .execute(&db)
        .await
        .unwrap();
        drain_outbox(&app).await;
        assert_eq!(conversions(&db).await.len(), 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn pay_at_camp_is_a_level_a_purchase_without_attribution(db: PgPool) {
        let app = TestApp::new(db.clone()).await;
        open_booking(&db).await;
        rate_plan(&db).await;
        let guests = guest_ids(&db).await;
        let tent = accommodation(&db, "pool", 2).await;
        let items = json!([stay(tent, guests.adult)]);
        let token = quote(&app, items.clone()).await["quote_token"]
            .as_str()
            .unwrap()
            .to_string();
        // An automated browser (navigator.webdriver) browses first: its checkout is a bot's too.
        let now = Utc::now();
        let mut h = headers(None, "unused");
        h.retain(|(k, _)| *k != "idempotency-key");
        let batch = json!({ "level": "A", "locale": "fr", "sent_at": now.timestamp_millis(), "webdriver": true,
                            "events": [{ "name": "page_view", "t": now.timestamp_millis() - 1000, "path": "/fr" }] });
        let (status, _, _) = app.send(Method::POST, "/v1/collect", Some(batch), &h).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        ingest::drain(&app.db, &app.state.cache).await.unwrap();
        // Level B asked without the consent cookie: the server downgrades to A.
        let body = checkout_measured(
            &app,
            items.clone(),
            &token,
            "on_site",
            json!({ "level": "B", "sid": Uuid::new_v4(), "locale": "fr" }),
            &headers(None, "k-a"),
        )
        .await;
        assert_eq!(body["booking"]["status"], "confirmed");
        drain_outbox(&app).await;
        let rows = conversions(&db).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            (rows[0].name.as_str(), rows[0].level.as_str()),
            ("purchase", "A")
        );
        assert_eq!(rows[0].props["payment_type"], "on_site");
        assert_eq!(rows[0].row["is_bot"], true);
        let attribution: Option<Value> = sqlx::query_scalar("SELECT attribution FROM bookings")
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(attribution.is_none());

        // A checkout without the measurement context (refused, or the API alone) records nothing.
        let (status, _) = checkout(&app, items, &token, "on_site", "k-none").await;
        assert_eq!(status, StatusCode::OK);
        drain_outbox(&app).await;
        assert_eq!(conversions(&db).await.len(), 1);
        // ... at once: the conversion does not wait for a context that will never come.
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM outbox_events WHERE event_type LIKE 'booking.%' AND processed_at IS NULL",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(waiting, 0);
    }
}
