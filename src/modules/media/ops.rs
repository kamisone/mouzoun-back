//! Maintenance commands (`mouzoun-cli media ...`, back/docs/media/README.md).

use bytes::Bytes;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    jobs::{self, JobKind},
    policy,
    variants::SPEC_VERSION,
};
use crate::infra::storage::{Buckets, ObjectAcl, PutOptions};

/// Queues a regeneration of the variants of every ready file whose variants are older than
/// `below_spec` (default: the current specification), or of one file. The media worker does the
/// work, in its own time. Returns how many files were (or, with `dry_run`, would be) queued.
pub async fn regenerate(
    pool: &PgPool,
    below_spec: Option<i32>,
    id: Option<Uuid>,
    dry_run: bool,
) -> anyhow::Result<usize> {
    let below = below_spec.unwrap_or(SPEC_VERSION);
    let rows = sqlx::query!(
        "SELECT id, version FROM media_assets
         WHERE deleted_at IS NULL AND status = 'ready' AND storage_provider = 'gcs'
           AND ($1::uuid IS NULL OR id = $1)
           AND ($1::uuid IS NOT NULL OR variants_spec < $2)
         ORDER BY created_at",
        id,
        below
    )
    .fetch_all(pool)
    .await?;
    if dry_run {
        return Ok(rows.len());
    }
    for batch in rows.chunks(200) {
        let mut tx = pool.begin().await?;
        for r in batch {
            jobs::enqueue(&mut tx, r.id, JobKind::Regenerate, r.version).await?;
        }
        tx.commit().await?;
    }
    Ok(rows.len())
}

/// Moves the private files written before the private bucket existed (private media assets and
/// invoice PDFs) from the public bucket to the private one. Safe to run again: each file is
/// copied, its row updated, then the public copy deleted.
pub async fn move_private(
    pool: &PgPool,
    buckets: &Buckets,
    dry_run: bool,
) -> anyhow::Result<usize> {
    anyhow::ensure!(
        buckets.separate_private(),
        "GCS_PRIVATE_BUCKET_NAME is not set: there is no private bucket to move files to"
    );
    let public = &buckets.public;
    let private = &buckets.private;
    let mut moved = 0;
    let assets = sqlx::query!(
        "SELECT id, object_key, mime_type, variants FROM media_assets
         WHERE visibility = 'private' AND bucket = $1 AND storage_provider = 'gcs'",
        public.bucket_name()
    )
    .fetch_all(pool)
    .await?;
    for a in assets {
        let mut keys = vec![(a.object_key.clone(), a.mime_type.clone())];
        keys.extend(
            super::variants::Variants::from_json(&a.variants)
                .keys()
                .into_iter()
                .map(|k| (k.to_string(), content_type_of(k).to_string())),
        );
        if dry_run {
            moved += 1;
            continue;
        }
        for (key, content_type) in &keys {
            if let Some(bytes) = public.get(key).await? {
                private
                    .put(
                        key,
                        bytes,
                        &PutOptions::new(
                            content_type,
                            ObjectAcl::Private,
                            policy::PRIVATE_CACHE_CONTROL,
                        ),
                    )
                    .await?;
            }
        }
        sqlx::query!(
            "UPDATE media_assets SET bucket = $2 WHERE id = $1",
            a.id,
            private.bucket_name()
        )
        .execute(pool)
        .await?;
        for (key, _) in &keys {
            public.delete(key).await?;
        }
        moved += 1;
    }
    let invoices = sqlx::query_scalar!(
        r#"SELECT pdf_object_key AS "key!" FROM invoices WHERE pdf_object_key IS NOT NULL"#
    )
    .fetch_all(pool)
    .await?;
    for key in invoices {
        if private.head(&key).await?.is_some() {
            continue;
        }
        let Some(bytes) = public.get(&key).await? else {
            continue;
        };
        moved += 1;
        if dry_run {
            continue;
        }
        private
            .put(
                &key,
                Bytes::from(bytes.to_vec()),
                &PutOptions::new(
                    "application/pdf",
                    ObjectAcl::Private,
                    "private, max-age=0, no-store",
                ),
            )
            .await?;
        public.delete(&key).await?;
    }
    Ok(moved)
}

fn content_type_of(key: &str) -> &'static str {
    match key.rsplit('.').next().unwrap_or_default() {
        "avif" => "image/avif",
        "webp" => "image/webp",
        "png" => "image/png",
        _ => "image/jpeg",
    }
}

/// What [`set_visibility`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityChange {
    /// The file already had this visibility.
    Unchanged,
    Changed,
    /// Not ready yet (or gone): try again later.
    NotReady,
}

/// Makes a ready file public or private: copies the original and its variants to the other
/// bucket (or rewrites them in place with the other ACL when one bucket holds both), updates the
/// row, then deletes the old copies. Safe to run again after a failure.
///
/// Used for guest photos: private until a moderator approves them, private again as soon as the
/// photo or its review is no longer approved.
pub async fn set_visibility(
    pool: &PgPool,
    buckets: &Buckets,
    id: Uuid,
    public: bool,
) -> anyhow::Result<VisibilityChange> {
    let Some(a) = sqlx::query!(
        "SELECT object_key, mime_type, variants, visibility, status FROM media_assets WHERE id = $1",
        id
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(VisibilityChange::NotReady);
    };
    let wanted = if public { "public" } else { "private" };
    if a.visibility == wanted {
        return Ok(VisibilityChange::Unchanged);
    }
    if a.status != "ready" {
        if public {
            return Ok(VisibilityChange::NotReady);
        }
        // Not processed yet: the worker will write it with the row's visibility.
        sqlx::query!(
            "UPDATE media_assets SET visibility = 'private', bucket = $2 WHERE id = $1",
            id,
            buckets.private.bucket_name()
        )
        .execute(pool)
        .await?;
        return Ok(VisibilityChange::Changed);
    }
    let object_key = a.object_key;
    let (from, to) = if public {
        (&buckets.private, &buckets.public)
    } else {
        (&buckets.public, &buckets.private)
    };
    let (acl, cache_control) = if public {
        (ObjectAcl::PublicRead, policy::PUBLIC_CACHE_CONTROL)
    } else {
        (ObjectAcl::Private, policy::PRIVATE_CACHE_CONTROL)
    };
    let mut keys = vec![(object_key, a.mime_type.clone())];
    keys.extend(
        super::variants::Variants::from_json(&a.variants)
            .keys()
            .into_iter()
            .map(|k| (k.to_string(), content_type_of(k).to_string())),
    );
    for (key, content_type) in &keys {
        if let Some(bytes) = from.get(key).await? {
            to.put(
                key,
                bytes,
                &PutOptions::new(content_type, acl, cache_control),
            )
            .await?;
        }
    }
    sqlx::query!(
        "UPDATE media_assets SET visibility = $2, bucket = $3 WHERE id = $1",
        id,
        wanted,
        to.bucket_name()
    )
    .execute(pool)
    .await?;
    if buckets.separate_private() {
        for (key, _) in &keys {
            from.delete(key).await?;
        }
    }
    Ok(VisibilityChange::Changed)
}
