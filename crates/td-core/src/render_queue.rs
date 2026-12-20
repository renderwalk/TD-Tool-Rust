use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use chrono::Local;
use directories::ProjectDirs;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::health_check::verify_frame_file;
use crate::transcoder::is_image_file;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("Renderer executable is not set")]
    MissingExecutable,
    #[error("Project / scene file is not set")]
    MissingProjectFile,
    #[error("Invalid custom command arguments: {0}")]
    InvalidArgs(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RendererKind {
    #[default]
    Blender,
    Maya,
    Houdini,
    Cinema4D,
    Arnold,
    AfterEffects,
    Nuke,
    Custom,
}

impl RendererKind {
    pub const ALL: [RendererKind; 8] = [
        Self::Blender,
        Self::Maya,
        Self::Houdini,
        Self::Cinema4D,
        Self::Arnold,
        Self::AfterEffects,
        Self::Nuke,
        Self::Custom,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Blender => "Blender",
            Self::Maya => "Maya",
            Self::Houdini => "Houdini (husk)",
            Self::Cinema4D => "Cinema 4D",
            Self::Arnold => "Arnold (kick)",
            Self::AfterEffects => "After Effects",
            Self::Nuke => "Nuke",
            Self::Custom => "Custom CLI",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Blender => "Blender",
            Self::Maya => "Maya",
            Self::Houdini => "Houdini",
            Self::Cinema4D => "C4D",
            Self::Arnold => "Arnold",
            Self::AfterEffects => "AE",
            Self::Nuke => "Nuke",
            Self::Custom => "Custom",
        }
    }

    pub fn scene_hint(&self) -> &'static str {
        match self {
            Self::Blender => ".blend scene file",
            Self::Maya => ".ma / .mb Maya scene",
            Self::Houdini => ".usd / .usda / .usdc stage",
            Self::Cinema4D => ".c4d project file",
            Self::Arnold => ".ass Arnold scene source",
            Self::AfterEffects => ".aep After Effects project",
            Self::Nuke => ".nk Nuke script",
            Self::Custom => "scene or project file",
        }
    }

    /// Available render engine choices `(Display Label, CLI flag value)` for this renderer.
    pub fn engine_options(&self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Blender => &[
                ("Scene Default", ""),
                ("Cycles", "CYCLES"),
                ("EEVEE Next", "BLENDER_EEVEE_NEXT"),
                ("Workbench", "BLENDER_WORKBENCH"),
            ],
            Self::Maya => &[
                ("Scene Default", ""),
                ("Arnold", "arnold"),
                ("Maya Software", "sw"),
                ("Hardware 2.0", "hw2"),
                ("V-Ray", "vray"),
                ("RenderMan", "renderman"),
                ("Redshift", "redshift"),
            ],
            Self::Houdini => &[
                ("Scene Default", ""),
                ("Karma CPU", "BRAY_HdKarma"),
                ("Karma XPU", "BRAY_HdKarmaXPU"),
                ("Storm GL", "HdStormRendererPlugin"),
                ("Arnold", "HdArnoldRendererPlugin"),
            ],
            _ => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagPreset {
    pub name: String,
    pub renderer: RendererKind,
    pub flags: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub output_pattern: String,
}

pub fn default_flag_presets() -> Vec<FlagPreset> {
    vec![
        FlagPreset {
            name: "Cycles EXR MultiLayer".into(),
            renderer: RendererKind::Blender,
            flags: "-F OPEN_EXR_MULTILAYER -t 0".into(),
            engine: "CYCLES".into(),
            output_pattern: "render_####".into(),
        },
        FlagPreset {
            name: "Fast PNG Preview".into(),
            renderer: RendererKind::Blender,
            flags: "-F PNG -t 0".into(),
            engine: "BLENDER_EEVEE_NEXT".into(),
            output_pattern: "preview_####".into(),
        },
        FlagPreset {
            name: "Arnold Verbose EXR".into(),
            renderer: RendererKind::Maya,
            flags: "-v 4 -rt 0 -of exr".into(),
            engine: "arnold".into(),
            output_pattern: String::new(),
        },
        FlagPreset {
            name: "Maya SW High Quality".into(),
            renderer: RendererKind::Maya,
            flags: "-verb -n 0 -of png".into(),
            engine: "sw".into(),
            output_pattern: String::new(),
        },
        FlagPreset {
            name: "Karma XPU 128 Samples".into(),
            renderer: RendererKind::Houdini,
            flags: "--engine xpu --samples 128 -V 2".into(),
            engine: "BRAY_HdKarmaXPU".into(),
            output_pattern: "karma.$F4.exr".into(),
        },
        FlagPreset {
            name: "C4D All Threads".into(),
            renderer: RendererKind::Cinema4D,
            flags: "-threads 0".into(),
            engine: String::new(),
            output_pattern: "render_".into(),
        },
        FlagPreset {
            name: "Kick EXR AA6".into(),
            renderer: RendererKind::Arnold,
            flags: "-v 4 -t 0 -set options.AA_samples 6".into(),
            engine: String::new(),
            output_pattern: "beauty.exr".into(),
        },
        FlagPreset {
            name: "AE Best + Lossless".into(),
            renderer: RendererKind::AfterEffects,
            flags: r#"-v ERRORS_AND_PROGRESS -RStemplate "Best Settings" -OMtemplate "Lossless""#
                .into(),
            engine: String::new(),
            output_pattern: "comp.mov".into(),
        },
        FlagPreset {
            name: "Nuke GPU Verbose".into(),
            renderer: RendererKind::Nuke,
            flags: "-V 2 --gpu".into(),
            engine: String::new(),
            output_pattern: String::new(),
        },
        FlagPreset {
            name: "Custom Placeholder Example".into(),
            renderer: RendererKind::Custom,
            flags: "-i {scene} -o {output} --start {start} --end {end}".into(),
            engine: String::new(),
            output_pattern: "out_####.exr".into(),
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderMode {
    Animation,
    SingleFrame(i32),
    FrameRange { start: i32, end: i32, step: i32 },
}

impl RenderMode {
    pub fn label(&self) -> String {
        match self {
            Self::Animation => "Scene Range".into(),
            Self::SingleFrame(f) => format!("Frame {f}"),
            Self::FrameRange { start, end, step } => {
                if *step <= 1 {
                    format!("Frames {start}..{end}")
                } else {
                    format!("Frames {start}..{end} step {step}")
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobStatus {
    Pending,
    Running,
    Completed,
    Failed { exit_code: Option<i32>, message: String },
    Cancelled,
}

impl JobStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Rendering",
            Self::Completed => "Done",
            Self::Failed { .. } => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

fn default_max_retries() -> u32 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderJob {
    pub id: u64,
    pub renderer: RendererKind,
    pub project_file: PathBuf,
    pub executable: PathBuf,
    pub render_mode: RenderMode,
    pub output_dir: Option<PathBuf>,
    pub output_pattern: String,
    /// Renderer-specific engine CLI identifier (empty = scene default).
    pub engine: String,
    pub extra_args: String,
    pub status: JobStatus,
    pub elapsed_secs: Option<f64>,
    #[serde(default)]
    pub skip_verified_frames: bool,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default)]
    pub frames_completed: usize,
    #[serde(default)]
    pub frames_skipped: usize,
    #[serde(default)]
    pub frames_total: usize,
}

impl RenderJob {
    pub fn display_name(&self) -> String {
        self.project_file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.project_file.display().to_string())
    }

    pub fn expected_frame_count(&self) -> Option<usize> {
        match self.render_mode {
            RenderMode::Animation => None,
            RenderMode::SingleFrame(_) => Some(1),
            RenderMode::FrameRange { start, end, step } => {
                if end < start {
                    Some(0)
                } else {
                    let s = step.max(1) as usize;
                    Some(((end - start) as usize) / s + 1)
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderHistoryEntry {
    pub timestamp: String,
    pub renderer: RendererKind,
    pub engine: String,
    pub scene_name: String,
    pub frames_rendered: usize,
    pub total_secs: f64,
    pub avg_secs_per_frame: f64,
}

#[derive(Debug, Clone, Default)]
pub struct RenderStatsSummary {
    pub total_jobs: usize,
    pub total_frames: usize,
    pub avg_secs_per_frame: Option<f64>,
}

pub fn summarize_render_history(
    history: &[RenderHistoryEntry],
    renderer_filter: Option<RendererKind>,
) -> RenderStatsSummary {
    let mut total_jobs = 0usize;
    let mut total_frames = 0usize;
    let mut total_secs = 0.0f64;
    for entry in history {
        if let Some(r) = renderer_filter
            && entry.renderer != r
        {
            continue;
        }
        total_jobs += 1;
        total_frames += entry.frames_rendered;
        total_secs += entry.total_secs;
    }
    let avg_secs_per_frame = if total_frames > 0 {
        Some(total_secs / total_frames as f64)
    } else {
        None
    };
    RenderStatsSummary {
        total_jobs,
        total_frames,
        avg_secs_per_frame,
    }
}

pub fn format_duration_human(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        let m = total / 60;
        let s = total % 60;
        format!("{m}m {s:02}s")
    } else {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        format!("{h}h {m:02}m")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedQueueState {
    pub jobs: Vec<RenderJob>,
    pub interrupted: bool,
}

pub fn queue_state_path() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "renderwalk", "TD-Tool")?;
    Some(dirs.config_dir().join("render_queue_state.json"))
}

pub fn save_queue_state_to(path: &Path, jobs: &[RenderJob], interrupted: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let state = SavedQueueState {
        jobs: jobs.to_vec(),
        interrupted,
    };
    let json = serde_json::to_string_pretty(&state)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(path, json)
}

pub fn load_queue_state_from(path: &Path) -> Option<SavedQueueState> {
    let raw = fs::read_to_string(path).ok()?;
    let mut state: SavedQueueState = serde_json::from_str(&raw).ok()?;
    let mut had_running = false;
    for job in &mut state.jobs {
        if job.status == JobStatus::Running {
            job.status = JobStatus::Pending;
            had_running = true;
        }
    }
    if had_running {
        state.interrupted = true;
    }
    Some(state)
}

pub fn save_queue_state(jobs: &[RenderJob], interrupted: bool) {
    if let Some(path) = queue_state_path() {
        let _ = save_queue_state_to(&path, jobs, interrupted);
    }
}

pub fn load_queue_state() -> Option<SavedQueueState> {
    let path = queue_state_path()?;
    load_queue_state_from(&path)
}

pub fn clear_queue_state() {
    if let Some(path) = queue_state_path() {
        let _ = fs::remove_file(path);
    }
}

#[derive(Debug, Clone)]
pub enum RenderEvent {
    JobStarted { job_id: u64, command: String },
    Log { job_id: u64, line: String },
    FrameProgress {
        job_id: u64,
        completed: usize,
        skipped: usize,
        total: usize,
        eta_secs: Option<f64>,
    },
    HistoryRecorded(RenderHistoryEntry),
    JobFinished {
        job_id: u64,
        status: JobStatus,
        elapsed_secs: f64,
    },
    QueueCompleted,
}

/// Resolves macOS `.app` bundles into their inner CLI executable.
pub fn resolve_executable_path(path: &Path) -> PathBuf {
    let is_app_bundle = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"));
    if is_app_bundle {
        // Maya.app puts `Render` under Contents/bin/Render
        let maya_render = path.join("Contents").join("bin").join("Render");
        if maya_render.is_file() {
            return maya_render;
        }
        let macos_dir = path.join("Contents").join("MacOS");
        for candidate in ["Blender", "blender", "Commandline"] {
            let p = macos_dir.join(candidate);
            if p.is_file() {
                return p;
            }
        }
        if let Some(stem) = path.file_stem() {
            let p = macos_dir.join(stem);
            if p.is_file() {
                return p;
            }
        }
        if let Ok(entries) = std::fs::read_dir(&macos_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    return p;
                }
            }
        }
        return macos_dir.join("Blender");
    }
    path.to_path_buf()
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var("PATH").ok()?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Auto-detect common Blender installations across macOS, Windows, and Linux.
pub fn detect_blender_executables() -> Vec<PathBuf> {
    let mut found = Vec::new();

    #[cfg(target_os = "macos")]
    {
        for c in [
            "/Applications/Blender.app/Contents/MacOS/Blender",
            "/Applications/Blender.app/Contents/MacOS/blender",
        ] {
            let p = PathBuf::from(c);
            if p.is_file() && !found.contains(&p) {
                found.push(p);
            }
        }
        if let Ok(entries) = std::fs::read_dir("/Applications") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("blender") && name.ends_with(".app") {
                    let resolved = resolve_executable_path(&entry.path());
                    if resolved.is_file() && !found.contains(&resolved) {
                        found.push(resolved);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let base = PathBuf::from(r"C:\Program Files\Blender Foundation");
        if let Ok(entries) = std::fs::read_dir(base) {
            for entry in entries.flatten() {
                let exe = entry.path().join("blender.exe");
                if exe.is_file() && !found.contains(&exe) {
                    found.push(exe);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        for c in ["/usr/bin/blender", "/usr/local/bin/blender", "/snap/bin/blender"] {
            let p = PathBuf::from(c);
            if p.is_file() && !found.contains(&p) {
                found.push(p);
            }
        }
    }

    if let Some(p) = find_in_path(&["blender", "blender.exe"])
        && !found.contains(&p)
    {
        found.push(p);
    }

    found
}

/// Auto-detect executable for any supported renderer kind.
pub fn detect_renderer_executable(kind: RendererKind) -> Option<PathBuf> {
    match kind {
        RendererKind::Blender => detect_blender_executables().into_iter().next(),
        RendererKind::Maya => {
            #[cfg(target_os = "macos")]
            if let Ok(entries) = std::fs::read_dir("/Applications/Autodesk") {
                for entry in entries.flatten() {
                    let candidate = entry.path().join("Maya.app/Contents/bin/Render");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            #[cfg(target_os = "windows")]
            if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Autodesk") {
                for entry in entries.flatten() {
                    let candidate = entry.path().join("bin").join("Render.exe");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            #[cfg(target_os = "linux")]
            if let Ok(entries) = std::fs::read_dir("/usr/autodesk") {
                for entry in entries.flatten() {
                    let candidate = entry.path().join("bin/Render");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            find_in_path(&["Render", "Render.exe"])
        }
        RendererKind::Houdini => {
            #[cfg(target_os = "macos")]
            if let Ok(entries) = std::fs::read_dir("/Applications/Houdini") {
                for entry in entries.flatten() {
                    let candidate = entry
                        .path()
                        .join("Frameworks/Houdini.framework/Versions/Current/Resources/bin/husk");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            #[cfg(target_os = "windows")]
            if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Side Effects Software") {
                for entry in entries.flatten() {
                    let candidate = entry.path().join("bin").join("husk.exe");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            find_in_path(&["husk", "husk.exe"])
        }
        RendererKind::Cinema4D => {
            #[cfg(target_os = "macos")]
            if let Ok(entries) = std::fs::read_dir("/Applications") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains("cinema 4d") {
                        let candidate = entry
                            .path()
                            .join("Commandline.app/Contents/MacOS/Commandline");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            #[cfg(target_os = "windows")]
            if let Ok(entries) = std::fs::read_dir(r"C:\Program Files") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains("cinema 4d") {
                        let candidate = entry.path().join("Commandline.exe");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            find_in_path(&["Commandline", "Commandline.exe"])
        }
        RendererKind::Arnold => find_in_path(&["kick", "kick.exe"]),
        RendererKind::AfterEffects => {
            #[cfg(target_os = "macos")]
            if let Ok(entries) = std::fs::read_dir("/Applications") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains("after effects") {
                        let candidate = entry.path().join("aerender");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            #[cfg(target_os = "windows")]
            if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Adobe") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.contains("after effects") {
                        let candidate = entry.path().join("Support Files").join("aerender.exe");
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            find_in_path(&["aerender", "aerender.exe"])
        }
        RendererKind::Nuke => {
            #[cfg(target_os = "macos")]
            if let Ok(entries) = std::fs::read_dir("/Applications") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("nuke")
                        && let Ok(sub) = std::fs::read_dir(entry.path())
                    {
                        for s in sub.flatten() {
                            if s.file_name().to_string_lossy().ends_with(".app") {
                                return Some(resolve_executable_path(&s.path()));
                            }
                        }
                    }
                }
            }
            find_in_path(&["nuke", "Nuke", "Nuke.exe"])
        }
        RendererKind::Custom => None,
    }
}

pub fn detect_all_renderer_executables() -> HashMap<RendererKind, PathBuf> {
    let mut map = HashMap::new();
    for kind in RendererKind::ALL {
        if let Some(p) = detect_renderer_executable(kind) {
            map.insert(kind, p);
        }
    }
    map
}

fn joined_output_path(job: &RenderJob) -> Option<String> {
    let out_dir = job.output_dir.as_ref()?;
    if out_dir.as_os_str().is_empty() {
        return None;
    }
    let mut out_str = out_dir.to_string_lossy().to_string();
    let sep = std::path::MAIN_SEPARATOR;
    if !out_str.ends_with('/') && !out_str.ends_with('\\') {
        out_str.push(sep);
    }
    if !job.output_pattern.trim().is_empty() {
        out_str.push_str(job.output_pattern.trim());
    }
    Some(out_str)
}

fn split_extra(raw: &str) -> Result<Vec<String>, RenderError> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    shell_words::split(raw).map_err(|e| RenderError::InvalidArgs(e.to_string()))
}

pub fn build_command_argv(job: &RenderJob) -> Result<(PathBuf, Vec<String>), RenderError> {
    if job.executable.as_os_str().is_empty() {
        return Err(RenderError::MissingExecutable);
    }
    if job.project_file.as_os_str().is_empty() {
        return Err(RenderError::MissingProjectFile);
    }

    let exe = resolve_executable_path(&job.executable);
    let scene = job.project_file.to_string_lossy().to_string();
    let extra = split_extra(&job.extra_args)?;
    let mut args = Vec::new();

    match job.renderer {
        RendererKind::Blender => {
            args.push("-b".into());
            args.push(scene);

            if !job.engine.trim().is_empty() {
                args.push("-E".into());
                args.push(job.engine.trim().to_string());
            }
            if let Some(out) = joined_output_path(job) {
                args.push("-o".into());
                args.push(out);
            }
            args.extend(extra);

            // Render trigger flags must come after -b, -E, -o in Blender CLI
            match job.render_mode {
                RenderMode::Animation => args.push("-a".into()),
                RenderMode::SingleFrame(frame) => {
                    args.push("-f".into());
                    args.push(frame.to_string());
                }
                RenderMode::FrameRange { start, end, step } => {
                    args.push("-s".into());
                    args.push(start.to_string());
                    args.push("-e".into());
                    args.push(end.to_string());
                    if step > 1 {
                        args.push("-j".into());
                        args.push(step.to_string());
                    }
                    args.push("-a".into());
                }
            }
        }
        RendererKind::Maya => {
            if !job.engine.trim().is_empty() {
                args.push("-r".into());
                args.push(job.engine.trim().to_string());
            }
            if let Some(out_dir) = &job.output_dir
                && !out_dir.as_os_str().is_empty()
            {
                args.push("-rd".into());
                args.push(out_dir.to_string_lossy().to_string());
            }
            if !job.output_pattern.trim().is_empty() {
                args.push("-im".into());
                args.push(job.output_pattern.trim().to_string());
            }
            match job.render_mode {
                RenderMode::Animation => {}
                RenderMode::SingleFrame(frame) => {
                    args.extend(["-s".into(), frame.to_string(), "-e".into(), frame.to_string()]);
                }
                RenderMode::FrameRange { start, end, step } => {
                    args.extend(["-s".into(), start.to_string(), "-e".into(), end.to_string()]);
                    if step > 1 {
                        args.extend(["-b".into(), step.to_string()]);
                    }
                }
            }
            args.extend(extra);
            args.push(scene);
        }
        RendererKind::Houdini => {
            if !job.engine.trim().is_empty() {
                args.push("-R".into());
                args.push(job.engine.trim().to_string());
            }
            match job.render_mode {
                RenderMode::Animation => {}
                RenderMode::SingleFrame(frame) => {
                    args.extend(["-f".into(), frame.to_string(), "-n".into(), "1".into()]);
                }
                RenderMode::FrameRange { start, end, step } => {
                    let s = step.max(1);
                    let count = if end >= start {
                        ((end - start) / s) + 1
                    } else {
                        1
                    };
                    args.extend([
                        "-f".into(),
                        start.to_string(),
                        "-n".into(),
                        count.to_string(),
                    ]);
                    if s > 1 {
                        args.extend(["-i".into(), s.to_string()]);
                    }
                }
            }
            if let Some(out) = joined_output_path(job) {
                args.push("-o".into());
                args.push(out);
            }
            args.extend(extra);
            args.push(scene);
        }
        RendererKind::Cinema4D => {
            args.push("-render".into());
            args.push(scene);
            match job.render_mode {
                RenderMode::Animation => {}
                RenderMode::SingleFrame(frame) => {
                    args.extend([
                        "-frame".into(),
                        frame.to_string(),
                        frame.to_string(),
                    ]);
                }
                RenderMode::FrameRange { start, end, step } => {
                    args.extend([
                        "-frame".into(),
                        start.to_string(),
                        end.to_string(),
                    ]);
                    if step > 1 {
                        args.push(step.to_string());
                    }
                }
            }
            if let Some(out) = joined_output_path(job) {
                args.push("-oimage".into());
                args.push(out);
            }
            args.extend(extra);
        }
        RendererKind::Arnold => {
            args.extend(["-dp".into(), "-dw".into(), "-i".into(), scene]);
            if let Some(out) = joined_output_path(job) {
                args.push("-o".into());
                args.push(out);
            }
            args.extend(extra);
        }
        RendererKind::AfterEffects => {
            args.extend(["-project".into(), scene]);
            match job.render_mode {
                RenderMode::Animation => {}
                RenderMode::SingleFrame(frame) => {
                    args.extend(["-s".into(), frame.to_string(), "-e".into(), frame.to_string()]);
                }
                RenderMode::FrameRange { start, end, step } => {
                    args.extend(["-s".into(), start.to_string(), "-e".into(), end.to_string()]);
                    if step > 1 {
                        args.extend(["-i".into(), step.to_string()]);
                    }
                }
            }
            if let Some(out) = joined_output_path(job) {
                args.push("-output".into());
                args.push(out);
            }
            args.extend(extra);
        }
        RendererKind::Nuke => {
            args.push("-x".into());
            match job.render_mode {
                RenderMode::Animation => {}
                RenderMode::SingleFrame(frame) => {
                    args.extend(["-F".into(), frame.to_string()]);
                }
                RenderMode::FrameRange { start, end, step } => {
                    let spec = if step > 1 {
                        format!("{start}-{end}x{step}")
                    } else {
                        format!("{start}-{end}")
                    };
                    args.extend(["-F".into(), spec]);
                }
            }
            args.extend(extra);
            args.push(scene);
        }
        RendererKind::Custom => {
            let out_dir_str = job
                .output_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let out_full = joined_output_path(job).unwrap_or_else(|| out_dir_str.clone());
            let (start, end, step, frame) = match job.render_mode {
                RenderMode::Animation => ("1".into(), "1".into(), "1".into(), "1".into()),
                RenderMode::SingleFrame(f) => {
                    (f.to_string(), f.to_string(), "1".into(), f.to_string())
                }
                RenderMode::FrameRange { start, end, step } => (
                    start.to_string(),
                    end.to_string(),
                    step.max(1).to_string(),
                    start.to_string(),
                ),
            };

            let has_scene_placeholder = extra.iter().any(|t| t.contains("{scene}"));
            let has_output_placeholder = extra
                .iter()
                .any(|t| t.contains("{output}") || t.contains("{output_dir}"));

            for tok in extra {
                let expanded = tok
                    .replace("{scene}", &scene)
                    .replace("{output_dir}", &out_dir_str)
                    .replace("{output}", &out_full)
                    .replace("{start}", &start)
                    .replace("{end}", &end)
                    .replace("{step}", &step)
                    .replace("{frame}", &frame);
                args.push(expanded);
            }

            if !has_scene_placeholder {
                args.push(scene);
            }
            if !has_output_placeholder && !out_full.is_empty() {
                args.push("-o".into());
                args.push(out_full);
            }
        }
    }

    Ok((exe, args))
}

pub fn format_command_preview(job: &RenderJob) -> String {
    match build_command_argv(job) {
        Ok((exe, args)) => {
            let exe_name = exe
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| exe.display().to_string());
            format!("{exe_name} {}", shell_words::join(&args))
        }
        Err(e) => format!("({e})"),
    }
}

/// Find an existing rendered frame file in `out_dir` matching `frame` (and optional `output_pattern` prefix).
pub fn find_existing_frame_file(
    out_dir: &Path,
    output_pattern: &str,
    frame: i32,
) -> Option<PathBuf> {
    if !out_dir.is_dir() {
        return None;
    }
    // Extract static prefix before `#`, `$`, `%` or extension tokens in output_pattern
    let pattern_prefix: String = output_pattern
        .trim()
        .chars()
        .take_while(|c| !matches!(c, '#' | '$' | '%' | '*'))
        .collect::<String>()
        .trim_end_matches('.')
        .to_lowercase();

    let re = Regex::new(r"^(.*?)(\d+)\.([A-Za-z0-9]+)$").ok()?;
    let entries = fs::read_dir(out_dir).ok()?;
    let mut best: Option<PathBuf> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_image_file(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if let Some(c) = re.captures(&name)
            && let Ok(num) = c[2].parse::<i64>()
            && num == frame as i64
        {
            if !pattern_prefix.is_empty()
                && !c[1].to_lowercase().starts_with(&pattern_prefix)
            {
                continue;
            }
            if best.is_none() {
                best = Some(path);
            }
        }
    }
    best
}

enum ProcessOutcome {
    Success,
    Failed { exit_code: Option<i32>, message: String },
    Cancelled,
}

fn execute_process(
    exe: &Path,
    args: &[String],
    job_id: u64,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<RenderEvent>,
) -> ProcessOutcome {
    let mut child = match Command::new(exe)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(RenderEvent::Log {
                job_id,
                line: format!("[ERROR] Failed to launch renderer: {e}"),
            });
            return ProcessOutcome::Failed {
                exit_code: None,
                message: e.to_string(),
            };
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let out_handle = stdout.map(|out| {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx_out.send(RenderEvent::Log { job_id, line });
            }
        })
    });

    let tx_err = tx.clone();
    let err_handle = stderr.map(|err| {
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx_err.send(RenderEvent::Log {
                    job_id,
                    line: format!("[stderr] {line}"),
                });
            }
        })
    });

    let mut was_cancelled = false;
    let exit_status = loop {
        if cancel.load(Ordering::Relaxed) {
            was_cancelled = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(_) => break None,
        }
    };

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }

    if was_cancelled {
        ProcessOutcome::Cancelled
    } else if let Some(st) = exit_status {
        if st.success() {
            ProcessOutcome::Success
        } else {
            ProcessOutcome::Failed {
                exit_code: st.code(),
                message: format!("Exited with status {st}"),
            }
        }
    } else {
        ProcessOutcome::Failed {
            exit_code: None,
            message: "Process terminated unexpectedly".into(),
        }
    }
}

pub fn run_render_queue(
    jobs: Vec<RenderJob>,
    cancel: Arc<AtomicBool>,
    tx: Sender<RenderEvent>,
) {
    for job in jobs {
        if job.status != JobStatus::Pending {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(RenderEvent::JobFinished {
                job_id: job.id,
                status: JobStatus::Cancelled,
                elapsed_secs: 0.0,
            });
            continue;
        }

        let started = Instant::now();

        // Use per-frame resilient loop for FrameRange (when skip or retry is active) or SingleFrame with skip
        let per_frame_list: Option<Vec<i32>> = match job.render_mode {
            RenderMode::FrameRange { start, end, step }
                if end >= start && (job.skip_verified_frames || job.max_retries > 0) =>
            {
                let s = step.max(1) as usize;
                Some((start..=end).step_by(s).collect())
            }
            RenderMode::SingleFrame(f) if job.skip_verified_frames => Some(vec![f]),
            _ => None,
        };

        if let Some(frames) = per_frame_list {
            let total = frames.len();
            let preview_cmd = format_command_preview(&job);
            let _ = tx.send(RenderEvent::JobStarted {
                job_id: job.id,
                command: format!(
                    "{preview_cmd}  [resilient per-frame: {total} frame(s), skip_verified={}, retries={}]",
                    job.skip_verified_frames, job.max_retries
                ),
            });
            let _ = tx.send(RenderEvent::FrameProgress {
                job_id: job.id,
                completed: 0,
                skipped: 0,
                total,
                eta_secs: None,
            });

            let mut completed = 0usize;
            let mut skipped = 0usize;
            let mut rendered_secs_sum = 0.0f64;
            let mut rendered_count = 0usize;
            let mut failed_frames: Vec<i32> = Vec::new();
            let mut cancelled = false;

            for f in frames {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }

                // Skip verified existing frame if requested
                if job.skip_verified_frames
                    && let Some(out_dir) = &job.output_dir
                    && let Some(existing) =
                        find_existing_frame_file(out_dir, &job.output_pattern, f)
                    && verify_frame_file(&existing)
                {
                    let fname = existing
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let _ = tx.send(RenderEvent::Log {
                        job_id: job.id,
                        line: format!("[SKIP] Frame {f} already verified on disk ({fname})"),
                    });
                    skipped += 1;
                    completed += 1;
                    let remaining = total.saturating_sub(completed);
                    let eta_secs = if rendered_count > 0 {
                        Some((rendered_secs_sum / rendered_count as f64) * remaining as f64)
                    } else {
                        None
                    };
                    let _ = tx.send(RenderEvent::FrameProgress {
                        job_id: job.id,
                        completed,
                        skipped,
                        total,
                        eta_secs,
                    });
                    continue;
                }

                let mut frame_job = job.clone();
                frame_job.render_mode = RenderMode::SingleFrame(f);
                let (exe, args) = match build_command_argv(&frame_job) {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = tx.send(RenderEvent::Log {
                            job_id: job.id,
                            line: format!("[ERROR] Frame {f} command error: {e}"),
                        });
                        failed_frames.push(f);
                        continue;
                    }
                };

                let mut frame_ok = false;
                let frame_started = Instant::now();
                for attempt in 0..=job.max_retries {
                    if attempt > 0 {
                        let _ = tx.send(RenderEvent::Log {
                            job_id: job.id,
                            line: format!(
                                "[RETRY {attempt}/{}] Retrying frame {f}...",
                                job.max_retries
                            ),
                        });
                    }
                    match execute_process(&exe, &args, job.id, &cancel, &tx) {
                        ProcessOutcome::Success => {
                            frame_ok = true;
                            break;
                        }
                        ProcessOutcome::Cancelled => {
                            cancelled = true;
                            break;
                        }
                        ProcessOutcome::Failed { message, .. } => {
                            let _ = tx.send(RenderEvent::Log {
                                job_id: job.id,
                                line: format!(
                                    "[ERROR] Frame {f} attempt {}/{} failed: {message}",
                                    attempt + 1,
                                    job.max_retries + 1
                                ),
                            });
                        }
                    }
                }

                if cancelled {
                    break;
                }

                if frame_ok {
                    let dur = frame_started.elapsed().as_secs_f64();
                    rendered_secs_sum += dur;
                    rendered_count += 1;
                    completed += 1;
                } else {
                    failed_frames.push(f);
                    let _ = tx.send(RenderEvent::Log {
                        job_id: job.id,
                        line: format!(
                            "[WARN] Skipping frame {f} after exhausting {} retry(s).",
                            job.max_retries
                        ),
                    });
                }

                let remaining = total.saturating_sub(completed + failed_frames.len());
                let eta_secs = if rendered_count > 0 {
                    Some((rendered_secs_sum / rendered_count as f64) * remaining as f64)
                } else {
                    None
                };
                let _ = tx.send(RenderEvent::FrameProgress {
                    job_id: job.id,
                    completed,
                    skipped,
                    total,
                    eta_secs,
                });
            }

            let elapsed = started.elapsed().as_secs_f64();
            if rendered_count > 0 {
                let _ = tx.send(RenderEvent::HistoryRecorded(RenderHistoryEntry {
                    timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    renderer: job.renderer,
                    engine: job.engine.clone(),
                    scene_name: job.display_name(),
                    frames_rendered: rendered_count,
                    total_secs: rendered_secs_sum,
                    avg_secs_per_frame: rendered_secs_sum / rendered_count as f64,
                }));
            }

            let final_status = if cancelled {
                JobStatus::Cancelled
            } else if !failed_frames.is_empty() {
                JobStatus::Failed {
                    exit_code: None,
                    message: format!("{} frame(s) failed after retries", failed_frames.len()),
                }
            } else {
                JobStatus::Completed
            };

            let _ = tx.send(RenderEvent::JobFinished {
                job_id: job.id,
                status: final_status,
                elapsed_secs: elapsed,
            });
            continue;
        }

        // Whole-job execution path (Animation or zero-retry non-skip jobs) with automatic retries
        let (exe, args) = match build_command_argv(&job) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = tx.send(RenderEvent::JobFinished {
                    job_id: job.id,
                    status: JobStatus::Failed {
                        exit_code: None,
                        message: e.to_string(),
                    },
                    elapsed_secs: 0.0,
                });
                continue;
            }
        };

        let full_cmd = format!("{} {}", exe.display(), shell_words::join(&args));
        let _ = tx.send(RenderEvent::JobStarted {
            job_id: job.id,
            command: full_cmd,
        });

        let mut final_status = JobStatus::Cancelled;
        for attempt in 0..=job.max_retries {
            if attempt > 0 {
                let _ = tx.send(RenderEvent::Log {
                    job_id: job.id,
                    line: format!(
                        "[RETRY {attempt}/{}] Retrying job #{}...",
                        job.max_retries, job.id
                    ),
                });
            }
            match execute_process(&exe, &args, job.id, &cancel, &tx) {
                ProcessOutcome::Success => {
                    final_status = JobStatus::Completed;
                    break;
                }
                ProcessOutcome::Cancelled => {
                    final_status = JobStatus::Cancelled;
                    break;
                }
                ProcessOutcome::Failed { exit_code, message } => {
                    final_status = JobStatus::Failed { exit_code, message };
                }
            }
        }

        let elapsed = started.elapsed().as_secs_f64();
        if final_status == JobStatus::Completed {
            let frames_est = job.expected_frame_count().unwrap_or(1).max(1);
            let _ = tx.send(RenderEvent::HistoryRecorded(RenderHistoryEntry {
                timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                renderer: job.renderer,
                engine: job.engine.clone(),
                scene_name: job.display_name(),
                frames_rendered: frames_est,
                total_secs: elapsed,
                avg_secs_per_frame: elapsed / frames_est as f64,
            }));
        }

        let _ = tx.send(RenderEvent::JobFinished {
            job_id: job.id,
            status: final_status,
            elapsed_secs: elapsed,
        });
    }

    let _ = tx.send(RenderEvent::QueueCompleted);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_blender_frame_range_command_in_correct_order() {
        let job = RenderJob {
            id: 1,
            renderer: RendererKind::Blender,
            project_file: PathBuf::from("/projects/shot 01/hero.blend"),
            executable: PathBuf::from("/Applications/Blender.app"),
            render_mode: RenderMode::FrameRange {
                start: 10,
                end: 50,
                step: 2,
            },
            output_dir: Some(PathBuf::from("/renders/shot01")),
            output_pattern: "frame_####".into(),
            engine: "CYCLES".into(),
            extra_args: "-- --samples 64".into(),
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: false,
            max_retries: 0,
            frames_completed: 0,
            frames_skipped: 0,
            frames_total: 0,
        };

        let (exe, args) = build_command_argv(&job).unwrap();
        assert!(exe.ends_with("Contents/MacOS/Blender"));
        assert_eq!(args[0], "-b");
        assert_eq!(args[1], "/projects/shot 01/hero.blend");
        assert!(args.contains(&"-E".to_string()));
        assert!(args.contains(&"CYCLES".to_string()));
        assert!(args.contains(&"-s".to_string()));
        assert!(args.contains(&"10".to_string()));
        assert!(args.contains(&"-e".to_string()));
        assert!(args.contains(&"50".to_string()));
        assert!(args.contains(&"-j".to_string()));
        assert!(args.contains(&"2".to_string()));
        assert_eq!(args.last().unwrap(), "-a");
    }

    #[test]
    fn builds_maya_houdini_nuke_and_custom_placeholder_commands() {
        let maya_job = RenderJob {
            id: 2,
            renderer: RendererKind::Maya,
            project_file: PathBuf::from("/shots/sh010.mb"),
            executable: PathBuf::from("/Applications/Autodesk/maya2025/Maya.app/Contents/bin/Render"),
            render_mode: RenderMode::FrameRange {
                start: 101,
                end: 150,
                step: 2,
            },
            output_dir: Some(PathBuf::from("/renders/sh010")),
            output_pattern: "sh010_beauty".into(),
            engine: "arnold".into(),
            extra_args: "-v 4".into(),
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: false,
            max_retries: 0,
            frames_completed: 0,
            frames_skipped: 0,
            frames_total: 0,
        };
        let (_, maya_args) = build_command_argv(&maya_job).unwrap();
        assert_eq!(maya_args[0..4], ["-r", "arnold", "-rd", "/renders/sh010"]);
        assert!(maya_args.contains(&"-im".to_string()));
        assert!(maya_args.contains(&"-b".to_string()));
        assert_eq!(maya_args.last().unwrap(), "/shots/sh010.mb");

        let houdini_job = RenderJob {
            id: 3,
            renderer: RendererKind::Houdini,
            project_file: PathBuf::from("/usd/shot.usd"),
            executable: PathBuf::from("/usr/local/bin/husk"),
            render_mode: RenderMode::FrameRange {
                start: 1001,
                end: 1011,
                step: 2,
            },
            output_dir: Some(PathBuf::from("/renders")),
            output_pattern: "karma.$F4.exr".into(),
            engine: "BRAY_HdKarmaXPU".into(),
            extra_args: "--samples 64".into(),
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: false,
            max_retries: 0,
            frames_completed: 0,
            frames_skipped: 0,
            frames_total: 0,
        };
        let (_, husk_args) = build_command_argv(&houdini_job).unwrap();
        assert!(husk_args.contains(&"-R".to_string()));
        assert!(husk_args.contains(&"BRAY_HdKarmaXPU".to_string()));
        assert!(husk_args.contains(&"-n".to_string()));
        assert!(husk_args.contains(&"6".to_string())); // (1011-1001)/2 + 1 = 6 frames
        assert!(husk_args.contains(&"-i".to_string()));
        assert_eq!(husk_args.last().unwrap(), "/usd/shot.usd");

        let custom_job = RenderJob {
            id: 4,
            renderer: RendererKind::Custom,
            project_file: PathBuf::from("/scenes/test.scn"),
            executable: PathBuf::from("/opt/myrenderer"),
            render_mode: RenderMode::FrameRange {
                start: 1,
                end: 24,
                step: 1,
            },
            output_dir: Some(PathBuf::from("/out")),
            output_pattern: "img_####.png".into(),
            engine: String::new(),
            extra_args: "--scene {scene} --out {output} --frames {start}-{end}".into(),
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: false,
            max_retries: 0,
            frames_completed: 0,
            frames_skipped: 0,
            frames_total: 0,
        };
        let (_, custom_args) = build_command_argv(&custom_job).unwrap();
        assert!(custom_args.contains(&"/scenes/test.scn".to_string()));
        assert!(custom_args.contains(&"1-24".to_string()));
        // Scene should not be appended twice when {scene} placeholder is used
        assert_eq!(
            custom_args.iter().filter(|a| *a == "/scenes/test.scn").count(),
            1
        );
    }

    #[test]
    fn saves_and_resumes_interrupted_queue_state() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("queue_state.json");
        let jobs = vec![
            RenderJob {
                id: 1,
                renderer: RendererKind::Blender,
                project_file: PathBuf::from("/tmp/a.blend"),
                executable: PathBuf::from("/usr/bin/true"),
                render_mode: RenderMode::FrameRange {
                    start: 1,
                    end: 10,
                    step: 1,
                },
                output_dir: None,
                output_pattern: "render_####".into(),
                engine: "CYCLES".into(),
                extra_args: String::new(),
                status: JobStatus::Running,
                elapsed_secs: None,
                skip_verified_frames: true,
                max_retries: 2,
                frames_completed: 4,
                frames_skipped: 0,
                frames_total: 10,
            },
            RenderJob {
                id: 2,
                renderer: RendererKind::Blender,
                project_file: PathBuf::from("/tmp/b.blend"),
                executable: PathBuf::from("/usr/bin/true"),
                render_mode: RenderMode::SingleFrame(5),
                output_dir: None,
                output_pattern: String::new(),
                engine: String::new(),
                extra_args: String::new(),
                status: JobStatus::Pending,
                elapsed_secs: None,
                skip_verified_frames: true,
                max_retries: 2,
                frames_completed: 0,
                frames_skipped: 0,
                frames_total: 1,
            },
        ];

        save_queue_state_to(&state_path, &jobs, true).unwrap();
        let loaded = load_queue_state_from(&state_path).unwrap();
        assert!(loaded.interrupted);
        assert_eq!(loaded.jobs.len(), 2);
        // Running job must reset to Pending on reload so it can resume
        assert_eq!(loaded.jobs[0].status, JobStatus::Pending);
        assert_eq!(loaded.jobs[1].status, JobStatus::Pending);
    }

    #[test]
    fn skips_verified_frames_and_records_history() {
        let dir = tempfile::tempdir().unwrap();
        // Frame 1001: valid PNG -> should be skipped!
        let img = image::RgbImage::from_pixel(16, 16, image::Rgb([120, 80, 40]));
        img.save(dir.path().join("shot_1001.png")).unwrap();
        // Frame 1002: zero-byte PNG -> should NOT be skipped!
        fs::write(dir.path().join("shot_1002.png"), b"").unwrap();

        assert!(find_existing_frame_file(dir.path(), "shot_####", 1001).is_some());
        assert!(find_existing_frame_file(dir.path(), "shot_####", 1003).is_none());

        let (exe, extra_args) = if cfg!(windows) {
            (PathBuf::from("cmd"), "/C exit 0".to_string())
        } else {
            (PathBuf::from("/usr/bin/true"), String::new())
        };

        let job = RenderJob {
            id: 42,
            renderer: RendererKind::Custom,
            project_file: PathBuf::from("/tmp/scene.blend"),
            executable: exe,
            render_mode: RenderMode::FrameRange {
                start: 1001,
                end: 1003,
                step: 1,
            },
            output_dir: Some(dir.path().to_path_buf()),
            output_pattern: "shot_####".into(),
            engine: String::new(),
            extra_args,
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: true,
            max_retries: 1,
            frames_completed: 0,
            frames_skipped: 0,
            frames_total: 3,
        };

        let (tx, rx) = std::sync::mpsc::channel();
        run_render_queue(vec![job], Arc::new(AtomicBool::new(false)), tx);

        let events: Vec<RenderEvent> = rx.iter().collect();
        let skipped_max = events
            .iter()
            .filter_map(|e| match e {
                RenderEvent::FrameProgress { skipped, .. } => Some(*skipped),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert_eq!(skipped_max, 1);

        let history_entries: Vec<&RenderHistoryEntry> = events
            .iter()
            .filter_map(|e| match e {
                RenderEvent::HistoryRecorded(h) => Some(h),
                _ => None,
            })
            .collect();
        assert_eq!(history_entries.len(), 1);
        assert_eq!(history_entries[0].frames_rendered, 2);

        let summary = summarize_render_history(
            &history_entries.into_iter().cloned().collect::<Vec<_>>(),
            Some(RendererKind::Custom),
        );
        assert_eq!(summary.total_jobs, 1);
        assert_eq!(summary.total_frames, 2);
        assert!(summary.avg_secs_per_frame.is_some());
        assert_eq!(format_duration_human(125.0), "2m 05s");
    }
}
