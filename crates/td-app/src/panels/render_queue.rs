use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::health_check::FrameRangeSpan;
use td_core::render_queue::{
    FlagPreset, JobStatus, RenderEvent, RenderHistoryEntry, RenderJob, RenderMode, RendererKind,
    clear_queue_state, detect_renderer_executable, format_command_preview, format_duration_human,
    load_queue_state, resolve_executable_path, run_render_queue, save_queue_state,
    summarize_render_history,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModeKind {
    Animation,
    SingleFrame,
    FrameRange,
}

pub struct RenderQueuePanel {
    config: Arc<Mutex<AppConfig>>,
    renderer: RendererKind,
    renderer_executables: HashMap<RendererKind, PathBuf>,
    flag_presets: Vec<FlagPreset>,
    selected_preset_name: Option<String>,

    exec_input: Entity<InputState>,
    project_file: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    output_pattern_input: Entity<InputState>,
    extra_args_input: Entity<InputState>,
    preset_name_input: Entity<InputState>,

    engine: String,
    mode_kind: ModeKind,
    single_frame_input: Entity<InputState>,
    start_frame_input: Entity<InputState>,
    end_frame_input: Entity<InputState>,
    step_frame_input: Entity<InputState>,
    skip_verified_frames: bool,
    max_retries_input: Entity<InputState>,

    next_job_id: u64,
    jobs: Vec<RenderJob>,
    has_interrupted_recovery: bool,
    pending_rerender_ranges: Vec<FrameRangeSpan>,
    active_eta_secs: Option<f64>,
    render_history: Vec<RenderHistoryEntry>,
    pub is_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    logs: Vec<String>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl RenderQueuePanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (
            renderer,
            mut renderer_executables,
            flag_presets,
            saved_out,
            skip_verified_frames,
            default_max_retries,
            render_history,
        ) = {
            let guard = config.lock().unwrap();
            (
                guard.selected_renderer,
                guard.renderer_executables.clone(),
                guard.render_flag_presets.clone(),
                guard.last_render_output_dir.clone(),
                guard.default_skip_verified_frames,
                guard.default_max_retries,
                guard.render_history.clone(),
            )
        };

        // Check if an interrupted queue was saved on disk from a prior session
        let (restored_jobs, has_interrupted_recovery) = match load_queue_state() {
            Some(saved) => {
                let has_pending = saved.jobs.iter().any(|j| j.status == JobStatus::Pending);
                if has_pending {
                    (saved.jobs, saved.interrupted)
                } else {
                    (Vec::new(), false)
                }
            }
            None => (Vec::new(), false),
        };
        let next_job_id = restored_jobs
            .iter()
            .map(|j| j.id)
            .max()
            .unwrap_or(0)
            + 1;

        // Ensure auto-detected binary populates if user hasn't set one for the initial renderer
        if !renderer_executables.contains_key(&renderer)
            && let Some(detected) = detect_renderer_executable(renderer)
        {
            renderer_executables.insert(renderer, detected);
        }

        let exec_default = renderer_executables
            .get(&renderer)
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let exec_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to CLI renderer executable...")
                .default_value(exec_default)
        });
        let output_pattern_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional output name (e.g. render_####)")
        });
        let extra_args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("CLI flags (Custom mode supports {scene}, {output}, {start}, {end}, {step}, {frame})")
        });
        let preset_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Flag preset name...")
        });
        let single_frame_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1")
                .default_value("1")
        });
        let start_frame_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1")
                .default_value("1")
        });
        let end_frame_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("250")
                .default_value("250")
        });
        let step_frame_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1")
                .default_value("1")
        });
        let max_retries_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("2")
                .default_value(default_max_retries.to_string())
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&exec_input, |this, _, _: &InputEvent, cx| {
            let val = this.exec_input.read(cx).value().trim().to_string();
            if val.is_empty() {
                this.renderer_executables.remove(&this.renderer);
            } else {
                this.renderer_executables
                    .insert(this.renderer, PathBuf::from(val));
            }
            this.persist_settings(cx);
            cx.notify();
        }));
        subs.push(cx.subscribe_in(
            &preset_name_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_flag_preset(window, cx);
                }
            },
        ));
        for inp in [
            &output_pattern_input,
            &extra_args_input,
            &single_frame_input,
            &start_frame_input,
            &end_frame_input,
            &step_frame_input,
            &max_retries_input,
        ] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| {
                cx.notify();
            }));
        }

        Self {
            config,
            renderer,
            renderer_executables,
            flag_presets,
            selected_preset_name: None,
            exec_input,
            project_file: None,
            output_dir: saved_out,
            output_pattern_input,
            extra_args_input,
            preset_name_input,
            engine: String::new(),
            mode_kind: ModeKind::Animation,
            single_frame_input,
            start_frame_input,
            end_frame_input,
            step_frame_input,
            skip_verified_frames,
            max_retries_input,
            next_job_id,
            jobs: restored_jobs,
            has_interrupted_recovery,
            pending_rerender_ranges: Vec::new(),
            active_eta_secs: None,
            render_history,
            is_running: false,
            cancel_flag: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn persist_queue_disk(&self) {
        if self.jobs.iter().any(|j| matches!(j.status, JobStatus::Pending | JobStatus::Running)) {
            save_queue_state(&self.jobs, self.is_running);
        } else {
            clear_queue_state();
        }
    }

    fn current_max_retries(&self, cx: &App) -> u32 {
        self.max_retries_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(2)
            .min(20)
    }

    fn persist_settings(&self, cx: &App) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.selected_renderer = self.renderer;
            cfg.renderer_executables = self.renderer_executables.clone();
            cfg.renderer_executable = self
                .renderer_executables
                .get(&RendererKind::Blender)
                .cloned();
            cfg.render_flag_presets = self.flag_presets.clone();
            cfg.last_render_output_dir = self.output_dir.clone();
            cfg.default_skip_verified_frames = self.skip_verified_frames;
            cfg.default_max_retries = self.current_max_retries(cx);
            cfg.render_history = self.render_history.clone();
            let _ = save_config(&cfg);
        }
    }

    /// Receive bad frame spans from the Sequence Health Checker and queue them for re-render.
    pub fn enqueue_rerender_ranges(
        &mut self,
        output_dir: PathBuf,
        ranges: Vec<FrameRangeSpan>,
        cx: &mut Context<Self>,
    ) {
        if ranges.is_empty() {
            return;
        }
        self.output_dir = Some(output_dir);
        self.persist_settings(cx);

        let exe_str = self.exec_input.read(cx).value().trim().to_string();
        if self.project_file.is_none() || exe_str.is_empty() {
            let total_frames: usize = ranges.iter().map(FrameRangeSpan::count).sum();
            let span_count = ranges.len();
            self.pending_rerender_ranges = ranges;
            self.feedback = Some((
                format!(
                    "Loaded {total_frames} bad frame(s) across {span_count} range(s) from Health Checker. Pick your scene file (and executable) to queue them."
                ),
                false,
            ));
            cx.notify();
            return;
        }

        self.queue_rerender_spans_now(ranges, cx);
    }

    fn queue_rerender_spans_now(&mut self, ranges: Vec<FrameRangeSpan>, cx: &mut Context<Self>) {
        let mut added_jobs = 0usize;
        let mut total_frames = 0usize;
        for span in ranges {
            let mut job = self.draft_job(None, cx);
            if job.executable.as_os_str().is_empty() || job.project_file.as_os_str().is_empty() {
                break;
            }
            job.id = self.next_job_id;
            self.next_job_id += 1;
            // Bad frames from Health Checker MUST be overwritten rather than skipped!
            job.skip_verified_frames = false;
            job.render_mode = if span.start == span.end {
                RenderMode::SingleFrame(span.start as i32)
            } else {
                RenderMode::FrameRange {
                    start: span.start as i32,
                    end: span.end as i32,
                    step: 1,
                }
            };
            job.frames_total = span.count();
            total_frames += span.count();
            self.jobs.push(job);
            added_jobs += 1;
        }
        self.pending_rerender_ranges.clear();
        self.persist_queue_disk();
        if added_jobs > 0 {
            self.feedback = Some((
                format!(
                    "Queued {added_jobs} re-render job(s) covering {total_frames} bad frame(s) from Health Checker."
                ),
                false,
            ));
        }
        cx.notify();
    }

    fn switch_renderer(&mut self, kind: RendererKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.renderer == kind {
            return;
        }
        self.renderer = kind;
        self.engine.clear();
        self.selected_preset_name = None;

        let path_str = self
            .renderer_executables
            .get(&kind)
            .cloned()
            .or_else(|| {
                let d = detect_renderer_executable(kind)?;
                self.renderer_executables.insert(kind, d.clone());
                Some(d)
            })
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        self.exec_input
            .update(cx, |st, cx| st.set_value(path_str, window, cx));
        self.persist_settings(cx);
        cx.notify();
    }

    fn apply_flag_preset(&mut self, preset: &FlagPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_preset_name = Some(preset.name.clone());
        self.engine = preset.engine.clone();
        let flags = preset.flags.clone();
        let pattern = preset.output_pattern.clone();
        let name = preset.name.clone();
        self.extra_args_input
            .update(cx, |st, cx| st.set_value(flags, window, cx));
        if !pattern.is_empty() {
            self.output_pattern_input
                .update(cx, |st, cx| st.set_value(pattern, window, cx));
        }
        self.preset_name_input
            .update(cx, |st, cx| st.set_value(name.clone(), window, cx));
        self.feedback = Some((format!("Applied flag preset '{name}'."), false));
        cx.notify();
    }

    fn save_flag_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a name for the flag preset first.".into(), true));
            cx.notify();
            return;
        }
        let flags = self.extra_args_input.read(cx).value().trim().to_string();
        let pattern = self.output_pattern_input.read(cx).value().trim().to_string();
        let preset = FlagPreset {
            name: name.clone(),
            renderer: self.renderer,
            flags,
            engine: self.engine.clone(),
            output_pattern: pattern,
        };

        if let Some(existing) = self
            .flag_presets
            .iter_mut()
            .find(|p| p.renderer == self.renderer && p.name.eq_ignore_ascii_case(&name))
        {
            *existing = preset;
            self.feedback = Some((format!("Updated flag preset '{name}'."), false));
        } else {
            self.flag_presets.push(preset);
            self.feedback = Some((format!("Saved flag preset '{name}'."), false));
        }
        self.selected_preset_name = Some(name);
        self.preset_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_settings(cx);
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset_name.take() else {
            return;
        };
        let before = self.flag_presets.len();
        self.flag_presets
            .retain(|p| !(p.renderer == self.renderer && p.name == name));
        if self.flag_presets.len() < before {
            self.persist_settings(cx);
            self.feedback = Some((format!("Deleted flag preset '{name}'."), false));
        }
        cx.notify();
    }

    fn current_render_mode(&self, cx: &App) -> RenderMode {
        match self.mode_kind {
            ModeKind::Animation => RenderMode::Animation,
            ModeKind::SingleFrame => {
                let f = self
                    .single_frame_input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(1);
                RenderMode::SingleFrame(f)
            }
            ModeKind::FrameRange => {
                let start = self
                    .start_frame_input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(1);
                let end = self
                    .end_frame_input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(250);
                let step = self
                    .step_frame_input
                    .read(cx)
                    .value()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(1)
                    .max(1);
                RenderMode::FrameRange { start, end, step }
            }
        }
    }

    fn draft_job(&self, project_override: Option<PathBuf>, cx: &App) -> RenderJob {
        let exe_str = self.exec_input.read(cx).value().trim().to_string();
        let render_mode = self.current_render_mode(cx);
        let frames_total = match render_mode {
            RenderMode::Animation => 0,
            RenderMode::SingleFrame(_) => 1,
            RenderMode::FrameRange { start, end, step } if end >= start => {
                ((end - start) as usize) / (step.max(1) as usize) + 1
            }
            RenderMode::FrameRange { .. } => 0,
        };
        RenderJob {
            id: 0,
            renderer: self.renderer,
            project_file: project_override
                .or_else(|| self.project_file.clone())
                .unwrap_or_default(),
            executable: resolve_executable_path(&PathBuf::from(exe_str)),
            render_mode,
            output_dir: self.output_dir.clone(),
            output_pattern: self.output_pattern_input.read(cx).value().to_string(),
            engine: self.engine.clone(),
            extra_args: self.extra_args_input.read(cx).value().to_string(),
            status: JobStatus::Pending,
            elapsed_secs: None,
            skip_verified_frames: self.skip_verified_frames,
            max_retries: self.current_max_retries(cx),
            frames_completed: 0,
            frames_skipped: 0,
            frames_total,
        }
    }

    fn pick_executable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = format!("Choose {} Executable", self.renderer.label());
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true, // macOS .app bundles appear as directories
            multiple: false,
            prompt: Some(prompt.into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let resolved = resolve_executable_path(&path);
                let resolved_str = resolved.display().to_string();
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.renderer_executables.insert(this.renderer, resolved);
                        this.exec_input.update(cx, |state, cx| {
                            state.set_value(resolved_str, window, cx)
                        });
                        this.persist_settings(cx);
                        this.feedback = None;
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn pick_project_files(&mut self, cx: &mut Context<Self>) {
        let prompt = format!("Choose {} File(s)", self.renderer.scene_hint());
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update(cx, |this, cx| {
                    if paths.len() == 1 {
                        this.project_file = Some(paths[0].clone());
                        if !this.pending_rerender_ranges.is_empty()
                            && !this.exec_input.read(cx).value().trim().is_empty()
                        {
                            let pending = std::mem::take(&mut this.pending_rerender_ranges);
                            this.queue_rerender_spans_now(pending, cx);
                            return;
                        }
                    } else {
                        let mut added = 0usize;
                        for path in paths {
                            let mut job = this.draft_job(Some(path), cx);
                            if !job.executable.as_os_str().is_empty() {
                                job.id = this.next_job_id;
                                this.next_job_id += 1;
                                this.jobs.push(job);
                                added += 1;
                            }
                        }
                        if added > 0 {
                            this.persist_queue_disk();
                            this.feedback =
                                Some((format!("Added {added} job(s) to render queue."), false));
                        } else {
                            this.feedback = Some((
                                "Set the renderer executable before queuing multiple files.".into(),
                                true,
                            ));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn pick_output_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Output Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.output_dir = Some(dir);
                    this.persist_settings(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn add_current_to_queue(&mut self, cx: &mut Context<Self>) {
        let mut job = self.draft_job(None, cx);
        if job.executable.as_os_str().is_empty() {
            self.feedback = Some(("Choose a renderer executable first.".into(), true));
            cx.notify();
            return;
        }
        if job.project_file.as_os_str().is_empty() {
            self.feedback = Some((
                "Choose a scene/project file first (or drop files here).".into(),
                true,
            ));
            cx.notify();
            return;
        }
        job.id = self.next_job_id;
        self.next_job_id += 1;
        let name = job.display_name();
        self.jobs.push(job);
        self.persist_queue_disk();
        self.feedback = Some((format!("Queued '{name}'."), false));
        cx.notify();
    }

    fn queue_dropped_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = 0usize;
        for p in paths {
            if p.is_file() {
                let mut job = self.draft_job(Some(p.clone()), cx);
                if job.executable.as_os_str().is_empty() {
                    self.project_file = Some(p.clone());
                    self.feedback = Some((
                        "Set renderer executable first, then click Add to Queue.".into(),
                        true,
                    ));
                    cx.notify();
                    return;
                }
                job.id = self.next_job_id;
                self.next_job_id += 1;
                self.jobs.push(job);
                added += 1;
            }
        }
        if added > 0 {
            self.persist_queue_disk();
            self.feedback = Some((format!("Dropped & queued {added} file(s)."), false));
            cx.notify();
        }
    }

    fn start_queue(&mut self, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let pending: Vec<RenderJob> = self
            .jobs
            .iter()
            .filter(|j| j.status == JobStatus::Pending)
            .cloned()
            .collect();
        if pending.is_empty() {
            self.feedback = Some(("No pending jobs in queue.".into(), true));
            cx.notify();
            return;
        }

        self.is_running = true;
        self.has_interrupted_recovery = false;
        self.active_eta_secs = None;
        self.feedback = None;
        self.persist_queue_disk();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            run_render_queue(pending, cancel, tx);
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut completed = false;
                let mut batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    if matches!(ev, RenderEvent::QueueCompleted) {
                        completed = true;
                    }
                    batch.push(ev);
                }
                if !batch.is_empty() {
                    let res = this.update(cx, |this, cx| {
                        for ev in batch {
                            match ev {
                                RenderEvent::JobStarted { job_id, command } => {
                                    if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                        j.status = JobStatus::Running;
                                    }
                                    this.active_eta_secs = None;
                                    this.persist_queue_disk();
                                    this.logs.push(format!("=== [JOB #{job_id}] {command}"));
                                }
                                RenderEvent::Log { line, .. } => {
                                    this.logs.push(line);
                                    if this.logs.len() > 3000 {
                                        this.logs.drain(0..300);
                                    }
                                }
                                RenderEvent::FrameProgress {
                                    job_id,
                                    completed,
                                    skipped,
                                    total,
                                    eta_secs,
                                } => {
                                    if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                        j.frames_completed = completed;
                                        j.frames_skipped = skipped;
                                        j.frames_total = total;
                                    }
                                    this.active_eta_secs = eta_secs;
                                }
                                RenderEvent::HistoryRecorded(entry) => {
                                    this.render_history.push(entry);
                                    if this.render_history.len() > 200 {
                                        let excess = this.render_history.len() - 200;
                                        this.render_history.drain(0..excess);
                                    }
                                    this.persist_settings(cx);
                                }
                                RenderEvent::JobFinished {
                                    job_id,
                                    status,
                                    elapsed_secs,
                                } => {
                                    if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                        j.status = status.clone();
                                        j.elapsed_secs = Some(elapsed_secs);
                                    }
                                    this.persist_queue_disk();
                                    let tag = match &status {
                                        JobStatus::Completed => "[DONE]",
                                        JobStatus::Cancelled => "[CANCELLED]",
                                        _ => "[ERROR]",
                                    };
                                    this.logs.push(format!(
                                        "{tag} Job #{job_id} finished ({}) in {:.1}s",
                                        status.label(),
                                        elapsed_secs
                                    ));
                                }
                                RenderEvent::QueueCompleted => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.active_eta_secs = None;
                                    this.persist_queue_disk();
                                    let done_n = this
                                        .jobs
                                        .iter()
                                        .filter(|j| j.status == JobStatus::Completed)
                                        .count();
                                    let fail_n = this
                                        .jobs
                                        .iter()
                                        .filter(|j| matches!(j.status, JobStatus::Failed { .. }))
                                        .count();
                                    this.feedback = Some((
                                        format!(
                                            "Render queue finished: {done_n} completed, {fail_n} failed."
                                        ),
                                        fail_n > 0,
                                    ));
                                }
                            }
                        }
                        cx.notify();
                    });
                    if res.is_err() {
                        break;
                    }
                }
                if completed {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        })
        .detach();

        cx.notify();
    }

    fn stop_queue(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.logs.push("[CANCEL] Stopping active render job...".into());
            cx.notify();
        }
    }
}

impl Render for RenderQueuePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let preview = format_command_preview(&self.draft_job(None, cx));
        let pending_count = self
            .jobs
            .iter()
            .filter(|j| j.status == JobStatus::Pending)
            .count();
        let detected_for_current = detect_renderer_executable(self.renderer);
        let engine_opts = self.renderer.engine_options();
        let current_presets: Vec<FlagPreset> = self
            .flag_presets
            .iter()
            .filter(|p| p.renderer == self.renderer)
            .cloned()
            .collect();

        let stats_for_renderer = summarize_render_history(&self.render_history, Some(self.renderer));
        let stats_all = summarize_render_history(&self.render_history, None);
        let active_stats = if stats_for_renderer.total_jobs > 0 {
            (&stats_for_renderer, self.renderer.short_label())
        } else {
            (&stats_all, "All")
        };

        // Estimate queue ETA from historical avg/frame when idle or live ETA when running
        let est_pending_frames: usize = self
            .jobs
            .iter()
            .filter(|j| j.status == JobStatus::Pending)
            .filter_map(RenderJob::expected_frame_count)
            .sum();
        let historical_eta = active_stats
            .0
            .avg_secs_per_frame
            .filter(|_| est_pending_frames > 0)
            .map(|avg| avg * est_pending_frames as f64);

        div()
            .id("render-queue-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.queue_dropped_paths(paths.paths(), cx);
            }))
            .child(panel_header("Render Queue", cx))
            // Interrupted Queue Auto-Resume Banner
            .when(self.has_interrupted_recovery && pending_count > 0 && !self.is_running, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.warning.opacity(0.14))
                        .border_1()
                        .border_color(theme.warning.opacity(0.45))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.warning)
                                .child(format!(
                                    "Recovered {pending_count} unfinished job(s) from an interrupted render session."
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("rq-resume-interrupted")
                                        .label("Resume Queue")
                                        .icon(IconName::Play)
                                        .primary()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_queue(cx);
                                        })),
                                )
                                .child(
                                    Button::new("rq-dismiss-recovery")
                                        .label("Dismiss")
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.has_interrupted_recovery = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            // Pending Health Checker Handoff Banner (if scene file wasn't chosen yet)
            .when(!self.pending_rerender_ranges.is_empty(), |el| {
                let n_ranges = self.pending_rerender_ranges.len();
                let n_frames: usize = self
                    .pending_rerender_ranges
                    .iter()
                    .map(FrameRangeSpan::count)
                    .sum();
                let can_queue = self.project_file.is_some()
                    && !self.exec_input.read(cx).value().trim().is_empty();
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.info.opacity(0.14))
                        .border_1()
                        .border_color(theme.info.opacity(0.45))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.info)
                                .child(format!(
                                    "Health Checker handoff ready: {n_frames} bad frame(s) in {n_ranges} range(s). Choose a scene file above to queue them."
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    Button::new("rq-commit-handoff")
                                        .label("Queue Bad Ranges")
                                        .primary()
                                        .xsmall()
                                        .disabled(!can_queue)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let pending =
                                                std::mem::take(&mut this.pending_rerender_ranges);
                                            this.queue_rerender_spans_now(pending, cx);
                                        })),
                                )
                                .child(
                                    Button::new("rq-clear-handoff")
                                        .label("Cancel")
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_rerender_ranges.clear();
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            // Job Composer Card
            .child(
                section_card(cx)
                    .gap_2()
                    // Renderer Profile Selector Row
                    .child({
                        let current_renderer = self.renderer;
                        let rq_entity = cx.entity().downgrade();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Renderer:", cx))
                            .child(
                                Button::new("rq-renderer-menu")
                                    .label(format!("{} ▾", current_renderer.label()))
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("CLI Renderer");
                                            for kind in RendererKind::ALL {
                                                let weak = rq_entity.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(kind.label())
                                                        .checked(current_renderer == kind)
                                                        .on_click(move |_, window, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.switch_renderer(
                                                                    kind, window, cx,
                                                                );
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            )
                    })
                    // Executable Row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("rq-exec")
                                    .label("Executable")
                                    .icon(IconName::Terminal)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_executable(window, cx);
                                    })),
                            )
                            .child(div().flex_1().child(Input::new(&self.exec_input).small()))
                            .when_some(detected_for_current, |el, detected| {
                                let label = format!("Auto-Detect {}", self.renderer.short_label());
                                el.child(
                                    Button::new("rq-autodetect")
                                        .label(label)
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let s = detected.display().to_string();
                                            this.renderer_executables
                                                .insert(this.renderer, detected.clone());
                                            this.exec_input.update(cx, |st, cx| {
                                                st.set_value(s, window, cx)
                                            });
                                            this.persist_settings(cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    // Project file + Output folder + Output pattern row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("rq-proj")
                                    .label("Scene File(s)")
                                    .icon(IconName::Clapperboard)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_project_files(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if self.project_file.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .truncate()
                                    .child(
                                        self.project_file
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| {
                                                format!(
                                                    "Select {} (or drop files here)",
                                                    self.renderer.scene_hint()
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                Button::new("rq-out")
                                    .label("Output Folder")
                                    .icon(IconName::Folder)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_output_dir(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .w(px(170.))
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if self.output_dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .truncate()
                                    .child(
                                        self.output_dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| "Optional output dir".into()),
                                    ),
                            )
                            .when(self.output_dir.is_some(), |el| {
                                el.child(
                                    Button::new("rq-clear-out")
                                        .icon(IconName::X)
                                        .tooltip("Clear output folder override")
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.output_dir = None;
                                            this.persist_settings(cx);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .w(px(190.))
                                    .child(Input::new(&self.output_pattern_input).small()),
                            ),
                    )
                    // Frame Range + Dynamic Engine Selector row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(field_label("Frames:", cx))
                                    .child({
                                        let b = Button::new("rm-anim")
                                            .label("Scene Range")
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode_kind = ModeKind::Animation;
                                                cx.notify();
                                            }));
                                        if self.mode_kind == ModeKind::Animation {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("rm-single")
                                            .label("Single Frame")
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode_kind = ModeKind::SingleFrame;
                                                cx.notify();
                                            }));
                                        if self.mode_kind == ModeKind::SingleFrame {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("rm-range")
                                            .label("Frame Range")
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode_kind = ModeKind::FrameRange;
                                                cx.notify();
                                            }));
                                        if self.mode_kind == ModeKind::FrameRange {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    }),
                            )
                            .when(self.mode_kind == ModeKind::SingleFrame, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("Frame:", cx))
                                        .child(
                                            div()
                                                .w(px(64.))
                                                .child(Input::new(&self.single_frame_input).small()),
                                        ),
                                )
                            })
                            .when(self.mode_kind == ModeKind::FrameRange, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("Start:", cx))
                                        .child(
                                            div()
                                                .w(px(58.))
                                                .child(Input::new(&self.start_frame_input).small()),
                                        )
                                        .child(field_label("End:", cx))
                                        .child(
                                            div()
                                                .w(px(58.))
                                                .child(Input::new(&self.end_frame_input).small()),
                                        )
                                        .child(field_label("Step:", cx))
                                        .child(
                                            div()
                                                .w(px(48.))
                                                .child(Input::new(&self.step_frame_input).small()),
                                        ),
                                )
                            })
                            .when(!engine_opts.is_empty(), |el| {
                                let current_engine = self.engine.clone();
                                let active_engine_label = engine_opts
                                    .iter()
                                    .find(|(_, val)| *val == current_engine.as_str())
                                    .map(|(label, _)| (*label).to_string())
                                    .unwrap_or_else(|| {
                                        if current_engine.is_empty() {
                                            "Default".into()
                                        } else {
                                            current_engine.clone()
                                        }
                                    });
                                let rq_entity_eng = cx.entity().downgrade();
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .ml_auto()
                                        .child(field_label("Engine:", cx))
                                        .child(
                                            Button::new("rq-engine-menu")
                                                .label(format!("{active_engine_label} ▾"))
                                                .outline()
                                                .small()
                                                .dropdown_menu_with_anchor(
                                                    Anchor::TopRight,
                                                    move |mut menu, _, _| {
                                                        menu = menu.label("Render Engine");
                                                        for &(label, val) in engine_opts {
                                                            let weak = rq_entity_eng.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(label)
                                                                    .checked(current_engine == val)
                                                                    .on_click(move |_, _, cx| {
                                                                        let _ = weak.update(
                                                                            cx,
                                                                            |this, cx| {
                                                                                this.engine =
                                                                                    val.to_string();
                                                                                cx.notify();
                                                                            },
                                                                        );
                                                                    }),
                                                            );
                                                        }
                                                        menu
                                                    },
                                                ),
                                        ),
                                )
                            }),
                    )
                    // Custom CLI Flags + Resilience Options + Add to Queue row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("Flags:", cx))
                            .child(div().flex_1().min_w(px(180.)).child(Input::new(&self.extra_args_input).small()))
                            .child(
                                Checkbox::new("rq-skip-verified")
                                    .label("Skip verified frames")
                                    .checked(self.skip_verified_frames)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.skip_verified_frames = *checked;
                                        this.persist_settings(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(field_label("Retries:", cx))
                            .child(
                                div()
                                    .w(px(46.))
                                    .child(Input::new(&self.max_retries_input).small()),
                            )
                            .child(
                                Button::new("rq-add")
                                    .label("Add to Queue")
                                    .icon(IconName::Plus)
                                    .primary()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_current_to_queue(cx);
                                    })),
                            ),
                    )
                    // Saved Flag Presets Bar (Apply / Save / Delete)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Flag Presets:", cx))
                            .children(current_presets.into_iter().enumerate().map(|(i, preset)| {
                                let is_sel =
                                    self.selected_preset_name.as_deref() == Some(&preset.name);
                                let label = preset.name.clone();
                                let b = Button::new(("rq-preset", i))
                                    .label(label)
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_flag_preset(&preset, window, cx);
                                    }));
                                if is_sel { b.primary() } else { b.outline() }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .ml_auto()
                                    .child(
                                        div()
                                            .w(px(160.))
                                            .child(Input::new(&self.preset_name_input).small()),
                                    )
                                    .child(
                                        Button::new("rq-save-preset")
                                            .label("Save Flags")
                                            .icon(IconName::Save)
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_flag_preset(window, cx);
                                            })),
                                    )
                                    .when(self.selected_preset_name.is_some(), |el| {
                                        el.child(
                                            Button::new("rq-del-preset")
                                                .icon(IconName::Trash)
                                                .tooltip("Delete selected flag preset")
                                                .ghost()
                                                .xsmall()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.delete_selected_preset(cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
                    // Live command preview
                    .child(
                        div()
                            .px_3()
                            .py(px(5.))
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(format!("$ {preview}")),
                    ),
            )
            // Bottom 2-column split: Left Queue List, Right Live Render Console
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Job Queue
                    .child(
                        section_card(cx)
                            .w(px(460.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title(
                                        &format!("Render Queue ({} jobs)", self.jobs.len()),
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .child(
                                                Button::new("rq-clear-done")
                                                    .label("Clear Done")
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.jobs.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.jobs.retain(|j| {
                                                            j.status == JobStatus::Pending
                                                                || j.status == JobStatus::Running
                                                        });
                                                        this.persist_queue_disk();
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("rq-clear-all")
                                                    .label("Clear All")
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.is_running || self.jobs.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.jobs.clear();
                                                        this.has_interrupted_recovery = false;
                                                        this.persist_queue_disk();
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("rq-jobs-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(if self.jobs.is_empty() {
                                        div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Queue is empty. Pick a renderer profile & scene file above or drag-and-drop scene files onto this panel.")
                                            .into_any_element()
                                    } else {
                                        let len = self.jobs.len();
                                        div()
                                            .flex()
                                            .flex_col()
                                            .children(self.jobs.iter().enumerate().map(|(idx, job)| {
                                                let badge_kind = match &job.status {
                                                    JobStatus::Pending => BadgeKind::Neutral,
                                                    JobStatus::Running => BadgeKind::Info,
                                                    JobStatus::Completed => BadgeKind::Success,
                                                    JobStatus::Failed { .. } => BadgeKind::Danger,
                                                    JobStatus::Cancelled => BadgeKind::Warning,
                                                };
                                                let job_id = job.id;
                                                let is_pending = job.status == JobStatus::Pending;
                                                let can_retry = matches!(
                                                    job.status,
                                                    JobStatus::Failed { .. } | JobStatus::Cancelled
                                                );
                                                let elapsed = job
                                                    .elapsed_secs
                                                    .map(|s| format!(" · {}", format_duration_human(s)))
                                                    .unwrap_or_default();
                                                let prog = if job.frames_total > 0
                                                    && (job.frames_completed > 0 || job.frames_skipped > 0)
                                                {
                                                    if job.frames_skipped > 0 {
                                                        format!(
                                                            " · {}/{}f ({} skip)",
                                                            job.frames_completed,
                                                            job.frames_total,
                                                            job.frames_skipped
                                                        )
                                                    } else {
                                                        format!(
                                                            " · {}/{}f",
                                                            job.frames_completed, job.frames_total
                                                        )
                                                    }
                                                } else {
                                                    String::new()
                                                };
                                                let subtitle = format!(
                                                    "{} · {}{}{}",
                                                    job.renderer.short_label(),
                                                    job.render_mode.label(),
                                                    prog,
                                                    elapsed
                                                );

                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .px_3()
                                                    .py_2()
                                                    .border_b_1()
                                                    .border_color(theme.table_row_border)
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap(px(2.))
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(theme.foreground)
                                                                    .truncate()
                                                                    .child(format!(
                                                                        "#{} {}",
                                                                        job.id,
                                                                        job.display_name()
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .truncate()
                                                                    .child(subtitle),
                                                            ),
                                                    )
                                                    .child(status_badge(
                                                        job.status.label(),
                                                        badge_kind,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(2.))
                                                            .when(is_pending && idx > 0 && !self.is_running, |el| {
                                                                el.child(
                                                                    Button::new(("rq-up", idx))
                                                                        .icon(IconName::ArrowUp)
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            if idx > 0 && idx < this.jobs.len() {
                                                                                this.jobs.swap(idx, idx - 1);
                                                                                cx.notify();
                                                                            }
                                                                        })),
                                                                )
                                                            })
                                                            .when(is_pending && idx + 1 < len && !self.is_running, |el| {
                                                                el.child(
                                                                    Button::new(("rq-dn", idx))
                                                                        .icon(IconName::ArrowDown)
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            if idx + 1 < this.jobs.len() {
                                                                                this.jobs.swap(idx, idx + 1);
                                                                                cx.notify();
                                                                            }
                                                                        })),
                                                                )
                                                            })
                                                            .when(can_retry && !self.is_running, |el| {
                                                                el.child(
                                                                    Button::new(("rq-retry", job_id as usize))
                                                                        .icon(IconName::RefreshCcw)
                                                                        .tooltip("Reset job to Pending")
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                                                                j.status = JobStatus::Pending;
                                                                                j.elapsed_secs = None;
                                                                                j.frames_completed = 0;
                                                                                j.frames_skipped = 0;
                                                                            }
                                                                            this.persist_queue_disk();
                                                                            cx.notify();
                                                                        })),
                                                                )
                                                            })
                                                            .when(job.status != JobStatus::Running, |el| {
                                                                el.child(
                                                                    Button::new(("rq-del", job_id as usize))
                                                                        .icon(IconName::Trash)
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            this.jobs.retain(|j| j.id != job_id);
                                                                            this.persist_queue_disk();
                                                                            cx.notify();
                                                                        })),
                                                                )
                                                            }),
                                                    )
                                            }))
                                            .into_any_element()
                                    }),
                            )
                            // Start / Stop Queue button
                            .child(if self.is_running {
                                Button::new("rq-stop")
                                    .label("Stop Queue (Terminate Active Render)")
                                    .icon(IconName::Square)
                                    .danger()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_queue(cx);
                                    }))
                            } else {
                                Button::new("rq-start")
                                    .label(format!("Start Render Queue ({pending_count} pending)"))
                                    .icon(IconName::Play)
                                    .primary()
                                    .disabled(pending_count == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_queue(cx);
                                    }))
                            }),
                    )
                    // Right: Live Render Output
                    .child(
                        section_card(cx)
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Renderer Console Output", cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .when_some(active_stats.0.avg_secs_per_frame, |el, avg| {
                                                el.child(status_badge(
                                                    format!(
                                                        "{} Stats: {}f · {:.1}s/f",
                                                        active_stats.1,
                                                        active_stats.0.total_frames,
                                                        avg
                                                    ),
                                                    BadgeKind::Neutral,
                                                    cx,
                                                ))
                                            })
                                            .when_some(
                                                self.active_eta_secs.or(historical_eta),
                                                |el, eta| {
                                                    let prefix = if self.is_running {
                                                        "ETA ~"
                                                    } else {
                                                        "Est ~"
                                                    };
                                                    el.child(status_badge(
                                                        format!(
                                                            "{prefix}{}",
                                                            format_duration_human(eta)
                                                        ),
                                                        BadgeKind::Info,
                                                        cx,
                                                    ))
                                                },
                                            )
                                            .child(if self.is_running {
                                                status_badge("Rendering", BadgeKind::Info, cx)
                                            } else {
                                                status_badge("Idle", BadgeKind::Neutral, cx)
                                            })
                                            .child(
                                                Button::new("rq-clear-log")
                                                    .label("Clear")
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.logs.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.logs.clear();
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(log_console(
                                "rq-log-scroll",
                                &self.logs,
                                "Renderer stdout and stderr will stream here live while the queue runs.",
                                cx,
                            )),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
