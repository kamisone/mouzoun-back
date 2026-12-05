//! Media ids → what a public page needs to show them ([`ResolvedMedia`]): URLs of the variants
//! (`srcset` per format), size, placeholder, focal point and the alt text of the request
//! language. One query for many ids, cached per asset and language in Redis
//! (`media:<id>:<locale>`, dropped by the `media.*` events). Only public, ready, non-deleted
//! files are resolved: anything else is left out of the map.

use std::{collections::HashMap, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::variants::{VariantFile, Variants};
use crate::infra::{cache::Cache, storage::SharedStorage};

const TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedMedia {
    pub id: Uuid,
    /// `image`, `video`, `document`.
    pub kind: String,
    pub mime_type: String,
    /// The largest WebP (else the original file).
    pub url: String,
    /// `<url> <w>w, ...`, smallest first; empty when not generated.
    pub srcset_avif: String,
    pub srcset_webp: String,
    /// Older files (generated before the current specification): their own variants, any format.
    pub srcset: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
    pub dominant_color: Option<String>,
    /// Focal point `[x, y]` in 0–1 (centre by default): CSS `object-position`.
    pub focal: [f64; 2],
    /// `""` for decorative images, `None` when the language has no text (strict languages
    /// never borrow another language's): callers fall back to the entity's name.
    pub alt: Option<String>,
    pub decorative: bool,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub credit: Option<String>,
    /// 1200 × 630 JPEG (social networks).
    pub og_url: Option<String>,
    /// 1200 px JPEG (emails).
    pub email_url: Option<String>,
    /// Videos and animated images: the still frame.
    pub poster: Option<String>,
    /// 400 × 400 crop around the focal point (thumbnails, swatches).
    #[serde(default)]
    pub square_url: Option<String>,
    pub duration: Option<i32>,
}

impl ResolvedMedia {
    /// `object-position` ("40% 60%").
    pub fn position(&self) -> String {
        format!(
            "{}% {}%",
            (self.focal[0] * 100.0).round(),
            (self.focal[1] * 100.0).round()
        )
    }
}

/// Resolves `ids` for `locale`. A missing text is taken from `content_fallback(locale)`: the
/// default language for fallback languages, nothing for strict ones (es, de).
pub async fn resolve(
    db: &PgPool,
    cache: &Cache,
    storage: &SharedStorage,
    ids: &[Uuid],
    locale: &str,
) -> sqlx::Result<HashMap<Uuid, ResolvedMedia>> {
    let mut ids: Vec<Uuid> = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let key = |id: &Uuid| format!("media:{id}:{locale}");
    let keys: Vec<String> = ids.iter().map(key).collect();
    let cached: Vec<Option<ResolvedMedia>> = cache.get_json_many(&keys).await;
    let mut out = HashMap::with_capacity(ids.len());
    let mut missing = Vec::new();
    for (id, hit) in ids.iter().zip(cached) {
        match hit {
            Some(m) => {
                out.insert(*id, m);
            }
            None => missing.push(*id),
        }
    }
    if missing.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query!(
        r#"SELECT m.id, m.kind, m.mime_type, m.storage_provider, m.object_key, m.width, m.height,
                  m.blurhash, m.dominant_color, m.focal_x::float8 AS "focal_x?", m.focal_y::float8 AS "focal_y?",
                  m.variants, m.is_decorative, m.credit, m.duration_seconds,
                  COALESCE(NULLIF(btrim(t.alt_text), ''), NULLIF(btrim(d.alt_text), '')) AS "alt?",
                  COALESCE(NULLIF(btrim(t.title), ''), NULLIF(btrim(d.title), '')) AS "title?",
                  COALESCE(NULLIF(btrim(t.caption), ''), NULLIF(btrim(d.caption), '')) AS "caption?"
           FROM media_assets m
           LEFT JOIN media_asset_translations t ON t.media_asset_id = m.id AND t.locale = $2
           LEFT JOIN media_asset_translations d ON d.media_asset_id = m.id
                AND d.locale = content_fallback($2)
           WHERE m.id = ANY($1) AND m.deleted_at IS NULL AND m.visibility = 'public'
             AND m.status = 'ready'"#,
        &missing,
        locale
    )
    .fetch_all(db)
    .await?;
    for r in rows {
        let site = r.storage_provider == "site";
        let url_of = |k: &str| {
            if site || k.starts_with('/') {
                k.to_string()
            } else {
                storage.public_url(k)
            }
        };
        let variants = Variants::from_json(&r.variants);
        let srcset = |files: &[VariantFile]| {
            files
                .iter()
                .map(|f| format!("{} {}w", url_of(&f.key), f.w))
                .collect::<Vec<_>>()
                .join(", ")
        };
        // Files from before the current specification: `{name: {key, width}}`.
        let legacy = if variants.webp.is_empty() {
            legacy_srcset(&r.variants, &url_of)
        } else {
            String::new()
        };
        let original = url_of(&r.object_key);
        let is_svg = r.mime_type == "image/svg+xml";
        let url = match variants.webp.last() {
            Some(largest) if !is_svg && r.kind == "image" => url_of(&largest.key),
            _ => original.clone(),
        };
        let media = ResolvedMedia {
            id: r.id,
            kind: r.kind,
            mime_type: r.mime_type,
            url,
            srcset_avif: if is_svg {
                String::new()
            } else {
                srcset(&variants.avif)
            },
            srcset_webp: if is_svg {
                String::new()
            } else {
                srcset(&variants.webp)
            },
            srcset: legacy,
            width: r.width,
            height: r.height,
            blurhash: r.blurhash,
            dominant_color: r.dominant_color,
            focal: [r.focal_x.unwrap_or(0.5), r.focal_y.unwrap_or(0.5)],
            alt: if r.is_decorative {
                Some(String::new())
            } else {
                r.alt
            },
            decorative: r.is_decorative,
            title: r.title,
            caption: r.caption,
            credit: r.credit.filter(|c| !c.trim().is_empty()),
            og_url: variants.og.as_ref().map(|f| url_of(&f.key)),
            email_url: variants.email.as_ref().map(|f| url_of(&f.key)),
            poster: variants.poster.as_ref().map(|f| url_of(&f.key)),
            duration: r.duration_seconds,
            square_url: None,
        };
        let media = ResolvedMedia {
            square_url: variants.square.as_ref().map(|f| url_of(&f.key)),
            ..media
        };
        cache.set_json(&key(&media.id), &media, TTL).await;
        out.insert(media.id, media);
    }
    Ok(out)
}

fn legacy_srcset(variants: &serde_json::Value, url_of: &dyn Fn(&str) -> String) -> String {
    let mut files: Vec<(i64, String)> = variants
        .as_object()
        .map(|m| {
            m.values()
                .filter_map(|v| Some((v.get("width")?.as_i64()?, url_of(v.get("key")?.as_str()?))))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by_key(|(w, _)| *w);
    files
        .into_iter()
        .map(|(w, url)| format!("{url} {w}w"))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---- Keys without a database round-trip ------------------------------------------------------
//
// Places that already read `object_key` and `variants` in their own query (cart lines, order
// snapshots, shop pages, sitemaps) pick the file to show here, so the choice of a variant stays
// in this module.

/// The key to show at about `width` px: the smallest WebP at least that wide, else the largest
/// one, else the original file (SVG, PDF, files from before the variant specification).
pub fn display_key(object_key: &str, variants: &serde_json::Value, width: u32) -> String {
    let v = Variants::from_json(variants);
    v.webp
        .iter()
        .find(|f| f.w >= width)
        .or(v.webp.last())
        .map_or_else(|| object_key.to_string(), |f| f.key.clone())
}

/// A small square picture (cart lines, swatches, thumbnails): the `square` crop, else
/// [`display_key`] at 320 px.
pub fn thumb_key(object_key: &str, variants: &serde_json::Value) -> String {
    match Variants::from_json(variants).square {
        Some(square) => square.key,
        None => display_key(object_key, variants, 320),
    }
}

/// `srcset` strings (AVIF, WebP) of a `variants` value, with `url_of` turning keys into URLs.
pub fn srcsets(variants: &serde_json::Value, url_of: &dyn Fn(&str) -> String) -> (String, String) {
    let v = Variants::from_json(variants);
    let join = |files: &[VariantFile]| {
        files
            .iter()
            .map(|f| format!("{} {}w", url_of(&f.key), f.w))
            .collect::<Vec<_>>()
            .join(", ")
    };
    (join(&v.avif), join(&v.webp))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn keys_follow_the_variants_and_fall_back_to_the_original() {
        let variants = json!({
            "spec": 2,
            "webp": { "320": { "key": "w320.webp", "w": 320, "h": 200, "bytes": 1 },
                      "960": { "key": "w960.webp", "w": 960, "h": 600, "bytes": 1 } },
            "avif": { "320": { "key": "w320.avif", "w": 320, "h": 200, "bytes": 1 } },
            "square": { "key": "square.webp", "w": 400, "h": 400, "bytes": 1 }
        });
        assert_eq!(display_key("o.jpg", &variants, 640), "w960.webp");
        assert_eq!(display_key("o.jpg", &variants, 2000), "w960.webp");
        assert_eq!(thumb_key("o.jpg", &variants), "square.webp");
        assert_eq!(display_key("o.pdf", &json!({}), 640), "o.pdf");
        assert_eq!(
            thumb_key("o.jpg", &json!({ "md": { "key": "x", "width": 960 } })),
            "o.jpg"
        );
        let (avif, webp) = srcsets(&variants, &|k| format!("https://cdn/{k}"));
        assert_eq!(avif, "https://cdn/w320.avif 320w");
        assert!(webp.ends_with("https://cdn/w960.webp 960w"));
    }
}
