use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::sync::{
    SyncBackend, SyncEvent, SyncOptions, format_rsync_command, human_bytes, run_sync,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

pub struct SyncPanel {
    config: Arc<Mutex<AppConfig>>,
    source_dir: Option<PathBuf>,
    target_dir: Option<PathBuf>,
    backend: SyncBackend,
    delete_extraneous: bool,
    dry_run: bool,
    preserve_timestamps: bool,
    mac_extended_attrs: bool,
    rsync_path_input: Entity<InputState>,
    extra_args_input: Entity<InputState>,
    exclude_input: Entity<InputState>,
    pub is_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress: Option<(usize, usize, String)>,
    logs: Vec<String>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl SyncPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (rsync_path, use_rsync) = {
            let guard = config.lock().unwrap();
            (guard.rsync_path.clone(), guard.sync_use_rsync)
        };

        let rsync_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("rsync")
                .default_value(rsync_path)
        });
        let extra_args_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional extra flags (e.g. --progress --compress)")
        });
        let exclude_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Comma-separated excludes")
                .default_value(".DS_Store, Thumbs.db")
        });

        let sub1 = cx.subscribe(&rsync_path_input, |this, _, _: &InputEvent, cx| {
            this.persist_settings(cx);
            cx.notify();
        });
        let sub2 = cx.subscribe(&extra_args_input, |_, _, _: &InputEvent, cx| {
            cx.notify();
        });
        let sub3 = cx.subscribe(&exclude_input, |_, _, _: &InputEvent, cx| {
            cx.notify();
        });

        Self {
            config,
            source_dir: None,
            target_dir: None,
            backend: if use_rsync {
                SyncBackend::Rsync
            } else {
                SyncBackend::BuiltIn
            },
            delete_extraneous: false,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            rsync_path_input,
            extra_args_input,
            exclude_input,
            is_running: false,
            cancel_flag: None,
            progress: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: vec![sub1, sub2, sub3],
        }
    }

    fn persist_settings(&self, cx: &App) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.rsync_path = self.rsync_path_input.read(cx).value().to_string();
            cfg.sync_use_rsync = self.backend == SyncBackend::Rsync;
            let _ = save_config(&cfg);
        }
    }

    fn build_options(&self, force_dry_run: Option<bool>, cx: &App) -> SyncOptions {
        let excludes = self
            .exclude_input
            .read(cx)
            .value()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        SyncOptions {
            source: self.source_dir.clone().unwrap_or_default(),
            target: self.target_dir.clone().unwrap_or_default(),
            backend: self.backend,
            delete_extraneous: self.delete_extraneous,
            dry_run: force_dry_run.unwrap_or(self.dry_run),
            preserve_timestamps: self.preserve_timestamps,
            mac_extended_attrs: self.mac_extended_attrs,
            rsync_path: self.rsync_path_input.read(cx).value().to_string(),
            extra_rsync_args: self.extra_args_input.read(cx).value().to_string(),
            exclude_patterns: excludes,
        }
    }

    fn pick_folder(&mut self, is_source: bool, cx: &mut Context<Self>) {
        let title = if is_source {
            "Choose Source Folder"
        } else {
            "Choose Target Folder"
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(title.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    if is_source {
                        this.source_dir = Some(dir);
                    } else {
                        this.target_dir = Some(dir);
                    }
                    this.feedback = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_sync(&mut self, force_dry_run: Option<bool>, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let opts = self.build_options(force_dry_run, cx);
        if opts.source.as_os_str().is_empty() || opts.target.as_os_str().is_empty() {
            self.feedback = Some(("Choose both Source and Target folders first.".into(), true));
            cx.notify();
            return;
        }

        self.is_running = true;
        self.logs.clear();
        self.progress = None;
        self.feedback = None;

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            run_sync(opts, cancel, tx);
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut done = false;
                let mut batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    let is_terminal = matches!(
                        ev,
                        SyncEvent::Finished(_) | SyncEvent::Cancelled | SyncEvent::Error(_)
                    );
                    batch.push(ev);
                    if is_terminal {
                        done = true;
                    }
                }
                if !batch.is_empty() {
                    let res = this.update(cx, |this, cx| {
                        for ev in batch {
                            match ev {
                                SyncEvent::Log(line) => {
                                    this.logs.push(line);
                                    if this.logs.len() > 2000 {
                                        this.logs.drain(0..200);
                                    }
                                }
                                SyncEvent::Progress {
                                    completed,
                                    total,
                                    current_item,
                                } => {
                                    this.progress = Some((completed, total, current_item));
                                }
                                SyncEvent::Finished(summary) => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    let mode = if summary.dry_run {
                                        "Dry run complete"
                                    } else {
                                        "Sync complete"
                                    };
                                    let msg = if this.backend == SyncBackend::BuiltIn {
                                        format!(
                                            "{mode} in {:.2}s — {} copied, {} updated, {} deleted, {} skipped ({})",
                                            summary.elapsed_secs,
                                            summary.copied,
                                            summary.updated,
                                            summary.deleted,
                                            summary.skipped,
                                            human_bytes(summary.bytes_transferred)
                                        )
                                    } else {
                                        format!("{mode} in {:.2}s", summary.elapsed_secs)
                                    };
                                    this.feedback = Some((msg, false));
                                }
                                SyncEvent::Cancelled => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.feedback = Some(("Sync cancelled.".into(), true));
                                }
                                SyncEvent::Error(err) => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.logs.push(format!("[ERROR] {err}"));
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
                    .timer(Duration::from_millis(45))
                    .await;
            }
        })
        .detach();

        cx.notify();
    }

    fn stop_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.logs.push("Stopping sync...".into());
            cx.notify();
        }
    }
}

impl Render for SyncPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let preview_opts = self.build_options(None, cx);
        let rsync_preview = format_rsync_command(&preview_opts);

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_4()
            .p_5()
            .child(panel_header(
                "Folder Sync",
                "Mirror or back up project folders with the built-in cross-platform sync engine or native rsync.",
                cx,
            ))
            // Engine + Paths card
            .child(
                section_card(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(section_title("Sync Engine & Folders", cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child({
                                        let b = Button::new("engine-builtin")
                                            .label("Built-In (Cross-Platform)")
                                            .small()
                                            .disabled(self.is_running)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.backend = SyncBackend::BuiltIn;
                                                this.persist_settings(cx);
                                                cx.notify();
                                            }));
                                        if self.backend == SyncBackend::BuiltIn {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    })
                                    .child({
                                        let b = Button::new("engine-rsync")
                                            .label("External rsync CLI")
                                            .small()
                                            .disabled(self.is_running)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.backend = SyncBackend::Rsync;
                                                this.persist_settings(cx);
                                                cx.notify();
                                            }));
                                        if self.backend == SyncBackend::Rsync {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        }
                                    }),
                            ),
                    )
                    // Source row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("pick-sync-src")
                                    .label("Source Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_folder(true, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if self.source_dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .truncate()
                                    .child(
                                        self.source_dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| "Select source directory...".into()),
                                    ),
                            )
                            .child(
                                Button::new("swap-sync-dirs")
                                    .icon(IconName::ArrowRightLeft)
                                    .tooltip("Swap source and target")
                                    .ghost()
                                    .small()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        std::mem::swap(&mut this.source_dir, &mut this.target_dir);
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Target row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new("pick-sync-dst")
                                    .label("Target Folder")
                                    .icon(IconName::Folder)
                                    .outline()
                                    .small()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_folder(false, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if self.target_dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .truncate()
                                    .child(
                                        self.target_dir
                                            .as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_else(|| "Select target directory...".into()),
                                    ),
                            ),
                    ),
            )
            // Options Card
            .child(
                section_card(cx)
                    .child(section_title("Options", cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_5()
                            .child(
                                Checkbox::new("sync-delete")
                                    .label("Delete files on target removed from source (--delete)")
                                    .checked(self.delete_extraneous)
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.delete_extraneous = *checked;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("sync-dry-run")
                                    .label("Dry run (preview only)")
                                    .checked(self.dry_run)
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.dry_run = *checked;
                                        cx.notify();
                                    })),
                            )
                            .when(self.backend == SyncBackend::BuiltIn, |el| {
                                el.child(
                                    Checkbox::new("sync-mtime")
                                        .label("Preserve timestamps")
                                        .checked(self.preserve_timestamps)
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.preserve_timestamps = *checked;
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(self.backend == SyncBackend::Rsync, |el| {
                                el.child(
                                    Checkbox::new("sync-mac-e")
                                        .label("Copy extended attributes (-E, macOS)")
                                        .checked(self.mac_extended_attrs)
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.mac_extended_attrs = *checked;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label("Exclude patterns (comma-separated)", cx))
                                    .child(Input::new(&self.exclude_input).small()),
                            )
                            .when(self.backend == SyncBackend::Rsync, |el| {
                                el.child(
                                    div()
                                        .w(px(210.))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("rsync binary path", cx))
                                        .child(Input::new(&self.rsync_path_input).small()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Extra rsync flags", cx))
                                        .child(Input::new(&self.extra_args_input).small()),
                                )
                            }),
                    )
                    .when(self.backend == SyncBackend::Rsync, |el| {
                        el.child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(format!("Command: {rsync_preview}")),
                        )
                    })
                    // Action buttons
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_1()
                            .child(
                                Button::new("sync-preview-btn")
                                    .label("Preview / Dry Run")
                                    .icon(IconName::FileSearch)
                                    .outline()
                                    .disabled(
                                        self.is_running
                                            || self.source_dir.is_none()
                                            || self.target_dir.is_none(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_sync(Some(true), cx);
                                    })),
                            )
                            .child(if self.is_running {
                                Button::new("sync-stop-btn")
                                    .label("Stop Sync")
                                    .icon(IconName::Square)
                                    .danger()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_sync(cx);
                                    }))
                            } else {
                                Button::new("sync-go-btn")
                                    .label(if self.dry_run {
                                        "Run Dry Preview"
                                    } else {
                                        "Start Sync"
                                    })
                                    .icon(IconName::Play)
                                    .primary()
                                    .disabled(
                                        self.source_dir.is_none() || self.target_dir.is_none(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_sync(None, cx);
                                    }))
                            })
                            .when_some(self.progress.clone(), |el, (done, total, item)| {
                                el.child(status_badge(
                                    format!("{done}/{total}  {item}"),
                                    BadgeKind::Info,
                                    cx,
                                ))
                            })
                            .child(
                                div().ml_auto().child(
                                    Button::new("clear-sync-log")
                                        .label("Clear Log")
                                        .ghost()
                                        .small()
                                        .disabled(self.logs.is_empty())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.logs.clear();
                                            cx.notify();
                                        })),
                                ),
                            ),
                    ),
            )
            // Live Output Console
            .child(
                section_card(cx)
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(section_title("Live Sync Output", cx))
                            .child(if self.is_running {
                                status_badge("Running", BadgeKind::Info, cx)
                            } else {
                                status_badge("Idle", BadgeKind::Neutral, cx)
                            }),
                    )
                    .child(log_console(
                        "sync-log-scroll",
                        &self.logs,
                        "Choose Source and Target folders, then run Preview or Start Sync.",
                        cx,
                    )),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
