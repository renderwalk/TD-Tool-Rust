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
use td_core::presets::SyncPreset;
use td_core::sync::{
    SyncBackend, SyncEvent, SyncOptions, SyncRecoveryBatch, TransferReport, export_transfer_report,
    format_rsync_command, human_bytes, load_sync_recovery_history, restore_sync_recovery_batch,
    run_sync, save_sync_recovery_history,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

pub struct SyncPanel {
    config: Arc<Mutex<AppConfig>>,
    source_dir: Option<PathBuf>,
    target_dir: Option<PathBuf>,
    extra_targets: Vec<PathBuf>,
    backend: SyncBackend,
    delete_extraneous: bool,
    dry_run: bool,
    preserve_timestamps: bool,
    mac_extended_attrs: bool,
    verify_checksums: bool,
    resume_partial: bool,
    recoverable_delete: bool,
    rsync_path_input: Entity<InputState>,
    extra_args_input: Entity<InputState>,
    exclude_input: Entity<InputState>,
    presets: Vec<SyncPreset>,
    selected_preset: Option<String>,
    preset_name_input: Entity<InputState>,
    last_report: Option<TransferReport>,
    recovery_history: Vec<SyncRecoveryBatch>,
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
        let (rsync_path, use_rsync, presets) = {
            let guard = config.lock().unwrap();
            (
                guard.rsync_path.clone(),
                guard.sync_use_rsync,
                guard.presets.sync.clone(),
            )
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
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Sync preset name..."));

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
        let sub4 = cx.subscribe_in(
            &preset_name_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_preset(window, cx);
                }
            },
        );

        Self {
            config,
            source_dir: None,
            target_dir: None,
            extra_targets: Vec::new(),
            backend: if use_rsync {
                SyncBackend::Rsync
            } else {
                SyncBackend::BuiltIn
            },
            delete_extraneous: false,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            verify_checksums: true,
            resume_partial: true,
            recoverable_delete: true,
            rsync_path_input,
            extra_args_input,
            exclude_input,
            presets,
            selected_preset: None,
            preset_name_input,
            last_report: None,
            recovery_history: load_sync_recovery_history(),
            is_running: false,
            cancel_flag: None,
            progress: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: vec![sub1, sub2, sub3, sub4],
        }
    }

    fn persist_settings(&self, cx: &App) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.rsync_path = self.rsync_path_input.read(cx).value().to_string();
            cfg.sync_use_rsync = self.backend == SyncBackend::Rsync;
            cfg.presets.sync = self.presets.clone();
            let _ = save_config(&cfg);
        }
    }

    fn apply_preset(&mut self, preset: &SyncPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.backend = preset.backend();
        self.delete_extraneous = preset.delete_extraneous;
        self.dry_run = preset.dry_run;
        self.preserve_timestamps = preset.preserve_timestamps;
        self.mac_extended_attrs = preset.mac_extended_attrs;
        self.verify_checksums = preset.verify_checksums;
        self.resume_partial = preset.resume_partial;
        self.recoverable_delete = preset.recoverable_delete;
        let excl = preset.exclude_patterns.clone();
        let extra = preset.extra_rsync_args.clone();
        let name = preset.name.clone();
        self.exclude_input
            .update(cx, |st, cx| st.set_value(excl, window, cx));
        self.extra_args_input
            .update(cx, |st, cx| st.set_value(extra, window, cx));
        self.selected_preset = Some(name.clone());
        self.feedback = Some((format!("Applied sync preset '{name}'."), false));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a preset name first.".into(), true));
            cx.notify();
            return;
        }
        let preset = SyncPreset {
            name: name.clone(),
            use_rsync: self.backend == SyncBackend::Rsync,
            delete_extraneous: self.delete_extraneous,
            dry_run: self.dry_run,
            preserve_timestamps: self.preserve_timestamps,
            mac_extended_attrs: self.mac_extended_attrs,
            verify_checksums: self.verify_checksums,
            resume_partial: self.resume_partial,
            recoverable_delete: self.recoverable_delete,
            exclude_patterns: self.exclude_input.read(cx).value().to_string(),
            extra_rsync_args: self.extra_args_input.read(cx).value().to_string(),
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
        self.persist_settings(cx);
        self.feedback = Some((format!("Saved sync preset '{name}'."), false));
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset.take() else {
            return;
        };
        self.presets.retain(|p| p.name != name);
        self.persist_settings(cx);
        self.feedback = Some((format!("Deleted sync preset '{name}'."), false));
        cx.notify();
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
            extra_targets: self.extra_targets.clone(),
            backend: self.backend,
            delete_extraneous: self.delete_extraneous,
            dry_run: force_dry_run.unwrap_or(self.dry_run),
            preserve_timestamps: self.preserve_timestamps,
            mac_extended_attrs: self.mac_extended_attrs,
            verify_checksums: self.verify_checksums,
            resume_partial: self.resume_partial,
            recoverable_delete: self.recoverable_delete,
            rsync_path: self.rsync_path_input.read(cx).value().to_string(),
            extra_rsync_args: self.extra_args_input.read(cx).value().to_string(),
            exclude_patterns: excludes,
        }
    }

    fn pick_extra_target(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add Simultaneous Destination Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    if !this.extra_targets.contains(&dir)
                        && this.target_dir.as_ref() != Some(&dir)
                    {
                        this.extra_targets.push(dir);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn export_last_report(&mut self, ext: &'static str, cx: &mut Context<Self>) {
        let Some(report) = self.last_report.clone() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Folder to Save Transfer Report".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
                let out_path = dir.join(format!("transfer_report_{stamp}.{ext}"));
                let res = export_transfer_report(&report, &out_path);
                let _ = this.update(cx, |this, cx| {
                    match res {
                        Ok(()) => {
                            this.feedback = Some((
                                format!("Exported transfer report to {}", out_path.display()),
                                false,
                            ));
                        }
                        Err(e) => {
                            this.feedback =
                                Some((format!("Failed to export report: {e}"), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn restore_last_recovery(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.recovery_history.pop() else {
            return;
        };
        match restore_sync_recovery_batch(&batch) {
            Ok(n) => {
                save_sync_recovery_history(&self.recovery_history);
                self.feedback = Some((
                    format!(
                        "Restored {n} quarantined file(s) from recovery batch ({}).",
                        batch.timestamp
                    ),
                    false,
                ));
            }
            Err(e) => {
                self.recovery_history.push(batch);
                self.feedback = Some((format!("Restore failed: {e}"), true));
            }
        }
        cx.notify();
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
                                    this.last_report = Some(summary.report.clone());
                                    if let Some(batch) = summary.recovery_batch {
                                        this.recovery_history.push(batch);
                                    }
                                    let mode = if summary.dry_run {
                                        "Dry run complete"
                                    } else {
                                        "Sync complete"
                                    };
                                    let msg = if this.backend == SyncBackend::BuiltIn {
                                        format!(
                                            "{mode} in {:.2}s — {} copied, {} updated, {} deleted, {} skipped, {} XXH3 verified ({}, {:.1} MB/s)",
                                            summary.elapsed_secs,
                                            summary.copied,
                                            summary.updated,
                                            summary.deleted,
                                            summary.skipped,
                                            summary.verified_count,
                                            human_bytes(summary.bytes_transferred),
                                            summary.report.throughput_mb_s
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
            .child(panel_header("Folder Sync & Transfer Integrity", cx))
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
                            )
                            .when(self.backend == SyncBackend::BuiltIn, |row| {
                                row.child(
                                    Button::new("add-extra-dst")
                                        .label("+ Extra Dest")
                                        .icon(IconName::Plus)
                                        .outline()
                                        .xsmall()
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pick_extra_target(cx);
                                        })),
                                )
                            }),
                    )
                    // Simultaneous Multi-Destination Chips
                    .when(!self.extra_targets.is_empty(), |card| {
                        card.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(field_label("Simultaneous Mirrors:", cx))
                                .children(self.extra_targets.clone().into_iter().enumerate().map(
                                    |(i, dest)| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded_sm()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.foreground)
                                                    .child(dest.display().to_string()),
                                            )
                                            .child(
                                                Button::new(("rm-extra-dst", i))
                                                    .icon(IconName::X)
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.is_running)
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if i < this.extra_targets.len() {
                                                            this.extra_targets.remove(i);
                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                    },
                                )),
                        )
                    }),
            )
            // Options Card
            .child(
                section_card(cx)
                    // Saved Presets Bar
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Presets:", cx))
                            .children(self.presets.clone().into_iter().enumerate().map(|(i, p)| {
                                let active = self.selected_preset.as_deref() == Some(&p.name);
                                let b = Button::new(("sync-preset", i))
                                    .label(p.name.clone())
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.apply_preset(&p, window, cx);
                                    }));
                                if active { b.primary() } else { b.outline() }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .ml_auto()
                                    .child(
                                        div()
                                            .w(px(150.))
                                            .child(Input::new(&self.preset_name_input).small()),
                                    )
                                    .child(
                                        Button::new("sync-save-preset")
                                            .label("Save")
                                            .icon(IconName::Save)
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_preset(window, cx);
                                            })),
                                    )
                                    .when(self.selected_preset.is_some(), |el| {
                                        el.child(
                                            Button::new("sync-del-preset")
                                                .icon(IconName::Trash)
                                                .tooltip("Delete selected preset")
                                                .ghost()
                                                .xsmall()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.delete_selected_preset(cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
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
                                    Checkbox::new("sync-xxh3")
                                        .label("Verify XXH3 checksums")
                                        .checked(self.verify_checksums)
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.verify_checksums = *checked;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Checkbox::new("sync-resume")
                                        .label("Resume partial transfers (.tdpart)")
                                        .checked(self.resume_partial)
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.resume_partial = *checked;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Checkbox::new("sync-recover")
                                        .label("Quarantine deleted/overwritten (recoverable)")
                                        .checked(self.recoverable_delete)
                                        .disabled(self.is_running)
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.recoverable_delete = *checked;
                                            cx.notify();
                                        })),
                                )
                                .child(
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
                                div()
                                    .ml_auto()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .when(self.last_report.is_some(), |el| {
                                        el.child(
                                            Button::new("export-rep-md")
                                                .label("Export Report (.md)")
                                                .icon(IconName::Save)
                                                .outline()
                                                .xsmall()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.export_last_report("md", cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("export-rep-csv")
                                                .label("CSV")
                                                .outline()
                                                .xsmall()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.export_last_report("csv", cx);
                                                })),
                                        )
                                    })
                                    .when(!self.recovery_history.is_empty(), |el| {
                                        el.child(
                                            Button::new("restore-sync-recovery")
                                                .label(format!(
                                                    "Restore Quarantine ({})",
                                                    self.recovery_history.len()
                                                ))
                                                .icon(IconName::Undo)
                                                .outline()
                                                .xsmall()
                                                .disabled(self.is_running)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.restore_last_recovery(cx);
                                                })),
                                        )
                                    })
                                    .child(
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
