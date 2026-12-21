use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Local};
use directories::ProjectDirs;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use walkdir::WalkDir;

use crate::renamer::natural_cmp;
use crate::render_queue::{RendererKind, detect_renderer_executable, resolve_executable_path};
use crate::transcoder::{is_image_file, is_video_file};
use crate::viewer::inspect_exr_layers;

#[derive(Debug, Error)]
pub enum ProjectOsError {
    #[error("Template file does not exist: {0}")]
    MissingTemplate(PathBuf),
    #[error("Invalid texture dimensions ({0}x{1})")]
    InvalidDimensions(u32, u32),
    #[error("Blender executable not found for headless scene setup")]
    MissingBlender,
    #[error("Blender CLI failed: {0}")]
    BlenderFailed(String),
    #[error("Failed to launch path: {0}")]
    LaunchFailed(String),
    #[error("EXR write error: {0}")]
    Exr(String),
    #[error("Image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextureFileFormat {
    Exr,
    Png,
    Tiff,
    Jpeg,
}

impl TextureFileFormat {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Exr => "OpenEXR (.exr)",
            Self::Png => "PNG (.png)",
            Self::Tiff => "TIFF (.tiff)",
            Self::Jpeg => "JPEG (.jpg)",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Exr => "exr",
            Self::Png => "png",
            Self::Tiff => "tiff",
            Self::Jpeg => "jpg",
        }
    }

    pub const ALL: [TextureFileFormat; 4] = [Self::Exr, Self::Png, Self::Tiff, Self::Jpeg];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExrCompression {
    Uncompressed,
    Rle,
    #[default]
    Zip16,
    Piz,
    Pxr24,
}

impl ExrCompression {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Uncompressed => "None",
            Self::Rle => "RLE",
            Self::Zip16 => "ZIP16",
            Self::Piz => "PIZ",
            Self::Pxr24 => "PXR24",
        }
    }

    fn to_exr_crate(self) -> exr::prelude::Compression {
        match self {
            Self::Uncompressed => exr::prelude::Compression::Uncompressed,
            Self::Rle => exr::prelude::Compression::RLE,
            Self::Zip16 => exr::prelude::Compression::ZIP16,
            Self::Piz => exr::prelude::Compression::PIZ,
            Self::Pxr24 => exr::prelude::Compression::PXR24,
        }
    }

    pub const ALL: [ExrCompression; 5] = [
        Self::Uncompressed,
        Self::Rle,
        Self::Zip16,
        Self::Piz,
        Self::Pxr24,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TexturePattern {
    #[default]
    MidGray,
    NormalFlat,
    UvGrid,
    Black,
    White,
}

impl TexturePattern {
    pub fn label(&self) -> &'static str {
        match self {
            Self::MidGray => "Mid-Gray (0.5)",
            Self::NormalFlat => "Flat Normal (0.5, 0.5, 1.0)",
            Self::UvGrid => "UV Checker Grid",
            Self::Black => "Black (0.0)",
            Self::White => "White (1.0)",
        }
    }

    pub const ALL: [TexturePattern; 5] = [
        Self::MidGray,
        Self::NormalFlat,
        Self::UvGrid,
        Self::Black,
        Self::White,
    ];
}

/// Programmatic texture template definition (generates EXR/PNG/TIFF/JPEG directly in Rust).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureTemplate {
    pub name: String,
    pub filename_stem: String,
    pub format: TextureFileFormat,
    pub width: u32,
    pub height: u32,
    pub pattern: TexturePattern,
    #[serde(default)]
    pub exr_compression: ExrCompression,
    pub target_subfolder: String,
}

pub fn default_texture_templates() -> Vec<TextureTemplate> {
    vec![
        TextureTemplate {
            name: "4K Mid-Gray EXR (ZIP16)".into(),
            filename_stem: "base_4k_midgray".into(),
            format: TextureFileFormat::Exr,
            width: 4096,
            height: 4096,
            pattern: TexturePattern::MidGray,
            exr_compression: ExrCompression::Zip16,
            target_subfolder: "Textures".into(),
        },
        TextureTemplate {
            name: "2K UV Checker PNG".into(),
            filename_stem: "uv_checker_2k".into(),
            format: TextureFileFormat::Png,
            width: 2048,
            height: 2048,
            pattern: TexturePattern::UvGrid,
            exr_compression: ExrCompression::Zip16,
            target_subfolder: "Textures".into(),
        },
        TextureTemplate {
            name: "4K Flat Normal PNG".into(),
            filename_stem: "normal_flat_4k".into(),
            format: TextureFileFormat::Png,
            width: 4096,
            height: 4096,
            pattern: TexturePattern::NormalFlat,
            exr_compression: ExrCompression::Zip16,
            target_subfolder: "Textures".into(),
        },
        TextureTemplate {
            name: "2K Displacement EXR (PIZ)".into(),
            filename_stem: "disp_2k_zero".into(),
            format: TextureFileFormat::Exr,
            width: 2048,
            height: 2048,
            pattern: TexturePattern::MidGray,
            exr_compression: ExrCompression::Piz,
            target_subfolder: "Textures".into(),
        },
    ]
}

/// A discovered file inside the user's file-driven Templates library folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredTemplateFile {
    pub display_name: String,
    pub path: PathBuf,
    pub extension: String,
    pub suggested_subfolder: String,
}

/// Persistent entry in the Project History list (removing it never deletes disk files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub name: String,
    pub root_dir: PathBuf,
    pub template_name: String,
    pub created_at: String,
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

pub const LAUNCHABLE_PROJECT_EXTENSIONS: &[&str] = &[
    "blend", "ma", "mb", "hip", "hiplc", "hipnc", "usd", "usda", "usdc", "c4d", "aep", "nk",
    "drp", "cv", "prproj", "psd", "kra", "spp",
];

pub fn default_templates_dir() -> PathBuf {
    ProjectDirs::from("com", "renderwalk", "TD-Tool")
        .map(|d| d.data_local_dir().join("Templates"))
        .unwrap_or_else(|| PathBuf::from("Templates"))
}

pub fn suggest_subfolder_for_ext(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "blend" => "Blender",
        "exr" | "png" | "jpg" | "jpeg" | "tif" | "tiff" | "hdr" | "psd" => "Textures",
        "drp" | "nk" | "aep" | "cv" | "prproj" => "CompEdit",
        "ma" | "mb" | "hip" | "hiplc" | "c4d" | "usd" | "usda" | "usdc" => "03_Scenes",
        _ => "",
    }
}

/// Scan the file-driven Templates directory and list every template file available.
pub fn scan_template_library(templates_dir: &Path) -> Vec<DiscoveredTemplateFile> {
    if !templates_dir.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for entry in WalkDir::new(templates_dir)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .flatten()
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('.') {
            continue;
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        let rel = path
            .strip_prefix(templates_dir)
            .unwrap_or(path)
            .display()
            .to_string();
        found.push(DiscoveredTemplateFile {
            display_name: rel,
            path: path.to_path_buf(),
            suggested_subfolder: suggest_subfolder_for_ext(&ext).to_string(),
            extension: ext,
        });
    }
    found.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
    });
    found
}

/// Scan a project directory for launchable DCC project files (`.blend`, `.drp`, `.cv`, `.nk`, `.aep`, etc.).
pub fn scan_project_files(project_dir: &Path) -> Vec<PathBuf> {
    if !project_dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(project_dir)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .flatten()
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && LAUNCHABLE_PROJECT_EXTENSIONS.contains(&ext.to_lowercase().as_str())
        {
            files.push(p.to_path_buf());
        }
    }
    files.sort();
    files
}

fn sample_pattern_f32(pattern: TexturePattern, x: u32, y: u32, w: u32, h: u32) -> (f32, f32, f32) {
    match pattern {
        TexturePattern::MidGray => (0.5, 0.5, 0.5),
        TexturePattern::NormalFlat => (0.5, 0.5, 1.0),
        TexturePattern::Black => (0.0, 0.0, 0.0),
        TexturePattern::White => (1.0, 1.0, 1.0),
        TexturePattern::UvGrid => {
            let tiles = 16u32;
            let tx = (x * tiles) / w.max(1);
            let ty = (y * tiles) / h.max(1);
            let is_light = (tx + ty).is_multiple_of(2);
            let u = x as f32 / w.max(1) as f32;
            let v = y as f32 / h.max(1) as f32;
            if is_light {
                (0.25 + 0.55 * u, 0.25 + 0.55 * v, 0.35)
            } else {
                (0.10 + 0.20 * u, 0.10 + 0.20 * v, 0.14)
            }
        }
    }
}

/// Pick a non-colliding file path in `dir` (`name.ext`, `name_1.ext`, `name_2.ext`, ...).
fn unique_file_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = dir.join(format!("{stem}.{ext}"));
    if !base.exists() {
        return base;
    }
    for i in 1..=999 {
        let candidate = dir.join(format!("{stem}_{i}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_new.{ext}"))
}

/// Generate a programmatic texture directly into `dest_dir` (without appending `target_subfolder`),
/// auto-numbering the filename if a file with that name already exists.
pub fn generate_texture_in_dir(
    tpl: &TextureTemplate,
    dest_dir: &Path,
) -> Result<PathBuf, ProjectOsError> {
    if tpl.width == 0 || tpl.height == 0 || tpl.width > 16384 || tpl.height > 16384 {
        return Err(ProjectOsError::InvalidDimensions(tpl.width, tpl.height));
    }
    fs::create_dir_all(dest_dir)?;

    let stem = if tpl.filename_stem.trim().is_empty() {
        "texture"
    } else {
        tpl.filename_stem.trim()
    };
    let out_path = unique_file_path(dest_dir, stem, tpl.format.extension());

    match tpl.format {
        TextureFileFormat::Exr => {
            use exr::prelude::*;
            let w = tpl.width as usize;
            let h = tpl.height as usize;
            let pattern = tpl.pattern;
            let encoding = Encoding {
                compression: tpl.exr_compression.to_exr_crate(),
                blocks: Blocks::ScanLines,
                line_order: LineOrder::Increasing,
            };
            let layer = Layer::new(
                (w, h),
                LayerAttributes::named("rgba"),
                encoding,
                SpecificChannels::rgba(|Vec2(x, y)| {
                    let (r, g, b) = sample_pattern_f32(pattern, x as u32, y as u32, tpl.width, tpl.height);
                    (r, g, b, 1.0f32)
                }),
            );
            Image::from_layer(layer)
                .write()
                .to_file(&out_path)
                .map_err(|e| ProjectOsError::Exr(e.to_string()))?;
        }
        TextureFileFormat::Png | TextureFileFormat::Tiff | TextureFileFormat::Jpeg => {
            let mut img = RgbaImage::new(tpl.width, tpl.height);
            for (x, y, px) in img.enumerate_pixels_mut() {
                let (r, g, b) = sample_pattern_f32(tpl.pattern, x, y, tpl.width, tpl.height);
                *px = Rgba([
                    (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                    (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]);
            }
            match tpl.format {
                TextureFileFormat::Png => img.save_with_format(&out_path, ImageFormat::Png)?,
                TextureFileFormat::Tiff => img.save_with_format(&out_path, ImageFormat::Tiff)?,
                TextureFileFormat::Jpeg => {
                    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
                    rgb.save_with_format(&out_path, ImageFormat::Jpeg)?;
                }
                TextureFileFormat::Exr => unreachable!(),
            }
        }
    }

    Ok(out_path)
}

/// Generate a programmatic texture (including native OpenEXR with configurable compression!).
pub fn generate_texture_file(
    tpl: &TextureTemplate,
    project_root: &Path,
) -> Result<PathBuf, ProjectOsError> {
    let out_dir = if tpl.target_subfolder.trim().is_empty() {
        project_root.to_path_buf()
    } else {
        project_root.join(tpl.target_subfolder.trim())
    };
    generate_texture_in_dir(tpl, &out_dir)
}

/// Copy a file-driven template directly into `dest_dir` (auto-numbering if needed to avoid overwrite).
pub fn copy_template_file_to_dir(
    tpl: &DiscoveredTemplateFile,
    dest_dir: &Path,
) -> Result<PathBuf, ProjectOsError> {
    if !tpl.path.is_file() {
        return Err(ProjectOsError::MissingTemplate(tpl.path.clone()));
    }
    fs::create_dir_all(dest_dir)?;
    let stem = tpl
        .path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "starter".into());
    let ext = if tpl.extension.is_empty() {
        tpl.path
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        tpl.extension.clone()
    };
    let dest_path = if ext.is_empty() {
        dest_dir.join(&stem)
    } else {
        unique_file_path(dest_dir, &stem, &ext)
    };
    fs::copy(&tpl.path, &dest_path)?;
    Ok(dest_path)
}

/// Copy a file-driven template into the newly created project (in its suggested subfolder).
pub fn copy_template_file_into_project(
    tpl: &DiscoveredTemplateFile,
    project_root: &Path,
    project_name: &str,
) -> Result<PathBuf, ProjectOsError> {
    if !tpl.path.is_file() {
        return Err(ProjectOsError::MissingTemplate(tpl.path.clone()));
    }
    let dest_dir = if tpl.suggested_subfolder.is_empty() {
        project_root.to_path_buf()
    } else {
        let candidate = project_root.join(&tpl.suggested_subfolder);
        if candidate.is_dir() {
            candidate
        } else {
            fs::create_dir_all(&candidate)?;
            candidate
        }
    };

    let orig_name = tpl
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("{project_name}.{}", tpl.extension));
    let dest_path = dest_dir.join(orig_name);
    fs::copy(&tpl.path, &dest_path)?;
    Ok(dest_path)
}

/// Create or configure a `.blend` file inside a specific `dest_dir` using headless Blender CLI.
pub fn configure_blender_file_in_dir(
    blender_hint: Option<&Path>,
    template_blend: Option<&Path>,
    project_root: &Path,
    dest_dir: &Path,
    stem: &str,
) -> Result<PathBuf, ProjectOsError> {
    let blender = blender_hint
        .filter(|p| !p.as_os_str().is_empty())
        .map(resolve_executable_path)
        .filter(|p| p.is_file())
        .or_else(|| detect_renderer_executable(RendererKind::Blender))
        .ok_or(ProjectOsError::MissingBlender)?;

    fs::create_dir_all(dest_dir)?;

    let render_rel = if project_root.join("Render").is_dir() {
        if dest_dir == project_root {
            "//Render/render_"
        } else {
            "//../Render/render_"
        }
    } else if project_root.join("05_Renders").is_dir() {
        "//../05_Renders/render_"
    } else if project_root.join("Renders").is_dir() {
        "//../Renders/render_"
    } else {
        "//render_"
    };

    let safe_name = if stem.trim().is_empty() {
        "scene"
    } else {
        stem.trim()
    };
    let out_blend = unique_file_path(dest_dir, safe_name, "blend");
    let out_escaped = out_blend
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");

    let py_expr = format!(
        "import bpy; \
         bpy.context.scene.render.filepath = '{render_rel}'; \
         bpy.ops.wm.save_as_mainfile(filepath=\"{out_escaped}\")"
    );

    let mut cmd = Command::new(&blender);
    cmd.arg("-b");
    if let Some(tpl) = template_blend
        && tpl.is_file()
    {
        cmd.arg(tpl);
    }
    let output = cmd.args(["--python-expr", &py_expr]).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ProjectOsError::BlenderFailed(if stderr.is_empty() {
            format!("Blender exited with {}", output.status)
        } else {
            stderr
        }));
    }

    Ok(out_blend)
}

/// Create or configure a `.blend` file using headless Blender CLI so its render output
/// path points cleanly to the project's Render folder and uses relative paths.
pub fn configure_blender_project_file(
    blender_hint: Option<&Path>,
    template_blend: Option<&Path>,
    project_root: &Path,
    project_name: &str,
) -> Result<PathBuf, ProjectOsError> {
    let blend_dir = if project_root.join("Blender").is_dir() {
        project_root.join("Blender")
    } else if project_root.join("03_Scenes").is_dir() {
        project_root.join("03_Scenes")
    } else {
        project_root.to_path_buf()
    };
    configure_blender_file_in_dir(
        blender_hint,
        template_blend,
        project_root,
        &blend_dir,
        project_name,
    )
}

/// Launch a file or reveal a directory in its native OS application (macOS, Windows, Linux).
pub fn open_with_system(path: &Path) -> Result<(), ProjectOsError> {
    if !path.exists() {
        return Err(ProjectOsError::LaunchFailed(format!(
            "Path does not exist: {}",
            path.display()
        )));
    }

    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(path).status();

    #[cfg(target_os = "windows")]
    let status = Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(path)
        .status();

    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(path).status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(ProjectOsError::LaunchFailed(format!("Exited with {s}"))),
        Err(e) => Err(ProjectOsError::LaunchFailed(e.to_string())),
    }
}

pub fn now_display_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M").to_string()
}

/// Returns true if the file can be opened directly in TD-Tool's built-in Media Viewer.
pub fn is_media_viewer_compatible(path: &Path) -> bool {
    path.is_file() && (is_video_file(path) || is_image_file(path))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub has_children: bool,
    pub is_media_viewable: bool,
}

/// Build a flattened, naturally-sorted live directory tree for the IDE Current Project explorer.
pub fn build_project_file_tree(
    root: &Path,
    expanded_dirs: &HashSet<PathBuf>,
) -> Vec<ProjectTreeEntry> {
    fn walk_level(
        dir: &Path,
        depth: usize,
        expanded_dirs: &HashSet<PathBuf>,
        out: &mut Vec<ProjectTreeEntry>,
    ) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        let mut dirs: Vec<(String, PathBuf)> = Vec::new();
        let mut files: Vec<(String, PathBuf)> = Vec::new();

        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                dirs.push((name, path));
            } else if path.is_file() {
                files.push((name, path));
            }
        }

        dirs.sort_by(|a, b| natural_cmp(&a.0, &b.0));
        files.sort_by(|a, b| natural_cmp(&a.0, &b.0));

        for (name, path) in dirs {
            let is_expanded = expanded_dirs.contains(&path);
            let has_children = fs::read_dir(&path)
                .ok()
                .map(|mut it| {
                    it.any(|e| {
                        e.ok()
                            .is_some_and(|en| !en.file_name().to_string_lossy().starts_with('.'))
                    })
                })
                .unwrap_or(false);
            out.push(ProjectTreeEntry {
                path: path.clone(),
                name,
                depth,
                is_dir: true,
                is_expanded,
                has_children,
                is_media_viewable: false,
            });
            if is_expanded && depth < 12 {
                walk_level(&path, depth + 1, expanded_dirs, out);
            }
        }

        for (name, path) in files {
            let is_media_viewable = is_media_viewer_compatible(&path);
            out.push(ProjectTreeEntry {
                path,
                name,
                depth,
                is_dir: false,
                is_expanded: false,
                has_children: false,
                is_media_viewable,
            });
        }
    }

    let mut out = Vec::new();
    if root.is_dir() {
        walk_level(root, 0, expanded_dirs, &mut out);
    }
    out
}

/// Collect all folders inside `root` (including `root` itself) for quick "Move to Folder" selection.
pub fn list_project_subfolders(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if !root.is_dir() {
        return dirs;
    }
    dirs.push(root.to_path_buf());
    for entry in WalkDir::new(root)
        .min_depth(1)
        .max_depth(6)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_dir()
            && !entry.file_name().to_string_lossy().starts_with('.')
        {
            dirs.push(entry.into_path());
        }
    }
    dirs.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    dirs
}

#[derive(Debug, Clone)]
pub struct FileEntryProperties {
    pub path: PathBuf,
    pub relative_path: String,
    pub name: String,
    pub is_dir: bool,
    pub kind_label: String,
    pub extension: String,
    pub size_bytes: u64,
    pub modified_at: String,
    pub created_at: String,
    pub direct_children: usize,
    pub total_files: usize,
    pub is_media_viewable: bool,
    pub image_dimensions: Option<(u32, u32)>,
    pub exr_layers: Vec<String>,
}

fn fmt_sys_time(t: std::io::Result<std::time::SystemTime>) -> String {
    match t {
        Ok(st) => {
            let dt: DateTime<Local> = st.into();
            dt.format("%Y-%m-%d %H:%M:%S").to_string()
        }
        Err(_) => "Unknown".into(),
    }
}

fn classify_file_kind(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "Folder".into();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if is_video_file(path) {
        return format!("Video ({})", ext.to_uppercase());
    }
    if ext == "exr" {
        return "OpenEXR Image".into();
    }
    if is_image_file(path) {
        return format!("Image ({})", ext.to_uppercase());
    }
    match ext.as_str() {
        "blend" => "Blender Scene".into(),
        "ma" | "mb" => "Maya Scene".into(),
        "hip" | "hiplc" | "hipnc" => "Houdini Scene".into(),
        "usd" | "usda" | "usdc" => "USD Stage".into(),
        "c4d" => "Cinema 4D Project".into(),
        "aep" => "After Effects Project".into(),
        "nk" => "Nuke Script".into(),
        "drp" => "DaVinci Resolve Project".into(),
        "cv" => "Cavalry Project".into(),
        "cube" => "Color LUT (.cube)".into(),
        "py" => "Python Script".into(),
        "json" | "md" | "txt" | "csv" => format!("Document ({})", ext.to_uppercase()),
        "" => "File".into(),
        other => format!("{} File", other.to_uppercase()),
    }
}

/// Inspect detailed properties for any selected file or folder inside a project.
pub fn inspect_entry_properties(path: &Path, project_root: &Path) -> Option<FileEntryProperties> {
    let meta = fs::metadata(path).ok()?;
    let is_dir = meta.is_dir();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    let relative_path = path
        .strip_prefix(project_root)
        .map(|r| {
            let s = r.display().to_string();
            if s.is_empty() { ".".into() } else { s }
        })
        .unwrap_or_else(|_| path.display().to_string());
    let extension = if is_dir {
        String::new()
    } else {
        path.extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };

    let (size_bytes, direct_children, total_files) = if is_dir {
        let direct = fs::read_dir(path)
            .ok()
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .count()
            })
            .unwrap_or(0);
        let mut total_sz = 0u64;
        let mut count_files = 0usize;
        for entry in WalkDir::new(path).max_depth(8).into_iter().flatten() {
            if entry.file_type().is_file()
                && !entry.file_name().to_string_lossy().starts_with('.')
            {
                count_files += 1;
                if let Ok(m) = entry.metadata() {
                    total_sz = total_sz.saturating_add(m.len());
                }
            }
        }
        (total_sz, direct, count_files)
    } else {
        (meta.len(), 0, 1)
    };

    let image_dimensions = if !is_dir && is_image_file(path) {
        image::image_dimensions(path).ok()
    } else {
        None
    };

    let exr_layers = if !is_dir && extension == "exr" {
        inspect_exr_layers(path)
            .into_iter()
            .map(|l| l.name)
            .collect()
    } else {
        Vec::new()
    };

    Some(FileEntryProperties {
        path: path.to_path_buf(),
        relative_path,
        name,
        is_dir,
        kind_label: classify_file_kind(path, is_dir),
        extension,
        size_bytes,
        modified_at: fmt_sys_time(meta.modified()),
        created_at: fmt_sys_time(meta.created()),
        direct_children,
        total_files,
        is_media_viewable: is_media_viewer_compatible(path),
        image_dimensions,
        exr_layers,
    })
}

/// Rename a file or folder inside the current project.
pub fn rename_project_entry(path: &Path, new_name: &str) -> Result<PathBuf, ProjectOsError> {
    let clean = new_name.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean == "."
        || clean == ".."
    {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid file or folder name",
        )));
    }
    let parent = path.parent().ok_or_else(|| {
        ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Cannot rename filesystem root",
        ))
    })?;
    let dest = parent.join(clean);
    if dest == path {
        return Ok(dest);
    }
    if dest.exists() {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("'{clean}' already exists in this folder"),
        )));
    }
    fs::rename(path, &dest)?;
    Ok(dest)
}

/// Move a file or folder into `dest_dir` (preventing moving a folder into itself).
pub fn move_project_entry(path: &Path, dest_dir: &Path) -> Result<PathBuf, ProjectOsError> {
    if !dest_dir.is_dir() {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Destination folder does not exist",
        )));
    }
    let name = path.file_name().ok_or_else(|| {
        ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid source path",
        ))
    })?;
    if path.is_dir()
        && let (Ok(c_src), Ok(c_dst)) = (fs::canonicalize(path), fs::canonicalize(dest_dir))
        && (c_dst == c_src || c_dst.starts_with(&c_src))
    {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Cannot move a folder into itself",
        )));
    }
    let dest = dest_dir.join(name);
    if dest == path {
        return Ok(dest);
    }
    if dest.exists() {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("'{}' already exists in destination", name.to_string_lossy()),
        )));
    }
    fs::rename(path, &dest)?;
    Ok(dest)
}

/// Create a new subfolder inside `parent_dir`.
pub fn create_project_subfolder(parent_dir: &Path, name: &str) -> Result<PathBuf, ProjectOsError> {
    let clean = name.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean == "."
        || clean == ".."
    {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid folder name",
        )));
    }
    let dest = parent_dir.join(clean);
    if dest.exists() {
        return Err(ProjectOsError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("Folder '{clean}' already exists"),
        )));
    }
    fs::create_dir_all(&dest)?;
    Ok(dest)
}

/// Permanently delete a file or folder inside the project.
pub fn delete_project_entry(path: &Path) -> Result<(), ProjectOsError> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn generates_compressed_exr_and_uv_grid_png_textures() {
        let dir = tempdir().unwrap();

        let exr_tpl = TextureTemplate {
            name: "Test EXR".into(),
            filename_stem: "test_gray".into(),
            format: TextureFileFormat::Exr,
            width: 64,
            height: 32,
            pattern: TexturePattern::MidGray,
            exr_compression: ExrCompression::Zip16,
            target_subfolder: "Textures".into(),
        };
        let exr_path = generate_texture_file(&exr_tpl, dir.path()).unwrap();
        assert!(exr_path.is_file());
        let decoded_exr = image::open(&exr_path).unwrap();
        assert_eq!(decoded_exr.width(), 64);
        assert_eq!(decoded_exr.height(), 32);

        let png_tpl = TextureTemplate {
            name: "Test UV".into(),
            filename_stem: "test_uv".into(),
            format: TextureFileFormat::Png,
            width: 128,
            height: 128,
            pattern: TexturePattern::UvGrid,
            exr_compression: ExrCompression::Zip16,
            target_subfolder: "Textures".into(),
        };
        let png_path = generate_texture_file(&png_tpl, dir.path()).unwrap();
        assert!(png_path.is_file());
        let decoded_png = image::open(&png_path).unwrap();
        assert_eq!(decoded_png.width(), 128);
        assert_eq!(decoded_png.height(), 128);
    }

    #[test]
    fn scans_file_driven_template_library_and_project_files() {
        let tpl_dir = tempdir().unwrap();
        fs::create_dir_all(tpl_dir.path().join("Blender")).unwrap();
        fs::write(tpl_dir.path().join("Blender/ArchViz.blend"), "dummy").unwrap();
        fs::write(tpl_dir.path().join("Motion.cv"), "dummy").unwrap();
        fs::write(tpl_dir.path().join(".DS_Store"), "ignore").unwrap();

        let templates = scan_template_library(tpl_dir.path());
        assert_eq!(templates.len(), 2);
        assert!(templates.iter().any(|t| t.suggested_subfolder == "Blender"));
        assert!(templates.iter().any(|t| t.suggested_subfolder == "CompEdit"));

        let proj_dir = tempdir().unwrap();
        fs::create_dir_all(proj_dir.path().join("Blender")).unwrap();
        let copied = copy_template_file_into_project(
            templates.iter().find(|t| t.extension == "blend").unwrap(),
            proj_dir.path(),
            "Shot01",
        )
        .unwrap();
        assert!(copied.is_file());

        let found_files = scan_project_files(proj_dir.path());
        assert_eq!(found_files.len(), 1);
        assert_eq!(found_files[0], copied);
    }

    #[test]
    fn explores_inspects_renames_moves_and_deletes_project_entries() {
        let root = tempdir().unwrap();
        let render_dir = create_project_subfolder(root.path(), "Render").unwrap();
        let archive_dir = create_project_subfolder(root.path(), "Archive").unwrap();

        let img_path = render_dir.join("shot_0001.png");
        RgbaImage::from_pixel(32, 16, Rgba([100, 150, 200, 255]))
            .save(&img_path)
            .unwrap();
        let blend_path = root.path().join("hero.blend");
        fs::write(&blend_path, b"BLENDER").unwrap();

        let mut expanded = HashSet::new();
        expanded.insert(render_dir.clone());
        let tree = build_project_file_tree(root.path(), &expanded);
        assert!(tree.iter().any(|e| e.name == "shot_0001.png" && e.is_media_viewable));
        assert!(tree.iter().any(|e| e.name == "hero.blend" && !e.is_media_viewable));

        let props = inspect_entry_properties(&img_path, root.path()).unwrap();
        assert_eq!(props.image_dimensions, Some((32, 16)));
        assert!(props.is_media_viewable);

        let renamed = rename_project_entry(&img_path, "shot_0002.png").unwrap();
        assert!(renamed.is_file());
        let moved = move_project_entry(&renamed, &archive_dir).unwrap();
        assert_eq!(moved, archive_dir.join("shot_0002.png"));
        assert!(moved.is_file());

        delete_project_entry(&moved).unwrap();
        assert!(!moved.exists());
    }
}
