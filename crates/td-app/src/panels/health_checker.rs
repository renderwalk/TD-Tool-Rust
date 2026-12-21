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
use td_core::health_check::{
    FrameRangeSpan, HealthCheckEvent, HealthCheckOptions, HealthReport, IssueKind,
    run_health_check,
};
use td_core::presets::HealthCheckPreset;

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

/// Event emitted when the user clicks "Send Bad Frames to Render Queue".
#[derive(Debug, Clone)]
pub struct SendToRenderQueueEvent {
    pub output_dir: PathBuf,
    pub ranges: Vec<FrameRangeSpan>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IssueFilter {
    All,
    Missing,
    Corrupt,
    Mismatch,
    Black,
    Frozen,
    Duplicate,
}

impl IssueFilter {
    fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Missing => "Missing",
            Self::Corrupt => "Corrupt / 0B",
            Self::Mismatch => "Res / Depth",
            Self::Black => "Black",
            Self::Frozen => "Frozen",
            Self::Duplicate => "Duplicate",
        }
    }

    fn matches(&self, kind: IssueKind) -> bool {
        match self {
            Self::All => true,
            Self::Missing => kind == IssueKind::Missing,
            Self::Corrupt => matches!(kind, IssueKind::ZeroByte | IssueKind::Corrupt),
            Self::Mismatch => {
                matches!(kind, IssueKind::ResolutionMismatch | IssueKind::ColorMismatch)
            }
            Self::Black => kind == IssueKind::BlackFrame,
            Self::Frozen => kind == IssueKind::FrozenFrame,
            Self::Duplicate => kind == IssueKind::Duplicate,
        }
    }

    const ALL: [IssueFilter; 7] = [
        Self::All,
        Self::Missing,
        Self::Corrupt,
        Self::Mismatch,
        Self::Black,
        Self::Frozen,
        Self::Duplicate,
    ];
}

pub struct HealthCheckerPanel {
    config: Arc<Mutex<AppConfig>>,
    sequence_dir: Option<PathBuf>,
    start_frame_input: Entity<InputState>,
    end_frame_input: Entity<InputState>,
    black_thresh_input: Entity<InputState>,
    frozen_thresh_input: Entity<InputState>,

    check_missing: bool,
    check_duplicates: bool,
    check_corrupt: bool,
    check_consistency: bool,
    check_black: bool,
    check_frozen: bool,

    presets: Vec<HealthCheckPreset>,
    selected_preset: Option<String>,
    preset_name_input: Entity<InputState>,

    pub is_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress: Option<(usize, usize)>,
    report: Option<HealthReport>,
    filter: IssueFilter,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SendToRenderQueueEvent> for HealthCheckerPanel {}

impl HealthCheckerPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let presets = {
            let guard = config.lock().unwrap();
            guard.presets.health_check.clone()
        };

        let start_frame_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Auto"));
        let end_frame_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Auto"));
        let black_thresh_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0.004")
                .default_value("0.004")
        });
        let frozen_thresh_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0.0005")
                .default_value("0.0005")
        });
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Health preset name..."));

        let mut subs = Vec::new();
        for inp in [
            &start_frame_input,
            &end_frame_input,
            &black_thresh_input,
            &frozen_thresh_input,
        ] {
            subs.push(cx.subscribe(inp, |_, _, _: &InputEvent, cx| cx.notify()));
        }
        subs.push(cx.subscribe_in(
            &preset_name_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_preset(window, cx);
                }
            },
        ));

        Self {
            config,
            sequence_dir: None,
            start_frame_input,
            end_frame_input,
            black_thresh_input,
            frozen_thresh_input,
            check_missing: true,
            check_duplicates: true,
            check_corrupt: true,
            check_consistency: true,
            check_black: true,
            check_frozen: true,
            presets,
            selected_preset: None,
            preset_name_input,
            is_running: false,
            cancel_flag: None,
            progress: None,
            report: None,
            filter: IssueFilter::All,
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn persist_presets(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.presets.health_check = self.presets.clone();
            let _ = save_config(&cfg);
        }
    }

    fn apply_preset(
        &mut self,
        preset: &HealthCheckPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_missing = preset.check_missing;
        self.check_duplicates = preset.check_duplicates;
        self.check_corrupt = preset.check_corrupt;
        self.check_consistency = preset.check_consistency;
        self.check_black = preset.check_black;
        self.check_frozen = preset.check_frozen;
        let bt = format!("{}", preset.black_threshold);
        let ft = format!("{}", preset.frozen_threshold);
        let name = preset.name.clone();
        self.black_thresh_input
            .update(cx, |st, cx| st.set_value(bt, window, cx));
        self.frozen_thresh_input
            .update(cx, |st, cx| st.set_value(ft, window, cx));
        self.selected_preset = Some(name.clone());
        self.feedback = Some((format!("Applied health preset '{name}'."), false));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a preset name first.".into(), true));
            cx.notify();
            return;
        }
        let black_threshold = self
            .black_thresh_input
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.004)
            .clamp(0.0, 1.0);
        let frozen_threshold = self
            .frozen_thresh_input
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.0005)
            .clamp(0.0, 1.0);

        let preset = HealthCheckPreset {
            name: name.clone(),
            check_missing: self.check_missing,
            check_duplicates: self.check_duplicates,
            check_corrupt: self.check_corrupt,
            check_consistency: self.check_consistency,
            check_black: self.check_black,
            check_frozen: self.check_frozen,
            black_threshold,
            frozen_threshold,
        };
        if let Some(existing) = self
            .presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name))
        {
            *existing = preset;
        } else {
            self.presets.push(preset);
        }
        self.selected_preset = Some(name.clone());
        self.preset_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_presets();
        self.feedback = Some((format!("Saved health preset '{name}'."), false));
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset.take() else {
            return;
        };
        self.presets.retain(|p| p.name != name);
        self.persist_presets();
        self.feedback = Some((format!("Deleted health preset '{name}'."), false));
        cx.notify();
    }

    fn pick_sequence_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Choose Image Sequence Folder (or any frame inside it)".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let dir = if path.is_dir() {
                    path
                } else {
                    path.parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or(path)
                };
                let _ = this.update(cx, |this, cx| {
                    this.sequence_dir = Some(dir);
                    this.report = None;
                    this.feedback = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle_dropped_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(first) = paths.first() {
            let dir = if first.is_dir() {
                first.clone()
            } else {
                first
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| first.clone())
            };
            self.sequence_dir = Some(dir);
            self.report = None;
            self.feedback = None;
            self.start_scan(cx);
        }
    }

    fn build_options(&self, cx: &App) -> Option<HealthCheckOptions> {
        let directory = self.sequence_dir.clone()?;
        let expected_start = self
            .start_frame_input
            .read(cx)
            .value()
            .trim()
            .parse::<i64>()
            .ok();
        let expected_end = self
            .end_frame_input
            .read(cx)
            .value()
            .trim()
            .parse::<i64>()
            .ok();
        let black_threshold = self
            .black_thresh_input
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.004)
            .clamp(0.0, 1.0);
        let frozen_threshold = self
            .frozen_thresh_input
            .read(cx)
            .value()
            .trim()
            .parse::<f32>()
            .unwrap_or(0.0005)
            .clamp(0.0, 1.0);

        Some(HealthCheckOptions {
            directory,
            expected_start,
            expected_end,
            check_missing: self.check_missing,
            check_duplicates: self.check_duplicates,
            check_corrupt: self.check_corrupt,
            check_consistency: self.check_consistency,
            check_black: self.check_black,
            check_frozen: self.check_frozen,
            black_threshold,
            frozen_threshold,
        })
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let Some(opts) = self.build_options(cx) else {
            self.feedback = Some((
                "Choose or drop an image sequence folder first.".into(),
                true,
            ));
            cx.notify();
            return;
        };

        self.is_running = true;
        self.report = None;
        self.progress = Some((0, 0));
        self.filter = IssueFilter::All;
        self.feedback = None;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            if let Err(err) = run_health_check(&opts, cancel, Some(tx.clone())) {
                let _ = tx.send(HealthCheckEvent::Error(err.to_string()));
            }
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut done = false;
                let mut batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    if matches!(
                        ev,
                        HealthCheckEvent::Finished(_)
                            | HealthCheckEvent::Cancelled
                            | HealthCheckEvent::Error(_)
                    ) {
                        done = true;
                    }
                    batch.push(ev);
                }

                if !batch.is_empty() {
                    let res = this.update(cx, |this, cx| {
                        for ev in batch {
                            match ev {
                                HealthCheckEvent::Progress { completed, total } => {
                                    this.progress = Some((completed, total));
                                }
                                HealthCheckEvent::Finished(report) => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.progress = None;
                                    let msg = if report.is_healthy() {
                                        format!(
                                            "Sequence '{}' is healthy ({} frames verified in {:.2}s).",
                                            report.sequence_label,
                                            report.files_scanned,
                                            report.elapsed_secs
                                        )
                                    } else {
                                        format!(
                                            "Found {} issue(s) across {} frame(s) to re-render ({:.2}s).",
                                            report.issues.len(),
                                            report.rerender_frames.len(),
                                            report.elapsed_secs
                                        )
                                    };
                                    let is_err = !report.is_healthy();
                                    this.report = Some(report);
                                    this.feedback = Some((msg, is_err));
                                }
                                HealthCheckEvent::Cancelled => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.progress = None;
                                    this.feedback = Some(("Health check cancelled.".into(), false));
                                }
                                HealthCheckEvent::Error(err) => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.progress = None;
                                    this.feedback = Some((err, true));
                                }
                            }
                        }
                        cx.notify();
                    });
                    if res.is_err() {
                        break;
                    }
                }
                if done {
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

    fn stop_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    fn send_bad_frames_to_render_queue(&mut self, cx: &mut Context<Self>) {
        let Some(report) = &self.report else {
            return;
        };
        if report.rerender_ranges.is_empty() {
            return;
        }
        cx.emit(SendToRenderQueueEvent {
            output_dir: report.directory.clone(),
            ranges: report.rerender_ranges.clone(),
        });
    }
}

fn issue_badge_kind(kind: IssueKind) -> BadgeKind {
    match kind {
        IssueKind::Missing | IssueKind::ZeroByte | IssueKind::Corrupt => BadgeKind::Danger,
        IssueKind::ResolutionMismatch | IssueKind::ColorMismatch | IssueKind::Duplicate => {
            BadgeKind::Warning
        }
        IssueKind::BlackFrame | IssueKind::FrozenFrame => BadgeKind::Info,
    }
}

impl Render for HealthCheckerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let presets = self.presets.clone();

        div()
            .id("health-checker-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.handle_dropped_paths(paths.paths(), cx);
            }))
            .child(panel_header("Sequence Health Checker", cx))
            // Configuration & Presets Card
            .child(
                section_card(cx)
                    .gap_2()
                    // Presets bar
                    .child({
                        let presets_menu = presets;
                        let selected_preset = self.selected_preset.clone();
                        let preset_btn_label = selected_preset
                            .as_deref()
                            .unwrap_or("Select Preset...")
                            .to_string();
                        let hc_entity_presets = cx.entity().downgrade();
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("Presets:", cx))
                            .child(
                                Button::new("hc-presets-menu")
                                    .label(format!("{preset_btn_label} ▾"))
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Saved Health Check Presets");
                                            if presets_menu.is_empty() {
                                                menu = menu.item(
                                                    PopupMenuItem::new("No saved presets")
                                                        .disabled(true),
                                                );
                                            } else {
                                                for preset in &presets_menu {
                                                    let p_clone = preset.clone();
                                                    let is_sel = selected_preset.as_deref()
                                                        == Some(preset.name.as_str());
                                                    let weak = hc_entity_presets.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(preset.name.clone())
                                                            .checked(is_sel)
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
                                        Button::new("hc-save-preset")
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
                                            Button::new("hc-del-preset")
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
                    // Sequence Folder + Expected Range + Run Button
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("hc-pick-dir")
                                    .label("Sequence Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_sequence_folder(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if self.sequence_dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .truncate()
                                    .child(
                                        self.sequence_dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| {
                                                "Drop an image sequence folder (or any frame) here..."
                                                    .into()
                                            }),
                                    ),
                            )
                            .child(field_label("Expected:", cx))
                            .child(
                                div()
                                    .w(px(64.))
                                    .child(Input::new(&self.start_frame_input).small()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("to"),
                            )
                            .child(
                                div()
                                    .w(px(64.))
                                    .child(Input::new(&self.end_frame_input).small()),
                            )
                            .child(if self.is_running {
                                Button::new("hc-stop")
                                    .label("Stop Scan")
                                    .icon(IconName::Square)
                                    .danger()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_scan(cx);
                                    }))
                            } else {
                                Button::new("hc-run")
                                    .label("Run Health Check")
                                    .icon(IconName::ShieldCheck)
                                    .primary()
                                    .small()
                                    .disabled(self.sequence_dir.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_scan(cx);
                                    }))
                            }),
                    )
                    // Check Toggles & Thresholds Row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                Checkbox::new("hc-chk-missing")
                                    .label("Missing")
                                    .checked(self.check_missing)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_missing = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("hc-chk-dup")
                                    .label("Duplicates")
                                    .checked(self.check_duplicates)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_duplicates = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("hc-chk-corrupt")
                                    .label("Zero-Byte & Corrupt")
                                    .checked(self.check_corrupt)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_corrupt = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("hc-chk-consist")
                                    .label("Res & Bit Depth")
                                    .checked(self.check_consistency)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_consistency = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("hc-chk-black")
                                    .label("Black Frames")
                                    .checked(self.check_black)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_black = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("hc-chk-frozen")
                                    .label("Frozen Frames")
                                    .checked(self.check_frozen)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.check_frozen = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .ml_auto()
                                    .child(field_label("Black <=", cx))
                                    .child(
                                        div()
                                            .w(px(62.))
                                            .child(Input::new(&self.black_thresh_input).small()),
                                    )
                                    .child(field_label("Frozen <=", cx))
                                    .child(
                                        div()
                                            .w(px(66.))
                                            .child(Input::new(&self.frozen_thresh_input).small()),
                                    ),
                            ),
                    ),
            )
            // Bottom Results Area
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Issue Report List
                    .child(
                        section_card(cx)
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(section_title("Diagnostics Report", cx))
                                    .when_some(self.progress, |el, (done, total)| {
                                        let label = if total > 0 {
                                            format!("Scanning {done}/{total} frames...")
                                        } else {
                                            "Indexing sequence...".into()
                                        };
                                        el.child(status_badge(label, BadgeKind::Info, cx))
                                    })
                                    .when_some(self.report.as_ref(), |el, rep| {
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(status_badge(
                                                    format!(
                                                        "{} ({}-{})",
                                                        rep.sequence_label,
                                                        rep.start_frame,
                                                        rep.end_frame
                                                    ),
                                                    BadgeKind::Neutral,
                                                    cx,
                                                ))
                                                .when_some(rep.baseline_resolution, |b, (w, h)| {
                                                    b.child(status_badge(
                                                        format!("{w}x{h}"),
                                                        BadgeKind::Neutral,
                                                        cx,
                                                    ))
                                                })
                                                .when_some(rep.baseline_color.clone(), |b, col| {
                                                    b.child(status_badge(
                                                        col,
                                                        BadgeKind::Neutral,
                                                        cx,
                                                    ))
                                                })
                                                .child(if rep.is_healthy() {
                                                    status_badge("Healthy", BadgeKind::Success, cx)
                                                } else {
                                                    status_badge(
                                                        format!("{} Issue(s)", rep.issues.len()),
                                                        BadgeKind::Danger,
                                                        cx,
                                                    )
                                                }),
                                        )
                                    }),
                            )
                            // Filter Pills
                            .when_some(self.report.as_ref(), |el, rep| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .children(IssueFilter::ALL.into_iter().enumerate().map(
                                            |(i, flt)| {
                                                let count = rep
                                                    .issues
                                                    .iter()
                                                    .filter(|iss| flt.matches(iss.kind))
                                                    .count();
                                                let active = self.filter == flt;
                                                let b = Button::new(("hc-flt", i))
                                                    .label(format!("{} ({count})", flt.label()))
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.filter = flt;
                                                        cx.notify();
                                                    }));
                                                if active { b.primary() } else { b.outline() }
                                            },
                                        )),
                                )
                            })
                            // Scrollable Issue List
                            .child(
                                div()
                                    .id("hc-issues-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(match &self.report {
                                        None => div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(if self.is_running {
                                                "Analyzing sequence frames across all CPU cores..."
                                            } else {
                                                "Select or drop an image sequence folder and click 'Run Health Check' to audit every frame."
                                            })
                                            .into_any_element(),
                                        Some(rep) if rep.issues.is_empty() => div()
                                            .p_4()
                                            .text_sm()
                                            .text_color(theme.success)
                                            .child(format!(
                                                "All {} frame(s) in '{}' passed every active health check with zero issues.",
                                                rep.files_scanned, rep.sequence_label
                                            ))
                                            .into_any_element(),
                                        Some(rep) => {
                                            let filtered: Vec<_> = rep
                                                .issues
                                                .iter()
                                                .filter(|iss| self.filter.matches(iss.kind))
                                                .collect();
                                            if filtered.is_empty() {
                                                div()
                                                    .p_4()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("No issues match this filter.")
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .children(filtered.into_iter().map(|iss| {
                                                        let fname = iss
                                                            .file_path
                                                            .as_ref()
                                                            .and_then(|p| p.file_name())
                                                            .map(|n| n.to_string_lossy().to_string())
                                                            .unwrap_or_else(|| "(missing)".into());
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap_3()
                                                            .px_3()
                                                            .py_2()
                                                            .border_b_1()
                                                            .border_color(theme.table_row_border)
                                                            .child(
                                                                div()
                                                                    .w(px(64.))
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .font_family(
                                                                        theme.mono_font_family.clone(),
                                                                    )
                                                                    .text_color(theme.foreground)
                                                                    .child(format!("f.{}", iss.frame)),
                                                            )
                                                            .child(status_badge(
                                                                iss.kind.label(),
                                                                issue_badge_kind(iss.kind),
                                                                cx,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .w(px(160.))
                                                                    .text_xs()
                                                                    .font_family(
                                                                        theme.mono_font_family.clone(),
                                                                    )
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .truncate()
                                                                    .child(fname),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_xs()
                                                                    .text_color(theme.foreground)
                                                                    .truncate()
                                                                    .child(iss.detail.clone()),
                                                            )
                                                    }))
                                                    .into_any_element()
                                            }
                                        }
                                    }),
                            ),
                    )
                    // Right: Re-Render Handoff Card
                    .child(
                        section_card(cx)
                            .w(px(300.))
                            .min_h_0()
                            .child(section_title("Re-Render Handoff", cx))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(
                                        "Compact contiguous frame spans needing re-render. Send them straight into the Render Queue as individual retryable jobs.",
                                    ),
                            )
                            .child(
                                div()
                                    .id("hc-ranges-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .p_3()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(match &self.report {
                                        None => div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Run a health check to compute bad frame ranges.")
                                            .into_any_element(),
                                        Some(rep) if rep.rerender_ranges.is_empty() => div()
                                            .text_xs()
                                            .text_color(theme.success)
                                            .child("No frames need re-rendering.")
                                            .into_any_element(),
                                        Some(rep) => div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .child(format!(
                                                        "{} frame(s) across {} range(s):",
                                                        rep.rerender_frames.len(),
                                                        rep.rerender_ranges.len()
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .gap_1()
                                                    .children(rep.rerender_ranges.iter().map(
                                                        |span| {
                                                            status_badge(
                                                                format!(
                                                                    "{} ({}f)",
                                                                    span.label(),
                                                                    span.count()
                                                                ),
                                                                BadgeKind::Danger,
                                                                cx,
                                                            )
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .mt_2()
                                                    .p_2()
                                                    .rounded_sm()
                                                    .bg(theme.group_box)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.muted_foreground)
                                                    .child(rep.rerender_summary()),
                                            )
                                            .into_any_element(),
                                    }),
                            )
                            .child({
                                let bad_count = self
                                    .report
                                    .as_ref()
                                    .map(|r| r.rerender_frames.len())
                                    .unwrap_or(0);
                                Button::new("hc-send-rq")
                                    .label(if bad_count > 0 {
                                        format!("Send {bad_count} Frame(s) to Render Queue")
                                    } else {
                                        "Send Bad Frames to Render Queue".into()
                                    })
                                    .icon(IconName::Clapperboard)
                                    .primary()
                                    .disabled(bad_count == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.send_bad_frames_to_render_queue(cx);
                                    }))
                            }),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
