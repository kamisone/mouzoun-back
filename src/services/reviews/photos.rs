//! Guest photos of the review form, through the media library pipeline.
//!
//! The browser sends each photo to `POST /public/reviews/{token}/uploads` (multipart, like every
//! upload of this API: there are no signed upload URLs). The media service checks the real type
//! from the bytes (images only), the size, stores it **private** with origin `review` in
//! "Avis clients / En attente", and the media worker re-encodes it, removes all metadata (EXIF GPS
//! included) and refuses decompression bombs (`media.max_image_megapixels`). Until a moderator
//! approves it the photo is private (signed URLs only). A photo never attached to a submitted
//! review is trashed by [`cleanup`] after 24 hours; the media cleanup then deletes its files.

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::form::{self, FormState, Located, PHOTO_MAX_BYTES};
use super::settings::ReviewSettings;
use crate::{
    error::{AppError, AppResult},
    modules::media::{MediaService, model::NewUpload},
};
use axum::http::StatusCode;

/// Unattached uploads older than this are removed.
pub const UNATTACHED_TTL_HOURS: i64 = 24;

/// The "Avis clients / En attente" folder (0048).
async fn pending_folder(pool: &PgPool) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar!(
        "SELECT f.id FROM media_folders f JOIN media_folders p ON p.id = f.parent_id
         WHERE p.parent_id IS NULL AND p.name = 'Avis clients' AND f.name = 'En attente'"
    )
    .fetch_optional(pool)
    .await
}

/// Can photos still be added to this request (open form, or submitted reviews being edited)?
pub async fn check_open(pool: &PgPool, r: &Located, now: DateTime<Utc>) -> AppResult<()> {
    let ok = match r.state(now) {
        FormState::Open => true,
        FormState::Completed => {
            let mut conn = pool.acquire().await?;
            sqlx::query_scalar!(
                r#"SELECT (status = 'pending' OR (status IN ('approved', 'rejected') AND edit_until > $2)) AS "ok!"
                   FROM reviews WHERE request_id = $1 AND subject_type = 'camp'"#,
                r.id,
                now
            )
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or(false)
        }
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(AppError::domain(
            StatusCode::CONFLICT,
            "review_photos_closed",
            "photos can no longer be added with this link",
        ))
    }
}

/// Stores one guest photo for a request (`processing` until the media worker is done).
pub async fn upload(
    pool: &PgPool,
    media: &MediaService,
    r: &Located,
    file: NewUpload,
    now: DateTime<Utc>,
) -> AppResult<Uuid> {
    let settings = ReviewSettings::load(pool).await?;
    if !settings.photos_enabled {
        return Err(AppError::domain(
            StatusCode::FORBIDDEN,
            "review_photos_disabled",
            "photos are not accepted",
        ));
    }
    check_open(pool, r, now).await?;
    let held: i64 = sqlx::query_scalar!(
        r#"SELECT (SELECT count(*) FROM review_uploads u JOIN media_assets a ON a.id = u.media_id
                   WHERE u.request_id = $1 AND a.deleted_at IS NULL AND a.status <> 'failed')
                + (SELECT count(*) FROM review_media m JOIN reviews r ON r.id = m.review_id
                   WHERE r.request_id = $1 AND m.status <> 'rejected') AS "n!""#,
        r.id
    )
    .fetch_one(pool)
    .await?;
    if held >= settings.photos_max {
        return Err(AppError::domain(
            StatusCode::UNPROCESSABLE_ENTITY,
            "too_many_photos",
            "the maximum number of photos is reached",
        )
        .with_details(serde_json::json!({ "max": settings.photos_max })));
    }
    let folder = pending_folder(pool).await?;
    let id = media
        .upload_guest_photo(file, PHOTO_MAX_BYTES, folder)
        .await?;
    sqlx::query!(
        "INSERT INTO review_uploads (media_id, request_id) VALUES ($1, $2)",
        id,
        r.id
    )
    .execute(pool)
    .await?;
    Ok(id)
}

/// `DELETE .../uploads/{id}`: a photo the guest takes back before submitting.
pub async fn remove(pool: &PgPool, r: &Located, media_id: Uuid) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let deleted = sqlx::query_scalar!(
        "DELETE FROM review_uploads WHERE request_id = $1 AND media_id = $2 RETURNING media_id",
        r.id,
        media_id
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = deleted else {
        return Err(AppError::NotFound);
    };
    form::trash_media(&mut tx, &[id]).await?;
    tx.commit().await?;
    Ok(())
}

/// Daily: trashes photos uploaded from a form but never submitted (24 h).
pub async fn cleanup(pool: &PgPool, now: DateTime<Utc>) -> sqlx::Result<usize> {
    let mut tx = pool.begin().await?;
    let ids = sqlx::query_scalar!(
        "DELETE FROM review_uploads WHERE created_at < $1 RETURNING media_id",
        now - Duration::hours(UNATTACHED_TTL_HOURS)
    )
    .fetch_all(&mut *tx)
    .await?;
    form::trash_media(&mut tx, &ids).await?;
    tx.commit().await?;
    Ok(ids.len())
}
