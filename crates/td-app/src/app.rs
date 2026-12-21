use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, AppTheme, save_config};

use crate::panels::flow_panel::FlowPanel;
use crate::panels::health_checker::{HealthCheckerPanel, SendToRenderQueueEvent};
use crate::panels::project_builder::{OpenInViewerEvent, ProjectBuilderPanel};
use crate::panels::renamer_panel::RenamerPanel;
use crate::panels::render_queue::RenderQueuePanel;
use crate::panels::sync_panel::SyncPanel;
use crate::panels::transcoder_panel::TranscoderPanel;
use crate::panels::utilities_panel::UtilitiesPanel;
use crate::panels::viewer_panel::ViewerPanel;
use crate::themes::apply_app_theme;

const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon-ui.png");

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    ProjectBuilder,
    FolderSync,
    SequenceRenamer,
    RenderQueue,
    HealthChecker,
    Transcoder,
    Viewer,
    Flow,
    Utilities,
}

pub struct TdToolApp {
    config: Arc<Mutex<AppConfig>>,
    active_tab: ActiveTab,
    active_theme: AppTheme,
    app_icon: Arc<Image>,
    project_builder: Entity<ProjectBuilderPanel>,
    sync_panel: Entity<SyncPanel>,
    renamer_panel: Entity<RenamerPanel>,
    render_queue: Entity<RenderQueuePanel>,
    health_checker: Entity<HealthCheckerPanel>,
    transcoder_panel: Entity<TranscoderPanel>,
    viewer_panel: Entity<ViewerPanel>,
    flow_panel: Entity<FlowPanel>,
    utilities_panel: Entity<UtilitiesPanel>,
    _subscriptions: Vec<Subscription>,
}

impl TdToolApp {
    pub fn new(
        config: AppConfig,
        pending_opens: Arc<Mutex<VecDeque<PathBuf>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_theme = config.theme;
        let shared_cfg = Arc::new(Mutex::new(config));
        let app_icon = Arc::new(Image::from_bytes(ImageFormat::Png, APP_ICON_PNG.to_vec()));

        let project_builder =
            cx.new(|cx| ProjectBuilderPanel::new(shared_cfg.clone(), window, cx));
        let sync_panel = cx.new(|cx| SyncPanel::new(shared_cfg.clone(), window, cx));
        let renamer_panel = cx.new(|cx| RenamerPanel::new(shared_cfg.clone(), window, cx));
        let render_queue = cx.new(|cx| RenderQueuePanel::new(shared_cfg.clone(), window, cx));
        let health_checker = cx.new(|cx| HealthCheckerPanel::new(shared_cfg.clone(), window, cx));
        let transcoder_panel = cx.new(|cx| TranscoderPanel::new(shared_cfg.clone(), window, cx));
        let viewer_panel = cx.new(|cx| ViewerPanel::new(shared_cfg.clone(), window, cx));
        let flow_panel = cx.new(|cx| FlowPanel::new(shared_cfg.clone(), window, cx));
        let utilities_panel = cx.new(|cx| UtilitiesPanel::new(shared_cfg.clone(), window, cx));

        let hc_sub = cx.subscribe(
            &health_checker,
            |this, _, ev: &SendToRenderQueueEvent, cx| {
                this.active_tab = ActiveTab::RenderQueue;
                let out_dir = ev.output_dir.clone();
                let ranges = ev.ranges.clone();
                this.render_queue.update(cx, |rq, cx| {
                    rq.enqueue_rerender_ranges(out_dir, ranges, cx);
                });
                cx.notify();
            },
        );
        let proj_viewer_sub = cx.subscribe_in(
            &project_builder,
            window,
            |this, _, ev: &OpenInViewerEvent, window, cx| {
                this.open_in_viewer(ev.0.clone(), window, cx);
            },
        );

        let initial_open = pending_opens
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front());
        if let Some(path) = initial_open {
            viewer_panel.update(cx, |vp, cx| vp.open_path(path, window, cx));
        }
        let active_tab = ActiveTab::Viewer;

        // Watch for files opened via macOS Finder "Open With" / Dock drops (cold or already running)
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            loop {
                let next_path = pending_opens
                    .lock()
                    .ok()
                    .and_then(|mut q| q.pop_front());
                if let Some(path) = next_path {
                    let updated = cx.update_window(window_handle, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.open_in_viewer(path, window, cx);
                        });
                        cx.activate(true);
                    });
                    if updated.is_err() {
                        break;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
        })
        .detach();

        Self {
            config: shared_cfg,
            active_tab,
            active_theme,
            app_icon,
            project_builder,
            sync_panel,
            renamer_panel,
            render_queue,
            health_checker,
            transcoder_panel,
            viewer_panel,
            flow_panel,
            utilities_panel,
            _subscriptions: vec![hc_sub, proj_viewer_sub],
        }
    }

    pub fn open_in_viewer(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.active_tab = ActiveTab::Viewer;
        self.viewer_panel
            .update(cx, |vp, cx| vp.open_path(path, window, cx));
        cx.notify();
    }

    fn set_theme(&mut self, theme: AppTheme, cx: &mut Context<Self>) {
        self.active_theme = theme;
        apply_app_theme(theme, cx);
        if let Ok(mut cfg) = self.config.lock() {
            cfg.theme = theme;
            cfg.dark_mode = theme.is_dark();
            let _ = save_config(&cfg);
        }
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn nav_item(
        &self,
        id: &'static str,
        tab: ActiveTab,
        label: &'static str,
        subtitle: &'static str,
        icon: IconName,
        is_busy: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let active = self.active_tab == tab;

        div()
            .id(id)
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py(px(10.))
            .rounded_md()
            .cursor_pointer()
            .bg(if active {
                theme.sidebar_accent
            } else {
                gpui_kit::transparent_black()
            })
            .border_1()
            .border_color(if active {
                theme.border
            } else {
                gpui_kit::transparent_black()
            })
            .hover(|s| s.bg(theme.sidebar_accent.opacity(0.65)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active_tab = tab;
                cx.notify();
            }))
            .child(
                div()
                    .text_color(if active {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    })
                    .child(icon),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active {
                                theme.sidebar_accent_foreground
                            } else {
                                theme.sidebar_foreground
                            })
                            .child(label),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
            .when(is_busy, |el| {
                el.child(div().size(px(8.)).rounded_full().bg(theme.info))
            })
    }
}

impl Render for TdToolApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sync_busy = self.sync_panel.read(cx).is_running;
        let rq_busy = self.render_queue.read(cx).is_running;
        let hc_busy = self.health_checker.read(cx).is_running;
        let tc_busy = self.transcoder_panel.read(cx).is_running;
        let vw_busy = self.viewer_panel.read(cx).is_playing;
        let fl_busy = self.flow_panel.read(cx).is_running;
        let ut_busy = self.utilities_panel.read(cx).is_scanning_dups;

        let active_panel = match self.active_tab {
            ActiveTab::ProjectBuilder => self.project_builder.clone().into_any_element(),
            ActiveTab::FolderSync => self.sync_panel.clone().into_any_element(),
            ActiveTab::SequenceRenamer => self.renamer_panel.clone().into_any_element(),
            ActiveTab::RenderQueue => self.render_queue.clone().into_any_element(),
            ActiveTab::HealthChecker => self.health_checker.clone().into_any_element(),
            ActiveTab::Transcoder => self.transcoder_panel.clone().into_any_element(),
            ActiveTab::Viewer => self.viewer_panel.clone().into_any_element(),
            ActiveTab::Flow => self.flow_panel.clone().into_any_element(),
            ActiveTab::Utilities => self.utilities_panel.clone().into_any_element(),
        };

        div()
            .flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            // Left Sidebar
            .child(
                div()
                    .w(px(230.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .p_3()
                    .bg(theme.sidebar)
                    .border_r_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            // Brand header
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .px_2()
                                    .py_2()
                                    .child(
                                        img(ImageSource::Image(self.app_icon.clone()))
                                            .size(px(34.))
                                            .rounded_md()
                                            .overflow_hidden(),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(theme.sidebar_foreground)
                                                    .child("TD-TOOL"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("Technical Director Suite"),
                                            ),
                                    ),
                            )
                            // Navigation Items
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(self.nav_item(
                                        "nav-viewer",
                                        ActiveTab::Viewer,
                                        "Media Viewer",
                                        "Playback & frame step",
                                        IconName::MonitorPlay,
                                        vw_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-project",
                                        ActiveTab::ProjectBuilder,
                                        "Projects",
                                        "Workspace & templates",
                                        IconName::ListTree,
                                        false,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-transcode",
                                        ActiveTab::Transcoder,
                                        "Transcoder",
                                        "Video, seq & images",
                                        IconName::Film,
                                        tc_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-render",
                                        ActiveTab::RenderQueue,
                                        "Render Queue",
                                        "Multi-renderer CLI",
                                        IconName::Clapperboard,
                                        rq_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-health",
                                        ActiveTab::HealthChecker,
                                        "Health Checker",
                                        "Sequence audit & fix",
                                        IconName::ShieldCheck,
                                        hc_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-renamer",
                                        ActiveTab::SequenceRenamer,
                                        "Sequence Renamer",
                                        "Batch rename & undo",
                                        IconName::FilePen,
                                        false,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-sync",
                                        ActiveTab::FolderSync,
                                        "Folder Sync",
                                        "XXH3 verify & mirror",
                                        IconName::ArrowRightLeft,
                                        sync_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-flow",
                                        ActiveTab::Flow,
                                        "Flow",
                                        "Automator pipelines",
                                        IconName::Layers2,
                                        fl_busy,
                                        cx,
                                    ))
                                    .child(self.nav_item(
                                        "nav-utilities",
                                        ActiveTab::Utilities,
                                        "Utilities",
                                        "Calcs, LUTs & FFmpeg",
                                        IconName::Terminal,
                                        ut_busy,
                                        cx,
                                    )),
                            ),
                    )
                    // Sidebar Footer: Theme menu + version
                    .child({
                        let current_theme = self.active_theme;
                        let app_entity = cx.entity().downgrade();
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .pt_3()
                            .border_t_1()
                            .border_color(theme.sidebar_border)
                            .child(
                                Button::new("theme-menu-btn")
                                    .label(format!("Theme: {}", current_theme.label()))
                                    .icon(IconName::Palette)
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::BottomLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Studio Themes");
                                            for t in [AppTheme::BlenderDark, AppTheme::AtomOneDark]
                                            {
                                                let weak = app_entity.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(t.label())
                                                        .checked(current_theme == t)
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.set_theme(t, cx);
                                                            });
                                                        }),
                                                );
                                            }
                                            menu = menu.separator();
                                            for t in [AppTheme::StudioDark, AppTheme::StudioLight] {
                                                let weak = app_entity.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(t.label())
                                                        .checked(current_theme == t)
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.set_theme(t, cx);
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("v{} · Rust + GPUI", env!("CARGO_PKG_VERSION"))),
                            )
                    }),
            )
            // Main Active Panel
            .child(div().flex_1().h_full().min_w_0().child(active_panel))
    }
}
