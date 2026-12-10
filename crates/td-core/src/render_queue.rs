use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("Renderer executable is not set")]
    MissingExecutable,
    #[error("Project file is not set")]
    MissingProjectFile,
    #[error("Invalid custom command arguments: {0}")]
    InvalidArgs(String),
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
            Self::Animation => "Animation (-a)".into(),
            Self::SingleFrame(f) => format!("Frame {f} (-f {f})"),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderEngine {
    SceneDefault,
    Cycles,
    EeveeNext,
    Workbench,
}

impl RenderEngine {
    pub fn cli_value(&self) -> Option<&'static str> {
        match self {
            Self::SceneDefault => None,
            Self::Cycles => Some("CYCLES"),
            Self::EeveeNext => Some("BLENDER_EEVEE_NEXT"),
            Self::Workbench => Some("BLENDER_WORKBENCH"),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::SceneDefault => "Scene Default",
            Self::Cycles => "Cycles",
            Self::EeveeNext => "EEVEE Next",
            Self::Workbench => "Workbench",
        }
    }

    pub const ALL: [RenderEngine; 4] = [
        Self::SceneDefault,
        Self::Cycles,
        Self::EeveeNext,
        Self::Workbench,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone)]
pub struct RenderJob {
    pub id: u64,
    pub project_file: PathBuf,
    pub executable: PathBuf,
    pub is_blender: bool,
    pub render_mode: RenderMode,
    pub output_dir: Option<PathBuf>,
    pub output_pattern: String,
    pub engine: RenderEngine,
    pub extra_args: String,
    pub status: JobStatus,
    pub elapsed_secs: Option<f64>,
}

impl RenderJob {
    pub fn display_name(&self) -> String {
        self.project_file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.project_file.display().to_string())
    }
}

#[derive(Debug, Clone)]
pub enum RenderEvent {
    JobStarted { job_id: u64, command: String },
    Log { job_id: u64, line: String },
    JobFinished {
        job_id: u64,
        status: JobStatus,
        elapsed_secs: f64,
    },
    QueueCompleted,
}

/// Resolves macOS `.app` bundles (e.g. `/Applications/Blender.app`) into their inner executable.
pub fn resolve_executable_path(path: &Path) -> PathBuf {
    let is_app_bundle = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"));
    if is_app_bundle {
        let macos_dir = path.join("Contents").join("MacOS");
        // Check standard Blender names first, then bundle stem
        for candidate in ["Blender", "blender"] {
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
        return macos_dir.join("Blender");
    }
    path.to_path_buf()
}

/// Auto-detect common Blender installations across macOS, Windows, and Linux.
pub fn detect_blender_executables() -> Vec<PathBuf> {
    let mut found = Vec::new();

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Blender.app/Contents/MacOS/Blender",
            "/Applications/Blender.app/Contents/MacOS/blender",
        ];
        for c in candidates {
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

    found
}

pub fn build_command_argv(job: &RenderJob) -> Result<(PathBuf, Vec<String>), RenderError> {
    if job.executable.as_os_str().is_empty() {
        return Err(RenderError::MissingExecutable);
    }
    if job.project_file.as_os_str().is_empty() {
        return Err(RenderError::MissingProjectFile);
    }

    let exe = resolve_executable_path(&job.executable);
    let mut args = Vec::new();

    if job.is_blender {
        args.push("-b".to_string());
        args.push(job.project_file.to_string_lossy().to_string());

        if let Some(engine) = job.engine.cli_value() {
            args.push("-E".to_string());
            args.push(engine.to_string());
        }

        if let Some(out_dir) = &job.output_dir
            && !out_dir.as_os_str().is_empty()
        {
            let mut out_str = out_dir.to_string_lossy().to_string();
            let sep = std::path::MAIN_SEPARATOR;
            if !out_str.ends_with('/') && !out_str.ends_with('\\') {
                out_str.push(sep);
            }
            if !job.output_pattern.trim().is_empty() {
                out_str.push_str(job.output_pattern.trim());
            }
            args.push("-o".to_string());
            args.push(out_str);
        }

        if !job.extra_args.trim().is_empty() {
            let extra = shell_words::split(&job.extra_args)
                .map_err(|e| RenderError::InvalidArgs(e.to_string()))?;
            args.extend(extra);
        }

        // Render trigger flags must come after -b, -E, -o in Blender CLI!
        match job.render_mode {
            RenderMode::Animation => {
                args.push("-a".to_string());
            }
            RenderMode::SingleFrame(frame) => {
                args.push("-f".to_string());
                args.push(frame.to_string());
            }
            RenderMode::FrameRange { start, end, step } => {
                args.push("-s".to_string());
                args.push(start.to_string());
                args.push("-e".to_string());
                args.push(end.to_string());
                if step > 1 {
                    args.push("-j".to_string());
                    args.push(step.to_string());
                }
                args.push("-a".to_string());
            }
        }
    } else {
        if !job.extra_args.trim().is_empty() {
            let extra = shell_words::split(&job.extra_args)
                .map_err(|e| RenderError::InvalidArgs(e.to_string()))?;
            args.extend(extra);
        }
        args.push(job.project_file.to_string_lossy().to_string());
        if let Some(out_dir) = &job.output_dir
            && !out_dir.as_os_str().is_empty()
        {
            args.push("-o".to_string());
            args.push(out_dir.to_string_lossy().to_string());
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

        let mut child = match Command::new(&exe)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(RenderEvent::Log {
                    job_id: job.id,
                    line: format!("[ERROR] Failed to launch renderer: {e}"),
                });
                let _ = tx.send(RenderEvent::JobFinished {
                    job_id: job.id,
                    status: JobStatus::Failed {
                        exit_code: None,
                        message: e.to_string(),
                    },
                    elapsed_secs: started.elapsed().as_secs_f64(),
                });
                continue;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let job_id = job.id;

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

        let elapsed = started.elapsed().as_secs_f64();
        let final_status = if was_cancelled {
            JobStatus::Cancelled
        } else if let Some(st) = exit_status {
            if st.success() {
                JobStatus::Completed
            } else {
                JobStatus::Failed {
                    exit_code: st.code(),
                    message: format!("Exited with status {st}"),
                }
            }
        } else {
            JobStatus::Failed {
                exit_code: None,
                message: "Process terminated unexpectedly".into(),
            }
        };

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
            project_file: PathBuf::from("/projects/shot 01/hero.blend"),
            executable: PathBuf::from("/Applications/Blender.app"),
            is_blender: true,
            render_mode: RenderMode::FrameRange {
                start: 10,
                end: 50,
                step: 2,
            },
            output_dir: Some(PathBuf::from("/renders/shot01")),
            output_pattern: "frame_####".into(),
            engine: RenderEngine::Cycles,
            extra_args: "-- --samples 64".into(),
            status: JobStatus::Pending,
            elapsed_secs: None,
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
        // -a must be at the end
        assert_eq!(args.last().unwrap(), "-a");
    }
}
