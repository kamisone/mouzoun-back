//! What the media worker does with one file: read its real type, clean it, measure it and
//! generate its variants ([`super::variants`]). No storage or database here: bytes in, files and
//! facts out, so it is tested without a bucket.

pub mod raster;
pub mod svg;
pub mod tools;

use chrono::{DateTime, Utc};

use self::{
    raster::{Generated, Wanted},
    tools::Tools,
};
use super::policy::{Class, FileKind};

#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// The file itself is refused: the French message is shown in the admin, retrying is useless.
    #[error("{0}")]
    Rejected(String),
    /// A tool refused the file (corrupt, unsupported variant of the format).
    #[error("{0}")]
    ToolRejected(String),
    /// Something went wrong on our side (encoder, tool crash, timeout): worth a retry.
    #[error("{0}")]
    Failed(String),
}

impl ProcessError {
    pub fn unreadable() -> Self {
        Self::Rejected(
            "Fichier illisible ou endommagé. Exportez-le à nouveau en JPEG ou PNG.".into(),
        )
    }

    pub fn encode(e: impl std::fmt::Display) -> Self {
        Self::Failed(format!("encoder: {e}"))
    }

    /// Retrying cannot help.
    pub fn is_permanent(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }

    /// Stored in `media_assets.processing_error` (shown in the admin).
    pub fn admin_message(&self) -> String {
        match self {
            Self::Rejected(m) => m.clone(),
            Self::ToolRejected(_) => {
                "Fichier illisible ou d'un format non pris en charge. Exportez-le à nouveau (JPEG, PNG, MP4 H.264 ou PDF).".into()
            }
            Self::Failed(_) => "Le traitement a échoué. Réessayez dans quelques minutes.".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A new upload or a regeneration: master, facts and every variant.
    Full,
    /// The focal point moved: only the focal-point crops (`og`, `square`).
    CropsOnly,
}

pub struct Input<'a> {
    pub bytes: &'a [u8],
    pub kind: &'static FileKind,
    /// `(x, y)` in 0–1.
    pub focal: (f64, f64),
    pub max_megapixels: u64,
    pub mode: Mode,
}

/// The cleaned file stored as the asset's original.
pub struct Master {
    pub bytes: Vec<u8>,
    pub kind: &'static FileKind,
}

#[derive(Default)]
pub struct Output {
    pub master: Option<Master>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<f64>,
    pub page_count: Option<u32>,
    pub has_alpha: Option<bool>,
    pub is_animated: Option<bool>,
    pub dominant_color: Option<String>,
    pub blurhash: Option<String>,
    pub taken_at: Option<DateTime<Utc>>,
    pub camera: Option<String>,
    pub files: Vec<Generated>,
}

impl Output {
    fn measure(&mut self, image: &image::DynamicImage) {
        let facts = raster::facts(image);
        self.width.get_or_insert(facts.width);
        self.height.get_or_insert(facts.height);
        self.has_alpha = Some(facts.has_alpha);
        self.dominant_color = Some(facts.dominant_color);
        self.blurhash = facts.blurhash;
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ProcessError> + Send + 'static,
) -> Result<T, ProcessError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ProcessError::Failed(format!("worker thread: {e}")))?
}

pub async fn run(input: Input<'_>, tools: &Tools) -> Result<Output, ProcessError> {
    let kind = input.kind;
    let focal = input.focal;
    let max_mp = input.max_megapixels;
    let crops_only = input.mode == Mode::CropsOnly;
    match kind.class {
        Class::Image => {
            let heif = matches!(kind.content_type, "image/heic" | "image/avif");
            let (decodable, exif) = if heif {
                let dir = tempdir()?;
                let src = dir.path().join(format!("source.{}", kind.extension));
                write(&src, input.bytes).await?;
                let png = tools::heif_to_png(tools, &src, dir.path()).await?;
                (png, Some(raster::exif_facts(input.bytes)))
            } else {
                (input.bytes.to_vec(), None)
            };
            let original = input.bytes.to_vec();
            blocking(move || {
                let decoded = raster::decode(&decodable, max_mp)?;
                let mut out = Output::default();
                if crops_only {
                    out.files = raster::generate(&decoded.image, focal, Wanted::CROPS_ONLY)?;
                    return Ok(out);
                }
                out.measure(&decoded.image);
                out.is_animated = Some(decoded.animated);
                (out.taken_at, out.camera) = match exif {
                    Some(facts) => facts,
                    None => (decoded.taken_at, decoded.camera.clone()),
                };
                let master_kind = kind.master();
                // Animated GIF/WebP keep their frames: the original is served as it is.
                let master_bytes = if decoded.animated {
                    original
                } else {
                    raster::master(&decoded.image, master_kind.content_type)?
                };
                out.master = Some(Master {
                    bytes: master_bytes,
                    kind: master_kind,
                });
                let wanted = Wanted {
                    poster: decoded.animated,
                    ..Wanted::ALL
                };
                out.files = raster::generate(&decoded.image, focal, wanted)?;
                Ok(out)
            })
            .await
        }
        Class::Svg => {
            let bytes = input.bytes.to_vec();
            blocking(move || {
                let clean = svg::sanitize(&bytes)
                    .map_err(|_| ProcessError::Rejected("Ce fichier SVG est invalide.".into()))?;
                let mut out = Output {
                    width: clean.width,
                    height: clean.height,
                    has_alpha: Some(true),
                    is_animated: Some(false),
                    ..Output::default()
                };
                if let Some(image) = render_svg(clean.markup.as_bytes()) {
                    let wanted = if crops_only {
                        Wanted::CROPS_ONLY
                    } else {
                        Wanted {
                            responsive: false,
                            email: true,
                            crops: true,
                            poster: false,
                        }
                    };
                    if !crops_only {
                        let facts = raster::facts(&image);
                        out.dominant_color = Some(facts.dominant_color);
                        out.blurhash = facts.blurhash;
                    }
                    out.files = raster::generate(&image, focal, wanted)?;
                }
                if !crops_only {
                    out.master = Some(Master {
                        bytes: clean.markup.into_bytes(),
                        kind,
                    });
                }
                Ok(out)
            })
            .await
        }
        Class::Video => {
            let dir = tempdir()?;
            let src = dir.path().join(format!("source.{}", kind.extension));
            write(&src, input.bytes).await?;
            let info = tools::probe(tools, &src).await?;
            tools::check_codecs(kind.content_type, &info)?;
            let poster = tools::poster_frame(tools, &src, info.duration, dir.path()).await?;
            let master = tools::strip_video(tools, &src, kind.content_type, dir.path()).await?;
            let mut out = blocking(move || {
                let decoded = raster::decode(&poster, max_mp)?;
                let mut out = Output::default();
                out.measure(&decoded.image);
                out.files = raster::generate(
                    &decoded.image,
                    focal,
                    Wanted {
                        poster: true,
                        ..Wanted::ALL
                    },
                )?;
                Ok(out)
            })
            .await?;
            out.width = Some(info.width);
            out.height = Some(info.height);
            out.duration = Some(info.duration);
            out.has_alpha = Some(false);
            out.is_animated = Some(false);
            out.master = Some(Master {
                bytes: master,
                kind,
            });
            Ok(out)
        }
        Class::Document => {
            let dir = tempdir()?;
            let src = dir.path().join("source.pdf");
            write(&src, input.bytes).await?;
            let (pages, thumbnail) = tools::pdf(tools, &src, dir.path()).await?;
            let original = input.bytes.to_vec();
            blocking(move || {
                let mut out = Output {
                    page_count: pages,
                    has_alpha: Some(false),
                    is_animated: Some(false),
                    ..Output::default()
                };
                if let Some(page) = thumbnail {
                    let decoded = raster::decode(&page, max_mp)?;
                    out.dominant_color = Some(raster::facts(&decoded.image).dominant_color);
                    out.files = raster::generate(
                        &decoded.image,
                        focal,
                        Wanted {
                            responsive: false,
                            email: false,
                            crops: true,
                            poster: true,
                        },
                    )?;
                }
                // The PDF itself is stored unchanged.
                out.master = Some(Master {
                    bytes: original,
                    kind,
                });
                Ok(out)
            })
            .await
        }
    }
}

/// The sanitized SVG drawn at 800 px wide at most (text needs fonts the worker does not have:
/// it is left out of the thumbnails only, the SVG file keeps it).
fn render_svg(markup: &[u8]) -> Option<image::DynamicImage> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(markup, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = (800.0 / size.width().max(size.height())).min(4.0);
    let (w, h) = (
        (size.width() * scale).ceil().max(1.0) as u32,
        (size.height() * scale).ceil().max(1.0) as u32,
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap.encode_png().ok()?;
    image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()
}

fn tempdir() -> Result<tempfile::TempDir, ProcessError> {
    tempfile::Builder::new()
        .prefix("mouzoun-media-")
        .tempdir()
        .map_err(|e| ProcessError::Failed(format!("temp dir: {e}")))
}

async fn write(path: &std::path::Path, bytes: &[u8]) -> Result<(), ProcessError> {
    tokio::fs::write(path, bytes)
        .await
        .map_err(|e| ProcessError::Failed(format!("temp file: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::media::policy::kind_for;

    #[tokio::test]
    async fn a_png_with_alpha_is_cleaned_measured_and_varied() {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(700, 400, |x, _| {
            image::Rgba([10, 120, 60, if x < 350 { 255 } else { 0 }])
        }));
        let png = raster::encode_png(&img).unwrap();
        let out = run(
            Input {
                bytes: &png,
                kind: kind_for("image/png").unwrap(),
                focal: (0.5, 0.5),
                max_megapixels: 50,
                mode: Mode::Full,
            },
            &Tools::default(),
        )
        .await
        .unwrap();
        assert_eq!((out.width, out.height), (Some(700), Some(400)));
        assert_eq!(out.has_alpha, Some(true));
        assert_eq!(out.is_animated, Some(false));
        assert_eq!(out.master.as_ref().unwrap().kind.content_type, "image/png");
        // 320, 640, 700 in AVIF and WebP, og, email, square.
        assert_eq!(out.files.len(), 9);
    }

    #[tokio::test]
    async fn heic_needs_its_tool_and_says_so_in_french() {
        let err = run(
            Input {
                bytes: b"\0\0\0\x18ftypheic\0\0\0\0mif1heic",
                kind: kind_for("image/heic").unwrap(),
                focal: (0.5, 0.5),
                max_megapixels: 50,
                mode: Mode::Full,
            },
            &Tools::default(),
        )
        .await
        .err()
        .unwrap();
        assert!(err.is_permanent());
        assert!(err.admin_message().contains("n'est pas disponible"));
    }

    #[tokio::test]
    async fn an_svg_is_stored_sanitized_with_a_thumbnail() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100" onload="alert(1)"><script>x</script><rect width="200" height="100" fill="#a3461f"/></svg>"##;
        let out = run(
            Input {
                bytes: svg,
                kind: kind_for("image/svg+xml").unwrap(),
                focal: (0.5, 0.5),
                max_megapixels: 50,
                mode: Mode::Full,
            },
            &Tools::default(),
        )
        .await
        .unwrap();
        let master = String::from_utf8(out.master.unwrap().bytes).unwrap();
        assert!(!master.contains("script") && !master.contains("onload"));
        assert_eq!((out.width, out.height), (Some(200), Some(100)));
        assert!(out.files.iter().any(|f| f.slot == raster::Slot::Square));
        assert_eq!(out.dominant_color.as_deref(), Some("#a3461f"));
    }
}
