//! Opening online booking: the checklist (`dashboard.read`) and the switch (`settings.write`).
//! Turning booking on is refused while a required check fails; turning it off always works.

use axum::{Json, extract::State, http::StatusCode};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    services::{
        audit,
        booking::go_live::{self, Checklist},
        outbox::{self, Event},
    },
    state::AppState,
};

pub async fn checklist(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Checklist>> {
    staff.require("dashboard.read")?;
    Ok(Json(
        go_live::run(&state.db, &state.config, Utc::now()).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct SwitchBody {
    pub enabled: bool,
}

pub async fn switch(
    State(state): State<AppState>,
    staff: Staff,
    Json(body): Json<SwitchBody>,
) -> AppResult<Json<Checklist>> {
    staff.require("settings.write")?;
    let now = Utc::now();
    let list = go_live::run(&state.db, &state.config, now).await?;
    if body.enabled && !list.ready {
        let failing: Vec<&str> = list
            .checks
            .iter()
            .filter(|c| c.required && !c.ok)
            .map(|c| c.key)
            .collect();
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "go_live_blocked",
            "booking cannot open before every required check passes",
        )
        .with_details(json!({ "failing": failing })));
    }
    let mut tx = state.db.begin().await?;
    let before = sqlx::query_scalar!(
        "UPDATE settings s SET value = $1 FROM settings old
         WHERE s.key = 'booking.enabled' AND old.key = s.key RETURNING old.value",
        json!(body.enabled)
    )
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "settings.update",
        "setting",
        "booking.enabled",
        json!({ "before": before, "after": body.enabled }),
    )
    .await?;
    outbox::enqueue(
        &mut tx,
        &Event::SettingsUpdated {
            key: "booking.enabled".into(),
        },
    )
    .await?;
    tx.commit().await?;
    // The public funnel reads the cached settings: clear them now, the worker does it again.
    state.cache.delete(["settings:booking"]).await;
    Ok(Json(go_live::run(&state.db, &state.config, now).await?))
}

#[derive(Debug, Deserialize)]
pub struct ReviewCheckBody {
    /// `templates` (review email templates) or `policy` (reviews policy page).
    pub item: String,
    pub checked: bool,
}

/// The owner confirms (or withdraws the confirmation) that the review email templates or the
/// reviews policy page were read in every language. Review requests can be turned on only after
/// both (Paramètres › Avis).
pub async fn review_check(
    State(state): State<AppState>,
    staff: Staff,
    Json(body): Json<ReviewCheckBody>,
) -> AppResult<Json<Checklist>> {
    staff.require("settings.write")?;
    if !matches!(body.item.as_str(), "templates" | "policy") {
        return Err(AppError::BadRequest("item: templates | policy".into()));
    }
    let now = Utc::now();
    let mut tx = state.db.begin().await?;
    let value = if body.checked {
        json!({ "by": staff.id, "at": now })
    } else {
        serde_json::Value::Null
    };
    sqlx::query!(
        "UPDATE settings SET value = CASE WHEN $2::jsonb = 'null'::jsonb THEN value - $1 ELSE jsonb_set(value, ARRAY[$1], $2) END,
                updated_by = $3, updated_at = now()
         WHERE key = 'reviews.launch_checks'",
        body.item,
        value,
        staff.id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "setting.updated",
        "setting",
        "reviews.launch_checks",
        json!({ "item": body.item, "checked": body.checked }),
    )
    .await?;
    // Withdrawing a confirmation turns requests off again: they need both.
    if !body.checked {
        sqlx::query!(
            "UPDATE settings SET value = 'false'::jsonb WHERE key = 'reviews.request.enabled'"
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(go_live::run(&state.db, &state.config, now).await?))
}
