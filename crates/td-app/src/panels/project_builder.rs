use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::project_builder::{ProjectTemplate, parse_legacy_xml};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

pub struct ProjectBuilderPanel {
    config: Arc<Mutex<AppConfig>>,
    templates: Vec<ProjectTemplate>,
    selected_template: usize,
    target_dir: Option<PathBuf>,
    selected_path: Vec<usize>, // Empty = root selected
    project_name_input: Entity<InputState>,
    folder_name_input: Entity<InputState>,
    template_name_input: Entity<InputState>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectBuilderPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (templates, selected_template, target_dir) = {
            let guard = config.lock().unwrap();
            (
                guard.templates.clone(),
                guard.selected_template,
                guard.last_project_dir.clone(),
            )
        };

        let project_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional new project subfolder (e.g. Shot_010)")
        });
        let folder_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Folder name to add or rename...")
        });
        let template_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("New template name...")
        });

        let sub1 = cx.subscribe(&project_name_input, |_, _, _: &InputEvent, cx| {
            cx.notify();
        });
        let sub2 = cx.subscribe_in(
            &folder_name_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_folder_from_input(window, cx);
                }
            },
        );

        Self {
            config,
            templates,
            selected_template,
            target_dir,
            selected_path: Vec::new(),
            project_name_input,
            folder_name_input,
            template_name_input,
            feedback: None,
            _subscriptions: vec![sub1, sub2],
        }
    }

    fn active_template(&self) -> &ProjectTemplate {
        &self.templates[self.selected_template]
    }

    fn active_template_mut(&mut self) -> &mut ProjectTemplate {
        &mut self.templates[self.selected_template]
    }

    fn effective_target_dir(&self, cx: &App) -> Option<PathBuf> {
        let base = self.target_dir.as_ref()?;
        let sub = self.project_name_input.read(cx).value();
        let trimmed = sub.trim();
        if trimmed.is_empty() {
            Some(base.clone())
        } else {
            Some(base.join(trimmed))
        }
    }

    fn persist_templates(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.templates = self.templates.clone();
            cfg.selected_template = self.selected_template;
            cfg.last_project_dir = self.target_dir.clone();
            let _ = save_config(&cfg);
        }
    }

    fn choose_target_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Project Location".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.target_dir = Some(dir);
                    this.feedback = None;
                    this.persist_templates();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn import_legacy_xml(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Legacy user_paths.xml".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let res = std::fs::read_to_string(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|txt| parse_legacy_xml(&txt).map_err(|e| e.to_string()));
                let _ = this.update(cx, |this, cx| {
                    match res {
                        Ok(folders) => {
                            let name = path
                                .file_stem()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_else(|| "Imported XML".into());
                            this.templates.push(ProjectTemplate {
                                name: format!("Imported: {name}"),
                                description: format!("Imported from {}", path.display()),
                                folders,
                            });
                            this.selected_template = this.templates.len() - 1;
                            this.selected_path.clear();
                            this.persist_templates();
                            this.feedback =
                                Some(("Imported legacy XML template successfully.".into(), false));
                        }
                        Err(e) => {
                            this.feedback = Some((format!("XML import failed: {e}"), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn add_folder_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.folder_name_input.read(cx).value().to_string();
        let parent = self.selected_path.clone();
        match self.active_template_mut().add_folder(&parent, &name) {
            Ok(new_path) => {
                self.selected_path = new_path;
                self.folder_name_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.feedback = None;
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
                cx.notify();
            }
        }
    }

    fn add_root_folder_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.folder_name_input.read(cx).value().to_string();
        match self.active_template_mut().add_folder(&[], &name) {
            Ok(new_path) => {
                self.selected_path = new_path;
                self.folder_name_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.feedback = None;
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
                cx.notify();
            }
        }
    }

    fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_path.is_empty() {
            self.feedback = Some(("Select a folder in the tree to rename.".into(), true));
            cx.notify();
            return;
        }
        let name = self.folder_name_input.read(cx).value().to_string();
        let path = self.selected_path.clone();
        match self.active_template_mut().rename_folder(&path, &name) {
            Ok(()) => {
                self.folder_name_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.feedback = Some(("Folder renamed.".into(), false));
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
                cx.notify();
            }
        }
    }

    fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let path = self.selected_path.clone();
        match self.active_template_mut().remove_folder(&path) {
            Ok(()) => {
                self.selected_path.pop();
                self.feedback = None;
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
                cx.notify();
            }
        }
    }

    fn sort_tree(&mut self, cx: &mut Context<Self>) {
        self.active_template_mut().sort_alphabetically();
        self.selected_path.clear();
        self.feedback = Some(("Sorted folder tree alphabetically.".into(), false));
        cx.notify();
    }

    fn save_as_default(&mut self, cx: &mut Context<Self>) {
        self.persist_templates();
        self.feedback = Some((
            format!(
                "Saved template '{}' to persistent settings.",
                self.active_template().name
            ),
            false,
        ));
        cx.notify();
    }

    fn duplicate_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw_name = self.template_name_input.read(cx).value().to_string();
        let name = if raw_name.trim().is_empty() {
            format!("{} (Copy)", self.active_template().name)
        } else {
            raw_name.trim().to_string()
        };
        let mut copy = self.active_template().clone();
        copy.name = name.clone();
        copy.description = "Custom user template".into();
        self.templates.push(copy);
        self.selected_template = self.templates.len() - 1;
        self.selected_path.clear();
        self.template_name_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.persist_templates();
        self.feedback = Some((format!("Created custom template '{name}'."), false));
        cx.notify();
    }

    fn delete_active_template(&mut self, cx: &mut Context<Self>) {
        if self.templates.len() <= 1 {
            self.feedback = Some(("Cannot delete the last remaining template.".into(), true));
            cx.notify();
            return;
        }
        let removed = self.templates.remove(self.selected_template);
        if self.selected_template >= self.templates.len() {
            self.selected_template = self.templates.len() - 1;
        }
        self.selected_path.clear();
        self.persist_templates();
        self.feedback = Some((format!("Deleted template '{}'.", removed.name), false));
        cx.notify();
    }

    fn create_folders_on_disk(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.effective_target_dir(cx) else {
            self.feedback = Some(("Choose a project location first.".into(), true));
            cx.notify();
            return;
        };
        match self.active_template().create_folders(&target) {
            Ok(report) => {
                self.feedback = Some((
                    format!(
                        "Created {} folder(s) in {} ({} already existed).",
                        report.created.len(),
                        target.display(),
                        report.already_existed.len()
                    ),
                    false,
                ));
            }
            Err(e) => {
                self.feedback = Some((format!("Failed to create folders: {e}"), true));
            }
        }
        cx.notify();
    }
}

impl Render for ProjectBuilderPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rows = self.active_template().flatten_for_ui();
        let effective_dir = self.effective_target_dir(cx);
        let preview = effective_dir
            .as_ref()
            .map(|d| self.active_template().preview_creation(d))
            .unwrap_or_default();
        let existing_count = preview.iter().filter(|p| p.already_exists).count();
        let new_count = preview.len().saturating_sub(existing_count);

        let root_label = effective_dir
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.active_template().name.clone());

        let selected_label = if self.selected_path.is_empty() {
            "Root".to_string()
        } else {
            self.active_template()
                .get_node(&self.selected_path)
                .map(|n| n.name.clone())
                .unwrap_or_else(|| "Root".to_string())
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_4()
            .p_5()
            .child(panel_header(
                "Project Builder",
                "Scaffold standardized directory trees from reusable templates or legacy XML.",
                cx,
            ))
            // Template selector & actions bar
            .child(
                section_card(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(section_title("Templates", cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("import-xml")
                                            .label("Import XML")
                                            .icon(IconName::CodeXml)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.import_legacy_xml(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("save-defaults")
                                            .label("Save Defaults")
                                            .icon(IconName::Save)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.save_as_default(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("delete-tpl")
                                            .icon(IconName::Trash)
                                            .tooltip("Delete current template")
                                            .ghost()
                                            .small()
                                            .disabled(self.templates.len() <= 1)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.delete_active_template(cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(self.templates.iter().enumerate().map(|(idx, tpl)| {
                                let is_active = idx == self.selected_template;
                                let btn = Button::new(("tpl-btn", idx))
                                    .label(tpl.name.clone())
                                    .small()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected_template = idx;
                                        this.selected_path.clear();
                                        this.feedback = None;
                                        this.persist_templates();
                                        cx.notify();
                                    }));
                                if is_active { btn.primary() } else { btn.outline() }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .ml_auto()
                                    .child(
                                        div()
                                            .w(px(180.))
                                            .child(Input::new(&self.template_name_input).small()),
                                    )
                                    .child(
                                        Button::new("new-tpl")
                                            .label("Clone As New")
                                            .icon(IconName::Plus)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.duplicate_template(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_1()
                            .child(
                                Button::new("choose-proj-dir")
                                    .label("Choose Location")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose_target_dir(cx);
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
                                            .unwrap_or_else(|| "No project folder selected yet".into()),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(260.))
                                    .child(Input::new(&self.project_name_input).small()),
                            ),
                    ),
            )
            // Main 2-column area: Left Tree Editor, Right Preview & Create
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Folder Tree Editor
                    .child(
                        section_card(cx)
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Folder Hierarchy", cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(status_badge(
                                                format!("Selected: {selected_label}"),
                                                BadgeKind::Info,
                                                cx,
                                            ))
                                            .child(
                                                Button::new("sort-tree")
                                                    .label("Sort A-Z")
                                                    .icon(IconName::ArrowDownAZ)
                                                    .ghost()
                                                    .small()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.sort_tree(cx);
                                                    })),
                                            ),
                                    ),
                            )
                            // Tree list
                            .child(
                                div()
                                    .id("project-tree-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .p_2()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            // Root row
                                            .child({
                                                let root_selected = self.selected_path.is_empty();
                                                div()
                                                    .id("tree-root")
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .px_2()
                                                    .py_1()
                                                    .rounded_sm()
                                                    .cursor_pointer()
                                                    .bg(if root_selected {
                                                        theme.list_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| s.bg(theme.list_hover))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.selected_path.clear();
                                                        cx.notify();
                                                    }))
                                                    .child(IconName::FolderOpen)
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(theme.foreground)
                                                            .child(format!("{root_label}/")),
                                                    )
                                            })
                                            .children(rows.into_iter().enumerate().map(|(i, row)| {
                                                let is_sel = self.selected_path == row.path;
                                                let row_path = row.path.clone();
                                                let indent = px((row.depth as f32 + 1.0) * 18.0);
                                                div()
                                                    .id(("tree-row", i))
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .pl(indent)
                                                    .pr_2()
                                                    .py(px(5.))
                                                    .rounded_sm()
                                                    .cursor_pointer()
                                                    .bg(if is_sel {
                                                        theme.list_active
                                                    } else {
                                                        gpui_kit::transparent_black()
                                                    })
                                                    .hover(|s| s.bg(theme.list_hover))
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        this.selected_path = row_path.clone();
                                                        if let Some(node) =
                                                            this.active_template().get_node(&row_path)
                                                        {
                                                            let name = node.name.clone();
                                                            this.folder_name_input.update(
                                                                cx,
                                                                |state, cx| {
                                                                    state.set_value(name, window, cx)
                                                                },
                                                            );
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child(if row.has_children {
                                                        IconName::FolderOpen
                                                    } else {
                                                        IconName::Folder
                                                    })
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .text_color(theme.foreground)
                                                            .child(row.name),
                                                    )
                                            })),
                                    ),
                            )
                            // Edit controls
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(field_label(
                                        "Folder name (Enter adds child under selected node)",
                                        cx,
                                    ))
                                    .child(Input::new(&self.folder_name_input).small())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(
                                                Button::new("add-child")
                                                    .label("Add Subfolder")
                                                    .icon(IconName::FolderPlus)
                                                    .outline()
                                                    .small()
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.add_folder_from_input(window, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("add-root")
                                                    .label("Add Top-Level")
                                                    .icon(IconName::Plus)
                                                    .outline()
                                                    .small()
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.add_root_folder_from_input(window, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("rename-node")
                                                    .label("Rename")
                                                    .icon(IconName::Pencil)
                                                    .outline()
                                                    .small()
                                                    .disabled(self.selected_path.is_empty())
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.rename_selected(window, cx);
                                                    })),
                                            )
                                            .child(
                                                Button::new("remove-node")
                                                    .label("Remove")
                                                    .icon(IconName::Trash)
                                                    .danger()
                                                    .small()
                                                    .disabled(self.selected_path.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.remove_selected(cx);
                                                    })),
                                            ),
                                    ),
                            ),
                    )
                    // Right: Creation Preview & Execute
                    .child(
                        section_card(cx)
                            .w(px(370.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Creation Preview", cx))
                                    .child(if effective_dir.is_some() {
                                        status_badge(
                                            format!("{new_count} new, {existing_count} existing"),
                                            if existing_count > 0 {
                                                BadgeKind::Warning
                                            } else {
                                                BadgeKind::Success
                                            },
                                            cx,
                                        )
                                    } else {
                                        status_badge("Pick a location", BadgeKind::Neutral, cx)
                                    }),
                            )
                            .child(
                                div()
                                    .id("project-preview-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .p_2()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(if let Some(dir) = &effective_dir {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.muted_foreground)
                                                    .pb_1()
                                                    .child(format!("Target: {}", dir.display())),
                                            )
                                            .children(preview.iter().map(|item| {
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .py(px(2.))
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_color(theme.foreground)
                                                            .truncate()
                                                            .child(
                                                                item.relative_path
                                                                    .display()
                                                                    .to_string(),
                                                            ),
                                                    )
                                                    .child(if item.already_exists {
                                                        status_badge(
                                                            "EXISTS",
                                                            BadgeKind::Warning,
                                                            cx,
                                                        )
                                                    } else {
                                                        status_badge("NEW", BadgeKind::Success, cx)
                                                    })
                                            }))
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .p_2()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("1. Select or customize a folder template on the left.")
                                            .child("2. Click 'Choose Location' to pick your base directory (and optionally enter a new project subfolder name).")
                                            .child("3. Review which directories are new vs existing, then click 'Create Folders'.")
                                            .child("Tip: Click 'Save Defaults' to persist your templates across launches, or 'Import XML' to load an old user_paths.xml.")
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                Button::new("create-folders-btn")
                                    .label("Create Project Folders")
                                    .icon(IconName::FolderPlus)
                                    .primary()
                                    .disabled(effective_dir.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.create_folders_on_disk(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
