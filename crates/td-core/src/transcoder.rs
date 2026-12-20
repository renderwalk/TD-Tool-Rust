use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::viewer::{MediaKind, probe_video};

#[derive(Debug, Error)]
pub enum TranscodeError {
    #[error("FFmpeg executable not found or not configured")]
    MissingFfmpeg,
    #[error("Invalid extra FFmpeg arguments: {0}")]
    InvalidArgs(String),
    #[error("Output file already exists (enable Overwrite to replace): {0}")]
    OutputExists(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image decode/encode error: {0}")]
    Image(#[from] image::ImageError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TranscodeMode {
    VideoToVideo,
    ImageSequenceToVideo,
    ImageToImage,
}

impl TranscodeMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::VideoToVideo => "Video -> Video",
            Self::ImageSequenceToVideo => "Image Seq -> Video",
            Self::ImageToImage => "Image -> Image",
        }
    }

    pub const ALL: [TranscodeMode; 3] = [
        Self::VideoToVideo,
        Self::ImageSequenceToVideo,
        Self::ImageToImage,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoPreset {
    Mp4H264,
    Mp4H265,
    MovProRes422,
    MovProRes422Hq,
    MovProRes4444,
    WebmVp9,
}

impl VideoPreset {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Mp4H264 => "MP4 · H.264",
            Self::Mp4H265 => "MP4 · H.265 (HEVC)",
            Self::MovProRes422 => "MOV · ProRes 422",
            Self::MovProRes422Hq => "MOV · ProRes 422 HQ",
            Self::MovProRes4444 => "MOV · ProRes 4444",
            Self::WebmVp9 => "WebM · VP9",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Mp4H264 | Self::Mp4H265 => "mp4",
            Self::MovProRes422 | Self::MovProRes422Hq | Self::MovProRes4444 => "mov",
            Self::WebmVp9 => "webm",
        }
    }

    pub fn uses_crf(&self) -> bool {
        matches!(self, Self::Mp4H264 | Self::Mp4H265 | Self::WebmVp9)
    }

    pub fn default_crf(&self) -> u8 {
        match self {
            Self::Mp4H264 => 18,
            Self::Mp4H265 => 22,
            Self::WebmVp9 => 28,
            _ => 18,
        }
    }

    pub const ALL: [VideoPreset; 6] = [
        Self::Mp4H264,
        Self::Mp4H265,
        Self::MovProRes422,
        Self::MovProRes422Hq,
        Self::MovProRes4444,
        Self::WebmVp9,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioOption {
    Aac192k,
    Copy,
    Pcm16,
    Strip,
}

impl AudioOption {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Aac192k => "AAC 192k",
            Self::Copy => "Copy Audio",
            Self::Pcm16 => "PCM 16-bit",
            Self::Strip => "No Audio",
        }
    }

    pub const ALL: [AudioOption; 4] = [Self::Aac192k, Self::Copy, Self::Pcm16, Self::Strip];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScalePreset {
    Original,
    Uhd4k,
    Hd1080p,
    Hd720p,
    Half,
}

impl ScalePreset {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Uhd4k => "4K (3840w)",
            Self::Hd1080p => "1080p (1920w)",
            Self::Hd720p => "720p (1280w)",
            Self::Half => "50% Half",
        }
    }

    /// FFmpeg scale filter ensuring even dimensions for YUV 4:2:0 codecs.
    pub fn ffmpeg_filter(&self, enforce_even: bool) -> Option<&'static str> {
        match self {
            Self::Original if enforce_even => Some("scale=trunc(iw/2)*2:trunc(ih/2)*2"),
            Self::Original => None,
            Self::Uhd4k => Some("scale=3840:-2"),
            Self::Hd1080p => Some("scale=1920:-2"),
            Self::Hd720p => Some("scale=1280:-2"),
            Self::Half => Some("scale=trunc(iw/4)*2:trunc(ih/4)*2"),
        }
    }

    pub const ALL: [ScalePreset; 5] = [
        Self::Original,
        Self::Uhd4k,
        Self::Hd1080p,
        Self::Hd720p,
        Self::Half,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameRatePreset {
    Fps23976,
    Fps24,
    Fps25,
    Fps2997,
    Fps30,
    Fps60,
}

impl FrameRatePreset {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Fps23976 => "23.976",
            Self::Fps24 => "24",
            Self::Fps25 => "25",
            Self::Fps2997 => "29.97",
            Self::Fps30 => "30",
            Self::Fps60 => "60",
        }
    }

    pub fn ffmpeg_value(&self) -> &'static str {
        match self {
            Self::Fps23976 => "24000/1001",
            Self::Fps24 => "24",
            Self::Fps25 => "25",
            Self::Fps2997 => "30000/1001",
            Self::Fps30 => "30",
            Self::Fps60 => "60",
        }
    }

    pub const ALL: [FrameRatePreset; 6] = [
        Self::Fps23976,
        Self::Fps24,
        Self::Fps25,
        Self::Fps2997,
        Self::Fps30,
        Self::Fps60,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageOutputFormat {
    Jpeg,
    Png,
    Webp,
    Tiff,
    Bmp,
    Tga,
}

impl ImageOutputFormat {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG (.jpg)",
            Self::Png => "PNG (.png)",
            Self::Webp => "WebP (.webp)",
            Self::Tiff => "TIFF (.tiff)",
            Self::Bmp => "BMP (.bmp)",
            Self::Tga => "TGA (.tga)",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Tiff => "tiff",
            Self::Bmp => "bmp",
            Self::Tga => "tga",
        }
    }

    pub const ALL: [ImageOutputFormat; 6] = [
        Self::Jpeg,
        Self::Png,
        Self::Webp,
        Self::Tiff,
        Self::Bmp,
        Self::Tga,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedSequence {
    pub directory: PathBuf,
    pub prefix: String,
    pub extension: String,
    pub padding: usize,
    pub start_frame: i64,
    pub end_frame: i64,
    pub frame_count: usize,
    pub ffmpeg_pattern: PathBuf,
}

impl DetectedSequence {
    pub fn base_name(&self) -> String {
        let trimmed = self.prefix.trim_end_matches(['_', '-', '.']);
        if trimmed.is_empty() {
            "sequence".to_string()
        } else {
            trimmed.to_string()
        }
    }

    pub fn display_label(&self) -> String {
        let hashes = "#".repeat(self.padding.max(1));
        format!(
            "{}{}.{} [{}-{}, {}f]",
            self.prefix, hashes, self.extension, self.start_frame, self.end_frame, self.frame_count
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscodeJobStatus {
    Pending,
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

impl TranscodeJobStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Completed => "Done",
            Self::Failed(_) => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub enum TranscodeInput {
    VideoFile(PathBuf),
    ImageSequence(DetectedSequence),
    ImageFile(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BurnInPosition {
    #[default]
    BottomBar,
    TopBar,
    TopAndBottom,
}

impl BurnInPosition {
    pub const ALL: [BurnInPosition; 3] = [Self::BottomBar, Self::TopBar, Self::TopAndBottom];

    pub fn label(&self) -> &'static str {
        match self {
            Self::BottomBar => "Bottom",
            Self::TopBar => "Top",
            Self::TopAndBottom => "Top + Bottom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WatermarkPosition {
    #[default]
    Center,
    TopRight,
    BottomRight,
    BottomLeft,
}

impl WatermarkPosition {
    pub const ALL: [WatermarkPosition; 4] = [
        Self::Center,
        Self::TopRight,
        Self::BottomRight,
        Self::BottomLeft,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Center => "Center",
            Self::TopRight => "Top Right",
            Self::BottomRight => "Bottom Right",
            Self::BottomLeft => "Bottom Left",
        }
    }
}

fn default_slate_secs() -> u32 {
    2
}

fn default_watermark_opacity() -> u8 {
    30
}

/// Review & Delivery options integrated into the Transcoder (burn-ins, slate, watermark).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewDeliveryOptions {
    pub burnin_enabled: bool,
    pub burnin_filename: bool,
    pub burnin_timecode: bool,
    pub burnin_frame_number: bool,
    pub burnin_version: String,
    pub burnin_position: BurnInPosition,

    pub slate_enabled: bool,
    #[serde(default = "default_slate_secs")]
    pub slate_duration_secs: u32,
    pub slate_show: String,
    pub slate_shot: String,
    pub slate_artist: String,
    pub slate_notes: String,

    pub watermark_enabled: bool,
    pub watermark_text: String,
    pub watermark_image: Option<PathBuf>,
    #[serde(default = "default_watermark_opacity")]
    pub watermark_opacity_pct: u8,
    pub watermark_position: WatermarkPosition,
}

impl Default for ReviewDeliveryOptions {
    fn default() -> Self {
        Self {
            burnin_enabled: false,
            burnin_filename: true,
            burnin_timecode: true,
            burnin_frame_number: true,
            burnin_version: "v001".into(),
            burnin_position: BurnInPosition::BottomBar,
            slate_enabled: false,
            slate_duration_secs: 2,
            slate_show: String::new(),
            slate_shot: String::new(),
            slate_artist: String::new(),
            slate_notes: String::new(),
            watermark_enabled: false,
            watermark_text: "CLIENT REVIEW - DO NOT DISTRIBUTE".into(),
            watermark_image: None,
            watermark_opacity_pct: 30,
            watermark_position: WatermarkPosition::Center,
        }
    }
}

impl ReviewDeliveryOptions {
    pub fn has_any_overlay(&self) -> bool {
        self.burnin_enabled || self.slate_enabled || self.watermark_enabled
    }

    pub fn summary_tag(&self) -> Option<String> {
        let mut tags = Vec::new();
        if self.burnin_enabled {
            tags.push("Burn-in");
        }
        if self.slate_enabled {
            tags.push("Slate");
        }
        if self.watermark_enabled {
            tags.push("Watermark");
        }
        if tags.is_empty() {
            None
        } else {
            Some(tags.join("+"))
        }
    }
}

/// Delivery specification template for automated pre/post-encode compliance checking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeliverySpec {
    pub name: String,
    pub allowed_extensions: Vec<String>,
    pub allowed_codecs: Vec<String>,
    pub expected_width: Option<u32>,
    pub expected_height: Option<u32>,
    pub expected_fps: Option<f64>,
    pub require_even_dims: bool,
    pub min_duration_secs: Option<f64>,
}

pub fn default_delivery_specs() -> Vec<DeliverySpec> {
    vec![
        DeliverySpec {
            name: "Client Review (1080p H.264 MP4)".into(),
            allowed_extensions: vec!["mp4".into()],
            allowed_codecs: vec!["h264".into()],
            expected_width: Some(1920),
            expected_height: Some(1080),
            expected_fps: None,
            require_even_dims: true,
            min_duration_secs: Some(0.1),
        },
        DeliverySpec {
            name: "Broadcast Master (1080p24 ProRes MOV)".into(),
            allowed_extensions: vec!["mov".into()],
            allowed_codecs: vec!["prores".into()],
            expected_width: Some(1920),
            expected_height: Some(1080),
            expected_fps: Some(24.0),
            require_even_dims: true,
            min_duration_secs: Some(0.1),
        },
        DeliverySpec {
            name: "4K UHD Delivery (3840x2160)".into(),
            allowed_extensions: vec!["mov".into(), "mp4".into()],
            allowed_codecs: vec!["prores".into(), "hevc".into(), "h265".into(), "h264".into()],
            expected_width: Some(3840),
            expected_height: Some(2160),
            expected_fps: None,
            require_even_dims: true,
            min_duration_secs: Some(0.1),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct DeliveryCheckItem {
    pub rule: String,
    pub expected: String,
    pub actual: String,
    pub passed: bool,
}

#[derive(Debug, Clone)]
pub struct DeliveryValidationReport {
    pub spec_name: String,
    pub file_path: PathBuf,
    pub checks: Vec<DeliveryCheckItem>,
}

impl DeliveryValidationReport {
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }
}

/// Validate a rendered movie file against a `DeliverySpec`.
pub fn validate_delivery_spec(
    path: &Path,
    spec: &DeliverySpec,
    ffmpeg_hint: Option<&Path>,
) -> DeliveryValidationReport {
    let mut checks = Vec::new();

    // 1. File existence & non-zero size
    let size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    checks.push(DeliveryCheckItem {
        rule: "File Exists & Non-Empty".into(),
        expected: "> 0 bytes".into(),
        actual: if size > 0 {
            format!("{size} bytes")
        } else {
            "Missing or 0 bytes".into()
        },
        passed: size > 0,
    });

    // 2. Container extension
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !spec.allowed_extensions.is_empty() {
        let ok = spec
            .allowed_extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&ext));
        checks.push(DeliveryCheckItem {
            rule: "Container".into(),
            expected: spec.allowed_extensions.join(" / "),
            actual: if ext.is_empty() { "(none)".into() } else { ext },
            passed: ok,
        });
    }

    // 3. Stream metadata via ffprobe/ffmpeg if available
    if size > 0 {
        match probe_video(path, ffmpeg_hint) {
            Ok(info) => {
                if let MediaKind::Video {
                    codec,
                    native_fps,
                    duration_secs,
                    ..
                } = &info.kind
                {
                    if !spec.allowed_codecs.is_empty() {
                        let ok = spec
                            .allowed_codecs
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case(codec));
                        checks.push(DeliveryCheckItem {
                            rule: "Video Codec".into(),
                            expected: spec.allowed_codecs.join(" / "),
                            actual: codec.clone(),
                            passed: ok,
                        });
                    }
                    if let (Some(ew), Some(eh)) = (spec.expected_width, spec.expected_height) {
                        let ok = info.width == ew && info.height == eh;
                        checks.push(DeliveryCheckItem {
                            rule: "Resolution".into(),
                            expected: format!("{ew}x{eh}"),
                            actual: format!("{}x{}", info.width, info.height),
                            passed: ok,
                        });
                    }
                    if spec.require_even_dims {
                        let ok = info.width.is_multiple_of(2) && info.height.is_multiple_of(2);
                        checks.push(DeliveryCheckItem {
                            rule: "Even Dimensions".into(),
                            expected: "Width & Height even".into(),
                            actual: format!("{}x{}", info.width, info.height),
                            passed: ok,
                        });
                    }
                    if let Some(efps) = spec.expected_fps {
                        let ok = (native_fps - efps).abs() < 0.08;
                        checks.push(DeliveryCheckItem {
                            rule: "Framerate".into(),
                            expected: format!("{efps:.3} fps"),
                            actual: format!("{native_fps:.3} fps"),
                            passed: ok,
                        });
                    }
                    if let Some(min_d) = spec.min_duration_secs {
                        let ok = *duration_secs >= min_d;
                        checks.push(DeliveryCheckItem {
                            rule: "Duration".into(),
                            expected: format!(">= {min_d:.1}s"),
                            actual: format!("{duration_secs:.2}s"),
                            passed: ok,
                        });
                    }
                }
            }
            Err(e) => {
                checks.push(DeliveryCheckItem {
                    rule: "Stream Probe (FFprobe)".into(),
                    expected: "Readable video stream".into(),
                    actual: e.to_string(),
                    passed: false,
                });
            }
        }
    }

    DeliveryValidationReport {
        spec_name: spec.name.clone(),
        file_path: path.to_path_buf(),
        checks,
    }
}

#[derive(Debug, Clone)]
pub struct TranscodeJob {
    pub id: u64,
    pub input: TranscodeInput,
    pub output_path: PathBuf,
    pub video_preset: VideoPreset,
    pub crf: u8,
    pub audio: AudioOption,
    pub scale: ScalePreset,
    pub fps: FrameRatePreset,
    pub exr_srgb_gamma: bool,
    pub extra_ffmpeg_args: String,
    pub image_format: ImageOutputFormat,
    pub jpeg_quality: u8,
    pub overwrite: bool,
    pub review: ReviewDeliveryOptions,
    pub status: TranscodeJobStatus,
    pub elapsed_secs: Option<f64>,
}

impl TranscodeJob {
    pub fn display_source(&self) -> String {
        match &self.input {
            TranscodeInput::VideoFile(p) | TranscodeInput::ImageFile(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.display().to_string()),
            TranscodeInput::ImageSequence(seq) => seq.display_label(),
        }
    }

    pub fn display_output(&self) -> String {
        self.output_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.output_path.display().to_string())
    }

    pub fn preset_summary(&self) -> String {
        let base = match &self.input {
            TranscodeInput::VideoFile(_) => {
                if self.video_preset.uses_crf() {
                    format!("{} · CRF {}", self.video_preset.label(), self.crf)
                } else {
                    self.video_preset.label().to_string()
                }
            }
            TranscodeInput::ImageSequence(_) => {
                format!("{} · {} fps", self.video_preset.label(), self.fps.label())
            }
            TranscodeInput::ImageFile(_) => {
                if self.image_format == ImageOutputFormat::Jpeg {
                    format!("{} · Q{}", self.image_format.label(), self.jpeg_quality)
                } else {
                    self.image_format.label().to_string()
                }
            }
        };
        if let Some(tag) = self.review.summary_tag() {
            format!("{base} · [{tag}]")
        } else {
            base
        }
    }

    pub fn requires_ffmpeg(&self) -> bool {
        !matches!(self.input, TranscodeInput::ImageFile(_))
    }
}

#[derive(Debug, Clone)]
pub enum TranscodeEvent {
    JobStarted { job_id: u64, summary: String },
    Log { job_id: u64, line: String },
    JobFinished {
        job_id: u64,
        status: TranscodeJobStatus,
        elapsed_secs: f64,
    },
    BatchCompleted,
}

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mov", "mp4", "m4v", "mkv", "avi", "mxf", "webm", "wmv", "mpg", "mpeg", "ts", "flv", "prores",
];

pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "tif", "tiff", "bmp", "tga", "gif", "exr", "dpx",
];

pub fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

pub fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

/// Auto-detect `ffmpeg` across macOS, Windows, and Linux.
pub fn detect_ffmpeg_executable() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        let bin_name = if cfg!(target_os = "windows") {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    #[cfg(target_os = "macos")]
    let candidates = [
        "/opt/homebrew/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
        "/opt/local/bin/ffmpeg",
    ];
    #[cfg(target_os = "windows")]
    let candidates = [
        r"C:\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
    ];
    #[cfg(target_os = "linux")]
    let candidates = ["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/snap/bin/ffmpeg"];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Scan a directory and detect numbered image sequences (e.g. `shot010_0001.exr`..`shot010_0120.exr`).
pub fn detect_image_sequences(dir: &Path) -> Result<Vec<DetectedSequence>, TranscodeError> {
    let re = Regex::new(r"^(.*?)(\d+)\.([A-Za-z0-9]+)$").expect("valid sequence regex");

    #[derive(Default)]
    struct Group {
        frames: Vec<(i64, usize)>,
        ext_orig: String,
    }

    let mut groups: BTreeMap<(String, String), Group> = BTreeMap::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || !is_image_file(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if let Some(caps) = re.captures(&name) {
            let prefix = caps[1].to_string();
            let digits = &caps[2];
            let ext = caps[3].to_string();
            if let Ok(frame_num) = digits.parse::<i64>() {
                let key = (prefix, ext.to_lowercase());
                let g = groups.entry(key).or_default();
                if g.ext_orig.is_empty() {
                    g.ext_orig = ext;
                }
                g.frames.push((frame_num, digits.len()));
            }
        }
    }

    let mut sequences = Vec::new();
    for ((prefix, _ext_lc), mut group) in groups {
        if group.frames.len() < 2 {
            continue;
        }
        group.frames.sort_by_key(|(f, _)| *f);
        let start_frame = group.frames.first().unwrap().0;
        let end_frame = group.frames.last().unwrap().0;
        let frame_count = group.frames.len();

        // Check whether digits are fixed-width zero-padded (e.g. 0001..0120) or variable (1..120)
        let first_len = group.frames.first().unwrap().1;
        let all_same_len = group.frames.iter().all(|(_, len)| *len == first_len);
        let padding = if all_same_len && first_len > 1 {
            first_len
        } else {
            0
        };

        let pattern_name = if padding > 0 {
            format!("{prefix}%0{padding}d.{}", group.ext_orig)
        } else {
            format!("{prefix}%d.{}", group.ext_orig)
        };

        sequences.push(DetectedSequence {
            directory: dir.to_path_buf(),
            prefix,
            extension: group.ext_orig,
            padding,
            start_frame,
            end_frame,
            frame_count,
            ffmpeg_pattern: dir.join(pattern_name),
        });
    }

    Ok(sequences)
}

/// Compute a safe output path for a transcode job, preventing accidental self-overwrite.
pub fn compute_output_path(
    input: &TranscodeInput,
    output_dir: Option<&Path>,
    target_ext: &str,
) -> PathBuf {
    let (default_dir, stem, source_path_opt) = match input {
        TranscodeInput::VideoFile(p) | TranscodeInput::ImageFile(p) => {
            let dir = p.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "output".to_string());
            (dir, stem, Some(p.as_path()))
        }
        TranscodeInput::ImageSequence(seq) => (seq.directory.clone(), seq.base_name(), None),
    };

    let dir = output_dir
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or(default_dir);

    let candidate = dir.join(format!("{stem}.{target_ext}"));
    if let Some(src) = source_path_opt
        && candidate == src
    {
        return dir.join(format!("{stem}_transcoded.{target_ext}"));
    }
    candidate
}

fn escape_drawtext(raw: &str) -> String {
    raw.replace('\\', r"\\")
        .replace(':', r"\:")
        .replace('\'', r"\'")
        .replace('%', r"\%")
}

/// Build FFmpeg `drawtext` filters for burn-ins and text watermarks.
fn build_review_video_filters(job: &TranscodeJob) -> Vec<String> {
    let mut filters = Vec::new();
    let rev = &job.review;

    if rev.burnin_enabled {
        let mut left_parts = Vec::new();
        if rev.burnin_filename {
            left_parts.push(escape_drawtext(&job.display_source()));
        }
        if !rev.burnin_version.trim().is_empty() {
            left_parts.push(escape_drawtext(rev.burnin_version.trim()));
        }
        let left_text = left_parts.join("  |  ");

        let y_top = "14";
        let y_bot = "h-th-14";
        let (left_y, right_y) = match rev.burnin_position {
            BurnInPosition::BottomBar => (y_bot, y_bot),
            BurnInPosition::TopBar => (y_top, y_top),
            BurnInPosition::TopAndBottom => (y_top, y_bot),
        };

        if !left_text.is_empty() {
            filters.push(format!(
                "drawtext=text='{left_text}':x=18:y={left_y}:fontsize=22:fontcolor=white@0.92:box=1:boxcolor=black@0.55:boxborderw=8"
            ));
        }

        if rev.burnin_timecode {
            let rate = job.fps.ffmpeg_value();
            filters.push(format!(
                "drawtext=timecode='00\\:00\\:00\\:00':rate={rate}:x=(w-tw)/2:y={right_y}:fontsize=22:fontcolor=white@0.92:box=1:boxcolor=black@0.55:boxborderw=8"
            ));
        }

        if rev.burnin_frame_number {
            let start_num = match &job.input {
                TranscodeInput::ImageSequence(s) => s.start_frame,
                _ => 1,
            };
            filters.push(format!(
                "drawtext=text='F\\:%{{eif\\:n+{start_num}\\:d\\:4}}':x=w-tw-18:y={right_y}:fontsize=22:fontcolor=white@0.92:box=1:boxcolor=black@0.55:boxborderw=8"
            ));
        }
    }

    if rev.watermark_enabled
        && rev.watermark_image.is_none()
        && !rev.watermark_text.trim().is_empty()
    {
        let txt = escape_drawtext(rev.watermark_text.trim());
        let alpha = (rev.watermark_opacity_pct.clamp(5, 100) as f32) / 100.0;
        let (wx, wy) = match rev.watermark_position {
            WatermarkPosition::Center => ("(w-tw)/2", "(h-th)/2"),
            WatermarkPosition::TopRight => ("w-tw-24", "24"),
            WatermarkPosition::BottomRight => ("w-tw-24", "h-th-56"),
            WatermarkPosition::BottomLeft => ("24", "h-th-56"),
        };
        filters.push(format!(
            "drawtext=text='{txt}':x={wx}:y={wy}:fontsize=36:fontcolor=white@{alpha:.2}"
        ));
    }

    filters
}

/// Build safe FFmpeg argv for video-to-video or image-sequence-to-video jobs,
/// including optional burn-ins, head slate, and text or PNG logo watermarking.
pub fn build_ffmpeg_args(job: &TranscodeJob) -> Result<Vec<String>, TranscodeError> {
    let mut args = Vec::new();
    args.push("-hide_banner".into());
    args.push(if job.overwrite { "-y" } else { "-n" }.into());

    match &job.input {
        TranscodeInput::VideoFile(src) => {
            args.push("-i".into());
            args.push(src.to_string_lossy().to_string());
        }
        TranscodeInput::ImageSequence(seq) => {
            if job.exr_srgb_gamma && seq.extension.eq_ignore_ascii_case("exr") {
                args.push("-apply_trc".into());
                args.push("iec61966_2_1".into());
            }
            args.push("-framerate".into());
            args.push(job.fps.ffmpeg_value().into());
            args.push("-start_number".into());
            args.push(seq.start_frame.to_string());
            args.push("-i".into());
            args.push(seq.ffmpeg_pattern.to_string_lossy().to_string());
        }
        TranscodeInput::ImageFile(src) => {
            args.push("-i".into());
            args.push(src.to_string_lossy().to_string());
        }
    }

    let has_logo_wm = job.review.watermark_enabled
        && job
            .review
            .watermark_image
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty());

    if has_logo_wm && let Some(wm_path) = &job.review.watermark_image {
        args.push("-i".into());
        args.push(wm_path.to_string_lossy().to_string());
    }

    let enforce_even = matches!(
        job.video_preset,
        VideoPreset::Mp4H264 | VideoPreset::Mp4H265 | VideoPreset::WebmVp9
    );

    let mut base_filters: Vec<String> = Vec::new();
    if let Some(vf) = job.scale.ffmpeg_filter(enforce_even) {
        base_filters.push(vf.to_string());
    }
    base_filters.extend(build_review_video_filters(job));

    if job.review.slate_enabled || has_logo_wm {
        // Use -filter_complex for logo overlay and/or prepended head slate
        let mut graph = String::new();
        let main_chain = if base_filters.is_empty() {
            "null".to_string()
        } else {
            base_filters.join(",")
        };
        graph.push_str(&format!("[0:v]{main_chain}[vmain]"));

        let mut current_v = "[vmain]".to_string();

        if has_logo_wm {
            let alpha = (job.review.watermark_opacity_pct.clamp(5, 100) as f32) / 100.0;
            let pos = match job.review.watermark_position {
                WatermarkPosition::Center => "(W-w)/2:(H-h)/2",
                WatermarkPosition::TopRight => "W-w-24:24",
                WatermarkPosition::BottomRight => "W-w-24:H-h-56",
                WatermarkPosition::BottomLeft => "24:H-h-56",
            };
            graph.push_str(&format!(
                ";[1:v]format=rgba,colorchannelmixer=aa={alpha:.2}[wm];{current_v}[wm]overlay={pos}[vwm]"
            ));
            current_v = "[vwm]".to_string();
        }

        if job.review.slate_enabled {
            let dur = job.review.slate_duration_secs.clamp(1, 15);
            let rate = job.fps.ffmpeg_value();
            let (sw, sh) = match job.scale {
                ScalePreset::Uhd4k => (3840, 2160),
                ScalePreset::Hd720p => (1280, 720),
                _ => (1920, 1080),
            };
            let show = escape_drawtext(if job.review.slate_show.trim().is_empty() {
                "TD-TOOL REVIEW"
            } else {
                job.review.slate_show.trim()
            });
            let default_shot = job.display_source();
            let shot = escape_drawtext(if job.review.slate_shot.trim().is_empty() {
                &default_shot
            } else {
                job.review.slate_shot.trim()
            });
            let ver = escape_drawtext(job.review.burnin_version.trim());
            let artist = escape_drawtext(job.review.slate_artist.trim());
            let notes = escape_drawtext(job.review.slate_notes.trim());
            let date = chrono::Local::now().format("%Y-%m-%d").to_string();

            let mut slate_chain = format!(
                "color=c=0x16181c:s={sw}x{sh}:d={dur}:r={rate},\
drawtext=text='{show}':x=100:y=160:fontsize=52:fontcolor=white,\
drawtext=text='Shot\\: {shot}   {ver}':x=100:y=250:fontsize=34:fontcolor=0xD0D8E0,\
drawtext=text='Date\\: {date}   FPS\\: {}   Res\\: {sw}x{sh}':x=100:y=320:fontsize=26:fontcolor=0x9AA4B0",
                job.fps.label()
            );
            if !artist.is_empty() {
                slate_chain.push_str(&format!(
                    ",drawtext=text='Artist\\: {artist}':x=100:y=380:fontsize=26:fontcolor=0x9AA4B0"
                ));
            }
            if !notes.is_empty() {
                slate_chain.push_str(&format!(
                    ",drawtext=text='Notes\\: {notes}':x=100:y=450:fontsize=24:fontcolor=0xB8C2CC"
                ));
            }
            graph.push_str(&format!(
                ";{slate_chain}[vslate];{current_v}scale={sw}:{sh}:force_original_aspect_ratio=decrease,pad={sw}:{sh}:(ow-iw)/2:(oh-ih)/2,setsar=1[vfit];[vslate][vfit]concat=n=2:v=1:a=0[vout]"
            ));
            current_v = "[vout]".to_string();
        }

        args.push("-filter_complex".into());
        args.push(graph);
        args.push("-map".into());
        args.push(current_v);
        if matches!(job.input, TranscodeInput::VideoFile(_))
            && job.audio != AudioOption::Strip
            && !job.review.slate_enabled
        {
            args.push("-map".into());
            args.push("0:a?".into());
        }
    } else if !base_filters.is_empty() {
        args.push("-vf".into());
        args.push(base_filters.join(","));
    }

    match job.video_preset {
        VideoPreset::Mp4H264 => {
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                job.crf.to_string(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-movflags".into(),
                "+faststart".into(),
            ]);
        }
        VideoPreset::Mp4H265 => {
            args.extend([
                "-c:v".into(),
                "libx265".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                job.crf.to_string(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-tag:v".into(),
                "hvc1".into(),
                "-movflags".into(),
                "+faststart".into(),
            ]);
        }
        VideoPreset::MovProRes422 => {
            args.extend([
                "-c:v".into(),
                "prores_ks".into(),
                "-profile:v".into(),
                "2".into(),
                "-pix_fmt".into(),
                "yuv422p10le".into(),
            ]);
        }
        VideoPreset::MovProRes422Hq => {
            args.extend([
                "-c:v".into(),
                "prores_ks".into(),
                "-profile:v".into(),
                "3".into(),
                "-pix_fmt".into(),
                "yuv422p10le".into(),
            ]);
        }
        VideoPreset::MovProRes4444 => {
            args.extend([
                "-c:v".into(),
                "prores_ks".into(),
                "-profile:v".into(),
                "4".into(),
                "-pix_fmt".into(),
                "yuva444p10le".into(),
            ]);
        }
        VideoPreset::WebmVp9 => {
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                job.crf.to_string(),
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
        }
    }

    if matches!(job.input, TranscodeInput::VideoFile(_)) {
        match job.audio {
            AudioOption::Aac192k => {
                if job.video_preset == VideoPreset::WebmVp9 {
                    args.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), "192k".into()]);
                } else {
                    args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
                }
            }
            AudioOption::Copy => {
                args.extend(["-c:a".into(), "copy".into()]);
            }
            AudioOption::Pcm16 => {
                args.extend(["-c:a".into(), "pcm_s16le".into()]);
            }
            AudioOption::Strip => {
                args.push("-an".into());
            }
        }
    } else {
        args.push("-an".into());
    }

    if !job.extra_ffmpeg_args.trim().is_empty() {
        let extra = shell_words::split(&job.extra_ffmpeg_args)
            .map_err(|e| TranscodeError::InvalidArgs(e.to_string()))?;
        args.extend(extra);
    }

    args.push(job.output_path.to_string_lossy().to_string());
    Ok(args)
}

pub fn format_ffmpeg_preview(ffmpeg_bin: &str, job: &TranscodeJob) -> String {
    let bin = if ffmpeg_bin.trim().is_empty() {
        "ffmpeg"
    } else {
        ffmpeg_bin.trim()
    };
    match build_ffmpeg_args(job) {
        Ok(args) => format!("{bin} {}", shell_words::join(&args)),
        Err(e) => format!("({e})"),
    }
}

fn resize_image(img: DynamicImage, scale: ScalePreset) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let target_w = match scale {
        ScalePreset::Original => return img,
        ScalePreset::Uhd4k => 3840,
        ScalePreset::Hd1080p => 1920,
        ScalePreset::Hd720p => 1280,
        ScalePreset::Half => (w / 2).max(1),
    };
    if scale != ScalePreset::Half && w <= target_w {
        return img;
    }
    let target_h = ((h as f64) * (target_w as f64 / w as f64)).round().max(1.0) as u32;
    img.resize_exact(target_w, target_h, FilterType::Lanczos3)
}

/// Flatten RGBA onto black background when writing JPEG/BMP formats that lack alpha.
fn flatten_to_rgb8(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut out = RgbImage::new(w, h);
    for (x, y, px) in rgba.enumerate_pixels() {
        let a = px[3] as f32 / 255.0;
        let r = (px[0] as f32 * a).round() as u8;
        let g = (px[1] as f32 * a).round() as u8;
        let b = (px[2] as f32 * a).round() as u8;
        out.put_pixel(x, y, Rgb([r, g, b]));
    }
    out
}

/// Pure-Rust cross-platform image conversion (PNG, JPEG, WebP, TIFF, BMP, TGA, EXR input).
pub fn convert_image_builtin(job: &TranscodeJob) -> Result<String, TranscodeError> {
    let TranscodeInput::ImageFile(src) = &job.input else {
        return Err(TranscodeError::InvalidArgs("Expected image file input".into()));
    };
    if job.output_path.exists() && !job.overwrite {
        return Err(TranscodeError::OutputExists(job.output_path.clone()));
    }
    if let Some(parent) = job.output_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let img = image::open(src)?;
    let (orig_w, orig_h) = (img.width(), img.height());
    let img = resize_image(img, job.scale);
    let (new_w, new_h) = (img.width(), img.height());

    match job.image_format {
        ImageOutputFormat::Jpeg => {
            let rgb = flatten_to_rgb8(&img);
            let mut file = fs::File::create(&job.output_path)?;
            let mut enc = JpegEncoder::new_with_quality(&mut file, job.jpeg_quality.clamp(1, 100));
            enc.encode_image(&rgb)?;
        }
        ImageOutputFormat::Png => {
            img.save_with_format(&job.output_path, ImageFormat::Png)?;
        }
        ImageOutputFormat::Webp => {
            img.save_with_format(&job.output_path, ImageFormat::WebP)?;
        }
        ImageOutputFormat::Tiff => {
            img.save_with_format(&job.output_path, ImageFormat::Tiff)?;
        }
        ImageOutputFormat::Bmp => {
            let rgb = flatten_to_rgb8(&img);
            rgb.save_with_format(&job.output_path, ImageFormat::Bmp)?;
        }
        ImageOutputFormat::Tga => {
            img.save_with_format(&job.output_path, ImageFormat::Tga)?;
        }
    }

    Ok(format!(
        "{} ({orig_w}x{orig_h}) -> {} ({new_w}x{new_h})",
        src.file_name().unwrap_or_default().to_string_lossy(),
        job.output_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    ))
}

pub fn run_transcode_batch(
    jobs: Vec<TranscodeJob>,
    ffmpeg_path: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<TranscodeEvent>,
) {
    for job in jobs {
        if job.status != TranscodeJobStatus::Pending {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(TranscodeEvent::JobFinished {
                job_id: job.id,
                status: TranscodeJobStatus::Cancelled,
                elapsed_secs: 0.0,
            });
            continue;
        }

        let started = Instant::now();
        let job_id = job.id;

        if !job.requires_ffmpeg() {
            let summary = format!(
                "[IMAGE] {} -> {}",
                job.display_source(),
                job.output_path.display()
            );
            let _ = tx.send(TranscodeEvent::JobStarted { job_id, summary });
            match convert_image_builtin(&job) {
                Ok(detail) => {
                    let _ = tx.send(TranscodeEvent::Log {
                        job_id,
                        line: format!("  [OK] {detail}"),
                    });
                    let _ = tx.send(TranscodeEvent::JobFinished {
                        job_id,
                        status: TranscodeJobStatus::Completed,
                        elapsed_secs: started.elapsed().as_secs_f64(),
                    });
                }
                Err(e) => {
                    let _ = tx.send(TranscodeEvent::Log {
                        job_id,
                        line: format!("  [ERROR] {e}"),
                    });
                    let _ = tx.send(TranscodeEvent::JobFinished {
                        job_id,
                        status: TranscodeJobStatus::Failed(e.to_string()),
                        elapsed_secs: started.elapsed().as_secs_f64(),
                    });
                }
            }
            continue;
        }

        // FFmpeg video / sequence job
        let bin = if ffmpeg_path.trim().is_empty() {
            "ffmpeg".to_string()
        } else {
            ffmpeg_path.trim().to_string()
        };

        if let Some(parent) = job.output_path.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            let _ = tx.send(TranscodeEvent::JobFinished {
                job_id,
                status: TranscodeJobStatus::Failed(format!("Failed to create output dir: {e}")),
                elapsed_secs: 0.0,
            });
            continue;
        }

        let args = match build_ffmpeg_args(&job) {
            Ok(a) => a,
            Err(e) => {
                let _ = tx.send(TranscodeEvent::JobFinished {
                    job_id,
                    status: TranscodeJobStatus::Failed(e.to_string()),
                    elapsed_secs: 0.0,
                });
                continue;
            }
        };

        let cmd_str = format!("{bin} {}", shell_words::join(&args));
        let _ = tx.send(TranscodeEvent::JobStarted {
            job_id,
            summary: cmd_str,
        });

        let mut child = match Command::new(&bin)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let msg = format!(
                    "Failed to launch '{bin}': {e}. Install FFmpeg or set its path above."
                );
                let _ = tx.send(TranscodeEvent::Log {
                    job_id,
                    line: format!("[ERROR] {msg}"),
                });
                let _ = tx.send(TranscodeEvent::JobFinished {
                    job_id,
                    status: TranscodeJobStatus::Failed(msg),
                    elapsed_secs: started.elapsed().as_secs_f64(),
                });
                continue;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let tx_out = tx.clone();
        let out_h = stdout.map(|out| {
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    let _ = tx_out.send(TranscodeEvent::Log { job_id, line });
                }
            })
        });

        // FFmpeg prints progress & encoder info on stderr
        let tx_err = tx.clone();
        let err_h = stderr.map(|err| {
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let _ = tx_err.send(TranscodeEvent::Log {
                            job_id,
                            line: trimmed.to_string(),
                        });
                    }
                }
            })
        });

        let mut was_cancelled = false;
        let status = loop {
            if cancel.load(Ordering::Relaxed) {
                was_cancelled = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => std::thread::sleep(Duration::from_millis(75)),
                Err(_) => break None,
            }
        };

        if let Some(h) = out_h {
            let _ = h.join();
        }
        if let Some(h) = err_h {
            let _ = h.join();
        }

        let elapsed_secs = started.elapsed().as_secs_f64();
        let final_status = if was_cancelled {
            TranscodeJobStatus::Cancelled
        } else if let Some(st) = status {
            if st.success() {
                TranscodeJobStatus::Completed
            } else {
                TranscodeJobStatus::Failed(format!("FFmpeg exited with {st}"))
            }
        } else {
            TranscodeJobStatus::Failed("FFmpeg process terminated unexpectedly".into())
        };

        let _ = tx.send(TranscodeEvent::JobFinished {
            job_id,
            status: final_status,
            elapsed_secs,
        });
    }

    let _ = tx.send(TranscodeEvent::BatchCompleted);
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use tempfile::tempdir;

    #[test]
    fn detects_multiple_image_sequences_with_start_frame_and_padding() {
        let dir = tempdir().unwrap();
        for f in 1001..=1005 {
            fs::write(dir.path().join(format!("shot010_{f:04}.exr")), "x").unwrap();
        }
        for f in 1..=3 {
            fs::write(dir.path().join(format!("comp.{f:03}.png")), "x").unwrap();
        }
        // Single file should not be treated as a sequence
        fs::write(dir.path().join("still_0001.png"), "x").unwrap();

        let seqs = detect_image_sequences(dir.path()).unwrap();
        assert_eq!(seqs.len(), 2);

        let comp = seqs.iter().find(|s| s.prefix == "comp.").unwrap();
        assert_eq!(comp.start_frame, 1);
        assert_eq!(comp.end_frame, 3);
        assert_eq!(comp.padding, 3);
        assert!(comp.ffmpeg_pattern.ends_with("comp.%03d.png"));

        let shot = seqs.iter().find(|s| s.prefix == "shot010_").unwrap();
        assert_eq!(shot.start_frame, 1001);
        assert_eq!(shot.end_frame, 1005);
        assert_eq!(shot.padding, 4);
        assert_eq!(shot.base_name(), "shot010");
    }

    #[test]
    fn builds_prores_to_h265_and_exr_sequence_ffmpeg_args() {
        let prores_job = TranscodeJob {
            id: 1,
            input: TranscodeInput::VideoFile(PathBuf::from("/renders/master_prores.mov")),
            output_path: PathBuf::from("/deliverables/master_prores.mp4"),
            video_preset: VideoPreset::Mp4H265,
            crf: 20,
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Original,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: 90,
            overwrite: true,
            review: ReviewDeliveryOptions::default(),
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        };

        let args = build_ffmpeg_args(&prores_job).unwrap();
        assert!(args.contains(&"libx265".to_string()));
        assert!(args.contains(&"hvc1".to_string()));
        assert!(args.contains(&"yuv420p".to_string()));
        assert!(args.contains(&"+faststart".to_string()));
        assert!(args.contains(&"aac".to_string()));
        assert_eq!(args.last().unwrap(), "/deliverables/master_prores.mp4");

        let seq = DetectedSequence {
            directory: PathBuf::from("/renders/shot01"),
            prefix: "shot01_".into(),
            extension: "exr".into(),
            padding: 4,
            start_frame: 1001,
            end_frame: 1120,
            frame_count: 120,
            ffmpeg_pattern: PathBuf::from("/renders/shot01/shot01_%04d.exr"),
        };
        let seq_job = TranscodeJob {
            id: 2,
            input: TranscodeInput::ImageSequence(seq),
            output_path: PathBuf::from("/renders/shot01/shot01.mp4"),
            video_preset: VideoPreset::Mp4H264,
            crf: 18,
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Hd1080p,
            fps: FrameRatePreset::Fps23976,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: 90,
            overwrite: false,
            review: ReviewDeliveryOptions::default(),
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        };
        let seq_args = build_ffmpeg_args(&seq_job).unwrap();
        assert!(seq_args.contains(&"iec61966_2_1".to_string()));
        assert!(seq_args.contains(&"24000/1001".to_string()));
        assert!(seq_args.contains(&"1001".to_string()));
        assert!(seq_args.contains(&"libx264".to_string()));
        assert!(seq_args.contains(&"scale=1920:-2".to_string()));
        assert!(seq_args.contains(&"-an".to_string()));
    }

    #[test]
    fn converts_rgba_png_to_jpeg_and_webp_builtin() {
        let dir = tempdir().unwrap();
        let src_png = dir.path().join("render.png");
        let mut img = RgbaImage::new(64, 32);
        for px in img.pixels_mut() {
            *px = Rgba([120, 200, 255, 180]);
        }
        img.save(&src_png).unwrap();

        let dst_jpg = dir.path().join("render.jpg");
        let job = TranscodeJob {
            id: 1,
            input: TranscodeInput::ImageFile(src_png.clone()),
            output_path: dst_jpg.clone(),
            video_preset: VideoPreset::Mp4H264,
            crf: 18,
            audio: AudioOption::Strip,
            scale: ScalePreset::Half,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: false,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: 88,
            overwrite: true,
            review: ReviewDeliveryOptions::default(),
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        };
        convert_image_builtin(&job).unwrap();
        let decoded = image::open(&dst_jpg).unwrap();
        assert_eq!(decoded.width(), 32);
        assert_eq!(decoded.height(), 16);

        let dst_webp = dir.path().join("render.webp");
        let mut webp_job = job;
        webp_job.output_path = dst_webp.clone();
        webp_job.image_format = ImageOutputFormat::Webp;
        webp_job.scale = ScalePreset::Original;
        convert_image_builtin(&webp_job).unwrap();
        let decoded_webp = image::open(&dst_webp).unwrap();
        assert_eq!(decoded_webp.width(), 64);
        assert_eq!(decoded_webp.height(), 32);
    }

    #[test]
    fn builds_review_burnin_slate_and_watermark_ffmpeg_graph() {
        let review = ReviewDeliveryOptions {
            burnin_enabled: true,
            burnin_filename: true,
            burnin_timecode: true,
            burnin_frame_number: true,
            burnin_version: "v004".into(),
            slate_enabled: true,
            slate_duration_secs: 2,
            slate_show: "HYPERION".into(),
            slate_shot: "SH010".into(),
            slate_artist: "TD".into(),
            watermark_enabled: true,
            watermark_text: "CLIENT REVIEW".into(),
            ..Default::default()
        };
        let job = TranscodeJob {
            id: 9,
            input: TranscodeInput::VideoFile(PathBuf::from("/renders/sh010.mov")),
            output_path: PathBuf::from("/review/sh010_v004_review.mp4"),
            video_preset: VideoPreset::Mp4H264,
            crf: 18,
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Hd1080p,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: false,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: 90,
            overwrite: true,
            review,
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        };
        let args = build_ffmpeg_args(&job).unwrap();
        assert!(args.contains(&"-filter_complex".to_string()));
        let graph = args
            .iter()
            .skip_while(|a| *a != "-filter_complex")
            .nth(1)
            .unwrap();
        assert!(graph.contains("drawtext="));
        assert!(graph.contains("HYPERION"));
        assert!(graph.contains("CLIENT REVIEW"));
        assert!(graph.contains("concat=n=2:v=1:a=0"));

        // Delivery spec validation catches missing/wrong-extension files
        let dir = tempdir().unwrap();
        let dummy = dir.path().join("bad.avi");
        fs::write(&dummy, b"tiny").unwrap();
        let spec = &default_delivery_specs()[0];
        let report = validate_delivery_spec(&dummy, spec, None);
        assert!(!report.passed());
        assert!(report.checks.iter().any(|c| c.rule == "Container" && !c.passed));
    }
}
