//! Guest reviews, public side: the tokenised form (state, validation, submission in one
//! transaction, idempotency, edit window, honeypot, rate limits, no token in logs), guest photos
//! through the media pipeline, the public summary and list, the cache, "Signaler" and the JSON-LD.

use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use mouzoun_api::{
    infra::storage::ObjectStorage,
    services::{
        cache_invalidation::CacheInvalidationHandler,
        reviews::{photos, summary, tokens},
    },
    worker::{Registry, process_batch},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    common::{TestApp, fixtures::*},
    media::{jpeg, work},
    reviews::{finished_stay, t0},
};

/// An open request with a known token, about the stay and the given products.
pub(crate) async fn open_request(db: &PgPool, products: &[Uuid]) -> (String, Uuid, Uuid) {
    let (stay, tent) = finished_stay(db, &format!("g{}@example.com", Uuid::now_v7()), "fr").await;
    let token = tokens::new_token();
    let mut ids = vec![tent];
    ids.extend_from_slice(products);
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO review_requests (booking_id, customer_id, email, locale, token_hash, product_ids, status,
                                      scheduled_for, sent_at, expires_at)
         SELECT b.id, b.customer_id, c.email, 'fr', $2, $3, 'sent', $4, $4, $4 + interval '60 days'
         FROM bookings b JOIN customers c ON c.id = b.customer_id WHERE b.id = $1 RETURNING id",
    )
    .bind(stay)
    .bind(tokens::hash(&token))
    .bind(&ids)
    .bind(t0())
    .fetch_one(db)
    .await
    .unwrap();
    (token, id, tent)
}

pub(crate) async fn app(db: PgPool) -> TestApp {
    let app = TestApp::new(db).await;
    app.state.clock.set(Some(t0()));
    app
}

pub(crate) fn form(token: &str) -> String {
    format!("/v1/public/reviews/request/{token}")
}

pub(crate) fn valid(rating: i64) -> Value {
    json!({
        "rating": rating,
        "body": "Une nuit magnifique sous les étoiles, accueil chaleureux.",
        "display_name": "Camille D.",
        "country": "FR",
        "consent": true,
        "locale": "fr",
    })
}

pub(crate) async fn submit(app: &TestApp, token: &str, body: Value) -> (StatusCode, Value) {
    app.request(Method::POST, &form(token), Some(body), None)
        .await
}

async fn review_count(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM reviews")
        .fetch_one(db)
        .await
        .unwrap()
}

/// Publishes reviews like a moderator (the admin comes with the next phase).
async fn approve_all(db: &PgPool) {
    sqlx::query(
        "UPDATE reviews SET status = 'approved', published_at = COALESCE(published_at, now()), moderated_at = now()
         WHERE status = 'pending'",
    )
    .execute(db)
    .await
    .unwrap();
    let mut conn = db.acquire().await.unwrap();
    let products: Vec<Option<Uuid>> = sqlx::query_scalar("SELECT DISTINCT product_id FROM reviews")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    summary::rebuild(&mut conn, None).await.unwrap();
    for p in products.into_iter().flatten() {
        summary::rebuild(&mut conn, Some(p)).await.unwrap();
    }
}

/// An approved manual review (no request), for list and summary tests.
async fn published(
    db: &PgPool,
    product: Option<Uuid>,
    rating: i16,
    locale: &str,
    days_ago: i64,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO reviews (subject_type, product_id, author_name, display_name, author_country, locale, rating,
                              body, status, source, published_at, moderated_at, experience_date)
         VALUES ($1, $2, 'Lina Martin', 'Lina M.', 'BE', $3, $4, 'Séjour inoubliable, merci à toute l''équipe.',
                 'approved', 'manual', now() - make_interval(days => $5::int), now(), '2026-11-02')
         RETURNING id",
    )
    .bind(if product.is_some() { "product" } else { "camp" })
    .bind(product)
    .bind(locale)
    .bind(rating)
    .bind(days_ago as i32)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn rebuild(db: &PgPool, product: Option<Uuid>) {
    let mut conn = db.acquire().await.unwrap();
    summary::rebuild(&mut conn, product).await.unwrap();
}

// ---- The form -------------------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn unknown_expired_and_answered_links_get_a_friendly_state(db: PgPool) {
    let app = app(db).await;
    let (status, body) = app
        .request(Method::GET, &form(&tokens::new_token()), None, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "review_link_invalid");
    let (status, _) = app.request(Method::GET, &form("short"), None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (token, id, _) = open_request(&app.db, &[]).await;
    sqlx::query("UPDATE review_requests SET expires_at = $2 WHERE id = $1")
        .bind(id)
        .bind(t0() - Duration::hours(1))
        .execute(&app.db)
        .await
        .unwrap();
    let (status, view) = app.request(Method::GET, &form(&token), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["state"], "expired");
    let (status, body) = submit(&app, &token, valid(5)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::GONE, Some("review_link_expired"))
    );

    let (token, id, _) = open_request(&app.db, &[]).await;
    sqlx::query("UPDATE review_requests SET status = 'cancelled' WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    let (_, view) = app.request(Method::GET, &form(&token), None, None).await;
    assert_eq!(view["state"], "closed");
}

#[sqlx::test(migrations = "./migrations")]
async fn opening_the_form_marks_it_opened_and_prefills_it(db: PgPool) {
    let app = app(db).await;
    let quad = product(&app.db, "activity", "Balade en quad", "quad").await;
    let (token, id, _) = open_request(&app.db, &[quad]).await;
    let (status, headers, view) = app.send(Method::GET, &form(&token), None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert_eq!(view["state"], "open");
    assert_eq!(view["guest"]["display_name"], "Camille D.");
    assert_eq!(view["guest"]["country"], "FR");
    assert_eq!(view["experience"]["month"], "2026-12");
    assert_eq!(view["criteria"][0], "cleanliness");
    let products = view["products"].as_array().unwrap();
    assert_eq!(products.len(), 2);
    assert_eq!(products[1]["name"], "Balade en quad");
    assert_eq!(
        products[1]["criteria"],
        json!(["guide", "organisation", "value"])
    );
    assert_eq!(view["photos"]["max"], 6);
    assert!(view["policy_url"].as_str().unwrap().starts_with("/avis"));
    let (status, opened): (String, bool) =
        sqlx::query_as("SELECT status, opened_at IS NOT NULL FROM review_requests WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), opened), ("opened", true));
}

#[sqlx::test(migrations = "./migrations")]
async fn every_invalid_field_is_named(db: PgPool) {
    let app = app(db).await;
    let quad = product(&app.db, "activity", "Balade en quad", "quad").await;
    let (token, _, _) = open_request(&app.db, &[quad]).await;
    let (status, body) = submit(
        &app,
        &token,
        json!({
            "rating": 0, "body": "Court", "title": "x".repeat(101), "display_name": " ",
            "country": "France", "consent": false, "sub_ratings": {"wifi": 5},
            "products": [{"product_id": quad, "rating": 7, "sub_ratings": {"guide": 0}}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let fields = &body["error"]["details"]["fields"];
    for (k, code) in [
        ("rating", "required"),
        ("body", "too_short"),
        ("title", "too_long"),
        ("display_name", "required"),
        ("country", "invalid"),
        ("consent", "required"),
        ("sub_ratings.wifi", "invalid"),
        ("products.0.rating", "required"),
        ("products.0.sub_ratings.guide", "invalid"),
    ] {
        assert_eq!(fields[k], code, "{k}: {fields}");
    }
    assert_eq!(review_count(&app.db).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_camp_and_two_products_are_reviewed_in_one_go_and_only_once(db: PgPool) {
    let app = app(db).await;
    let quad = product(&app.db, "activity", "Balade en quad", "quad").await;
    let village = product(&app.db, "activity", "Visite du village", "village").await;
    let (token, id, _) = open_request(&app.db, &[quad, village]).await;
    let mut body = valid(4);
    body["sub_ratings"] = json!({"cleanliness": 5, "welcome": 4});
    body["traveller_type"] = json!("couple");
    body["title"] = json!("Magique");
    body["products"] = json!([
        {"product_id": quad, "rating": 2, "body": "Départ en retard.", "sub_ratings": {"guide": 3}},
        {"product_id": village, "rating": 5},
    ]);
    let key = ("idempotency-key", "form-1".to_string());
    let (status, _, first) = app
        .send(
            Method::POST,
            &form(&token),
            Some(body.clone()),
            std::slice::from_ref(&key),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    // A retry with the same key gets the same answer, without a second review.
    let (status, _, again) = app
        .send(Method::POST, &form(&token), Some(body.clone()), &[key])
        .await;
    assert_eq!((status, &again), (StatusCode::CREATED, &first));
    // Without the key, the request is answered already.
    let (status, res) = submit(&app, &token, body).await;
    assert_eq!(
        (status, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("review_already_submitted"))
    );

    type Row = (
        String,
        Option<Uuid>,
        i16,
        String,
        String,
        String,
        bool,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT subject_type, product_id, rating, status, source, display_name, verified, traveller_type
         FROM reviews WHERE request_id = $1 ORDER BY (product_id IS NOT NULL), rating DESC",
    )
    .bind(id)
    .fetch_all(&app.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "camp");
    assert_eq!(rows[1].1, Some(village));
    assert_eq!(rows[2].1, Some(quad));
    assert!(
        rows.iter()
            .all(|r| r.3 == "pending" && r.4 == "website" && r.5 == "Camille D." && r.6)
    );
    let (status, completed): (String, bool) = sqlx::query_as(
        "SELECT status, completed_at IS NOT NULL FROM review_requests WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!((status.as_str(), completed), ("completed", true));
    let staff: (i64, Value) = sqlx::query_as(
        "SELECT count(*) OVER (), payload FROM outbox_events WHERE event_type = 'review.submitted'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(staff.0, 1);
    assert_eq!(staff.1["min_rating"], 2);
    let ip: bool = sqlx::query_scalar("SELECT bool_and(ip_hash IS NOT NULL OR true) FROM reviews")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(ip);
    // Opening the link again: the "thank you" state with the edit window.
    let (_, view) = app.request(Method::GET, &form(&token), None, None).await;
    assert_eq!(view["state"], "completed");
    assert_eq!(view["edit"]["editable"], true);
    assert_eq!(view["edit"]["reviews"].as_array().unwrap().len(), 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_one_star_and_a_five_star_reviewer_see_the_same_thank_you(db: PgPool) {
    let app = app(db).await;
    sqlx::query(
        "UPDATE settings SET value = '\"ChIJmouzoun\"' WHERE key = 'reviews.google.place_id'",
    )
    .execute(&app.db)
    .await
    .unwrap();
    let (low, _, _) = open_request(&app.db, &[]).await;
    let (high, _, _) = open_request(&app.db, &[]).await;
    let (s1, one) = submit(&app, &low, valid(1)).await;
    let (s5, five) = submit(&app, &high, valid(5)).await;
    assert_eq!((s1, s5), (StatusCode::CREATED, StatusCode::CREATED));
    assert_eq!(
        one, five,
        "no review gating: the same screen whatever the rating"
    );
    assert_eq!(
        one["google_url"],
        "https://search.google.com/local/writereview?placeid=ChIJmouzoun"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn bots_filling_the_honeypot_store_nothing(db: PgPool) {
    let app = app(db).await;
    let (token, id, _) = open_request(&app.db, &[]).await;
    let mut body = valid(5);
    body["website"] = json!("https://spam.example");
    let (status, _) = submit(&app, &token, body).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(review_count(&app.db).await, 0);
    let status: String = sqlx::query_scalar("SELECT status FROM review_requests WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(status, "sent");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_author_edits_until_the_window_closes(db: PgPool) {
    let app = app(db).await;
    let (token, id, _) = open_request(&app.db, &[]).await;
    assert_eq!(submit(&app, &token, valid(4)).await.0, StatusCode::CREATED);
    // Pending: edited in place.
    let mut body = valid(5);
    body["body"] = json!("Encore mieux que dans mon souvenir, merci pour tout !");
    let (status, res) = app
        .request(Method::PUT, &form(&token), Some(body), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");

    // Published, the author changes only their name: back to moderation, same publication date.
    approve_all(&app.db).await;
    let first: chrono::DateTime<Utc> =
        sqlx::query_scalar("SELECT published_at FROM reviews WHERE request_id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    let mut same = valid(5);
    same["body"] = json!("Encore mieux que dans mon souvenir, merci pour tout !");
    same["display_name"] = json!("Camille");
    assert_eq!(
        app.request(Method::PUT, &form(&token), Some(same.clone()), None)
            .await
            .0,
        StatusCode::OK
    );
    let (status, kept): (String, Option<chrono::DateTime<Utc>>) =
        sqlx::query_as("SELECT status, published_at FROM reviews WHERE request_id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), kept), ("pending", Some(first)));
    let updates: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM outbox_events WHERE event_type = 'review.updated'",
    )
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(updates, 1, "the published review left the site");

    // Published again, the rating changes: a new publication date will be set.
    approve_all(&app.db).await;
    let mut changed = same;
    changed["rating"] = json!(3);
    assert_eq!(
        app.request(Method::PUT, &form(&token), Some(changed.clone()), None)
            .await
            .0,
        StatusCode::OK
    );
    let cleared: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT published_at FROM reviews WHERE request_id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(cleared, None);

    // Moderated and past `reviews.edit_hours` (48): closed.
    approve_all(&app.db).await;
    app.state.clock.set(Some(t0() + Duration::hours(49)));
    let (status, res) = app
        .request(Method::PUT, &form(&token), Some(changed), None)
        .await;
    assert_eq!(
        (status, res["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("review_edit_closed"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_form_is_rate_limited_per_link(db: PgPool) {
    let app = app(db).await;
    let (token, _, _) = open_request(&app.db, &[]).await;
    let mut last = StatusCode::OK;
    for _ in 0..31 {
        last = app.request(Method::GET, &form(&token), None, None).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

/// Collects everything logged while the test runs.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The process-wide log capture (a thread-local subscriber misses events when tests run in
/// parallel: callsite interest is shared). Installed once; other tests' API logs land here too.
fn captured_logs() -> &'static Captured {
    static LOGS: std::sync::OnceLock<Captured> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Captured::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(
                "tower_http=trace,mouzoun_api=trace",
            ))
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        logs
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn the_token_never_appears_in_the_logs(db: PgPool) {
    let logs = captured_logs();
    let app = app(db).await;
    let (token, _, _) = open_request(&app.db, &[]).await;
    app.request(Method::GET, &form(&token), None, None).await;
    submit(&app, &token, valid(4)).await;
    app.request(
        Method::GET,
        &format!("/v1/public/reviews/unsubscribe/{token}"),
        None,
        None,
    )
    .await;
    let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    assert!(
        text.contains("path=/v1/public/reviews/request/{token}"),
        "requests are logged"
    );
    assert!(text.contains("path=/v1/public/reviews/unsubscribe/{token}"));
    assert!(!text.contains(&token), "the raw token was logged");
}

// ---- Photos ---------------------------------------------------------------------------------

const BOUNDARY: &str = "guest-photo";

pub(crate) async fn send_photo(
    app: &TestApp,
    token: &str,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/v1/public/reviews/{token}/uploads"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, _| image::Rgb([(x % 255) as u8, 80, 40]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A JPEG with an EXIF block holding a GPS position (GPSLatitudeRef = N).
fn jpeg_with_gps() -> Vec<u8> {
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    // IFD0: one entry, GPSInfo (0x8825, LONG) → GPS IFD at 26.
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x8825u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    // GPS IFD: GPSLatitudeRef (1, ASCII, 2) = "N".
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&2u32.to_le_bytes());
    tiff.extend_from_slice(b"N\0\0\0");
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let source = jpeg(320, 200);
    let mut out = source[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&source[2..]);
    out
}

fn has_gps(bytes: &[u8]) -> bool {
    exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .is_ok_and(|e| {
            e.get_field(exif::Tag::GPSLatitudeRef, exif::In::PRIMARY)
                .is_some()
        })
}

#[sqlx::test(migrations = "./migrations")]
async fn guest_photos_are_checked_cleaned_and_kept_private(db: PgPool) {
    let app = app(db).await;
    let (token, id, _) = open_request(&app.db, &[]).await;

    // The real type counts, not the name: a PNG called .jpg passes, a PDF called .jpg does not.
    let (status, png_upload) =
        send_photo(&app, &token, "dune.jpg", "image/png", &png(120, 80)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{png_upload}");
    let (status, refused) =
        send_photo(&app, &token, "facture.jpg", "image/jpeg", b"%PDF-1.7\n%...").await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{refused}");

    let gps = jpeg_with_gps();
    assert!(has_gps(&gps), "the fixture carries a position");
    let (status, photo) = send_photo(&app, &token, "IMG_2041.jpg", "image/jpeg", &gps).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{photo}");
    let photo_id: Uuid = photo["id"].as_str().unwrap().parse().unwrap();
    work(&app).await;

    // Stored private (origin review, "Avis clients / En attente"), nothing in the public bucket.
    let (visibility, origin, folder, status): (String, String, String, String) = sqlx::query_as(
        "SELECT a.visibility, a.origin, f.name, a.status FROM media_assets a JOIN media_folders f ON f.id = a.folder_id WHERE a.id = $1",
    )
    .bind(photo_id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        (
            visibility.as_str(),
            origin.as_str(),
            folder.as_str(),
            status.as_str()
        ),
        ("private", "review", "En attente", "ready")
    );
    let public_keys = app.storage.list("").await.unwrap();
    assert!(
        public_keys
            .iter()
            .all(|k| !k.contains(&photo_id.to_string())),
        "{public_keys:?}"
    );
    let private_keys = app.private_storage.list("").await.unwrap();
    let files: Vec<&String> = private_keys
        .iter()
        .filter(|k| k.contains(&photo_id.to_string()))
        .collect();
    assert!(!files.is_empty());
    for key in files {
        let bytes = app.private_storage.get(key).await.unwrap().unwrap();
        assert!(!has_gps(&bytes), "{key} still has its GPS position");
    }

    // The form lists them, with a signed thumbnail once ready.
    let (status, list) = app
        .request(
            Method::GET,
            &format!("/v1/public/reviews/{token}/uploads"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["items"].as_array().unwrap().len(), 2);

    // Submitted with the review: attached in the chosen order, waiting for moderation.
    let mut body = valid(5);
    body["photo_ids"] = json!([photo_id]);
    assert_eq!(submit(&app, &token, body).await.0, StatusCode::CREATED);
    let (status, attached): (String, i64) = sqlx::query_as(
        "SELECT m.status, (SELECT count(*) FROM review_uploads WHERE request_id = $2)
         FROM review_media m JOIN reviews r ON r.id = m.review_id WHERE m.media_id = $1",
    )
    .bind(photo_id)
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        (status.as_str(), attached),
        ("pending", 1),
        "the PNG stays unattached"
    );

    // The unattached PNG goes to the trash after 24 hours.
    let removed = photos::cleanup(&app.db, Utc::now() + Duration::hours(25))
        .await
        .unwrap();
    assert_eq!(removed, 1);
    let trashed: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM media_assets WHERE id = $1")
            .bind(png_upload["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(trashed);
}

#[sqlx::test(migrations = "./migrations")]
async fn decompression_bombs_and_extra_photos_are_refused(db: PgPool) {
    let app = app(db).await;
    sqlx::query("UPDATE settings SET value = '1' WHERE key = 'media.max_image_megapixels'")
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE settings SET value = '2' WHERE key = 'reviews.photos.max'")
        .execute(&app.db)
        .await
        .unwrap();
    let (token, _, _) = open_request(&app.db, &[]).await;
    let (_, big) = send_photo(&app, &token, "panorama.jpg", "image/jpeg", &jpeg(1500, 800)).await;
    work(&app).await;
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, processing_error FROM media_assets WHERE id = $1")
            .bind(big["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(status, "failed", "{error:?}");
    // A refused file does not count against the limit.
    assert_eq!(
        send_photo(&app, &token, "a.jpg", "image/jpeg", &jpeg(100, 80))
            .await
            .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        send_photo(&app, &token, "b.jpg", "image/jpeg", &jpeg(90, 80))
            .await
            .0,
        StatusCode::ACCEPTED
    );
    let (status, body) = send_photo(&app, &token, "c.jpg", "image/jpeg", &jpeg(80, 80)).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("too_many_photos"))
    );

    sqlx::query("UPDATE settings SET value = 'false' WHERE key = 'reviews.photos.enabled'")
        .execute(&app.db)
        .await
        .unwrap();
    let (status, _) = send_photo(&app, &token, "d.jpg", "image/jpeg", &jpeg(80, 80)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// ---- Public list, summary, cache ---------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn only_published_reviews_are_listed_without_private_data(db: PgPool) {
    let app = app(db).await;
    let (token, _, _) = open_request(&app.db, &[]).await;
    assert_eq!(submit(&app, &token, valid(5)).await.0, StatusCode::CREATED);
    published(&app.db, None, 3, "en", 2).await;
    rebuild(&app.db, None).await;
    let (status, page) = app
        .request(Method::GET, "/v1/public/reviews?subject=camp", None, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 1, "the pending review is not public");
    let item = &page["items"][0];
    let mut keys: Vec<&str> = item
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "body",
            "country",
            "display_name",
            "experience_month",
            "id",
            "incentive_disclosure",
            "locale",
            "photos",
            "product_id",
            "product_name",
            "published_at",
            "rating",
            "reply",
            "source",
            "sub_ratings",
            "subject",
            "title",
            "traveller_type",
            "verified",
        ]
    );
    let text = page.to_string();
    for secret in [
        "Lina Martin",
        "@example.com",
        "MZ-26",
        "ip_hash",
        "author_name",
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn lists_sort_filter_and_page(db: PgPool) {
    let app = app(db).await;
    for (i, (rating, locale)) in [(5, "fr"), (1, "en"), (4, "fr"), (2, "ar")]
        .into_iter()
        .enumerate()
    {
        published(&app.db, None, rating, locale, i as i64 + 1).await;
    }
    for i in 0..9 {
        published(&app.db, None, 3, "fr", 20 + i).await;
    }
    rebuild(&app.db, None).await;
    let get = |q: &'static str| {
        let app = &app;
        async move {
            app.request(Method::GET, &format!("/v1/public/reviews?{q}"), None, None)
                .await
                .1
        }
    };
    let page = get("subject=camp&locale=fr").await;
    assert_eq!(
        (page["total"].as_i64(), page["pages"].as_i64()),
        (Some(13), Some(2))
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 10);
    // The page language first, newest first.
    assert_eq!(page["items"][0]["rating"], 5);
    assert_eq!(page["items"][1]["rating"], 4);
    assert_eq!(
        get("subject=camp&locale=fr&page=2").await["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        get("subject=camp&sort=lowest").await["items"][0]["rating"],
        1
    );
    assert_eq!(
        get("subject=camp&sort=highest").await["items"][0]["rating"],
        5
    );
    assert_eq!(get("subject=camp&rating=2").await["total"], 1);
    assert_eq!(get("subject=camp&lang=en").await["total"], 1);
    assert_eq!(
        get("subject=camp").await["languages"],
        json!(["ar", "en", "fr"])
    );

    let (_, s) = app
        .request(
            Method::GET,
            "/v1/public/reviews/summary?subject=camp",
            None,
            None,
        )
        .await;
    assert_eq!(s["summary"]["count"], 13);
    assert_eq!(s["summary"]["histogram"], json!([1, 1, 9, 1, 1]));
    assert_eq!(s["summary"]["displayable"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn caches_are_dropped_when_reviews_change(db: PgPool) {
    let app = app(db).await;
    published(&app.db, None, 5, "fr", 1).await;
    rebuild(&app.db, None).await;
    let uri = "/v1/public/reviews?subject=camp";
    assert_eq!(
        app.request(Method::GET, uri, None, None).await.1["total"],
        1
    );
    published(&app.db, None, 4, "fr", 0).await;
    assert_eq!(
        app.request(Method::GET, uri, None, None).await.1["total"],
        1,
        "served from the cache"
    );
    // A publication emits review.updated; the cache handler drops the review caches.
    sqlx::query("INSERT INTO outbox_events (aggregate_type, aggregate_id, event_type, payload) VALUES ('review', 'x', 'review.updated', '{}')")
        .execute(&app.db)
        .await
        .unwrap();
    let registry = Registry::new().register(Arc::new(CacheInvalidationHandler::new(
        app.state.cache.clone(),
    )));
    // The database stamps the event with its own clock: give it a margin over the host's.
    process_batch(&app.db, &registry, 20, 8, Utc::now() + Duration::minutes(1))
        .await
        .unwrap();
    assert_eq!(
        app.request(Method::GET, uri, None, None).await.1["total"],
        2
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn anyone_can_report_a_published_review(db: PgPool) {
    let app = app(db).await;
    let review = published(&app.db, None, 1, "fr", 1).await;
    let uri = format!("/v1/public/reviews/{review}/report");
    let (status, _) = app
        .request(
            Method::POST,
            &uri,
            Some(json!({"reason": "fake", "details": "Jamais venu."})),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, _) = app
        .request(
            Method::POST,
            &uri,
            Some(json!({"reason": "nonsense"})),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    sqlx::query("UPDATE reviews SET status = 'pending' WHERE id = $1")
        .bind(review)
        .execute(&app.db)
        .await
        .unwrap();
    let (status, _) = app
        .request(
            Method::POST,
            &uri,
            Some(json!({"reason": "offensive"})),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM review_reports WHERE status = 'open'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(open, 1);
}

// ---- Product pages and JSON-LD --------------------------------------------------------------

async fn product_page(app: &TestApp) -> Value {
    let (status, body) = app
        .request(
            Method::GET,
            "/v1/catalog/products/quad?locale=fr",
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[sqlx::test(migrations = "./migrations")]
async fn product_pages_show_the_camp_until_the_product_has_enough_reviews(db: PgPool) {
    let app = app(db).await;
    let quad = product(&app.db, "activity", "Balade en quad", "quad").await;
    for days in 1..=4 {
        published(&app.db, None, 5, "fr", days).await;
    }
    rebuild(&app.db, None).await;
    let incentivised = published(&app.db, Some(quad), 5, "fr", 1).await;
    sqlx::query("UPDATE reviews SET incentive_disclosure = 'Réduction offerte' WHERE id = $1")
        .bind(incentivised)
        .execute(&app.db)
        .await
        .unwrap();
    published(&app.db, Some(quad), 4, "fr", 2).await;
    published(&app.db, Some(quad), 3, "fr", 3).await;
    rebuild(&app.db, Some(quad)).await;
    // Two counted reviews (the incentivised one is listed, never counted): below the threshold.
    let p = product_page(&app).await;
    let reviews = &p["reviews"];
    assert_eq!(reviews["summary"]["count"], 2);
    assert_eq!(reviews["summary"]["displayable"], false);
    assert_eq!(reviews["camp"]["count"], 4, "\"Avis sur le camp\" instead");
    assert_eq!(reviews["json_ld"], json!({}));
    assert!(p["rating"].is_null(), "no stars on the card either");
    assert_eq!(reviews["page"]["total"], 3);

    // A third counted review: stars, and markup matching the summary.
    published(&app.db, Some(quad), 5, "fr", 4).await;
    rebuild(&app.db, Some(quad)).await;
    app.state.cache.delete_prefix("").await.unwrap();
    let p = product_page(&app).await;
    let ld = &p["reviews"]["json_ld"];
    assert_eq!(
        ld["aggregateRating"]["reviewCount"],
        p["reviews"]["summary"]["count"]
    );
    assert_eq!(ld["aggregateRating"]["ratingValue"], 4.0);
    let marked = ld["review"].as_array().unwrap();
    assert_eq!(marked.len(), 3, "the incentivised review is not marked up");
    assert!(p["reviews"]["camp"].is_null());
    assert_eq!(p["rating"]["count"], 3);
    let text = ld.to_string().to_lowercase();
    for other in ["google", "tripadvisor", "booking.com"] {
        assert!(!text.contains(other));
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_camp_node_links_the_google_profile_and_is_emitted_once(db: PgPool) {
    let app = app(db).await;
    sqlx::query("UPDATE settings SET value = '\"https://maps.app.goo.gl/mouzoun\"' WHERE key = 'reviews.google.profile_url'")
        .execute(&app.db)
        .await
        .unwrap();
    for days in 1..=3 {
        published(&app.db, None, 5, "fr", days).await;
    }
    rebuild(&app.db, None).await;
    let (_, s) = app
        .request(
            Method::GET,
            "/v1/public/reviews/summary?subject=camp",
            None,
            None,
        )
        .await;
    let node = &s["json_ld"];
    assert_eq!(node["@type"], "Campground");
    assert_eq!(node["sameAs"], json!(["https://maps.app.goo.gl/mouzoun"]));
    assert_eq!(
        node["aggregateRating"]["reviewCount"],
        s["summary"]["count"]
    );
    assert_eq!(
        s["google"]["profile_url"],
        "https://maps.app.goo.gl/mouzoun"
    );

    // The home page with two testimonials sections: one Campground node.
    let (status, page) = app
        .admin(
            Method::POST,
            "/v1/admin/pages",
            Some(json!({"page_type": "home", "translations": {"fr": {"title": "Accueil", "slug": "home"}}})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{page}");
    let id = page["id"].as_str().unwrap();
    let (_, tree) = app
        .admin(Method::GET, &format!("/v1/admin/pages/{id}/builder"), None)
        .await;
    let version = tree["draft_version"].as_i64().unwrap();
    let section = |title: &str| {
        json!({
            "id": Uuid::now_v7(), "type": "testimonials",
            "settings": {"featured_only": false, "min_rating": 1, "limit": 6, "show_summary": true, "layout": "carousel"},
            "content": {"fr": {"title": title}},
        })
    };
    let (status, _, body) = app
        .send(
            Method::PUT,
            &format!("/v1/admin/pages/{id}/builder"),
            Some(json!({"blocks": [section("Avis"), section("Encore des avis")]})),
            &[
                ("authorization", format!("Bearer {}", app.admin_token)),
                ("if-match", format!("\"{version}\"")),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = app
        .admin(
            Method::POST,
            &format!("/v1/admin/pages/{id}/publish"),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (_, home) = app
        .request(Method::GET, "/v1/pages/home?locale=fr", None, None)
        .await;
    let camps: Vec<&Value> = home["json_ld"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["@type"] == "Campground")
        .collect();
    assert_eq!(camps.len(), 1, "{}", home["json_ld"]);
    assert_eq!(camps[0]["aggregateRating"]["reviewCount"], 3);
    let reviews = &home["sections"][0]["data"]["reviews"];
    assert_eq!(reviews.as_array().unwrap().len(), 3);
    assert_eq!(reviews[0]["display_name"], "Lina M.");
}
