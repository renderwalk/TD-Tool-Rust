use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::render_queue::{
    JobStatus, RenderEngine, RenderEvent, RenderJob, RenderMode, detect_blender_executables,
    format_command_preview, resolve_executable_path, run_render_queue,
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
    detected_blenders: Vec<PathBuf>,
    exec_input: Entity<InputState>,
    project_file: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    output_pattern_input: Entity<InputState>,
    extra_args_input: Entity<InputState>,
    is_blender: bool,
    engine: RenderEngine,
    mode_kind: ModeKind,
    single_frame_input: Entity<InputState>,
    start_frame_input: Entity<InputState>,
    end_frame_input: Entity<InputState>,
    step_frame_input: Entity<InputState>,

    next_job_id: u64,
    jobs: Vec<RenderJob>,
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
        let detected_blenders = detect_blender_executables();
        let (saved_exec, saved_out) = {
            let guard = config.lock().unwrap();
            (
                guard
                    .renderer_executable
                    .clone()
                    .or_else(|| detected_blenders.first().cloned()),
                guard.last_render_output_dir.clone(),
            )
        };

        let exec_default = saved_exec
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let exec_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to Blender or renderer executable...")
                .default_value(exec_default)
        });
        let output_pattern_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional filename (e.g. render_####)")
        });
        let extra_args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional extra flags (e.g. -F EXR -t 0 -- --samples 128)")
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

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&exec_input, |this, _, _: &InputEvent, cx| {
            this.persist_settings(cx);
            cx.notify();
        }));
        for inp in [
            &output_pattern_input,
            &extra_args_input,
            &single_frame_input,
            &start_frame_input,
            &end_frame_input,
            &step_frame_input,
        ] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| {
                cx.notify();
            }));
        }

        Self {
            config,
            detected_blenders,
            exec_input,
            project_file: None,
            output_dir: saved_out,
            output_pattern_input,
            extra_args_input,
            is_blender: true,
            engine: RenderEngine::SceneDefault,
            mode_kind: ModeKind::Animation,
            single_frame_input,
            start_frame_input,
            end_frame_input,
            step_frame_input,
            next_job_id: 1,
            jobs: Vec::new(),
            is_running: false,
            cancel_flag: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn persist_settings(&self, cx: &App) {
        if let Ok(mut cfg) = self.config.lock() {
            let exe = self.exec_input.read(cx).value().trim().to_string();
            cfg.renderer_executable = if exe.is_empty() {
                None
            } else {
                Some(PathBuf::from(exe))
            };
            cfg.last_render_output_dir = self.output_dir.clone();
            let _ = save_config(&cfg);
        }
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
        RenderJob {
            id: 0,
            project_file: project_override
                .or_else(|| self.project_file.clone())
                .unwrap_or_default(),
            executable: resolve_executable_path(&PathBuf::from(exe_str)),
            is_blender: self.is_blender,
            render_mode: self.current_render_mode(cx),
            output_dir: self.output_dir.clone(),
            output_pattern: self.output_pattern_input.read(cx).value().to_string(),
            engine: self.engine,
            extra_args: self.extra_args_input.read(cx).value().to_string(),
            status: JobStatus::Pending,
            elapsed_secs: None,
        }
    }

    fn pick_executable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true, // macOS .app bundles appear as directories
            multiple: false,
            prompt: Some("Choose Renderer Executable (or Blender.app)".into()),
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
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Choose Project File(s) (.blend, etc.)".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update(cx, |this, cx| {
                    if paths.len() == 1 {
                        this.project_file = Some(paths[0].clone());
                    } else {
                        // Multiple files selected: queue them directly!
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
                            this.feedback =
                                Some((format!("Added {added} job(s) to render queue."), false));
                        } else {
                            this.feedback = Some((
                                "Set the renderer executable before queuing multiple files."
                                    .into(),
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
            self.feedback = Some(("Choose a project file first (or drop files here).".into(), true));
            cx.notify();
            return;
        }
        job.id = self.next_job_id;
        self.next_job_id += 1;
        let name = job.display_name();
        self.jobs.push(job);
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
                this_inc(&mut self.next_job_id);
                self.jobs.push(job);
                added += 1;
            }
        }
        if added > 0 {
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
        self.feedback = None;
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
                                    this.logs.push(format!("=== [JOB #{job_id}] {command}"));
                                }
                                RenderEvent::Log { line, .. } => {
                                    this.logs.push(line);
                                    if this.logs.len() > 3000 {
                                        this.logs.drain(0..300);
                                    }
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

fn this_inc(v: &mut u64) {
    *v += 1;
}

impl Render for RenderQueuePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let preview = format_command_preview(&self.draft_job(None, cx));
        let pending_count = self
            .jobs
            .iter()
            .filter(|j| j.status == JobStatus::Pending)
            .count();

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
            .child(panel_header(
                "Render Queue",
                "Queue local Blender or CLI render jobs with frame ranges, custom flags, drag-and-drop, and live logs.",
                cx,
            ))
            // Job Composer Card
            .child(
                section_card(cx)
                    // Renderer Executable Row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("rq-exec")
                                    .label("Renderer")
                                    .icon(IconName::Terminal)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_executable(window, cx);
                                    })),
                            )
                            .child(div().flex_1().child(Input::new(&self.exec_input).small()))
                            .when(!self.detected_blenders.is_empty(), |el| {
                                let first = self.detected_blenders[0].clone();
                                el.child(
                                    Button::new("rq-autodetect")
                                        .label("Use Detected Blender")
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let s = first.display().to_string();
                                            this.exec_input.update(cx, |st, cx| {
                                                st.set_value(s, window, cx)
                                            });
                                            this.persist_settings(cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    // Project file + Output folder row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("rq-proj")
                                    .label("Project File(s)")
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
                                                "Select .blend / project file (or drop files anywhere here)"
                                                    .into()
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
                                    .w(px(190.))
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
                            }),
                    )
                    // Blender options row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                Checkbox::new("rq-is-blender")
                                    .label("Blender CLI (-b)")
                                    .checked(self.is_blender)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.is_blender = *checked;
                                        cx.notify();
                                    })),
                            )
                            .when(self.is_blender, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("Mode:", cx))
                                        .child({
                                            let b = Button::new("rm-anim")
                                                .label("Animation")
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
                                                    .w(px(60.))
                                                    .child(Input::new(&self.start_frame_input).small()),
                                            )
                                            .child(field_label("End:", cx))
                                            .child(
                                                div()
                                                    .w(px(60.))
                                                    .child(Input::new(&self.end_frame_input).small()),
                                            )
                                            .child(field_label("Step:", cx))
                                            .child(
                                                div()
                                                    .w(px(50.))
                                                    .child(Input::new(&self.step_frame_input).small()),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .ml_auto()
                                        .child(field_label("Engine:", cx))
                                        .children(RenderEngine::ALL.into_iter().enumerate().map(
                                            |(i, eng)| {
                                                let b = Button::new(("eng-btn", i))
                                                    .label(eng.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.engine = eng;
                                                        cx.notify();
                                                    }));
                                                if self.engine == eng {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            },
                                        )),
                                )
                            }),
                    )
                    // Output pattern + Custom CLI flags + Add button
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(self.is_blender && self.output_dir.is_some(), |el| {
                                el.child(
                                    div()
                                        .w(px(210.))
                                        .child(Input::new(&self.output_pattern_input).small()),
                                )
                            })
                            .child(div().flex_1().child(Input::new(&self.extra_args_input).small()))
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
                    // Live command preview
                    .child(
                        div()
                            .px_3()
                            .py(px(6.))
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
                            .w(px(450.))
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
                                            .child("Queue is empty. Pick a file above or drag-and-drop .blend files onto this panel.")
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
                                                    .map(|s| format!(" · {s:.1}s"))
                                                    .unwrap_or_default();
                                                let subtitle = format!(
                                                    "{}{}",
                                                    job.render_mode.label(),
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
                                                                            }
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
