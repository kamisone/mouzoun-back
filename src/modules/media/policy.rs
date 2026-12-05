//! Upload policy: which files are accepted, how their real type is read from the bytes, and
//! where they are stored. Pure functions, unit-tested.

use chrono::{DateTime, Datelike, Utc};
use uuid::Uuid;

/// Public objects have unique, never-reused keys (the asset version is in the path), so they can
/// be cached forever.
pub const PUBLIC_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// Private files: never kept by shared caches (CDN, proxies) nor reused from the browser cache
/// once their signed URL has expired.
pub const PRIVATE_CACHE_CONTROL: &str = "private, no-store";

/// What a file is, for its size limit, its processing and the fields that accept it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// JPEG, PNG, WebP, AVIF, HEIC, GIF.
    Image,
    /// Sanitized before it is stored (scripts, event handlers, external references removed).
    Svg,
    /// MP4 (H.264/AAC) or WebM (VP9), never transcoded.
    Video,
    /// PDF.
    Document,
}

#[derive(Debug)]
pub struct FileKind {
    pub content_type: &'static str,
    pub extension: &'static str,
    pub class: Class,
    magic: fn(&[u8]) -> bool,
}

impl FileKind {
    /// True if the leading bytes match this format.
    pub fn matches(&self, head: &[u8]) -> bool {
        (self.magic)(head)
    }

    pub fn is_video(&self) -> bool {
        self.class == Class::Video
    }

    /// `media_assets.kind`.
    pub fn media_kind(&self) -> &'static str {
        match self.class {
            Class::Image | Class::Svg => "image",
            Class::Video => "video",
            Class::Document => "document",
        }
    }

    /// Format of the cleaned master: HEIC photos become JPEG, the rest keep their format.
    pub fn master(&'static self) -> &'static FileKind {
        if self.content_type == "image/heic" {
            kind_for("image/jpeg").unwrap_or(self)
        } else {
            self
        }
    }
}

/// Order matters for sniffing: the first format whose magic matches wins.
const ALLOWED: &[FileKind] = &[
    FileKind {
        content_type: "image/jpeg",
        extension: "jpg",
        class: Class::Image,
        magic: |b| b.starts_with(&[0xFF, 0xD8, 0xFF]),
    },
    FileKind {
        content_type: "image/png",
        extension: "png",
        class: Class::Image,
        magic: |b| b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
    },
    FileKind {
        content_type: "image/webp",
        extension: "webp",
        class: Class::Image,
        magic: |b| b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP",
    },
    FileKind {
        content_type: "image/gif",
        extension: "gif",
        class: Class::Image,
        magic: |b| b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a"),
    },
    FileKind {
        content_type: "image/avif",
        extension: "avif",
        class: Class::Image,
        magic: |b| heif_brand(b) == Some(Heif::Avif),
    },
    FileKind {
        content_type: "image/heic",
        extension: "heic",
        class: Class::Image,
        magic: |b| heif_brand(b) == Some(Heif::Heic),
    },
    FileKind {
        content_type: "application/pdf",
        extension: "pdf",
        class: Class::Document,
        magic: |b| b.starts_with(b"%PDF-"),
    },
    FileKind {
        content_type: "video/mp4",
        extension: "mp4",
        class: Class::Video,
        magic: is_mp4,
    },
    FileKind {
        content_type: "video/webm",
        extension: "webm",
        class: Class::Video,
        magic: is_webm,
    },
    FileKind {
        content_type: "image/svg+xml",
        extension: "svg",
        class: Class::Svg,
        magic: is_svg,
    },
];

/// Types browsers announce for the same format.
const ALIASES: &[(&str, &str)] = &[
    ("image/jpg", "image/jpeg"),
    ("image/pjpeg", "image/jpeg"),
    ("image/heif", "image/heic"),
    ("image/heic-sequence", "image/heic"),
    ("image/heif-sequence", "image/heic"),
];

#[derive(Debug, PartialEq, Eq)]
enum Heif {
    Avif,
    Heic,
}

/// HEIF container (`ftyp` box): AVIF or HEIC, from the major brand, then the compatible brands
/// for the generic `mif1` / `msf1` brands.
fn heif_brand(b: &[u8]) -> Option<Heif> {
    if b.len() < 12 || &b[4..8] != b"ftyp" {
        return None;
    }
    const HEIC: [&[u8; 4]; 8] = [
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs",
    ];
    let major = &b[8..12];
    if major == b"avif" || major == b"avis" {
        return Some(Heif::Avif);
    }
    if HEIC.iter().any(|h| major == *h) {
        return Some(Heif::Heic);
    }
    if major == b"mif1" || major == b"msf1" {
        let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let brands = &b[16.min(b.len())..size.min(b.len())];
        let has = |name: &[u8]| brands.chunks(4).any(|c| c == name);
        if has(b"avif") || has(b"avis") {
            return Some(Heif::Avif);
        }
        return Some(Heif::Heic);
    }
    None
}

/// ISO base media file (`ftyp` box) with an MP4 brand. QuickTime (`qt  `) and image brands
/// (AVIF, HEIC) are not MP4. The codecs are checked by the worker (`ffprobe`).
fn is_mp4(b: &[u8]) -> bool {
    const BRANDS: [&[u8; 4]; 12] = [
        b"isom", b"iso2", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1", b"dash", b"MSNV",
        b"M4V ", b"mmp4",
    ];
    b.len() >= 12 && &b[4..8] == b"ftyp" && BRANDS.iter().any(|brand| &b[8..12] == *brand)
}

/// Matroska / EBML header whose doctype is `webm`.
fn is_webm(b: &[u8]) -> bool {
    b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        && b[..b.len().min(64)].windows(4).any(|w| w == b"webm")
}

/// Text whose first element is `<svg` (after an optional BOM, XML declaration, comments and
/// doctype). Binary data and HTML are not SVG.
fn is_svg(b: &[u8]) -> bool {
    let head = &b[..b.len().min(4096)];
    let Ok(text) = std::str::from_utf8(head).or_else(|e| {
        // A multi-byte character cut at the 4 KiB boundary.
        std::str::from_utf8(&head[..e.valid_up_to()])
    }) else {
        return false;
    };
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("<?") {
            let Some(end) = r.find("?>") else {
                return false;
            };
            rest = r[end + 2..].trim_start();
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else {
                return false;
            };
            rest = r[end + 3..].trim_start();
        } else if let Some(r) = rest.strip_prefix("<!DOCTYPE") {
            let Some(end) = r.find('>') else {
                return false;
            };
            rest = r[end + 1..].trim_start();
        } else {
            return rest.starts_with("<svg")
                && rest[4..].starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/');
        }
    }
}

/// A QuickTime file (`.mov`, what iPhones record): refused with its own message (export as MP4).
pub fn is_quicktime(content_type: &str, head: &[u8]) -> bool {
    content_type.trim().eq_ignore_ascii_case("video/quicktime")
        || (head.len() >= 12 && &head[4..8] == b"ftyp" && &head[8..12] == b"qt  ")
}

/// The allowed format announced as `content_type` (aliases included).
pub fn kind_for(content_type: &str) -> Option<&'static FileKind> {
    let normalized = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let canonical = ALIASES
        .iter()
        .find(|(alias, _)| *alias == normalized)
        .map_or(normalized.as_str(), |(_, c)| c);
    ALLOWED.iter().find(|k| k.content_type == canonical)
}

/// The real format of a file, from its first bytes.
pub fn sniff(head: &[u8]) -> Option<&'static FileKind> {
    ALLOWED.iter().find(|k| k.matches(head))
}

/// Why a file is refused before it is stored.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The announced type is not allowed.
    UnsupportedType,
    /// The bytes are not an allowed format, or not the announced one.
    Mismatch,
    QuickTime,
}

impl Refusal {
    /// Shown in the admin (French, like the rest of the back office).
    pub fn message(&self) -> &'static str {
        match self {
            Self::UnsupportedType | Self::Mismatch => {
                "Format non pris en charge. Exportez en JPEG ou PNG (photos), MP4 (vidéos) ou PDF (documents)."
            }
            Self::QuickTime => {
                "Les vidéos QuickTime (.mov) ne sont pas acceptées : exportez la vidéo en MP4 (H.264)."
            }
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedType => "unsupported_type",
            Self::Mismatch => "content_mismatch",
            Self::QuickTime => "video_mov",
        }
    }
}

/// Checks a file against the allow-list: the real type comes from the bytes. An announced type
/// that is empty or generic (`application/octet-stream`, what some browsers send for HEIC) is
/// replaced by the sniffed one; an allowed announced type must match the bytes.
pub fn check(declared: &str, filename: &str, head: &[u8]) -> Result<&'static FileKind, Refusal> {
    if filename.to_ascii_lowercase().ends_with(".mov") || is_quicktime(declared, head) {
        return Err(Refusal::QuickTime);
    }
    let sniffed = sniff(head).ok_or(Refusal::Mismatch)?;
    let generic = declared.trim().is_empty()
        || declared
            .trim()
            .eq_ignore_ascii_case("application/octet-stream");
    if generic {
        return Ok(sniffed);
    }
    let announced = kind_for(declared).ok_or(Refusal::UnsupportedType)?;
    if !std::ptr::eq(announced, sniffed) {
        return Err(Refusal::Mismatch);
    }
    Ok(sniffed)
}

pub fn allowed_content_types() -> Vec<&'static str> {
    ALLOWED.iter().map(|k| k.content_type).collect()
}

// ---- Object keys: never derived from user input (no traversal, no collisions, no leak) -------

/// `media/<yyyy>/<mm>/<id>/v<version>`: every object of one version of an asset.
pub fn version_prefix(id: Uuid, created_at: DateTime<Utc>, version: i32) -> String {
    format!(
        "media/{:04}/{:02}/{id}/v{version}",
        created_at.year(),
        created_at.month()
    )
}

/// The cleaned master: `.../v<version>/original.<ext>`.
pub fn original_key(id: Uuid, created_at: DateTime<Utc>, version: i32, extension: &str) -> String {
    format!(
        "{}/original.{extension}",
        version_prefix(id, created_at, version)
    )
}

/// A generated file: `.../v<version>/<name>.<ext>` (`w960.avif`, `og.jpg`, `square.webp`).
pub fn variant_key(
    id: Uuid,
    created_at: DateTime<Utc>,
    version: i32,
    name: &str,
    extension: &str,
) -> String {
    format!(
        "{}/{name}.{extension}",
        version_prefix(id, created_at, version)
    )
}

/// Where an upload waits for the worker (private; deleted once processed, and by the bucket's
/// lifecycle rule after one day).
pub fn tmp_key(id: Uuid, version: i32) -> String {
    format!("tmp/uploads/{id}/v{version}")
}

/// Keeps a display-safe version of the client filename (stored for the admin UI and
/// `Content-Disposition` on download).
pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>' | '|' | '*' | '?' | ':'))
        .collect::<String>()
        .trim()
        .chars()
        .take(200)
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "file".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0\0\x10JFIF\0";

    #[test]
    fn allowlist_is_case_insensitive_and_strict() {
        assert!(kind_for("IMAGE/JPEG").is_some());
        assert_eq!(kind_for("image/jpg").unwrap().content_type, "image/jpeg");
        assert_eq!(kind_for("image/heif").unwrap().content_type, "image/heic");
        assert!(kind_for("image/svg+xml").is_some());
        assert!(kind_for("text/html").is_none());
        assert!(kind_for("image/tiff").is_none());
    }

    #[test]
    fn magic_bytes_are_verified() {
        let png = kind_for("image/png").unwrap();
        assert!(png.matches(PNG));
        assert!(!png.matches(b"<html><script>"));
        let webp = kind_for("image/webp").unwrap();
        assert!(webp.matches(b"RIFF\x24\0\0\0WEBPVP8 "));
        assert!(!webp.matches(b"RIFF"));
        let avif = kind_for("image/avif").unwrap();
        assert!(avif.matches(b"\0\0\0\x1cftypavif\0\0\0\0"));
        let pdf = kind_for("application/pdf").unwrap();
        assert!(pdf.matches(b"%PDF-1.7\n"));
        assert_eq!(sniff(b"GIF89a\x01\0").unwrap().content_type, "image/gif");
    }

    #[test]
    fn heif_files_are_told_apart() {
        assert_eq!(
            sniff(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic")
                .unwrap()
                .content_type,
            "image/heic"
        );
        // Generic brand: the compatible brands decide.
        assert_eq!(
            sniff(b"\0\0\0\x1cftypmif1\0\0\0\0mif1avifmiaf")
                .unwrap()
                .content_type,
            "image/avif"
        );
        assert_eq!(
            sniff(b"\0\0\0\x18ftypmif1\0\0\0\0mif1heic")
                .unwrap()
                .content_type,
            "image/heic"
        );
        assert_eq!(kind_for("image/heic").unwrap().master().extension, "jpg");
    }

    #[test]
    fn svg_is_recognised_only_as_svg() {
        assert!(is_svg(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"));
        assert!(is_svg(
            b"\xef\xbb\xbf<?xml version=\"1.0\"?>\n<!-- logo -->\n<!DOCTYPE svg>\n<svg viewBox=\"0 0 1 1\"></svg>"
        ));
        assert!(!is_svg(b"<html><svg></svg></html>"));
        assert!(!is_svg(b"<svgx>"));
        assert!(!is_svg(PNG));
    }

    #[test]
    fn the_real_type_comes_from_the_bytes() {
        // A PNG renamed .pdf and announced as a PDF.
        assert_eq!(
            check("application/pdf", "menu.pdf", PNG).unwrap_err(),
            Refusal::Mismatch
        );
        // An HTML page announced as a JPEG.
        assert_eq!(
            check(
                "image/jpeg",
                "photo.jpg",
                b"<!doctype html><script>alert(1)</script>"
            )
            .unwrap_err(),
            Refusal::Mismatch
        );
        // Unknown announced type.
        assert_eq!(
            check("image/tiff", "scan.tif", b"II*\0").unwrap_err(),
            Refusal::Mismatch
        );
        assert_eq!(
            check("image/tiff", "scan.jpg", JPEG).unwrap_err(),
            Refusal::UnsupportedType
        );
        // No or a generic announced type: the bytes decide.
        assert_eq!(
            check("", "IMG_0001.HEIC", b"\0\0\0\x18ftypheic\0\0\0\0mif1heic")
                .unwrap()
                .content_type,
            "image/heic"
        );
        assert_eq!(
            check("application/octet-stream", "a.jpg", JPEG)
                .unwrap()
                .content_type,
            "image/jpeg"
        );
        assert_eq!(
            check("image/jpeg", "a.jpg", JPEG).unwrap().class,
            Class::Image
        );
    }

    #[test]
    fn videos_are_mp4_or_webm_never_quicktime() {
        let mp4 = kind_for("video/mp4").unwrap();
        assert!(mp4.is_video());
        assert!(mp4.matches(b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41"));
        assert!(mp4.matches(b"\0\0\0\x18ftypmp42\0\0\0\0"));
        assert!(
            !mp4.matches(b"\0\0\0\x14ftypqt  \0\0\0\0"),
            "a .mov is not an MP4"
        );
        assert!(
            !mp4.matches(b"\0\0\0\x1cftypavif\0\0\0\0"),
            "an AVIF image is not an MP4"
        );
        assert!(!mp4.matches(b"<html>"));
        let webm = kind_for("video/webm").unwrap();
        assert!(webm.matches(
            b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\xf7\x81\x01\x42\x82\x84webm\x42\x87"
        ));
        assert!(
            !webm.matches(b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x88matroska"),
            "plain MKV is not WebM"
        );
        assert!(is_quicktime("video/quicktime", b""));
        assert!(is_quicktime("video/mp4", b"\0\0\0\x14ftypqt  \0\0\0\0"));
        assert!(!is_quicktime("video/mp4", b"\0\0\0\x18ftypmp42\0\0\0\0"));
        assert!(kind_for("video/quicktime").is_none());
        assert_eq!(
            check("video/mp4", "clip.MOV", b"\0\0\0\x18ftypmp42").unwrap_err(),
            Refusal::QuickTime
        );
    }

    #[test]
    fn object_keys_hold_the_version_and_no_user_input() {
        let id = Uuid::nil();
        let at = Utc.with_ymd_and_hms(2026, 3, 9, 0, 0, 0).unwrap();
        assert_eq!(
            original_key(id, at, 1, "jpg"),
            "media/2026/03/00000000-0000-0000-0000-000000000000/v1/original.jpg"
        );
        assert_eq!(
            variant_key(id, at, 3, "w960", "avif"),
            "media/2026/03/00000000-0000-0000-0000-000000000000/v3/w960.avif"
        );
        assert_eq!(
            tmp_key(id, 2),
            "tmp/uploads/00000000-0000-0000-0000-000000000000/v2"
        );
    }

    #[test]
    fn filenames_are_sanitized() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("C:\\Users\\me\\photo dune.JPG"),
            "photo dune.JPG"
        );
        assert_eq!(sanitize_filename("a\"b<c>.png"), "abc.png");
        assert_eq!(sanitize_filename("..."), "file");
        assert_eq!(sanitize_filename(""), "file");
        assert_eq!(sanitize_filename(&"x".repeat(500)).len(), 200);
    }
}
