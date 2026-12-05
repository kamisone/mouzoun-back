//! The Médiathèque's API: browsing (keyset pagination, every filter of the library and the
//! picker), the detail of a file and its editing (texts per language, folder, tags, licence,
//! focal point, with optimistic locking), bulk actions, folders, tags and downloads.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{
    jobs::{self, JobKind},
    resolve, search, usages,
    variants::Variants,
};
use crate::{
    auth::Staff,
    error::{AppError, AppResult},
    services::{
        audit,
        outbox::{self, Event},
    },
    state::AppState,
};

/// `Some(None)` for an explicit `null`, `None` when the field is absent.
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

/// Folders may be nested this deep at most.
pub const MAX_FOLDER_DEPTH: i32 = 4;
const PAGE: i64 = 60;

// ---- Browsing ----------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct Browse {
    pub q: Option<String>,
    /// `image`, `video`, `document`, or several separated by commas.
    pub kind: Option<String>,
    /// A folder id, or `none` ("Non classés").
    pub folder: Option<String>,
    pub tag: Option<Uuid>,
    #[serde(default)]
    pub trash: bool,
    #[serde(default)]
    pub unused: bool,
    pub used_in: Option<String>,
    /// `landscape`, `portrait`, `square`.
    pub orientation: Option<String>,
    /// A language code, or `any`.
    pub missing_alt: Option<String>,
    /// `expired` or `expiring` (within 30 days).
    pub licence: Option<String>,
    #[serde(default)]
    pub too_small: bool,
    #[serde(default)]
    pub heavy: bool,
    pub uploaded_by: Option<Uuid>,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// `recent` (default), `name`, `size`, `used`.
    pub sort: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
    /// App-generated files too (administrators).
    #[serde(default)]
    pub system: bool,
    /// Ids left out (the picker's `excludeIds`), comma-separated.
    pub exclude: Option<String>,
    /// Private files too (never in the picker).
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Cursor {
    k: String,
    id: Uuid,
}

#[derive(Debug, sqlx::FromRow)]
struct ItemRow {
    id: Uuid,
    kind: String,
    mime_type: String,
    status: String,
    processing_error: Option<String>,
    original_filename: String,
    storage_provider: String,
    bucket: String,
    visibility: String,
    object_key: String,
    variants: Value,
    width: Option<i32>,
    height: Option<i32>,
    size_bytes: i64,
    duration_seconds: Option<i32>,
    page_count: Option<i32>,
    folder_id: Option<Uuid>,
    is_decorative: bool,
    blurhash: Option<String>,
    dominant_color: Option<String>,
    focal_x: Option<f64>,
    focal_y: Option<f64>,
    license: String,
    license_expires_at: Option<NaiveDate>,
    created_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    uploaded_by_name: Option<String>,
    alt_locales: Vec<String>,
    usage_count: i64,
    sort_key: String,
}

/// One file in the grid, the list or the picker.
#[derive(Debug, Serialize)]
pub struct Item {
    pub id: Uuid,
    pub kind: String,
    pub mime_type: String,
    pub status: String,
    pub processing_error: Option<String>,
    pub original_filename: String,
    pub visibility: String,
    /// The file itself (public files; empty until ready).
    pub url: String,
    /// The `square` thumbnail.
    pub thumb_url: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub size_bytes: i64,
    pub duration_seconds: Option<i32>,
    pub page_count: Option<i32>,
    pub folder_id: Option<Uuid>,
    pub is_decorative: bool,
    pub blurhash: Option<String>,
    pub dominant_color: Option<String>,
    pub focal: [f64; 2],
    pub license: String,
    pub license_expires_at: Option<NaiveDate>,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub uploaded_by: Option<String>,
    /// Languages with an alt text.
    pub alt_locales: Vec<String>,
    pub usage_count: i64,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub data: Vec<Item>,
    pub next_cursor: Option<String>,
    pub total: i64,
}

fn push_filters(b: &mut QueryBuilder<'_, Postgres>, f: &Browse, active: &[String]) {
    b.push(" WHERE (m.deleted_at IS NOT NULL) = ")
        .push_bind(f.trash);
    if !f.system {
        b.push(" AND m.origin = 'library'");
    }
    if !f.private {
        b.push(" AND m.visibility = 'public'");
    }
    if let Some(kinds) = f.kind.as_deref().filter(|k| !k.is_empty()) {
        let kinds: Vec<String> = kinds.split(',').map(|k| k.trim().to_string()).collect();
        b.push(" AND m.kind = ANY(").push_bind(kinds).push(")");
    }
    if let Some(q) = f.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        b.push(" AND m.search_text LIKE '%' || media_search_text(")
            .push_bind(q.to_string())
            .push(") || '%'");
    }
    match f.folder.as_deref() {
        Some("none") => {
            b.push(" AND m.folder_id IS NULL");
        }
        Some(id) => {
            if let Ok(id) = id.parse::<Uuid>() {
                b.push(" AND m.folder_id = ").push_bind(id);
            }
        }
        None => {}
    }
    if let Some(tag) = f.tag {
        b.push(" AND EXISTS (SELECT 1 FROM media_tags t WHERE t.media_id = m.id AND t.tag_id = ")
            .push_bind(tag)
            .push(")");
    }
    if f.unused {
        b.push(" AND NOT EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id)");
    }
    if let Some(t) = f.used_in.as_deref().filter(|t| !t.is_empty()) {
        b.push(" AND EXISTS (SELECT 1 FROM media_usages u WHERE u.media_id = m.id AND u.entity_type = ")
            .push_bind(t.to_string())
            .push(")");
    }
    match f.orientation.as_deref() {
        Some("landscape") => {
            b.push(" AND m.width > m.height * 1.05");
        }
        Some("portrait") => {
            b.push(" AND m.height > m.width * 1.05");
        }
        Some("square") => {
            b.push(" AND m.width BETWEEN m.height * 0.95 AND m.height * 1.05");
        }
        _ => {}
    }
    if let Some(loc) = f.missing_alt.as_deref().filter(|l| !l.is_empty()) {
        let locales: Vec<String> = if loc == "any" {
            active.to_vec()
        } else {
            vec![loc.to_string()]
        };
        b.push(" AND m.kind = 'image' AND NOT m.is_decorative AND EXISTS (SELECT 1 FROM unnest(")
            .push_bind(locales)
            .push(
                "::text[]) l(code) WHERE NOT EXISTS (SELECT 1 FROM media_asset_translations t
                  WHERE t.media_asset_id = m.id AND t.locale = l.code AND btrim(coalesce(t.alt_text, '')) <> ''))",
            );
    }
    match f.licence.as_deref() {
        Some("expired") => {
            b.push(" AND m.license_expires_at < current_date");
        }
        Some("expiring") => {
            b.push(
                " AND m.license_expires_at BETWEEN current_date AND current_date + interval '30 days'",
            );
        }
        _ => {}
    }
    if f.too_small {
        b.push(
            " AND m.kind = 'image' AND greatest(m.width, m.height) < 1600 AND EXISTS (
                 SELECT 1 FROM media_usages u
                 LEFT JOIN content_blocks cb ON u.entity_type = 'page_section' AND cb.id::text = u.entity_id
                 WHERE u.media_id = m.id
                   AND (u.field IN ('cover', 'og_image') OR cb.block_type IN ('hero', 'hero_slider')))",
        );
    }
    if f.heavy {
        b.push(" AND m.size_bytes > 10 * 1024 * 1024");
    }
    if let Some(user) = f.uploaded_by {
        b.push(" AND m.uploaded_by = ").push_bind(user);
    }
    if let Some(from) = f.from {
        b.push(" AND m.created_at >= ")
            .push_bind(from)
            .push("::date");
    }
    if let Some(to) = f.to {
        b.push(" AND m.created_at < (")
            .push_bind(to)
            .push("::date + 1)");
    }
    let excluded: Vec<Uuid> = f
        .exclude
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    if !excluded.is_empty() {
        b.push(" AND NOT (m.id = ANY(")
            .push_bind(excluded)
            .push("))");
    }
}

/// `(sort key expression, descending)`. The key is compared as text in the cursor, cast back.
fn sort_of(f: &Browse) -> (&'static str, &'static str, bool) {
    match f.sort.as_deref() {
        Some("name") => ("lower(m.original_filename)", "text", false),
        Some("size") => ("m.size_bytes", "bigint", true),
        Some("used") => ("uc.n", "bigint", true),
        _ if f.trash => ("m.deleted_at", "timestamptz", true),
        _ => ("m.created_at", "timestamptz", true),
    }
}

pub async fn browse(state: &AppState, f: &Browse) -> AppResult<Page> {
    let mut conn = state.db.acquire().await?;
    let active = crate::modules::i18n::locales::Locales::load(&mut conn)
        .await?
        .active_codes();
    let limit = f.limit.unwrap_or(PAGE).clamp(1, 200);
    let (key, cast, desc) = sort_of(f);

    let mut count = QueryBuilder::<Postgres>::new("SELECT count(*) FROM media_assets m");
    push_filters(&mut count, f, &active);
    let total: i64 = count.build_query_scalar().fetch_one(&mut *conn).await?;

    let mut b = QueryBuilder::<Postgres>::new(
        r#"SELECT m.id, m.kind, m.mime_type, m.status, m.processing_error, m.original_filename,
                  m.storage_provider, m.bucket, m.visibility, m.object_key, m.variants, m.width, m.height,
                  m.size_bytes, m.duration_seconds, m.page_count, m.folder_id, m.is_decorative, m.blurhash,
                  m.dominant_color, m.focal_x::float8 AS focal_x, m.focal_y::float8 AS focal_y, m.license,
                  m.license_expires_at, m.created_at, m.deleted_at, u.full_name AS uploaded_by_name,
                  ARRAY(SELECT t.locale FROM media_asset_translations t
                        WHERE t.media_asset_id = m.id AND btrim(coalesce(t.alt_text, '')) <> '') AS alt_locales,
                  uc.n AS usage_count, "#,
    );
    b.push(key).push("::text AS sort_key");
    b.push(
        " FROM media_assets m LEFT JOIN users u ON u.id = m.uploaded_by
          CROSS JOIN LATERAL (SELECT count(DISTINCT (x.entity_type, x.entity_id, x.field)) AS n
                              FROM media_usages x WHERE x.media_id = m.id) uc",
    );
    push_filters(&mut b, f, &active);
    if let Some(c) = f
        .cursor
        .as_deref()
        .and_then(|c| URL_SAFE_NO_PAD.decode(c).ok())
        .and_then(|raw| serde_json::from_slice::<Cursor>(&raw).ok())
    {
        b.push(format!(
            " AND ({key}, m.id) {} (",
            if desc { "<" } else { ">" }
        ))
        .push_bind(c.k)
        .push(format!("::{cast}, "))
        .push_bind(c.id)
        .push(")");
    }
    let dir = if desc { "DESC" } else { "ASC" };
    b.push(format!(" ORDER BY {key} {dir}, m.id {dir} LIMIT "))
        .push_bind(limit + 1);
    let mut rows: Vec<ItemRow> = b.build_query_as().fetch_all(&mut *conn).await?;
    let next_cursor = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        rows.last().map(|r| {
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&Cursor {
                    k: r.sort_key.clone(),
                    id: r.id,
                })
                .unwrap_or_default(),
            )
        })
    } else {
        None
    };
    let data = rows.into_iter().map(|r| item(state, r)).collect();
    Ok(Page {
        data,
        next_cursor,
        total,
    })
}

fn item(state: &AppState, r: ItemRow) -> Item {
    let storage = state.media.buckets().by_name(&r.bucket);
    let url_of = |k: &str| {
        if r.storage_provider == "site" || k.starts_with('/') {
            k.to_string()
        } else {
            storage.public_url(k)
        }
    };
    let ready = r.status == "ready";
    let public = r.visibility == "public";
    let thumb = (ready && public).then(|| {
        if r.kind == "image" || Variants::from_json(&r.variants).square.is_some() {
            Some(url_of(&resolve::thumb_key(&r.object_key, &r.variants)))
        } else {
            None
        }
    });
    Item {
        url: if ready && public {
            url_of(&r.object_key)
        } else {
            String::new()
        },
        thumb_url: thumb.flatten(),
        id: r.id,
        kind: r.kind,
        mime_type: r.mime_type,
        status: r.status,
        processing_error: r.processing_error,
        original_filename: r.original_filename,
        visibility: r.visibility,
        width: r.width,
        height: r.height,
        size_bytes: r.size_bytes,
        duration_seconds: r.duration_seconds,
        page_count: r.page_count,
        folder_id: r.folder_id,
        is_decorative: r.is_decorative,
        blurhash: r.blurhash,
        dominant_color: r.dominant_color,
        focal: [r.focal_x.unwrap_or(0.5), r.focal_y.unwrap_or(0.5)],
        license: r.license,
        license_expires_at: r.license_expires_at,
        created_at: r.created_at,
        deleted_at: r.deleted_at,
        uploaded_by: r.uploaded_by_name,
        alt_locales: r.alt_locales,
        usage_count: r.usage_count,
    }
}

/// GET /v1/admin/media/browse (`media.read`)
pub async fn browse_handler(
    State(state): State<AppState>,
    staff: Staff,
    Query(mut f): Query<Browse>,
) -> AppResult<Json<Page>> {
    staff.require("media.read")?;
    if f.system && !staff.can("settings.write") {
        f.system = false;
    }
    Ok(Json(browse(&state, &f).await?))
}

/// Items by id (the picker's selection, the fields' thumbnails), in the order asked.
pub async fn items(state: &AppState, ids: &[Uuid]) -> AppResult<Vec<Item>> {
    let mut conn = state.db.acquire().await?;
    let mut b = QueryBuilder::<Postgres>::new(
        r#"SELECT m.id, m.kind, m.mime_type, m.status, m.processing_error, m.original_filename,
                  m.storage_provider, m.bucket, m.visibility, m.object_key, m.variants, m.width, m.height,
                  m.size_bytes, m.duration_seconds, m.page_count, m.folder_id, m.is_decorative, m.blurhash,
                  m.dominant_color, m.focal_x::float8 AS focal_x, m.focal_y::float8 AS focal_y, m.license,
                  m.license_expires_at, m.created_at, m.deleted_at, u.full_name AS uploaded_by_name,
                  ARRAY(SELECT t.locale FROM media_asset_translations t
                        WHERE t.media_asset_id = m.id AND btrim(coalesce(t.alt_text, '')) <> '') AS alt_locales,
                  0::bigint AS usage_count, ''::text AS sort_key
           FROM media_assets m LEFT JOIN users u ON u.id = m.uploaded_by WHERE m.id = ANY("#,
    );
    b.push_bind(ids.to_vec()).push(")");
    let rows: Vec<ItemRow> = b.build_query_as().fetch_all(&mut *conn).await?;
    let mut by_id: std::collections::HashMap<Uuid, Item> =
        rows.into_iter().map(|r| (r.id, item(state, r))).collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

#[derive(Debug, Deserialize)]
pub struct IdsQuery {
    ids: String,
}

/// GET /v1/admin/media/items?ids=a,b (`media.read`)
pub async fn items_handler(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<IdsQuery>,
) -> AppResult<Json<Vec<Item>>> {
    staff.require("media.read")?;
    let ids: Vec<Uuid> = q
        .ids
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .take(200)
        .collect();
    Ok(Json(items(&state, &ids).await?))
}

// ---- Detail and editing ------------------------------------------------------------------------

/// GET /v1/admin/media/{id}/detail (`media.read`): everything the detail panel shows.
pub async fn detail(state: &AppState, id: Uuid) -> AppResult<Value> {
    let mut conn = state.db.acquire().await?;
    let r = sqlx::query!(
        r#"SELECT m.id, m.folder_id, m.is_decorative, m.credit, m.license, m.license_expires_at, m.source_url,
                  m.focal_x::float8 AS "focal_x?", m.focal_y::float8 AS "focal_y?", m.taken_at, m.camera,
                  m.checksum_sha256, m.version, m.pending_version, m.pending_filename, m.replaced_at,
                  rb.full_name AS "replaced_by?", m.updated_at, m.variants, m.size_bytes, m.has_alpha, m.is_animated,
                  m.processed_at
           FROM media_assets m LEFT JOIN users rb ON rb.id = m.replaced_by WHERE m.id = $1"#,
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AppError::NotFound)?;
    let item = items(state, &[id])
        .await?
        .into_iter()
        .next()
        .ok_or(AppError::NotFound)?;
    let translations: BTreeMap<String, Value> = sqlx::query!(
        "SELECT locale, alt_text, title, caption FROM media_asset_translations WHERE media_asset_id = $1",
        id
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|t| {
        (
            t.locale,
            json!({ "alt_text": t.alt_text, "title": t.title, "caption": t.caption }),
        )
    })
    .collect();
    let tags = sqlx::query!(
        r#"SELECT t.id, t.code::text AS "code!",
                  COALESCE((SELECT name FROM tag_translations x WHERE x.tag_id = t.id AND x.locale = 'fr'), t.code::text) AS "name!"
           FROM media_tags mt JOIN tags t ON t.id = mt.tag_id WHERE mt.media_id = $1 ORDER BY 3"#,
        id
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|t| json!({ "id": t.id, "code": t.code, "name": t.name }))
    .collect::<Vec<_>>();
    let uses = usages::list(&mut conn, id).await?;
    let v = Variants::from_json(&r.variants);
    let variant_bytes: u64 = v
        .avif
        .iter()
        .chain(&v.webp)
        .chain(v.og.iter())
        .chain(v.email.iter())
        .chain(v.square.iter())
        .chain(v.poster.iter())
        .map(|f| f.bytes)
        .sum();
    let storage = state.media.buckets().by_name("");
    let public_url = |k: &str| storage.public_url(k);
    let crops = json!({
        "og": v.og.as_ref().map(|f| public_url(&f.key)),
        "square": v.square.as_ref().map(|f| public_url(&f.key)),
        "large": v.webp.last().map(|f| public_url(&f.key)),
    });
    Ok(json!({
        "item": item,
        "folder_id": r.folder_id,
        "is_decorative": r.is_decorative,
        "credit": r.credit,
        "license": r.license,
        "license_expires_at": r.license_expires_at,
        "source_url": r.source_url,
        "focal": [r.focal_x.unwrap_or(0.5), r.focal_y.unwrap_or(0.5)],
        "translations": translations,
        "tags": tags,
        "usages": uses.into_iter().filter(|u| !u.system).collect::<Vec<_>>(),
        "technical": {
            "taken_at": r.taken_at, "camera": r.camera,
            "checksum": r.checksum_sha256.as_deref().map(|c| c.chars().take(12).collect::<String>()),
            "original_bytes": r.size_bytes, "variant_bytes": variant_bytes, "variant_count": v.keys().len(),
            "has_alpha": r.has_alpha, "is_animated": r.is_animated, "processed_at": r.processed_at,
            "version": r.version, "replaced_at": r.replaced_at, "replaced_by": r.replaced_by,
        },
        "replacing": r.pending_version.is_some(),
        "pending_filename": r.pending_filename,
        "crops": crops,
        "updated_at": r.updated_at,
    }))
}

pub async fn detail_handler(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    staff.require("media.read")?;
    Ok(Json(detail(&state, id).await?))
}

#[derive(Debug, Deserialize)]
pub struct Texts {
    pub alt_text: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Update {
    /// The version the editor loaded (409 when someone saved in between).
    pub updated_at: DateTime<Utc>,
    #[serde(default, deserialize_with = "present")]
    pub folder_id: Option<Option<Uuid>>,
    pub is_decorative: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub credit: Option<Option<String>>,
    pub license: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub license_expires_at: Option<Option<NaiveDate>>,
    #[serde(default, deserialize_with = "present")]
    pub source_url: Option<Option<String>>,
    /// `[x, y]` in 0–1, or `null` for the centre.
    #[serde(default, deserialize_with = "present")]
    pub focal: Option<Option<[f64; 2]>>,
    pub translations: Option<BTreeMap<String, Texts>>,
    pub tag_ids: Option<Vec<Uuid>>,
}

fn field(path: &str, message: &str) -> AppError {
    AppError::domain(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_field",
        message.to_string(),
    )
    .with_details(json!({ "path": path }))
}

fn clean(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// PATCH /v1/admin/media/{id} (`media.write`)
pub async fn update(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(u): Json<Update>,
) -> AppResult<Json<Value>> {
    staff.require("media.write")?;
    let mut tx = state.db.begin().await?;
    let current = sqlx::query!(
        r#"SELECT updated_at, version, focal_x::float8 AS "fx?", focal_y::float8 AS "fy?", kind, status
           FROM media_assets WHERE id = $1 FOR UPDATE"#,
        id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if (current.updated_at - u.updated_at).num_milliseconds().abs() > 0 {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "stale",
            "Ce fichier a été modifié par quelqu'un d'autre : rechargez-le avant d'enregistrer.",
        ));
    }
    if let Some(license) = &u.license
        && !["owned", "licensed", "stock", "user_submitted", "unknown"].contains(&license.as_str())
    {
        return Err(field("license", "Licence inconnue."));
    }
    if let Some(Some(url)) = &u.source_url
        && !url.trim().is_empty()
        && !(url.starts_with("https://") || url.starts_with("http://"))
    {
        return Err(field(
            "source_url",
            "L'adresse de la source doit commencer par https://.",
        ));
    }
    if let Some(Some([x, y])) = u.focal
        && !((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y))
    {
        return Err(field("focal", "Le point focal doit être dans l'image."));
    }
    if let Some(Some(folder)) = u.folder_id {
        let exists = sqlx::query_scalar!(
            "SELECT 1 AS \"x!\" FROM media_folders WHERE id = $1",
            folder
        )
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            return Err(field("folder_id", "Ce dossier n'existe plus."));
        }
    }
    sqlx::query!(
        "UPDATE media_assets SET
             folder_id = CASE WHEN $2 THEN $3 ELSE folder_id END,
             is_decorative = COALESCE($4, is_decorative),
             credit = CASE WHEN $5 THEN $6 ELSE credit END,
             license = COALESCE($7, license),
             license_expires_at = CASE WHEN $8 THEN $9 ELSE license_expires_at END,
             source_url = CASE WHEN $10 THEN $11 ELSE source_url END,
             focal_x = CASE WHEN $12 THEN $13::float8::numeric(4, 3) ELSE focal_x END,
             focal_y = CASE WHEN $12 THEN $14::float8::numeric(4, 3) ELSE focal_y END,
             updated_at = now()
         WHERE id = $1",
        id,
        u.folder_id.is_some(),
        u.folder_id.flatten(),
        u.is_decorative,
        u.credit.is_some(),
        u.credit.as_ref().and_then(|c| clean(c.as_deref())),
        u.license,
        u.license_expires_at.is_some(),
        u.license_expires_at.flatten(),
        u.source_url.is_some(),
        u.source_url.as_ref().and_then(|c| clean(c.as_deref())),
        u.focal.is_some(),
        u.focal.flatten().map(|f| f[0]),
        u.focal.flatten().map(|f| f[1]),
    )
    .execute(&mut *tx)
    .await?;
    if let Some(translations) = &u.translations {
        let active = crate::modules::i18n::locales::Locales::load(&mut tx)
            .await?
            .active_codes();
        for (locale, t) in translations {
            if !active.contains(locale) {
                return Err(field(&format!("translations.{locale}"), "Langue inactive."));
            }
            let alt = clean(t.alt_text.as_deref());
            if alt.as_ref().is_some_and(|a| a.chars().count() > 250) {
                return Err(field(
                    &format!("translations.{locale}.alt_text"),
                    "Le texte alternatif fait 250 caractères au plus.",
                ));
            }
            sqlx::query!(
                "INSERT INTO media_asset_translations (media_asset_id, locale, alt_text, title, caption)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (media_asset_id, locale) DO UPDATE
                 SET alt_text = $3, title = $4, caption = $5, updated_at = now()",
                id,
                locale,
                alt,
                clean(t.title.as_deref()),
                clean(t.caption.as_deref())
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    if let Some(tag_ids) = &u.tag_ids {
        set_tags(&mut tx, &[id], tag_ids, TagOp::Set).await?;
    }
    search::refresh(&mut tx, id).await?;
    let focal_moved = u.focal.is_some_and(|f| {
        let [x, y] = f.unwrap_or([0.5, 0.5]);
        (x - current.fx.unwrap_or(0.5)).abs() > 1e-4 || (y - current.fy.unwrap_or(0.5)).abs() > 1e-4
    });
    if focal_moved && current.status == "ready" {
        // Only the focal-point crops are made again (og, square).
        jobs::enqueue(&mut tx, id, JobKind::Focal, current.version).await?;
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        "media.updated",
        "media_asset",
        &id.to_string(),
        json!({ "focal_moved": focal_moved, "texts": u.translations.as_ref().map(|t| t.keys().collect::<Vec<_>>()),
                "tags": u.tag_ids, "folder": u.folder_id }),
    )
    .await?;
    outbox::enqueue(&mut tx, &Event::MediaUpdated { media_id: id }).await?;
    outbox::enqueue(
        &mut tx,
        &Event::ContentChanged {
            ref_type: "media".into(),
            ref_id: id,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(detail(&state, id).await?))
}

// ---- Bulk ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagOp {
    Set,
    Add,
    Remove,
}

async fn set_tags(
    conn: &mut PgConnection,
    ids: &[Uuid],
    tags: &[Uuid],
    op: TagOp,
) -> sqlx::Result<()> {
    if op == TagOp::Set {
        sqlx::query!("DELETE FROM media_tags WHERE media_id = ANY($1)", ids)
            .execute(&mut *conn)
            .await?;
    }
    if op == TagOp::Remove {
        sqlx::query!(
            "DELETE FROM media_tags WHERE media_id = ANY($1) AND tag_id = ANY($2)",
            ids,
            tags
        )
        .execute(&mut *conn)
        .await?;
    } else {
        sqlx::query!(
            "INSERT INTO media_tags (media_id, tag_id)
             SELECT m, t FROM unnest($1::uuid[]) m, unnest($2::uuid[]) t
             WHERE EXISTS (SELECT 1 FROM tags WHERE id = t)
             ON CONFLICT DO NOTHING",
            ids,
            tags
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BulkAction {
    Move {
        folder_id: Option<Uuid>,
    },
    TagAdd {
        tag_ids: Vec<Uuid>,
    },
    TagRemove {
        tag_ids: Vec<Uuid>,
    },
    Licence {
        license: String,
        credit: Option<String>,
        license_expires_at: Option<NaiveDate>,
    },
}

#[derive(Debug, Deserialize)]
pub struct Bulk {
    pub ids: Vec<Uuid>,
    #[serde(flatten)]
    pub action: BulkAction,
}

/// POST /v1/admin/media/bulk (`media.write`): move, tag, untag, licence and credit.
pub async fn bulk(
    State(state): State<AppState>,
    staff: Staff,
    Json(b): Json<Bulk>,
) -> AppResult<Json<Value>> {
    staff.require("media.write")?;
    if b.ids.is_empty() || b.ids.len() > 200 {
        return Err(AppError::BadRequest("1 to 200 files at once".into()));
    }
    let mut tx = state.db.begin().await?;
    let changed = match &b.action {
        BulkAction::Move { folder_id } => sqlx::query!(
            "UPDATE media_assets SET folder_id = $2, updated_at = now() WHERE id = ANY($1)",
            &b.ids,
            *folder_id
        )
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        BulkAction::TagAdd { tag_ids } => {
            set_tags(&mut tx, &b.ids, tag_ids, TagOp::Add).await?;
            b.ids.len() as u64
        }
        BulkAction::TagRemove { tag_ids } => {
            set_tags(&mut tx, &b.ids, tag_ids, TagOp::Remove).await?;
            b.ids.len() as u64
        }
        BulkAction::Licence {
            license,
            credit,
            license_expires_at,
        } => {
            if !["owned", "licensed", "stock", "user_submitted", "unknown"]
                .contains(&license.as_str())
            {
                return Err(field("license", "Licence inconnue."));
            }
            sqlx::query!(
                "UPDATE media_assets SET license = $2, credit = COALESCE($3, credit), license_expires_at = $4,
                                         updated_at = now()
                 WHERE id = ANY($1)",
                &b.ids,
                license,
                clean(credit.as_deref()),
                *license_expires_at
            )
            .execute(&mut *tx)
            .await?
            .rows_affected()
        }
    };
    for id in &b.ids {
        search::refresh(&mut tx, *id).await?;
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        "media.bulk_updated",
        "media_asset",
        "bulk",
        json!({ "ids": b.ids, "action": format!("{:?}", b.action) }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "changed": changed })))
}

/// GET /v1/admin/media/{id}/download (`media.read`): a short-lived link to the original,
/// downloaded under its name.
pub async fn download(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    staff.require("media.read")?;
    let r = sqlx::query!(
        "SELECT bucket, object_key, original_filename, storage_provider, status FROM media_assets WHERE id = $1",
        id
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound)?;
    if r.status != "ready" {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "not_ready",
            "Ce fichier n'est pas encore prêt.",
        ));
    }
    let url = if r.storage_provider == "site" {
        r.object_key
    } else {
        state
            .media
            .buckets()
            .by_name(&r.bucket)
            .signed_download_url(
                &r.object_key,
                std::time::Duration::from_secs(300),
                Some(&r.original_filename),
            )
            .await?
    };
    Ok(Json(json!({ "url": url, "filename": r.original_filename })))
}

// ---- Folders ---------------------------------------------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Folder {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub sort_order: i32,
    pub depth: i32,
    /// Files directly in it (out of the trash).
    pub count: i64,
}

async fn folders_of(conn: &mut PgConnection) -> sqlx::Result<Vec<Folder>> {
    sqlx::query_as!(
        Folder,
        r#"WITH RECURSIVE tree AS (
               SELECT id, parent_id, name, sort_order, 1 AS depth FROM media_folders WHERE parent_id IS NULL
               UNION ALL
               SELECT f.id, f.parent_id, f.name, f.sort_order, t.depth + 1
               FROM media_folders f JOIN tree t ON f.parent_id = t.id)
           SELECT t.id AS "id!", t.parent_id, t.name AS "name!", t.sort_order AS "sort_order!", t.depth AS "depth!",
                  (SELECT count(*) FROM media_assets m WHERE m.folder_id = t.id AND m.deleted_at IS NULL) AS "count!"
           FROM tree t ORDER BY t.depth, t.sort_order, lower(t.name)"#
    )
    .fetch_all(conn)
    .await
}

/// GET /v1/admin/media/folders (`media.read`): the tree (flat, parents first) and the counts
/// of the fixed entries.
pub async fn folders(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("media.read")?;
    let mut conn = state.db.acquire().await?;
    let list = folders_of(&mut conn).await?;
    let counts = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE deleted_at IS NULL) AS "all!",
                  count(*) FILTER (WHERE deleted_at IS NULL AND folder_id IS NULL) AS "unfiled!",
                  count(*) FILTER (WHERE deleted_at IS NOT NULL) AS "trash!"
           FROM media_assets WHERE origin = 'library' AND visibility = 'public'"#
    )
    .fetch_one(&mut *conn)
    .await?;
    let retention =
        crate::services::settings::number(&state.db, "media.trash_retention_days", 30).await?;
    Ok(Json(json!({
        "data": list,
        "counts": { "all": counts.all, "unfiled": counts.unfiled, "trash": counts.trash },
        "trash_retention_days": retention,
    })))
}

#[derive(Debug, Deserialize)]
pub struct FolderInput {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub parent_id: Option<Option<Uuid>>,
    pub sort_order: Option<i32>,
}

/// Depth of `parent` (0 for the root) and whether `id` is an ancestor of it (a cycle).
async fn depth_and_cycle(
    conn: &mut PgConnection,
    parent: Option<Uuid>,
    id: Option<Uuid>,
) -> sqlx::Result<(i32, bool)> {
    let Some(parent) = parent else {
        return Ok((0, false));
    };
    let chain: Vec<Uuid> = sqlx::query_scalar!(
        r#"WITH RECURSIVE up AS (
               SELECT id, parent_id FROM media_folders WHERE id = $1
               UNION ALL SELECT f.id, f.parent_id FROM media_folders f JOIN up ON f.id = up.parent_id)
           SELECT id AS "id!" FROM up"#,
        parent
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok((chain.len() as i32, id.is_some_and(|id| chain.contains(&id))))
}

/// Deepest level below `id` (1 when it has no sub-folder).
async fn subtree_height(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<i32> {
    sqlx::query_scalar!(
        r#"WITH RECURSIVE down AS (
               SELECT id, 1 AS level FROM media_folders WHERE id = $1
               UNION ALL SELECT f.id, d.level + 1 FROM media_folders f JOIN down d ON f.parent_id = d.id)
           SELECT max(level) AS "h!" FROM down"#,
        id
    )
    .fetch_one(conn)
    .await
}

fn folder_error(code: &'static str, message: &str) -> AppError {
    AppError::domain(StatusCode::UNPROCESSABLE_ENTITY, code, message.to_string())
}

/// POST /v1/admin/media/folders (`media.write`) `{name, parent_id}`
pub async fn create_folder(
    State(state): State<AppState>,
    staff: Staff,
    Json(input): Json<FolderInput>,
) -> AppResult<(StatusCode, Json<Value>)> {
    staff.require("media.write")?;
    let name = clean(input.name.as_deref())
        .ok_or_else(|| folder_error("name_required", "Donnez un nom au dossier."))?;
    let parent = input.parent_id.flatten();
    let mut tx = state.db.begin().await?;
    let (depth, _) = depth_and_cycle(&mut tx, parent, None).await?;
    if depth + 1 > MAX_FOLDER_DEPTH {
        return Err(folder_error(
            "too_deep",
            "Quatre niveaux de dossiers au plus.",
        ));
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO media_folders (parent_id, name, sort_order)
         VALUES ($1, $2, COALESCE((SELECT max(sort_order) + 1 FROM media_folders WHERE parent_id IS NOT DISTINCT FROM $1), 0))
         ON CONFLICT DO NOTHING RETURNING id",
        parent,
        name
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| folder_error("name_taken", "Un dossier de ce nom existe déjà ici."))?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "media_folder.created",
        "media_folder",
        &id.to_string(),
        json!({ "name": name, "parent_id": parent }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// PATCH /v1/admin/media/folders/{id} (`media.write`): rename, move (drag and drop), reorder.
pub async fn update_folder(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(input): Json<FolderInput>,
) -> AppResult<StatusCode> {
    staff.require("media.write")?;
    let mut tx = state.db.begin().await?;
    if let Some(parent) = input.parent_id {
        if parent == Some(id) {
            return Err(folder_error(
                "cycle",
                "Un dossier ne peut pas être rangé dans lui-même.",
            ));
        }
        let (depth, cycle) = depth_and_cycle(&mut tx, parent, Some(id)).await?;
        if cycle {
            return Err(folder_error(
                "cycle",
                "Un dossier ne peut pas être rangé dans un de ses sous-dossiers.",
            ));
        }
        if depth + subtree_height(&mut tx, id).await? > MAX_FOLDER_DEPTH {
            return Err(folder_error(
                "too_deep",
                "Quatre niveaux de dossiers au plus.",
            ));
        }
    }
    let name = match &input.name {
        Some(n) => Some(
            clean(Some(n))
                .ok_or_else(|| folder_error("name_required", "Donnez un nom au dossier."))?,
        ),
        None => None,
    };
    let changed = sqlx::query!(
        "UPDATE media_folders SET name = COALESCE($2, name),
                                  parent_id = CASE WHEN $3 THEN $4 ELSE parent_id END,
                                  sort_order = COALESCE($5, sort_order), updated_at = now()
         WHERE id = $1",
        id,
        name,
        input.parent_id.is_some(),
        input.parent_id.flatten(),
        input.sort_order
    )
    .execute(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => {
            folder_error("name_taken", "Un dossier de ce nom existe déjà ici.")
        }
        e => e.into(),
    })?
    .rows_affected();
    if changed == 0 {
        return Err(AppError::NotFound);
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        "media_folder.updated",
        "media_folder",
        &id.to_string(),
        json!({ "name": name, "parent_id": input.parent_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /v1/admin/media/folders/{id} (`media.write`): only an empty folder (no file, trash
/// included, no sub-folder); never deletes files.
pub async fn delete_folder(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    staff.require("media.write")?;
    let mut tx = state.db.begin().await?;
    let (files, children): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM media_assets WHERE folder_id = $1),
                (SELECT count(*) FROM media_folders WHERE parent_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if files > 0 || children > 0 {
        return Err(AppError::domain(
            StatusCode::CONFLICT,
            "folder_not_empty",
            "Ce dossier n'est pas vide : déplacez d'abord son contenu.",
        )
        .with_details(json!({ "files": files, "folders": children })));
    }
    let deleted = sqlx::query!("DELETE FROM media_folders WHERE id = $1", id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if deleted == 0 {
        return Err(AppError::NotFound);
    }
    audit::record(
        &mut tx,
        &staff.actor(),
        "media_folder.deleted",
        "media_folder",
        &id.to_string(),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct MoveContents {
    /// Where files and sub-folders go (`null`: the root, "Non classés").
    pub target_id: Option<Uuid>,
}

/// POST /v1/admin/media/folders/{id}/move-contents (`media.write`): "Déplacer le contenu vers…".
pub async fn move_contents(
    State(state): State<AppState>,
    staff: Staff,
    Path(id): Path<Uuid>,
    Json(input): Json<MoveContents>,
) -> AppResult<Json<Value>> {
    staff.require("media.write")?;
    if input.target_id == Some(id) {
        return Err(folder_error("cycle", "Choisissez un autre dossier."));
    }
    let mut tx = state.db.begin().await?;
    let (depth, cycle) = depth_and_cycle(&mut tx, input.target_id, Some(id)).await?;
    if cycle {
        return Err(folder_error(
            "cycle",
            "Choisissez un dossier qui n'est pas à l'intérieur de celui-ci.",
        ));
    }
    let children: Vec<Uuid> =
        sqlx::query_scalar!("SELECT id FROM media_folders WHERE parent_id = $1", id)
            .fetch_all(&mut *tx)
            .await?;
    for child in &children {
        if depth + subtree_height(&mut tx, *child).await? > MAX_FOLDER_DEPTH {
            return Err(folder_error(
                "too_deep",
                "Quatre niveaux de dossiers au plus.",
            ));
        }
    }
    let files = sqlx::query!(
        "UPDATE media_assets SET folder_id = $2 WHERE folder_id = $1",
        id,
        input.target_id
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query!(
        "UPDATE media_folders SET parent_id = $2 WHERE parent_id = $1",
        id,
        input.target_id
    )
    .execute(&mut *tx)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(d) if d.is_unique_violation() => folder_error(
            "name_taken",
            "Un sous-dossier porte déjà le même nom dans la destination.",
        ),
        e => e.into(),
    })?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "media_folder.emptied",
        "media_folder",
        &id.to_string(),
        json!({ "target": input.target_id, "files": files, "folders": children.len() }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "files": files, "folders": children.len() })))
}

// ---- Tags ------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct TagQuery {
    pub q: Option<String>,
}

/// GET /v1/admin/media/tags?q= (`media.read`): the shared tags (products and photos).
pub async fn tags(
    State(state): State<AppState>,
    staff: Staff,
    Query(q): Query<TagQuery>,
) -> AppResult<Json<Value>> {
    staff.require("media.read")?;
    let rows = sqlx::query!(
        r#"SELECT t.id, t.code::text AS "code!",
                  COALESCE((SELECT name FROM tag_translations x WHERE x.tag_id = t.id AND x.locale = 'fr'), t.code::text) AS "name!",
                  (SELECT count(*) FROM media_tags mt WHERE mt.tag_id = t.id) AS "media_count!"
           FROM tags t
           WHERE $1::text IS NULL OR media_search_text(t.code::text || ' ' || COALESCE(
                 (SELECT string_agg(name, ' ') FROM tag_translations x WHERE x.tag_id = t.id), ''))
                 LIKE '%' || media_search_text($1) || '%'
           ORDER BY 3 LIMIT 100"#,
        q.q.as_deref().map(str::trim).filter(|s| !s.is_empty())
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        json!({ "data": rows.iter().map(|t| json!({ "id": t.id, "code": t.code, "name": t.name, "media_count": t.media_count })).collect::<Vec<_>>() }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct NewTag {
    pub name: String,
}

/// POST /v1/admin/media/tags (`media.write`) `{name}`: "Créer le tag" (French name; the other
/// languages are added where tags are translated).
pub async fn create_tag(
    State(state): State<AppState>,
    staff: Staff,
    Json(input): Json<NewTag>,
) -> AppResult<(StatusCode, Json<Value>)> {
    staff.require("media.write")?;
    let name = clean(Some(&input.name)).ok_or_else(|| field("name", "Donnez un nom au tag."))?;
    if name.chars().count() > 60 {
        return Err(field("name", "60 caractères au plus."));
    }
    let code = crate::modules::shop::admin::catalog::slugify_in(&name, "fr");
    if code.is_empty() {
        return Err(field("name", "Ce nom ne contient ni lettre ni chiffre."));
    }
    let mut tx = state.db.begin().await?;
    if let Some(existing) =
        sqlx::query_scalar!("SELECT id FROM tags WHERE code = $1::text::citext", code)
            .fetch_optional(&mut *tx)
            .await?
    {
        return Ok((
            StatusCode::OK,
            Json(json!({ "id": existing, "code": code, "name": name })),
        ));
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO tags (code) VALUES ($1::text::citext) RETURNING id",
        code
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO tag_translations (tag_id, locale, name, slug) VALUES ($1, 'fr', $2, $3)",
        id,
        name,
        code
    )
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut tx,
        &staff.actor(),
        "tag.created",
        "tag",
        &id.to_string(),
        json!({ "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "code": code, "name": name })),
    ))
}

// ---- Settings that hold a media file -------------------------------------------------------------

/// The `media_id` settings an administrator chooses in Paramètres › Images du site.
pub const MEDIA_SETTINGS: [(&str, &str); 2] = [
    ("seo.default_og_media_id", "Image de partage par défaut"),
    ("email.logo_media_id", "Logo des e-mails"),
];

/// GET /v1/admin/settings/media (`settings.write`)
pub async fn media_settings(State(state): State<AppState>, staff: Staff) -> AppResult<Json<Value>> {
    staff.require("settings.write")?;
    let keys: Vec<String> = MEDIA_SETTINGS
        .iter()
        .map(|(k, _)| (*k).to_string())
        .collect();
    let rows = sqlx::query!(
        r#"SELECT key::text AS "key!", value #>> '{}' AS value, updated_at FROM settings WHERE key = ANY($1)"#,
        &keys
    )
    .fetch_all(&state.db)
    .await?;
    let values: serde_json::Map<String, Value> = rows
        .iter()
        .map(|r| {
            (
                r.key.clone(),
                json!(r.value.as_deref().and_then(|v| v.parse::<Uuid>().ok())),
            )
        })
        .collect();
    Ok(Json(json!({ "values": values })))
}

/// PUT /v1/admin/settings/media (`settings.write`) `{ "seo.default_og_media_id": id | null, ... }`:
/// the same checks as every editor (ready, public, image, out of the trash).
pub async fn update_media_settings(
    State(state): State<AppState>,
    staff: Staff,
    Json(input): Json<BTreeMap<String, Option<Uuid>>>,
) -> AppResult<Json<Value>> {
    staff.require("settings.write")?;
    let mut tx = state.db.begin().await?;
    for (key, value) in &input {
        let Some((_, label)) = MEDIA_SETTINGS.iter().find(|(k, _)| k == key) else {
            return Err(field(key, "Paramètre inconnu."));
        };
        usages::check_fields(&mut tx, &[(*value, usages::IMAGE, label)]).await?;
        sqlx::query!(
            "UPDATE settings SET value = $2, updated_at = now() WHERE key = $1 AND value_type = 'media_id'",
            key,
            value.map_or(Value::Null, |v| json!(v.to_string()))
        )
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            &staff.actor(),
            "settings.updated",
            "setting",
            key,
            json!({ "value": value }),
        )
        .await?;
        outbox::enqueue(&mut tx, &Event::SettingsUpdated { key: key.clone() }).await?;
    }
    tx.commit().await?;
    media_settings(State(state), staff).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_pick_their_key_and_direction() {
        let f = |sort: &str, trash: bool| Browse {
            sort: Some(sort.into()),
            trash,
            ..Browse::default()
        };
        assert_eq!(
            sort_of(&f("name", false)),
            ("lower(m.original_filename)", "text", false)
        );
        assert_eq!(sort_of(&f("used", false)).0, "uc.n");
        assert_eq!(sort_of(&f("recent", true)).0, "m.deleted_at");
        assert_eq!(sort_of(&f("recent", false)).0, "m.created_at");
    }
}
