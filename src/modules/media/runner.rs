//! The media worker (`media_worker` binary, its own service and Debian image): takes jobs from
//! `media_jobs`, processes the files ([`super::process`]), writes the cleaned original and the
//! variants to the bucket, then marks the asset `ready` (or `failed` with a French message).
//! Running a job twice gives the same objects and the same row: keys depend only on the asset
//! id, its creation month and its version.

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use bytes::Bytes;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    jobs::{self, Job, JobKind},
    policy::{self, Class},
    process::{self, Input, Mode, ProcessError, raster::Slot, tools::Tools},
    variants::{SPEC_VERSION, VariantFile, Variants},
};
use crate::{
    infra::storage::{Buckets, ObjectAcl, PutOptions},
    services::{
        audit::{self, Actor},
        outbox::{self, Event},
        settings,
    },
};

#[derive(Clone)]
pub struct MediaWorker {
    pub pool: PgPool,
    pub buckets: Buckets,
    pub tools: Arc<Tools>,
    pub name: String,
}

/// Failures of our side (bucket, database): the job is queued again.
#[derive(Debug)]
struct Transient(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for Transient {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

struct Asset {
    id: Uuid,
    created_at: chrono::DateTime<chrono::Utc>,
    version: i32,
    visibility: String,
    bucket: String,
    object_key: String,
    mime_type: String,
    original_filename: String,
    storage_provider: String,
    status: String,
    kind: String,
    width: Option<i32>,
    height: Option<i32>,
    pending_version: Option<i32>,
    focal: (f64, f64),
    variants: serde_json::Value,
}

/// A week: CDN caches and pages left open still use the previous version's URLs.
const OLD_VERSION_GRACE_SECS: i32 = 7 * 24 * 3600;

impl MediaWorker {
    pub fn new(pool: PgPool, buckets: Buckets, tools: Tools) -> Self {
        let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "media-worker".into());
        Self {
            pool,
            buckets,
            tools: Arc::new(tools),
            name: format!("{host}:{}", std::process::id()),
        }
    }

    /// Processes jobs until `shutdown`, `concurrency` at a time. Wakes up on `NOTIFY media_jobs`
    /// (and every 5 s, so a missed notification only delays a job).
    pub fn spawn(
        self,
        concurrency: usize,
        shutdown: CancellationToken,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let wake = Arc::new(Notify::new());
        let mut tasks = vec![tokio::spawn(listen(
            self.pool.clone(),
            wake.clone(),
            shutdown.clone(),
        ))];
        for _ in 0..concurrency.max(1) {
            let worker = self.clone();
            let wake = wake.clone();
            let shutdown = shutdown.clone();
            tasks.push(tokio::spawn(async move {
                while !shutdown.is_cancelled() {
                    match worker.run_next().await {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(e) => {
                            tracing::error!(error = %e, "media worker: claiming a job failed")
                        }
                    }
                    tokio::select! {
                        () = shutdown.cancelled() => break,
                        () = wake.notified() => {}
                        () = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                }
            }));
        }
        let worker = self.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if let Err(e) = worker.housekeeping().await {
                    tracing::error!(error = %e, "media housekeeping failed");
                }
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(3600)) => {}
                }
            }
        }));
        tasks
    }

    /// Runs the next due job, if any. `Ok(true)` when one ran.
    pub async fn run_next(&self) -> anyhow::Result<bool> {
        let Some(job) = jobs::claim(&self.pool, &self.name).await? else {
            return Ok(false);
        };
        let started = std::time::Instant::now();
        match self.run(&job).await {
            Ok(()) => tracing::info!(
                job = job.id,
                media = %job.media_id,
                kind = job.kind.as_str(),
                ms = started.elapsed().as_millis() as u64,
                "media job done"
            ),
            Err(Transient(e)) => {
                tracing::warn!(job = job.id, media = %job.media_id, error = %e, "media job failed, will retry");
                if job.attempts >= jobs::MAX_ATTEMPTS {
                    let failure = ProcessError::Failed(e.to_string());
                    self.give_up(&job, &failure).await?;
                } else {
                    jobs::retry_later(
                        &self.pool,
                        job.id,
                        &e.to_string(),
                        jobs::backoff_secs(job.attempts),
                    )
                    .await?;
                }
            }
        }
        Ok(true)
    }

    async fn load(&self, id: Uuid) -> sqlx::Result<Option<Asset>> {
        let row = sqlx::query!(
            r#"SELECT id, created_at, version, visibility, bucket, object_key, mime_type, original_filename,
                      storage_provider, status, kind, width, height, pending_version,
                      focal_x::float8 AS "focal_x?", focal_y::float8 AS "focal_y?", variants
               FROM media_assets WHERE id = $1"#,
            id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Asset {
            id: r.id,
            created_at: r.created_at,
            version: r.version,
            visibility: r.visibility,
            bucket: r.bucket,
            object_key: r.object_key,
            mime_type: r.mime_type,
            original_filename: r.original_filename,
            storage_provider: r.storage_provider,
            status: r.status,
            kind: r.kind,
            width: r.width,
            height: r.height,
            pending_version: r.pending_version,
            focal: (r.focal_x.unwrap_or(0.5), r.focal_y.unwrap_or(0.5)),
            variants: r.variants,
        }))
    }

    async fn run(&self, job: &Job) -> Result<(), Transient> {
        let Some(asset) = self.load(job.media_id).await? else {
            return self.finish(job).await;
        };
        if job.kind == JobKind::PurgeVersion {
            return self.purge_old_versions(&asset, job).await;
        }
        // "Remplacer le fichier": the next version, processed while the current one is served.
        let replacing = job.kind == JobKind::Process && asset.pending_version == Some(job.version);
        // A newer file replaced this one, or a development placeholder outside the bucket.
        if (asset.version != job.version && !replacing) || asset.storage_provider != "gcs" {
            return self.finish(job).await;
        }
        let version = job.version;
        let storage = self.buckets.by_name(&asset.bucket).clone();
        let stored = Variants::from_json(&asset.variants);
        let declared = policy::kind_for(&asset.mime_type);
        // What to read, and as what.
        let (source_key, mode) = match job.kind {
            JobKind::Process => (policy::tmp_key(asset.id, version), Mode::Full),
            JobKind::Regenerate => (asset.object_key.clone(), Mode::Full),
            JobKind::Focal => match declared.map(|k| k.class) {
                Some(Class::Image | Class::Svg) => (asset.object_key.clone(), Mode::CropsOnly),
                _ => match &stored.poster {
                    Some(p) => (p.key.clone(), Mode::CropsOnly),
                    None => return self.finish(job).await,
                },
            },
            JobKind::PurgeVersion => unreachable!("handled above"),
        };
        let Some(bytes) = storage.get(&source_key).await? else {
            if job.kind == JobKind::Process && asset.status == "ready" && !replacing {
                // Already processed (a job run twice): nothing left to do.
                return self.finish(job).await;
            }
            let missing = ProcessError::Rejected(
                "Le fichier téléversé est introuvable. Téléversez-le à nouveau.".into(),
            );
            return self.give_up(job, &missing).await.map_err(Transient);
        };
        let Some(kind) = policy::sniff(&bytes) else {
            return self
                .give_up(
                    job,
                    &ProcessError::Rejected(policy::Refusal::Mismatch.message().into()),
                )
                .await
                .map_err(Transient);
        };
        // The bytes must still be what the API accepted (the poster of a video is a JPEG).
        let expected_class = declared.map(|k| k.class);
        let poster_source =
            mode == Mode::CropsOnly && !matches!(expected_class, Some(Class::Image | Class::Svg));
        let wrong = if replacing {
            // A replacement may change the format, not the kind (a photo stays a photo).
            kind.media_kind() != asset.kind
        } else {
            !poster_source
                && job.kind == JobKind::Process
                && declared.map(|d| d.content_type) != Some(kind.content_type)
        };
        if wrong {
            return self
                .give_up(
                    job,
                    &ProcessError::Rejected(policy::Refusal::Mismatch.message().into()),
                )
                .await
                .map_err(Transient);
        }
        let max_megapixels =
            settings::number(&self.pool, "media.max_image_megapixels", 50).await? as u64;
        let output = match process::run(
            Input {
                bytes: &bytes,
                kind,
                focal: asset.focal,
                max_megapixels,
                mode,
            },
            &self.tools,
        )
        .await
        {
            Ok(o) => o,
            Err(e) if e.is_permanent() || job.attempts >= jobs::MAX_ATTEMPTS => {
                tracing::info!(media = %asset.id, error = %e, "media file refused");
                return self.give_up(job, &e).await.map_err(Transient);
            }
            Err(e) => return Err(Transient(anyhow::anyhow!(e))),
        };

        // ---- Objects: same keys every run (idempotent) ----
        let private = asset.visibility == "private";
        let (acl, cache_control) = if private {
            (ObjectAcl::Private, policy::PRIVATE_CACHE_CONTROL)
        } else {
            (ObjectAcl::PublicRead, policy::PUBLIC_CACHE_CONTROL)
        };
        let mut master_key = None;
        let mut master_size = None;
        let mut master_mime = None;
        if job.kind == JobKind::Process
            && let Some(master) = &output.master
        {
            let key =
                policy::original_key(asset.id, asset.created_at, version, master.kind.extension);
            let mut options = PutOptions::new(master.kind.content_type, acl, cache_control);
            if matches!(master.kind.class, Class::Document | Class::Svg) {
                options.content_disposition = Some(inline_disposition(&asset.original_filename));
            }
            storage
                .put(&key, Bytes::from(master.bytes.clone()), &options)
                .await
                .context("writing the original")?;
            master_size = Some(master.bytes.len() as i64);
            master_mime = Some(master.kind.content_type.to_string());
            master_key = Some(key);
        }
        let mut files = Variants::default();
        for generated in &output.files {
            let (name, extension, content_type) = generated.slot.file();
            let key = policy::variant_key(asset.id, asset.created_at, version, &name, extension);
            storage
                .put(
                    &key,
                    Bytes::from(generated.bytes.clone()),
                    &PutOptions::new(content_type, acl, cache_control),
                )
                .await
                .context("writing a variant")?;
            let file = VariantFile {
                key,
                w: generated.width,
                h: generated.height,
                bytes: generated.bytes.len() as u64,
            };
            match generated.slot {
                Slot::Avif(_) => files.avif.push(file),
                Slot::Webp(_) => files.webp.push(file),
                Slot::Og => files.og = Some(file),
                Slot::Email => files.email = Some(file),
                Slot::Square => files.square = Some(file),
                Slot::Poster => files.poster = Some(file),
            }
        }
        if mode == Mode::CropsOnly {
            let mut merged = stored.clone();
            merged.og = files.og.or(merged.og);
            merged.square = files.square.or(merged.square);
            files = merged;
        }

        // ---- Row, audit, event, job: one transaction ----
        let mut tx = self.pool.begin().await?;
        let duration = output.duration.map(|d| d.round() as i32);
        // A new aspect ratio (more than 10 % off) moves the focal point back to the centre.
        let reset_focal = replacing
            && match (asset.width, asset.height, output.width, output.height) {
                (Some(ow), Some(oh), Some(nw), Some(nh)) if oh > 0 && nh > 0 => {
                    let (before, after) =
                        (f64::from(ow) / f64::from(oh), f64::from(nw) / f64::from(nh));
                    (after - before).abs() / before > 0.10
                }
                _ => false,
            };
        let updated = sqlx::query!(
            "UPDATE media_assets SET
                 status = 'ready', processing_error = NULL, processed_at = now(),
                 version = $2, pending_version = NULL,
                 replaced_at = CASE WHEN $18 THEN now() ELSE replaced_at END,
                 original_filename = CASE WHEN $18 THEN COALESCE(pending_filename, original_filename) ELSE original_filename END,
                 checksum_sha256 = CASE WHEN $18 THEN COALESCE(pending_checksum, checksum_sha256) ELSE checksum_sha256 END,
                 pending_filename = NULL, pending_checksum = NULL,
                 focal_x = CASE WHEN $19 THEN NULL ELSE focal_x END,
                 focal_y = CASE WHEN $19 THEN NULL ELSE focal_y END,
                 object_key = COALESCE($3, object_key), mime_type = COALESCE($4, mime_type),
                 size_bytes = COALESCE($5, size_bytes),
                 width = COALESCE($6, width), height = COALESCE($7, height),
                 duration_seconds = COALESCE($8, duration_seconds), page_count = COALESCE($9, page_count),
                 has_alpha = COALESCE($10, has_alpha), is_animated = COALESCE($11, is_animated),
                 dominant_color = COALESCE($12, dominant_color), blurhash = COALESCE($13, blurhash),
                 taken_at = COALESCE($14, taken_at), camera = COALESCE($15, camera),
                 variants = $16, variants_spec = $17
             WHERE id = $1 AND (version = $2 OR pending_version = $2)",
            asset.id,
            version,
            master_key,
            master_mime,
            master_size,
            output.width.map(|w| w as i32),
            output.height.map(|h| h as i32),
            duration,
            output.page_count.map(|p| p as i32),
            output.has_alpha,
            output.is_animated,
            output.dominant_color,
            output.blurhash,
            output.taken_at,
            output.camera,
            files.to_json(),
            if mode == Mode::Full {
                SPEC_VERSION
            } else {
                SPEC_VERSION.min(stored_spec(&asset.variants))
            },
            replacing,
            reset_focal,
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 1 {
            let action = match job.kind {
                JobKind::Process if replacing => "media.replaced",
                JobKind::Process => "media.processed",
                JobKind::Regenerate => "media.regenerated",
                JobKind::Focal => "media.focal_cropped",
                JobKind::PurgeVersion => "media.old_versions_purged",
            };
            audit::record(
                &mut tx,
                &Actor::system(),
                action,
                "media_asset",
                &asset.id.to_string(),
                json!({ "version": version, "files": output.files.len(), "job": job.id,
                        "focal_reset": reset_focal }),
            )
            .await?;
            if replacing {
                // The new name is searchable from now on.
                super::search::refresh(&mut tx, asset.id).await?;
                jobs::enqueue_at(
                    &mut tx,
                    asset.id,
                    JobKind::PurgeVersion,
                    version,
                    OLD_VERSION_GRACE_SECS,
                )
                .await?;
            }
            let event = if job.kind == JobKind::Process && !replacing {
                Event::MediaReady { media_id: asset.id }
            } else {
                Event::MediaUpdated { media_id: asset.id }
            };
            if matches!(event, Event::MediaUpdated { .. }) {
                // Published pages showing it (page cache handler).
                outbox::enqueue(
                    &mut tx,
                    &Event::ContentChanged {
                        ref_type: "media".into(),
                        ref_id: asset.id,
                    },
                )
                .await?;
            }
            outbox::enqueue(&mut tx, &event).await?;
        }
        jobs::done(&mut tx, job.id).await?;
        tx.commit().await?;

        // ---- Cleanup, after the commit (a failure here only leaves garbage) ----
        if job.kind == JobKind::Process {
            let tmp = policy::tmp_key(asset.id, version);
            if let Err(e) = storage.delete(&tmp).await {
                tracing::warn!(key = tmp, error = %e, "media: temporary upload not deleted");
            }
        }
        // A replaced version's files stay a week (purge_version job).
        if mode == Mode::Full && !replacing {
            let kept: Vec<&str> = files.keys();
            for old in stored.keys().into_iter().filter(|k| !kept.contains(k)) {
                if let Err(e) = storage.delete(old).await {
                    tracing::warn!(key = old, error = %e, "media: old variant not deleted");
                }
            }
        }
        Ok(())
    }

    async fn finish(&self, job: &Job) -> Result<(), Transient> {
        let mut conn = self.pool.acquire().await?;
        jobs::done(&mut conn, job.id).await?;
        Ok(())
    }

    /// The file is refused (or keeps failing): the asset shows the reason, the job stops.
    /// Regenerations leave a ready asset as it is.
    async fn give_up(&self, job: &Job, error: &ProcessError) -> anyhow::Result<()> {
        let message = error.admin_message();
        let mut tx = self.pool.begin().await?;
        // A failed replacement leaves the current file in place and says why.
        let replacement = if job.kind == JobKind::Process {
            sqlx::query!(
                "UPDATE media_assets SET pending_version = NULL, processing_error = $3,
                                         pending_filename = NULL, pending_checksum = NULL
                 WHERE id = $1 AND pending_version = $2",
                job.media_id,
                job.version,
                format!("Le remplacement a échoué : {message}")
            )
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1
        } else {
            false
        };
        if replacement {
            audit::record(
                &mut tx,
                &Actor::system(),
                "media.replace_failed",
                "media_asset",
                &job.media_id.to_string(),
                json!({ "version": job.version, "error": message }),
            )
            .await?;
        } else if job.kind == JobKind::Process {
            let changed = sqlx::query!(
                "UPDATE media_assets SET status = 'failed', processing_error = $3
                 WHERE id = $1 AND version = $2 AND status <> 'ready'",
                job.media_id,
                job.version,
                message
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed == 1 {
                audit::record(
                    &mut tx,
                    &Actor::system(),
                    "media.failed",
                    "media_asset",
                    &job.media_id.to_string(),
                    json!({ "version": job.version, "error": message, "detail": error.to_string() }),
                )
                .await?;
            }
        }
        jobs::failed(&mut tx, job.id, &error.to_string()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The objects of the versions before the current one (and the file of an asset uploaded
    /// before versioned keys), a week after a replacement.
    async fn purge_old_versions(&self, asset: &Asset, job: &Job) -> Result<(), Transient> {
        if asset.storage_provider == "gcs" {
            let storage = self.buckets.by_name(&asset.bucket);
            let current = format!(
                "{}/",
                policy::version_prefix(asset.id, asset.created_at, asset.version)
            );
            // `media/<yyyy>/<mm>/<id>`: versioned folders and the older `<id>.<ext>` file.
            let all = super::lifecycle::asset_prefix(asset.id, asset.created_at);
            let all = all.trim_end_matches('/');
            for key in storage.list(all).await? {
                if !key.starts_with(&current) && key != asset.object_key {
                    storage.delete(&key).await?;
                }
            }
        }
        self.finish(job).await
    }

    /// Hourly: uploads that never reached the worker (the API stopped between receiving the
    /// file and queuing it) are removed after 24 hours with their temporary object; files in
    /// the trash longer than `media.trash_retention_days` are purged.
    pub async fn housekeeping(&self) -> anyhow::Result<usize> {
        // The weekly licence email (queued once per ISO week, sent by the outbox worker).
        if let Err(e) = super::licences::schedule(&self.pool, chrono::Utc::now()).await {
            tracing::warn!(error = %e, "media: licence check failed");
        }
        let purged = super::lifecycle::purge_expired(&self.pool, &self.buckets).await?;
        if purged > 0 {
            tracing::info!(count = purged, "media: trash purged");
        }
        let stuck = sqlx::query!(
            "SELECT id, bucket, version FROM media_assets
             WHERE status = 'uploading' AND created_at < now() - interval '24 hours'"
        )
        .fetch_all(&self.pool)
        .await?;
        for row in &stuck {
            let storage = self.buckets.by_name(&row.bucket);
            storage
                .delete(&policy::tmp_key(row.id, row.version))
                .await?;
            sqlx::query!(
                "DELETE FROM media_assets WHERE id = $1 AND status = 'uploading'",
                row.id
            )
            .execute(&self.pool)
            .await?;
        }
        if !stuck.is_empty() {
            tracing::info!(count = stuck.len(), "media: abandoned uploads removed");
        }
        Ok(stuck.len())
    }
}

fn stored_spec(variants: &serde_json::Value) -> i32 {
    variants
        .get("spec")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0) as i32
}

/// `inline; filename="..."; filename*=UTF-8''...` (PDFs and SVGs open in the browser under
/// their original name).
pub fn inline_disposition(filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .filter(|c| *c != '"' && *c != '\\')
        .collect();
    let encoded: String = filename
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("inline; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

async fn listen(pool: PgPool, wake: Arc<Notify>, shutdown: CancellationToken) {
    while !shutdown.is_cancelled() {
        let mut listener = match sqlx::postgres::PgListener::connect_with(&pool).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "media worker: LISTEN unavailable, polling");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        if let Err(e) = listener.listen(jobs::CHANNEL).await {
            tracing::warn!(error = %e, "media worker: LISTEN failed");
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        }
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                n = listener.recv() => match n {
                    Ok(_) => wake.notify_waiters(),
                    Err(e) => {
                        tracing::warn!(error = %e, "media worker: LISTEN connection lost");
                        break;
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispositions_keep_the_name_safely() {
        assert_eq!(
            inline_disposition("menu été.pdf"),
            "inline; filename=\"menu _t_.pdf\"; filename*=UTF-8''menu%20%C3%A9t%C3%A9.pdf"
        );
        assert!(!inline_disposition("a\"b.pdf").contains("a\"b"));
    }
}
