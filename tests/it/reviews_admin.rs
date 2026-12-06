//! Guest reviews, Admin › Avis clients: decisions (publish, reject with a reason, spam,
//! unpublish, feature), summaries, author emails (once, in the author's language, the same
//! Google card for every rating), replies, photos (public only while approved), manual reviews,
//! reports, requests and suppressions, staff alerts, permissions and the audit trail.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use chrono::Duration;
use mouzoun_api::{
    auth::jwt,
    infra::storage::ObjectStorage,
    services::{
        cache_invalidation::CacheInvalidationHandler,
        email::sender::{OutgoingEmail, RecordingSender},
        reviews::{emails::ReviewEmailHandler, notify},
    },
    worker::{Registry, process_batch},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    common::{JWT_SECRET, TestApp, create_user},
    media::work,
    reviews::{mailer, t0},
    reviews_public::{app, open_request, png, send_photo, submit, valid},
};

/// Runs every due outbox event: emails, photo visibility, cache invalidation.
pub(crate) async fn drain(app: &TestApp, sender: &Arc<RecordingSender>) {
    let registry = Registry::new()
        .register(Arc::new(ReviewEmailHandler::new(
            app.db.clone(),
            mailer(&app.db, sender),
        )))
        .register(Arc::new(notify::ReviewPhotoHandler::new(
            app.db.clone(),
            Some(app.state.media.buckets().clone()),
        )))
        .register(Arc::new(CacheInvalidationHandler::new(
            app.state.cache.clone(),
        )));
    let at = t0() + Duration::minutes(1);
    while process_batch(&app.db, &registry, 20, 8, at)
        .await
        .unwrap()
        .claimed
        > 0
    {}
}

fn staff_token(id: Uuid) -> String {
    jwt::issue(JWT_SECRET, id, true, 60).unwrap()
}

/// A submitted review (pending) from the form, with its id.
pub(crate) async fn pending_review(app: &TestApp, rating: i64, locale: &str) -> (Uuid, String) {
    let (token, request, _) = open_request(&app.db, &[]).await;
    let mut body = valid(rating);
    body["locale"] = json!(locale);
    let (status, res) = submit(app, &token, body).await;
    assert_eq!(status, StatusCode::CREATED, "{res}");
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM reviews WHERE request_id = $1 AND subject_type = 'camp'",
    )
    .bind(request)
    .fetch_one(&app.db)
    .await
    .unwrap();
    (id, token)
}

pub(crate) async fn patch(app: &TestApp, id: Uuid, body: Value) -> (StatusCode, Value) {
    app.admin(
        Method::PATCH,
        &format!("/v1/admin/reviews/{id}"),
        Some(body),
    )
    .await
}

async fn status_of(db: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM reviews WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn camp_summary(db: &PgPool) -> (i32, Option<f64>) {
    sqlx::query_as(
        "SELECT review_count, rating_avg::float8 FROM review_summaries WHERE subject_type = 'camp'",
    )
    .fetch_optional(db)
    .await
    .unwrap()
    .unwrap_or((0, None))
}

fn emails_of<'a>(sent: &'a [OutgoingEmail], to: &str) -> Vec<&'a OutgoingEmail> {
    sent.iter().filter(|e| e.to_email == to).collect()
}

async fn author_email(db: &PgPool, review: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT rr.email::text FROM reviews r JOIN review_requests rr ON rr.id = r.request_id WHERE r.id = $1",
    )
    .bind(review)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn audit_actions(db: &PgPool, id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE entity_type = 'review' AND entity_id = $1 ORDER BY id",
    )
    .bind(id.to_string())
    .fetch_all(db)
    .await
    .unwrap()
}

async fn google_on(db: &PgPool) {
    sqlx::query(
        "UPDATE settings SET value = '\"https://g.page/r/mouzoun-test/review\"' WHERE key = 'reviews.google.review_url'",
    )
    .execute(db)
    .await
    .unwrap();
}

fn decoded(html: &str) -> String {
    html.replace("&#x2f;", "/").replace("&#x3d;", "=")
}

// ---- Decisions ---------------------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn publishing_rebuilds_the_summary_and_emails_every_author_alike(db: PgPool) {
    let app = app(db).await;
    google_on(&app.db).await;
    let sender = Arc::new(RecordingSender::default());
    let (low, _) = pending_review(&app, 1, "fr").await;
    let (high, _) = pending_review(&app, 5, "fr").await;
    assert_eq!(camp_summary(&app.db).await.0, 0);

    for id in [low, high] {
        let (status, res) = patch(&app, id, json!({ "status": "approved" })).await;
        assert_eq!(status, StatusCode::OK, "{res}");
        assert_eq!(res["outcome"]["emailed"], true);
    }
    // A one-star review is published like a five-star one (the policy, never the rating).
    assert_eq!(camp_summary(&app.db).await, (2, Some(3.0)));
    let published_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT published_at FROM reviews WHERE id = $1")
            .bind(low)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(published_at, Some(t0()));
    drain(&app, &sender).await;

    let sent = sender.sent();
    let a = emails_of(&sent, &author_email(&app.db, low).await);
    let b = emails_of(&sent, &author_email(&app.db, high).await);
    assert_eq!((a.len(), b.len()), (1, 1));
    assert_eq!(a[0].subject, "Votre avis est en ligne");
    // Same email for both, with the same Google card (no gating).
    let strip = |h: &str| {
        decoded(h)
            .replace(&low.to_string(), "ID")
            .replace(&high.to_string(), "ID")
    };
    assert_eq!(strip(&a[0].html), strip(&b[0].html));
    assert!(decoded(&a[0].html).contains("https://g.page/r/mouzoun-test/review"));

    // Published again after an unpublish: no second "your review is online".
    let (status, _) = patch(
        &app,
        high,
        json!({ "status": "rejected", "rejection_reason": "off_topic" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(camp_summary(&app.db).await, (1, Some(1.0)));
    let (_, res) = patch(&app, high, json!({ "status": "approved" })).await;
    assert_eq!(res["outcome"]["emailed"], false);
    assert_eq!(
        audit_actions(&app.db, high).await,
        ["review.published", "review.unpublished", "review.published"]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn rejection_needs_a_reason_and_tells_the_author_why(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, _) = pending_review(&app, 2, "ar").await;

    let (status, res) = patch(&app, id, json!({ "status": "rejected" })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
    assert_eq!(
        res["error"]["details"]["fields"]["rejection_reason"],
        "required"
    );
    let (status, res) = patch(
        &app,
        id,
        json!({ "status": "rejected", "rejection_reason": "rude" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");

    let (status, _) = patch(
        &app,
        id,
        json!({ "status": "rejected", "rejection_reason": "insult", "rejection_note": "Merci de reformuler sans insulte." }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    drain(&app, &sender).await;
    let sent = sender.sent();
    let mail = emails_of(&sent, &author_email(&app.db, id).await);
    assert_eq!(mail.len(), 1);
    // In the author's language, with the reason and the note.
    assert_eq!(mail[0].subject, "تعذّر نشر رأيك");
    assert!(mail[0].html.contains("عبارات مسيئة أو تمييزية"));
    assert!(mail[0].html.contains("Merci de reformuler sans insulte."));
    // No edit link for an insult (only personal data reopens the review).
    assert!(!mail[0].html.contains("تعديل رأيي"));
}

#[sqlx::test(migrations = "./migrations")]
async fn personal_data_reopens_the_review_for_the_author(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, old_token) = pending_review(&app, 4, "fr").await;
    let (status, _) = patch(
        &app,
        id,
        json!({ "status": "rejected", "rejection_reason": "personal_data",
                "rejection_note": "Votre avis cite le numéro de téléphone du guide." }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    drain(&app, &sender).await;
    let html = decoded(&sender.sent()[0].html);
    let start = html.find("/avis/").expect("edit link") + "/avis/".len();
    let token: String = html[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    assert_ne!(token, old_token);

    // The new link opens the review for editing; once corrected it waits for moderation again.
    let (status, view) = app
        .request(
            Method::GET,
            &format!("/v1/public/reviews/request/{token}"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["edit"]["editable"], true);
    let mut body = valid(4);
    body["body"] = json!("Une nuit magnifique sous les étoiles, le guide était parfait.");
    let (status, res) = app
        .request(
            Method::PUT,
            &format!("/v1/public/reviews/request/{token}"),
            Some(body),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(status_of(&app.db, id).await, "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn spam_is_silent_and_staff_never_change_the_guest_text(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, _) = pending_review(&app, 5, "fr").await;
    for (field, value) in [
        ("body", json!("Texte réécrit")),
        ("rating", json!(5)),
        ("title", json!("Titre")),
        ("display_name", json!("Autre")),
    ] {
        let (status, res) = patch(&app, id, json!({ field: value, "status": "approved" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {res}");
        assert_eq!(res["error"]["details"]["fields"][field], "read_only");
    }
    assert_eq!(status_of(&app.db, id).await, "pending");

    let (status, _) = patch(&app, id, json!({ "status": "spam" })).await;
    assert_eq!(status, StatusCode::OK);
    drain(&app, &sender).await;
    assert!(sender.sent().is_empty(), "spam sends nothing");
    assert_eq!(status_of(&app.db, id).await, "spam");
}

#[sqlx::test(migrations = "./migrations")]
async fn replies_are_public_and_announced_once(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, _) = pending_review(&app, 4, "fr").await;
    let url = format!("/v1/admin/reviews/{id}/reply");
    // Only a published review gets a public reply.
    let (status, _) = app
        .admin(Method::PUT, &url, Some(json!({ "body": "Merci !" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    patch(&app, id, json!({ "status": "approved" })).await;

    let (status, res) = app
        .admin(Method::PUT, &url, Some(json!({ "body": " " })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
    let (status, res) = app
        .admin(Method::PUT, &url, Some(json!({ "body": "x".repeat(2001) })))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");

    let (status, res) = app
        .admin(
            Method::PUT,
            &url,
            Some(json!({ "body": "Merci Camille !\nÀ bientôt à M'ssici." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["emailed"], true);
    let (_, res) = app
        .admin(
            Method::PUT,
            &url,
            Some(json!({ "body": "Merci Camille, à bientôt !", "locale": "en" })),
        )
        .await;
    assert_eq!(res["emailed"], false, "one email at the first reply only");
    drain(&app, &sender).await;
    let sent = sender.sent();
    let replies: Vec<_> = sent
        .iter()
        .filter(|e| e.subject.contains("a répondu"))
        .collect();
    assert_eq!(replies.len(), 1);

    let (_, list) = app
        .request(Method::GET, "/v1/public/reviews", None, None)
        .await;
    assert_eq!(
        list["items"][0]["reply"]["body"],
        "Merci Camille, à bientôt !"
    );
    assert_eq!(list["items"][0]["reply"]["locale"], "en");

    let (status, _) = app.admin(Method::DELETE, &url, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    drain(&app, &sender).await;
    let (_, list) = app
        .request(Method::GET, "/v1/public/reviews", None, None)
        .await;
    assert!(list["items"][0]["reply"].is_null(), "cache dropped: {list}");
    assert_eq!(
        audit_actions(&app.db, id).await[1..],
        [
            "review.reply_created",
            "review.reply_updated",
            "review.reply_deleted"
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn featuring_and_bulk_actions_report_what_they_skip(db: PgPool) {
    let app = app(db).await;
    let (a, _) = pending_review(&app, 5, "fr").await;
    let (b, _) = pending_review(&app, 3, "fr").await;
    let (c, _) = pending_review(&app, 4, "fr").await;

    let (status, res) = patch(&app, a, json!({ "is_featured": true })).await;
    assert_eq!(status, StatusCode::CONFLICT, "pending: {res}");

    let (status, res) = app
        .admin(
            Method::POST,
            "/v1/admin/reviews/bulk",
            Some(json!({ "ids": [a, b], "action": "publish" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["done"].as_array().unwrap().len(), 2);
    let (_, res) = app
        .admin(
            Method::POST,
            "/v1/admin/reviews/bulk",
            Some(json!({ "ids": [a, c], "action": "feature" })),
        )
        .await;
    assert_eq!(res["done"].as_array().unwrap().len(), 1);
    assert_eq!(res["skipped"][0]["id"], c.to_string());
    assert_eq!(res["skipped"][0]["error"], "review_not_featurable");
    let (_, res) = app
        .admin(
            Method::POST,
            "/v1/admin/reviews/bulk",
            Some(json!({ "ids": [a, c], "action": "reject", "rejection_reason": "duplicate" })),
        )
        .await;
    assert_eq!(res["done"].as_array().unwrap().len(), 2, "{res}");
    assert_eq!(status_of(&app.db, a).await, "rejected");
    assert!(
        audit_actions(&app.db, a)
            .await
            .contains(&"review.unpublished".to_string())
    );
    assert!(
        audit_actions(&app.db, c)
            .await
            .contains(&"review.rejected".to_string())
    );
}

// ---- Photos ------------------------------------------------------------------------------------

pub(crate) async fn visibility(db: &PgPool, media: Uuid) -> (String, bool) {
    sqlx::query_as("SELECT visibility, deleted_at IS NOT NULL FROM media_assets WHERE id = $1")
        .bind(media)
        .fetch_one(db)
        .await
        .unwrap()
}

pub(crate) async fn in_public_bucket(app: &TestApp, media: Uuid) -> bool {
    app.storage
        .list("")
        .await
        .unwrap()
        .iter()
        .any(|k| k.contains(&media.to_string()))
}

/// A pending review with two processed photos.
pub(crate) async fn review_with_photos(app: &TestApp) -> (Uuid, Uuid, Uuid) {
    let (token, request, _) = open_request(&app.db, &[]).await;
    let mut ids = vec![];
    for name in ["dune.png", "khaima.png"] {
        let (status, res) = send_photo(app, &token, name, "image/png", &png(160, 120)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{res}");
        ids.push(res["id"].as_str().unwrap().parse::<Uuid>().unwrap());
    }
    work(app).await;
    let mut body = valid(5);
    body["photo_ids"] = json!(ids);
    assert_eq!(submit(app, &token, body).await.0, StatusCode::CREATED);
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM reviews WHERE request_id = $1 AND subject_type = 'camp'",
    )
    .bind(request)
    .fetch_one(&app.db)
    .await
    .unwrap();
    (id, ids[0], ids[1])
}

#[sqlx::test(migrations = "./migrations")]
async fn photos_are_public_only_while_they_and_their_review_are_approved(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, first, second) = review_with_photos(&app).await;

    // Pending: private, no public URL.
    let (_, detail) = app
        .admin(Method::GET, &format!("/v1/admin/reviews/{id}"), None)
        .await;
    assert_eq!(detail["photos"].as_array().unwrap().len(), 2);
    assert_eq!(detail["photos"][0]["visibility"], "private");
    assert!(
        detail["photos"][0]["url"]
            .as_str()
            .is_some_and(|u| !u.is_empty())
    );

    // One photo hidden before publishing; the other is approved with the review.
    let (status, res) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/reviews/{id}/media/{second}"),
            Some(json!({ "status": "rejected" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    patch(&app, id, json!({ "status": "approved" })).await;
    drain(&app, &sender).await;
    assert_eq!(visibility(&app.db, first).await, ("public".into(), false));
    assert!(in_public_bucket(&app, first).await);
    assert_eq!(visibility(&app.db, second).await, ("private".into(), true));
    assert!(!in_public_bucket(&app, second).await);
    let folder: String = sqlx::query_scalar(
        "SELECT f.name FROM media_assets m JOIN media_folders f ON f.id = m.folder_id WHERE m.id = $1",
    )
    .bind(first)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(folder, "Avis clients");
    let (_, list) = app
        .request(Method::GET, "/v1/public/reviews", None, None)
        .await;
    assert_eq!(
        list["items"][0]["photos"].as_array().unwrap().len(),
        1,
        "{list}"
    );
    // A hidden photo never comes back.
    let (status, _) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/reviews/{id}/media/{second}"),
            Some(json!({ "status": "approved" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Rejected later: private again, trashed, out of the public bucket.
    patch(
        &app,
        id,
        json!({ "status": "rejected", "rejection_reason": "not_genuine" }),
    )
    .await;
    drain(&app, &sender).await;
    assert_eq!(visibility(&app.db, first).await, ("private".into(), true));
    assert!(!in_public_bucket(&app, first).await);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_photo_is_never_published_for_a_review_that_is_no_longer_approved(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, first, _) = review_with_photos(&app).await;
    // Approved, then rejected before the photo handler ran: the late handler reads the current
    // state and keeps the photos private.
    patch(&app, id, json!({ "status": "approved" })).await;
    patch(
        &app,
        id,
        json!({ "status": "rejected", "rejection_reason": "spam" }),
    )
    .await;
    drain(&app, &sender).await;
    assert_eq!(visibility(&app.db, first).await.0, "private");
    assert!(!in_public_bucket(&app, first).await);

    // Same for a deleted review.
    let (other, photo, _) = review_with_photos(&app).await;
    patch(&app, other, json!({ "status": "approved" })).await;
    let (status, _) = app
        .admin(Method::DELETE, &format!("/v1/admin/reviews/{other}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    drain(&app, &sender).await;
    assert_eq!(visibility(&app.db, photo).await, ("private".into(), true));
    assert!(!in_public_bucket(&app, photo).await);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM reviews WHERE id = $1")
        .bind(other)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn reuse_of_a_guest_photo_needs_the_guest_agreement(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let (id, first, _) = review_with_photos(&app).await;
    let url = format!("/v1/admin/reviews/{id}/media/{first}");
    let (status, res) = app
        .admin(
            Method::PATCH,
            &url,
            Some(json!({ "reusable": true, "guest_agreed": true })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "not published: {res}"
    );
    patch(&app, id, json!({ "status": "approved" })).await;
    drain(&app, &sender).await;
    let (status, res) = app
        .admin(Method::PATCH, &url, Some(json!({ "reusable": true })))
        .await;
    assert_eq!(
        res["error"]["details"]["fields"]["guest_agreed"], "required",
        "{status}"
    );
    let (status, _) = app
        .admin(
            Method::PATCH,
            &url,
            Some(json!({ "reusable": true, "guest_agreed": true, "alt": "Dunes au coucher du soleil" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (origin, alt): (String, String) = sqlx::query_as(
        "SELECT m.origin, t.alt_text FROM media_assets m JOIN media_asset_translations t ON t.media_asset_id = m.id
         WHERE m.id = $1 AND t.locale = 'fr'",
    )
    .bind(first)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        (origin.as_str(), alt.as_str()),
        ("library", "Dunes au coucher du soleil")
    );
}

// ---- Manual reviews, reports, requests, suppressions ---------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn manual_reviews_need_the_guest_consent(db: PgPool) {
    let app = app(db).await;
    let (stay, _) = crate::reviews::finished_stay(&app.db, "livre@example.com", "fr").await;
    let reference: String = sqlx::query_scalar("SELECT reference FROM bookings WHERE id = $1")
        .bind(stay)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let body = json!({ "display_name": "Exemple M.", "rating": 5, "body": "Écrit dans le livre d'or : merci !",
                       "locale": "fr", "country": "fr" });
    let (status, res) = app
        .admin(Method::POST, "/v1/admin/reviews", Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(res["error"]["details"]["fields"]["consent"], "required");

    let mut with = body.clone();
    with["consent"] = json!(true);
    with["booking_reference"] = json!(reference.to_lowercase());
    let (status, res) = app
        .admin(Method::POST, "/v1/admin/reviews", Some(with))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{res}");
    let (source, verified, status, country): (String, bool, String, String) = sqlx::query_as(
        "SELECT source, verified, status, author_country FROM reviews WHERE id = $1",
    )
    .bind(res["id"].as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(
        (source.as_str(), verified, status.as_str(), country.as_str()),
        ("manual", true, "pending", "FR")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_are_dismissed_or_acted_on(db: PgPool) {
    let app = app(db).await;
    let (id, _) = pending_review(&app, 5, "fr").await;
    patch(&app, id, json!({ "status": "approved" })).await;
    let report = |reason: &'static str| {
        let db = app.db.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO review_reports (review_id, reason, details) VALUES ($1, $2, 'Je connais cette personne') RETURNING id",
            )
            .bind(id)
            .bind(reason)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let first = report("other").await;
    let (_, counts) = app
        .admin(Method::GET, "/v1/admin/reviews/counts", None)
        .await;
    assert_eq!(counts["reported"], 1);
    let (status, _) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/review-reports/{first}"),
            Some(json!({ "status": "dismissed", "note": "Rien à signaler." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_of(&app.db, id).await, "approved");

    let second = report("fake").await;
    let third = report("offensive").await;
    let (status, res) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/review-reports/{second}"),
            Some(json!({ "status": "actioned" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let (status_now, reason): (String, String) =
        sqlx::query_as("SELECT status, rejection_reason FROM reviews WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(
        (status_now.as_str(), reason.as_str()),
        ("rejected", "not_genuine")
    );
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM review_reports WHERE status = 'open'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(
        open, 0,
        "acting closes every open report of the review ({third})"
    );
    let (status, _) = app
        .admin(
            Method::PATCH,
            &format!("/v1/admin/review-reports/{second}"),
            Some(json!({ "status": "dismissed" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test(migrations = "./migrations")]
async fn requests_are_listed_resent_once_and_suppressions_removed_on_request(db: PgPool) {
    let app = app(db).await;
    let (_, request, _) = open_request(&app.db, &[]).await;
    let (status, list) = app
        .admin(Method::GET, "/v1/admin/review-requests", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["can_resend"], true);
    assert!(
        list["items"][0].get("token").is_none() && list["items"][0].get("token_hash").is_none()
    );
    let url = format!("/v1/admin/review-requests/{request}/resend");
    assert_eq!(app.admin(Method::POST, &url, None).await.0, StatusCode::OK);
    assert_eq!(
        app.admin(Method::POST, &url, None).await.0,
        StatusCode::CONFLICT
    );

    sqlx::query("INSERT INTO review_email_suppressions (email, reason) VALUES ('stop@example.com', 'unsubscribed'), ('gone@example.com', 'erasure')")
        .execute(&app.db)
        .await
        .unwrap();
    let (_, list) = app
        .admin(Method::GET, "/v1/admin/review-suppressions?q=stop", None)
        .await;
    assert_eq!(list["total"], 1);
    let (status, _) = app
        .admin(
            Method::DELETE,
            "/v1/admin/review-suppressions/stop@example.com",
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "confirmation needed"
    );
    let (status, _) = app
        .admin(
            Method::DELETE,
            "/v1/admin/review-suppressions/stop@example.com",
            Some(json!({ "person_asked": true })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = app
        .admin(
            Method::DELETE,
            "/v1/admin/review-suppressions/gone@example.com",
            Some(json!({ "person_asked": true })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an erased customer stays erased"
    );
}

// ---- Staff, permissions, queue -------------------------------------------------------------------

#[sqlx::test(migrations = "./migrations")]
async fn low_ratings_alert_the_staff_at_once_and_the_rest_comes_hourly(db: PgPool) {
    let app = app(db).await;
    let sender = Arc::new(RecordingSender::default());
    let editor = create_user(&app.db, "editor@test.ma", "x", true, Some("editor")).await;

    pending_review(&app, 2, "fr").await;
    drain(&app, &sender).await;
    let to_admin = |s: &[OutgoingEmail]| s.iter().filter(|e| e.to_email == "admin@test.ma").count();
    assert_eq!(to_admin(&sender.sent()), 1, "1-2 stars: at once");
    assert!(sender.sent()[0].subject.contains("1 nouvel(s) avis"));
    assert!(
        emails_of(&sender.sent(), "editor@test.ma").is_empty(),
        "editors opt in"
    );

    // The editor turns the alerts on.
    let token = staff_token(editor);
    let (status, _) = app
        .request(
            Method::PUT,
            "/v1/admin/reviews/alerts",
            Some(json!({ "enabled": true })),
            Some(&token),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    pending_review(&app, 5, "fr").await;
    pending_review(&app, 4, "fr").await;
    drain(&app, &sender).await;
    assert_eq!(to_admin(&sender.sent()), 1, "3-5 stars wait for the digest");
    assert_eq!(notify::queue_digest(&app.db).await.unwrap(), 2);
    assert_eq!(
        notify::queue_digest(&app.db).await.unwrap(),
        0,
        "announced once"
    );
    drain(&app, &sender).await;
    assert_eq!(to_admin(&sender.sent()), 2);
    let sent = sender.sent();
    let editor_mail = emails_of(&sent, "editor@test.ma");
    assert_eq!(editor_mail.len(), 1);
    assert!(editor_mail[0].subject.contains("2 nouvel(s) avis"));
}

#[sqlx::test(migrations = "./migrations")]
async fn editors_moderate_reception_cannot_and_only_super_admins_delete(db: PgPool) {
    let app = app(db).await;
    let (id, _) = pending_review(&app, 5, "fr").await;
    let editor = staff_token(create_user(&app.db, "ed@test.ma", "x", true, Some("editor")).await);
    let reception =
        staff_token(create_user(&app.db, "rec@test.ma", "x", true, Some("reception")).await);
    let manager =
        staff_token(create_user(&app.db, "man@test.ma", "x", true, Some("manager")).await);
    let url = format!("/v1/admin/reviews/{id}");

    for path in [
        "/v1/admin/reviews",
        "/v1/admin/review-requests",
        "/v1/admin/reviews/stats",
    ] {
        let (status, _) = app.request(Method::GET, path, None, Some(&reception)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let (status, _) = app
        .request(
            Method::PATCH,
            &url,
            Some(json!({ "status": "approved" })),
            Some(&reception),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app
        .request(
            Method::PATCH,
            &url,
            Some(json!({ "status": "approved" })),
            Some(&editor),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // The editor has no bookings.read: the booking link is hidden.
    let (_, detail) = app.request(Method::GET, &url, None, Some(&editor)).await;
    assert_eq!(detail["booking"]["hidden"], true);
    assert_eq!(detail["can_delete"], false);

    let (status, _) = app
        .request(Method::DELETE, &url, None, Some(&manager))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = app.admin(Method::DELETE, &url, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(camp_summary(&app.db).await.0, 0, "summary rebuilt");
    assert_eq!(
        audit_actions(&app.db, id).await,
        ["review.published", "review.deleted"]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_queue_filters_and_counts_and_the_dashboard_sums_up(db: PgPool) {
    let app = app(db).await;
    let (low, _) = pending_review(&app, 1, "fr").await;
    app.state.clock.set(Some(t0() + Duration::minutes(5)));
    let (_mid, _) = pending_review(&app, 3, "en").await;
    app.state.clock.set(Some(t0() + Duration::minutes(10)));
    let (high, _) = pending_review(&app, 5, "fr").await;
    patch(&app, high, json!({ "status": "approved" })).await;
    app.admin(
        Method::PUT,
        &format!("/v1/admin/reviews/{high}/reply"),
        Some(json!({ "body": "Merci !" })),
    )
    .await;

    let (_, res) = app.admin(Method::GET, "/v1/admin/reviews", None).await;
    assert_eq!(res["total"], 2, "the queue: pending, oldest first");
    assert_eq!(res["items"][0]["id"], low.to_string());
    assert_eq!(res["counts"]["pending"], 2);
    assert_eq!(res["counts"]["approved"], 1);
    let (_, res) = app
        .admin(
            Method::GET,
            "/v1/admin/reviews?tab=all&rating=low&lang=fr",
            None,
        )
        .await;
    assert_eq!(res["total"], 1);
    let (_, res) = app
        .admin(Method::GET, "/v1/admin/reviews?tab=all&reply=with", None)
        .await;
    assert_eq!(res["items"][0]["id"], high.to_string());
    let (_, res) = app
        .admin(Method::GET, "/v1/admin/reviews?tab=all&q=magnifique", None)
        .await;
    assert_eq!(res["total"], 3);

    let (_, stats) = app
        .admin(Method::GET, "/v1/admin/reviews/stats", None)
        .await;
    assert_eq!(stats["last_12_months"]["count"], 1);
    assert_eq!(stats["last_12_months"]["average"], 5.0);
    assert_eq!(stats["pending"], 2);
    assert_eq!(stats["response_rate"], 1.0);
    assert_eq!(stats["latest_low"][0]["id"], low.to_string());
    assert_eq!(stats["funnel_90_days"]["completed"], 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn google_settings_are_checked_and_never_merged_with_our_numbers(db: PgPool) {
    let app = app(db).await;
    let url = "/v1/admin/settings/reviews";
    let (status, res) = app
        .admin(
            Method::PUT,
            url,
            Some(json!({
                "reviews.google.place_id": "ChIJ not valid",
                "reviews.google.review_url": "https://example.com/review",
                "reviews.google.rating": 6,
                "reviews.unknown": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let fields = &res["error"]["details"]["fields"];
    assert_eq!(fields["reviews.google.place_id"], "invalid_place_id");
    assert_eq!(fields["reviews.google.review_url"], "invalid_url");
    assert_eq!(fields["reviews.google.rating"], "out_of_range");
    assert_eq!(fields["reviews.unknown"], "unknown");

    // A rating needs its count and date.
    let (status, res) = app
        .admin(
            Method::PUT,
            url,
            Some(json!({ "reviews.google.rating": 4.86 })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");

    let (status, res) = app
        .admin(
            Method::PUT,
            url,
            Some(json!({
                "reviews.google.place_id": "ChIJN1t_tDeuEmsRUsoyG83frY4",
                "reviews.google.profile_url": "https://maps.app.goo.gl/Mouzoun",
                "reviews.google.rating": 4.86,
                "reviews.google.count": 212,
                "reviews.google.updated_on": "2026-08-01",
                "reviews.reply_templates": [{ "label": "Merci", "locale": "fr", "body": "Merci pour votre avis !" }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["values"]["reviews.google.rating"], 4.9);
    assert_eq!(
        res["write_review_url"],
        "https://search.google.com/local/writereview?placeid=ChIJN1t_tDeuEmsRUsoyG83frY4"
    );
    assert_eq!(res["google_stale"], true, "older than 90 days");

    // The short link from Google wins over the Place ID link.
    let (_, res) = app
        .admin(
            Method::PUT,
            url,
            Some(json!({ "reviews.google.review_url": "https://g.page/r/CbXyZ/review" })),
        )
        .await;
    assert_eq!(res["write_review_url"], "https://g.page/r/CbXyZ/review");

    // Our summary is unchanged by Google's numbers; they come apart in the public answer.
    let (_, summary) = app
        .request(
            Method::GET,
            "/v1/public/reviews/summary?subject=camp",
            None,
            None,
        )
        .await;
    assert_eq!(summary["summary"]["count"], 0);
    assert_eq!(summary["google"]["count"], 212);
    let ld = summary["json_ld"].to_string();
    assert!(!ld.contains("212") && !ld.contains("4.9"), "{ld}");

    let editor = staff_token(create_user(&app.db, "ed@test.ma", "x", true, Some("editor")).await);
    let (status, _) = app.request(Method::GET, url, None, Some(&editor)).await;
    assert_eq!(status, StatusCode::OK, "moderators can read");
    let (status, _) = app
        .request(
            Method::PUT,
            url,
            Some(json!({ "reviews.google.show_link": false })),
            Some(&editor),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
