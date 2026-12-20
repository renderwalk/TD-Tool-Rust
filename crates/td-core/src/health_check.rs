use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use image::GenericImageView;
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::transcoder::is_image_file;

#[derive(Debug, Error)]
pub enum HealthCheckError {
    #[error("Directory does not exist: {0}")]
    MissingDirectory(PathBuf),
    #[error("No numbered image sequence frames found in: {0}")]
    NoSequenceFound(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckOptions {
    pub directory: PathBuf,
    /// Optional explicit expected start/end frame; if None, uses detected min..=max.
    pub expected_start: Option<i64>,
    pub expected_end: Option<i64>,
    pub check_missing: bool,
    pub check_duplicates: bool,
    pub check_corrupt: bool,
    pub check_consistency: bool,
    pub check_black: bool,
    pub check_frozen: bool,
    /// Average luma (0.0..=1.0) below which a frame is flagged as black.
    pub black_threshold: f32,
    /// Mean absolute pixel difference (0.0..=1.0) below which consecutive frames are flagged frozen.
    pub frozen_threshold: f32,
}

impl Default for HealthCheckOptions {
    fn default() -> Self {
        Self {
            directory: PathBuf::new(),
            expected_start: None,
            expected_end: None,
            check_missing: true,
            check_duplicates: true,
            check_corrupt: true,
            check_consistency: true,
            check_black: true,
            check_frozen: true,
            black_threshold: 0.004,
            frozen_threshold: 0.0005,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IssueKind {
    Missing,
    Duplicate,
    ZeroByte,
    Corrupt,
    ResolutionMismatch,
    ColorMismatch,
    BlackFrame,
    FrozenFrame,
}

impl IssueKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Missing => "Missing",
            Self::Duplicate => "Duplicate",
            Self::ZeroByte => "Zero-Byte",
            Self::Corrupt => "Corrupt",
            Self::ResolutionMismatch => "Resolution",
            Self::ColorMismatch => "Bit Depth / Channels",
            Self::BlackFrame => "Black Frame",
            Self::FrozenFrame => "Frozen Frame",
        }
    }

    pub fn needs_rerender(&self) -> bool {
        matches!(
            self,
            Self::Missing
                | Self::ZeroByte
                | Self::Corrupt
                | Self::ResolutionMismatch
                | Self::ColorMismatch
                | Self::BlackFrame
                | Self::FrozenFrame
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameIssue {
    pub frame: i64,
    pub kind: IssueKind,
    pub file_path: Option<PathBuf>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRangeSpan {
    pub start: i64,
    pub end: i64,
}

impl FrameRangeSpan {
    pub fn count(&self) -> usize {
        if self.end >= self.start {
            (self.end - self.start + 1) as usize
        } else {
            0
        }
    }

    pub fn label(&self) -> String {
        if self.start == self.end {
            format!("{}", self.start)
        } else {
            format!("{}-{}", self.start, self.end)
        }
    }
}

#[derive(Debug, Clone)]
pub struct HealthReport {
    pub sequence_label: String,
    pub directory: PathBuf,
    pub start_frame: i64,
    pub end_frame: i64,
    pub total_expected: usize,
    pub files_scanned: usize,
    pub baseline_resolution: Option<(u32, u32)>,
    pub baseline_color: Option<String>,
    pub issues: Vec<FrameIssue>,
    pub rerender_frames: Vec<i64>,
    pub rerender_ranges: Vec<FrameRangeSpan>,
    pub elapsed_secs: f64,
}

impl HealthReport {
    pub fn is_healthy(&self) -> bool {
        self.issues.is_empty()
    }

    pub fn count_by_kind(&self, kind: IssueKind) -> usize {
        self.issues.iter().filter(|i| i.kind == kind).count()
    }

    pub fn rerender_summary(&self) -> String {
        if self.rerender_ranges.is_empty() {
            "None".into()
        } else {
            self.rerender_ranges
                .iter()
                .map(FrameRangeSpan::label)
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

#[derive(Debug, Clone)]
pub enum HealthCheckEvent {
    Progress {
        completed: usize,
        total: usize,
    },
    Finished(HealthReport),
    Cancelled,
    Error(String),
}

/// Compact a sorted or unsorted list of frame numbers into contiguous spans (e.g. `1001-1003, 1007`).
pub fn compact_frame_ranges(frames: &[i64]) -> Vec<FrameRangeSpan> {
    let unique: BTreeSet<i64> = frames.iter().copied().collect();
    let mut spans: Vec<FrameRangeSpan> = Vec::new();
    for f in unique {
        if let Some(last) = spans.last_mut()
            && f == last.end + 1
        {
            last.end = f;
            continue;
        }
        spans.push(FrameRangeSpan { start: f, end: f });
    }
    spans
}

/// Quick single-file integrity check used by Render Queue to skip already-completed valid frames.
pub fn verify_frame_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    match image::image_dimensions(path) {
        Ok((w, h)) if w > 0 && h > 0 => {
            // Confirm pixel payload decodes cleanly too
            image::open(path).is_ok()
        }
        _ => false,
    }
}

struct FrameAnalysis {
    frame: i64,
    path: PathBuf,
    size_bytes: u64,
    width: u32,
    height: u32,
    color_label: String,
    corrupt_error: Option<String>,
    mean_luma: f32,
    max_luma: f32,
    /// Compact 64x64 grayscale thumbnail for fast frozen-frame delta comparison.
    thumb_luma: Vec<f32>,
}

fn format_color_type(ct: image::ColorType) -> String {
    match ct {
        image::ColorType::L8 => "Gray 8-bit (1ch)".into(),
        image::ColorType::La8 => "GrayA 8-bit (2ch)".into(),
        image::ColorType::Rgb8 => "RGB 8-bit (3ch)".into(),
        image::ColorType::Rgba8 => "RGBA 8-bit (4ch)".into(),
        image::ColorType::L16 => "Gray 16-bit (1ch)".into(),
        image::ColorType::La16 => "GrayA 16-bit (2ch)".into(),
        image::ColorType::Rgb16 => "RGB 16-bit (3ch)".into(),
        image::ColorType::Rgba16 => "RGBA 16-bit (4ch)".into(),
        image::ColorType::Rgb32F => "RGB 32f (3ch)".into(),
        image::ColorType::Rgba32F => "RGBA 32f (4ch)".into(),
        other => format!("{other:?}"),
    }
}

fn analyze_single_frame(
    frame: i64,
    path: &Path,
    need_pixels: bool,
) -> FrameAnalysis {
    let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size_bytes == 0 {
        return FrameAnalysis {
            frame,
            path: path.to_path_buf(),
            size_bytes: 0,
            width: 0,
            height: 0,
            color_label: String::new(),
            corrupt_error: None,
            mean_luma: 0.0,
            max_luma: 0.0,
            thumb_luma: Vec::new(),
        };
    }

    if !need_pixels {
        return match image::open(path) {
            Ok(img) => {
                let (w, h) = img.dimensions();
                FrameAnalysis {
                    frame,
                    path: path.to_path_buf(),
                    size_bytes,
                    width: w,
                    height: h,
                    color_label: format_color_type(img.color()),
                    corrupt_error: None,
                    mean_luma: 1.0,
                    max_luma: 1.0,
                    thumb_luma: Vec::new(),
                }
            }
            Err(e) => FrameAnalysis {
                frame,
                path: path.to_path_buf(),
                size_bytes,
                width: 0,
                height: 0,
                color_label: String::new(),
                corrupt_error: Some(e.to_string()),
                mean_luma: 0.0,
                max_luma: 0.0,
                thumb_luma: Vec::new(),
            },
        };
    }

    match image::open(path) {
        Ok(img) => {
            let (w, h) = img.dimensions();
            let color_label = format_color_type(img.color());
            // Downsample to 64x64 for blazing-fast black & frozen detection regardless of 4K/8K input
            let small = img.thumbnail_exact(64, 64).to_rgb32f();
            let mut sum = 0.0f64;
            let mut max_l = 0.0f32;
            let mut thumb = Vec::with_capacity(64 * 64);
            for px in small.pixels() {
                let luma = 0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2];
                sum += luma as f64;
                if luma > max_l {
                    max_l = luma;
                }
                thumb.push(luma);
            }
            let mean_luma = if thumb.is_empty() {
                0.0
            } else {
                (sum / thumb.len() as f64) as f32
            };
            FrameAnalysis {
                frame,
                path: path.to_path_buf(),
                size_bytes,
                width: w,
                height: h,
                color_label,
                corrupt_error: None,
                mean_luma,
                max_luma: max_l,
                thumb_luma: thumb,
            }
        }
        Err(e) => FrameAnalysis {
            frame,
            path: path.to_path_buf(),
            size_bytes,
            width: 0,
            height: 0,
            color_label: String::new(),
            corrupt_error: Some(e.to_string()),
            mean_luma: 0.0,
            max_luma: 0.0,
            thumb_luma: Vec::new(),
        },
    }
}

/// Run a full parallel image sequence health check.
pub fn run_health_check(
    opts: &HealthCheckOptions,
    cancel: Arc<AtomicBool>,
    progress_tx: Option<Sender<HealthCheckEvent>>,
) -> Result<HealthReport, HealthCheckError> {
    let started = Instant::now();
    if !opts.directory.is_dir() {
        return Err(HealthCheckError::MissingDirectory(opts.directory.clone()));
    }

    let re = Regex::new(r"^(.*?)(\d+)\.([A-Za-z0-9]+)$").expect("valid sequence regex");

    // Collect all numbered image files in the directory
    let mut by_prefix: BTreeMap<String, Vec<(i64, PathBuf, String, usize)>> = BTreeMap::new();
    for entry in fs::read_dir(&opts.directory)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || !is_image_file(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if let Some(c) = re.captures(&name)
            && let Ok(frame_num) = c[2].parse::<i64>()
        {
            let prefix = c[1].to_string();
            let ext = c[3].to_string();
            let pad = c[2].len();
            by_prefix
                .entry(prefix)
                .or_default()
                .push((frame_num, path, ext, pad));
        }
    }

    // Pick the dominant sequence (largest file count) in the directory
    let (prefix, entries) = by_prefix
        .into_iter()
        .max_by_key(|(_, list)| list.len())
        .ok_or_else(|| HealthCheckError::NoSequenceFound(opts.directory.clone()))?;

    let sample_ext = entries[0].2.clone();
    let sample_pad = entries[0].3;
    let hashes = "#".repeat(sample_pad.max(1));
    let sequence_label = format!("{prefix}{hashes}.{sample_ext}");

    // Group files by frame number to catch duplicates (e.g. shot_1.png & shot_0001.png or .exr + .png)
    let mut by_frame: BTreeMap<i64, Vec<PathBuf>> = BTreeMap::new();
    for (frame_num, path, _, _) in entries {
        by_frame.entry(frame_num).or_default().push(path);
    }

    let min_found = *by_frame.keys().next().unwrap();
    let max_found = *by_frame.keys().next_back().unwrap();
    let start_frame = opts.expected_start.unwrap_or(min_found);
    let end_frame = opts.expected_end.unwrap_or(max_found).max(start_frame);

    let mut issues: Vec<FrameIssue> = Vec::new();

    // 1. Check missing frames
    if opts.check_missing {
        for f in start_frame..=end_frame {
            if !by_frame.contains_key(&f) {
                issues.push(FrameIssue {
                    frame: f,
                    kind: IssueKind::Missing,
                    file_path: None,
                    detail: format!("Frame {f} is missing from sequence"),
                });
            }
        }
    }

    // 2. Check duplicate frame numbers & build primary scan list
    let mut primary_files: Vec<(i64, PathBuf)> = Vec::with_capacity(by_frame.len());
    for (frame_num, mut paths) in by_frame {
        paths.sort();
        if opts.check_duplicates && paths.len() > 1 {
            let names: Vec<String> = paths
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .collect();
            issues.push(FrameIssue {
                frame: frame_num,
                kind: IssueKind::Duplicate,
                file_path: paths.first().cloned(),
                detail: format!("Multiple files for frame {frame_num}: {}", names.join(", ")),
            });
        }
        if let Some(first) = paths.into_iter().next() {
            primary_files.push((frame_num, first));
        }
    }

    // 3. Parallel decode & per-frame analysis across all CPU cores
    let total_files = primary_files.len();
    let done_counter = Arc::new(AtomicUsize::new(0));
    let need_pixels = opts.check_black || opts.check_frozen;
    let should_decode = opts.check_corrupt || opts.check_consistency || need_pixels;

    let mut analyses: Vec<FrameAnalysis> = if should_decode {
        primary_files
            .par_iter()
            .filter_map(|(frame_num, path)| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let result = analyze_single_frame(*frame_num, path, need_pixels);
                let completed = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(tx) = &progress_tx
                    && (completed == total_files || completed.is_multiple_of(4))
                {
                    let _ = tx.send(HealthCheckEvent::Progress {
                        completed,
                        total: total_files,
                    });
                }
                Some(result)
            })
            .collect()
    } else {
        Vec::new()
    };

    if cancel.load(Ordering::Relaxed) {
        if let Some(tx) = &progress_tx {
            let _ = tx.send(HealthCheckEvent::Cancelled);
        }
        return Ok(HealthReport {
            sequence_label,
            directory: opts.directory.clone(),
            start_frame,
            end_frame,
            total_expected: (end_frame - start_frame + 1).max(0) as usize,
            files_scanned: analyses.len(),
            baseline_resolution: None,
            baseline_color: None,
            issues: Vec::new(),
            rerender_frames: Vec::new(),
            rerender_ranges: Vec::new(),
            elapsed_secs: started.elapsed().as_secs_f64(),
        });
    }

    analyses.sort_by_key(|a| a.frame);

    // Determine dominant baseline resolution and color depth across valid frames
    let mut res_counts: HashMap<(u32, u32), usize> = HashMap::new();
    let mut color_counts: HashMap<String, usize> = HashMap::new();
    for a in &analyses {
        if a.size_bytes > 0 && a.corrupt_error.is_none() && a.width > 0 {
            *res_counts.entry((a.width, a.height)).or_insert(0) += 1;
            *color_counts.entry(a.color_label.clone()).or_insert(0) += 1;
        }
    }
    let baseline_resolution = res_counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(r, _)| r);
    let baseline_color = color_counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(c, _)| c);

    // 4. Evaluate zero-byte, corrupt, consistency, black, and frozen checks
    let mut prev_valid: Option<&FrameAnalysis> = None;
    for a in &analyses {
        if a.size_bytes == 0 {
            if opts.check_corrupt {
                issues.push(FrameIssue {
                    frame: a.frame,
                    kind: IssueKind::ZeroByte,
                    file_path: Some(a.path.clone()),
                    detail: "File is 0 bytes (empty render output)".into(),
                });
            }
            prev_valid = None;
            continue;
        }

        if let Some(err) = &a.corrupt_error {
            if opts.check_corrupt {
                issues.push(FrameIssue {
                    frame: a.frame,
                    kind: IssueKind::Corrupt,
                    file_path: Some(a.path.clone()),
                    detail: format!("Corrupt / unreadable image: {err}"),
                });
            }
            prev_valid = None;
            continue;
        }

        if opts.check_consistency {
            if let Some((bw, bh)) = baseline_resolution
                && (a.width, a.height) != (bw, bh)
            {
                issues.push(FrameIssue {
                    frame: a.frame,
                    kind: IssueKind::ResolutionMismatch,
                    file_path: Some(a.path.clone()),
                    detail: format!("Resolution {}x{} differs from baseline {bw}x{bh}", a.width, a.height),
                });
            }
            if let Some(bc) = &baseline_color
                && &a.color_label != bc
            {
                issues.push(FrameIssue {
                    frame: a.frame,
                    kind: IssueKind::ColorMismatch,
                    file_path: Some(a.path.clone()),
                    detail: format!("Format '{}' differs from baseline '{bc}'", a.color_label),
                });
            }
        }

        let is_black = opts.check_black
            && a.mean_luma <= opts.black_threshold
            && a.max_luma <= (opts.black_threshold * 3.0).max(0.01);
        if is_black {
            issues.push(FrameIssue {
                frame: a.frame,
                kind: IssueKind::BlackFrame,
                file_path: Some(a.path.clone()),
                detail: format!(
                    "Near-black frame (mean luma {:.4}, max {:.4})",
                    a.mean_luma, a.max_luma
                ),
            });
        }

        if opts.check_frozen
            && !is_black
            && let Some(prev) = prev_valid
            && prev.frame + 1 == a.frame
            && !prev.thumb_luma.is_empty()
            && prev.thumb_luma.len() == a.thumb_luma.len()
        {
            let diff_sum: f64 = prev
                .thumb_luma
                .iter()
                .zip(a.thumb_luma.iter())
                .map(|(p, c)| (p - c).abs() as f64)
                .sum();
            let mad = (diff_sum / a.thumb_luma.len() as f64) as f32;
            if mad <= opts.frozen_threshold {
                issues.push(FrameIssue {
                    frame: a.frame,
                    kind: IssueKind::FrozenFrame,
                    file_path: Some(a.path.clone()),
                    detail: format!(
                        "Identical/frozen vs frame {} (diff {:.5})",
                        prev.frame, mad
                    ),
                });
            }
        }

        prev_valid = Some(a);
    }

    issues.sort_by_key(|i| (i.frame, i.kind as u8));

    let rerender_set: BTreeSet<i64> = issues
        .iter()
        .filter(|i| i.kind.needs_rerender())
        .map(|i| i.frame)
        .collect();
    let rerender_frames: Vec<i64> = rerender_set.into_iter().collect();
    let rerender_ranges = compact_frame_ranges(&rerender_frames);

    let report = HealthReport {
        sequence_label,
        directory: opts.directory.clone(),
        start_frame,
        end_frame,
        total_expected: (end_frame - start_frame + 1).max(0) as usize,
        files_scanned: total_files,
        baseline_resolution,
        baseline_color,
        issues,
        rerender_frames,
        rerender_ranges,
        elapsed_secs: started.elapsed().as_secs_f64(),
    };

    if let Some(tx) = &progress_tx {
        let _ = tx.send(HealthCheckEvent::Finished(report.clone()));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};
    use tempfile::tempdir;

    fn write_rgb_png(path: &Path, w: u32, h: u32, val: u8) {
        let mut img = RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgb([
                val.saturating_add((x % 40) as u8),
                val.saturating_add((y % 40) as u8),
                val,
            ]);
        }
        img.save(path).unwrap();
    }

    #[test]
    fn detects_missing_duplicate_zero_corrupt_mismatch_black_and_frozen_frames() {
        let dir = tempdir().unwrap();

        // Frame 1001: healthy baseline (64x32 RGB8)
        write_rgb_png(&dir.path().join("sh010_1001.png"), 64, 32, 60);
        // Frame 1002: healthy baseline (different color)
        write_rgb_png(&dir.path().join("sh010_1002.png"), 64, 32, 110);
        // Frame 1003: FROZEN (identical to 1002!)
        write_rgb_png(&dir.path().join("sh010_1003.png"), 64, 32, 110);
        // Frame 1004: MISSING!
        // Frame 1005: ZERO-BYTE
        fs::write(dir.path().join("sh010_1005.png"), b"").unwrap();
        // Frame 1006: CORRUPT
        fs::write(dir.path().join("sh010_1006.png"), b"not a valid png file").unwrap();
        // Frame 1007: RESOLUTION MISMATCH (32x16 instead of 64x32)
        write_rgb_png(&dir.path().join("sh010_1007.png"), 32, 16, 150);
        // Frame 1008: BLACK FRAME
        let black = RgbImage::from_pixel(64, 32, Rgb([0, 0, 0]));
        black.save(dir.path().join("sh010_1008.png")).unwrap();
        // Frame 1009: COLOR/CHANNEL MISMATCH (RGBA8 instead of RGB8) + DUPLICATE (.jpg)
        let rgba = RgbaImage::from_pixel(64, 32, Rgba([180, 120, 90, 255]));
        rgba.save(dir.path().join("sh010_1009.png")).unwrap();
        write_rgb_png(&dir.path().join("sh010_1009.jpg"), 64, 32, 180);
        // Frame 1010: healthy baseline
        write_rgb_png(&dir.path().join("sh010_1010.png"), 64, 32, 200);

        let opts = HealthCheckOptions {
            directory: dir.path().to_path_buf(),
            ..Default::default()
        };
        let report = run_health_check(&opts, Arc::new(AtomicBool::new(false)), None).unwrap();

        assert_eq!(report.start_frame, 1001);
        assert_eq!(report.end_frame, 1010);
        assert_eq!(report.baseline_resolution, Some((64, 32)));
        assert_eq!(report.count_by_kind(IssueKind::Missing), 1);
        assert_eq!(report.count_by_kind(IssueKind::Duplicate), 1);
        assert_eq!(report.count_by_kind(IssueKind::ZeroByte), 1);
        assert_eq!(report.count_by_kind(IssueKind::Corrupt), 1);
        assert_eq!(report.count_by_kind(IssueKind::ResolutionMismatch), 1);
        assert_eq!(report.count_by_kind(IssueKind::BlackFrame), 1);
        assert_eq!(report.count_by_kind(IssueKind::FrozenFrame), 1);
        assert!(report.rerender_frames.contains(&1003));
        assert!(report.rerender_frames.contains(&1004));
        assert!(report.rerender_frames.contains(&1005));
        assert!(report.rerender_frames.contains(&1006));
        assert!(report.rerender_frames.contains(&1007));
        assert!(report.rerender_frames.contains(&1008));

        let spans = compact_frame_ranges(&[1001, 1002, 1003, 1007, 1010, 1011]);
        assert_eq!(
            spans.iter().map(FrameRangeSpan::label).collect::<Vec<_>>(),
            vec!["1001-1003", "1007", "1010-1011"]
        );
    }
}
