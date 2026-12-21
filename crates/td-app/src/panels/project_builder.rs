use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::project_builder::ProjectTemplate;
use td_core::project_os::{
    DiscoveredTemplateFile, ExrCompression, FileEntryProperties, ProjectRecord, ProjectTreeEntry,
    TextureFileFormat, TexturePattern, TextureTemplate, build_project_file_tree,
    configure_blender_file_in_dir, configure_blender_project_file, copy_template_file_into_project,
    copy_template_file_to_dir, create_project_subfolder, delete_project_entry,
    generate_texture_file, generate_texture_in_dir, inspect_entry_properties,
    is_media_viewer_compatible, list_project_subfolders, move_project_entry, now_display_timestamp,
    open_with_system, rename_project_entry, scan_project_files, scan_template_library,
};
use td_core::render_queue::RendererKind;
use td_core::sync::human_bytes;

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

/// Event emitted when a Media Viewer-compatible file is double-clicked or opened from Projects.
#[derive(Debug, Clone)]
pub struct OpenInViewerEvent(pub PathBuf);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectSubView {
    CurrentProject,
    CreateProject,
    TemplatesAndTextures,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CurrentProjectRightTab {
    Properties,
    StarterFiles,
}

pub struct ProjectBuilderPanel {
    config: Arc<Mutex<AppConfig>>,
    sub_view: ProjectSubView,

    // Current Project IDE explorer state
    active_project_idx: usize,
    right_tab: CurrentProjectRightTab,
    expanded_dirs: HashSet<PathBuf>,
    tree_entries: Vec<ProjectTreeEntry>,
    selected_entry_path: Option<PathBuf>,
    selected_props: Option<FileEntryProperties>,
    rename_entry_input: Entity<InputState>,
    new_subfolder_input: Entity<InputState>,
    starter_blend_name_input: Entity<InputState>,
    confirm_delete_path: Option<PathBuf>,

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

impl EventEmitter<OpenInViewerEvent> for ProjectBuilderPanel {}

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
        let rename_entry_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New file or folder name..."));
        let new_subfolder_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("New subfolder name..."));
        let starter_blend_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("scene_01")
                .default_value("scene_01")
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
        let sub3 = cx.subscribe_in(
            &rename_entry_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.rename_selected_project_entry(window, cx);
                }
            },
        );
        let sub4 = cx.subscribe_in(
            &new_subfolder_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_new_subfolder_in_project(window, cx);
                }
            },
        );

        let initial_sub_view = if project_history.is_empty() {
            ProjectSubView::CreateProject
        } else {
            ProjectSubView::CurrentProject
        };

        let mut panel = Self {
            config,
            sub_view: initial_sub_view,
            active_project_idx: 0,
            right_tab: CurrentProjectRightTab::Properties,
            expanded_dirs: HashSet::new(),
            tree_entries: Vec::new(),
            selected_entry_path: None,
            selected_props: None,
            rename_entry_input,
            new_subfolder_input,
            starter_blend_name_input,
            confirm_delete_path: None,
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
            _subscriptions: vec![sub1, sub2, sub3, sub4],
        };
        panel.refresh_current_project_tree();
        panel
    }

    fn active_project(&self) -> Option<&ProjectRecord> {
        self.project_history.get(self.active_project_idx)
    }

    fn refresh_current_project_tree(&mut self) {
        let Some(proj) = self.active_project() else {
            self.tree_entries.clear();
            self.selected_entry_path = None;
            self.selected_props = None;
            return;
        };
        let root = proj.root_dir.clone();
        self.tree_entries = build_project_file_tree(&root, &self.expanded_dirs);
        if let Some(sel) = self.selected_entry_path.clone() {
            if sel.exists() {
                self.selected_props = inspect_entry_properties(&sel, &root);
            } else {
                self.selected_entry_path = None;
                self.selected_props = None;
            }
        }
    }

    fn switch_active_project(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx >= self.project_history.len() {
            return;
        }
        self.active_project_idx = idx;
        self.expanded_dirs.clear();
        self.selected_entry_path = None;
        self.selected_props = None;
        self.confirm_delete_path = None;
        self.sub_view = ProjectSubView::CurrentProject;
        self.refresh_current_project_tree();
        cx.notify();
    }

    fn select_tree_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_delete_path = None;
        let Some(root) = self.active_project().map(|p| p.root_dir.clone()) else {
            return;
        };
        self.selected_entry_path = Some(path.clone());
        self.selected_props = inspect_entry_properties(&path, &root);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.rename_entry_input
            .update(cx, |st, cx| st.set_value(name, window, cx));
        cx.notify();
    }

    fn toggle_dir_expanded(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.expanded_dirs.remove(&dir) {
            self.expanded_dirs.insert(dir);
        }
        self.refresh_current_project_tree();
        cx.notify();
    }

    fn open_project_entry(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if path.is_dir() {
            self.toggle_dir_expanded(path.to_path_buf(), cx);
            return;
        }
        if is_media_viewer_compatible(path) {
            cx.emit(OpenInViewerEvent(path.to_path_buf()));
        } else {
            self.launch_path(path, cx);
        }
    }

    fn rename_selected_project_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old_path) = self.selected_entry_path.clone() else {
            return;
        };
        let new_name = self.rename_entry_input.read(cx).value().trim().to_string();
        match rename_project_entry(&old_path, &new_name) {
            Ok(new_path) => {
                if self.expanded_dirs.remove(&old_path) {
                    self.expanded_dirs.insert(new_path.clone());
                }
                self.select_tree_entry(new_path, window, cx);
                self.refresh_current_project_tree();
                self.feedback = Some((format!("Renamed to '{new_name}'."), false));
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((format!("Rename failed: {e}"), true));
                cx.notify();
            }
        }
    }

    fn move_selected_entry_to(
        &mut self,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(old_path) = self.selected_entry_path.clone() else {
            return;
        };
        match move_project_entry(&old_path, &dest_dir) {
            Ok(new_path) => {
                if self.expanded_dirs.remove(&old_path) {
                    self.expanded_dirs.insert(new_path.clone());
                }
                self.expanded_dirs.insert(dest_dir.clone());
                self.select_tree_entry(new_path.clone(), window, cx);
                self.refresh_current_project_tree();
                self.feedback = Some((
                    format!("Moved to {}", new_path.display()),
                    false,
                ));
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((format!("Move failed: {e}"), true));
                cx.notify();
            }
        }
    }

    fn pick_move_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_entry_path.is_none() {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Destination Folder to Move Item Into".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.move_selected_entry_to(dir, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn create_new_subfolder_in_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.active_project().map(|p| p.root_dir.clone()) else {
            return;
        };
        let parent = match &self.selected_entry_path {
            Some(sel) if sel.is_dir() => sel.clone(),
            Some(sel) => sel
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| root.clone()),
            None => root.clone(),
        };
        let name = self.new_subfolder_input.read(cx).value().trim().to_string();
        match create_project_subfolder(&parent, &name) {
            Ok(created) => {
                if parent != root {
                    self.expanded_dirs.insert(parent);
                }
                self.new_subfolder_input
                    .update(cx, |st, cx| st.set_value("", window, cx));
                self.select_tree_entry(created, window, cx);
                self.refresh_current_project_tree();
                self.feedback = Some((format!("Created folder '{name}'."), false));
                cx.notify();
            }
            Err(e) => {
                self.feedback = Some((format!("Create folder failed: {e}"), true));
                cx.notify();
            }
        }
    }

    fn confirm_delete_selected_entry(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.confirm_delete_path.take() else {
            return;
        };
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        match delete_project_entry(&target) {
            Ok(()) => {
                self.expanded_dirs.remove(&target);
                self.selected_entry_path = None;
                self.selected_props = None;
                self.refresh_current_project_tree();
                self.feedback = Some((format!("Deleted '{name}'."), false));
            }
            Err(e) => {
                self.feedback = Some((format!("Delete failed: {e}"), true));
            }
        }
        cx.notify();
    }

    fn active_starter_target_dir(&self) -> Option<PathBuf> {
        let root = self.active_project()?.root_dir.clone();
        match &self.selected_entry_path {
            Some(p) if p.is_dir() => Some(p.clone()),
            Some(p) => Some(p.parent().map(|d| d.to_path_buf()).unwrap_or(root)),
            None => Some(root),
        }
    }

    fn create_template_starter_in_dir(
        &mut self,
        tpl: &DiscoveredTemplateFile,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match copy_template_file_to_dir(tpl, &dest_dir) {
            Ok(created) => {
                if let Some(root) = self.active_project().map(|p| p.root_dir.clone())
                    && dest_dir != root
                {
                    self.expanded_dirs.insert(dest_dir);
                }
                self.refresh_current_project_tree();
                self.select_tree_entry(created.clone(), window, cx);
                self.feedback = Some((
                    format!(
                        "Created starter file '{}'.",
                        created
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    ),
                    false,
                ));
            }
            Err(e) => {
                self.feedback = Some((format!("Failed to create starter file: {e}"), true));
            }
        }
        cx.notify();
    }

    fn create_texture_starter_in_dir(
        &mut self,
        tpl: &TextureTemplate,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match generate_texture_in_dir(tpl, &dest_dir) {
            Ok(created) => {
                if let Some(root) = self.active_project().map(|p| p.root_dir.clone())
                    && dest_dir != root
                {
                    self.expanded_dirs.insert(dest_dir);
                }
                self.refresh_current_project_tree();
                self.select_tree_entry(created.clone(), window, cx);
                self.feedback = Some((
                    format!(
                        "Generated texture '{}'.",
                        created
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    ),
                    false,
                ));
            }
            Err(e) => {
                self.feedback = Some((format!("Failed to generate texture: {e}"), true));
            }
        }
        cx.notify();
    }

    fn create_blender_starter_in_dir(
        &mut self,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.active_project().map(|p| p.root_dir.clone()) else {
            return;
        };
        let stem = self
            .starter_blend_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let stem = if stem.is_empty() {
            "scene_01".to_string()
        } else {
            stem
        };
        match configure_blender_file_in_dir(
            self.blender_hint().as_deref(),
            None,
            &root,
            &dest_dir,
            &stem,
        ) {
            Ok(created) => {
                if dest_dir != root {
                    self.expanded_dirs.insert(dest_dir);
                }
                self.refresh_current_project_tree();
                self.select_tree_entry(created.clone(), window, cx);
                self.feedback = Some((
                    format!(
                        "Created configured Blender scene '{}'.",
                        created
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    ),
                    false,
                ));
            }
            Err(e) => {
                self.feedback = Some((format!("Blender scene setup failed: {e}"), true));
            }
        }
        cx.notify();
    }

    fn remove_active_project(&mut self, cx: &mut Context<Self>) {
        if self.active_project_idx >= self.project_history.len() {
            return;
        }
        let removed = self.project_history.remove(self.active_project_idx);
        if self.active_project_idx >= self.project_history.len() && !self.project_history.is_empty()
        {
            self.active_project_idx = self.project_history.len() - 1;
        }
        self.expanded_dirs.clear();
        self.selected_entry_path = None;
        self.selected_props = None;
        self.confirm_delete_path = None;
        self.persist_all();
        if self.project_history.is_empty() {
            self.sub_view = ProjectSubView::CreateProject;
            self.tree_entries.clear();
        } else {
            self.refresh_current_project_tree();
        }
        self.feedback = Some((
            format!(
                "Removed '{}' from Projects list (files on disk were not modified).",
                removed.name
            ),
            false,
        ));
        cx.notify();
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
                    this.active_project_idx = 0;
                    this.expanded_dirs.clear();
                    this.selected_entry_path = None;
                    this.selected_props = None;
                    this.sub_view = ProjectSubView::CurrentProject;
                    this.refresh_current_project_tree();
                    this.feedback = Some((format!("Opened project '{name}'."), false));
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
        self.active_project_idx = 0;
        self.expanded_dirs.clear();
        self.selected_entry_path = None;
        self.selected_props = None;
        self.sub_view = ProjectSubView::CurrentProject;
        self.refresh_current_project_tree();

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

    fn render_current_project_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(project) = self.active_project().cloned() else {
            return section_card(cx)
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("No project selected. Create a new project or add an existing project folder."),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("empty-new-proj")
                                .label("New Project")
                                .icon(IconName::FolderPlus)
                                .primary()
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sub_view = ProjectSubView::CreateProject;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("empty-add-proj")
                                .label("Add Existing Folder")
                                .icon(IconName::FolderOpen)
                                .outline()
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.track_existing_project(cx);
                                })),
                        ),
                )
                .into_any_element();
        };

        let root = project.root_dir.clone();
        let exists = root.is_dir();
        let move_targets = list_project_subfolders(&root);
        let panel_entity_move = cx.entity().downgrade();
        let selected_props = self.selected_props.clone();
        let is_confirming_del = self.confirm_delete_path.is_some()
            && self.confirm_delete_path == self.selected_entry_path;

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            // Top Project Path & Actions Bar
            .child(
                section_card(cx)
                    .py_2()
                    .px_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(status_badge(
                                project.template_name.clone(),
                                BadgeKind::Info,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(if exists {
                                        theme.foreground
                                    } else {
                                        theme.danger
                                    })
                                    .truncate()
                                    .child(if exists {
                                        root.display().to_string()
                                    } else {
                                        format!("{} (folder missing on disk)", root.display())
                                    }),
                            )
                            .child({
                                let p = root.clone();
                                Button::new("cp-reveal-root")
                                    .label("Reveal")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .xsmall()
                                    .disabled(!exists)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.launch_path(&p, cx);
                                    }))
                            })
                            .child(
                                Button::new("cp-refresh-tree")
                                    .icon(IconName::RefreshCcw)
                                    .tooltip("Refresh project file tree")
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_current_project_tree();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("cp-remove-proj")
                                    .label("Remove Project")
                                    .icon(IconName::X)
                                    .tooltip("Remove from Projects list only (files on disk are untouched)")
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.remove_active_project(cx);
                                    })),
                            ),
                    ),
            )
            // IDE 2-Column Split: Left Explorer Tree, Right Properties & File Ops
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Collapsible File & Folder Tree Explorer
                    .child(
                        section_card(cx)
                            .w(px(380.))
                            .min_h_0()
                            .p_3()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title("Project Files", cx))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Double-click to open"),
                                    ),
                            )
                            // New Subfolder Inline Bar
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Input::new(&self.new_subfolder_input).small()),
                                    )
                                    .child(
                                        Button::new("cp-new-dir")
                                            .icon(IconName::FolderPlus)
                                            .tooltip("Create subfolder in selected folder (or project root)")
                                            .outline()
                                            .small()
                                            .disabled(!exists)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.create_new_subfolder_in_project(window, cx);
                                            })),
                                    ),
                            )
                            // Scrollable Tree List
                            .child(
                                div()
                                    .id("cp-tree-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(if !exists {
                                        div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.danger)
                                            .child("Project directory no longer exists on disk.")
                                            .into_any_element()
                                    } else if self.tree_entries.is_empty() {
                                        div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Project folder is empty.")
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .py_1()
                                            .children(self.tree_entries.iter().enumerate().map(
                                                |(idx, entry)| {
                                                    let is_sel = self.selected_entry_path.as_ref()
                                                        == Some(&entry.path);
                                                    let indent = px(8.0 + (entry.depth as f32) * 14.0);
                                                    let path_click = entry.path.clone();
                                                    let path_toggle = entry.path.clone();
                                                    let path_ctx = entry.path.clone();
                                                    let is_dir = entry.is_dir;
                                                    let panel_entity_ctx = cx.entity().downgrade();
                                                    let discovered_for_ctx =
                                                        self.discovered_files.clone();
                                                    let textures_for_ctx =
                                                        self.texture_templates.clone();
                                                    let icon = if entry.is_dir {
                                                        if entry.is_expanded {
                                                            IconName::FolderOpen
                                                        } else {
                                                            IconName::Folder
                                                        }
                                                    } else if entry.is_media_viewable {
                                                        IconName::MonitorPlay
                                                    } else {
                                                        IconName::FilePen
                                                    };
                                                    let is_arrow = entry.is_dir
                                                        && (entry.is_expanded
                                                            || entry.has_children);
                                                    let caret = if entry.is_dir {
                                                        if entry.is_expanded {
                                                            "▾"
                                                        } else if entry.has_children {
                                                            "▸"
                                                        } else {
                                                            "·"
                                                        }
                                                    } else {
                                                        ""
                                                    };

                                                    let row = div()
                                                        .id(("cp-node", idx))
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .pl(indent)
                                                        .pr_2()
                                                        .py(px(4.))
                                                        .cursor_pointer()
                                                        .bg(if is_sel {
                                                            theme.sidebar_accent
                                                        } else {
                                                            gpui_kit::transparent_black()
                                                        })
                                                        .hover(|s| {
                                                            s.bg(theme.sidebar_accent.opacity(0.55))
                                                        })
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      window,
                                                                      cx| {
                                                                    this.select_tree_entry(
                                                                        path_click.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                    if ev.click_count >= 2 {
                                                                        this.open_project_entry(
                                                                            &path_click,
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            ),
                                                        )
                                                        .child(
                                                            div()
                                                                .id(("cp-caret", idx))
                                                                .w(px(20.))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .when(is_arrow, |el| {
                                                                    el.text_size(px(24.))
                                                                        .line_height(px(20.))
                                                                })
                                                                .when(!is_arrow, |el| el.text_xs())
                                                                .text_color(theme.muted_foreground)
                                                                .when(entry.is_dir, |el| {
                                                                    el.on_mouse_down(
                                                                        MouseButton::Left,
                                                                        cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                cx.stop_propagation(
                                                                                );
                                                                                this.toggle_dir_expanded(
                                                                                    path_toggle
                                                                                        .clone(),
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ),
                                                                    )
                                                                })
                                                                .child(caret),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_color(if entry.is_dir {
                                                                    theme.primary
                                                                } else if entry.is_media_viewable {
                                                                    theme.info
                                                                } else {
                                                                    theme.muted_foreground
                                                                })
                                                                .child(icon),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_xs()
                                                                .font_weight(if is_sel {
                                                                    FontWeight::SEMIBOLD
                                                                } else {
                                                                    FontWeight::NORMAL
                                                                })
                                                                .text_color(theme.foreground)
                                                                .truncate()
                                                                .child(entry.name.clone()),
                                                        );

                                                    if is_dir {
                                                        row.context_menu(move |mut menu, _, _| {
                                                            let weak = panel_entity_ctx.clone();
                                                            let dir = path_ctx.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(
                                                                    "Open Starter Files Panel Here",
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let _ = weak.update(cx, |this, cx| {
                                                                        this.discovered_files =
                                                                            scan_template_library(
                                                                                &this.templates_dir,
                                                                            );
                                                                        this.select_tree_entry(
                                                                            dir.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                        this.right_tab =
                                                                            CurrentProjectRightTab::StarterFiles;
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            );
                                                            menu = menu.separator();
                                                            let weak_b = panel_entity_ctx.clone();
                                                            let dir_b = path_ctx.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(
                                                                    "New Configured .blend Scene",
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let _ = weak_b.update(cx, |this, cx| {
                                                                        this.create_blender_starter_in_dir(
                                                                            dir_b.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    });
                                                                }),
                                                            );
                                                            if !discovered_for_ctx.is_empty() {
                                                                menu = menu.separator();
                                                                menu = menu.label("Starter Template Files");
                                                                for tpl in &discovered_for_ctx {
                                                                    let weak_t =
                                                                        panel_entity_ctx.clone();
                                                                    let dir_t = path_ctx.clone();
                                                                    let tpl_c = tpl.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            tpl.display_name.clone(),
                                                                        )
                                                                        .on_click(
                                                                            move |_, window, cx| {
                                                                                let _ = weak_t.update(
                                                                                    cx,
                                                                                    |this, cx| {
                                                                                        this.create_template_starter_in_dir(
                                                                                            &tpl_c,
                                                                                            dir_t.clone(),
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            if !textures_for_ctx.is_empty() {
                                                                menu = menu.separator();
                                                                menu = menu.label("Programmatic Textures");
                                                                for tex in &textures_for_ctx {
                                                                    let weak_tx =
                                                                        panel_entity_ctx.clone();
                                                                    let dir_tx = path_ctx.clone();
                                                                    let tex_c = tex.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            tex.name.clone(),
                                                                        )
                                                                        .on_click(
                                                                            move |_, window, cx| {
                                                                                let _ = weak_tx.update(
                                                                                    cx,
                                                                                    |this, cx| {
                                                                                        this.create_texture_starter_in_dir(
                                                                                            &tex_c,
                                                                                            dir_tx.clone(),
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            menu = menu.separator();
                                                            let weak_rev = panel_entity_ctx.clone();
                                                            let dir_rev = path_ctx.clone();
                                                            menu = menu.item(
                                                                PopupMenuItem::new(
                                                                    "Reveal Folder in OS",
                                                                )
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = weak_rev.update(cx, |this, cx| {
                                                                        this.launch_path(&dir_rev, cx);
                                                                    });
                                                                }),
                                                            );
                                                            menu
                                                        })
                                                        .into_any_element()
                                                    } else {
                                                        row.into_any_element()
                                                    }
                                                },
                                            ))
                                            .into_any_element()
                                    }),
                            ),
                    )
                    // Right: Properties / Starter Files Inspector with Toggle
                    .child(
                        section_card(cx)
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            // Toggle bar: Properties | Starter Files
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .pb_2()
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child({
                                                let b = Button::new("cp-rtab-props")
                                                    .label("Properties")
                                                    .icon(IconName::FileSearch)
                                                    .xsmall()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.right_tab =
                                                            CurrentProjectRightTab::Properties;
                                                        cx.notify();
                                                    }));
                                                if self.right_tab
                                                    == CurrentProjectRightTab::Properties
                                                {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            })
                                            .child({
                                                let b = Button::new("cp-rtab-starters")
                                                    .label("Starter Files")
                                                    .icon(IconName::Plus)
                                                    .xsmall()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.discovered_files =
                                                            scan_template_library(
                                                                &this.templates_dir,
                                                            );
                                                        this.right_tab =
                                                            CurrentProjectRightTab::StarterFiles;
                                                        cx.notify();
                                                    }));
                                                if self.right_tab
                                                    == CurrentProjectRightTab::StarterFiles
                                                {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Right-click any folder to add starters"),
                                    ),
                            )
                            .child(if self.right_tab == CurrentProjectRightTab::StarterFiles {
                                let target_dir = self
                                    .active_starter_target_dir()
                                    .unwrap_or_else(|| root.clone());
                                let rel_target = target_dir
                                    .strip_prefix(&root)
                                    .ok()
                                    .map(|r| {
                                        let s = r.display().to_string();
                                        if s.is_empty() {
                                            ". (Project Root)".into()
                                        } else {
                                            s
                                        }
                                    })
                                    .unwrap_or_else(|| target_dir.display().to_string());
                                let target_blend = target_dir.clone();

                                div()
                                    .id("cp-starters-scroll")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .gap_3()
                                    .overflow_y_scrollbar()
                                    // Target destination folder indicator
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .px_3()
                                            .py_2()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .child(field_label("Target Folder:", cx))
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_family(
                                                                theme.mono_font_family.clone(),
                                                            )
                                                            .text_color(theme.primary)
                                                            .truncate()
                                                            .child(rel_target),
                                                    ),
                                            )
                                            .when(target_dir != root, |el| {
                                                el.child(
                                                    Button::new("cp-starter-root")
                                                        .label("Use Root")
                                                        .ghost()
                                                        .xsmall()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.selected_entry_path = None;
                                                            this.selected_props = None;
                                                            cx.notify();
                                                        })),
                                                )
                                            }),
                                    )
                                    // Headless Blender scene starter
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .p_3()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(section_title("Configured Blender Scene", cx))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div().flex_1().child(
                                                            Input::new(
                                                                &self.starter_blend_name_input,
                                                            )
                                                            .small(),
                                                        ),
                                                    )
                                                    .child(
                                                        Button::new("cp-create-blend")
                                                            .label("Create .blend Here")
                                                            .icon(IconName::Plus)
                                                            .primary()
                                                            .small()
                                                            .disabled(!exists)
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.create_blender_starter_in_dir(
                                                                        target_blend.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                    // File-Driven Template Files
                                    .child(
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
                                                    .items_center()
                                                    .justify_between()
                                                    .child(section_title(
                                                        "Template Library Files",
                                                        cx,
                                                    ))
                                                    .child(
                                                        Button::new("cp-tpl-manage")
                                                            .label("Manage Templates")
                                                            .ghost()
                                                            .xsmall()
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.discovered_files =
                                                                        scan_template_library(
                                                                            &this.templates_dir,
                                                                        );
                                                                    this.sub_view =
                                                                        ProjectSubView::TemplatesAndTextures;
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            )
                                            .child(if self.discovered_files.is_empty() {
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("No template files found yet. Add files under Templates & Textures.")
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_1()
                                                    .children(
                                                        self.discovered_files
                                                            .clone()
                                                            .into_iter()
                                                            .enumerate()
                                                            .map(|(i, tpl)| {
                                                                let dest = target_dir.clone();
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_between()
                                                                    .gap_2()
                                                                    .py(px(3.))
                                                                    .border_b_1()
                                                                    .border_color(
                                                                        theme.table_row_border,
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .text_xs()
                                                                            .font_family(
                                                                                theme
                                                                                    .mono_font_family
                                                                                    .clone(),
                                                                            )
                                                                            .text_color(
                                                                                theme.foreground,
                                                                            )
                                                                            .truncate()
                                                                            .child(
                                                                                tpl.display_name
                                                                                    .clone(),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        Button::new((
                                                                            "cp-mk-tpl",
                                                                            i,
                                                                        ))
                                                                        .label("Create Here")
                                                                        .icon(IconName::Plus)
                                                                        .outline()
                                                                        .xsmall()
                                                                        .disabled(!exists)
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  _,
                                                                                  window,
                                                                                  cx| {
                                                                                this.create_template_starter_in_dir(
                                                                                    &tpl,
                                                                                    dest.clone(),
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                    )
                                                            }),
                                                    )
                                                    .into_any_element()
                                            }),
                                    )
                                    // Programmatic Texture Templates
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .p_3()
                                            .rounded_md()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(section_title(
                                                "Programmatic Texture Starters",
                                                cx,
                                            ))
                                            .children(
                                                self.texture_templates
                                                    .clone()
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(i, tex)| {
                                                        let dest = target_dir.clone();
                                                        let sub_info = format!(
                                                            "{}x{} · {} · {}",
                                                            tex.width,
                                                            tex.height,
                                                            tex.format.extension().to_uppercase(),
                                                            tex.pattern.label()
                                                        );
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .py(px(4.))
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
                                                                            .font_weight(
                                                                                FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(
                                                                                theme.foreground,
                                                                            )
                                                                            .truncate()
                                                                            .child(tex.name.clone()),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .text_color(
                                                                                theme
                                                                                    .muted_foreground,
                                                                            )
                                                                            .truncate()
                                                                            .child(sub_info),
                                                                    ),
                                                            )
                                                            .child(
                                                                Button::new(("cp-mk-tex", i))
                                                                    .label("Generate Here")
                                                                    .icon(IconName::Plus)
                                                                    .outline()
                                                                    .xsmall()
                                                                    .disabled(!exists)
                                                                    .on_click(cx.listener(
                                                                        move |this,
                                                                              _,
                                                                              window,
                                                                              cx| {
                                                                            this.create_texture_starter_in_dir(
                                                                                &tex,
                                                                                dest.clone(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                    }),
                                            ),
                                    )
                                    .into_any_element()
                            } else {
                                match selected_props {
                                Some(props) => {
                                    let open_path = props.path.clone();
                                    let reveal_path = props.path.clone();
                                    let del_path = props.path.clone();
                                    let root_for_rel = root.clone();
                                    let move_targets_menu = move_targets.clone();

                                    div()
                                        .id("cp-props-scroll")
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_h_0()
                                        .gap_3()
                                        .overflow_y_scrollbar()
                                        // Header: Selected Name + Kind Badge
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_base()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme.foreground)
                                                        .truncate()
                                                        .child(props.name.clone()),
                                                )
                                                .child(status_badge(
                                                    props.kind_label.clone(),
                                                    if props.is_media_viewable {
                                                        BadgeKind::Info
                                                    } else if props.is_dir {
                                                        BadgeKind::Success
                                                    } else {
                                                        BadgeKind::Neutral
                                                    },
                                                    cx,
                                                )),
                                        )
                                        // Primary Open / Reveal Actions
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_2()
                                                .when(props.is_media_viewable, |row| {
                                                    let p = open_path.clone();
                                                    row.child(
                                                        Button::new("cp-open-viewer")
                                                            .label("Open in Media Viewer")
                                                            .icon(IconName::MonitorPlay)
                                                            .primary()
                                                            .small()
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    cx.emit(OpenInViewerEvent(
                                                                        p.clone(),
                                                                    ));
                                                                },
                                                            )),
                                                    )
                                                })
                                                .child({
                                                    let p = open_path.clone();
                                                    let b = Button::new("cp-open-os")
                                                        .label(if props.is_dir {
                                                            "Open Folder in OS"
                                                        } else {
                                                            "Open in Associated App"
                                                        })
                                                        .icon(IconName::ExternalLink)
                                                        .small()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.launch_path(&p, cx);
                                                            },
                                                        ));
                                                    if props.is_media_viewable {
                                                        b.outline()
                                                    } else {
                                                        b.primary()
                                                    }
                                                })
                                                .when(!props.is_dir, |row| {
                                                    let parent = reveal_path
                                                        .parent()
                                                        .map(|p| p.to_path_buf())
                                                        .unwrap_or_else(|| reveal_path.clone());
                                                    row.child(
                                                        Button::new("cp-reveal-parent")
                                                            .label("Show Containing Folder")
                                                            .icon(IconName::FolderOpen)
                                                            .outline()
                                                            .small()
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    this.launch_path(&parent, cx);
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                        // Properties Key-Value Table
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .p_3()
                                                .rounded_md()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.border)
                                                .child(section_title("Properties", cx))
                                                .child(prop_row("Kind", &props.kind_label, &theme))
                                                .child(prop_row(
                                                    "Relative Path",
                                                    &props.relative_path,
                                                    &theme,
                                                ))
                                                .child(prop_row(
                                                    "Full Path",
                                                    &props.path.display().to_string(),
                                                    &theme,
                                                ))
                                                .child(prop_row(
                                                    "Size",
                                                    &format!(
                                                        "{} ({} bytes)",
                                                        human_bytes(props.size_bytes),
                                                        props.size_bytes
                                                    ),
                                                    &theme,
                                                ))
                                                .when(props.is_dir, |box_el| {
                                                    box_el.child(prop_row(
                                                        "Contents",
                                                        &format!(
                                                            "{} direct item(s) · {} total file(s)",
                                                            props.direct_children,
                                                            props.total_files
                                                        ),
                                                        &theme,
                                                    ))
                                                })
                                                .when_some(props.image_dimensions, |box_el, (w, h)| {
                                                    box_el.child(prop_row(
                                                        "Dimensions",
                                                        &format!("{w} x {h} px"),
                                                        &theme,
                                                    ))
                                                })
                                                .when(!props.exr_layers.is_empty(), |box_el| {
                                                    box_el.child(prop_row(
                                                        "EXR Layers",
                                                        &props.exr_layers.join(", "),
                                                        &theme,
                                                    ))
                                                })
                                                .child(prop_row(
                                                    "Modified",
                                                    &props.modified_at,
                                                    &theme,
                                                ))
                                                .child(prop_row(
                                                    "Created",
                                                    &props.created_at,
                                                    &theme,
                                                )),
                                        )
                                        // File Management Card (Rename / Move / Delete)
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .p_3()
                                                .rounded_md()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.border)
                                                .child(section_title("File Management", cx))
                                                // Rename Row
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(field_label("Rename:", cx))
                                                        .child(
                                                            div().flex_1().child(
                                                                Input::new(
                                                                    &self.rename_entry_input,
                                                                )
                                                                .small(),
                                                            ),
                                                        )
                                                        .child(
                                                            Button::new("cp-do-rename")
                                                                .label("Rename")
                                                                .icon(IconName::Pencil)
                                                                .outline()
                                                                .small()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.rename_selected_project_entry(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                // Move Row
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(field_label("Move:", cx))
                                                        .child(
                                                            Button::new("cp-move-menu")
                                                                .label("Move to Project Folder")
                                                                .icon(IconName::ArrowRightLeft)
                                                                .outline()
                                                                .small()
                                                                .dropdown_menu_with_anchor(
                                                                    Anchor::BottomLeft,
                                                                    move |mut menu, _, _| {
                                                                        menu = menu.label(
                                                                            "Destination Folder",
                                                                        );
                                                                        for dir in
                                                                            &move_targets_menu
                                                                        {
                                                                            let label = dir
                                                                                .strip_prefix(
                                                                                    &root_for_rel,
                                                                                )
                                                                                .ok()
                                                                                .map(|r| {
                                                                                    let s = r
                                                                                        .display()
                                                                                        .to_string(
                                                                                        );
                                                                                    if s.is_empty()
                                                                                    {
                                                                                        ". (Project Root)".into()
                                                                                    } else {
                                                                                        s
                                                                                    }
                                                                                })
                                                                                .unwrap_or_else(
                                                                                    || {
                                                                                        dir.display(
                                                                                        )
                                                                                        .to_string()
                                                                                    },
                                                                                );
                                                                            let dest = dir.clone();
                                                                            let weak =
                                                                                panel_entity_move
                                                                                    .clone();
                                                                            menu = menu.item(
                                                                                PopupMenuItem::new(
                                                                                    label,
                                                                                )
                                                                                .on_click(
                                                                                    move |_,
                                                                                          window,
                                                                                          cx| {
                                                                                        let _ = weak.update(cx, |this, cx| {
                                                                                            this.move_selected_entry_to(dest.clone(), window, cx);
                                                                                        });
                                                                                    },
                                                                                ),
                                                                            );
                                                                        }
                                                                        menu
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            Button::new("cp-move-browse")
                                                                .label("Move to Other...")
                                                                .outline()
                                                                .small()
                                                                .on_click(cx.listener(
                                                                    |this, _, window, cx| {
                                                                        this.pick_move_destination(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                // Delete Row (Safe 2-step confirmation)
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .pt_1()
                                                        .child(field_label("Danger:", cx))
                                                        .child(if is_confirming_del {
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .child(
                                                                    Button::new("cp-del-confirm")
                                                                        .label("Confirm Permanent Delete")
                                                                        .icon(IconName::Trash)
                                                                        .danger()
                                                                        .small()
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.confirm_delete_selected_entry(cx);
                                                                            },
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new("cp-del-cancel")
                                                                        .label("Cancel")
                                                                        .ghost()
                                                                        .small()
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.confirm_delete_path = None;
                                                                                cx.notify();
                                                                            },
                                                                        )),
                                                                )
                                                                .into_any_element()
                                                        } else {
                                                            Button::new("cp-del-arm")
                                                                .label(if props.is_dir {
                                                                    "Delete Folder"
                                                                } else {
                                                                    "Delete File"
                                                                })
                                                                .icon(IconName::Trash)
                                                                .outline()
                                                                .small()
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.confirm_delete_path =
                                                                            Some(del_path.clone());
                                                                        cx.notify();
                                                                    },
                                                                ))
                                                                .into_any_element()
                                                        }),
                                                ),
                                        )
                                        .into_any_element()
                                }
                                None => {
                                    // Project Overview when no specific file/folder is selected
                                    let quick_files = scan_project_files(&root);
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_3()
                                        .child(section_title("Project Inspector", cx))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .p_3()
                                                .rounded_md()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.border)
                                                .child(prop_row("Project", &project.name, &theme))
                                                .child(prop_row(
                                                    "Template",
                                                    &project.template_name,
                                                    &theme,
                                                ))
                                                .child(prop_row(
                                                    "Tracked / Created",
                                                    &project.created_at,
                                                    &theme,
                                                ))
                                                .child(prop_row(
                                                    "Location",
                                                    &root.display().to_string(),
                                                    &theme,
                                                )),
                                        )
                                        .when(!quick_files.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_2()
                                                    .p_3()
                                                    .rounded_md()
                                                    .bg(theme.background)
                                                    .border_1()
                                                    .border_color(theme.border)
                                                    .child(section_title("Project Scene Files", cx))
                                                    .child(
                                                        div().flex().flex_wrap().gap_2().children(
                                                            quick_files.into_iter().enumerate().map(
                                                                |(fi, fpath)| {
                                                                    let fname = fpath
                                                                        .file_name()
                                                                        .map(|n| {
                                                                            n.to_string_lossy()
                                                                                .to_string()
                                                                        })
                                                                        .unwrap_or_default();
                                                                    Button::new(("cp-qf", fi))
                                                                        .label(fname)
                                                                        .icon(IconName::ExternalLink)
                                                                        .outline()
                                                                        .xsmall()
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                this.launch_path(
                                                                                    &fpath, cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                },
                                                            ),
                                                        ),
                                                    ),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("Select any file or folder on the left to inspect properties, rename, move, or delete. Double-click media files to open in Media Viewer, or scene files to launch in their app."),
                                        )
                                        .into_any_element()
                                }
                            }}),
                    ),
            )
            .into_any_element()
    }

    #[allow(dead_code)]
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
            .min_w_0()
            .min_h_0()
            .gap_3()
            // Left: File-Driven Templates Library (narrow fixed column)
            .child(
                section_card(cx)
                    .w(px(320.))
                    .flex_shrink_0()
                    .min_w_0()
                    .min_h_0()
                    .p_3()
                    .gap_2()
                    .child(section_title("File-Driven Template Library", cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Drop .blend, .drp, .cv, .nk, .aep, or asset files here to populate the starter checklist."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("tpldir-choose")
                                    .label("Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.choose_templates_dir(cx);
                                    })),
                            )
                            .child(
                                Button::new("tpldir-open")
                                    .label("Open")
                                    .icon(IconName::ExternalLink)
                                    .outline()
                                    .xsmall()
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
                                    .xsmall()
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
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_color(theme.foreground)
                                                    .truncate()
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
            // Right: Programmatic Texture Templates Manager (expands to fill remaining width)
            .child(
                section_card(cx)
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p_3()
                    .gap_2()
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
        let has_projects = !self.project_history.is_empty();
        let active_name = self
            .active_project()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "No Projects".into());
        let projects_for_menu = self.project_history.clone();
        let active_idx = self.active_project_idx;
        let panel_entity_switch = cx.entity().downgrade();

        let body = match self.sub_view {
            ProjectSubView::CurrentProject => {
                self.render_current_project_view(cx).into_any_element()
            }
            ProjectSubView::CreateProject => self.render_create_view(cx).into_any_element(),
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
            // Top Header: Projects title + Switch Project Menu + Current / New Project toggle
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        panel_header("Projects", cx)
                            .pb_0()
                            .border_b_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            // Project Switcher Dropdown Menu
                            .child(
                                Button::new("proj-switch-menu")
                                    .label(if has_projects {
                                        format!("Project: {active_name}")
                                    } else {
                                        "Projects Menu".into()
                                    })
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopRight,
                                        move |mut menu, _, _| {
                                            if !projects_for_menu.is_empty() {
                                                menu = menu.label("Switch Project");
                                                for (idx, rec) in
                                                    projects_for_menu.iter().enumerate()
                                                {
                                                    let weak = panel_entity_switch.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(rec.name.clone())
                                                            .checked(idx == active_idx)
                                                            .on_click(move |_, _, cx| {
                                                                let _ = weak.update(cx, |this, cx| {
                                                                    this.switch_active_project(
                                                                        idx, cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                menu = menu.separator();
                                            }
                                            let weak_add = panel_entity_switch.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(
                                                    "Add Existing Project Folder...",
                                                )
                                                .on_click(move |_, _, cx| {
                                                    let _ = weak_add.update(cx, |this, cx| {
                                                        this.track_existing_project(cx);
                                                    });
                                                }),
                                            );
                                            menu
                                        },
                                    ),
                            )
                            // Toggle between Current Project and New Project (+ Templates)
                            .child({
                                let b = Button::new("pb-tab-current")
                                    .label("Current Project")
                                    .icon(IconName::ListTree)
                                    .small()
                                    .disabled(!has_projects)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sub_view = ProjectSubView::CurrentProject;
                                        this.refresh_current_project_tree();
                                        cx.notify();
                                    }));
                                if self.sub_view == ProjectSubView::CurrentProject {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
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

fn prop_row(label: &str, value: &str, theme: &gpui_kit::component::Theme) -> Div {
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .w(px(108.))
                .flex_shrink_0()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.foreground)
                .child(value.to_string()),
        )
}
