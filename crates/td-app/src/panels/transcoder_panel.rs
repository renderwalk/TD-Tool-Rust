use std::path::{Path, PathBuf};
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
use td_core::presets::TranscoderPreset;
use td_core::renamer::natural_cmp;
use td_core::transcoder::{
    AudioOption, BurnInPosition, DeliverySpec, DeliveryValidationReport, FrameRatePreset,
    ImageOutputFormat, ReviewDeliveryOptions, ScalePreset, TranscodeEvent, TranscodeInput,
    TranscodeJob, TranscodeJobStatus, TranscodeMode, VideoPreset, WatermarkPosition,
    compute_output_path, default_delivery_specs, detect_ffmpeg_executable, detect_image_sequences,
    format_ffmpeg_preview, is_image_file, is_video_file, run_transcode_batch,
    validate_delivery_spec,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

pub struct TranscoderPanel {
    config: Arc<Mutex<AppConfig>>,
    presets: Vec<TranscoderPreset>,
    selected_preset: Option<String>,
    preset_name_input: Entity<InputState>,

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

    // Review & Delivery Tools (Burn-ins, Slate, Watermark, Delivery Spec Validator)
    show_review_tools: bool,
    burnin_enabled: bool,
    burnin_filename: bool,
    burnin_timecode: bool,
    burnin_frame_number: bool,
    burnin_version_input: Entity<InputState>,
    burnin_position: BurnInPosition,
    slate_enabled: bool,
    slate_duration_input: Entity<InputState>,
    slate_show_input: Entity<InputState>,
    slate_shot_input: Entity<InputState>,
    slate_artist_input: Entity<InputState>,
    slate_notes_input: Entity<InputState>,
    watermark_enabled: bool,
    watermark_text_input: Entity<InputState>,
    watermark_image: Option<PathBuf>,
    watermark_opacity_pct: u8,
    watermark_position: WatermarkPosition,

    // Delivery Spec Validator
    show_validator: bool,
    delivery_specs: Vec<DeliverySpec>,
    selected_spec_idx: usize,
    validation_report: Option<DeliveryValidationReport>,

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
        let (saved_ffmpeg, saved_out, presets) = {
            let guard = config.lock().unwrap();
            (
                guard.ffmpeg_path.clone().or(detected),
                guard.last_transcode_output_dir.clone(),
                guard.presets.transcoder.clone(),
            )
        };
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Transcode preset name..."));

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
        let burnin_version_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("v001")
                .default_value("v001")
        });
        let slate_duration_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("2")
                .default_value("2")
        });
        let slate_show_input = cx.new(|cx| InputState::new(window, cx).placeholder("Show / Project"));
        let slate_shot_input = cx.new(|cx| InputState::new(window, cx).placeholder("Shot (auto)"));
        let slate_artist_input = cx.new(|cx| InputState::new(window, cx).placeholder("Artist"));
        let slate_notes_input = cx.new(|cx| InputState::new(window, cx).placeholder("Review notes..."));
        let watermark_text_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("CLIENT REVIEW - DO NOT DISTRIBUTE")
                .default_value("CLIENT REVIEW - DO NOT DISTRIBUTE")
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe(&ffmpeg_input, |this, _, _: &InputEvent, cx| {
            this.persist_settings(cx);
            cx.notify();
        }));
        subs.push(cx.subscribe_in(
            &preset_name_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_preset(window, cx);
                }
            },
        ));
        for inp in [
            &crf_input,
            &extra_args_input,
            &jpeg_quality_input,
            &burnin_version_input,
            &slate_duration_input,
            &slate_show_input,
            &slate_shot_input,
            &slate_artist_input,
            &slate_notes_input,
            &watermark_text_input,
        ] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| {
                cx.notify();
            }));
        }

        Self {
            config,
            presets,
            selected_preset: None,
            preset_name_input,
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
            show_review_tools: false,
            burnin_enabled: false,
            burnin_filename: true,
            burnin_timecode: true,
            burnin_frame_number: true,
            burnin_version_input,
            burnin_position: BurnInPosition::BottomBar,
            slate_enabled: false,
            slate_duration_input,
            slate_show_input,
            slate_shot_input,
            slate_artist_input,
            slate_notes_input,
            watermark_enabled: false,
            watermark_text_input,
            watermark_image: None,
            watermark_opacity_pct: 30,
            watermark_position: WatermarkPosition::Center,
            show_validator: false,
            delivery_specs: default_delivery_specs(),
            selected_spec_idx: 0,
            validation_report: None,
            next_job_id: 1,
            jobs: Vec::new(),
            is_running: false,
            cancel_flag: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn current_review_options(&self, cx: &App) -> ReviewDeliveryOptions {
        ReviewDeliveryOptions {
            burnin_enabled: self.burnin_enabled,
            burnin_filename: self.burnin_filename,
            burnin_timecode: self.burnin_timecode,
            burnin_frame_number: self.burnin_frame_number,
            burnin_version: self.burnin_version_input.read(cx).value().to_string(),
            burnin_position: self.burnin_position,
            slate_enabled: self.slate_enabled,
            slate_duration_secs: self
                .slate_duration_input
                .read(cx)
                .value()
                .trim()
                .parse::<u32>()
                .unwrap_or(2)
                .clamp(1, 15),
            slate_show: self.slate_show_input.read(cx).value().to_string(),
            slate_shot: self.slate_shot_input.read(cx).value().to_string(),
            slate_artist: self.slate_artist_input.read(cx).value().to_string(),
            slate_notes: self.slate_notes_input.read(cx).value().to_string(),
            watermark_enabled: self.watermark_enabled,
            watermark_text: self.watermark_text_input.read(cx).value().to_string(),
            watermark_image: self.watermark_image.clone(),
            watermark_opacity_pct: self.watermark_opacity_pct,
            watermark_position: self.watermark_position,
        }
    }

    fn pick_watermark_logo(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose PNG Watermark Logo Image".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.watermark_image = Some(path);
                    this.watermark_enabled = true;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn pick_and_validate_file(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = self.delivery_specs.get(self.selected_spec_idx).cloned() else {
            return;
        };
        let ff_str = self.ffmpeg_input.read(cx).value().trim().to_string();
        let ff_hint = if ff_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(ff_str))
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose Delivery Movie File to Validate".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let report = validate_delivery_spec(&path, &spec, ff_hint.as_deref());
                let _ = this.update(cx, |this, cx| {
                    let ok = report.passed();
                    let spec_n = report.spec_name.clone();
                    this.validation_report = Some(report);
                    this.feedback = Some((
                        if ok {
                            format!("Delivery Spec PASSED: {spec_n}")
                        } else {
                            format!("Delivery Spec FAILED: {spec_n} — see check details.")
                        },
                        !ok,
                    ));
                    cx.notify();
                });
            }
        })
        .detach();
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
            cfg.presets.transcoder = self.presets.clone();
            let _ = save_config(&cfg);
        }
    }

    fn apply_preset(
        &mut self,
        p: &TranscoderPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = p.mode;
        self.video_preset = p.video_preset;
        self.audio = p.audio;
        self.scale = p.scale;
        self.fps = p.fps;
        self.exr_srgb_gamma = p.exr_srgb_gamma;
        self.image_format = p.image_format;
        self.overwrite = p.overwrite;
        self.burnin_enabled = p.review.burnin_enabled;
        self.burnin_filename = p.review.burnin_filename;
        self.burnin_timecode = p.review.burnin_timecode;
        self.burnin_frame_number = p.review.burnin_frame_number;
        self.burnin_position = p.review.burnin_position;
        self.slate_enabled = p.review.slate_enabled;
        self.watermark_enabled = p.review.watermark_enabled;
        self.watermark_image = p.review.watermark_image.clone();
        self.watermark_opacity_pct = p.review.watermark_opacity_pct;
        self.watermark_position = p.review.watermark_position;
        if p.review.has_any_overlay() {
            self.show_review_tools = true;
        }
        let crf = p.crf.clone();
        let extra = p.extra_ffmpeg_args.clone();
        let jq = p.jpeg_quality.clone();
        let ver = p.review.burnin_version.clone();
        let sdur = p.review.slate_duration_secs.to_string();
        let wm_txt = p.review.watermark_text.clone();
        self.crf_input
            .update(cx, |st, cx| st.set_value(crf, window, cx));
        self.extra_args_input
            .update(cx, |st, cx| st.set_value(extra, window, cx));
        self.jpeg_quality_input
            .update(cx, |st, cx| st.set_value(jq, window, cx));
        self.burnin_version_input
            .update(cx, |st, cx| st.set_value(ver, window, cx));
        self.slate_duration_input
            .update(cx, |st, cx| st.set_value(sdur, window, cx));
        self.watermark_text_input
            .update(cx, |st, cx| st.set_value(wm_txt, window, cx));
        self.selected_preset = Some(p.name.clone());
        self.feedback = Some((format!("Applied transcoder preset '{}'.", p.name), false));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a preset name first.".into(), true));
            cx.notify();
            return;
        }
        let preset = TranscoderPreset {
            name: name.clone(),
            mode: self.mode,
            video_preset: self.video_preset,
            crf: self.crf_input.read(cx).value().to_string(),
            audio: self.audio,
            scale: self.scale,
            fps: self.fps,
            exr_srgb_gamma: self.exr_srgb_gamma,
            extra_ffmpeg_args: self.extra_args_input.read(cx).value().to_string(),
            image_format: self.image_format,
            jpeg_quality: self.jpeg_quality_input.read(cx).value().to_string(),
            overwrite: self.overwrite,
            review: self.current_review_options(cx),
        };
        if let Some(ex) = self
            .presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name))
        {
            *ex = preset;
        } else {
            self.presets.push(preset);
        }
        self.selected_preset = Some(name.clone());
        self.preset_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_settings(cx);
        self.feedback = Some((format!("Saved transcoder preset '{name}'."), false));
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset.take() else {
            return;
        };
        self.presets.retain(|p| p.name != name);
        self.persist_settings(cx);
        self.feedback = Some((format!("Deleted transcoder preset '{name}'."), false));
        cx.notify();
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
            review: self.current_review_options(cx),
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
            review: self.current_review_options(cx),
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
            .child(panel_header("Batch Transcoder & Review Delivery", cx))
            // Configuration & Input Card
            .child(
                section_card(cx)
                    // Saved Presets Bar
                    .child({
                        let presets_menu = self.presets.clone();
                        let selected_preset = self.selected_preset.clone();
                        let preset_btn_label = selected_preset
                            .as_deref()
                            .unwrap_or("Select Preset...")
                            .to_string();
                        let tc_entity_presets = cx.entity().downgrade();
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("Presets:", cx))
                            .child(
                                Button::new("tc-saved-presets-menu")
                                    .label(format!("{preset_btn_label} ▾"))
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Saved Transcoder Presets");
                                            if presets_menu.is_empty() {
                                                menu = menu.item(
                                                    PopupMenuItem::new("No saved presets")
                                                        .disabled(true),
                                                );
                                            } else {
                                                for p in &presets_menu {
                                                    let p_clone = p.clone();
                                                    let active = selected_preset.as_deref()
                                                        == Some(p.name.as_str());
                                                    let weak = tc_entity_presets.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(p.name.clone())
                                                            .checked(active)
                                                            .on_click(move |_, window, cx| {
                                                                let _ = weak.update(
                                                                    cx,
                                                                    |this, cx| {
                                                                        this.apply_preset(
                                                                            &p_clone, window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                    );
                                                }
                                            }
                                            menu
                                        },
                                    ),
                            )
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
                                        Button::new("tc-save-preset")
                                            .label("Save")
                                            .icon(IconName::Save)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_preset(window, cx);
                                            })),
                                    )
                                    .when(self.selected_preset.is_some(), |el| {
                                        el.child(
                                            Button::new("tc-del-preset")
                                                .icon(IconName::Trash)
                                                .tooltip("Delete selected preset")
                                                .ghost()
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.delete_selected_preset(cx);
                                                })),
                                        )
                                    }),
                            )
                    })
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
                                )
                                .child({
                                    let rev_tag = self.current_review_options(cx).summary_tag();
                                    let label = match rev_tag {
                                        Some(t) => format!("Review & Delivery ({t})"),
                                        None => "Review & Delivery".into(),
                                    };
                                    let b = Button::new("tc-toggle-review")
                                        .label(label)
                                        .icon(IconName::Clapperboard)
                                        .small()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_review_tools = !this.show_review_tools;
                                            cx.notify();
                                        }));
                                    if self.show_review_tools {
                                        b.primary()
                                    } else {
                                        b.outline()
                                    }
                                })
                                .child({
                                    let b = Button::new("tc-toggle-validator")
                                        .label("Delivery Spec Check")
                                        .icon(IconName::ShieldCheck)
                                        .small()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_validator = !this.show_validator;
                                            cx.notify();
                                        }));
                                    if self.show_validator {
                                        b.primary()
                                    } else {
                                        b.outline()
                                    }
                                }),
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
                        let current_vpreset = self.video_preset;
                        let current_scale = self.scale;
                        let current_audio = self.audio;
                        let tc_entity_preset = cx.entity().downgrade();
                        let tc_entity_scale = cx.entity().downgrade();
                        let tc_entity_audio = cx.entity().downgrade();
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(field_label("Preset:", cx))
                                        .child(
                                            Button::new("tc-vpreset-menu")
                                                .label(format!("{} ▾", current_vpreset.label()))
                                                .outline()
                                                .small()
                                                .dropdown_menu_with_anchor(
                                                    Anchor::TopLeft,
                                                    move |mut menu, _, _| {
                                                        menu = menu.label("Video Codec Preset");
                                                        for p in VideoPreset::ALL {
                                                            let weak = tc_entity_preset.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(p.label())
                                                                    .checked(current_vpreset == p)
                                                                    .on_click(move |_, window, cx| {
                                                                        let _ = weak.update(cx, |this, cx| {
                                                                            this.video_preset = p;
                                                                            if p.uses_crf() {
                                                                                let def = p.default_crf().to_string();
                                                                                this.crf_input.update(cx, |st, cx| {
                                                                                    st.set_value(def, window, cx)
                                                                                });
                                                                            }
                                                                            cx.notify();
                                                                        });
                                                                    }),
                                                            );
                                                        }
                                                        menu
                                                    },
                                                ),
                                        ),
                                )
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
                                        .gap_2()
                                        .child(field_label("Scale:", cx))
                                        .child(
                                            Button::new("tc-scale-menu")
                                                .label(format!("{} ▾", current_scale.label()))
                                                .outline()
                                                .small()
                                                .dropdown_menu_with_anchor(
                                                    Anchor::TopLeft,
                                                    move |mut menu, _, _| {
                                                        menu = menu.label("Output Resolution");
                                                        for s in ScalePreset::ALL {
                                                            let weak = tc_entity_scale.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(s.label())
                                                                    .checked(current_scale == s)
                                                                    .on_click(move |_, _, cx| {
                                                                        let _ = weak.update(cx, |this, cx| {
                                                                            this.scale = s;
                                                                            cx.notify();
                                                                        });
                                                                    }),
                                                            );
                                                        }
                                                        menu
                                                    },
                                                ),
                                        ),
                                )
                                .when(self.mode == TranscodeMode::VideoToVideo, |row| {
                                    row.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(field_label("Audio:", cx))
                                            .child(
                                                Button::new("tc-audio-menu")
                                                    .label(format!("{} ▾", current_audio.label()))
                                                    .outline()
                                                    .small()
                                                    .dropdown_menu_with_anchor(
                                                        Anchor::TopLeft,
                                                        move |mut menu, _, _| {
                                                            menu = menu.label("Audio Track");
                                                            for a in AudioOption::ALL {
                                                                let weak = tc_entity_audio.clone();
                                                                menu = menu.item(
                                                                    PopupMenuItem::new(a.label())
                                                                        .checked(current_audio == a)
                                                                        .on_click(move |_, _, cx| {
                                                                            let _ = weak.update(cx, |this, cx| {
                                                                                this.audio = a;
                                                                                cx.notify();
                                                                            });
                                                                        }),
                                                                );
                                                            }
                                                            menu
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
                        // Collapsible Review & Delivery Tools (Burn-ins, Head Slate, Watermark)
                        .when(self.show_review_tools, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .p_3()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    // Burn-in row
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Checkbox::new("tc-burnin")
                                                    .label("Burn-Ins")
                                                    .checked(self.burnin_enabled)
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.burnin_enabled = *checked;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .when(self.burnin_enabled, |r| {
                                                r.child(
                                                    Checkbox::new("tc-bi-fn")
                                                        .label("Filename")
                                                        .checked(self.burnin_filename)
                                                        .on_click(cx.listener(
                                                            |this, checked: &bool, _, cx| {
                                                                this.burnin_filename = *checked;
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Checkbox::new("tc-bi-tc")
                                                        .label("Timecode")
                                                        .checked(self.burnin_timecode)
                                                        .on_click(cx.listener(
                                                            |this, checked: &bool, _, cx| {
                                                                this.burnin_timecode = *checked;
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Checkbox::new("tc-bi-fr")
                                                        .label("Frame #")
                                                        .checked(self.burnin_frame_number)
                                                        .on_click(cx.listener(
                                                            |this, checked: &bool, _, cx| {
                                                                this.burnin_frame_number = *checked;
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .child(field_label("Ver:", cx))
                                                .child(
                                                    div().w(px(64.)).child(
                                                        Input::new(&self.burnin_version_input)
                                                            .small(),
                                                    ),
                                                )
                                                .children(
                                                    BurnInPosition::ALL
                                                        .into_iter()
                                                        .enumerate()
                                                        .map(|(i, pos)| {
                                                            let b = Button::new(("tc-bipos", i))
                                                                .label(pos.label())
                                                                .xsmall()
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.burnin_position = pos;
                                                                        cx.notify();
                                                                    },
                                                                ));
                                                            if self.burnin_position == pos {
                                                                b.primary()
                                                            } else {
                                                                b.outline()
                                                            }
                                                        }),
                                                )
                                            }),
                                    )
                                    // Slate row
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Checkbox::new("tc-slate")
                                                    .label("Head Slate")
                                                    .checked(self.slate_enabled)
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.slate_enabled = *checked;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .when(self.slate_enabled, |r| {
                                                r.child(field_label("Secs:", cx))
                                                    .child(
                                                        div().w(px(44.)).child(
                                                            Input::new(&self.slate_duration_input)
                                                                .small(),
                                                        ),
                                                    )
                                                    .child(
                                                        div().w(px(120.)).child(
                                                            Input::new(&self.slate_show_input)
                                                                .small(),
                                                        ),
                                                    )
                                                    .child(
                                                        div().w(px(105.)).child(
                                                            Input::new(&self.slate_shot_input)
                                                                .small(),
                                                        ),
                                                    )
                                                    .child(
                                                        div().w(px(95.)).child(
                                                            Input::new(&self.slate_artist_input)
                                                                .small(),
                                                        ),
                                                    )
                                                    .child(
                                                        div().flex_1().min_w(px(120.)).child(
                                                            Input::new(&self.slate_notes_input)
                                                                .small(),
                                                        ),
                                                    )
                                            }),
                                    )
                                    // Watermark row
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Checkbox::new("tc-wm")
                                                    .label("Watermark")
                                                    .checked(self.watermark_enabled)
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.watermark_enabled = *checked;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .when(self.watermark_enabled, |r| {
                                                r.child(
                                                    div().w(px(220.)).child(
                                                        Input::new(&self.watermark_text_input)
                                                            .small(),
                                                    ),
                                                )
                                                .child(
                                                    Button::new("tc-wm-logo")
                                                        .label(if self.watermark_image.is_some() {
                                                            "PNG Logo Set"
                                                        } else {
                                                            "PNG Logo..."
                                                        })
                                                        .outline()
                                                        .xsmall()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.pick_watermark_logo(cx);
                                                        })),
                                                )
                                                .when(self.watermark_image.is_some(), |el| {
                                                    el.child(
                                                        Button::new("tc-wm-clear-logo")
                                                            .icon(IconName::X)
                                                            .tooltip("Use text watermark instead")
                                                            .ghost()
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.watermark_image = None;
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    )
                                                })
                                                .children([15u8, 30, 50, 80].into_iter().enumerate().map(
                                                    |(i, op)| {
                                                        let b = Button::new(("tc-wmop", i))
                                                            .label(format!("{op}%"))
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.watermark_opacity_pct = op;
                                                                    cx.notify();
                                                                },
                                                            ));
                                                        if self.watermark_opacity_pct == op {
                                                            b.primary()
                                                        } else {
                                                            b.outline()
                                                        }
                                                    },
                                                ))
                                                .children(
                                                    WatermarkPosition::ALL
                                                        .into_iter()
                                                        .enumerate()
                                                        .map(|(i, pos)| {
                                                            let b = Button::new(("tc-wmpos", i))
                                                                .label(pos.label())
                                                                .xsmall()
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.watermark_position =
                                                                            pos;
                                                                        cx.notify();
                                                                    },
                                                                ));
                                                            if self.watermark_position == pos {
                                                                b.primary()
                                                            } else {
                                                                b.outline()
                                                            }
                                                        }),
                                                )
                                            }),
                                    ),
                            )
                        })
                        // Collapsible Delivery Spec Validator
                        .when(self.show_validator, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .p_3()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(field_label("Delivery Spec:", cx))
                                            .children(self.delivery_specs.iter().enumerate().map(
                                                |(i, sp)| {
                                                    let b = Button::new(("tc-spec", i))
                                                        .label(sp.name.clone())
                                                        .xsmall()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.selected_spec_idx = i;
                                                                cx.notify();
                                                            },
                                                        ));
                                                    if self.selected_spec_idx == i {
                                                        b.primary()
                                                    } else {
                                                        b.outline()
                                                    }
                                                },
                                            ))
                                            .child(
                                                Button::new("tc-run-validate")
                                                    .label("Validate Movie File...")
                                                    .icon(IconName::ShieldCheck)
                                                    .primary()
                                                    .xsmall()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.pick_and_validate_file(cx);
                                                    })),
                                            ),
                                    )
                                    .when_some(self.validation_report.as_ref(), |box_el, rep| {
                                        box_el.child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_2()
                                                .child(status_badge(
                                                    if rep.passed() {
                                                        "SPEC PASSED"
                                                    } else {
                                                        "SPEC FAILED"
                                                    },
                                                    if rep.passed() {
                                                        BadgeKind::Success
                                                    } else {
                                                        BadgeKind::Danger
                                                    },
                                                    cx,
                                                ))
                                                .children(rep.checks.iter().map(|c| {
                                                    status_badge(
                                                        format!(
                                                            "{}: {} (exp {})",
                                                            c.rule, c.actual, c.expected
                                                        ),
                                                        if c.passed {
                                                            BadgeKind::Success
                                                        } else {
                                                            BadgeKind::Danger
                                                        },
                                                        cx,
                                                    )
                                                })),
                                        )
                                    }),
                            )
                        })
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
