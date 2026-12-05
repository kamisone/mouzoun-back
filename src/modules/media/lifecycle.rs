//! Safe delete: the trash (refused while a file is used), restore, purge (objects then row),
//! the daily purge of old trash, and "Remplacer partout par…" (every reference swapped in one
//! transaction). Every change is audited and announced on the outbox so caches are dropped.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use chrono::{DateTime, Datelike, Utc};
use serde::Serialize;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::usages::{self, Usage, Wanted};
use crate::{
    error::{AppError, AppResult},
    infra::storage::Buckets,
    services::{
        audit::{self, Actor},
        outbox::{self, Event},
    },
};

fn in_use(usages: Vec<Usage>) -> AppError {
    AppError::domain(
        StatusCode::CONFLICT,
        "media_in_use",
        "Ce fichier est utilisé : remplacez-le ou retirez-le de ces contenus avant de le supprimer.",
    )
    .with_details(json!({ "usages": usages }))
}

/// Moves a file to the trash. Refused (409 `media_in_use`, with the uses) while it is used.
pub async fn trash(db: &PgPool, id: Uuid, actor: &Actor) -> AppResult<()> {
    let mut tx = db.begin().await?;
    let found = sqlx::query_scalar!(
        "SELECT id FROM media_assets WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        id
    )
    .fetch_optional(&mut *tx)
    .await?;
    if found.is_none() {
        return Err(AppError::NotFound);
    }
    let used = usages::list(&mut tx, id).await?;
    if !used.is_empty() {
        return Err(in_use(used));
    }
    sqlx::query!(
        "UPDATE media_assets SET deleted_at = now(), deleted_by = $2 WHERE id = $1",
        id,
        actor.user_id
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        actor,
        "media.trashed",
        "media_asset",
        &id.to_string(),
        json!({}),
    )
    .await?;
    outbox::enqueue(&mut tx, &Event::MediaUpdated { media_id: id }).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Skipped {
    pub id: Uuid,
    pub original_filename: String,
    pub usage_count: usize,
}

#[derive(Debug, Serialize)]
pub struct BulkTrash {
    pub trashed: Vec<Uuid>,
    /// Used files are left where they are ("3 fichiers non supprimés car utilisés").
    pub skipped: Vec<Skipped>,
}

pub async fn trash_many(db: &PgPool, ids: &[Uuid], actor: &Actor) -> AppResult<BulkTrash> {
    let mut out = BulkTrash {
        trashed: Vec::new(),
        skipped: Vec::new(),
    };
    for id in ids {
        match trash(db, *id, actor).await {
            Ok(()) => out.trashed.push(*id),
            Err(AppError::Domain {
                code: "media_in_use",
                details,
                ..
            }) => {
                let name = sqlx::query_scalar!(
                    "SELECT original_filename FROM media_assets WHERE id = $1",
                    id
                )
                .fetch_one(db)
                .await?;
                out.skipped.push(Skipped {
                    id: *id,
                    original_filename: name,
                    usage_count: details
                        .and_then(|d| d["usages"].as_array().map(Vec::len))
                        .unwrap_or(0),
                });
            }
            Err(AppError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

pub async fn restore(db: &PgPool, id: Uuid, actor: &Actor) -> AppResult<()> {
    let mut tx = db.begin().await?;
    let restored = sqlx::query!(
        "UPDATE media_assets SET deleted_at = NULL, deleted_by = NULL WHERE id = $1 AND deleted_at IS NOT NULL",
        id
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if restored == 0 {
        return Err(AppError::NotFound);
    }
    audit::record(
        &mut tx,
        actor,
        "media.restored",
        "media_asset",
        &id.to_string(),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Deletes a trashed file for good: every object of every version, then the row. The uses are
/// checked again. Running it twice is harmless (a missing object or row is not an error).
pub async fn purge(db: &PgPool, buckets: &Buckets, id: Uuid, actor: &Actor) -> AppResult<bool> {
    let Some(row) = sqlx::query!(
        "SELECT bucket, object_key, created_at, deleted_at, original_filename, storage_provider
         FROM media_assets WHERE id = $1",
        id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(false);
    };
    if row.deleted_at.is_none() {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "not_in_trash",
            "Seuls les fichiers de la corbeille peuvent être supprimés définitivement.",
        ));
    }
    let used = usages::list(&mut *db.acquire().await?, id).await?;
    if !used.is_empty() {
        return Err(in_use(used));
    }
    if row.storage_provider == "gcs" {
        let storage = buckets.by_name(&row.bucket);
        let mut keys: BTreeSet<String> = BTreeSet::new();
        keys.extend(storage.list(&asset_prefix(id, row.created_at)).await?);
        keys.extend(storage.list(&format!("tmp/uploads/{id}/")).await?);
        keys.insert(row.object_key.clone());
        for key in keys {
            storage.delete(&key).await?;
        }
    }
    let mut tx = db.begin().await?;
    let deleted = sqlx::query!(
        "DELETE FROM media_assets WHERE id = $1 AND deleted_at IS NOT NULL",
        id
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if deleted == 1 {
        audit::record(
            &mut tx,
            actor,
            "media.purged",
            "media_asset",
            &id.to_string(),
            json!({ "original_filename": row.original_filename }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(deleted == 1)
}

/// `media/<yyyy>/<mm>/<id>/`: every version of the asset.
pub fn asset_prefix(id: Uuid, created_at: DateTime<Utc>) -> String {
    format!(
        "media/{:04}/{:02}/{id}/",
        created_at.year(),
        created_at.month()
    )
}

/// Daily: files in the trash for longer than `media.trash_retention_days` are purged (still
/// used ones are left, and reported in the logs).
pub async fn purge_expired(db: &PgPool, buckets: &Buckets) -> anyhow::Result<usize> {
    let days = crate::services::settings::number(db, "media.trash_retention_days", 30).await?;
    let ids = sqlx::query_scalar!(
        "SELECT id FROM media_assets
         WHERE deleted_at IS NOT NULL AND deleted_at < now() - make_interval(days => $1)",
        days as i32
    )
    .fetch_all(db)
    .await?;
    let mut purged = 0;
    for id in ids {
        match purge(db, buckets, id, &Actor::system()).await {
            Ok(true) => purged += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(media = %id, error = %e, "media: trashed file not purged"),
        }
    }
    Ok(purged)
}

// ---- Remplacer partout ------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ReplaceReport {
    pub replaced: Vec<Usage>,
    /// The old file went to the trash (it may stay when an app-generated use is left).
    pub trashed: bool,
}

/// Swaps every reference to `old` for `new` in one transaction (foreign keys, gallery items in
/// their position, settings, page-builder JSON and its references, the live published and
/// scheduled revisions, HTML image URLs), then trashes `old`. Historical revisions are left as
/// they are. Any failure rolls everything back.
pub async fn replace_everywhere(
    db: &PgPool,
    buckets: &Buckets,
    old: Uuid,
    new: Uuid,
    actor: &Actor,
) -> AppResult<ReplaceReport> {
    if old == new {
        return Err(AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "same_media",
            "Choisissez un autre fichier que celui à remplacer.",
        ));
    }
    let mut tx = db.begin().await?;
    let old_row = sqlx::query!(
        "SELECT kind FROM media_assets WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
        old
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let kinds = [old_row.kind.as_str()];
    usages::check_usable(
        &mut tx,
        &[Wanted {
            id: new,
            kinds: &kinds,
            field: "Fichier de remplacement",
        }],
    )
    .await?;
    let before = usages::list(&mut tx, old).await?;
    let new_url = sqlx::query!(
        "SELECT object_key, bucket, storage_provider FROM media_assets WHERE id = $1",
        new
    )
    .fetch_one(&mut *tx)
    .await
    .map(|r| {
        if r.storage_provider == "site" {
            r.object_key
        } else {
            buckets.by_name(&r.bucket).public_url(&r.object_key)
        }
    })?;

    let touched = swap_references(&mut tx, old, new, &new_url).await?;

    let left = usages::list(&mut tx, old).await?;
    let trashed = left.is_empty();
    if trashed {
        sqlx::query!(
            "UPDATE media_assets SET deleted_at = now(), deleted_by = $2 WHERE id = $1",
            old,
            actor.user_id
        )
        .execute(&mut *tx)
        .await?;
    }
    audit::record(
        &mut tx,
        actor,
        "media.replaced_everywhere",
        "media_asset",
        &old.to_string(),
        json!({ "replacement": new, "usages": before, "trashed": trashed }),
    )
    .await?;
    for event in touched.events(old, new) {
        outbox::enqueue(&mut tx, &event).await?;
    }
    tx.commit().await?;
    Ok(ReplaceReport {
        replaced: before,
        trashed,
    })
}

/// What a swap changed, for the invalidation events.
#[derive(Default)]
struct Touched {
    products: BTreeSet<Uuid>,
    pages: BTreeSet<Uuid>,
    settings: BTreeSet<String>,
    content: BTreeSet<(&'static str, Uuid)>,
}

impl Touched {
    fn events(&self, old: Uuid, new: Uuid) -> Vec<Event> {
        let mut out: Vec<Event> = Vec::new();
        out.extend(
            self.products
                .iter()
                .map(|id| Event::ProductUpdated { product_id: *id }),
        );
        out.extend(
            self.pages
                .iter()
                .map(|id| Event::PageUpdated { page_id: *id }),
        );
        out.extend(
            self.settings
                .iter()
                .map(|key| Event::SettingsUpdated { key: key.clone() }),
        );
        out.extend(self.content.iter().map(|(t, id)| Event::ContentChanged {
            ref_type: (*t).to_string(),
            ref_id: *id,
        }));
        out.push(Event::MediaUpdated { media_id: old });
        out.push(Event::MediaUpdated { media_id: new });
        out
    }
}

async fn swap_references(
    conn: &mut PgConnection,
    old: Uuid,
    new: Uuid,
    new_url: &str,
) -> sqlx::Result<Touched> {
    let mut t = Touched::default();

    // Plain foreign keys.
    t.content.extend(
        sqlx::query_scalar!(
            "UPDATE categories SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| ("category", id)),
    );
    t.content.extend(
        sqlx::query_scalar!(
            "UPDATE places SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| ("place", id)),
    );
    t.content.extend(
        sqlx::query_scalar!(
            "UPDATE farm_crops SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| ("crop", id)),
    );
    t.products.extend(
        sqlx::query_scalar!(
            "UPDATE products SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.products.extend(
        sqlx::query_scalar!(
            "UPDATE products SET video_media_id = $2 WHERE video_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.products.extend(
        sqlx::query_scalar!("UPDATE product_translations SET og_media_id = $2 WHERE og_media_id = $1 RETURNING product_id", old, new)
            .fetch_all(&mut *conn).await?,
    );
    t.products.extend(
        sqlx::query_scalar!(
            "UPDATE itinerary_steps SET media_id = $2 WHERE media_id = $1 RETURNING product_id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.products.extend(
        sqlx::query_scalar!(
            r#"UPDATE product_option_values v SET swatch_media_id = $2 FROM product_options o
               WHERE o.id = v.option_id AND v.swatch_media_id = $1 RETURNING o.product_id"#,
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.products.extend(
        sqlx::query_scalar!("UPDATE product_variants SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING product_id", old, new)
            .fetch_all(&mut *conn).await?,
    );
    // Variant photos: in place, unless the variant already has the new one.
    t.products.extend(
        sqlx::query_scalar!(
            r#"UPDATE product_variant_media m SET media_id = $2 FROM product_variants v
               WHERE v.id = m.variant_id AND m.media_id = $1
                 AND NOT EXISTS (SELECT 1 FROM product_variant_media x WHERE x.variant_id = m.variant_id AND x.media_id = $2)
               RETURNING v.product_id"#,
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    sqlx::query!("DELETE FROM product_variant_media WHERE media_id = $1", old)
        .execute(&mut *conn)
        .await?;
    t.content.extend(
        sqlx::query_scalar!(
            "UPDATE variation_values SET swatch_media_id = $2 WHERE swatch_media_id = $1 RETURNING attribute_id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| ("variation", id)),
    );
    t.pages.extend(
        sqlx::query_scalar!(
            "UPDATE pages SET cover_media_id = $2 WHERE cover_media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.pages.extend(
        sqlx::query_scalar!("UPDATE page_translations SET og_media_id = $2 WHERE og_media_id = $1 RETURNING page_id", old, new)
            .fetch_all(&mut *conn).await?,
    );
    t.content.extend(
        sqlx::query_scalar!(
            "UPDATE banners SET media_id = $2 WHERE media_id = $1 RETURNING id",
            old,
            new
        )
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|id| ("banner", id)),
    );
    sqlx::query!(
        "UPDATE section_types SET preview_media_id = $2 WHERE preview_media_id = $1",
        old,
        new
    )
    .execute(&mut *conn)
    .await?;
    t.settings.extend(
        sqlx::query_scalar!(
            r#"UPDATE settings SET value = to_jsonb($2::text)
               WHERE value_type = 'media_id' AND value #>> '{}' = $1::text RETURNING key::text AS "key!""#,
            old.to_string(),
            new.to_string()
        )
        .fetch_all(&mut *conn)
        .await?,
    );

    // Galleries: the new photo takes the old one's place (or the old one leaves when the
    // gallery already has the new one).
    let galleries: BTreeSet<Uuid> = sqlx::query_scalar!(
        r#"UPDATE gallery_items g SET media_id = $2 WHERE g.media_id = $1
             AND NOT EXISTS (SELECT 1 FROM gallery_items x WHERE x.gallery_id = g.gallery_id AND x.media_id = $2)
           RETURNING g.gallery_id"#,
        old,
        new
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .chain(
        sqlx::query_scalar!("DELETE FROM gallery_items WHERE media_id = $1 RETURNING gallery_id", old)
            .fetch_all(&mut *conn)
            .await?,
    )
    .collect();
    let gallery_ids: Vec<Uuid> = galleries.iter().copied().collect();
    t.products.extend(
        sqlx::query_scalar!(
            "SELECT id FROM products WHERE gallery_id = ANY($1)",
            &gallery_ids
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    t.content
        .extend(gallery_ids.iter().map(|id| ("gallery", *id)));

    // Page builder: image URLs written in HTML first (they contain the id), then every id in
    // the sections' JSON, the references, and the live revisions.
    let old_text = old.to_string();
    let url_pattern = format!(r#"https?://[^"'\s<>)\\]*{old_text}[^"'\s<>)\\]*"#);
    let html_blocks: Vec<Uuid> = sqlx::query_scalar!(
        r#"SELECT entity_id::uuid AS "id!" FROM media_references
           WHERE media_id = $1 AND entity_type = 'page_section'"#,
        old
    )
    .fetch_all(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE content_block_translations SET content = regexp_replace(content::text, $2, $3, 'g')::jsonb
         WHERE content_block_id = ANY($1)",
        &html_blocks,
        url_pattern,
        new_url
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "UPDATE media_references r SET media_id = $2 WHERE r.media_id = $1
           AND NOT EXISTS (SELECT 1 FROM media_references x WHERE x.media_id = $2 AND x.entity_type = r.entity_type
                           AND x.entity_id = r.entity_id AND x.field = r.field
                           AND COALESCE(x.locale, '') = COALESCE(r.locale, ''))",
        old,
        new
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!("DELETE FROM media_references WHERE media_id = $1", old)
        .execute(&mut *conn)
        .await?;

    let blocks: Vec<Uuid> = sqlx::query_scalar!(
        r#"SELECT DISTINCT block_id AS "id!" FROM content_block_refs
           WHERE ref_type = 'media' AND ref_id = $1"#,
        old
    )
    .fetch_all(&mut *conn)
    .await?;
    if !blocks.is_empty() {
        sqlx::query!(
            "UPDATE content_blocks SET settings = replace(settings::text, $2, $3)::jsonb,
                                       appearance = replace(appearance::text, $2, $3)::jsonb
             WHERE id = ANY($1)",
            &blocks,
            old_text,
            new.to_string()
        )
        .execute(&mut *conn)
        .await?;
        sqlx::query!(
            "UPDATE content_block_translations SET content = replace(content::text, $2, $3)::jsonb
             WHERE content_block_id = ANY($1)",
            &blocks,
            old_text,
            new.to_string()
        )
        .execute(&mut *conn)
        .await?;
        sqlx::query!(
            "UPDATE content_block_items SET settings = replace(settings::text, $2, $3)::jsonb WHERE block_id = ANY($1)",
            &blocks,
            old_text,
            new.to_string()
        )
        .execute(&mut *conn)
        .await?;
        sqlx::query!(
            "UPDATE content_block_item_translations t SET content = replace(t.content::text, $2, $3)::jsonb
             FROM content_block_items i WHERE i.id = t.item_id AND i.block_id = ANY($1)",
            &blocks,
            old_text,
            new.to_string()
        )
        .execute(&mut *conn)
        .await?;
        sqlx::query!(
            "UPDATE content_block_refs r SET ref_id = $2 WHERE r.ref_type = 'media' AND r.ref_id = $1
               AND NOT EXISTS (SELECT 1 FROM content_block_refs x WHERE x.block_id = r.block_id
                               AND x.item_id IS NOT DISTINCT FROM r.item_id AND x.ref_type = 'media' AND x.ref_id = $2)",
            old,
            new
        )
        .execute(&mut *conn)
        .await?;
        sqlx::query!(
            "DELETE FROM content_block_refs WHERE ref_type = 'media' AND ref_id = $1",
            old
        )
        .execute(&mut *conn)
        .await?;
        t.pages.extend(
            sqlx::query_scalar!(
                r#"SELECT DISTINCT page_id AS "id!" FROM content_blocks WHERE id = ANY($1) AND page_id IS NOT NULL"#,
                &blocks
            )
            .fetch_all(&mut *conn)
            .await?,
        );
        t.products.extend(
            sqlx::query_scalar!(
                r#"SELECT DISTINCT product_id AS "id!" FROM content_blocks WHERE id = ANY($1) AND product_id IS NOT NULL"#,
                &blocks
            )
            .fetch_all(&mut *conn)
            .await?,
        );
    }
    // What visitors see now (published, or scheduled to be); superseded revisions stay intact.
    t.pages.extend(
        sqlx::query_scalar!(
            "UPDATE page_revisions SET snapshot = replace(snapshot::text, $1, $2)::jsonb
             WHERE status IN ('published', 'scheduled') AND strpos(snapshot::text, $1) > 0
             RETURNING page_id",
            old_text,
            new.to_string()
        )
        .fetch_all(&mut *conn)
        .await?,
    );
    Ok(t)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn the_asset_prefix_covers_every_version() {
        let at = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
        assert_eq!(
            asset_prefix(Uuid::nil(), at),
            "media/2026/12/00000000-0000-0000-0000-000000000000/"
        );
    }
}
