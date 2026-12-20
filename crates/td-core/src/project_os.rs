use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Local;
use directories::ProjectDirs;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use walkdir::WalkDir;

use crate::render_queue::{RendererKind, detect_renderer_executable, resolve_executable_path};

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

/// Generate a programmatic texture (including native OpenEXR with configurable compression!).
pub fn generate_texture_file(
    tpl: &TextureTemplate,
    project_root: &Path,
) -> Result<PathBuf, ProjectOsError> {
    if tpl.width == 0 || tpl.height == 0 || tpl.width > 16384 || tpl.height > 16384 {
        return Err(ProjectOsError::InvalidDimensions(tpl.width, tpl.height));
    }
    let out_dir = if tpl.target_subfolder.trim().is_empty() {
        project_root.to_path_buf()
    } else {
        project_root.join(tpl.target_subfolder.trim())
    };
    fs::create_dir_all(&out_dir)?;

    let stem = if tpl.filename_stem.trim().is_empty() {
        "texture"
    } else {
        tpl.filename_stem.trim()
    };
    let out_path = out_dir.join(format!("{stem}.{}", tpl.format.extension()));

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

/// Create or configure a `.blend` file using headless Blender CLI so its render output
/// path points cleanly to the project's Render folder and uses relative paths.
pub fn configure_blender_project_file(
    blender_hint: Option<&Path>,
    template_blend: Option<&Path>,
    project_root: &Path,
    project_name: &str,
) -> Result<PathBuf, ProjectOsError> {
    let blender = blender_hint
        .filter(|p| !p.as_os_str().is_empty())
        .map(resolve_executable_path)
        .filter(|p| p.is_file())
        .or_else(|| detect_renderer_executable(RendererKind::Blender))
        .ok_or(ProjectOsError::MissingBlender)?;

    let blend_dir = if project_root.join("Blender").is_dir() {
        project_root.join("Blender")
    } else if project_root.join("03_Scenes").is_dir() {
        project_root.join("03_Scenes")
    } else {
        project_root.to_path_buf()
    };
    fs::create_dir_all(&blend_dir)?;

    let render_rel = if project_root.join("Render").is_dir() {
        "//../Render/render_"
    } else if project_root.join("05_Renders").is_dir() {
        "//../05_Renders/render_"
    } else if project_root.join("Renders").is_dir() {
        "//../Renders/render_"
    } else {
        "//render_"
    };

    let safe_name = if project_name.trim().is_empty() {
        "scene"
    } else {
        project_name.trim()
    };
    let out_blend = blend_dir.join(format!("{safe_name}.blend"));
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
}
