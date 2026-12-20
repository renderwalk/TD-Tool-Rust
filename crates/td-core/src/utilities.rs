use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use image::{Rgb, RgbImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use walkdir::WalkDir;

use crate::color_engine::{CubeLut, CubeLutData};
use crate::sync::{compute_file_xxh3, human_bytes};
use crate::transcoder::detect_ffmpeg_executable;
use crate::viewer::{format_timecode, resolve_ffmpeg_path};

#[derive(Debug, Error)]
pub enum UtilityError {
    #[error("Directory does not exist: {0}")]
    MissingDirectory(PathBuf),
    #[error("FFmpeg binary is required for metadata editing")]
    MissingFfmpeg,
    #[error("FFmpeg failed: {0}")]
    FfmpegFailed(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Image error: {0}")]
    Image(#[from] image::ImageError),
}

// ---------------------------------------------------------------------------
// 1. Storage & Render-Time Calculator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageFormat {
    Exr16fZip,
    Exr32fUncompressed,
    Png16Bit,
    Png8Bit,
    ProRes422Hq,
    ProRes4444,
    Mp4H264High,
}

impl StorageFormat {
    pub const ALL: [StorageFormat; 7] = [
        Self::Exr16fZip,
        Self::Exr32fUncompressed,
        Self::Png16Bit,
        Self::Png8Bit,
        Self::ProRes422Hq,
        Self::ProRes4444,
        Self::Mp4H264High,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Exr16fZip => "EXR 16-bit Half (ZIP)",
            Self::Exr32fUncompressed => "EXR 32-bit Float (Raw)",
            Self::Png16Bit => "PNG 16-bit RGBA",
            Self::Png8Bit => "PNG 8-bit RGB",
            Self::ProRes422Hq => "ProRes 422 HQ",
            Self::ProRes4444 => "ProRes 4444",
            Self::Mp4H264High => "H.264 High (25 Mbps @ 1080p)",
        }
    }

    /// Estimated average bytes per pixel (accounting for typical studio compression ratios).
    pub fn bytes_per_pixel(&self) -> f64 {
        match self {
            Self::Exr16fZip => 4.2,          // 4ch * 2B * ~0.52 ZIP ratio
            Self::Exr32fUncompressed => 16.0, // 4ch * 4B raw
            Self::Png16Bit => 4.5,
            Self::Png8Bit => 1.4,
            Self::ProRes422Hq => 0.45,        // ~220 Mbps @ 1080p24
            Self::ProRes4444 => 0.68,         // ~330 Mbps @ 1080p24
            Self::Mp4H264High => 0.06,        // ~25 Mbps @ 1080p24
        }
    }
}

#[derive(Debug, Clone)]
pub struct StorageRenderEstimate {
    pub per_frame_bytes: u64,
    pub total_bytes: u64,
    pub data_rate_mb_s: f64,
    pub total_render_secs: f64,
    pub wall_clock_secs: f64,
    pub sequence_duration_secs: f64,
}

pub fn calculate_storage_and_render_time(
    width: u32,
    height: u32,
    frames: u64,
    fps: f64,
    format: StorageFormat,
    secs_per_frame: f64,
    render_nodes: u32,
) -> StorageRenderEstimate {
    let pixels = (width as f64) * (height as f64);
    let per_frame_bytes = (pixels * format.bytes_per_pixel()).round().max(1.0) as u64;
    let total_bytes = per_frame_bytes.saturating_mul(frames);
    let seq_dur = frames as f64 / fps.max(1.0);
    let data_rate_mb_s = if seq_dur > 0.0 {
        (total_bytes as f64 / (1024.0 * 1024.0)) / seq_dur
    } else {
        0.0
    };
    let total_render_secs = (frames as f64) * secs_per_frame.max(0.0);
    let wall_clock_secs = total_render_secs / (render_nodes.max(1) as f64);

    StorageRenderEstimate {
        per_frame_bytes,
        total_bytes,
        data_rate_mb_s,
        total_render_secs,
        wall_clock_secs,
        sequence_duration_secs: seq_dur,
    }
}

// ---------------------------------------------------------------------------
// 2. Timecode & Framerate Calculator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TimecodeConversion {
    pub frames: u64,
    pub timecode: String,
    pub seconds: f64,
    pub retimed_frames: u64,
    pub retimed_timecode: String,
}

pub fn parse_smpte_to_frames(tc: &str, fps: f64) -> Option<u64> {
    let parts: Vec<&str> = tc.trim().split([':', ';']).collect();
    if parts.len() != 4 {
        return None;
    }
    let hh: u64 = parts[0].parse().ok()?;
    let mm: u64 = parts[1].parse().ok()?;
    let ss: u64 = parts[2].parse().ok()?;
    let ff: u64 = parts[3].parse().ok()?;
    let tb = fps.round().max(1.0) as u64;
    Some(((hh * 3600) + (mm * 60) + ss) * tb + ff)
}

pub fn convert_timecode_and_fps(
    frames: u64,
    src_fps: f64,
    target_fps: f64,
) -> TimecodeConversion {
    let seconds = frames as f64 / src_fps.max(1.0);
    let timecode = format_timecode(frames as usize, src_fps);
    let retimed_frames = (seconds * target_fps.max(1.0)).round() as u64;
    let retimed_timecode = format_timecode(retimed_frames as usize, target_fps);
    TimecodeConversion {
        frames,
        timecode,
        seconds,
        retimed_frames,
        retimed_timecode,
    }
}

// ---------------------------------------------------------------------------
// 3. Aspect Ratio & Resolution Calculator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AspectResolutionInfo {
    pub width: u32,
    pub height: u32,
    pub ratio_decimal: f64,
    pub ratio_reduced: String,
    pub standard_name: &'static str,
    pub megapixels: f64,
    pub scaled_width: u32,
    pub scaled_height: u32,
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

pub fn calculate_aspect_and_scale(
    width: u32,
    height: u32,
    target_width: u32,
) -> AspectResolutionInfo {
    let w = width.max(1);
    let h = height.max(1);
    let g = gcd_u32(w, h);
    let ratio_decimal = w as f64 / h as f64;
    let standard_name = if (ratio_decimal - 16.0 / 9.0).abs() < 0.02 {
        "16:9 HD / UHD Widescreen"
    } else if (ratio_decimal - 2.39).abs() < 0.04 {
        "2.39:1 Anamorphic Scope"
    } else if (ratio_decimal - 1.85).abs() < 0.03 {
        "1.85:1 DCI Flat"
    } else if (ratio_decimal - 256.0 / 135.0).abs() < 0.03 {
        "1.90:1 DCI Full Container"
    } else if (ratio_decimal - 4.0 / 3.0).abs() < 0.02 {
        "4:3 Academy / Classic"
    } else if (ratio_decimal - 1.0).abs() < 0.01 {
        "1:1 Square"
    } else if (ratio_decimal - 9.0 / 16.0).abs() < 0.02 {
        "9:16 Vertical Social"
    } else {
        "Custom Aspect"
    };

    let tw = target_width.max(2);
    let raw_th = (tw as f64 / ratio_decimal).round() as u32;
    let even_th = ((raw_th + 1) & !1).max(2);

    AspectResolutionInfo {
        width: w,
        height: h,
        ratio_decimal,
        ratio_reduced: format!("{}:{}", w / g, h / g),
        standard_name,
        megapixels: (w as f64 * h as f64) / 1_000_000.0,
        scaled_width: tw,
        scaled_height: even_th,
    }
}

// ---------------------------------------------------------------------------
// 4. Duplicate Asset Finder (Size Pre-Filter + Parallel XXH3-64)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub checksum_hex: String,
    pub size_bytes: u64,
    pub files: Vec<PathBuf>,
}

impl DuplicateGroup {
    pub fn wasted_bytes(&self) -> u64 {
        self.size_bytes
            .saturating_mul(self.files.len().saturating_sub(1) as u64)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DuplicateScanReport {
    pub files_scanned: usize,
    pub groups: Vec<DuplicateGroup>,
    pub total_wasted_bytes: u64,
}

pub fn find_duplicate_assets(
    directory: &Path,
    min_size_bytes: u64,
    cancel: Arc<AtomicBool>,
) -> Result<DuplicateScanReport, UtilityError> {
    if !directory.is_dir() {
        return Err(UtilityError::MissingDirectory(directory.to_path_buf()));
    }

    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut files_scanned = 0usize;

    for entry in WalkDir::new(directory).follow_links(false).into_iter().flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let len = meta.len();
        if len < min_size_bytes {
            continue;
        }
        files_scanned += 1;
        by_size.entry(len).or_default().push(entry.into_path());
    }

    // Hash only files that share an identical byte length with at least one other file
    let candidates: Vec<(u64, PathBuf)> = by_size
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .flat_map(|(sz, paths)| paths.into_iter().map(move |p| (sz, p)))
        .collect();

    let hashed: Vec<(u64, u64, PathBuf)> = candidates
        .par_iter()
        .filter_map(|(sz, path)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let h = compute_file_xxh3(path).ok()?;
            Some((*sz, h, path.clone()))
        })
        .collect();

    let mut by_hash: HashMap<(u64, u64), Vec<PathBuf>> = HashMap::new();
    for (sz, h, p) in hashed {
        by_hash.entry((sz, h)).or_default().push(p);
    }

    let mut groups: Vec<DuplicateGroup> = by_hash
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|((size_bytes, hash), mut files)| {
            files.sort();
            DuplicateGroup {
                checksum_hex: format!("{hash:016x}"),
                size_bytes,
                files,
            }
        })
        .collect();

    groups.sort_by_key(|g| std::cmp::Reverse(g.wasted_bytes()));
    let total_wasted_bytes: u64 = groups.iter().map(DuplicateGroup::wasted_bytes).sum();

    Ok(DuplicateScanReport {
        files_scanned,
        groups,
        total_wasted_bytes,
    })
}

// ---------------------------------------------------------------------------
// 5. LUT Preview Chart & Converter (.cube Resample + HaldCLUT PNG)
// ---------------------------------------------------------------------------

/// Render a 384x160 split color-chart preview BGRA buffer: left = Original, right = LUT applied.
pub fn render_lut_preview_bgra(lut: Option<&CubeLut>) -> (u32, u32, Vec<u8>) {
    const W: u32 = 384;
    const H: u32 = 160;
    let mut bgra = vec![0u8; (W * H * 4) as usize];

    let bars: [[f32; 3]; 8] = [
        [0.95, 0.95, 0.95],
        [0.90, 0.85, 0.15],
        [0.15, 0.85, 0.85],
        [0.18, 0.82, 0.25],
        [0.85, 0.20, 0.85],
        [0.85, 0.18, 0.18],
        [0.18, 0.28, 0.88],
        [0.08, 0.08, 0.08],
    ];

    for y in 0..H {
        for x in 0..W {
            let is_right = x >= W / 2;
            let local_x = if is_right { x - W / 2 } else { x };
            let u = local_x as f32 / (W / 2) as f32;
            let v = y as f32 / H as f32;

            let base_rgb = if v < 0.55 {
                let bar_idx = ((u * bars.len() as f32) as usize).min(bars.len() - 1);
                bars[bar_idx]
            } else if v < 0.78 {
                // Smooth hue/saturation ramp
                let hue = u * 6.0;
                let c = 0.85f32;
                let x_h = c * (1.0 - ((hue % 2.0) - 1.0).abs());
                let (r, g, b) = match hue as u32 {
                    0 => (c, x_h, 0.1),
                    1 => (x_h, c, 0.1),
                    2 => (0.1, c, x_h),
                    3 => (0.1, x_h, c),
                    4 => (x_h, 0.1, c),
                    _ => (c, 0.1, x_h),
                };
                [r, g, b]
            } else {
                // Neutral grayscale step wedge (0..1)
                [u, u, u]
            };

            let rgb = if is_right
                && let Some(l) = lut
            {
                l.apply(base_rgb)
            } else {
                base_rgb
            };

            let idx = ((y * W + x) * 4) as usize;
            if x == W / 2 {
                bgra[idx] = 240;
                bgra[idx + 1] = 240;
                bgra[idx + 2] = 240;
                bgra[idx + 3] = 255;
            } else {
                bgra[idx] = (rgb[2].clamp(0.0, 1.0) * 255.0) as u8;
                bgra[idx + 1] = (rgb[1].clamp(0.0, 1.0) * 255.0) as u8;
                bgra[idx + 2] = (rgb[0].clamp(0.0, 1.0) * 255.0) as u8;
                bgra[idx + 3] = 255;
            }
        }
    }
    (W, H, bgra)
}

/// Resample any 1D or 3D `CubeLut` into a clean N^3 3D `.cube` file (e.g. 17, 33, or 65).
pub fn export_resampled_cube_3d(
    lut: &CubeLut,
    grid_size: usize,
    output_path: &Path,
) -> Result<(), UtilityError> {
    let n = grid_size.clamp(2, 65);
    let mut out = String::with_capacity(n * n * n * 28);
    out.push_str("# Exported by TD-Tool LUT Converter\n");
    out.push_str(&format!("TITLE \"{} ({}x)\"\n", lut.title, n));
    out.push_str(&format!("LUT_3D_SIZE {n}\n"));
    out.push_str("DOMAIN_MIN 0.0 0.0 0.0\n");
    out.push_str("DOMAIN_MAX 1.0 1.0 1.0\n\n");

    let denom = (n - 1) as f32;
    for b in 0..n {
        let bf = b as f32 / denom;
        for g in 0..n {
            let gf = g as f32 / denom;
            for r in 0..n {
                let rf = r as f32 / denom;
                let res = lut.apply([rf, gf, bf]);
                out.push_str(&format!(
                    "{:.6} {:.6} {:.6}\n",
                    res[0].clamp(0.0, 1.0),
                    res[1].clamp(0.0, 1.0),
                    res[2].clamp(0.0, 1.0)
                ));
            }
        }
    }
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(output_path, out)?;
    Ok(())
}

/// Bake a `CubeLut` into a 512x512 Level-8 HaldCLUT PNG (compatible with Unreal/Blender/Resolve).
pub fn export_hald_clut_png(lut: &CubeLut, output_path: &Path) -> Result<(), UtilityError> {
    const LEVEL: u32 = 8; // 8^3 = 512x512 image containing 64^3 color cube!
    const CUBE: u32 = LEVEL * LEVEL; // 64
    const IMG_SIZE: u32 = CUBE * LEVEL; // 512

    let mut img = RgbImage::new(IMG_SIZE, IMG_SIZE);
    let denom = (CUBE - 1) as f32;

    for b in 0..CUBE {
        for g in 0..CUBE {
            for r in 0..CUBE {
                let idx = r + g * CUBE + b * CUBE * CUBE;
                let x = idx % IMG_SIZE;
                let y = idx / IMG_SIZE;
                let out = lut.apply([r as f32 / denom, g as f32 / denom, b as f32 / denom]);
                img.put_pixel(
                    x,
                    y,
                    Rgb([
                        (out[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                        (out[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                        (out[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                    ]),
                );
            }
        }
    }
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }
    img.save(output_path)?;
    Ok(())
}

pub fn lut_summary_text(lut: &CubeLut) -> String {
    let kind = match &lut.data {
        CubeLutData::Lut1D { size, .. } => format!("1D ({size} entries)"),
        CubeLutData::Lut3D { size, .. } => format!("3D ({size}x{size}x{size})"),
    };
    format!("{} · {kind}", lut.title)
}

// ---------------------------------------------------------------------------
// 6. Batch Metadata Editor (Lossless FFmpeg Remux)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataFields {
    pub title: String,
    pub artist: String,
    pub comment: String,
    pub copyright: String,
    pub date: String,
}

pub fn build_metadata_ffmpeg_args(
    input: &Path,
    output: &Path,
    fields: &MetadataFields,
) -> Vec<String> {
    let mut args = vec![
        "-hide_banner".into(),
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().to_string(),
        "-map".into(),
        "0".into(),
        "-c".into(),
        "copy".into(),
    ];
    let pairs = [
        ("title", &fields.title),
        ("artist", &fields.artist),
        ("comment", &fields.comment),
        ("copyright", &fields.copyright),
        ("date", &fields.date),
    ];
    for (k, v) in pairs {
        if !v.trim().is_empty() {
            args.push("-metadata".into());
            args.push(format!("{k}={}", v.trim()));
        }
    }
    args.push(output.to_string_lossy().to_string());
    args
}

pub fn apply_batch_metadata(
    files: &[PathBuf],
    fields: &MetadataFields,
    ffmpeg_hint: Option<&Path>,
) -> Result<usize, UtilityError> {
    let ffmpeg = resolve_ffmpeg_path(ffmpeg_hint).ok_or(UtilityError::MissingFfmpeg)?;
    let mut updated = 0usize;

    for src in files {
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        let ext = src
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_else(|| "mp4".into());
        let out = src
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{stem}_meta.{ext}"));
        let args = build_metadata_ffmpeg_args(src, &out, fields);
        let status = Command::new(&ffmpeg).args(&args).output()?;
        if !status.status.success() {
            let err = String::from_utf8_lossy(&status.stderr).trim().to_string();
            return Err(UtilityError::FfmpegFailed(err));
        }
        updated += 1;
    }
    Ok(updated)
}

// ---------------------------------------------------------------------------
// 7. FFmpeg Command Generator Cookbook
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegRecipe {
    ProRes422Hq,
    ClientH264,
    AppleHevc,
    SeqToMp4,
    ExtractPngFrames,
    HighQualityGif,
    TrimLossless,
    StripAudio,
}

impl FfmpegRecipe {
    pub const ALL: [FfmpegRecipe; 8] = [
        Self::ProRes422Hq,
        Self::ClientH264,
        Self::AppleHevc,
        Self::SeqToMp4,
        Self::ExtractPngFrames,
        Self::HighQualityGif,
        Self::TrimLossless,
        Self::StripAudio,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::ProRes422Hq => "Master ProRes 422 HQ",
            Self::ClientH264 => "Client MP4 (H.264)",
            Self::AppleHevc => "Apple HEVC (H.265 hvc1)",
            Self::SeqToMp4 => "EXR Sequence -> MP4",
            Self::ExtractPngFrames => "Extract PNG Frames",
            Self::HighQualityGif => "Palette GIF Preview",
            Self::TrimLossless => "Lossless Trim",
            Self::StripAudio => "Strip Audio (Copy Video)",
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn generate_ffmpeg_command(
    recipe: FfmpegRecipe,
    input: &str,
    output: &str,
    fps: &str,
    crf: &str,
    trim_start: &str,
    trim_duration: &str,
    ffmpeg_hint: Option<&Path>,
) -> String {
    let bin = ffmpeg_hint
        .map(|p| p.display().to_string())
        .or_else(|| detect_ffmpeg_executable().map(|p| p.display().to_string()))
        .unwrap_or_else(|| "ffmpeg".into());

    let inp = if input.trim().is_empty() {
        "input.mov"
    } else {
        input.trim()
    };
    let out = if output.trim().is_empty() {
        match recipe {
            FfmpegRecipe::ProRes422Hq => "output_prores.mov",
            FfmpegRecipe::ExtractPngFrames => "frames_%04d.png",
            FfmpegRecipe::HighQualityGif => "preview.gif",
            _ => "output.mp4",
        }
    } else {
        output.trim()
    };
    let fps_v = if fps.trim().is_empty() { "24" } else { fps.trim() };
    let crf_v = if crf.trim().is_empty() { "18" } else { crf.trim() };
    let ss = if trim_start.trim().is_empty() {
        "00:00:00"
    } else {
        trim_start.trim()
    };
    let dur = if trim_duration.trim().is_empty() {
        "00:00:05"
    } else {
        trim_duration.trim()
    };

    match recipe {
        FfmpegRecipe::ProRes422Hq => format!(
            "{bin} -hide_banner -i \"{inp}\" -c:v prores_ks -profile:v 3 -pix_fmt yuv422p10le -c:a pcm_s16le \"{out}\""
        ),
        FfmpegRecipe::ClientH264 => format!(
            "{bin} -hide_banner -i \"{inp}\" -c:v libx264 -preset medium -crf {crf_v} -pix_fmt yuv420p -movflags +faststart -c:a aac -b:a 192k \"{out}\""
        ),
        FfmpegRecipe::AppleHevc => format!(
            "{bin} -hide_banner -i \"{inp}\" -c:v libx265 -preset medium -crf {crf_v} -pix_fmt yuv420p -tag:v hvc1 -movflags +faststart -c:a aac -b:a 192k \"{out}\""
        ),
        FfmpegRecipe::SeqToMp4 => format!(
            "{bin} -hide_banner -apply_trc iec61966_2_1 -framerate {fps_v} -start_number 1001 -i \"{inp}\" -c:v libx264 -crf {crf_v} -pix_fmt yuv420p -movflags +faststart \"{out}\""
        ),
        FfmpegRecipe::ExtractPngFrames => format!(
            "{bin} -hide_banner -i \"{inp}\" -vf fps={fps_v} \"{out}\""
        ),
        FfmpegRecipe::HighQualityGif => format!(
            "{bin} -hide_banner -i \"{inp}\" -vf \"fps=15,scale=720:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse\" \"{out}\""
        ),
        FfmpegRecipe::TrimLossless => format!(
            "{bin} -hide_banner -ss {ss} -t {dur} -i \"{inp}\" -c copy \"{out}\""
        ),
        FfmpegRecipe::StripAudio => format!(
            "{bin} -hide_banner -i \"{inp}\" -c:v copy -an \"{out}\""
        ),
    }
}

pub fn format_estimate_summary(est: &StorageRenderEstimate) -> String {
    format!(
        "{}/frame · Total {} · {:.1} MB/s",
        human_bytes(est.per_frame_bytes),
        human_bytes(est.total_bytes),
        est.data_rate_mb_s
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn calculators_produce_accurate_studio_values() {
        let est = calculate_storage_and_render_time(
            1920,
            1080,
            240,
            24.0,
            StorageFormat::Exr16fZip,
            15.0,
            4,
        );
        assert!(est.per_frame_bytes > 5_000_000);
        assert!((est.sequence_duration_secs - 10.0).abs() < 1e-6);
        assert!((est.wall_clock_secs - 900.0).abs() < 1e-6);

        assert_eq!(parse_smpte_to_frames("00:01:00:00", 24.0), Some(1440));
        let tc = convert_timecode_and_fps(240, 24.0, 30.0);
        assert_eq!(tc.timecode, "00:00:10:00");
        assert_eq!(tc.retimed_frames, 300);

        let asp = calculate_aspect_and_scale(3840, 2160, 1920);
        assert_eq!(asp.ratio_reduced, "16:9");
        assert_eq!((asp.scaled_width, asp.scaled_height), (1920, 1080));
    }

    #[test]
    fn finds_duplicate_assets_and_converts_lut_to_3d_and_hald_png() {
        let dir = tempdir().unwrap();
        let data = b"identical-render-asset-payload-0123456789";
        fs::write(dir.path().join("tex_a.png"), data).unwrap();
        fs::write(dir.path().join("tex_b.png"), data).unwrap();
        fs::write(dir.path().join("unique.png"), b"unique-content").unwrap();

        let dup = find_duplicate_assets(dir.path(), 1, Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(dup.files_scanned, 3);
        assert_eq!(dup.groups.len(), 1);
        assert_eq!(dup.groups[0].files.len(), 2);
        assert_eq!(dup.total_wasted_bytes, data.len() as u64);

        // LUT converter test: parse 1D LUT -> export resampled 3D .cube & HaldCLUT PNG
        let lut_1d = "TITLE \"Boost\"\nLUT_1D_SIZE 2\n0.0 0.0 0.0\n1.0 0.9 0.8\n";
        let lut = CubeLut::parse(lut_1d, "Boost").unwrap();
        let out_cube = dir.path().join("converted_17.cube");
        let out_hald = dir.path().join("hald.png");
        export_resampled_cube_3d(&lut, 5, &out_cube).unwrap();
        export_hald_clut_png(&lut, &out_hald).unwrap();

        let reparsed = CubeLut::from_file(&out_cube).unwrap();
        let sample = reparsed.apply([1.0, 1.0, 1.0]);
        assert!((sample[1] - 0.9).abs() < 1e-3);
        assert_eq!(image::image_dimensions(&out_hald).unwrap(), (512, 512));

        let cmd = generate_ffmpeg_command(
            FfmpegRecipe::AppleHevc,
            "master.mov",
            "review.mp4",
            "24",
            "20",
            "",
            "",
            None,
        );
        assert!(cmd.contains("libx265") && cmd.contains("hvc1"));
    }
}
