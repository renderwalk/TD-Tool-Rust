use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::presets::RenamerPreset;
use td_core::renamer::{
    PlannedRename, RenameBatch, RenameConfig, RenameMode, RenameStatus, Separator, SortOrder,
    execute_rename, load_rename_undo_history, plan_rename, preview_example,
    save_rename_undo_history, undo_rename,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

pub struct RenamerPanel {
    config: Arc<Mutex<AppConfig>>,
    presets: Vec<RenamerPreset>,
    selected_preset: Option<String>,
    preset_name_input: Entity<InputState>,

    source_dir: Option<PathBuf>,
    dest_dir: Option<PathBuf>,
    copy_to_dest: bool,
    use_existing: bool,
    use_regex: bool,
    include_hidden: bool,
    separator: Separator,
    sort_order: SortOrder,

    // Sequential inputs
    new_name_input: Entity<InputState>,
    start_num_input: Entity<InputState>,
    step_input: Entity<InputState>,
    padding_input: Entity<InputState>,

    // Prefix / Suffix / Find-Replace inputs
    prefix_input: Entity<InputState>,
    suffix_input: Entity<InputState>,
    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,

    // Filter
    ext_filter_input: Entity<InputState>,

    // Computed preview & undo stack
    plan: Vec<PlannedRename>,
    plan_error: Option<String>,
    undo_stack: Vec<RenameBatch>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl RenamerPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let presets = config.lock().unwrap().presets.renamer.clone();
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Preset name..."));
        let new_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Base sequence name (e.g. shot010)")
                .default_value("shot010")
        });
        let start_num_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1")
                .default_value("1")
        });
        let step_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("1")
                .default_value("1")
        });
        let padding_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("4")
                .default_value("4")
        });
        let prefix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Prefix..."));
        let suffix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Suffix..."));
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find text or regex..."));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with..."));
        let ext_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter extensions (e.g. exr, png, jpg)")
        });

        let mut subs = Vec::new();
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
            &new_name_input,
            &start_num_input,
            &step_input,
            &padding_input,
            &prefix_input,
            &suffix_input,
            &find_input,
            &replace_input,
            &ext_filter_input,
        ] {
            subs.push(cx.subscribe(inp, |this, _, _: &InputEvent, cx| {
                this.refresh_plan(cx);
            }));
        }

        Self {
            config,
            presets,
            selected_preset: None,
            preset_name_input,
            source_dir: None,
            dest_dir: None,
            copy_to_dest: false,
            use_existing: false,
            use_regex: false,
            include_hidden: false,
            separator: Separator::Underscore,
            sort_order: SortOrder::NaturalAsc,
            new_name_input,
            start_num_input,
            step_input,
            padding_input,
            prefix_input,
            suffix_input,
            find_input,
            replace_input,
            ext_filter_input,
            plan: Vec::new(),
            plan_error: None,
            undo_stack: load_rename_undo_history(),
            feedback: None,
            _subscriptions: subs,
        }
    }

    fn persist_presets(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.presets.renamer = self.presets.clone();
            let _ = save_config(&cfg);
        }
    }

    fn apply_preset(
        &mut self,
        p: &RenamerPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_to_dest = p.copy_to_dest;
        self.use_existing = p.use_existing;
        self.use_regex = p.use_regex;
        self.include_hidden = p.include_hidden;
        self.separator = p.separator;
        self.sort_order = p.sort_order;
        let vals = [
            (&self.new_name_input, p.new_name.clone()),
            (&self.start_num_input, p.start_num.clone()),
            (&self.step_input, p.step.clone()),
            (&self.padding_input, p.padding.clone()),
            (&self.prefix_input, p.prefix.clone()),
            (&self.suffix_input, p.suffix.clone()),
            (&self.find_input, p.find.clone()),
            (&self.replace_input, p.replace.clone()),
            (&self.ext_filter_input, p.extension_filter.clone()),
        ];
        for (entity, val) in vals {
            entity.update(cx, |st, cx| st.set_value(val, window, cx));
        }
        self.selected_preset = Some(p.name.clone());
        self.feedback = Some((format!("Applied renamer preset '{}'.", p.name), false));
        self.refresh_plan(cx);
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a preset name first.".into(), true));
            cx.notify();
            return;
        }
        let preset = RenamerPreset {
            name: name.clone(),
            copy_to_dest: self.copy_to_dest,
            use_existing: self.use_existing,
            new_name: self.new_name_input.read(cx).value().to_string(),
            start_num: self.start_num_input.read(cx).value().to_string(),
            step: self.step_input.read(cx).value().to_string(),
            padding: self.padding_input.read(cx).value().to_string(),
            separator: self.separator,
            prefix: self.prefix_input.read(cx).value().to_string(),
            suffix: self.suffix_input.read(cx).value().to_string(),
            find: self.find_input.read(cx).value().to_string(),
            replace: self.replace_input.read(cx).value().to_string(),
            use_regex: self.use_regex,
            extension_filter: self.ext_filter_input.read(cx).value().to_string(),
            include_hidden: self.include_hidden,
            sort_order: self.sort_order,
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
        self.persist_presets();
        self.feedback = Some((format!("Saved renamer preset '{name}'."), false));
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset.take() else {
            return;
        };
        self.presets.retain(|p| p.name != name);
        self.persist_presets();
        self.feedback = Some((format!("Deleted renamer preset '{name}'."), false));
        cx.notify();
    }

    fn current_mode(&self, cx: &App) -> RenameMode {
        if self.use_existing {
            RenameMode::PrefixSuffix {
                prefix: self.prefix_input.read(cx).value().to_string(),
                suffix: self.suffix_input.read(cx).value().to_string(),
                find: self.find_input.read(cx).value().to_string(),
                replace: self.replace_input.read(cx).value().to_string(),
                use_regex: self.use_regex,
            }
        } else {
            let start_num = self
                .start_num_input
                .read(cx)
                .value()
                .trim()
                .parse::<i64>()
                .unwrap_or(1);
            let step = self
                .step_input
                .read(cx)
                .value()
                .trim()
                .parse::<i64>()
                .unwrap_or(1);
            let padding = self
                .padding_input
                .read(cx)
                .value()
                .trim()
                .parse::<usize>()
                .unwrap_or(4)
                .min(12);
            RenameMode::Sequential {
                new_name: self.new_name_input.read(cx).value().to_string(),
                start_num,
                step,
                padding,
                separator: self.separator,
            }
        }
    }

    fn current_config(&self, cx: &App) -> RenameConfig {
        RenameConfig {
            source_dir: self.source_dir.clone().unwrap_or_default(),
            copy_to_dest: self.copy_to_dest,
            dest_dir: self.dest_dir.clone(),
            mode: self.current_mode(cx),
            extension_filter: self.ext_filter_input.read(cx).value().to_string(),
            include_hidden: self.include_hidden,
            sort_order: self.sort_order,
        }
    }

    fn refresh_plan(&mut self, cx: &mut Context<Self>) {
        if self.source_dir.is_none() {
            self.plan.clear();
            self.plan_error = None;
            cx.notify();
            return;
        }
        let cfg = self.current_config(cx);
        match plan_rename(&cfg) {
            Ok(items) => {
                self.plan = items;
                self.plan_error = None;
            }
            Err(e) => {
                self.plan.clear();
                self.plan_error = Some(e.to_string());
            }
        }
        cx.notify();
    }

    fn pick_dir(&mut self, is_source: bool, cx: &mut Context<Self>) {
        let prompt = if is_source {
            "Choose Folder of Files to Rename"
        } else {
            "Choose Destination Folder"
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    if is_source {
                        this.source_dir = Some(dir);
                    } else {
                        this.dest_dir = Some(dir);
                    }
                    this.feedback = None;
                    this.refresh_plan(cx);
                });
            }
        })
        .detach();
    }

    fn run_rename(&mut self, cx: &mut Context<Self>) {
        let cfg = self.current_config(cx);
        match execute_rename(&cfg, &self.plan) {
            Ok(batch) => {
                let count = batch.ops.len();
                let verb = if batch.was_copy { "Copied" } else { "Renamed" };
                if count > 0 {
                    self.undo_stack.push(batch);
                    save_rename_undo_history(&self.undo_stack);
                }
                self.feedback = Some((format!("{verb} {count} file(s) successfully."), false));
                self.refresh_plan(cx);
            }
            Err(e) => {
                self.feedback = Some((format!("Rename failed: {e}"), true));
                cx.notify();
            }
        }
    }

    fn run_undo(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.undo_stack.pop() else {
            return;
        };
        let action = if batch.was_copy {
            "Removed copied files"
        } else {
            "Restored original filenames"
        };
        match undo_rename(&batch) {
            Ok(count) => {
                save_rename_undo_history(&self.undo_stack);
                self.feedback = Some((format!("Undo complete: {action} ({count} file(s))."), false));
                self.refresh_plan(cx);
            }
            Err(e) => {
                self.undo_stack.push(batch);
                self.feedback = Some((format!("Undo failed: {e}"), true));
                cx.notify();
            }
        }
    }
}

impl Render for RenamerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mode = self.current_mode(cx);
        let example = preview_example(&mode).unwrap_or_else(|e| format!("Error: {e}"));

        let ready_count = self
            .plan
            .iter()
            .filter(|p| p.status == RenameStatus::Ready)
            .count();
        let conflict_count = self
            .plan
            .iter()
            .filter(|p| matches!(p.status, RenameStatus::Conflict(_)))
            .count();
        let can_execute = ready_count > 0 && conflict_count == 0 && self.plan_error.is_none();

        div()
            .id("renamer-panel-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_4()
            .p_5()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(first) = paths.paths().first() {
                    let dir = if first.is_dir() {
                        first.clone()
                    } else {
                        first.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| first.clone())
                    };
                    this.source_dir = Some(dir);
                    this.feedback = None;
                    this.refresh_plan(cx);
                }
            }))
            .child(panel_header("Sequence Renamer", cx))
            // Saved Presets Strip
            .child(
                section_card(cx)
                    .py_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Presets:", cx))
                            .children(self.presets.clone().into_iter().enumerate().map(|(i, p)| {
                                let active = self.selected_preset.as_deref() == Some(&p.name);
                                let b = Button::new(("ren-preset", i))
                                    .label(p.name.clone())
                                    .xsmall()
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
                                        Button::new("ren-save-preset")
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
                                            Button::new("ren-del-preset")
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
                    ),
            )
            // Main 2-column layout
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left column: Configuration
                    .child(
                        div()
                            .id("renamer-config-col")
                            .w(px(400.))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .overflow_y_scrollbar()
                            // Folders card
                            .child(
                                section_card(cx)
                                    .child(section_title("Source & Destination (or drop a folder)", cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Button::new("ren-src")
                                                    .label("Source Folder")
                                                    .icon(IconName::FolderOpen)
                                                    .outline()
                                                    .small()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.pick_dir(true, cx);
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_xs()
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
                                                            .unwrap_or_else(|| {
                                                                "Drop or pick folder...".into()
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        Checkbox::new("ren-copy-check")
                                            .label("Copy files to destination instead of renaming in place")
                                            .checked(self.copy_to_dest)
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.copy_to_dest = *checked;
                                                this.refresh_plan(cx);
                                            })),
                                    )
                                    .when(self.copy_to_dest, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Button::new("ren-dst")
                                                        .label("Destination")
                                                        .icon(IconName::Folder)
                                                        .outline()
                                                        .small()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.pick_dir(false, cx);
                                                        })),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .text_xs()
                                                        .font_family(theme.mono_font_family.clone())
                                                        .text_color(if self.dest_dir.is_some() {
                                                            theme.foreground
                                                        } else {
                                                            theme.muted_foreground
                                                        })
                                                        .truncate()
                                                        .child(
                                                            self.dest_dir
                                                                .as_ref()
                                                                .map(|p| p.display().to_string())
                                                                .unwrap_or_else(|| {
                                                                    "Select destination folder..."
                                                                        .into()
                                                                }),
                                                        ),
                                                ),
                                        )
                                    }),
                            )
                            // Pattern card
                            .child(
                                section_card(cx)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(section_title("Naming Rule", cx))
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_1()
                                                    .child({
                                                        let b = Button::new("mode-seq")
                                                            .label("Sequential")
                                                            .xsmall()
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.use_existing = false;
                                                                this.refresh_plan(cx);
                                                            }));
                                                        if !self.use_existing {
                                                            b.primary()
                                                        } else {
                                                            b.outline()
                                                        }
                                                    })
                                                    .child({
                                                        let b = Button::new("mode-presuf")
                                                            .label("Existing Name")
                                                            .xsmall()
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.use_existing = true;
                                                                this.refresh_plan(cx);
                                                            }));
                                                        if self.use_existing {
                                                            b.primary()
                                                        } else {
                                                            b.outline()
                                                        }
                                                    }),
                                            ),
                                    )
                                    // Pattern fields
                                    .when(!self.use_existing, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("New Base Name", cx))
                                                .child(Input::new(&self.new_name_input).small()),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Start #", cx))
                                                        .child(Input::new(&self.start_num_input).small()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Step", cx))
                                                        .child(Input::new(&self.step_input).small()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Padding", cx))
                                                        .child(Input::new(&self.padding_input).small()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Separator", cx))
                                                .child(
                                                    div().flex().flex_wrap().gap_1().children(
                                                        Separator::ALL.into_iter().enumerate().map(
                                                            |(idx, sep)| {
                                                                let b = Button::new(("sep-btn", idx))
                                                                    .label(sep.label())
                                                                    .xsmall()
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.separator = sep;
                                                                            this.refresh_plan(cx);
                                                                        },
                                                                    ));
                                                                if self.separator == sep {
                                                                    b.primary()
                                                                } else {
                                                                    b.outline()
                                                                }
                                                            },
                                                        ),
                                                    ),
                                                ),
                                        )
                                    })
                                    .when(self.use_existing, |el| {
                                        el.child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Prefix", cx))
                                                        .child(Input::new(&self.prefix_input).small()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Suffix", cx))
                                                        .child(Input::new(&self.suffix_input).small()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Find", cx))
                                                        .child(Input::new(&self.find_input).small()),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(field_label("Replace", cx))
                                                        .child(Input::new(&self.replace_input).small()),
                                                ),
                                        )
                                        .child(
                                            Checkbox::new("ren-regex")
                                                .label("Use regular expression for Find / Replace")
                                                .checked(self.use_regex)
                                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                    this.use_regex = *checked;
                                                    this.refresh_plan(cx);
                                                })),
                                        )
                                    })
                                    // Sample transformation preview
                                    .child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("Example:"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.primary)
                                                    .child(format!("filename.exr  ->  {example}")),
                                            ),
                                    ),
                            )
                            // Filter & Sort card
                            .child(
                                section_card(cx)
                                    .child(section_title("Filter & Sort", cx))
                                    .child(Input::new(&self.ext_filter_input).small())
                                    .child(
                                        div().flex().flex_wrap().gap_1().children(
                                            SortOrder::ALL.into_iter().enumerate().map(|(i, ord)| {
                                                let b = Button::new(("sort-btn", i))
                                                    .label(ord.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.sort_order = ord;
                                                        this.refresh_plan(cx);
                                                    }));
                                                if self.sort_order == ord {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        Checkbox::new("ren-hidden")
                                            .label("Include hidden dotfiles")
                                            .checked(self.include_hidden)
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.include_hidden = *checked;
                                                this.refresh_plan(cx);
                                            })),
                                    ),
                            ),
                    )
                    // Right column: Dry-run preview table & actions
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
                                    .child(section_title("Dry-Run Preview", cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(status_badge(
                                                format!("{} files, {} ready", self.plan.len(), ready_count),
                                                BadgeKind::Info,
                                                cx,
                                            ))
                                            .when(conflict_count > 0, |el| {
                                                el.child(status_badge(
                                                    format!("{conflict_count} conflict(s)"),
                                                    BadgeKind::Danger,
                                                    cx,
                                                ))
                                            })
                                            .child(
                                                Button::new("ren-refresh")
                                                    .icon(IconName::RefreshCcw)
                                                    .tooltip("Rescan folder")
                                                    .ghost()
                                                    .small()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.refresh_plan(cx);
                                                    })),
                                            ),
                                    ),
                            )
                            // Table Header
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .px_3()
                                    .py(px(6.))
                                    .rounded_t_md()
                                    .bg(theme.table_head)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.table_head_foreground)
                                    .child(div().flex_1().child("Original Filename"))
                                    .child(div().flex_1().child("New Filename"))
                                    .child(div().w(px(90.)).child("Status")),
                            )
                            // Preview Rows
                            .child(
                                div()
                                    .id("renamer-preview-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_b_md()
                                    .bg(theme.background)
                                    .border_x_1()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(if let Some(err) = &self.plan_error {
                                        div()
                                            .p_4()
                                            .text_sm()
                                            .text_color(theme.danger)
                                            .child(err.clone())
                                            .into_any_element()
                                    } else if self.plan.is_empty() {
                                        div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Select or drop a folder to preview the exact before/after filenames.")
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .children(self.plan.iter().enumerate().map(|(i, item)| {
                                                let row_bg = if i % 2 == 1 {
                                                    theme.table_even
                                                } else {
                                                    gpui_kit::transparent_black()
                                                };
                                                let badge = match &item.status {
                                                    RenameStatus::Ready => {
                                                        status_badge("Ready", BadgeKind::Success, cx)
                                                    }
                                                    RenameStatus::Unchanged => {
                                                        status_badge("Same", BadgeKind::Neutral, cx)
                                                    }
                                                    RenameStatus::Conflict(_) => {
                                                        status_badge("Conflict", BadgeKind::Danger, cx)
                                                    }
                                                };
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_3()
                                                    .px_3()
                                                    .py(px(5.))
                                                    .bg(row_bg)
                                                    .border_b_1()
                                                    .border_color(theme.table_row_border)
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .truncate()
                                                            .text_color(theme.muted_foreground)
                                                            .child(item.original_name.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .truncate()
                                                            .text_color(theme.foreground)
                                                            .child(item.new_name.clone()),
                                                    )
                                                    .child(div().w(px(90.)).child(badge))
                                            }))
                                            .into_any_element()
                                    }),
                            )
                            // Execute & Undo Footer
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .pt_1()
                                    .child(
                                        Button::new("ren-undo-btn")
                                            .label(format!(
                                                "Undo Last Batch ({})",
                                                self.undo_stack.len()
                                            ))
                                            .icon(IconName::Undo)
                                            .outline()
                                            .disabled(self.undo_stack.is_empty())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.run_undo(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("ren-go-btn")
                                            .label(if self.copy_to_dest {
                                                format!("Copy & Rename {ready_count} File(s)")
                                            } else {
                                                format!("Rename {ready_count} File(s)")
                                            })
                                            .icon(IconName::Check)
                                            .primary()
                                            .disabled(!can_execute)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.run_rename(cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
