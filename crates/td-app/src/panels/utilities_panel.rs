use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};

use td_core::color_engine::CubeLut;
use td_core::config::AppConfig;
use td_core::render_queue::format_duration_human;
use td_core::sync::human_bytes;
use td_core::utilities::{
    DuplicateScanReport, FfmpegRecipe, MetadataFields, StorageFormat, apply_batch_metadata,
    calculate_aspect_and_scale, calculate_storage_and_render_time, convert_timecode_and_fps,
    export_hald_clut_png, export_resampled_cube_3d, find_duplicate_assets,
    format_estimate_summary, generate_ffmpeg_command, lut_summary_text, parse_smpte_to_frames,
    render_lut_preview_bgra,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum UtilitySubTab {
    Calculators,
    Duplicates,
    LutConverter,
    MetadataEditor,
    FfmpegGenerator,
}

impl UtilitySubTab {
    const ALL: [UtilitySubTab; 5] = [
        Self::Calculators,
        Self::Duplicates,
        Self::LutConverter,
        Self::MetadataEditor,
        Self::FfmpegGenerator,
    ];

    fn label(&self) -> &'static str {
        match self {
            Self::Calculators => "Studio Calculators",
            Self::Duplicates => "Duplicate Finder",
            Self::LutConverter => "LUT Preview & Convert",
            Self::MetadataEditor => "Batch Metadata",
            Self::FfmpegGenerator => "FFmpeg Generator",
        }
    }
}

pub struct UtilitiesPanel {
    config: Arc<Mutex<AppConfig>>,
    sub_tab: UtilitySubTab,

    // 1. Storage & Render-Time Calculator
    calc_w: Entity<InputState>,
    calc_h: Entity<InputState>,
    calc_frames: Entity<InputState>,
    calc_fps: Entity<InputState>,
    calc_sec_per_frame: Entity<InputState>,
    calc_nodes: Entity<InputState>,
    storage_format: StorageFormat,

    // 2. Timecode & FPS Calculator
    tc_input: Entity<InputState>,
    tc_src_fps: Entity<InputState>,
    tc_dst_fps: Entity<InputState>,

    // 3. Aspect Ratio & Resolution Calculator
    asp_w: Entity<InputState>,
    asp_h: Entity<InputState>,
    asp_target_w: Entity<InputState>,

    // 4. Duplicate Asset Finder
    dup_dir: Option<PathBuf>,
    dup_min_kb: Entity<InputState>,
    pub is_scanning_dups: bool,
    dup_cancel: Option<Arc<AtomicBool>>,
    dup_report: Option<DuplicateScanReport>,

    // 5. LUT Preview & Converter
    loaded_lut: Option<Arc<CubeLut>>,
    lut_preview_img: Option<Arc<RenderImage>>,
    pending_drops: Vec<Arc<RenderImage>>,

    // 6. Batch Metadata Editor
    meta_files: Vec<PathBuf>,
    meta_title: Entity<InputState>,
    meta_artist: Entity<InputState>,
    meta_comment: Entity<InputState>,
    meta_copyright: Entity<InputState>,
    meta_date: Entity<InputState>,

    // 7. FFmpeg Command Generator
    ff_recipe: FfmpegRecipe,
    ff_input: Entity<InputState>,
    ff_output: Entity<InputState>,
    ff_fps: Entity<InputState>,
    ff_crf: Entity<InputState>,
    ff_trim_start: Entity<InputState>,
    ff_trim_dur: Entity<InputState>,

    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

fn build_preview_render_image(lut: Option<&CubeLut>) -> Option<Arc<RenderImage>> {
    let (w, h, bgra) = render_lut_preview_bgra(lut);
    let rgba = RgbaImage::from_raw(w, h, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}

impl UtilitiesPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let calc_w = cx.new(|cx| InputState::new(window, cx).default_value("1920"));
        let calc_h = cx.new(|cx| InputState::new(window, cx).default_value("1080"));
        let calc_frames = cx.new(|cx| InputState::new(window, cx).default_value("240"));
        let calc_fps = cx.new(|cx| InputState::new(window, cx).default_value("24"));
        let calc_sec_per_frame = cx.new(|cx| InputState::new(window, cx).default_value("12"));
        let calc_nodes = cx.new(|cx| InputState::new(window, cx).default_value("1"));

        let tc_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Frames (e.g. 240) or TC (00:00:10:00)")
                .default_value("240")
        });
        let tc_src_fps = cx.new(|cx| InputState::new(window, cx).default_value("24"));
        let tc_dst_fps = cx.new(|cx| InputState::new(window, cx).default_value("29.97"));

        let asp_w = cx.new(|cx| InputState::new(window, cx).default_value("3840"));
        let asp_h = cx.new(|cx| InputState::new(window, cx).default_value("2160"));
        let asp_target_w = cx.new(|cx| InputState::new(window, cx).default_value("1920"));

        let dup_min_kb = cx.new(|cx| InputState::new(window, cx).default_value("10"));

        let meta_title = cx.new(|cx| InputState::new(window, cx).placeholder("Title..."));
        let meta_artist = cx.new(|cx| InputState::new(window, cx).placeholder("Artist / Studio..."));
        let meta_comment = cx.new(|cx| InputState::new(window, cx).placeholder("Comment / Version..."));
        let meta_copyright = cx.new(|cx| InputState::new(window, cx).placeholder("Copyright..."));
        let meta_date = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("YYYY-MM-DD")
                .default_value(chrono::Local::now().format("%Y-%m-%d").to_string())
        });

        let ff_input = cx.new(|cx| InputState::new(window, cx).default_value("master_prores.mov"));
        let ff_output = cx.new(|cx| InputState::new(window, cx).default_value("client_review.mp4"));
        let ff_fps = cx.new(|cx| InputState::new(window, cx).default_value("24"));
        let ff_crf = cx.new(|cx| InputState::new(window, cx).default_value("18"));
        let ff_trim_start = cx.new(|cx| InputState::new(window, cx).default_value("00:00:00"));
        let ff_trim_dur = cx.new(|cx| InputState::new(window, cx).default_value("00:00:10"));

        let mut subs = Vec::new();
        for inp in [
            &calc_w,
            &calc_h,
            &calc_frames,
            &calc_fps,
            &calc_sec_per_frame,
            &calc_nodes,
            &tc_input,
            &tc_src_fps,
            &tc_dst_fps,
            &asp_w,
            &asp_h,
            &asp_target_w,
            &dup_min_kb,
            &meta_title,
            &meta_artist,
            &meta_comment,
            &meta_copyright,
            &meta_date,
            &ff_input,
            &ff_output,
            &ff_fps,
            &ff_crf,
            &ff_trim_start,
            &ff_trim_dur,
        ] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| cx.notify()));
        }

        Self {
            config,
            sub_tab: UtilitySubTab::Calculators,
            calc_w,
            calc_h,
            calc_frames,
            calc_fps,
            calc_sec_per_frame,
            calc_nodes,
            storage_format: StorageFormat::Exr16fZip,
            tc_input,
            tc_src_fps,
            tc_dst_fps,
            asp_w,
            asp_h,
            asp_target_w,
            dup_dir: None,
            dup_min_kb,
            is_scanning_dups: false,
            dup_cancel: None,
            dup_report: None,
            loaded_lut: None,
            lut_preview_img: build_preview_render_image(None),
            pending_drops: Vec::new(),
            meta_files: Vec::new(),
            meta_title,
            meta_artist,
            meta_comment,
            meta_copyright,
            meta_date,
            ff_recipe: FfmpegRecipe::ClientH264,
            ff_input,
            ff_output,
            ff_fps,
            ff_crf,
            ff_trim_start,
            ff_trim_dur,
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn pick_dup_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Folder to Scan for Duplicate Assets".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.dup_dir = Some(dir);
                    this.dup_report = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn scan_duplicates(&mut self, cx: &mut Context<Self>) {
        if self.is_scanning_dups {
            return;
        }
        let Some(dir) = self.dup_dir.clone() else {
            self.feedback = Some(("Choose a folder to scan first.".into(), true));
            cx.notify();
            return;
        };
        let min_bytes = self
            .dup_min_kb
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(10)
            .saturating_mul(1024);

        self.is_scanning_dups = true;
        self.dup_report = None;
        self.feedback = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.dup_cancel = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            let res = find_duplicate_assets(&dir, min_bytes, cancel);
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        let _ = this.update(cx, |this, cx| {
                            this.is_scanning_dups = false;
                            this.dup_cancel = None;
                            match res {
                                Ok(rep) => {
                                    this.feedback = Some((
                                        format!(
                                            "Scanned {} files -> {} duplicate group(s), {} reclaimable.",
                                            rep.files_scanned,
                                            rep.groups.len(),
                                            human_bytes(rep.total_wasted_bytes)
                                        ),
                                        false,
                                    ));
                                    this.dup_report = Some(rep);
                                }
                                Err(e) => {
                                    this.feedback = Some((e.to_string(), true));
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(45))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();

        cx.notify();
    }

    fn remove_duplicates_in_group(&mut self, group_idx: usize, cx: &mut Context<Self>) {
        let Some(rep) = &mut self.dup_report else {
            return;
        };
        let Some(group) = rep.groups.get_mut(group_idx) else {
            return;
        };
        let mut removed = 0usize;
        // Keep files[0], delete redundant duplicates files[1..]
        for dup in group.files.iter().skip(1) {
            if std::fs::remove_file(dup).is_ok() {
                removed += 1;
            }
        }
        group.files.truncate(1);
        rep.groups.retain(|g| g.files.len() > 1);
        rep.total_wasted_bytes = rep.groups.iter().map(|g| g.wasted_bytes()).sum();
        self.feedback = Some((
            format!("Removed {removed} duplicate file(s) while keeping original copy."),
            false,
        ));
        cx.notify();
    }

    fn pick_lut_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load .cube 1D or 3D LUT".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| match CubeLut::from_file(&path) {
                    Ok(lut) => {
                        let summary = lut_summary_text(&lut);
                        if let Some(old) = this.lut_preview_img.take() {
                            this.pending_drops.push(old);
                        }
                        this.lut_preview_img = build_preview_render_image(Some(&lut));
                        this.loaded_lut = Some(Arc::new(lut));
                        this.feedback = Some((format!("Loaded LUT: {summary}"), false));
                        cx.notify();
                    }
                    Err(e) => {
                        this.feedback = Some((e.to_string(), true));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn export_lut(&mut self, grid_size: Option<usize>, cx: &mut Context<Self>) {
        let Some(lut) = self.loaded_lut.clone() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Export Folder for Converted LUT".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let safe_stem: String = lut
                    .title
                    .chars()
                    .map(|c| if c.is_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                    .collect();
                let (out_path, res) = if let Some(n) = grid_size {
                    let p = dir.join(format!("{safe_stem}_{n}x.cube"));
                    let r = export_resampled_cube_3d(&lut, n, &p);
                    (p, r)
                } else {
                    let p = dir.join(format!("{safe_stem}_HaldCLUT.png"));
                    let r = export_hald_clut_png(&lut, &p);
                    (p, r)
                };
                let _ = this.update(cx, |this, cx| {
                    match res {
                        Ok(()) => {
                            this.feedback =
                                Some((format!("Exported LUT to {}", out_path.display()), false));
                        }
                        Err(e) => {
                            this.feedback = Some((e.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn pick_meta_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Choose Video/Media Files for Batch Metadata".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    for p in paths {
                        if !this.meta_files.contains(&p) {
                            this.meta_files.push(p);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn run_batch_metadata(&mut self, cx: &mut Context<Self>) {
        if self.meta_files.is_empty() {
            self.feedback = Some(("Add media files first.".into(), true));
            cx.notify();
            return;
        }
        let files = self.meta_files.clone();
        let fields = MetadataFields {
            title: self.meta_title.read(cx).value().to_string(),
            artist: self.meta_artist.read(cx).value().to_string(),
            comment: self.meta_comment.read(cx).value().to_string(),
            copyright: self.meta_copyright.read(cx).value().to_string(),
            date: self.meta_date.read(cx).value().to_string(),
        };
        let ff_hint = self.config.lock().unwrap().ffmpeg_path.clone();
        match apply_batch_metadata(&files, &fields, ff_hint.as_deref()) {
            Ok(n) => {
                self.feedback = Some((
                    format!("Wrote lossless metadata copies (*_meta.*) for {n} file(s)."),
                    false,
                ));
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
            }
        }
        cx.notify();
    }
}

impl Render for UtilitiesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for old in self.pending_drops.drain(..) {
            let _ = window.drop_image(old);
        }

        let theme = cx.theme().clone();

        div()
            .id("utilities-panel-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            .child(panel_header("TD Utilities Suite", cx))
            // Sub-tab Bar
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(UtilitySubTab::ALL.into_iter().enumerate().map(|(i, t)| {
                        let b = Button::new(("ut-tab", i))
                            .label(t.label())
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sub_tab = t;
                                cx.notify();
                            }));
                        if self.sub_tab == t {
                            b.primary()
                        } else {
                            b.outline()
                        }
                    })),
            )
            // Active Sub-tab Content
            .child(
                div()
                    .id("ut-content-scroll")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .overflow_y_scrollbar()
                    .child(match self.sub_tab {
                        UtilitySubTab::Calculators => self.render_calculators(&theme, cx).into_any_element(),
                        UtilitySubTab::Duplicates => self.render_duplicates(&theme, cx).into_any_element(),
                        UtilitySubTab::LutConverter => self.render_lut_converter(&theme, cx).into_any_element(),
                        UtilitySubTab::MetadataEditor => self.render_metadata_editor(&theme, cx).into_any_element(),
                        UtilitySubTab::FfmpegGenerator => self.render_ffmpeg_generator(&theme, cx).into_any_element(),
                    }),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}

impl UtilitiesPanel {
    fn render_calculators(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let w = self.calc_w.read(cx).value().trim().parse::<u32>().unwrap_or(1920);
        let h = self.calc_h.read(cx).value().trim().parse::<u32>().unwrap_or(1080);
        let frames = self.calc_frames.read(cx).value().trim().parse::<u64>().unwrap_or(240);
        let fps = self.calc_fps.read(cx).value().trim().parse::<f64>().unwrap_or(24.0);
        let spf = self.calc_sec_per_frame.read(cx).value().trim().parse::<f64>().unwrap_or(12.0);
        let nodes = self.calc_nodes.read(cx).value().trim().parse::<u32>().unwrap_or(1).max(1);

        let est = calculate_storage_and_render_time(w, h, frames, fps, self.storage_format, spf, nodes);

        let tc_raw = self.tc_input.read(cx).value().trim().to_string();
        let src_fps = self.tc_src_fps.read(cx).value().trim().parse::<f64>().unwrap_or(24.0);
        let dst_fps = self.tc_dst_fps.read(cx).value().trim().parse::<f64>().unwrap_or(29.97);
        let tc_frames = parse_smpte_to_frames(&tc_raw, src_fps)
            .or_else(|| tc_raw.parse::<u64>().ok())
            .unwrap_or(0);
        let tc_conv = convert_timecode_and_fps(tc_frames, src_fps, dst_fps);

        let aw = self.asp_w.read(cx).value().trim().parse::<u32>().unwrap_or(3840);
        let ah = self.asp_h.read(cx).value().trim().parse::<u32>().unwrap_or(2160);
        let atw = self.asp_target_w.read(cx).value().trim().parse::<u32>().unwrap_or(1920);
        let asp = calculate_aspect_and_scale(aw, ah, atw);

        div()
            .flex()
            .flex_col()
            .gap_3()
            // 1. Storage & Render-Time Calculator
            .child(
                section_card(cx)
                    .gap_2()
                    .child(section_title("Storage & Render-Time Calculator", cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("W:", cx))
                            .child(div().w(px(72.)).child(Input::new(&self.calc_w).small()))
                            .child(field_label("H:", cx))
                            .child(div().w(px(72.)).child(Input::new(&self.calc_h).small()))
                            .child(field_label("Frames:", cx))
                            .child(div().w(px(76.)).child(Input::new(&self.calc_frames).small()))
                            .child(field_label("FPS:", cx))
                            .child(div().w(px(62.)).child(Input::new(&self.calc_fps).small()))
                            .child(field_label("Sec/Frame:", cx))
                            .child(div().w(px(68.)).child(Input::new(&self.calc_sec_per_frame).small()))
                            .child(field_label("Nodes:", cx))
                            .child(div().w(px(54.)).child(Input::new(&self.calc_nodes).small())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(StorageFormat::ALL.into_iter().enumerate().map(|(i, fmt)| {
                                let b = Button::new(("ut-sfmt", i))
                                    .label(fmt.label())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.storage_format = fmt;
                                        cx.notify();
                                    }));
                                if self.storage_format == fmt {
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
                            .gap_2()
                            .p_3()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(status_badge(format_estimate_summary(&est), BadgeKind::Info, cx))
                            .child(status_badge(
                                format!(
                                    "Wall-Clock ({nodes} node): {}",
                                    format_duration_human(est.wall_clock_secs)
                                ),
                                BadgeKind::Success,
                                cx,
                            ))
                            .child(status_badge(
                                format!("Clip Length: {:.2}s", est.sequence_duration_secs),
                                BadgeKind::Neutral,
                                cx,
                            )),
                    ),
            )
            // 2. Timecode & FPS + 3. Aspect Ratio side-by-side
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        section_card(cx)
                            .flex_1()
                            .gap_2()
                            .child(section_title("Timecode & Frame-Rate Calculator", cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(field_label("Frames or TC:", cx))
                                    .child(div().flex_1().child(Input::new(&self.tc_input).small())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(field_label("Source FPS:", cx))
                                    .child(div().w(px(74.)).child(Input::new(&self.tc_src_fps).small()))
                                    .child(field_label("Target FPS:", cx))
                                    .child(div().w(px(74.)).child(Input::new(&self.tc_dst_fps).small())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .p_3()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(format!(
                                        "Source:  {} frames  |  TC {}  |  {:.3}s",
                                        tc_conv.frames, tc_conv.timecode, tc_conv.seconds
                                    ))
                                    .child(format!(
                                        "Retimed: {} frames  |  TC {} @ {} fps",
                                        tc_conv.retimed_frames, tc_conv.retimed_timecode, dst_fps
                                    )),
                            ),
                    )
                    .child(
                        section_card(cx)
                            .flex_1()
                            .gap_2()
                            .child(section_title("Aspect Ratio & Resolution Scaler", cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(field_label("Width:", cx))
                                    .child(div().w(px(76.)).child(Input::new(&self.asp_w).small()))
                                    .child(field_label("Height:", cx))
                                    .child(div().w(px(76.)).child(Input::new(&self.asp_h).small()))
                                    .child(field_label("Scale W ->", cx))
                                    .child(div().w(px(76.)).child(Input::new(&self.asp_target_w).small())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .p_3()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(format!(
                                        "Aspect: {} ({:.3}:1) · {} · {:.2} MP",
                                        asp.ratio_reduced,
                                        asp.ratio_decimal,
                                        asp.standard_name,
                                        asp.megapixels
                                    ))
                                    .child(format!(
                                        "Proportional Even Scale: {} x {}",
                                        asp.scaled_width, asp.scaled_height
                                    )),
                            ),
                    ),
            )
    }

    fn render_duplicates(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        section_card(cx)
            .gap_3()
            .child(section_title("XXH3-64 Duplicate Asset Finder", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("ut-dup-dir")
                            .label("Choose Folder")
                            .icon(IconName::FolderOpen)
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_dup_folder(cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.foreground)
                            .truncate()
                            .child(
                                self.dup_dir
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| "Select a project/texture/render directory...".into()),
                            ),
                    )
                    .child(field_label("Min KB:", cx))
                    .child(div().w(px(64.)).child(Input::new(&self.dup_min_kb).small()))
                    .child(
                        Button::new("ut-dup-scan")
                            .label(if self.is_scanning_dups { "Scanning..." } else { "Find Duplicates" })
                            .icon(IconName::FileSearch)
                            .primary()
                            .small()
                            .disabled(self.is_scanning_dups || self.dup_dir.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.scan_duplicates(cx);
                            })),
                    ),
            )
            .child(match &self.dup_report {
                None => div()
                    .p_4()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Groups files by byte size first and hashes only matching sizes with parallel XXH3-64.")
                    .into_any_element(),
                Some(rep) if rep.groups.is_empty() => div()
                    .p_4()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .text_sm()
                    .text_color(theme.success)
                    .child(format!("Zero duplicate assets found across {} scanned files!", rep.files_scanned))
                    .into_any_element(),
                Some(rep) => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(status_badge(
                        format!(
                            "{} duplicate group(s) · {} reclaimable",
                            rep.groups.len(),
                            human_bytes(rep.total_wasted_bytes)
                        ),
                        BadgeKind::Warning,
                        cx,
                    ))
                    .children(rep.groups.iter().enumerate().map(|(gi, grp)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_3()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(status_badge(
                                        format!(
                                            "{} copies · {} each · XXH3:{}",
                                            grp.files.len(),
                                            human_bytes(grp.size_bytes),
                                            grp.checksum_hex
                                        ),
                                        BadgeKind::Info,
                                        cx,
                                    ))
                                    .child(
                                        Button::new(("ut-dup-rm", gi))
                                            .label("Delete Redundant Copies (Keep 1st)")
                                            .icon(IconName::Trash)
                                            .danger()
                                            .xsmall()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_duplicates_in_group(gi, cx);
                                            })),
                                    ),
                            )
                            .children(grp.files.iter().enumerate().map(|(fi, p)| {
                                div()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if fi == 0 {
                                        theme.success
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(format!(
                                        "{} {}",
                                        if fi == 0 { "[KEEP]" } else { "[DUP] " },
                                        p.display()
                                    ))
                            }))
                    }))
                    .into_any_element(),
            })
    }

    fn render_lut_converter(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        section_card(cx)
            .gap_3()
            .child(section_title(".cube LUT Preview & Converter", cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("ut-lut-load")
                            .label("Load .cube LUT")
                            .icon(IconName::Palette)
                            .primary()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_lut_file(cx);
                            })),
                    )
                    .when_some(self.loaded_lut.as_ref(), |el, l| {
                        el.child(status_badge(lut_summary_text(l), BadgeKind::Info, cx))
                    })
                    .child(
                        Button::new("ut-lut-17")
                            .label("Export 17^3 .cube")
                            .outline()
                            .small()
                            .disabled(self.loaded_lut.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_lut(Some(17), cx);
                            })),
                    )
                    .child(
                        Button::new("ut-lut-33")
                            .label("Export 33^3 .cube")
                            .outline()
                            .small()
                            .disabled(self.loaded_lut.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_lut(Some(33), cx);
                            })),
                    )
                    .child(
                        Button::new("ut-lut-65")
                            .label("Export 65^3 .cube")
                            .outline()
                            .small()
                            .disabled(self.loaded_lut.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_lut(Some(65), cx);
                            })),
                    )
                    .child(
                        Button::new("ut-lut-hald")
                            .label("Bake HaldCLUT PNG (512x512)")
                            .outline()
                            .small()
                            .disabled(self.loaded_lut.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_lut(None, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label("Split Preview (Left: Original Reference Chart  |  Right: LUT Applied)", cx))
                    .when_some(self.lut_preview_img.as_ref(), |el, pimg| {
                        el.child(
                            div()
                                .w(px(576.))
                                .h(px(240.))
                                .rounded_md()
                                .overflow_hidden()
                                .border_1()
                                .border_color(theme.border)
                                .child(
                                    img(ImageSource::Render(pimg.clone()))
                                        .size_full()
                                        .object_fit(ObjectFit::Fill),
                                ),
                        )
                    }),
            )
    }

    fn render_metadata_editor(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        section_card(cx)
            .gap_3()
            .child(section_title("Batch Lossless Video Metadata Editor (FFmpeg -c copy)", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("ut-meta-add")
                            .label("Add Media File(s)")
                            .icon(IconName::Plus)
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_meta_files(cx);
                            })),
                    )
                    .child(status_badge(
                        format!("{} file(s) queued", self.meta_files.len()),
                        BadgeKind::Neutral,
                        cx,
                    ))
                    .when(!self.meta_files.is_empty(), |el| {
                        el.child(
                            Button::new("ut-meta-clr")
                                .label("Clear")
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.meta_files.clear();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(div().w(px(220.)).child(Input::new(&self.meta_title).small()))
                    .child(div().w(px(200.)).child(Input::new(&self.meta_artist).small()))
                    .child(div().w(px(220.)).child(Input::new(&self.meta_comment).small()))
                    .child(div().w(px(200.)).child(Input::new(&self.meta_copyright).small()))
                    .child(div().w(px(140.)).child(Input::new(&self.meta_date).small())),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(if self.meta_files.is_empty() {
                        "No files added. Metadata writes lossless copies (*_meta.*) without re-encoding video or audio.".into()
                    } else {
                        self.meta_files
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n")
                    }),
            )
            .child(
                Button::new("ut-meta-apply")
                    .label("Write Metadata Copies")
                    .icon(IconName::Save)
                    .primary()
                    .small()
                    .disabled(self.meta_files.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_batch_metadata(cx);
                    })),
            )
    }

    fn render_ffmpeg_generator(&self, theme: &gpui_kit::component::Theme, cx: &mut Context<Self>) -> Div {
        let ff_hint = self.config.lock().unwrap().ffmpeg_path.clone();
        let cmd = generate_ffmpeg_command(
            self.ff_recipe,
            &self.ff_input.read(cx).value(),
            &self.ff_output.read(cx).value(),
            &self.ff_fps.read(cx).value(),
            &self.ff_crf.read(cx).value(),
            &self.ff_trim_start.read(cx).value(),
            &self.ff_trim_dur.read(cx).value(),
            ff_hint.as_deref(),
        );
        let cmd_copy = cmd.clone();

        section_card(cx)
            .gap_3()
            .child(section_title("FFmpeg Command Generator Cookbook", cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(FfmpegRecipe::ALL.into_iter().enumerate().map(|(i, r)| {
                        let b = Button::new(("ut-ffr", i))
                            .label(r.label())
                            .xsmall()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ff_recipe = r;
                                cx.notify();
                            }));
                        if self.ff_recipe == r {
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
                    .gap_2()
                    .child(field_label("Input:", cx))
                    .child(div().w(px(210.)).child(Input::new(&self.ff_input).small()))
                    .child(field_label("Output:", cx))
                    .child(div().w(px(210.)).child(Input::new(&self.ff_output).small()))
                    .child(field_label("FPS:", cx))
                    .child(div().w(px(58.)).child(Input::new(&self.ff_fps).small()))
                    .child(field_label("CRF:", cx))
                    .child(div().w(px(52.)).child(Input::new(&self.ff_crf).small()))
                    .child(field_label("Start:", cx))
                    .child(div().w(px(86.)).child(Input::new(&self.ff_trim_start).small()))
                    .child(field_label("Dur:", cx))
                    .child(div().w(px(86.)).child(Input::new(&self.ff_trim_dur).small())),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.foreground)
                    .child(cmd),
            )
            .child(
                Button::new("ut-ff-copy")
                    .label("Copy FFmpeg Command to Clipboard")
                    .icon(IconName::Terminal)
                    .primary()
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(cmd_copy.clone()));
                        this.feedback = Some(("Copied FFmpeg command to clipboard.".into(), false));
                        cx.notify();
                    })),
            )
    }
}
