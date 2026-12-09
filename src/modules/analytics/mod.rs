//! Audience measurement, public side (services::analytics):
//!
//! - `POST /v1/collect` (`/api/v1/collect` behind nginx): the browser's event batches. Always
//!   `204` (or `413` for an oversized body): analytics never fails a page.
//! - `POST /v1/consent`: proof of a cookie choice (no IP, no user agent).
//!
//! Mounted outside the guest-session middleware: these calls never set or refresh a cookie.
//!
//! Admin › Statistiques (`admin.rs`): reports, CSV export, settings, under `/v1/admin`.

mod admin;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use axum_extra::extract::CookieJar;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    auth::session,
    error::AppError,
    services::analytics::{
        collector::{self, Batch, Context},
        consent::{self, Choices, Source},
    },
    state::AppState,
    web::{client::ClientInfo, limits::rate_limit},
};

pub const VISITOR_COOKIE: &str = "mz_vid";
pub const NO_ANALYTICS_COOKIE: &str = "mz_noanalytics";

/// How long one `POST /collect` may take before its events are dropped.
const COLLECT_BUDGET: std::time::Duration = std::time::Duration::from_millis(800);
/// Sent by the full-stack test browser: its traffic is always marked as bot traffic.
pub const TEST_HEADER: &str = "x-mouzoun-test";

/// Admin › Statistiques (under `/v1/admin`, staff only; every handler checks its permission).
pub fn admin_routes() -> Router<AppState> {
    use axum::routing::get;
    Router::new()
        .route("/analytics/overview", get(admin::overview))
        .route("/analytics/funnel", get(admin::funnel))
        .route("/analytics/dropoff", get(admin::dropoff))
        .route("/analytics/demand", get(admin::demand))
        .route("/analytics/products", get(admin::products))
        .route("/analytics/traffic", get(admin::traffic))
        .route("/analytics/realtime", get(admin::realtime))
        .route("/analytics/home", get(admin::home))
        .route("/analytics/export.csv", get(admin::export))
        .route(
            "/analytics/settings",
            get(admin::get_settings).put(admin::update_settings),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/collect", post(collect))
        .route("/consent", post(record_consent))
        .route("/analytics/config", axum::routing::get(config))
        .layer(DefaultBodyLimit::max(collector::MAX_BODY))
}

fn header_is(headers: &HeaderMap, name: &str, value: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == value)
}

/// What the collector may read from a request: consent and analytics cookies, opt-out signals,
/// the IP and user agent (derived from, never kept).
pub fn context<'a>(
    client: &'a ClientInfo,
    user_agent: &'a str,
    jar: &'a CookieJar,
    headers: &HeaderMap,
) -> Context<'a> {
    Context {
        ip: client.ip,
        user_agent,
        consent_cookie: jar.get(consent::COOKIE).map(|c| c.value()),
        visitor_cookie: jar.get(VISITOR_COOKIE).map(|c| c.value()),
        no_analytics: jar
            .get(NO_ANALYTICS_COOKIE)
            .is_some_and(|c| c.value() == "1"),
        staff_session: jar.get(session::cookie_name(true)).is_some()
            || jar.get(session::cookie_name(false)).is_some(),
        opt_out_signal: header_is(headers, "sec-gpc", "1") || header_is(headers, "dnt", "1"),
        test_bot: header_is(headers, TEST_HEADER, "bot"),
    }
}

/// The measurement context of a checkout request (`analytics` field of its body), for the
/// conversion the server records later. `None`: nothing may be measured.
pub async fn checkout_visit(
    state: &AppState,
    client: &ClientInfo,
    jar: &CookieJar,
    headers: &HeaderMap,
    body: Option<&crate::services::analytics::conversions::FunnelBody>,
) -> Option<collector::Visit> {
    let body = body?;
    let ua = client.user_agent.clone().unwrap_or_default();
    let ctx = context(client, &ua, jar, headers);
    collector::visit(
        &state.analytics,
        &state.db,
        &state.cache,
        &ctx,
        body.level.as_deref(),
        body.sid.as_deref(),
        body.locale.as_deref(),
        state.clock.now(),
    )
    .await
}

/// `sendBeacon` posts `text/plain`: the body is read as JSON whatever its content type.
async fn collect(
    State(state): State<AppState>,
    client: ClientInfo,
    jar: CookieJar,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let Ok(batch) = serde_json::from_slice::<Batch>(&body) else {
        return StatusCode::NO_CONTENT;
    };
    let ua = client.user_agent.clone().unwrap_or_default();
    let ctx = context(&client, &ua, &jar, &headers);
    // Redis down: the connection manager waits for a reconnection, so the collector gives up
    // after a short budget (the events are dropped and counted) and still answers 204 at once.
    let events = batch.events.len() as u64;
    let work = collector::collect(
        &state.analytics,
        &state.db,
        &state.cache,
        ctx,
        batch,
        state.clock.now(),
    );
    if tokio::time::timeout(COLLECT_BUDGET, work).await.is_err() {
        collector::REDIS_DOWN.fetch_add(events, std::sync::atomic::Ordering::Relaxed);
        tracing::warn!("analytics: collector over its time budget (Redis down?), events dropped");
    }
    StatusCode::NO_CONTENT
}

/// What the browser needs to measure (public settings), cached 5 minutes.
async fn config(State(state): State<AppState>) -> impl axum::response::IntoResponse {
    let s = state.analytics.settings(&state.db).await;
    (
        [(axum::http::header::CACHE_CONTROL, "public, max-age=300")],
        Json(serde_json::json!({
            "enabled": s.enabled,
            "exempt_mode": s.exempt_mode,
            "session_timeout_minutes": s.session_timeout_minutes,
            // Public ids (they appear in any page that loads the tags); the browser loads
            // nothing from Google before consent.
            "ga4_measurement_id": (!s.ga4_measurement_id.is_empty()).then_some(&s.ga4_measurement_id),
            "google_ads_conversion": (!s.google_ads_conversion.is_empty()).then_some(&s.google_ads_conversion),
        })),
    )
}

#[derive(Debug, Deserialize)]
struct ConsentBody {
    consent_id: Uuid,
    policy_version: String,
    choices: Choices,
    source: Source,
    #[serde(default)]
    locale: Option<String>,
}

async fn record_consent(
    State(state): State<AppState>,
    client: ClientInfo,
    Json(body): Json<ConsentBody>,
) -> Result<StatusCode, AppError> {
    // The limit key is a hash: no IP address goes to Redis from these endpoints.
    let who = {
        use sha2::{Digest, Sha256};
        let h: [u8; 32] = Sha256::digest(client.key().as_bytes()).into();
        crate::services::analytics::keys::hex(&h[..8])
    };
    rate_limit(
        &state.cache,
        "consent",
        &who,
        30,
        std::time::Duration::from_secs(3600),
    )
    .await?;
    let version = body.policy_version.trim();
    if version.is_empty()
        || version.len() > 32
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_')
    {
        return Err(AppError::BadRequest("policy_version".into()));
    }
    consent::record(
        &state.db,
        body.consent_id,
        version,
        body.choices,
        body.source,
        body.locale.as_deref(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
