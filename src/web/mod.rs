//! HTTP layer: router composition and cross-cutting middleware.

pub mod client;
pub mod csrf;
pub mod extract;
pub mod health;
pub mod limits;
pub mod money;
pub mod pagination;
pub mod percent;

use std::time::Duration;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware,
};
use tower::ServiceBuilder;
use tower_http::{
    compression::CompressionLayer,
    cors::{AllowOrigin, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    timeout::TimeoutLayer,
    trace::TraceLayer,
};

use crate::{auth, modules, state::AppState};

const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

pub fn router(state: AppState) -> Router {
    // Back-office: every route under /v1/admin requires a staff token (secure by default:
    // a route added here cannot be exposed by forgetting a check in its handler).
    let admin = Router::new()
        .nest(
            "/media",
            modules::media::admin_routes(
                state
                    .config
                    .media
                    .max_upload_bytes
                    .max(state.config.media.max_video_bytes),
            ),
        )
        .merge(modules::media::settings_routes())
        .merge(modules::booking_admin::admin_routes())
        .merge(modules::catalog::admin_routes())
        .merge(modules::pages::admin_routes())
        .merge(modules::seo::admin_routes())
        .merge(modules::shop::admin_routes())
        .merge(modules::translations::admin_routes())
        .merge(modules::i18n::admin_routes())
        .merge(modules::emails::admin_routes())
        .merge(modules::reviews::admin_routes())
        .merge(modules::analytics::admin_routes())
        .merge(auth::mfa::admin_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_staff,
        ));

    // Public API: the guest-session middleware identifies signed-in guests (and refreshes their
    // session transparently). The back office keeps its own cookie and guard.
    let public = Router::new()
        .merge(modules::booking::public_routes())
        .merge(modules::pages::public_routes())
        .merge(modules::seo::public_routes())
        .merge(modules::reviews::public_routes())
        .merge(modules::i18n::public_routes())
        .merge(modules::shop::public_routes(&state))
        .nest("/account", modules::account::routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::guest::guest_session,
        ));

    let api_v1 = Router::new()
        .nest("/auth", auth::routes())
        .merge(modules::analytics::public_routes())
        .merge(public)
        .nest("/admin", admin);

    Router::new()
        .merge(health::routes())
        .nest("/v1", api_v1)
        // JSON bodies stay small; only the media upload route raises its own limit.
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(
            ServiceBuilder::new()
                .layer(SetRequestIdLayer::new(REQUEST_ID, MakeRequestUuid))
                .layer(TraceLayer::new_for_http().make_span_with(request_span))
                .layer(PropagateRequestIdLayer::new(REQUEST_ID))
                .layer(TimeoutLayer::with_status_code(
                    StatusCode::REQUEST_TIMEOUT,
                    Duration::from_secs(15),
                ))
                .layer(CompressionLayer::new())
                .layer(cors(&state))
                .layer(middleware::from_fn_with_state(
                    state.clone(),
                    csrf::reject_foreign_origin,
                )),
        )
        .with_state(state)
}

/// The request span, without the query string and with secret-looking path segments masked: the
/// review form and unsubscribe links carry their token in the path, and tokens are never logged.
fn request_span(req: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    tracing::debug_span!(
        "request",
        method = %req.method(),
        path = %redact_path(req.uri().path()),
        version = ?req.version(),
    )
}

/// `/v1/public/reviews/request/Ayv2…qM` → `/v1/public/reviews/request/{token}`: a segment of 32+
/// URL-safe characters that is not a UUID.
pub fn redact_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let secret = seg.len() >= 32
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                && uuid::Uuid::parse_str(seg).is_err();
            if secret { "{token}" } else { seg }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn cors(state: &AppState) -> CorsLayer {
    let origins: Vec<HeaderValue> = state
        .config
        .cors_origins
        .iter()
        .filter_map(|o| o.parse().ok())
        .collect();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::ACCEPT_LANGUAGE,
            header::IF_MATCH,
            HeaderName::from_static("idempotency-key"),
            HeaderName::from_static("x-booking-token"),
            // A language preview link (`modules::i18n::preview`).
            HeaderName::from_static("x-locale-preview"),
        ])
        // The session cookie is sent cross-origin in local development (front :3001 → API :8080).
        // Safe because the allowed origins are an explicit list, never `*`.
        .allow_credentials(true)
        .expose_headers([REQUEST_ID, header::ETAG])
        .max_age(Duration::from_secs(3600))
}

#[cfg(test)]
mod tests {
    #[test]
    fn tokens_are_masked_in_logged_paths() {
        assert_eq!(
            super::redact_path(
                "/v1/public/reviews/request/Ayv2PJ9CK8QcJzBxB1KkZ_un3jgLVi2-iycpB4p7DqM"
            ),
            "/v1/public/reviews/request/{token}"
        );
        let id = "/v1/admin/reviews/0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        assert_eq!(super::redact_path(id), id);
        assert_eq!(super::redact_path("/v1/shop/products"), "/v1/shop/products");
    }
}
