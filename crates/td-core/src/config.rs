use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::flow::{FlowWorkflow, default_workflows};
use crate::presets::PresetStore;
use crate::project_builder::{ProjectTemplate, default_templates};
use crate::project_os::{
    ProjectRecord, TextureTemplate, default_templates_dir, default_texture_templates,
};
use crate::render_queue::{
    FlagPreset, RenderHistoryEntry, RendererKind, default_flag_presets,
    detect_all_renderer_executables,
};
use crate::transcoder::detect_ffmpeg_executable;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Could not determine OS configuration directory")]
    NoConfigDir,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AppTheme {
    #[default]
    BlenderDark,
    AtomOneDark,
    StudioDark,
    StudioLight,
}

impl AppTheme {
    pub fn label(&self) -> &'static str {
        match self {
            Self::BlenderDark => "Blender Dark",
            Self::AtomOneDark => "Atom One Dark",
            Self::StudioDark => "Studio Dark",
            Self::StudioLight => "Studio Light",
        }
    }

    pub fn is_dark(&self) -> bool {
        !matches!(self, Self::StudioLight)
    }

    pub const ALL: [AppTheme; 4] = [
        Self::BlenderDark,
        Self::AtomOneDark,
        Self::StudioDark,
        Self::StudioLight,
    ];
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub theme: AppTheme,
    pub templates: Vec<ProjectTemplate>,
    pub selected_template: usize,
    pub last_project_dir: Option<PathBuf>,
    pub rsync_path: String,
    pub sync_use_rsync: bool,
    pub renderer_executable: Option<PathBuf>,
    pub selected_renderer: RendererKind,
    pub renderer_executables: HashMap<RendererKind, PathBuf>,
    pub render_flag_presets: Vec<FlagPreset>,
    pub last_render_output_dir: Option<PathBuf>,
    pub default_skip_verified_frames: bool,
    pub default_max_retries: u32,
    pub render_history: Vec<RenderHistoryEntry>,
    pub ffmpeg_path: Option<PathBuf>,
    pub last_transcode_output_dir: Option<PathBuf>,
    pub presets: PresetStore,
    pub templates_dir: PathBuf,
    pub texture_templates: Vec<TextureTemplate>,
    pub project_history: Vec<ProjectRecord>,
    pub workflows: Vec<FlowWorkflow>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let detected_renderers = detect_all_renderer_executables();
        let detected_blender = detected_renderers.get(&RendererKind::Blender).cloned();
        Self {
            dark_mode: true,
            theme: AppTheme::BlenderDark,
            templates: default_templates(),
            selected_template: 0,
            last_project_dir: None,
            rsync_path: "rsync".to_string(),
            sync_use_rsync: false,
            renderer_executable: detected_blender,
            selected_renderer: RendererKind::Blender,
            renderer_executables: detected_renderers,
            render_flag_presets: default_flag_presets(),
            last_render_output_dir: None,
            default_skip_verified_frames: true,
            default_max_retries: 2,
            render_history: Vec::new(),
            ffmpeg_path: detect_ffmpeg_executable(),
            last_transcode_output_dir: None,
            presets: PresetStore::default(),
            templates_dir: default_templates_dir(),
            texture_templates: default_texture_templates(),
            project_history: Vec::new(),
            workflows: default_workflows(),
        }
    }
}

pub fn config_file_path() -> Result<PathBuf, ConfigError> {
    let dirs = ProjectDirs::from("com", "renderwalk", "TD-Tool").ok_or(ConfigError::NoConfigDir)?;
    Ok(dirs.config_dir().join("config.json"))
}

pub fn load_config() -> AppConfig {
    let Ok(path) = config_file_path() else {
        return AppConfig::default();
    };
    load_config_from(&path).unwrap_or_default()
}

pub fn load_config_from(path: &Path) -> Result<AppConfig, ConfigError> {
    let contents = fs::read_to_string(path)?;
    let mut cfg: AppConfig = serde_json::from_str(&contents)?;
    if cfg.templates.is_empty() {
        cfg.templates = default_templates();
    }
    if cfg.selected_template >= cfg.templates.len() {
        cfg.selected_template = 0;
    }
    if cfg.render_flag_presets.is_empty() {
        cfg.render_flag_presets = default_flag_presets();
    }
    cfg.presets.ensure_defaults();
    if cfg.texture_templates.is_empty() {
        cfg.texture_templates = default_texture_templates();
    }
    if cfg.templates_dir.as_os_str().is_empty() {
        cfg.templates_dir = default_templates_dir();
    }
    if cfg.workflows.is_empty() {
        cfg.workflows = default_workflows();
    }
    // Migrate legacy single `renderer_executable` into Blender map slot if needed
    if let Some(legacy) = &cfg.renderer_executable {
        cfg.renderer_executables
            .entry(RendererKind::Blender)
            .or_insert_with(|| legacy.clone());
    }
    Ok(cfg)
}

pub fn save_config(cfg: &AppConfig) -> Result<PathBuf, ConfigError> {
    let path = config_file_path()?;
    save_config_to(cfg, &path)?;
    Ok(path)
}

pub fn save_config_to(cfg: &AppConfig, path: &Path) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(path, json)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn roundtrip_config_json() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut cfg = AppConfig::default();
        cfg.dark_mode = false;
        cfg.theme = AppTheme::AtomOneDark;
        cfg.rsync_path = "/opt/homebrew/bin/rsync".to_string();

        save_config_to(&cfg, &path).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.theme, AppTheme::AtomOneDark);
        assert_eq!(loaded.rsync_path, "/opt/homebrew/bin/rsync");
        assert!(!loaded.templates.is_empty());
    }
}
