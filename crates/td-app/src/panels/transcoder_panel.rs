use std::path::{Path, PathBuf};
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
use td_core::renamer::natural_cmp;
use td_core::transcoder::{
    AudioOption, FrameRatePreset, ImageOutputFormat, ScalePreset, TranscodeEvent, TranscodeInput,
    TranscodeJob, TranscodeJobStatus, TranscodeMode, VideoPreset, compute_output_path,
    detect_ffmpeg_executable, detect_image_sequences, format_ffmpeg_preview, is_image_file,
    is_video_file, run_transcode_batch,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

pub struct TranscoderPanel {
    config: Arc<Mutex<AppConfig>>,
    mode: TranscodeMode,
    ffmpeg_input: Entity<InputState>,
    output_dir: Option<PathBuf>,
    overwrite: bool,

    // Video & sequence settings
    video_preset: VideoPreset,
    crf_input: Entity<InputState>,
    audio: AudioOption,
    scale: ScalePreset,
    fps: FrameRatePreset,
    exr_srgb_gamma: bool,
    extra_args_input: Entity<InputState>,

    // Image-to-image settings
    image_format: ImageOutputFormat,
    jpeg_quality_input: Entity<InputState>,

    // Queue & runner state
    next_job_id: u64,
    jobs: Vec<TranscodeJob>,
    pub is_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    logs: Vec<String>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl TranscoderPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let detected = detect_ffmpeg_executable();
        let (saved_ffmpeg, saved_out) = {
            let guard = config.lock().unwrap();
            (
                guard.ffmpeg_path.clone().or(detected),
                guard.last_transcode_output_dir.clone(),
            )
        };

        let ffmpeg_default = saved_ffmpeg
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let ffmpeg_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to ffmpeg binary (e.g. /opt/homebrew/bin/ffmpeg)")
                .default_value(ffmpeg_default)
        });
        let crf_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("18")
                .default_value("18")
        });
        let extra_args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional extra FFmpeg flags (e.g. -color_primaries bt709)")
        });
        let jpeg_quality_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("90")
                .default_value("90")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&ffmpeg_input, |this, _, _: &InputEvent, cx| {
            this.persist_settings(cx);
            cx.notify();
        }));
        for inp in [&crf_input, &extra_args_input, &jpeg_quality_input] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| {
                cx.notify();
            }));
        }

        Self {
            config,
            mode: TranscodeMode::VideoToVideo,
            ffmpeg_input,
            output_dir: saved_out,
            overwrite: false,
            video_preset: VideoPreset::Mp4H264,
            crf_input,
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Original,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_args_input,
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality_input,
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
            let ff = self.ffmpeg_input.read(cx).value().trim().to_string();
            cfg.ffmpeg_path = if ff.is_empty() {
                None
            } else {
                Some(PathBuf::from(ff))
            };
            cfg.last_transcode_output_dir = self.output_dir.clone();
            let _ = save_config(&cfg);
        }
    }

    fn has_valid_ffmpeg(&self, cx: &App) -> bool {
        let val = self.ffmpeg_input.read(cx).value().trim().to_string();
        if !val.is_empty() {
            let p = Path::new(&val);
            if p.is_file() {
                return true;
            }
        }
        detect_ffmpeg_executable().is_some()
    }

    fn parsed_crf(&self, cx: &App) -> u8 {
        self.crf_input
            .read(cx)
            .value()
            .trim()
            .parse::<u8>()
            .unwrap_or_else(|_| self.video_preset.default_crf())
            .min(51)
    }

    fn parsed_jpeg_quality(&self, cx: &App) -> u8 {
        self.jpeg_quality_input
            .read(cx)
            .value()
            .trim()
            .parse::<u8>()
            .unwrap_or(90)
            .clamp(1, 100)
    }

    fn make_job(&mut self, input: TranscodeInput, cx: &App) -> TranscodeJob {
        let ext = match &input {
            TranscodeInput::ImageFile(_) => self.image_format.extension(),
            _ => self.video_preset.extension(),
        };
        let output_path = compute_output_path(&input, self.output_dir.as_deref(), ext);
        let id = self.next_job_id;
        self.next_job_id += 1;

        TranscodeJob {
            id,
            input,
            output_path,
            video_preset: self.video_preset,
            crf: self.parsed_crf(cx),
            audio: self.audio,
            scale: self.scale,
            fps: self.fps,
            exr_srgb_gamma: self.exr_srgb_gamma,
            extra_ffmpeg_args: self.extra_args_input.read(cx).value().to_string(),
            image_format: self.image_format,
            jpeg_quality: self.parsed_jpeg_quality(cx),
            overwrite: self.overwrite,
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        }
    }

    fn sample_preview_job(&self, cx: &App) -> TranscodeJob {
        let (input, out_name) = match self.mode {
            TranscodeMode::VideoToVideo => (
                TranscodeInput::VideoFile(PathBuf::from("master_prores.mov")),
                format!("master_prores.{}", self.video_preset.extension()),
            ),
            TranscodeMode::ImageSequenceToVideo => (
                TranscodeInput::ImageSequence(td_core::transcoder::DetectedSequence {
                    directory: PathBuf::from("renders"),
                    prefix: "shot010_".into(),
                    extension: "exr".into(),
                    padding: 4,
                    start_frame: 1001,
                    end_frame: 1120,
                    frame_count: 120,
                    ffmpeg_pattern: PathBuf::from("renders/shot010_%04d.exr"),
                }),
                format!("shot010.{}", self.video_preset.extension()),
            ),
            TranscodeMode::ImageToImage => (
                TranscodeInput::ImageFile(PathBuf::from("frame_0001.png")),
                format!("frame_0001.{}", self.image_format.extension()),
            ),
        };
        TranscodeJob {
            id: 0,
            input,
            output_path: self
                .output_dir
                .as_ref()
                .map(|d| d.join(&out_name))
                .unwrap_or_else(|| PathBuf::from(out_name)),
            video_preset: self.video_preset,
            crf: self.parsed_crf(cx),
            audio: self.audio,
            scale: self.scale,
            fps: self.fps,
            exr_srgb_gamma: self.exr_srgb_gamma,
            extra_ffmpeg_args: self.extra_args_input.read(cx).value().to_string(),
            image_format: self.image_format,
            jpeg_quality: self.parsed_jpeg_quality(cx),
            overwrite: self.overwrite,
            status: TranscodeJobStatus::Pending,
            elapsed_secs: None,
        }
    }

    fn queue_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = 0usize;
        for path in paths {
            if path.is_dir() {
                match self.mode {
                    TranscodeMode::ImageSequenceToVideo => match detect_image_sequences(path) {
                        Ok(seqs) => {
                            for seq in seqs {
                                let job = self.make_job(TranscodeInput::ImageSequence(seq), cx);
                                self.jobs.push(job);
                                added += 1;
                            }
                        }
                        Err(e) => {
                            self.feedback = Some((format!("Sequence scan failed: {e}"), true));
                            cx.notify();
                            return;
                        }
                    },
                    TranscodeMode::VideoToVideo | TranscodeMode::ImageToImage => {
                        if let Ok(entries) = std::fs::read_dir(path) {
                            let mut files: Vec<PathBuf> = entries
                                .flatten()
                                .map(|e| e.path())
                                .filter(|p| {
                                    p.is_file()
                                        && !p
                                            .file_name()
                                            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                                        && match self.mode {
                                            TranscodeMode::VideoToVideo => is_video_file(p),
                                            TranscodeMode::ImageToImage => is_image_file(p),
                                            TranscodeMode::ImageSequenceToVideo => false,
                                        }
                                })
                                .collect();
                            files.sort_by(|a, b| {
                                natural_cmp(&a.to_string_lossy(), &b.to_string_lossy())
                            });
                            for f in files {
                                let input = match self.mode {
                                    TranscodeMode::VideoToVideo => TranscodeInput::VideoFile(f),
                                    TranscodeMode::ImageToImage => TranscodeInput::ImageFile(f),
                                    TranscodeMode::ImageSequenceToVideo => unreachable!(),
                                };
                                let job = self.make_job(input, cx);
                                self.jobs.push(job);
                                added += 1;
                            }
                        }
                    }
                }
            } else if path.is_file() {
                match self.mode {
                    TranscodeMode::VideoToVideo => {
                        let job = self.make_job(TranscodeInput::VideoFile(path.clone()), cx);
                        self.jobs.push(job);
                        added += 1;
                    }
                    TranscodeMode::ImageToImage => {
                        let job = self.make_job(TranscodeInput::ImageFile(path.clone()), cx);
                        self.jobs.push(job);
                        added += 1;
                    }
                    TranscodeMode::ImageSequenceToVideo => {
                        if let Some(parent) = path.parent()
                            && let Ok(seqs) = detect_image_sequences(parent)
                        {
                            for seq in seqs {
                                let job = self.make_job(TranscodeInput::ImageSequence(seq), cx);
                                self.jobs.push(job);
                                added += 1;
                            }
                        }
                    }
                }
            }
        }

        if added > 0 {
            self.feedback = Some((format!("Queued {added} transcode job(s)."), false));
        } else {
            let hint = match self.mode {
                TranscodeMode::VideoToVideo => "No matching video files found.",
                TranscodeMode::ImageSequenceToVideo => {
                    "No numbered image sequences (2+ frames) found in that folder."
                }
                TranscodeMode::ImageToImage => "No matching image files found.",
            };
            self.feedback = Some((hint.into(), true));
        }
        cx.notify();
    }

    fn pick_ffmpeg(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose FFmpeg Executable".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let path_str = path.display().to_string();
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.ffmpeg_input
                            .update(cx, |st, cx| st.set_value(path_str, window, cx));
                        this.persist_settings(cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn pick_input_files(&mut self, cx: &mut Context<Self>) {
        let title = match self.mode {
            TranscodeMode::VideoToVideo => "Choose Video File(s) to Transcode",
            TranscodeMode::ImageToImage => "Choose Image File(s) to Convert",
            TranscodeMode::ImageSequenceToVideo => "Choose Frame from Image Sequence",
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(title.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update(cx, |this, cx| {
                    this.queue_paths(&paths, cx);
                });
            }
        })
        .detach();
    }

    fn pick_input_folder(&mut self, cx: &mut Context<Self>) {
        let title = match self.mode {
            TranscodeMode::VideoToVideo => "Choose Folder of Videos",
            TranscodeMode::ImageToImage => "Choose Folder of Images",
            TranscodeMode::ImageSequenceToVideo => "Choose Folder Containing Image Sequence(s)",
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(title.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update(cx, |this, cx| {
                    this.queue_paths(&paths, cx);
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
            prompt: Some("Choose Output Folder for Transcoded Files".into()),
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

    fn start_batch(&mut self, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let pending: Vec<TranscodeJob> = self
            .jobs
            .iter()
            .filter(|j| j.status == TranscodeJobStatus::Pending)
            .cloned()
            .collect();
        if pending.is_empty() {
            self.feedback = Some(("Add files or sequences to the queue first.".into(), true));
            cx.notify();
            return;
        }

        let ffmpeg_bin = self.ffmpeg_input.read(cx).value().to_string();
        self.is_running = true;
        self.feedback = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            run_transcode_batch(pending, ffmpeg_bin, cancel, tx);
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut completed = false;
                let mut batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    if matches!(ev, TranscodeEvent::BatchCompleted) {
                        completed = true;
                    }
                    batch.push(ev);
                }
                if !batch.is_empty() {
                    let res = this.update(cx, |this, cx| {
                        for ev in batch {
                            match ev {
                                TranscodeEvent::JobStarted { job_id, summary } => {
                                    if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                        j.status = TranscodeJobStatus::Running;
                                    }
                                    this.logs.push(format!("=== [JOB #{job_id}] {summary}"));
                                }
                                TranscodeEvent::Log { line, .. } => {
                                    this.logs.push(line);
                                    if this.logs.len() > 3000 {
                                        this.logs.drain(0..300);
                                    }
                                }
                                TranscodeEvent::JobFinished {
                                    job_id,
                                    status,
                                    elapsed_secs,
                                } => {
                                    if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                        j.status = status.clone();
                                        j.elapsed_secs = Some(elapsed_secs);
                                    }
                                    let tag = match &status {
                                        TranscodeJobStatus::Completed => "[DONE]",
                                        TranscodeJobStatus::Cancelled => "[CANCELLED]",
                                        _ => "[ERROR]",
                                    };
                                    this.logs.push(format!(
                                        "{tag} Job #{job_id} ({}) in {:.2}s",
                                        status.label(),
                                        elapsed_secs
                                    ));
                                }
                                TranscodeEvent::BatchCompleted => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    let ok_n = this
                                        .jobs
                                        .iter()
                                        .filter(|j| j.status == TranscodeJobStatus::Completed)
                                        .count();
                                    let fail_n = this
                                        .jobs
                                        .iter()
                                        .filter(|j| {
                                            matches!(j.status, TranscodeJobStatus::Failed(_))
                                        })
                                        .count();
                                    this.feedback = Some((
                                        format!(
                                            "Transcode batch finished: {ok_n} completed, {fail_n} failed."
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

    fn stop_batch(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.logs.push("[CANCEL] Stopping active transcode job...".into());
            cx.notify();
        }
    }
}

impl Render for TranscoderPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let ffmpeg_ok = self.has_valid_ffmpeg(cx);
        let pending_count = self
            .jobs
            .iter()
            .filter(|j| j.status == TranscodeJobStatus::Pending)
            .count();
        let sample_cmd = format_ffmpeg_preview(
            &self.ffmpeg_input.read(cx).value(),
            &self.sample_preview_job(cx),
        );

        div()
            .id("transcoder-panel-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.queue_paths(paths.paths(), cx);
            }))
            .child(panel_header(
                "Batch Transcoder",
                "Convert QuickTime ProRes to MP4 (H.264/H.265), compile image sequences into video, or batch-convert images.",
                cx,
            ))
            // Configuration & Input Card
            .child(
                section_card(cx)
                    // Mode Tabs + FFmpeg Status
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div().flex().items_center().gap_2().children(
                                    TranscodeMode::ALL.into_iter().enumerate().map(|(i, m)| {
                                        let b = Button::new(("tc-mode", i))
                                            .label(m.label())
                                            .small()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.mode = m;
                                                cx.notify();
                                            }));
                                        if self.mode == m {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    }),
                                ),
                            )
                            .child(if self.mode == TranscodeMode::ImageToImage {
                                status_badge(
                                    "Built-In Rust Image Engine",
                                    BadgeKind::Success,
                                    cx,
                                )
                            } else if ffmpeg_ok {
                                status_badge("FFmpeg Ready", BadgeKind::Success, cx)
                            } else {
                                status_badge(
                                    "FFmpeg Not Found — Set Path Below",
                                    BadgeKind::Warning,
                                    cx,
                                )
                            }),
                    )
                    // FFmpeg Binary Row (for video/sequence modes)
                    .when(self.mode != TranscodeMode::ImageToImage, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("tc-pick-ffmpeg")
                                        .label("FFmpeg")
                                        .icon(IconName::Terminal)
                                        .outline()
                                        .small()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pick_ffmpeg(window, cx);
                                        })),
                                )
                                .child(div().flex_1().child(Input::new(&self.ffmpeg_input).small())),
                        )
                    })
                    // Video / Sequence Codec Settings
                    .when(self.mode != TranscodeMode::ImageToImage, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(field_label("Preset:", cx))
                                .children(VideoPreset::ALL.into_iter().enumerate().map(|(i, p)| {
                                    let b = Button::new(("tc-vpreset", i))
                                        .label(p.label())
                                        .xsmall()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.video_preset = p;
                                            if p.uses_crf() {
                                                let def = p.default_crf().to_string();
                                                this.crf_input.update(cx, |st, cx| {
                                                    st.set_value(def, window, cx)
                                                });
                                            }
                                            cx.notify();
                                        }));
                                    if self.video_preset == p {
                                        b.primary()
                                    } else {
                                        b.outline()
                                    }
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_3()
                                .when(self.video_preset.uses_crf(), |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(field_label("CRF:", cx))
                                            .child(
                                                div()
                                                    .w(px(54.))
                                                    .child(Input::new(&self.crf_input).small()),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("Scale:", cx))
                                        .children(ScalePreset::ALL.into_iter().enumerate().map(
                                            |(i, s)| {
                                                let b = Button::new(("tc-scale", i))
                                                    .label(s.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.scale = s;
                                                        cx.notify();
                                                    }));
                                                if self.scale == s {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            },
                                        )),
                                )
                                .when(self.mode == TranscodeMode::VideoToVideo, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(field_label("Audio:", cx))
                                            .children(
                                                AudioOption::ALL.into_iter().enumerate().map(
                                                    |(i, a)| {
                                                        let b = Button::new(("tc-audio", i))
                                                            .label(a.label())
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.audio = a;
                                                                    cx.notify();
                                                                },
                                                            ));
                                                        if self.audio == a {
                                                            b.primary()
                                                        } else {
                                                            b.outline()
                                                        }
                                                    },
                                                ),
                                            ),
                                    )
                                })
                                .when(self.mode == TranscodeMode::ImageSequenceToVideo, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(field_label("FPS:", cx))
                                            .children(
                                                FrameRatePreset::ALL.into_iter().enumerate().map(
                                                    |(i, f)| {
                                                        let b = Button::new(("tc-fps", i))
                                                            .label(f.label())
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.fps = f;
                                                                    cx.notify();
                                                                },
                                                            ));
                                                        if self.fps == f {
                                                            b.primary()
                                                        } else {
                                                            b.outline()
                                                        }
                                                    },
                                                ),
                                            ),
                                    )
                                    .child(
                                        Checkbox::new("tc-exr-gamma")
                                            .label("EXR sRGB gamma")
                                            .checked(self.exr_srgb_gamma)
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.exr_srgb_gamma = *checked;
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(Input::new(&self.extra_args_input).small())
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
                                .child(format!("$ {sample_cmd}")),
                        )
                    })
                    // Image -> Image Settings
                    .when(self.mode == TranscodeMode::ImageToImage, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(field_label("Output Format:", cx))
                                .children(ImageOutputFormat::ALL.into_iter().enumerate().map(
                                    |(i, fmt)| {
                                        let b = Button::new(("tc-ifmt", i))
                                            .label(fmt.label())
                                            .xsmall()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.image_format = fmt;
                                                cx.notify();
                                            }));
                                        if self.image_format == fmt {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_3()
                                .when(self.image_format == ImageOutputFormat::Jpeg, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(field_label("JPEG Quality (1-100):", cx))
                                            .child(
                                                div().w(px(64.)).child(
                                                    Input::new(&self.jpeg_quality_input).small(),
                                                ),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("Resize:", cx))
                                        .children(ScalePreset::ALL.into_iter().enumerate().map(
                                            |(i, s)| {
                                                let b = Button::new(("tc-iscale", i))
                                                    .label(s.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.scale = s;
                                                        cx.notify();
                                                    }));
                                                if self.scale == s {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            },
                                        )),
                                ),
                        )
                    })
                    // Add Inputs + Output Folder + Overwrite Row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .pt_1()
                            .when(self.mode != TranscodeMode::ImageSequenceToVideo, |row| {
                                row.child(
                                    Button::new("tc-add-files")
                                        .label(if self.mode == TranscodeMode::VideoToVideo {
                                            "Add Video(s)"
                                        } else {
                                            "Add Image(s)"
                                        })
                                        .icon(IconName::Plus)
                                        .primary()
                                        .small()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pick_input_files(cx);
                                        })),
                                )
                            })
                            .child({
                                let b = Button::new("tc-add-folder")
                                    .label(match self.mode {
                                        TranscodeMode::VideoToVideo => "Add Folder",
                                        TranscodeMode::ImageSequenceToVideo => {
                                            "Scan Sequence Folder"
                                        }
                                        TranscodeMode::ImageToImage => "Add Image Folder",
                                    })
                                    .icon(IconName::FolderOpen)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_input_folder(cx);
                                    }));
                                if self.mode == TranscodeMode::ImageSequenceToVideo {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child(
                                Button::new("tc-out-dir")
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
                                    .flex_1()
                                    .min_w(px(140.))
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
                                            .unwrap_or_else(|| "Output: Same as source".into()),
                                    ),
                            )
                            .when(self.output_dir.is_some(), |row| {
                                row.child(
                                    Button::new("tc-clear-out")
                                        .icon(IconName::X)
                                        .tooltip("Write outputs next to source files")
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
                                Checkbox::new("tc-overwrite")
                                    .label("Overwrite")
                                    .checked(self.overwrite)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.overwrite = *checked;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Bottom 2-column split: Queue & Live Log
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Batch Queue
                    .child(
                        section_card(cx)
                            .w(px(470.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title(
                                        &format!("Batch Queue ({} jobs)", self.jobs.len()),
                                        cx,
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .child(
                                                Button::new("tc-clear-done")
                                                    .label("Clear Done")
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.jobs.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.jobs.retain(|j| {
                                                            j.status == TranscodeJobStatus::Pending
                                                                || j.status
                                                                    == TranscodeJobStatus::Running
                                                        });
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("tc-clear-all")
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
                                    .id("tc-jobs-scroll")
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
                                            .child("Queue is empty. Add files/folders above or drag-and-drop videos, image sequences, or images anywhere onto this panel.")
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .children(self.jobs.iter().map(|job| {
                                                let job_id = job.id;
                                                let badge_kind = match &job.status {
                                                    TranscodeJobStatus::Pending => {
                                                        BadgeKind::Neutral
                                                    }
                                                    TranscodeJobStatus::Running => BadgeKind::Info,
                                                    TranscodeJobStatus::Completed => {
                                                        BadgeKind::Success
                                                    }
                                                    TranscodeJobStatus::Failed(_) => {
                                                        BadgeKind::Danger
                                                    }
                                                    TranscodeJobStatus::Cancelled => {
                                                        BadgeKind::Warning
                                                    }
                                                };
                                                let can_retry = matches!(
                                                    job.status,
                                                    TranscodeJobStatus::Failed(_)
                                                        | TranscodeJobStatus::Cancelled
                                                );
                                                let elapsed = job
                                                    .elapsed_secs
                                                    .map(|s| format!(" · {s:.1}s"))
                                                    .unwrap_or_default();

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
                                                                        "{}  ->  {}",
                                                                        job.display_source(),
                                                                        job.display_output()
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .truncate()
                                                                    .child(format!(
                                                                        "{}{}",
                                                                        job.preset_summary(),
                                                                        elapsed
                                                                    )),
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
                                                            .when(can_retry && !self.is_running, |el| {
                                                                el.child(
                                                                    Button::new(("tc-retry", job_id as usize))
                                                                        .icon(IconName::RefreshCcw)
                                                                        .tooltip("Reset job to Pending")
                                                                        .ghost()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            if let Some(j) = this.jobs.iter_mut().find(|j| j.id == job_id) {
                                                                                j.status = TranscodeJobStatus::Pending;
                                                                                j.elapsed_secs = None;
                                                                            }
                                                                            cx.notify();
                                                                        })),
                                                                )
                                                            })
                                                            .when(job.status != TranscodeJobStatus::Running, |el| {
                                                                el.child(
                                                                    Button::new(("tc-del", job_id as usize))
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
                            .child(if self.is_running {
                                Button::new("tc-stop")
                                    .label("Stop Batch")
                                    .icon(IconName::Square)
                                    .danger()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_batch(cx);
                                    }))
                            } else {
                                Button::new("tc-start")
                                    .label(format!("Start Batch ({pending_count} pending)"))
                                    .icon(IconName::Play)
                                    .primary()
                                    .disabled(pending_count == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_batch(cx);
                                    }))
                            }),
                    )
                    // Right: Console Output
                    .child(
                        section_card(cx)
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Transcoder Output Log", cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(if self.is_running {
                                                status_badge("Encoding", BadgeKind::Info, cx)
                                            } else {
                                                status_badge("Idle", BadgeKind::Neutral, cx)
                                            })
                                            .child(
                                                Button::new("tc-clear-log")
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
                                "tc-log-scroll",
                                &self.logs,
                                "Transcode progress, image conversion details, and FFmpeg output will stream here.",
                                cx,
                            )),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
