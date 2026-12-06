use axum::http::StatusCode;
use chrono::Utc;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    jobs::{self, JobKind},
    model::{MediaDto, MediaFilter, MediaStatus, MediaVisibility, NewUpload},
    policy::{self, Class},
    variants::Variants,
};
use crate::{
    auth::Staff,
    config::MediaConfig,
    db::media::{MediaAssetRecord, MediaKind},
    error::{AppError, AppResult},
    infra::storage::{Buckets, ObjectAcl, PutOptions, SharedStorage},
    services::{audit, settings},
    web::pagination::{PageParams, Paginated},
};

/// A checked file, ready to be stored ([`MediaService::store`]).
struct Stored {
    filename: String,
    kind: &'static policy::FileKind,
    size: i64,
    checksum: String,
    bytes: bytes::Bytes,
    folder_id: Option<Uuid>,
    uploaded_by: Option<Uuid>,
    private: bool,
    origin: &'static str,
    actor: crate::services::audit::Actor,
}

#[derive(Clone)]
pub struct MediaService {
    db: PgPool,
    buckets: Buckets,
    config: MediaConfig,
}

const MB: i64 = 1024 * 1024;

impl MediaService {
    /// The two buckets (invoices are written by the shop to the private one).
    pub fn buckets(&self) -> &Buckets {
        &self.buckets
    }

    /// The public bucket.
    pub fn storage(&self) -> SharedStorage {
        self.buckets.public.clone()
    }

    pub fn new(db: PgPool, buckets: Buckets, config: MediaConfig) -> Self {
        Self {
            db,
            buckets,
            config,
        }
    }

    /// Reaches the buckets (readiness probe; network call to the storage provider).
    pub async fn check_storage(&self) -> bool {
        self.buckets.public.check().await.is_ok()
            && (!self.buckets.separate_private() || self.buckets.private.check().await.is_ok())
    }

    /// Largest upload of this class: the `media.max_*_mb` setting, capped by the route ceiling.
    async fn limit(&self, class: Class) -> AppResult<i64> {
        let (key, default, ceiling) = match class {
            Class::Image | Class::Svg => ("media.max_image_mb", 40, self.config.max_upload_bytes),
            Class::Video => ("media.max_video_mb", 200, self.config.max_video_bytes),
            Class::Document => ("media.max_document_mb", 25, self.config.max_upload_bytes),
        };
        Ok((settings::number(&self.db, key, default).await? * MB).min(ceiling))
    }

    /// Receives a file: checks its real type (from the bytes), its size and duplicates, stores it
    /// as a private temporary object and queues it for the media worker, which writes the cleaned
    /// original and its variants and marks it `ready`. Answers `202` with the asset (`processing`).
    pub async fn upload(&self, file: NewUpload, staff: &Staff) -> AppResult<MediaDto> {
        let filename = policy::sanitize_filename(&file.filename);
        let size = i64::try_from(file.bytes.len()).unwrap_or(i64::MAX);
        if size == 0 {
            return Err(AppError::domain(
                StatusCode::BAD_REQUEST,
                "empty_file",
                "Le fichier est vide.",
            ));
        }
        let head = &file.bytes[..file.bytes.len().min(4096)];
        let kind = policy::check(&file.content_type, &file.filename, head).map_err(|r| {
            AppError::domain(StatusCode::UNSUPPORTED_MEDIA_TYPE, r.code(), r.message())
                .with_details(json!({ "allowed": policy::allowed_content_types() }))
        })?;
        if kind.class == Class::Svg {
            let allowed = settings::boolean(&self.db, "media.allowed_svg", true).await?;
            if !allowed || !(staff.can("settings.write") || staff.can("media.delete")) {
                return Err(AppError::domain(
                    StatusCode::FORBIDDEN,
                    "svg_not_allowed",
                    "Les fichiers SVG ne peuvent être téléversés que par un administrateur.",
                ));
            }
        }
        let max = self.limit(kind.class).await?;
        if size > max {
            return Err(AppError::domain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                format!("Fichier trop lourd : {} Mo au maximum.", max / MB),
            )
            .with_details(json!({ "max_bytes": max, "video": kind.is_video() })));
        }
        let checksum = sha256_hex(&file.bytes);
        if !file.allow_duplicate {
            let existing = sqlx::query_scalar!(
                "SELECT id FROM media_assets
                 WHERE checksum_sha256 = $1 AND deleted_at IS NULL AND status <> 'failed'
                   AND origin = 'library'
                 ORDER BY created_at LIMIT 1",
                checksum
            )
            .fetch_optional(&self.db)
            .await?;
            if let Some(id) = existing {
                let dto = self.get(id).await?;
                return Err(AppError::domain(
                    StatusCode::CONFLICT,
                    "duplicate",
                    "Ce fichier existe déjà dans la médiathèque.",
                )
                .with_details(json!({ "media": dto })));
            }
        }
        if let Some(folder) = file.folder_id {
            let exists = sqlx::query_scalar!(
                "SELECT 1 AS \"x!\" FROM media_folders WHERE id = $1",
                folder
            )
            .fetch_optional(&self.db)
            .await?;
            if exists.is_none() {
                return Err(AppError::domain(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "folder_not_found",
                    "Ce dossier n'existe plus.",
                ));
            }
        }

        let stored = self
            .store(Stored {
                filename,
                kind,
                size,
                checksum,
                bytes: file.bytes,
                folder_id: file.folder_id,
                uploaded_by: Some(staff.id),
                private: file.visibility == MediaVisibility::Private,
                origin: "library",
                actor: staff.actor(),
            })
            .await?;
        self.get(stored).await
    }

    /// A guest photo of the review form (`/public/reviews/{token}/uploads`): an image only (never
    /// SVG), at most `max_bytes`, stored **private** with origin `review` in "Avis clients / En
    /// attente", then processed like any upload (real type from the bytes, re-encoded variants, all
    /// metadata including EXIF GPS removed, megapixel limit). Returns the new asset id.
    pub async fn upload_guest_photo(
        &self,
        file: NewUpload,
        max_bytes: i64,
        folder_id: Option<Uuid>,
    ) -> AppResult<Uuid> {
        let filename = policy::sanitize_filename(&file.filename);
        let size = i64::try_from(file.bytes.len()).unwrap_or(i64::MAX);
        if size == 0 {
            return Err(AppError::domain(
                StatusCode::BAD_REQUEST,
                "empty_file",
                "the file is empty",
            ));
        }
        let head = &file.bytes[..file.bytes.len().min(4096)];
        let kind = policy::check(&file.content_type, &file.filename, head)
            .ok()
            .filter(|k| k.class == Class::Image)
            .ok_or_else(|| {
                AppError::domain(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "not_an_image",
                    "only photos are accepted (JPEG, PNG, WebP, HEIC)",
                )
            })?;
        let max = self.limit(Class::Image).await?.min(max_bytes);
        if size > max {
            return Err(AppError::domain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                "the photo is too large",
            )
            .with_details(json!({ "max_bytes": max })));
        }
        let checksum = sha256_hex(&file.bytes);
        self.store(Stored {
            filename,
            kind,
            size,
            checksum,
            bytes: file.bytes,
            folder_id,
            uploaded_by: None,
            private: true,
            origin: "review",
            actor: crate::services::audit::Actor::system(),
        })
        .await
    }

    /// Stores a checked file as a temporary object and queues its processing (shared by staff
    /// uploads and guest photos).
    async fn store(&self, file: Stored) -> AppResult<Uuid> {
        let Stored {
            filename,
            kind,
            size,
            checksum,
            bytes,
            folder_id,
            uploaded_by,
            private,
            origin,
            actor,
        } = file;
        let storage = self.buckets.for_private(private).clone();
        let id = Uuid::now_v7();
        let created_at = Utc::now();
        let tmp = policy::tmp_key(id, 1);
        sqlx::query!(
            "INSERT INTO media_assets (id, folder_id, bucket, object_key, original_filename, mime_type, kind,
                                       size_bytes, checksum_sha256, uploaded_by, visibility, status, created_at,
                                       updated_at, search_text, origin)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'uploading', $12, $12, media_search_text($5), $13)",
            id,
            folder_id,
            storage.bucket_name(),
            tmp,
            filename,
            kind.content_type,
            kind.media_kind(),
            size,
            checksum,
            uploaded_by,
            if private { "private" } else { "public" },
            created_at,
            origin,
        )
        .execute(&self.db)
        .await?;
        let stored = storage
            .put(
                &tmp,
                bytes,
                &PutOptions::new(
                    kind.content_type,
                    ObjectAcl::Private,
                    policy::PRIVATE_CACHE_CONTROL,
                ),
            )
            .await;
        if let Err(e) = stored {
            sqlx::query!("DELETE FROM media_assets WHERE id = $1", id)
                .execute(&self.db)
                .await?;
            return Err(e.into());
        }
        let mut tx = self.db.begin().await?;
        sqlx::query!(
            "UPDATE media_assets SET status = 'processing' WHERE id = $1",
            id
        )
        .execute(&mut *tx)
        .await?;
        jobs::enqueue(&mut tx, id, JobKind::Process, 1).await?;
        audit::record(
            &mut tx,
            &actor,
            "media.uploaded",
            "media_asset",
            &id.to_string(),
            json!({ "filename": filename, "mime_type": kind.content_type, "size_bytes": size, "origin": origin }),
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// `Réessayer` on a failed upload: the job runs again on the uploaded file (kept one day).
    pub async fn retry(&self, id: Uuid, staff: &Staff) -> AppResult<MediaDto> {
        let row = sqlx::query!(
            "SELECT status, version, bucket FROM media_assets WHERE id = $1 AND deleted_at IS NULL",
            id
        )
        .fetch_optional(&self.db)
        .await?
        .ok_or(AppError::NotFound)?;
        if row.status != "failed" {
            return Err(AppError::domain(
                StatusCode::CONFLICT,
                "not_failed",
                "Ce fichier n'est pas en échec.",
            ));
        }
        let storage = self.buckets.by_name(&row.bucket);
        if storage
            .head(&policy::tmp_key(id, row.version))
            .await?
            .is_none()
        {
            return Err(AppError::domain(
                StatusCode::CONFLICT,
                "upload_gone",
                "Le fichier téléversé n'est plus disponible : téléversez-le à nouveau.",
            ));
        }
        let mut tx = self.db.begin().await?;
        sqlx::query!(
            "UPDATE media_assets SET status = 'processing', processing_error = NULL WHERE id = $1",
            id
        )
        .execute(&mut *tx)
        .await?;
        jobs::enqueue(&mut tx, id, JobKind::Process, row.version).await?;
        audit::record(
            &mut tx,
            &staff.actor(),
            "media.retried",
            "media_asset",
            &id.to_string(),
            json!({ "version": row.version }),
        )
        .await?;
        tx.commit().await?;
        self.get(id).await
    }

    /// Statuses of several assets at once (the upload queue polls it).
    pub async fn statuses(&self, ids: &[Uuid]) -> AppResult<Vec<MediaDto>> {
        let rows = sqlx::query_as!(
            MediaAssetRecord,
            r#"SELECT id, folder_id, storage_provider, bucket, visibility, object_key, original_filename, mime_type,
                      kind AS "kind: MediaKind", size_bytes, width, height, duration_seconds, checksum_sha256,
                      blurhash, focal_x, focal_y, variants, uploaded_by, created_at, updated_at, deleted_at,
                      status, processing_error, version, pending_version, replaced_at
               FROM media_assets WHERE id = ANY($1)"#,
            ids
        )
        .fetch_all(&self.db)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for asset in rows {
            out.push(self.to_dto(asset).await?);
        }
        Ok(out)
    }

    pub async fn get(&self, id: Uuid) -> AppResult<MediaDto> {
        let asset = self.find(id).await?.ok_or(AppError::NotFound)?;
        self.to_dto(asset).await
    }

    /// The library: newest first, by kind, folder, search words, unused or used in an entity
    /// type, or the trash. Each item carries its number of uses.
    pub async fn list(
        &self,
        params: PageParams,
        filter: MediaFilter,
    ) -> AppResult<Paginated<MediaDto>> {
        let kind = filter.kind.map(MediaKind::as_str);
        let trash = filter.trash.unwrap_or(false);
        let unused = filter.unused.unwrap_or(false);
        let q = filter.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
        let (rows, total) = tokio::try_join!(
            sqlx::query_as!(
                MediaAssetRecord,
                r#"SELECT id, folder_id, storage_provider, bucket, visibility, object_key, original_filename, mime_type,
                          kind AS "kind: MediaKind", size_bytes, width, height, duration_seconds, checksum_sha256,
                          blurhash, focal_x, focal_y, variants, uploaded_by, created_at, updated_at, deleted_at,
                          status, processing_error, version, pending_version, replaced_at
                   FROM media_assets m
                   WHERE (deleted_at IS NOT NULL) = $4 AND origin = 'library'
                     AND ($1::text IS NULL OR kind = $1)
                     AND ($5::text IS NULL OR search_text LIKE '%' || media_search_text($5) || '%')
                     AND ($6::uuid IS NULL OR folder_id = $6)
                     AND (NOT $7 OR NOT EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id))
                     AND ($8::text IS NULL OR EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id AND u.entity_type = $8))
                   ORDER BY COALESCE(deleted_at, created_at) DESC, id DESC
                   LIMIT $2 OFFSET $3"#,
                kind,
                params.limit(),
                params.offset(),
                trash,
                q,
                filter.folder,
                unused,
                filter.used_in.as_deref(),
            )
            .fetch_all(&self.db),
            sqlx::query_scalar!(
                r#"SELECT count(*) AS "n!" FROM media_assets m
                   WHERE (deleted_at IS NOT NULL) = $2 AND origin = 'library'
                     AND ($1::text IS NULL OR kind = $1)
                     AND ($3::text IS NULL OR search_text LIKE '%' || media_search_text($3) || '%')
                     AND ($4::uuid IS NULL OR folder_id = $4)
                     AND (NOT $5 OR NOT EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id))
                     AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id AND u.entity_type = $6))"#,
                kind,
                trash,
                q,
                filter.folder,
                unused,
                filter.used_in.as_deref(),
            )
            .fetch_one(&self.db),
        )?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let counts = super::usages::counts(&mut *self.db.acquire().await?, &ids).await?;
        let mut data = Vec::with_capacity(rows.len());
        for asset in rows {
            let id = asset.id;
            let mut dto = self.to_dto(asset).await?;
            dto.usage_count = Some(counts.get(&id).copied().unwrap_or(0));
            data.push(dto);
        }
        Ok(Paginated::new(data, params, total))
    }

    /// "Remplacer le fichier": a new file for the same asset (same kind), processed as the next
    /// version while the current one stays online. Uses, texts, tags and folder are kept.
    pub async fn replace_file(
        &self,
        id: Uuid,
        file: NewUpload,
        staff: &Staff,
    ) -> AppResult<MediaDto> {
        let row = sqlx::query!(
            "SELECT kind, version, pending_version, status, bucket, deleted_at IS NOT NULL AS \"trashed!\"
             FROM media_assets WHERE id = $1",
            id
        )
        .fetch_optional(&self.db)
        .await?
        .ok_or(AppError::NotFound)?;
        if row.trashed || row.status != "ready" || row.pending_version.is_some() {
            return Err(AppError::domain(
                StatusCode::CONFLICT,
                "not_replaceable",
                "Ce fichier ne peut pas être remplacé maintenant (corbeille, traitement ou remplacement en cours).",
            ));
        }
        if file.bytes.is_empty() {
            return Err(AppError::domain(
                StatusCode::BAD_REQUEST,
                "empty_file",
                "Le fichier est vide.",
            ));
        }
        let head = &file.bytes[..file.bytes.len().min(4096)];
        let kind = policy::check(&file.content_type, &file.filename, head).map_err(|r| {
            AppError::domain(StatusCode::UNSUPPORTED_MEDIA_TYPE, r.code(), r.message())
        })?;
        if kind.media_kind() != row.kind {
            return Err(AppError::domain(
                StatusCode::UNPROCESSABLE_ENTITY,
                "kind_mismatch",
                "Le nouveau fichier doit être du même type (une photo remplace une photo, une vidéo une vidéo).",
            ));
        }
        if kind.class == Class::Svg && !(staff.can("settings.write") || staff.can("media.delete")) {
            return Err(AppError::domain(
                StatusCode::FORBIDDEN,
                "svg_not_allowed",
                "Les fichiers SVG ne peuvent être téléversés que par un administrateur.",
            ));
        }
        let max = self.limit(kind.class).await?;
        let size = file.bytes.len() as i64;
        if size > max {
            return Err(AppError::domain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                format!("Fichier trop lourd : {} Mo au maximum.", max / MB),
            )
            .with_details(json!({ "max_bytes": max, "video": kind.is_video() })));
        }
        let next = row.version + 1;
        let storage = self.buckets.by_name(&row.bucket).clone();
        storage
            .put(
                &policy::tmp_key(id, next),
                file.bytes.clone(),
                &PutOptions::new(
                    kind.content_type,
                    ObjectAcl::Private,
                    policy::PRIVATE_CACHE_CONTROL,
                ),
            )
            .await?;
        let checksum = sha256_hex(&file.bytes);
        let mut tx = self.db.begin().await?;
        sqlx::query!(
            "UPDATE media_assets SET pending_version = $2, replaced_by = $3, processing_error = NULL,
                                     pending_checksum = $4, pending_filename = $5
             WHERE id = $1",
            id,
            next,
            staff.id,
            checksum,
            policy::sanitize_filename(&file.filename)
        )
        .execute(&mut *tx)
        .await?;
        jobs::enqueue(&mut tx, id, JobKind::Process, next).await?;
        audit::record(
            &mut tx,
            &staff.actor(),
            "media.replace_requested",
            "media_asset",
            &id.to_string(),
            json!({ "version": next, "filename": file.filename, "mime_type": kind.content_type }),
        )
        .await?;
        tx.commit().await?;
        self.get(id).await
    }

    /// URL of a `public-read` object (never use it for private files).
    pub fn public_url(&self, object_key: &str) -> String {
        // Images shipped with the website (`storage_provider = 'site'`, demo content) are
        // root-relative paths served by the front, not bucket objects.
        if object_key.starts_with('/') {
            return object_key.to_string();
        }
        self.buckets.public.public_url(object_key)
    }

    async fn find(&self, id: Uuid) -> AppResult<Option<MediaAssetRecord>> {
        Ok(sqlx::query_as!(
            MediaAssetRecord,
            r#"SELECT id, folder_id, storage_provider, bucket, visibility, object_key, original_filename, mime_type,
                      kind AS "kind: MediaKind", size_bytes, width, height, duration_seconds, checksum_sha256,
                      blurhash, focal_x, focal_y, variants, uploaded_by, created_at, updated_at, deleted_at,
                      status, processing_error, version, pending_version, replaced_at
               FROM media_assets WHERE id = $1"#,
            id
        )
        .fetch_optional(&self.db)
        .await?)
    }

    /// Public files: their stable URL. Private files: a short-lived signed URL (downloaded
    /// as an attachment under the original name), created for each response. No URL until the
    /// worker has written the file (`processing`, `failed`).
    async fn to_dto(&self, asset: MediaAssetRecord) -> AppResult<MediaDto> {
        let status = MediaStatus::parse(&asset.status);
        let ready = status == MediaStatus::Ready;
        let private = asset.visibility == "private";
        let storage = self.buckets.by_name(&asset.bucket);
        let url_of = |key: &str| {
            if asset.storage_provider == "site" {
                key.to_string()
            } else {
                storage.public_url(key)
            }
        };
        let url = if !ready {
            String::new()
        } else if private {
            storage
                .signed_download_url(
                    &asset.object_key,
                    self.config.download_url_ttl,
                    Some(&asset.original_filename),
                )
                .await?
        } else {
            url_of(&asset.object_key)
        };
        let variants = Variants::from_json(&asset.variants);
        let thumb_url = match (&variants.square, ready && !private) {
            (Some(square), true) => Some(url_of(&square.key)),
            (None, true) if asset.kind == MediaKind::Image => Some(url.clone()),
            _ => None,
        };
        Ok(MediaDto {
            id: asset.id,
            kind: asset.kind,
            visibility: if private {
                MediaVisibility::Private
            } else {
                MediaVisibility::Public
            },
            status,
            processing_error: asset.processing_error,
            mime_type: asset.mime_type,
            size_bytes: asset.size_bytes,
            original_filename: asset.original_filename,
            url,
            thumb_url,
            width: asset.width,
            height: asset.height,
            created_at: asset.created_at,
            deleted_at: asset.deleted_at,
            version: asset.version,
            replacing: asset.pending_version.is_some(),
            replaced_at: asset.replaced_at,
            usage_count: None,
        })
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
