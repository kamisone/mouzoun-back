use axum::{
    Json,
    extract::{Multipart, Path, Query, State, multipart::MultipartError},
    http::StatusCode,
};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    lifecycle,
    model::{MediaDto, MediaFilter, MediaVisibility, NewUpload},
    usages,
};
use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    state::AppState,
    web::pagination::{PageParams, Paginated},
};

/// Uploads per staff member and hour.
const UPLOADS_PER_HOUR: u64 = 200;

/// GET /v1/admin/media?kind=&page=&per_page= (`media.read`)
pub async fn list(
    State(state): State<AppState>,
    staff: Staff,
    Query(params): Query<PageParams>,
    Query(filter): Query<MediaFilter>,
) -> AppResult<Json<Paginated<MediaDto>>> {
    staff.require("media.read")?;
    Ok(Json(state.media.list(params, filter).await?))
}

/// POST /v1/admin/media (`media.write`), multipart: `file`, optional `folder_id`,
/// `visibility` = public | private, `allow_duplicate` = true ("Téléverser quand même").
///
/// The API receives the bytes and writes them itself, like a server-side SDK upload: the
/// browser only talks to the API, so the bucket needs no CORS rule. Answers `202`: the media
/// worker processes the file; poll `GET /v1/admin/media/status?ids=` until `ready` or `failed`.
pub async fn upload(
    State(state): State<AppState>,
    staff: Staff,
    mut multipart: Multipart,
) -> AppResult<(StatusCode, Json<MediaDto>)> {
    staff.require("media.write")?;
    crate::web::limits::rate_limit(
        &state.cache,
        "media_upload",
        &staff.id.to_string(),
        UPLOADS_PER_HOUR,
        std::time::Duration::from_secs(3600),
    )
    .await?;
    let mut file = None;
    let mut visibility = MediaVisibility::default();
    let mut folder_id = None;
    let mut allow_duplicate = false;
    while let Some(field) = multipart.next_field().await.map_err(bad_multipart)? {
        match field.name() {
            Some("file") => {
                let filename = field.file_name().unwrap_or_default().to_string();
                let content_type = field.content_type().unwrap_or_default().to_string();
                let bytes = field.bytes().await.map_err(bad_multipart)?;
                file = Some((filename, content_type, bytes));
            }
            Some("visibility") => {
                visibility = match field.text().await.map_err(bad_multipart)?.as_str() {
                    "public" => MediaVisibility::Public,
                    "private" => MediaVisibility::Private,
                    _ => {
                        return Err(AppError::BadRequest(
                            "visibility must be public or private".into(),
                        ));
                    }
                }
            }
            Some("folder_id") => {
                let text = field.text().await.map_err(bad_multipart)?;
                if !text.trim().is_empty() {
                    folder_id =
                        Some(text.trim().parse().map_err(|_| {
                            AppError::BadRequest("folder_id must be a UUID".into())
                        })?);
                }
            }
            Some("allow_duplicate") => {
                allow_duplicate = field.text().await.map_err(bad_multipart)? == "true";
            }
            _ => {}
        }
    }
    let (filename, content_type, bytes) =
        file.ok_or_else(|| AppError::BadRequest("missing file field".into()))?;
    let dto = state
        .media
        .upload(
            NewUpload {
                filename,
                content_type,
                bytes,
                visibility,
                folder_id,
                allow_duplicate,
            },
            &staff,
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(dto)))
}

/// Malformed body, or a file over the route's body limit (413).
fn bad_multipart(e: MultipartError) -> AppError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        AppError::domain(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file_too_large",
            "Fichier trop lourd.",
        )
    } else {
        AppError::BadRequest(e.body_text())
    }
}

#[derive(Debug, Deserialize)]
pub struct StatusQuery {
    /// Comma-separated ids (at most 100).
    ids: String,
}

/// GET /v1/admin/media/status?ids=a,b,c (`media.read`): the upload queue's polling.
pub async fn statuses(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<StatusQuery>,
) -> AppResult<Json<Vec<MediaDto>>> {
    staff.require("media.read")?;
    let ids: Vec<Uuid> = q
        .ids
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .take(100)
        .map(|s| s.trim().parse())
        .collect::<Result<_, _>>()
        .map_err(|_| AppError::BadRequest("ids must be UUIDs".into()))?;
    Ok(Json(state.media.statuses(&ids).await?))
}

/// GET /v1/admin/media/{id} (`media.read`)
pub async fn get(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MediaDto>> {
    staff.require("media.read")?;
    Ok(Json(state.media.get(id).await?))
}

/// POST /v1/admin/media/{id}/retry (`media.write`): processes a failed upload again.
pub async fn retry(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<(StatusCode, Json<MediaDto>)> {
    staff.require("media.write")?;
    Ok((
        StatusCode::ACCEPTED,
        Json(state.media.retry(id, &staff).await?),
    ))
}

/// DELETE /v1/admin/media/{id} (`media.delete`): to the trash. 409 `media_in_use` with the
/// uses while the file is used.
pub async fn delete(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    staff.require("media.delete")?;
    lifecycle::trash(&state.db, id, &staff.actor()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct Ids {
    ids: Vec<Uuid>,
}

/// POST /v1/admin/media/bulk/trash (`media.delete`): unused files go to the trash, used ones are
/// listed in `skipped`.
pub async fn bulk_trash(
    State(state): State<AppState>,
    staff: Staff,
    Json(body): Json<Ids>,
) -> AppResult<Json<lifecycle::BulkTrash>> {
    staff.require("media.delete")?;
    if body.ids.len() > 200 {
        return Err(AppError::BadRequest("at most 200 files at once".into()));
    }
    Ok(Json(
        lifecycle::trash_many(&state.db, &body.ids, &staff.actor()).await?,
    ))
}

/// POST /v1/admin/media/{id}/restore (`media.delete`)
pub async fn restore(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<MediaDto>> {
    staff.require("media.delete")?;
    lifecycle::restore(&state.db, id, &staff.actor()).await?;
    Ok(Json(state.media.get(id).await?))
}

/// DELETE /v1/admin/media/{id}/purge (`media.delete`): "Supprimer définitivement" from the
/// trash (uses checked again).
pub async fn purge(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    staff.require("media.delete")?;
    if !lifecycle::purge(&state.db, state.media.buckets(), id, &staff.actor()).await? {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// GET /v1/admin/media/{id}/usages (`media.read`): "Où est utilisé ce fichier ?"
pub async fn usages(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<usages::Usage>>> {
    staff.require("media.read")?;
    let mut conn = state.db.acquire().await?;
    Ok(Json(usages::list(&mut conn, id).await?))
}

#[derive(Debug, Deserialize)]
pub struct ReplaceBody {
    replacement_id: Uuid,
}

/// POST /v1/admin/media/{id}/replace-everywhere (`media.delete`): "Remplacer partout par…".
pub async fn replace_everywhere(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(body): Json<ReplaceBody>,
) -> AppResult<Json<lifecycle::ReplaceReport>> {
    staff.require("media.delete")?;
    Ok(Json(
        lifecycle::replace_everywhere(
            &state.db,
            state.media.buckets(),
            id,
            body.replacement_id,
            &staff.actor(),
        )
        .await?,
    ))
}

/// POST /v1/admin/media/{id}/file (`media.write`), multipart `file`: "Remplacer le fichier".
pub async fn replace_file(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    mut multipart: Multipart,
) -> AppResult<(StatusCode, Json<MediaDto>)> {
    staff.require("media.write")?;
    let mut file = None;
    while let Some(field) = multipart.next_field().await.map_err(bad_multipart)? {
        if field.name() == Some("file") {
            let filename = field.file_name().unwrap_or_default().to_string();
            let content_type = field.content_type().unwrap_or_default().to_string();
            let bytes = field.bytes().await.map_err(bad_multipart)?;
            file = Some((filename, content_type, bytes));
        }
    }
    let (filename, content_type, bytes) =
        file.ok_or_else(|| AppError::BadRequest("missing file field".into()))?;
    let dto = state
        .media
        .replace_file(
            id,
            NewUpload {
                filename,
                content_type,
                bytes,
                visibility: MediaVisibility::Public,
                folder_id: None,
                allow_duplicate: true,
            },
            &staff,
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(dto)))
}
