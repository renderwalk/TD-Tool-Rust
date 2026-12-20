use std::collections::HashSet;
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
use td_core::project_builder::ProjectTemplate;
use td_core::project_os::{
    DiscoveredTemplateFile, ExrCompression, ProjectRecord, TextureFileFormat, TexturePattern,
    TextureTemplate, configure_blender_project_file, copy_template_file_into_project,
    generate_texture_file, now_display_timestamp, open_with_system, scan_project_files,
    scan_template_library,
};
use td_core::render_queue::RendererKind;

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectSubView {
    CreateProject,
    History,
    TemplatesAndTextures,
}

pub struct ProjectBuilderPanel {
    config: Arc<Mutex<AppConfig>>,
    sub_view: ProjectSubView,

    // Folder templates & tree editor
    templates: Vec<ProjectTemplate>,
    selected_template: usize,
    target_dir: Option<PathBuf>,
    selected_path: Vec<usize>,
    project_name_input: Entity<InputState>,
    folder_name_input: Entity<InputState>,
    template_name_input: Entity<InputState>,

    // Project OS: File-driven templates, textures, headless Blender, and history
    templates_dir: PathBuf,
    discovered_files: Vec<DiscoveredTemplateFile>,
    checked_template_files: HashSet<PathBuf>,
    texture_templates: Vec<TextureTemplate>,
    checked_textures: HashSet<String>,
    setup_blender_scene: bool,
    project_history: Vec<ProjectRecord>,

    // New programmatic texture template creator inputs
    tex_name_input: Entity<InputState>,
    tex_stem_input: Entity<InputState>,
    tex_width_input: Entity<InputState>,
    tex_height_input: Entity<InputState>,
    tex_subfolder_input: Entity<InputState>,
    tex_format: TextureFileFormat,
    tex_compression: ExrCompression,
    tex_pattern: TexturePattern,

    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectBuilderPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (
            templates,
            selected_template,
            target_dir,
            templates_dir,
            texture_templates,
            project_history,
        ) = {
            let guard = config.lock().unwrap();
            (
                guard.templates.clone(),
                guard.selected_template,
                guard.last_project_dir.clone(),
                guard.templates_dir.clone(),
                guard.texture_templates.clone(),
                guard.project_history.clone(),
            )
        };

        let discovered_files = scan_template_library(&templates_dir);

        let project_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("New project subfolder (e.g. Shot_010)")
        });
        let folder_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Folder name to add or rename...")
        });
        let template_name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("New folder template name...")
        });

        let tex_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Preset name (e.g. 4K Mask EXR)"));
        let tex_stem_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("filename_stem")
                .default_value("texture_base")
        });
        let tex_width_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("2048")
                .default_value("2048")
        });
        let tex_height_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("2048")
                .default_value("2048")
        });
        let tex_subfolder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Textures")
                .default_value("Textures")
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
            sub_view: ProjectSubView::CreateProject,
            templates,
            selected_template,
            target_dir,
            selected_path: Vec::new(),
            project_name_input,
            folder_name_input,
            template_name_input,
            templates_dir,
            discovered_files,
            checked_template_files: HashSet::new(),
            texture_templates,
            checked_textures: HashSet::new(),
            setup_blender_scene: false,
            project_history,
            tex_name_input,
            tex_stem_input,
            tex_width_input,
            tex_height_input,
            tex_subfolder_input,
            tex_format: TextureFileFormat::Exr,
            tex_compression: ExrCompression::Zip16,
            tex_pattern: TexturePattern::MidGray,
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

    fn persist_all(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.templates = self.templates.clone();
            cfg.selected_template = self.selected_template;
            cfg.last_project_dir = self.target_dir.clone();
            cfg.templates_dir = self.templates_dir.clone();
            cfg.texture_templates = self.texture_templates.clone();
            cfg.project_history = self.project_history.clone();
            let _ = save_config(&cfg);
        }
    }

    fn blender_hint(&self) -> Option<PathBuf> {
        self.config
            .lock()
            .ok()
            .and_then(|cfg| cfg.renderer_executables.get(&RendererKind::Blender).cloned())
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
                    this.persist_all();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn choose_templates_dir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Project File Templates Library Folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.templates_dir = dir;
                    this.discovered_files = scan_template_library(&this.templates_dir);
                    this.checked_template_files.clear();
                    this.persist_all();
                    this.feedback = Some((
                        format!("Found {} template file(s).", this.discovered_files.len()),
                        false,
                    ));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn track_existing_project(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add Existing Project Folder to History".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    let name = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| dir.display().to_string());
                    let files = scan_project_files(&dir);
                    this.record_project_history(ProjectRecord {
                        name: name.clone(),
                        root_dir: dir,
                        template_name: "Tracked".into(),
                        created_at: now_display_timestamp(),
                        files,
                    });
                    this.feedback = Some((format!("Added '{name}' to Project History."), false));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn record_project_history(&mut self, record: ProjectRecord) {
        self.project_history
            .retain(|r| r.root_dir != record.root_dir);
        self.project_history.insert(0, record);
        if self.project_history.len() > 50 {
            self.project_history.truncate(50);
        }
        self.persist_all();
    }

    fn remove_history_entry(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.project_history.len() {
            let removed = self.project_history.remove(idx);
            self.persist_all();
            self.feedback = Some((
                format!(
                    "Removed '{}' from UI history (files on disk were not modified).",
                    removed.name
                ),
                false,
            ));
            cx.notify();
        }
    }

    fn rescan_history_entry(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(rec) = self.project_history.get_mut(idx) {
            rec.files = scan_project_files(&rec.root_dir);
            let n = rec.files.len();
            let name = rec.name.clone();
            self.persist_all();
            self.feedback = Some((format!("Found {n} launchable project file(s) in '{name}'."), false));
            cx.notify();
        }
    }

    fn launch_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        match open_with_system(path) {
            Ok(()) => {
                self.feedback = Some((format!("Launched {}", path.display()), false));
            }
            Err(e) => {
                self.feedback = Some((e.to_string(), true));
            }
        }
        cx.notify();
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
        self.persist_all();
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
        self.persist_all();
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
        self.persist_all();
        self.feedback = Some((format!("Deleted template '{}'.", removed.name), false));
        cx.notify();
    }

    fn add_texture_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.tex_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a texture preset name first.".into(), true));
            cx.notify();
            return;
        }
        let stem = self.tex_stem_input.read(cx).value().trim().to_string();
        let width = self
            .tex_width_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(2048);
        let height = self
            .tex_height_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(2048);
        let subfolder = self.tex_subfolder_input.read(cx).value().trim().to_string();

        let tpl = TextureTemplate {
            name: name.clone(),
            filename_stem: if stem.is_empty() {
                "texture".into()
            } else {
                stem
            },
            format: self.tex_format,
            width: width.clamp(16, 16384),
            height: height.clamp(16, 16384),
            pattern: self.tex_pattern,
            exr_compression: self.tex_compression,
            target_subfolder: subfolder,
        };

        if let Some(ex) = self
            .texture_templates
            .iter_mut()
            .find(|t| t.name.eq_ignore_ascii_case(&name))
        {
            *ex = tpl;
        } else {
            self.texture_templates.push(tpl);
        }
        self.tex_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_all();
        self.feedback = Some((format!("Saved texture template '{name}'."), false));
        cx.notify();
    }

    fn create_project_on_disk(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.effective_target_dir(cx) else {
            self.feedback = Some(("Choose a project location first.".into(), true));
            cx.notify();
            return;
        };

        let project_name = target
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Project".into());

        // 1. Create folder hierarchy
        let report = match self.active_template().create_folders(&target) {
            Ok(r) => r,
            Err(e) => {
                self.feedback = Some((format!("Failed to create folders: {e}"), true));
                cx.notify();
                return;
            }
        };

        let mut extra_notes = Vec::new();
        let mut created_files = Vec::new();
        let mut had_error = false;

        // 2. Copy checked file-driven templates
        let mut blend_template_for_cli: Option<PathBuf> = None;
        for tpl_file in &self.discovered_files {
            if !self.checked_template_files.contains(&tpl_file.path) {
                continue;
            }
            if self.setup_blender_scene
                && tpl_file.extension.eq_ignore_ascii_case("blend")
                && blend_template_for_cli.is_none()
            {
                blend_template_for_cli = Some(tpl_file.path.clone());
                continue;
            }
            match copy_template_file_into_project(tpl_file, &target, &project_name) {
                Ok(dest) => created_files.push(dest),
                Err(e) => {
                    extra_notes.push(format!("Template copy error: {e}"));
                    had_error = true;
                }
            }
        }

        // 3. Headless Blender setup if checked
        if self.setup_blender_scene {
            match configure_blender_project_file(
                self.blender_hint().as_deref(),
                blend_template_for_cli.as_deref(),
                &target,
                &project_name,
            ) {
                Ok(blend_path) => {
                    created_files.push(blend_path);
                    extra_notes.push("Configured .blend via Blender CLI".into());
                }
                Err(e) => {
                    extra_notes.push(format!("Blender setup skipped: {e}"));
                    had_error = true;
                }
            }
        }

        // 4. Generate checked programmatic textures (EXR/PNG/TIFF/JPEG)
        let mut tex_count = 0usize;
        for tex in &self.texture_templates {
            if !self.checked_textures.contains(&tex.name) {
                continue;
            }
            match generate_texture_file(tex, &target) {
                Ok(_) => tex_count += 1,
                Err(e) => {
                    extra_notes.push(format!("Texture '{}' error: {e}", tex.name));
                    had_error = true;
                }
            }
        }
        if tex_count > 0 {
            extra_notes.push(format!("generated {tex_count} texture(s)"));
        }

        // 5. Record in persistent Project History
        let all_files = {
            let mut scanned = scan_project_files(&target);
            for f in created_files {
                if !scanned.contains(&f) {
                    scanned.push(f);
                }
            }
            scanned
        };
        let tpl_name = self.active_template().name.clone();
        self.record_project_history(ProjectRecord {
            name: project_name,
            root_dir: target.clone(),
            template_name: tpl_name,
            created_at: now_display_timestamp(),
            files: all_files,
        });

        let extra_str = if extra_notes.is_empty() {
            String::new()
        } else {
            format!(" · {}", extra_notes.join(", "))
        };
        self.feedback = Some((
            format!(
                "Created {} folder(s) in {} ({} existed){extra_str}",
                report.created.len(),
                target.display(),
                report.already_existed.len()
            ),
            had_error,
        ));
        cx.notify();
    }

    fn render_create_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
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
            .flex_1()
            .min_h_0()
            .gap_3()
            // Template selector & location bar
            .child(
                section_card(cx)
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(section_title("Folder Templates", cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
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
                                            .tooltip("Delete current folder template")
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
                                        this.persist_all();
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
                                            .w(px(175.))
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
                                    .w(px(250.))
                                    .child(Input::new(&self.project_name_input).small()),
                            ),
                    ),
            )
            // Main 2-column area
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
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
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
                    // Right: Starter Files/Textures Checklist + Preview + Create Button
                    .child(
                        section_card(cx)
                            .w(px(410.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Starter Files & Preview", cx))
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
                                    .id("project-right-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .gap_3()
                                    .overflow_y_scrollbar()
                                    // Starter files & textures checklist
                                    .child(
                                        div()
                                            .p_2()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(field_label("Project Files & Textures to Create", cx))
                                            .child(
                                                Checkbox::new("pb-blender-cli")
                                                    .label("Create & configure .blend via Blender CLI")
                                                    .checked(self.setup_blender_scene)
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.setup_blender_scene = *checked;
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .when(!self.discovered_files.is_empty(), |el| {
                                                el.child(field_label("From Templates Library:", cx))
                                                    .children(
                                                        self.discovered_files
                                                            .clone()
                                                            .into_iter()
                                                            .enumerate()
                                                            .map(|(i, f)| {
                                                                let checked = self
                                                                    .checked_template_files
                                                                    .contains(&f.path);
                                                                let p = f.path.clone();
                                                                Checkbox::new(("pb-tplfile", i))
                                                                    .label(format!(
                                                                        "{}  ->  {}/",
                                                                        f.display_name,
                                                                        if f.suggested_subfolder
                                                                            .is_empty()
                                                                        {
                                                                            "."
                                                                        } else {
                                                                            &f.suggested_subfolder
                                                                        }
                                                                    ))
                                                                    .checked(checked)
                                                                    .on_click(cx.listener(
                                                                        move |this, c: &bool, _, cx| {
                                                                            if *c {
                                                                                this.checked_template_files
                                                                                    .insert(p.clone());
                                                                            } else {
                                                                                this.checked_template_files
                                                                                    .remove(&p);
                                                                            }
                                                                            cx.notify();
                                                                        },
                                                                    ))
                                                            }),
                                                    )
                                            })
                                            .child(field_label("Programmatic Texture Templates:", cx))
                                            .children(
                                                self.texture_templates
                                                    .clone()
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(i, t)| {
                                                        let checked =
                                                            self.checked_textures.contains(&t.name);
                                                        let name = t.name.clone();
                                                        Checkbox::new(("pb-tex", i))
                                                            .label(format!(
                                                                "{} ({}x{})",
                                                                t.name, t.width, t.height
                                                            ))
                                                            .checked(checked)
                                                            .on_click(cx.listener(
                                                                move |this, c: &bool, _, cx| {
                                                                    if *c {
                                                                        this.checked_textures
                                                                            .insert(name.clone());
                                                                    } else {
                                                                        this.checked_textures
                                                                            .remove(&name);
                                                                    }
                                                                    cx.notify();
                                                                },
                                                            ))
                                                    }),
                                            ),
                                    )
                                    // Folder creation preview
                                    .child(
                                        div()
                                            .p_2()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(if let Some(dir) = &effective_dir {
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_color(theme.muted_foreground)
                                                            .pb_1()
                                                            .child(format!(
                                                                "Target: {}",
                                                                dir.display()
                                                            )),
                                                    )
                                                    .children(preview.iter().map(|item| {
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .py(px(1.))
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_family(
                                                                        theme
                                                                            .mono_font_family
                                                                            .clone(),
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
                                                                status_badge(
                                                                    "NEW",
                                                                    BadgeKind::Success,
                                                                    cx,
                                                                )
                                                            })
                                                    }))
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .p_2()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("Pick a base location above to preview folders, starter files, and textures.")
                                                    .into_any_element()
                                            }),
                                    ),
                            )
                            .child(
                                Button::new("create-folders-btn")
                                    .label("Create Project")
                                    .icon(IconName::FolderPlus)
                                    .primary()
                                    .disabled(effective_dir.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.create_project_on_disk(cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_history_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        section_card(cx)
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section_title(
                        &format!("Project History ({} tracked)", self.project_history.len()),
                        cx,
                    ))
                    .child(
                        Button::new("hist-add-existing")
                            .label("Track Existing Project Folder")
                            .icon(IconName::FolderPlus)
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.track_existing_project(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("proj-history-scroll")
                    .flex_1()
                    .min_h_0()
                    .rounded_md()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_y_scrollbar()
                    .child(if self.project_history.is_empty() {
                        div()
                            .p_5()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("No projects in history yet. Create a project or click 'Track Existing Project Folder' to launch project files directly into their apps.")
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .children(self.project_history.clone().into_iter().enumerate().map(
                                |(idx, rec)| {
                                    let root = rec.root_dir.clone();
                                    let exists = root.is_dir();
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .p_3()
                                        .border_b_1()
                                        .border_color(theme.table_row_border)
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(theme.foreground)
                                                                .child(rec.name.clone()),
                                                        )
                                                        .child(status_badge(
                                                            rec.template_name.clone(),
                                                            BadgeKind::Info,
                                                            cx,
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(theme.muted_foreground)
                                                                .child(rec.created_at.clone()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child({
                                                            let p = root.clone();
                                                            Button::new(("hist-open", idx))
                                                                .label("Open Folder")
                                                                .icon(IconName::FolderOpen)
                                                                .outline()
                                                                .xsmall()
                                                                .disabled(!exists)
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.launch_path(&p, cx);
                                                                    },
                                                                ))
                                                        })
                                                        .child(
                                                            Button::new(("hist-scan", idx))
                                                                .icon(IconName::RefreshCcw)
                                                                .tooltip("Rescan project files")
                                                                .ghost()
                                                                .xsmall()
                                                                .disabled(!exists)
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.rescan_history_entry(
                                                                            idx, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new(("hist-rm", idx))
                                                                .label("Remove")
                                                                .icon(IconName::X)
                                                                .tooltip("Remove from UI history only (does not delete files on disk)")
                                                                .ghost()
                                                                .xsmall()
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.remove_history_entry(
                                                                            idx, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(if exists {
                                                    theme.muted_foreground
                                                } else {
                                                    theme.danger
                                                })
                                                .child(if exists {
                                                    root.display().to_string()
                                                } else {
                                                    format!("{} (folder moved or missing)", root.display())
                                                }),
                                        )
                                        .when(!rec.files.is_empty(), |card| {
                                            card.child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(field_label("Launch:", cx))
                                                    .children(
                                                        rec.files.iter().enumerate().map(|(fi, f)| {
                                                            let fname = f
                                                                .file_name()
                                                                .map(|n| n.to_string_lossy().to_string())
                                                                .unwrap_or_else(|| {
                                                                    f.display().to_string()
                                                                });
                                                            let fpath = f.clone();
                                                            Button::new((
                                                                "hist-file",
                                                                idx * 1000 + fi,
                                                            ))
                                                            .label(fname)
                                                            .icon(IconName::ExternalLink)
                                                            .outline()
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.launch_path(&fpath, cx);
                                                                },
                                                            ))
                                                        }),
                                                    ),
                                            )
                                        })
                                },
                            ))
                            .into_any_element()
                    }),
            )
    }

    fn render_templates_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap_4()
            // Left: File-Driven Templates Library
            .child(
                section_card(cx)
                    .flex_1()
                    .min_h_0()
                    .child(section_title("File-Driven Template Library", cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Drop any .blend, .drp, .cv, .nk, .aep, or asset file into this folder—TD-Tool automatically populates the starter checklist from its filenames."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("tpldir-choose")
                                    .label("Choose Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose_templates_dir(cx);
                                    })),
                            )
                            .child(
                                Button::new("tpldir-open")
                                    .label("Open Folder")
                                    .icon(IconName::ExternalLink)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let _ = std::fs::create_dir_all(&this.templates_dir);
                                        let p = this.templates_dir.clone();
                                        this.launch_path(&p, cx);
                                    })),
                            )
                            .child(
                                Button::new("tpldir-rescan")
                                    .icon(IconName::RefreshCcw)
                                    .tooltip("Rescan Templates folder")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.discovered_files =
                                            scan_template_library(&this.templates_dir);
                                        this.feedback = Some((
                                            format!(
                                                "Found {} template file(s).",
                                                this.discovered_files.len()
                                            ),
                                            false,
                                        ));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(self.templates_dir.display().to_string()),
                    )
                    .child(
                        div()
                            .id("tpl-lib-scroll")
                            .flex_1()
                            .min_h_0()
                            .p_2()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .overflow_y_scrollbar()
                            .child(if self.discovered_files.is_empty() {
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("No template files found yet. Click 'Open Folder' and drop starter .blend, .drp, .cv, or .nk files inside.")
                                    .into_any_element()
                            } else {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .children(self.discovered_files.iter().map(|f| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .py(px(3.))
                                            .px_2()
                                            .border_b_1()
                                            .border_color(theme.table_row_border)
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.foreground)
                                                    .child(f.display_name.clone()),
                                            )
                                            .child(status_badge(
                                                if f.suggested_subfolder.is_empty() {
                                                    "Root".into()
                                                } else {
                                                    format!("-> {}/", f.suggested_subfolder)
                                                },
                                                BadgeKind::Neutral,
                                                cx,
                                            ))
                                    }))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Companion Blender addons included in repo under blender-addons/: td_tool_collect_assets.py & td_tool_dependency_check.py"),
                    ),
            )
            // Right: Programmatic Texture Templates Manager
            .child(
                section_card(cx)
                    .flex_1()
                    .min_h_0()
                    .child(section_title("Programmatic Texture Templates", cx))
                    .child(
                        div()
                            .id("tex-tpl-scroll")
                            .flex_1()
                            .min_h_0()
                            .p_2()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .overflow_y_scrollbar()
                            .child(
                                div().flex().flex_col().gap_1().children(
                                    self.texture_templates.clone().into_iter().enumerate().map(
                                        |(i, t)| {
                                            let detail = if t.format == TextureFileFormat::Exr {
                                                format!(
                                                    "{}x{} · EXR ({}) · {} · {}/{}",
                                                    t.width,
                                                    t.height,
                                                    t.exr_compression.label(),
                                                    t.pattern.label(),
                                                    t.target_subfolder,
                                                    t.filename_stem
                                                )
                                            } else {
                                                format!(
                                                    "{}x{} · {} · {} · {}/{}",
                                                    t.width,
                                                    t.height,
                                                    t.format.extension().to_uppercase(),
                                                    t.pattern.label(),
                                                    t.target_subfolder,
                                                    t.filename_stem
                                                )
                                            };
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .px_2()
                                                .py(px(5.))
                                                .border_b_1()
                                                .border_color(theme.table_row_border)
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .flex()
                                                        .flex_col()
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(theme.foreground)
                                                                .child(t.name),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(theme.muted_foreground)
                                                                .truncate()
                                                                .child(detail),
                                                        ),
                                                )
                                                .child(
                                                    Button::new(("del-tex", i))
                                                        .icon(IconName::Trash)
                                                        .ghost()
                                                        .xsmall()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if i < this.texture_templates.len() {
                                                                    let rm = this
                                                                        .texture_templates
                                                                        .remove(i);
                                                                    this.checked_textures
                                                                        .remove(&rm.name);
                                                                    this.persist_all();
                                                                    cx.notify();
                                                                }
                                                            },
                                                        )),
                                                )
                                        },
                                    ),
                                ),
                            ),
                    )
                    // Creator form
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(field_label("Define New Texture Template", cx))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Input::new(&self.tex_name_input).small()))
                                    .child(div().w(px(140.)).child(Input::new(&self.tex_stem_input).small())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(field_label("W:", cx))
                                    .child(div().w(px(72.)).child(Input::new(&self.tex_width_input).small()))
                                    .child(field_label("H:", cx))
                                    .child(div().w(px(72.)).child(Input::new(&self.tex_height_input).small()))
                                    .child(field_label("Folder:", cx))
                                    .child(div().flex_1().child(Input::new(&self.tex_subfolder_input).small())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(field_label("Format:", cx))
                                    .children(TextureFileFormat::ALL.into_iter().enumerate().map(
                                        |(i, f)| {
                                            let b = Button::new(("tex-fmt", i))
                                                .label(f.label())
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.tex_format = f;
                                                    cx.notify();
                                                }));
                                            if self.tex_format == f { b.primary() } else { b.outline() }
                                        },
                                    )),
                            )
                            .when(self.tex_format == TextureFileFormat::Exr, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .child(field_label("EXR Compression:", cx))
                                        .children(ExrCompression::ALL.into_iter().enumerate().map(
                                            |(i, c)| {
                                                let b = Button::new(("tex-comp", i))
                                                    .label(c.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.tex_compression = c;
                                                        cx.notify();
                                                    }));
                                                if self.tex_compression == c {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            },
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(field_label("Pattern:", cx))
                                    .children(TexturePattern::ALL.into_iter().enumerate().map(
                                        |(i, pat)| {
                                            let b = Button::new(("tex-pat", i))
                                                .label(pat.label())
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.tex_pattern = pat;
                                                    cx.notify();
                                                }));
                                            if self.tex_pattern == pat {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        },
                                    )),
                            )
                            .child(
                                Button::new("add-tex-tpl")
                                    .label("Save Texture Template")
                                    .icon(IconName::Save)
                                    .primary()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_texture_template(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

impl Render for ProjectBuilderPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let history_count = self.project_history.len();

        let body = match self.sub_view {
            ProjectSubView::CreateProject => self.render_create_view(cx).into_any_element(),
            ProjectSubView::History => self.render_history_view(cx).into_any_element(),
            ProjectSubView::TemplatesAndTextures => {
                self.render_templates_view(cx).into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            // Header + Project OS sub-view switcher
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .pb_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        panel_header("Project Builder", cx)
                            .pb_0()
                            .border_b_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child({
                                let b = Button::new("pb-tab-create")
                                    .label("New Project")
                                    .icon(IconName::FolderPlus)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_view = ProjectSubView::CreateProject;
                                        cx.notify();
                                    }));
                                if self.sub_view == ProjectSubView::CreateProject {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child({
                                let b = Button::new("pb-tab-history")
                                    .label(format!("History ({history_count})"))
                                    .icon(IconName::List)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_view = ProjectSubView::History;
                                        cx.notify();
                                    }));
                                if self.sub_view == ProjectSubView::History {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child({
                                let b = Button::new("pb-tab-templates")
                                    .label("Templates & Textures")
                                    .icon(IconName::Layers2)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.discovered_files =
                                            scan_template_library(&this.templates_dir);
                                        this.sub_view = ProjectSubView::TemplatesAndTextures;
                                        cx.notify();
                                    }));
                                if self.sub_view == ProjectSubView::TemplatesAndTextures {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            }),
                    ),
            )
            .child(body)
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
