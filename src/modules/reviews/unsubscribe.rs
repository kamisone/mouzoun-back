//! `GET /v1/public/reviews/unsubscribe/{token}`: what the unsubscribe page shows (never acts:
//! mail scanners open links). `POST`: unsubscribes, from the page or one click from the mailbox
//! (RFC 8058 `List-Unsubscribe-Post`, no Origin header, any body). Both answer the same way for
//! an unknown token and never reveal the address.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use serde_json::{Value, json};

use crate::{
    db::reviews::SuppressionReason,
    error::{AppError, AppResult},
    services::reviews::{suppressions, tokens},
    state::AppState,
    web::{client::ClientInfo, limits::rate_limit},
};

async fn limit(state: &AppState, client: &ClientInfo, token: &str) -> AppResult<()> {
    rate_limit(
        &state.cache,
        "review_unsub_ip",
        &client.key(),
        30,
        Duration::from_secs(600),
    )
    .await?;
    // The token is never a Redis key in clear.
    let key = crate::services::accounts::tokens::sha256_hex(token);
    rate_limit(
        &state.cache,
        "review_unsub_token",
        &key,
        10,
        Duration::from_secs(600),
    )
    .await
}

/// The request email of a token (first email or reminder).
async fn email_of(state: &AppState, token: &str) -> AppResult<String> {
    if !tokens::well_formed(token) {
        return Err(AppError::NotFound);
    }
    let hash = tokens::hash(token);
    sqlx::query_scalar!(
        r#"SELECT email::text AS "email!" FROM review_requests WHERE token_hash = $1 OR reminder_token_hash = $1"#,
        hash
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)
}

pub async fn status(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
) -> AppResult<Json<Value>> {
    limit(&state, &client, &token).await?;
    let email = email_of(&state, &token).await?;
    let mut conn = state.db.acquire().await?;
    let reason = suppressions::find(&mut conn, &email).await?;
    Ok(Json(json!({ "unsubscribed": reason.is_some() })))
}

pub async fn confirm(
    State(state): State<AppState>,
    client: ClientInfo,
    Path(token): Path<String>,
) -> AppResult<Json<Value>> {
    limit(&state, &client, &token).await?;
    let email = email_of(&state, &token).await?;
    let mut tx = state.db.begin().await?;
    suppressions::add(&mut tx, &email, SuppressionReason::Unsubscribed).await?;
    tx.commit().await?;
    Ok(Json(json!({ "unsubscribed": true })))
}
