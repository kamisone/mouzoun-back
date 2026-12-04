//! Languages: the locale model, completeness of a translation and per-locale publication
//! (back/docs/i18n/README.md).
//!
//! | Route | Permission |
//! |---|---|
//! | GET /locales, GET /locales/preview/{token} (public) | — |
//! | GET /admin/locales | any staff (the editors' tabs) |
//! | PATCH /admin/locales/{code}, …/launch-checklist, …/launch, …/withdraw, …/preview-links | locales.manage |
//! | GET /admin/translations/summary, …/missing (CSV with `Accept: text/csv`) | content.read |
//! | POST /admin/translations/publish-complete | content.read + the entity's publish permission |
//! | GET /admin/i18n/{entity}/{id}/status | read permission of the entity |
//! | POST /admin/i18n/{entity}/{id}/locales/{code}/publish, …/unpublish, …/mark-reviewed | publish permission of the entity |
//!
//! `{entity}`: `product` (stays, activities, packages, extras, shop products), `page`, `category`.

pub mod admin;
pub mod completeness;
pub mod locales;
pub mod preview;
pub mod publish;
pub mod report;

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use self::{completeness::EntityType, locales::Locales};
use crate::{auth::Staff, error::AppResult, state::AppState};

/// `?unpublish_locale=de,es` on the editors' save endpoints: take these languages offline in the
/// same transaction when the change leaves their published translation incomplete.
#[derive(Debug, Default, serde::Deserialize)]
pub struct SaveQuery {
    pub unpublish_locale: Option<String>,
}

impl SaveQuery {
    pub fn locales(&self) -> Vec<String> {
        publish::parse_unpublish(self.unpublish_locale.as_deref())
    }
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/locales", get(public_locales))
        .route("/locales/preview/{token}", get(admin::check_preview))
}

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/i18n/{entity}/{id}/status", get(status))
        .route(
            "/i18n/{entity}/{id}/locales/{code}/publish",
            post(publish_locale),
        )
        .route(
            "/i18n/{entity}/{id}/locales/{code}/unpublish",
            post(unpublish_locale),
        )
        .route(
            "/i18n/{entity}/{id}/locales/{code}/mark-reviewed",
            post(mark_reviewed),
        )
        .route("/locales", get(admin::list))
        .route("/locales/{code}", axum::routing::patch(admin::patch))
        .route(
            "/locales/{code}/launch-checklist",
            get(admin::launch_checklist),
        )
        .route("/locales/{code}/launch", post(admin::launch))
        .route("/locales/{code}/withdraw", post(admin::withdraw))
        .route(
            "/locales/{code}/preview-links",
            get(admin::preview_links).post(admin::create_preview_link),
        )
        .route(
            "/locales/{code}/preview-links/{id}",
            axum::routing::delete(admin::revoke_preview_link),
        )
        .route("/translations/summary", get(admin::summary))
        .route("/translations/missing", get(admin::missing))
        .route(
            "/translations/publish-complete",
            post(admin::publish_complete),
        )
}

/// A public language, as the site and the Nuxt app need it.
#[derive(Debug, Serialize)]
pub struct PublicLocale {
    pub code: String,
    pub native_name: String,
    pub hreflang: String,
    pub intl_locale: String,
    pub is_rtl: bool,
    pub is_default: bool,
    pub sort_order: i32,
    /// Language of a UI string missing at runtime (never of content).
    pub fallback_code: Option<String>,
}

async fn public_locales(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let mut conn = state.db.acquire().await?;
    let ls = Locales::load(&mut conn).await?;
    let data: Vec<PublicLocale> = ls
        .public()
        .map(|l| PublicLocale {
            code: l.code.clone(),
            native_name: l.native_name.clone(),
            hreflang: l.hreflang.clone(),
            intl_locale: l.intl_locale.clone(),
            is_rtl: l.is_rtl,
            is_default: l.is_default,
            sort_order: l.sort_order,
            fallback_code: l.fallback_code.clone(),
        })
        .collect();
    // UI strings missing at runtime: the next language of every active one (preview included).
    let fallbacks: serde_json::Map<String, Value> = ls
        .active()
        .map(|l| (l.code.clone(), json!(l.fallback_code)))
        .collect();
    // Languages taken off the site after a launch: their URLs answer 302 (server/middleware).
    let withdrawn: Vec<&str> =
        ls.0.iter()
            .filter(|l| !l.is_public && l.launched_at.is_some())
            .map(|l| l.code.as_str())
            .collect();
    Ok(Json(
        json!({ "data": data, "fallbacks": fallbacks, "withdrawn": withdrawn }),
    ))
}

/// Read and publish permissions of an entity (as in its own editor).
pub(crate) async fn permissions_of(
    conn: &mut PgConnection,
    entity: EntityType,
    id: Uuid,
) -> AppResult<(&'static str, &'static str)> {
    Ok(match entity {
        EntityType::Page => ("content.read", "content.publish"),
        EntityType::Product => {
            let kind = sqlx::query_scalar!(
                r#"SELECT kind::text AS "k!" FROM products WHERE id = $1"#,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(crate::error::AppError::NotFound)?;
            if kind == "shop_product" {
                ("shop.read", "shop.catalog")
            } else {
                ("products.read", "products.write")
            }
        }
        EntityType::Category => {
            let scope = sqlx::query_scalar!(
                r#"SELECT scope::text AS "s!" FROM categories WHERE id = $1"#,
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(crate::error::AppError::NotFound)?;
            if scope == "shop" {
                ("shop.read", "shop.catalog")
            } else {
                ("products.read", "products.write")
            }
        }
    })
}

async fn status(
    State(state): State<AppState>,
    staff: Staff,
    Path((entity, id)): Path<(String, Uuid)>,
) -> AppResult<Json<Value>> {
    let entity = EntityType::parse(&entity)?;
    let mut conn = state.db.acquire().await?;
    let (read, _) = permissions_of(&mut conn, entity, id).await?;
    staff.require(read)?;
    let data = publish::status(&mut conn, &state.sections, entity, id).await?;
    Ok(Json(json!({ "data": data })))
}

async fn publish_locale(
    State(state): State<AppState>,
    staff: Staff,
    Path((entity, id, code)): Path<(String, Uuid, String)>,
) -> AppResult<Json<Value>> {
    let entity = EntityType::parse(&entity)?;
    let mut tx = state.db.begin().await?;
    let (_, write) = permissions_of(&mut tx, entity, id).await?;
    staff.require(write)?;
    publish::publish(&mut tx, &state.sections, &staff.actor(), entity, id, &code).await?;
    let data = publish::status(&mut tx, &state.sections, entity, id).await?;
    tx.commit().await?;
    Ok(Json(json!({ "data": data })))
}

async fn unpublish_locale(
    State(state): State<AppState>,
    staff: Staff,
    Path((entity, id, code)): Path<(String, Uuid, String)>,
) -> AppResult<Json<Value>> {
    let entity = EntityType::parse(&entity)?;
    let mut tx = state.db.begin().await?;
    let (_, write) = permissions_of(&mut tx, entity, id).await?;
    staff.require(write)?;
    publish::unpublish(&mut tx, &staff.actor(), entity, id, &code).await?;
    let data = publish::status(&mut tx, &state.sections, entity, id).await?;
    tx.commit().await?;
    Ok(Json(json!({ "data": data })))
}

async fn mark_reviewed(
    State(state): State<AppState>,
    staff: Staff,
    Path((entity, id, code)): Path<(String, Uuid, String)>,
) -> AppResult<Json<Value>> {
    let entity = EntityType::parse(&entity)?;
    let mut tx = state.db.begin().await?;
    let (_, write) = permissions_of(&mut tx, entity, id).await?;
    staff.require(write)?;
    publish::mark_reviewed(&mut tx, &staff.actor(), entity, id, &code).await?;
    let data = publish::status(&mut tx, &state.sections, entity, id).await?;
    tx.commit().await?;
    Ok(Json(json!({ "data": data })))
}
