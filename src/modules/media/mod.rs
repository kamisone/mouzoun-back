//! Media library backed by object storage (back/docs/media/README.md).
//!
//! Upload: `POST /v1/admin/media` (multipart). The API checks the real type (magic bytes), the
//! size and duplicates, stores the file as a private temporary object and queues a job; the
//! media worker (`media_worker`, its own service) cleans it, generates the variants
//! ([`variants`]) and marks it `ready`. Browsers never write to a bucket, so no bucket needs a
//! CORS rule and the ACLs stay under the application's control.

pub mod cache;
mod handlers;
pub mod jobs;
pub mod library;
pub mod licences;
pub mod lifecycle;
pub mod model;
pub mod ops;
pub mod policy;
pub mod process;
pub mod resolve;
pub mod runner;
pub mod search;
mod service;
pub mod usages;
pub mod variants;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post, put},
};

pub use service::MediaService;

use crate::state::AppState;

/// Room for the multipart envelope around the largest allowed file.
const MULTIPART_OVERHEAD: usize = 64 * 1024;

/// `/v1/admin/media` (staff guard applied by the admin router). `max_upload_bytes` is the largest
/// allowed file of any kind (videos); the service then checks each kind's own limit.
pub fn admin_routes(max_upload_bytes: i64) -> Router<AppState> {
    let limit = usize::try_from(max_upload_bytes).unwrap_or(0) + MULTIPART_OVERHEAD;
    Router::new()
        .route(
            "/",
            get(handlers::list)
                // Only this route accepts large bodies; the API-wide limit stays at 1 MiB.
                .post(handlers::upload)
                .layer(DefaultBodyLimit::max(limit)),
        )
        .route("/status", get(handlers::statuses))
        .route("/browse", get(library::browse_handler))
        .route("/items", get(library::items_handler))
        .route("/bulk", post(library::bulk))
        .route(
            "/folders",
            get(library::folders).post(library::create_folder),
        )
        .route(
            "/folders/{id}",
            axum::routing::patch(library::update_folder).delete(library::delete_folder),
        )
        .route("/folders/{id}/move-contents", post(library::move_contents))
        .route("/tags", get(library::tags).post(library::create_tag))
        .route("/{id}/detail", get(library::detail_handler))
        .route("/{id}/download", get(library::download))
        .route("/bulk/trash", post(handlers::bulk_trash))
        .route(
            "/{id}",
            get(handlers::get)
                .delete(handlers::delete)
                .patch(library::update),
        )
        .route("/{id}/retry", post(handlers::retry))
        .route("/{id}/restore", post(handlers::restore))
        .route("/{id}/purge", axum::routing::delete(handlers::purge))
        .route("/{id}/usages", get(handlers::usages))
        .route(
            "/{id}/replace-everywhere",
            post(handlers::replace_everywhere),
        )
        .route(
            "/{id}/file",
            post(handlers::replace_file).layer(DefaultBodyLimit::max(limit)),
        )
        // Alt texts, titles and captions per language (content.write).
        .route(
            "/{id}/texts",
            put(crate::modules::pages::gallery::admin_media_texts),
        )
}

/// `/v1/admin/settings/media`: the settings that hold a media file (default share image, email
/// logo), chosen with the shared picker.
pub fn settings_routes() -> Router<AppState> {
    Router::new().route(
        "/settings/media",
        get(library::media_settings).put(library::update_media_settings),
    )
}
