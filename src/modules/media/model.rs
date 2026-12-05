use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::media::MediaKind;

/// Who can read a file: anyone at its public URL (`public-read` ACL, CDN-cacheable), or only
/// through short-lived signed URLs (`private` ACL: files tied to a person).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaVisibility {
    #[default]
    Public,
    Private,
}

/// Where a file is in its processing (`media_assets.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaStatus {
    Uploading,
    Processing,
    Ready,
    Failed,
}

impl MediaStatus {
    pub fn parse(s: &str) -> Self {
        match s {
            "uploading" => Self::Uploading,
            "processing" => Self::Processing,
            "failed" => Self::Failed,
            _ => Self::Ready,
        }
    }
}

/// API representation of a `media_assets` row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaDto {
    pub id: Uuid,
    pub kind: MediaKind,
    pub visibility: MediaVisibility,
    pub status: MediaStatus,
    /// Why the worker refused the file (French, shown in the admin).
    pub processing_error: Option<String>,
    pub mime_type: String,
    pub size_bytes: i64,
    pub original_filename: String,
    /// Public URL, or a short-lived signed URL for private files. Empty until `ready`.
    pub url: String,
    /// The `square` variant (admin grid and pickers), else the image itself.
    pub thumb_url: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub created_at: DateTime<Utc>,
    /// In the trash since.
    pub deleted_at: Option<DateTime<Utc>>,
    pub version: i32,
    /// A new file is being processed ("Remplacer le fichier").
    pub replacing: bool,
    pub replaced_at: Option<DateTime<Utc>>,
    /// Number of uses (lists only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_count: Option<i64>,
}

/// A file received by `POST /v1/admin/media` (multipart), not yet checked.
#[derive(Debug)]
pub struct NewUpload {
    pub filename: String,
    /// Type announced by the browser; the bytes must match it.
    pub content_type: String,
    pub bytes: bytes::Bytes,
    pub visibility: MediaVisibility,
    pub folder_id: Option<Uuid>,
    /// "Téléverser quand même": skip the duplicate check.
    pub allow_duplicate: bool,
}

#[derive(Debug, Deserialize)]
pub struct MediaFilter {
    #[serde(default)]
    pub kind: Option<MediaKind>,
    /// The trash instead of the library.
    #[serde(default)]
    pub trash: Option<bool>,
    /// "Inutilisé": no use at all.
    #[serde(default)]
    pub unused: Option<bool>,
    /// "Utilisé dans…": an entity type of `media_usages` (`product`, `page`...).
    #[serde(default)]
    pub used_in: Option<String>,
    /// Search words (filename, texts, tags, credit).
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub folder: Option<Uuid>,
}
