//! Per-locale publication (back/docs/i18n/README.md). In a strict locale, a product, page or
//! category goes live only when the owner publishes it in that language, and only while it is
//! complete ([`completeness`]). Fallback locales keep the old rule (live whenever the entity is).
//!
//! - products and categories: `{product,category}_translations.published_at`;
//! - pages: the published revision's `locales` (the strict locales it is live in), mirrored in
//!   `page_translations.published_at`.
//!
//! Every publish and unpublish writes an audit row, an outbox event (caches, sitemaps) and the
//! redirects of that language: an unpublished translation keeps an inactive redirect to the same
//! content in the default locale.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    completeness::{self, Completeness, EntityType, MissingField, PageSource},
    locales::Locales,
};
use crate::{
    error::{AppError, AppResult},
    modules::{
        pages::registry::SectionRegistry,
        seo::{redirects as seo, routes},
    },
    services::{
        audit::{self, Actor},
        outbox::{self, Event},
    },
};

/// The registry entity type of a product, page or category (`None`: no page of its own).
pub async fn route_entity(
    conn: &mut PgConnection,
    entity: EntityType,
    id: Uuid,
) -> AppResult<Option<&'static str>> {
    Ok(match entity {
        EntityType::Page => Some(routes::PAGE),
        EntityType::Category => {
            let scope = sqlx::query_scalar!(
                "SELECT scope::text AS \"s!\" FROM categories WHERE id = $1",
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
            (scope == "shop").then_some(routes::SHOP_CATEGORY)
        }
        EntityType::Product => {
            let kind = sqlx::query_scalar!(
                "SELECT kind::text AS \"k!\" FROM products WHERE id = $1",
                id
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
            routes::product_entity(&kind)
        }
    })
}

/// Live in the default locale (a strict locale cannot be published before).
async fn live_by_default(conn: &mut PgConnection, entity: EntityType, id: Uuid) -> AppResult<bool> {
    Ok(match entity {
        EntityType::Product => sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM products WHERE id = $1 AND status = 'published' AND deleted_at IS NULL) AS "x!""#,
            id
        )
        .fetch_one(&mut *conn)
        .await?,
        EntityType::Page => sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM page_revisions r JOIN pages p ON p.id = r.page_id
                              WHERE r.page_id = $1 AND r.status = 'published' AND p.deleted_at IS NULL) AS "x!""#,
            id
        )
        .fetch_one(&mut *conn)
        .await?,
        EntityType::Category => sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM categories WHERE id = $1 AND is_active) AS "x!""#,
            id
        )
        .fetch_one(&mut *conn)
        .await?,
    })
}

/// When the translation went live in `locale` (`None`: not published there).
pub async fn published_at(
    conn: &mut PgConnection,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> sqlx::Result<Option<DateTime<Utc>>> {
    Ok(match entity {
        EntityType::Product => sqlx::query_scalar!(
            "SELECT published_at FROM product_translations WHERE product_id = $1 AND locale = $2",
            id,
            locale
        )
        .fetch_optional(&mut *conn)
        .await?
        .flatten(),
        // The published revision decides; the translation row mirrors it with a date.
        EntityType::Page => sqlx::query_scalar!(
            r#"SELECT t.published_at FROM page_translations t
               WHERE t.page_id = $1 AND t.locale = $2
                 AND EXISTS (SELECT 1 FROM page_revisions r WHERE r.page_id = $1 AND r.status = 'published'
                             AND $2 = ANY (COALESCE(r.locales, '{}')))"#,
            id,
            locale
        )
        .fetch_optional(&mut *conn)
        .await?
        .flatten(),
        EntityType::Category => sqlx::query_scalar!(
            "SELECT published_at FROM category_translations WHERE category_id = $1 AND locale = $2",
            id,
            locale
        )
        .fetch_optional(&mut *conn)
        .await?
        .flatten(),
    })
}

fn incomplete(locale: &str, missing: &[MissingField]) -> AppError {
    AppError::domain(
        StatusCode::UNPROCESSABLE_ENTITY,
        "translation_incomplete",
        format!("the `{locale}` translation is incomplete"),
    )
    .with_details(json!({ "locale": locale, "missing": missing }))
}

fn strict_locale<'a>(
    locales: &'a Locales,
    locale: &str,
) -> AppResult<&'a super::locales::LocaleInfo> {
    locales
        .get(locale)
        .filter(|l| l.strict && l.is_active)
        .ok_or_else(|| {
            AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_strict_locale",
                "per-language publication only exists for strict languages",
            )
        })
}

/// Publishes `id` in the strict locale `locale` (its current version: for a page, the published
/// revision; publish the draft from the page builder to change it).
#[allow(clippy::too_many_arguments)]
pub async fn publish(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> AppResult<()> {
    let locales = Locales::load(conn).await?;
    strict_locale(&locales, locale)?;
    if !live_by_default(conn, entity, id).await? {
        return Err(AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_published_by_default",
            "publish it in the default language first",
        ));
    }
    let c =
        completeness::completeness(conn, reg, entity, id, locale, locales.default_code()).await?;
    if !c.complete {
        return Err(incomplete(locale, &c.missing));
    }
    let route = route_entity(conn, entity, id).await?;
    let before = match route {
        Some(t) => seo::snapshot(conn, t, id).await?,
        None => None,
    };
    match entity {
        EntityType::Product => {
            sqlx::query!(
                "UPDATE product_translations SET published_at = COALESCE(published_at, now()), reviewed_at = now()
                 WHERE product_id = $1 AND locale = $2",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
        }
        EntityType::Category => {
            sqlx::query!(
                "UPDATE category_translations SET published_at = COALESCE(published_at, now()), reviewed_at = now()
                 WHERE category_id = $1 AND locale = $2",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
        }
        EntityType::Page => {
            sqlx::query!(
                "UPDATE page_revisions SET locales = array(SELECT DISTINCT unnest(COALESCE(locales, '{}') || ARRAY[$2]))
                 WHERE page_id = $1 AND status = 'published'",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
            sync_page_translations(conn, id).await?;
        }
    }
    after(conn, actor, entity, id, route, before, "published", locale).await
}

/// Takes `id` off the strict locale `locale` (unpublishing the default locale unpublishes
/// everything, as before: that is the entity's own status).
pub async fn unpublish(
    conn: &mut PgConnection,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> AppResult<()> {
    let locales = Locales::load(conn).await?;
    strict_locale(&locales, locale)?;
    let route = route_entity(conn, entity, id).await?;
    let before = match route {
        Some(t) => seo::snapshot(conn, t, id).await?,
        None => None,
    };
    clear(conn, entity, id, locale).await?;
    // The translation's URL keeps an inactive redirect to the same content in the default locale.
    if let (Some(t), Some(b)) = (route, &before)
        && let (Some(from), Some(to)) = (b.paths.get(locale), b.paths.get(locales.default_code()))
    {
        let paths = BTreeMap::from([(locale.to_string(), from.clone())]);
        let targets = BTreeMap::from([(locale.to_string(), to.clone())]);
        seo::record_removal(conn, t, id, &paths, &targets, false).await?;
    }
    after(conn, actor, entity, id, route, None, "unpublished", locale).await
}

async fn clear(
    conn: &mut PgConnection,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> AppResult<()> {
    match entity {
        EntityType::Product => {
            sqlx::query!(
                "UPDATE product_translations SET published_at = NULL WHERE product_id = $1 AND locale = $2",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
        }
        EntityType::Category => {
            sqlx::query!(
                "UPDATE category_translations SET published_at = NULL WHERE category_id = $1 AND locale = $2",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
        }
        EntityType::Page => {
            sqlx::query!(
                "UPDATE page_revisions SET locales = array_remove(COALESCE(locales, '{}'), $2)
                 WHERE page_id = $1 AND status IN ('published', 'scheduled')",
                id,
                locale
            )
            .execute(&mut *conn)
            .await?;
            sync_page_translations(conn, id).await?;
        }
    }
    Ok(())
}

/// `page_translations.published_at` follows the published revision's strict locales (fallback
/// locales: live with the page).
pub async fn sync_page_translations(conn: &mut PgConnection, page_id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE page_translations t
         SET published_at = CASE
                 WHEN r.page_id IS NULL THEN NULL
                 WHEN l.publish_mode = 'fallback' OR t.locale = ANY (COALESCE(r.locales, '{}'))
                     THEN COALESCE(t.published_at, now())
                 ELSE NULL END,
             reviewed_at = CASE WHEN t.published_at IS NULL AND r.page_id IS NOT NULL
                                 AND (l.publish_mode = 'fallback' OR t.locale = ANY (COALESCE(r.locales, '{}')))
                                THEN now() ELSE t.reviewed_at END
         FROM locales l
         LEFT JOIN page_revisions r ON r.page_id = $1 AND r.status = 'published'
         WHERE t.page_id = $1 AND l.code = t.locale",
        page_id
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// A revision put live in strict languages: the editor published those translations with it,
/// so they count as reviewed against the default language ("fr modifié" cleared).
pub async fn mark_published_reviewed(conn: &mut PgConnection, page_id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE page_translations t SET reviewed_at = clock_timestamp()
         FROM page_revisions r
         WHERE r.page_id = $1 AND r.status = 'published' AND t.page_id = $1
           AND t.locale = ANY (COALESCE(r.locales, '{}'))",
        page_id
    )
    .execute(conn)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn after(
    conn: &mut PgConnection,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    route: Option<&'static str>,
    before: Option<seo::Before>,
    what: &str,
    locale: &str,
) -> AppResult<()> {
    audit::record(
        conn,
        actor,
        &format!("{}.locale_{what}", entity.as_str()),
        entity.as_str(),
        &id.to_string(),
        json!({ "locale": locale }),
    )
    .await?;
    let event = match entity {
        EntityType::Product => Event::ProductUpdated { product_id: id },
        EntityType::Page => Event::PageUpdated { page_id: id },
        EntityType::Category => Event::ContentChanged {
            ref_type: "category".into(),
            ref_id: id,
        },
    };
    outbox::enqueue(conn, &event).await?;
    if let Some(t) = route {
        seo::after_change(conn, actor, t, id, before).await?;
    }
    Ok(())
}

/// Marks the translation as checked against the current default-locale text ("fr modifié"
/// flag cleared). Never publishes or unpublishes anything.
pub async fn mark_reviewed(
    conn: &mut PgConnection,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> AppResult<()> {
    let n = match entity {
        EntityType::Product => sqlx::query!(
            "UPDATE product_translations SET reviewed_at = now() WHERE product_id = $1 AND locale = $2",
            id,
            locale
        )
        .execute(&mut *conn)
        .await?
        .rows_affected(),
        EntityType::Page => sqlx::query!(
            "UPDATE page_translations SET reviewed_at = now() WHERE page_id = $1 AND locale = $2",
            id,
            locale
        )
        .execute(&mut *conn)
        .await?
        .rows_affected(),
        EntityType::Category => sqlx::query!(
            "UPDATE category_translations SET reviewed_at = now() WHERE category_id = $1 AND locale = $2",
            id,
            locale
        )
        .execute(&mut *conn)
        .await?
        .rows_affected(),
    };
    if n == 0 {
        return Err(AppError::NotFound);
    }
    audit::record(
        conn,
        actor,
        &format!("{}.locale_reviewed", entity.as_str()),
        entity.as_str(),
        &id.to_string(),
        json!({ "locale": locale }),
    )
    .await?;
    Ok(())
}

/// One locale of an entity, for the editors' tabs and the Traductions screen.
#[derive(Debug, Clone, Serialize)]
pub struct LocaleStatus {
    pub locale: String,
    pub strict: bool,
    pub is_default: bool,
    /// Live in that language (fallback locales: whenever the entity is).
    pub published: bool,
    pub published_at: Option<DateTime<Utc>>,
    /// The default locale changed after this translation was published or reviewed.
    pub source_changed: bool,
    #[serde(flatten)]
    pub completeness: Completeness,
}

/// Every active locale of an entity. Pages are judged on their draft (what the editor sees).
pub async fn status(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    entity: EntityType,
    id: Uuid,
) -> AppResult<Vec<LocaleStatus>> {
    let locales = Locales::load(conn).await?;
    let def = locales.default_code().to_string();
    let live = live_by_default(conn, entity, id).await?;
    let changed = source_changed(conn, entity, id, &def).await?;
    let mut out = Vec::new();
    for l in locales.active() {
        let c = match entity {
            EntityType::Page => {
                completeness::page(conn, reg, id, &l.code, &def, PageSource::Draft).await?
            }
            _ => completeness::completeness(conn, reg, entity, id, &l.code, &def).await?,
        };
        let at = published_at(conn, entity, id, &l.code).await?;
        out.push(LocaleStatus {
            locale: l.code.clone(),
            strict: l.strict,
            is_default: l.is_default,
            published: live && (!l.strict || at.is_some()),
            published_at: at,
            source_changed: l.strict && at.is_some() && changed.contains(&l.code),
            completeness: c,
        });
    }
    Ok(out)
}

/// Strict locales of `id` whose translation was reviewed (or published) before the default
/// locale's last change.
async fn source_changed(
    conn: &mut PgConnection,
    entity: EntityType,
    id: Uuid,
    def: &str,
) -> sqlx::Result<Vec<String>> {
    Ok(match entity {
        EntityType::Product => sqlx::query_scalar!(
            r#"SELECT t.locale AS "l!" FROM product_translations t
               JOIN product_translations d ON d.product_id = t.product_id AND d.locale = $2
               WHERE t.product_id = $1 AND t.locale <> $2 AND d.content_changed_at > COALESCE(t.reviewed_at, t.published_at)"#,
            id,
            def
        )
        .fetch_all(&mut *conn)
        .await?,
        // A page's sections change only through a publication, and publishing a revision with a
        // strict language marks it reviewed (`mark_published_reviewed`): the page's own texts
        // (title, excerpt, SEO) changing afterwards is what flags it.
        EntityType::Page => sqlx::query_scalar!(
            r#"SELECT t.locale AS "l!" FROM page_translations t
               JOIN page_translations d ON d.page_id = t.page_id AND d.locale = $2
               WHERE t.page_id = $1 AND t.locale <> $2
                 AND d.content_changed_at > COALESCE(t.reviewed_at, t.published_at)"#,
            id,
            def
        )
        .fetch_all(&mut *conn)
        .await?,
        EntityType::Category => sqlx::query_scalar!(
            r#"SELECT t.locale AS "l!" FROM category_translations t
               JOIN category_translations d ON d.category_id = t.category_id AND d.locale = $2
               WHERE t.category_id = $1 AND t.locale <> $2 AND d.content_changed_at > COALESCE(t.reviewed_at, t.published_at)"#,
            id,
            def
        )
        .fetch_all(&mut *conn)
        .await?,
    })
}

/// After saving a product or category (inside the save transaction): a strict locale that is
/// live must still be complete. Locales listed in `unpublish` are taken offline in the same
/// transaction instead (`?unpublish_locale=de`); otherwise the save is refused with
/// `translation_would_be_incomplete` and the missing fields, so the editor can confirm.
pub async fn guard_after_save(
    conn: &mut PgConnection,
    reg: &SectionRegistry,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    unpublish: &[String],
) -> AppResult<()> {
    let locales = Locales::load(conn).await?;
    let def = locales.default_code().to_string();
    let mut broken = Vec::new();
    for l in locales.strict_active() {
        if published_at(conn, entity, id, &l.code).await?.is_none() {
            continue;
        }
        let c = completeness::completeness(conn, reg, entity, id, &l.code, &def).await?;
        if c.complete {
            continue;
        }
        if unpublish.contains(&l.code) {
            unpublish_one(conn, actor, entity, id, &l.code).await?;
        } else {
            broken.push(json!({ "locale": l.code, "missing": c.missing }));
        }
    }
    if broken.is_empty() {
        return Ok(());
    }
    Err(AppError::domain(
        StatusCode::UNPROCESSABLE_ENTITY,
        "translation_would_be_incomplete",
        "this change takes a published translation below its required fields",
    )
    .with_details(json!({ "locales": broken })))
}

async fn unpublish_one(
    conn: &mut PgConnection,
    actor: &Actor,
    entity: EntityType,
    id: Uuid,
    locale: &str,
) -> AppResult<()> {
    Box::pin(unpublish(conn, actor, entity, id, locale)).await
}

/// `?unpublish_locale=de,es` → `["de", "es"]`.
pub fn parse_unpublish(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_unpublish;

    #[test]
    fn unpublish_list_is_comma_separated() {
        assert_eq!(parse_unpublish(Some("de, es,")), ["de", "es"]);
        assert!(parse_unpublish(None).is_empty());
    }
}
