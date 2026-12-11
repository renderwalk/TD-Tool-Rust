use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

use image::imageops::FilterType;
use regex::Regex;
use serde::Deserialize;
use thiserror::Error;

use crate::renamer::natural_cmp;
use crate::transcoder::{detect_ffmpeg_executable, is_image_file, is_video_file};

#[derive(Debug, Error)]
pub enum ViewerError {
    #[error("File or directory does not exist: {0}")]
    NotFound(PathBuf),
    #[error("No supported video or image files found at: {0}")]
    NoMediaFound(PathBuf),
    #[error("FFmpeg is required to play video files. Install FFmpeg or set its path in the Transcoder tab.")]
    MissingFfmpeg,
    #[error("Failed to inspect video metadata: {0}")]
    ProbeFailed(String),
    #[error("Failed to decode frame {frame}: {message}")]
    DecodeFailed { frame: usize, message: String },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image decode error: {0}")]
    Image(#[from] image::ImageError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewScale {
    Fast720p,
    Fit1080p,
    FullRes,
}

impl PreviewScale {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Fast720p => "720p Fast",
            Self::Fit1080p => "1080p",
            Self::FullRes => "Full Res",
        }
    }

    pub fn max_width(&self) -> Option<u32> {
        match self {
            Self::Fast720p => Some(1280),
            Self::Fit1080p => Some(1920),
            Self::FullRes => None,
        }
    }

    pub const ALL: [PreviewScale; 3] = [Self::Fast720p, Self::Fit1080p, Self::FullRes];
}

#[derive(Debug, Clone)]
pub struct SequenceFrame {
    pub frame_number: i64,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub enum MediaKind {
    Video {
        path: PathBuf,
        codec: String,
        native_fps: f64,
        duration_secs: f64,
    },
    ImageSequence {
        directory: PathBuf,
        pattern_label: String,
        frames: Vec<SequenceFrame>,
    },
}

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub title: String,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub frame_count: usize,
    pub fps: f64,
}

impl MediaInfo {
    pub fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::Video { .. })
    }

    pub fn codec_label(&self) -> String {
        match &self.kind {
            MediaKind::Video { codec, .. } => format_codec_name(codec),
            MediaKind::ImageSequence { frames, .. } => {
                let ext = frames
                    .first()
                    .and_then(|f| f.path.extension())
                    .map(|e| e.to_string_lossy().to_uppercase())
                    .unwrap_or_else(|| "IMG".into());
                if frames.len() == 1 {
                    format!("{ext} Still")
                } else {
                    format!("{ext} Sequence")
                }
            }
        }
    }

    /// Display frame number (e.g., actual sequence frame `1001` or 1-based video frame).
    pub fn display_frame_number(&self, index: usize) -> i64 {
        match &self.kind {
            MediaKind::ImageSequence { frames, .. } => frames
                .get(index)
                .map(|f| f.frame_number)
                .unwrap_or((index + 1) as i64),
            MediaKind::Video { .. } => (index + 1) as i64,
        }
    }

    pub fn first_display_frame(&self) -> i64 {
        self.display_frame_number(0)
    }

    pub fn last_display_frame(&self) -> i64 {
        if self.frame_count == 0 {
            0
        } else {
            self.display_frame_number(self.frame_count - 1)
        }
    }
}

/// Decoded frame in BGRA pixel layout ready for GPUI's `RenderImage`.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub const FPS_PRESETS: &[(&str, f64)] = &[
    ("12", 12.0),
    ("23.976", 24000.0 / 1001.0),
    ("24", 24.0),
    ("25", 25.0),
    ("29.97", 30000.0 / 1001.0),
    ("30", 30.0),
    ("48", 48.0),
    ("60", 60.0),
];

pub fn format_codec_name(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "prores" => "Apple ProRes".into(),
        "h264" => "H.264 / AVC".into(),
        "hevc" | "h265" => "H.265 / HEVC".into(),
        "dnxhd" => "DNxHD / DNxHR".into(),
        "vp9" => "VP9".into(),
        "av1" => "AV1".into(),
        "mjpeg" => "Motion JPEG".into(),
        "" => "Video".into(),
        other => other.to_uppercase(),
    }
}

/// Compute aspect-ratio-preserving even preview dimensions.
pub fn compute_preview_dimensions(src_w: u32, src_h: u32, scale: PreviewScale) -> (u32, u32) {
    let w = src_w.max(2);
    let h = src_h.max(2);
    let Some(max_w) = scale.max_width() else {
        return (w, h);
    };
    if w <= max_w {
        return (w, h);
    }
    let ratio = max_w as f64 / w as f64;
    let new_w = ((w as f64 * ratio).round() as u32).max(2) & !1;
    let new_h = ((h as f64 * ratio).round() as u32).max(2) & !1;
    (new_w.max(2), new_h.max(2))
}

/// Format a 0-based frame index as SMPTE-style `HH:MM:SS:FF`.
pub fn format_timecode(frame_index: usize, fps: f64) -> String {
    let tb = fps.round().max(1.0) as u64;
    let total = frame_index as u64;
    let ff = total % tb;
    let total_secs = total / tb;
    let ss = total_secs % 60;
    let mm = (total_secs / 60) % 60;
    let hh = total_secs / 3600;
    format!("{hh:02}:{mm:02}:{ss:02}:{ff:02}")
}

/// Resolve `ffprobe` next to a configured `ffmpeg` binary or on PATH.
pub fn resolve_ffprobe_path(ffmpeg_hint: Option<&Path>) -> Option<PathBuf> {
    let probe_name = if cfg!(target_os = "windows") {
        "ffprobe.exe"
    } else {
        "ffprobe"
    };

    if let Some(ff) = ffmpeg_hint
        && let Some(dir) = ff.parent()
    {
        let sibling = dir.join(probe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }

    if let Some(detected_ff) = detect_ffmpeg_executable()
        && let Some(dir) = detected_ff.parent()
    {
        let sibling = dir.join(probe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(probe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn resolve_ffmpeg_path(ffmpeg_hint: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = ffmpeg_hint
        && !p.as_os_str().is_empty()
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    detect_ffmpeg_executable()
}

fn parse_fraction(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if let Some((num, den)) = trimmed.split_once('/') {
        let n: f64 = num.trim().parse().ok()?;
        let d: f64 = den.trim().parse().ok()?;
        if d > 0.0 && n > 0.0 {
            return Some(n / d);
        }
        None
    } else {
        let v: f64 = trimmed.parse().ok()?;
        if v > 0.0 { Some(v) } else { None }
    }
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    width: Option<u32>,
    height: Option<u32>,
    codec_name: Option<String>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    nb_frames: Option<String>,
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

pub fn parse_ffprobe_json(path: &Path, json: &str) -> Result<MediaInfo, ViewerError> {
    let parsed: FfprobeOutput =
        serde_json::from_str(json).map_err(|e| ViewerError::ProbeFailed(e.to_string()))?;
    let stream = parsed
        .streams
        .into_iter()
        .next()
        .ok_or_else(|| ViewerError::ProbeFailed("No video stream found in file".into()))?;

    let width = stream.width.unwrap_or(1920).max(2);
    let height = stream.height.unwrap_or(1080).max(2);
    let codec = stream.codec_name.unwrap_or_else(|| "video".into());

    let fps = stream
        .avg_frame_rate
        .as_deref()
        .and_then(parse_fraction)
        .or_else(|| stream.r_frame_rate.as_deref().and_then(parse_fraction))
        .unwrap_or(24.0);

    let duration_secs = stream
        .duration
        .as_deref()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            parsed
                .format
                .as_ref()
                .and_then(|f| f.duration.as_deref())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let nb_frames = stream
        .nb_frames
        .as_deref()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            if duration_secs > 0.0 {
                (duration_secs * fps).round().max(1.0) as usize
            } else {
                1
            }
        });

    let title = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    Ok(MediaInfo {
        title,
        kind: MediaKind::Video {
            path: path.to_path_buf(),
            codec,
            native_fps: fps,
            duration_secs,
        },
        width,
        height,
        frame_count: nb_frames.max(1),
        fps,
    })
}

/// Probe a video file using `ffprobe` (or fallback to `ffmpeg -i` stderr parsing).
pub fn probe_video(path: &Path, ffmpeg_hint: Option<&Path>) -> Result<MediaInfo, ViewerError> {
    if !path.is_file() {
        return Err(ViewerError::NotFound(path.to_path_buf()));
    }
    let ffmpeg = resolve_ffmpeg_path(ffmpeg_hint).ok_or(ViewerError::MissingFfmpeg)?;

    if let Some(ffprobe) = resolve_ffprobe_path(Some(&ffmpeg)) {
        let output = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height,codec_name,avg_frame_rate,r_frame_rate,nb_frames,duration",
                "-show_entries",
                "format=duration",
                "-of",
                "json",
            ])
            .arg(path)
            .output()?;
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            return parse_ffprobe_json(path, &stdout);
        }
    }

    // Fallback: parse `ffmpeg -hide_banner -i <path>` stderr
    let output = Command::new(&ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(path)
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);

    let re_dim = Regex::new(r"Video:\s*([A-Za-z0-9_]+).*?(\d{2,5})x(\d{2,5})").unwrap();
    let re_fps = Regex::new(r"(\d+(?:\.\d+)?)\s*fps").unwrap();
    let re_dur = Regex::new(r"Duration:\s*(\d+):(\d+):(\d+(?:\.\d+)?)").unwrap();

    let (codec, width, height) = if let Some(c) = re_dim.captures(&stderr) {
        (
            c[1].to_string(),
            c[2].parse::<u32>().unwrap_or(1920),
            c[3].parse::<u32>().unwrap_or(1080),
        )
    } else {
        return Err(ViewerError::ProbeFailed(
            "Could not detect video stream dimensions".into(),
        ));
    };

    let fps = re_fps
        .captures(&stderr)
        .and_then(|c| c[1].parse::<f64>().ok())
        .unwrap_or(24.0);

    let duration_secs = re_dur
        .captures(&stderr)
        .map(|c| {
            let h: f64 = c[1].parse().unwrap_or(0.0);
            let m: f64 = c[2].parse().unwrap_or(0.0);
            let s: f64 = c[3].parse().unwrap_or(0.0);
            h * 3600.0 + m * 60.0 + s
        })
        .unwrap_or(0.0);

    let frame_count = if duration_secs > 0.0 {
        (duration_secs * fps).round().max(1.0) as usize
    } else {
        1
    };

    let title = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    Ok(MediaInfo {
        title,
        kind: MediaKind::Video {
            path: path.to_path_buf(),
            codec,
            native_fps: fps,
            duration_secs,
        },
        width,
        height,
        frame_count,
        fps,
    })
}

/// Parse a `file://` URL (from macOS `application:openURLs:`) or plain filesystem path.
pub fn parse_open_url_or_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("-psn_") {
        return None;
    }

    let decoded = if let Some(rest) = trimmed.strip_prefix("file://") {
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        percent_decode_utf8(path_part)
    } else {
        trimmed.to_string()
    };

    if decoded.is_empty() {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Load a video file, image sequence folder, or single frame (expanding to its full sequence).
pub fn open_media(
    path: &Path,
    default_seq_fps: f64,
    ffmpeg_hint: Option<&Path>,
) -> Result<MediaInfo, ViewerError> {
    if !path.exists() {
        return Err(ViewerError::NotFound(path.to_path_buf()));
    }

    if path.is_file() && is_video_file(path) {
        return probe_video(path, ffmpeg_hint);
    }

    load_image_sequence_from_path(path, default_seq_fps)
}

/// Load an image sequence from a directory or from any member frame file.
pub fn load_image_sequence_from_path(
    path: &Path,
    default_fps: f64,
) -> Result<MediaInfo, ViewerError> {
    let re = Regex::new(r"^(.*?)(\d+)\.([A-Za-z0-9]+)$").expect("valid sequence regex");

    let (dir, frames, pattern_label) = if path.is_file() {
        if !is_image_file(path) {
            return Err(ViewerError::NoMediaFound(path.to_path_buf()));
        }
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        if let Some(caps) = re.captures(&file_name) {
            let prefix = caps[1].to_string();
            let ext_lc = caps[3].to_lowercase();
            let ext_orig = caps[3].to_string();
            let padding = caps[2].len();

            let mut matched = Vec::new();
            for entry in fs::read_dir(parent)?.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                if let Some(c) = re.captures(&name)
                    && c[1] == prefix
                    && c[3].eq_ignore_ascii_case(&ext_lc)
                    && let Ok(num) = c[2].parse::<i64>()
                {
                    matched.push(SequenceFrame {
                        frame_number: num,
                        path: p,
                    });
                }
            }
            matched.sort_by_key(|f| f.frame_number);
            let hashes = "#".repeat(padding.max(1));
            let label = if matched.len() > 1 {
                format!("{prefix}{hashes}.{ext_orig}")
            } else {
                file_name
            };
            (parent.to_path_buf(), matched, label)
        } else {
            (
                parent.to_path_buf(),
                vec![SequenceFrame {
                    frame_number: 1,
                    path: path.to_path_buf(),
                }],
                file_name,
            )
        }
    } else {
        // Directory: gather all image files, preferring the largest numbered sequence if present
        let mut all_images: Vec<PathBuf> = fs::read_dir(path)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && !p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    && is_image_file(p)
            })
            .collect();

        if all_images.is_empty() {
            return Err(ViewerError::NoMediaFound(path.to_path_buf()));
        }
        all_images.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));

        // Group numbered sequences and pick the largest one if any has >= 2 frames
        let mut best_group: Vec<SequenceFrame> = Vec::new();
        let mut best_label = String::new();
        let mut groups: std::collections::BTreeMap<(String, String), (usize, String, Vec<SequenceFrame>)> =
            std::collections::BTreeMap::new();

        for img_path in &all_images {
            let name = img_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if let Some(c) = re.captures(&name)
                && let Ok(num) = c[2].parse::<i64>()
            {
                let prefix = c[1].to_string();
                let ext_orig = c[3].to_string();
                let ext_lc = ext_orig.to_lowercase();
                let entry = groups
                    .entry((prefix, ext_lc))
                    .or_insert_with(|| (c[2].len(), ext_orig, Vec::new()));
                entry.2.push(SequenceFrame {
                    frame_number: num,
                    path: img_path.clone(),
                });
            }
        }

        for ((prefix, _), (pad, ext, mut list)) in groups {
            if list.len() > best_group.len() && list.len() >= 2 {
                list.sort_by_key(|f| f.frame_number);
                let hashes = "#".repeat(pad.max(1));
                best_label = format!("{prefix}{hashes}.{ext}");
                best_group = list;
            }
        }

        if !best_group.is_empty() {
            (path.to_path_buf(), best_group, best_label)
        } else {
            let dir_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Images".into());
            let frames = all_images
                .into_iter()
                .enumerate()
                .map(|(i, p)| SequenceFrame {
                    frame_number: (i + 1) as i64,
                    path: p,
                })
                .collect();
            (path.to_path_buf(), frames, dir_name)
        }
    };

    if frames.is_empty() {
        return Err(ViewerError::NoMediaFound(path.to_path_buf()));
    }

    // Read image dimensions quickly without full decode when supported
    let (width, height) = image::image_dimensions(&frames[0].path)
        .or_else(|_| image::open(&frames[0].path).map(|im| (im.width(), im.height())))
        .unwrap_or((1920, 1080));

    let frame_count = frames.len();
    Ok(MediaInfo {
        title: pattern_label.clone(),
        kind: MediaKind::ImageSequence {
            directory: dir,
            pattern_label,
            frames,
        },
        width,
        height,
        frame_count,
        fps: default_fps.clamp(1.0, 240.0),
    })
}

/// Decode an image file into BGRA bytes (GPUI's native `RenderImage` layout).
pub fn decode_image_frame_bgra(
    path: &Path,
    index: usize,
    scale: PreviewScale,
) -> Result<DecodedFrame, ViewerError> {
    let img = image::open(path)?;
    let (tw, th) = compute_preview_dimensions(img.width(), img.height(), scale);
    let resized = if tw != img.width() || th != img.height() {
        img.resize_exact(tw, th, FilterType::Triangle)
    } else {
        img
    };
    let mut rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    // Convert RGBA -> BGRA in-place for GPUI RenderImage
    for px in rgba.pixels_mut() {
        px.0.swap(0, 2);
    }
    Ok(DecodedFrame {
        index,
        width: w,
        height: h,
        bgra: rgba.into_raw(),
    })
}

/// Decode a single video frame at `frame_index` via FFmpeg into raw BGRA bytes.
pub fn decode_video_frame_bgra(
    media: &MediaInfo,
    frame_index: usize,
    scale: PreviewScale,
    ffmpeg_hint: Option<&Path>,
) -> Result<DecodedFrame, ViewerError> {
    let MediaKind::Video {
        path, native_fps, ..
    } = &media.kind
    else {
        return Err(ViewerError::DecodeFailed {
            frame: frame_index,
            message: "Not a video media source".into(),
        });
    };

    let ffmpeg = resolve_ffmpeg_path(ffmpeg_hint).ok_or(ViewerError::MissingFfmpeg)?;
    let (pw, ph) = compute_preview_dimensions(media.width, media.height, scale);
    let timestamp = (frame_index as f64) / native_fps.max(1.0);
    let expected_bytes = (pw as usize) * (ph as usize) * 4;

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"])
        .args(["-ss", &format!("{timestamp:.6}")])
        .arg("-i")
        .arg(path)
        .args(["-frames:v", "1"]);

    if pw != media.width || ph != media.height {
        cmd.args(["-vf", &format!("scale={pw}:{ph}")]);
    }

    let output = cmd
        .args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;

    if !output.status.success() || output.stdout.len() < expected_bytes {
        let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ViewerError::DecodeFailed {
            frame: frame_index,
            message: if err_msg.is_empty() {
                "Unexpected EOF decoding video frame".into()
            } else {
                err_msg
            },
        });
    }

    let mut bgra = output.stdout;
    bgra.truncate(expected_bytes);

    Ok(DecodedFrame {
        index: frame_index,
        width: pw,
        height: ph,
        bgra,
    })
}

/// Decode any single frame from either a video or image sequence.
pub fn decode_single_frame(
    media: &MediaInfo,
    frame_index: usize,
    scale: PreviewScale,
    ffmpeg_hint: Option<&Path>,
) -> Result<DecodedFrame, ViewerError> {
    let idx = frame_index.min(media.frame_count.saturating_sub(1));
    match &media.kind {
        MediaKind::ImageSequence { frames, .. } => {
            let frame = frames.get(idx).ok_or(ViewerError::DecodeFailed {
                frame: idx,
                message: "Frame index out of range".into(),
            })?;
            decode_image_frame_bgra(&frame.path, idx, scale)
        }
        MediaKind::Video { .. } => decode_video_frame_bgra(media, idx, scale, ffmpeg_hint),
    }
}

#[derive(Debug, Clone)]
pub enum StreamEvent {
    Frame(DecodedFrame),
    Eof { total_frames: usize },
    Error(String),
}

/// Send a stream event over a bounded channel while staying responsive to cancellation.
pub fn send_stream_event(
    tx: &SyncSender<StreamEvent>,
    mut item: StreamEvent,
    cancel: &AtomicBool,
) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match tx.try_send(item) {
            Ok(()) => return true,
            Err(TrySendError::Full(returned)) => {
                item = returned;
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// Stream sequential video frames from `start_frame` via one persistent FFmpeg process
/// for smooth real-time playback (including QuickTime ProRes).
pub fn stream_video_frames(
    media: MediaInfo,
    start_frame: usize,
    scale: PreviewScale,
    ffmpeg_hint: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    tx: SyncSender<StreamEvent>,
) {
    let MediaKind::Video {
        path, native_fps, ..
    } = &media.kind
    else {
        return;
    };

    let Some(ffmpeg) = resolve_ffmpeg_path(ffmpeg_hint.as_deref()) else {
        let _ = send_stream_event(
            &tx,
            StreamEvent::Error("FFmpeg binary not found".into()),
            &cancel,
        );
        return;
    };

    let (pw, ph) = compute_preview_dimensions(media.width, media.height, scale);
    let frame_bytes = (pw as usize) * (ph as usize) * 4;
    let start_ts = (start_frame as f64) / native_fps.max(1.0);

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"])
        .args(["-ss", &format!("{start_ts:.6}")])
        .arg("-i")
        .arg(path);

    if pw != media.width || ph != media.height {
        cmd.args(["-vf", &format!("scale={pw}:{ph}")]);
    }

    let mut child: Child = match cmd
        .args(["-f", "rawvideo", "-pix_fmt", "bgra", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = send_stream_event(
                &tx,
                StreamEvent::Error(format!("Failed to start FFmpeg stream: {e}")),
                &cancel,
            );
            return;
        }
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    let mut current_idx = start_frame;
    while !cancel.load(Ordering::Relaxed) {
        let mut buf = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut buf).is_err() {
            break;
        }
        if !send_stream_event(
            &tx,
            StreamEvent::Frame(DecodedFrame {
                index: current_idx,
                width: pw,
                height: ph,
                bgra: buf,
            }),
            &cancel,
        ) {
            break;
        }
        current_idx += 1;
    }

    let _ = child.kill();
    let _ = child.wait();

    if !cancel.load(Ordering::Relaxed) && current_idx > start_frame {
        let _ = send_stream_event(
            &tx,
            StreamEvent::Eof {
                total_frames: current_idx,
            },
            &cancel,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use tempfile::tempdir;

    #[test]
    fn loads_sequence_from_single_member_frame_and_decodes_bgra() {
        let dir = tempdir().unwrap();
        for f in 1001..=1004 {
            let mut img = RgbaImage::new(32, 16);
            // Red=250, Green=100, Blue=20, Alpha=255
            for px in img.pixels_mut() {
                *px = Rgba([250, 100, 20, 255]);
            }
            img.save(dir.path().join(format!("shot010_{f:04}.png")))
                .unwrap();
        }

        // Opening frame 1002 should load the entire 4-frame sequence
        let info =
            load_image_sequence_from_path(&dir.path().join("shot010_1002.png"), 24.0).unwrap();
        assert_eq!(info.frame_count, 4);
        assert_eq!(info.first_display_frame(), 1001);
        assert_eq!(info.last_display_frame(), 1004);
        assert_eq!(info.width, 32);
        assert_eq!(info.height, 16);
        assert_eq!(info.title, "shot010_####.png");

        let decoded = decode_single_frame(&info, 0, PreviewScale::FullRes, None).unwrap();
        assert_eq!(decoded.width, 32);
        assert_eq!(decoded.height, 16);
        // Verify RGBA -> BGRA swap: B=20, G=100, R=250, A=255
        assert_eq!(&decoded.bgra[0..4], &[20, 100, 250, 255]);
    }

    #[test]
    fn parses_prores_ffprobe_json_and_timecode() {
        let json = r#"{
            "streams": [{
                "width": 3840,
                "height": 2160,
                "codec_name": "prores",
                "avg_frame_rate": "24000/1001",
                "r_frame_rate": "24000/1001",
                "nb_frames": "240",
                "duration": "10.010000"
            }],
            "format": { "duration": "10.010000" }
        }"#;

        let info = parse_ffprobe_json(Path::new("/renders/master_422hq.mov"), json).unwrap();
        assert_eq!(info.width, 3840);
        assert_eq!(info.height, 2160);
        assert_eq!(info.frame_count, 240);
        assert!((info.fps - 23.976).abs() < 0.01);
        assert_eq!(info.codec_label(), "Apple ProRes");

        assert_eq!(format_timecode(0, 24.0), "00:00:00:00");
        assert_eq!(format_timecode(24, 24.0), "00:00:01:00");
        assert_eq!(format_timecode(24 * 65 + 7, 24.0), "00:01:05:07");

        assert_eq!(
            compute_preview_dimensions(3840, 2160, PreviewScale::Fit1080p),
            (1920, 1080)
        );
        assert_eq!(
            compute_preview_dimensions(3840, 2160, PreviewScale::Fast720p),
            (1280, 720)
        );
    }

    #[test]
    fn parses_file_urls_with_percent_encoding_and_plain_paths() {
        assert_eq!(
            parse_open_url_or_path("file:///Users/test/My%20Renders/shot%2001.mov"),
            Some(PathBuf::from("/Users/test/My Renders/shot 01.mov"))
        );
        assert_eq!(
            parse_open_url_or_path("file://localhost/tmp/clip.mp4"),
            Some(PathBuf::from("/tmp/clip.mp4"))
        );
        assert_eq!(
            parse_open_url_or_path("/Volumes/Drive/clip.mov"),
            Some(PathBuf::from("/Volumes/Drive/clip.mov"))
        );
        assert_eq!(parse_open_url_or_path("-psn_0_12345"), None);
    }
}
