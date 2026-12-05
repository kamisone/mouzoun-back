//! Command-line tools of the media worker image (Debian slim): libheif (`heif-dec` or
//! `heif-convert`) for HEIC/AVIF uploads, `ffprobe`/`ffmpeg` for videos, `pdfinfo`/`pdftoppm`
//! (poppler) for PDFs. Looked up on `PATH` at start; a missing tool fails only the files that
//! need it, with a French message. The API image has none of them and never calls them.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::Value;
use tokio::process::Command;

use super::ProcessError;

/// Longest a tool may run on one file.
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default)]
pub struct Tools {
    pub heif: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub pdfinfo: Option<PathBuf>,
    pub pdftoppm: Option<PathBuf>,
}

impl Tools {
    pub fn discover() -> Self {
        Self {
            heif: find("heif-dec").or_else(|| find("heif-convert")),
            ffmpeg: find("ffmpeg"),
            ffprobe: find("ffprobe"),
            pdfinfo: find("pdfinfo"),
            pdftoppm: find("pdftoppm"),
        }
    }

    /// For the logs at start.
    pub fn summary(&self) -> String {
        let has = |t: &Option<PathBuf>| if t.is_some() { "yes" } else { "no" };
        format!(
            "heif={} ffmpeg={} ffprobe={} pdfinfo={} pdftoppm={}",
            has(&self.heif),
            has(&self.ffmpeg),
            has(&self.ffprobe),
            has(&self.pdfinfo),
            has(&self.pdftoppm)
        )
    }
}

fn find(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    })
}

async fn run(tool: &Path, args: &[&std::ffi::OsStr]) -> Result<Vec<u8>, ProcessError> {
    let child = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ProcessError::Failed(format!("{}: {e}", tool.display())))?;
    let output = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| ProcessError::Failed(format!("{}: timed out", tool.display())))?
        .map_err(|e| ProcessError::Failed(format!("{}: {e}", tool.display())))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ProcessError::ToolRejected(format!(
            "{}: {}",
            tool.file_name().unwrap_or_default().to_string_lossy(),
            stderr.lines().last().unwrap_or_default()
        )));
    }
    Ok(output.stdout)
}

fn missing(what: &str) -> ProcessError {
    ProcessError::Rejected(format!(
        "Le traitement des fichiers {what} n'est pas disponible sur ce serveur. Exportez le fichier en JPEG ou PNG, ou contactez l'administrateur."
    ))
}

/// HEIC or AVIF → PNG (libheif applies the image's rotation itself).
pub async fn heif_to_png(tools: &Tools, input: &Path, dir: &Path) -> Result<Vec<u8>, ProcessError> {
    let tool = tools.heif.as_deref().ok_or_else(|| missing("HEIC/AVIF"))?;
    let out = dir.join("decoded.png");
    let is_dec = tool.file_name().is_some_and(|n| n == "heif-dec");
    if is_dec {
        run(tool, &[input.as_os_str(), "-o".as_ref(), out.as_os_str()]).await?;
    } else {
        run(tool, &[input.as_os_str(), out.as_os_str()]).await?;
    }
    tokio::fs::read(&out)
        .await
        .map_err(|_| ProcessError::Rejected("Ce fichier HEIC/AVIF est illisible.".into()))
}

/// What `ffprobe` says about a video.
#[derive(Debug, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
}

pub async fn probe(tools: &Tools, input: &Path) -> Result<VideoInfo, ProcessError> {
    let tool = tools.ffprobe.as_deref().ok_or_else(|| missing("vidéo"))?;
    let out = run(
        tool,
        &[
            "-v".as_ref(),
            "error".as_ref(),
            "-print_format".as_ref(),
            "json".as_ref(),
            "-show_format".as_ref(),
            "-show_streams".as_ref(),
            input.as_os_str(),
        ],
    )
    .await
    .map_err(|_| ProcessError::Rejected("Cette vidéo est illisible.".into()))?;
    parse_probe(&out)
}

pub fn parse_probe(json: &[u8]) -> Result<VideoInfo, ProcessError> {
    let v: Value = serde_json::from_slice(json)
        .map_err(|_| ProcessError::Rejected("Cette vidéo est illisible.".into()))?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video")
        .ok_or_else(|| ProcessError::Rejected("Ce fichier ne contient pas de vidéo.".into()))?;
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let num = |v: &Value| -> Option<f64> {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    };
    // Phones store portrait videos as landscape plus a rotation.
    let rotation = video["side_data_list"]
        .as_array()
        .and_then(|l| l.iter().find_map(|d| num(&d["rotation"])))
        .or_else(|| num(&video["tags"]["rotate"]))
        .unwrap_or(0.0);
    let (mut w, mut h) = (
        num(&video["width"]).unwrap_or(0.0) as u32,
        num(&video["height"]).unwrap_or(0.0) as u32,
    );
    if (rotation.abs() - 90.0).abs() < 1.0 || (rotation.abs() - 270.0).abs() < 1.0 {
        std::mem::swap(&mut w, &mut h);
    }
    Ok(VideoInfo {
        width: w,
        height: h,
        duration: num(&v["format"]["duration"])
            .or_else(|| num(&video["duration"]))
            .unwrap_or(0.0),
        video_codec: video["codec_name"].as_str().unwrap_or_default().to_string(),
        audio_codec: audio
            .and_then(|a| a["codec_name"].as_str())
            .map(str::to_string),
    })
}

/// Only what browsers play everywhere: MP4 = H.264 (+ AAC), WebM = VP9 (+ Opus/Vorbis).
pub fn check_codecs(content_type: &str, info: &VideoInfo) -> Result<(), ProcessError> {
    let (video_ok, audio_ok) = match content_type {
        "video/mp4" => (
            info.video_codec == "h264",
            info.audio_codec.as_deref().is_none_or(|a| a == "aac"),
        ),
        "video/webm" => (
            info.video_codec == "vp9",
            info.audio_codec
                .as_deref()
                .is_none_or(|a| a == "opus" || a == "vorbis"),
        ),
        _ => (false, false),
    };
    if !video_ok || !audio_ok {
        return Err(ProcessError::Rejected(format!(
            "Codec vidéo non pris en charge ({}{}). Exportez la vidéo en MP4 H.264 avec un son AAC.",
            info.video_codec,
            info.audio_codec
                .as_deref()
                .map(|a| format!(", son {a}"))
                .unwrap_or_default()
        )));
    }
    Ok(())
}

/// The frame at 1 s (the first one for shorter videos), as PNG.
pub async fn poster_frame(
    tools: &Tools,
    input: &Path,
    duration: f64,
    dir: &Path,
) -> Result<Vec<u8>, ProcessError> {
    let tool = tools.ffmpeg.as_deref().ok_or_else(|| missing("vidéo"))?;
    let out = dir.join("poster.png");
    let at = if duration > 1.5 { "1" } else { "0" };
    run(
        tool,
        &[
            "-v".as_ref(),
            "error".as_ref(),
            "-ss".as_ref(),
            at.as_ref(),
            "-i".as_ref(),
            input.as_os_str(),
            "-frames:v".as_ref(),
            "1".as_ref(),
            "-y".as_ref(),
            out.as_os_str(),
        ],
    )
    .await?;
    tokio::fs::read(&out)
        .await
        .map_err(|e| ProcessError::Failed(format!("poster: {e}")))
}

/// Same streams, no re-encoding, without the file's metadata (phones store the place where the
/// video was shot); MP4s are rewritten with the index first so playback starts at once.
pub async fn strip_video(
    tools: &Tools,
    input: &Path,
    content_type: &str,
    dir: &Path,
) -> Result<Vec<u8>, ProcessError> {
    let tool = tools.ffmpeg.as_deref().ok_or_else(|| missing("vidéo"))?;
    let mp4 = content_type == "video/mp4";
    let out = dir.join(if mp4 { "clean.mp4" } else { "clean.webm" });
    let mut args: Vec<&std::ffi::OsStr> = vec![
        "-v".as_ref(),
        "error".as_ref(),
        "-i".as_ref(),
        input.as_os_str(),
        "-map".as_ref(),
        "0:v:0".as_ref(),
        "-map".as_ref(),
        "0:a?".as_ref(),
        "-c".as_ref(),
        "copy".as_ref(),
        "-map_metadata".as_ref(),
        "-1".as_ref(),
        "-map_chapters".as_ref(),
        "-1".as_ref(),
    ];
    if mp4 {
        args.extend([OsStr::new("-movflags"), OsStr::new("+faststart")]);
    }
    args.extend([OsStr::new("-y"), out.as_os_str()]);
    run(tool, &args).await?;
    tokio::fs::read(&out)
        .await
        .map_err(|e| ProcessError::Failed(format!("video: {e}")))
}

/// Page count and the first page as PNG (1600 px on its longest side); no thumbnail without
/// poppler (the admin shows a document icon).
pub async fn pdf(
    tools: &Tools,
    input: &Path,
    dir: &Path,
) -> Result<(Option<u32>, Option<Vec<u8>>), ProcessError> {
    let pages = match tools.pdfinfo.as_deref() {
        Some(tool) => {
            let out = run(tool, &[input.as_os_str()])
                .await
                .map_err(|_| ProcessError::Rejected("Ce PDF est illisible ou protégé.".into()))?;
            String::from_utf8_lossy(&out).lines().find_map(|l| {
                l.strip_prefix("Pages:")
                    .and_then(|n| n.trim().parse::<u32>().ok())
            })
        }
        None => None,
    };
    let thumbnail = match tools.pdftoppm.as_deref() {
        Some(tool) => {
            let prefix = dir.join("page");
            run(
                tool,
                &[
                    "-png".as_ref(),
                    "-f".as_ref(),
                    "1".as_ref(),
                    "-l".as_ref(),
                    "1".as_ref(),
                    "-scale-to".as_ref(),
                    "1600".as_ref(),
                    "-singlefile".as_ref(),
                    input.as_os_str(),
                    prefix.as_os_str(),
                ],
            )
            .await
            .ok();
            tokio::fs::read(dir.join("page.png")).await.ok()
        }
        None => None,
    };
    Ok((pages, thumbnail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_output_is_read_with_rotation() {
        let json = br#"{"streams":[
            {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
             "side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
            {"codec_type":"audio","codec_name":"aac"}],
            "format":{"duration":"12.480000"}}"#;
        let info = parse_probe(json).unwrap();
        assert_eq!((info.width, info.height), (1080, 1920));
        assert!((info.duration - 12.48).abs() < 0.001);
        assert!(check_codecs("video/mp4", &info).is_ok());
        let hevc = VideoInfo {
            video_codec: "hevc".into(),
            ..info
        };
        let err = check_codecs("video/mp4", &hevc).unwrap_err();
        assert!(matches!(err, ProcessError::Rejected(m) if m.contains("hevc")));
        let webm = VideoInfo {
            width: 1,
            height: 1,
            duration: 1.0,
            video_codec: "vp9".into(),
            audio_codec: Some("opus".into()),
        };
        assert!(check_codecs("video/webm", &webm).is_ok());
        assert!(parse_probe(br#"{"streams":[{"codec_type":"audio"}]}"#).is_err());
    }
}
