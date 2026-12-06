//! Guest reviews over HTTP: one-click unsubscribe from review emails, the tokenised form and its
//! photos, the public summary and list, "Signaler", and Admin › Avis clients.

mod admin;
mod public;
mod settings;
mod unsubscribe;

pub use public::camp_node;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, patch, post, put},
};

use crate::{services::reviews::form::PHOTO_MAX_BYTES, state::AppState};

/// Room for the multipart envelope around the largest guest photo.
const MULTIPART_OVERHEAD: usize = 64 * 1024;

pub fn public_routes() -> Router<AppState> {
    let photo_limit = PHOTO_MAX_BYTES as usize + MULTIPART_OVERHEAD;
    Router::new()
        .route(
            "/public/reviews/unsubscribe/{token}",
            get(unsubscribe::status).post(unsubscribe::confirm),
        )
        .route(
            "/public/reviews/request/{token}",
            get(public::show).post(public::submit).put(public::update),
        )
        .route("/public/reviews/summary", get(public::summary))
        .route("/public/reviews", get(public::list))
        // `{key}`: a form token for uploads, a review id for reports (one name per position).
        .route(
            "/public/reviews/{key}/uploads",
            get(public::uploads)
                .post(public::upload)
                .layer(DefaultBodyLimit::max(photo_limit)),
        )
        .route(
            "/public/reviews/{key}/uploads/{id}",
            delete(public::remove_upload),
        )
        .route("/public/reviews/{key}/report", post(public::report))
}

/// Admin › Avis clients (under `/v1/admin`, staff only; every handler checks `reviews.moderate`).
pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/reviews", get(admin::list).post(admin::create))
        .route("/reviews/counts", get(admin::counts))
        .route("/reviews/stats", get(admin::stats))
        .route("/reviews/alerts", get(admin::alerts).put(admin::set_alerts))
        .route("/reviews/bulk", post(admin::bulk))
        .route(
            "/settings/reviews",
            get(settings::get).put(settings::update),
        )
        .route(
            "/reviews/{id}",
            get(admin::show).patch(admin::update).delete(admin::destroy),
        )
        .route(
            "/reviews/{id}/reply",
            put(admin::put_reply).delete(admin::delete_reply),
        )
        .route("/reviews/{id}/media/{media_id}", patch(admin::patch_photo))
        .route("/review-reports", get(admin::reports))
        .route("/review-reports/{id}", patch(admin::patch_report))
        .route("/review-requests", get(admin::requests_list))
        .route("/review-requests/{id}/resend", post(admin::resend))
        .route(
            "/bookings/{id}/review-request",
            post(admin::request_for_booking),
        )
        .route("/review-suppressions", get(admin::suppressions_list))
        .route(
            "/review-suppressions/{email}",
            get(admin::suppression_get).delete(admin::suppression_remove),
        )
}
