use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::Local;
use directories::ProjectDirs;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RenameError {
    #[error("Source directory does not exist: {0}")]
    MissingSource(PathBuf),
    #[error("Destination directory is required when 'Copy to destination' is enabled")]
    MissingDestination,
    #[error("Invalid regular expression: {0}")]
    InvalidRegex(#[from] regex::Error),
    #[error("Rename plan contains conflicts: {0}")]
    ConflictsPresent(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Separator {
    Underscore,
    Dash,
    Dot,
    None,
}

impl Separator {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Underscore => "_",
            Self::Dash => "-",
            Self::Dot => ".",
            Self::None => "",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Underscore => "_ (underscore)",
            Self::Dash => "- (dash)",
            Self::Dot => ". (dot)",
            Self::None => "none",
        }
    }

    pub const ALL: [Separator; 4] = [Self::Underscore, Self::Dash, Self::Dot, Self::None];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortOrder {
    NaturalAsc,
    NaturalDesc,
    NameAsc,
    ModifiedAsc,
    ModifiedDesc,
}

impl SortOrder {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NaturalAsc => "Natural (1, 2, 10)",
            Self::NaturalDesc => "Natural Reverse",
            Self::NameAsc => "Alphabetical",
            Self::ModifiedAsc => "Modified (Oldest)",
            Self::ModifiedDesc => "Modified (Newest)",
        }
    }

    pub const ALL: [SortOrder; 5] = [
        Self::NaturalAsc,
        Self::NaturalDesc,
        Self::NameAsc,
        Self::ModifiedAsc,
        Self::ModifiedDesc,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameMode {
    Sequential {
        new_name: String,
        start_num: i64,
        step: i64,
        padding: usize,
        separator: Separator,
    },
    PrefixSuffix {
        prefix: String,
        suffix: String,
        find: String,
        replace: String,
        use_regex: bool,
    },
}

#[derive(Debug, Clone)]
pub struct RenameConfig {
    pub source_dir: PathBuf,
    pub copy_to_dest: bool,
    pub dest_dir: Option<PathBuf>,
    pub mode: RenameMode,
    pub extension_filter: String,
    pub include_hidden: bool,
    pub sort_order: SortOrder,
}

impl Default for RenameConfig {
    fn default() -> Self {
        Self {
            source_dir: PathBuf::new(),
            copy_to_dest: false,
            dest_dir: None,
            mode: RenameMode::Sequential {
                new_name: "shot".into(),
                start_num: 1,
                step: 1,
                padding: 4,
                separator: Separator::Underscore,
            },
            extension_filter: String::new(),
            include_hidden: false,
            sort_order: SortOrder::NaturalAsc,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameStatus {
    Ready,
    Unchanged,
    Conflict(String),
}

#[derive(Debug, Clone)]
pub struct PlannedRename {
    pub source: PathBuf,
    pub target: PathBuf,
    pub original_name: String,
    pub new_name: String,
    pub status: RenameStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutedOp {
    pub source: PathBuf,
    pub target: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameBatch {
    pub was_copy: bool,
    pub ops: Vec<ExecutedOp>,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub description: String,
}

pub fn rename_undo_history_path() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "renderwalk", "TD-Tool")?;
    Some(dirs.config_dir().join("rename_undo_history.json"))
}

pub fn load_rename_undo_history_from(path: &Path) -> Vec<RenameBatch> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<RenameBatch>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_rename_undo_history_to(path: &Path, history: &[RenameBatch]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(history)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(path, json)
}

pub fn load_rename_undo_history() -> Vec<RenameBatch> {
    rename_undo_history_path()
        .map(|p| load_rename_undo_history_from(&p))
        .unwrap_or_default()
}

pub fn save_rename_undo_history(history: &[RenameBatch]) {
    if let Some(path) = rename_undo_history_path() {
        let trimmed = if history.len() > 30 {
            &history[history.len() - 30..]
        } else {
            history
        };
        let _ = save_rename_undo_history_to(&path, trimmed);
    }
}

/// Natural sort comparator so `frame_2.png` comes before `frame_10.png`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();

    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ac), Some(&bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut an = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        an.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut bn = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        bn.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let at = an.trim_start_matches('0');
                let bt = bn.trim_start_matches('0');
                let num_ord = at.len().cmp(&bt.len()).then_with(|| at.cmp(bt));
                if num_ord != Ordering::Equal {
                    return num_ord;
                }
                if an.len() != bn.len() {
                    return an.len().cmp(&bn.len());
                }
            }
            (Some(_), Some(_)) => {
                let ac = ai.next().unwrap();
                let bc = bi.next().unwrap();
                let ord = ac.to_lowercase().cmp(bc.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn split_stem_ext(filename: &str) -> (&str, Option<&str>) {
    // Handle hidden files like `.gitignore` cleanly
    if let Some(dot_idx) = filename.rfind('.')
        && dot_idx > 0
        && dot_idx < filename.len() - 1
    {
        return (&filename[..dot_idx], Some(&filename[dot_idx + 1..]));
    }
    (filename, None)
}

fn format_number(n: i64, padding: usize) -> String {
    if n < 0 {
        format!("-{:0width$}", n.unsigned_abs(), width = padding)
    } else {
        format!("{n:0width$}", width = padding)
    }
}

pub fn transform_filename(
    original_name: &str,
    mode: &RenameMode,
    index: usize,
) -> Result<String, RenameError> {
    let (stem, ext) = split_stem_ext(original_name);
    let new_stem = match mode {
        RenameMode::Sequential {
            new_name,
            start_num,
            step,
            padding,
            separator,
        } => {
            let num = start_num.saturating_add(step.saturating_mul(index as i64));
            let padded = format_number(num, *padding);
            let sep = if new_name.is_empty() {
                ""
            } else {
                separator.as_str()
            };
            format!("{new_name}{sep}{padded}")
        }
        RenameMode::PrefixSuffix {
            prefix,
            suffix,
            find,
            replace,
            use_regex,
        } => {
            let replaced = if find.is_empty() {
                stem.to_string()
            } else if *use_regex {
                let re = Regex::new(find)?;
                re.replace_all(stem, replace.as_str()).into_owned()
            } else {
                stem.replace(find, replace)
            };
            format!("{prefix}{replaced}{suffix}")
        }
    };

    Ok(match ext {
        Some(e) => format!("{new_stem}.{e}"),
        None => new_stem,
    })
}

pub fn preview_example(mode: &RenameMode) -> Result<String, RenameError> {
    transform_filename("filename.exr", mode, 0)
}

fn parse_extension_filter(filter: &str) -> HashSet<String> {
    filter
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|s| s.trim().trim_start_matches('.').to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn plan_rename(cfg: &RenameConfig) -> Result<Vec<PlannedRename>, RenameError> {
    if cfg.source_dir.as_os_str().is_empty() || !cfg.source_dir.is_dir() {
        return Err(RenameError::MissingSource(cfg.source_dir.clone()));
    }
    let target_dir = if cfg.copy_to_dest {
        match &cfg.dest_dir {
            Some(d) if !d.as_os_str().is_empty() => d.clone(),
            _ => return Err(RenameError::MissingDestination),
        }
    } else {
        cfg.source_dir.clone()
    };

    let ext_filter = parse_extension_filter(&cfg.extension_filter);

    struct FileEntry {
        path: PathBuf,
        name: String,
        modified: SystemTime,
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(&cfg.source_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !cfg.include_hidden && name.starts_with('.') {
            continue;
        }
        if !ext_filter.is_empty() {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !ext_filter.contains(&ext) {
                continue;
            }
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        entries.push(FileEntry {
            path,
            name,
            modified,
        });
    }

    match cfg.sort_order {
        SortOrder::NaturalAsc => entries.sort_by(|a, b| natural_cmp(&a.name, &b.name)),
        SortOrder::NaturalDesc => entries.sort_by(|a, b| natural_cmp(&b.name, &a.name)),
        SortOrder::NameAsc => entries.sort_by(|a, b| a.name.cmp(&b.name)),
        SortOrder::ModifiedAsc => entries.sort_by_key(|a| a.modified),
        SortOrder::ModifiedDesc => entries.sort_by_key(|a| std::cmp::Reverse(a.modified)),
    }

    let source_set: HashSet<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
    let mut seen_targets: HashSet<String> = HashSet::new();
    let mut planned = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.into_iter().enumerate() {
        let new_name = transform_filename(&entry.name, &cfg.mode, idx)?;
        let target = target_dir.join(&new_name);
        let key = target.to_string_lossy().to_lowercase();

        let status = if new_name.is_empty()
            || new_name.contains('/')
            || new_name.contains('\\')
        {
            RenameStatus::Conflict("Invalid target filename".into())
        } else if !seen_targets.insert(key) {
            RenameStatus::Conflict("Duplicate target name in batch".into())
        } else if !cfg.copy_to_dest && target == entry.path {
            RenameStatus::Unchanged
        } else if target.exists() && (cfg.copy_to_dest || !source_set.contains(&target)) {
            RenameStatus::Conflict("Target file already exists on disk".into())
        } else {
            RenameStatus::Ready
        };

        planned.push(PlannedRename {
            source: entry.path,
            target,
            original_name: entry.name,
            new_name,
            status,
        });
    }

    Ok(planned)
}

pub fn execute_rename(
    cfg: &RenameConfig,
    plan: &[PlannedRename],
) -> Result<RenameBatch, RenameError> {
    if let Some(conflict) = plan
        .iter()
        .find(|p| matches!(p.status, RenameStatus::Conflict(_)))
    {
        return Err(RenameError::ConflictsPresent(format!(
            "{} -> {}",
            conflict.original_name, conflict.new_name
        )));
    }

    let actionable: Vec<&PlannedRename> = plan
        .iter()
        .filter(|p| p.status == RenameStatus::Ready)
        .collect();

    if cfg.copy_to_dest {
        if let Some(dest) = &cfg.dest_dir {
            fs::create_dir_all(dest)?;
        }
        let mut ops = Vec::with_capacity(actionable.len());
        for item in actionable {
            fs::copy(&item.source, &item.target)?;
            ops.push(ExecutedOp {
                source: item.source.clone(),
                target: item.target.clone(),
            });
        }
        return Ok(RenameBatch {
            was_copy: true,
            description: format!("Copied {} file(s)", ops.len()),
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            ops,
        });
    }

    // Two-phase rename prevents collisions when shifting frame numbers (e.g. 001..010 -> 002..011)
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut staged: Vec<(PathBuf, &PlannedRename)> = Vec::with_capacity(actionable.len());

    for (i, item) in actionable.iter().enumerate() {
        let tmp_name = format!(".tdtool_tmp_{stamp}_{i}");
        let tmp_path = item
            .source
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(tmp_name);
        fs::rename(&item.source, &tmp_path)?;
        staged.push((tmp_path, item));
    }

    let mut ops = Vec::with_capacity(staged.len());
    for (tmp_path, item) in staged {
        fs::rename(&tmp_path, &item.target)?;
        ops.push(ExecutedOp {
            source: item.source.clone(),
            target: item.target.clone(),
        });
    }

    Ok(RenameBatch {
        was_copy: false,
        description: format!("Renamed {} file(s)", ops.len()),
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        ops,
    })
}

pub fn undo_rename(batch: &RenameBatch) -> Result<usize, RenameError> {
    if batch.was_copy {
        let mut removed = 0;
        for op in &batch.ops {
            if op.target.exists() {
                fs::remove_file(&op.target)?;
                removed += 1;
            }
        }
        return Ok(removed);
    }

    // Two-phase undo for safe reversal even with overlapping frame ranges
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut staged = Vec::with_capacity(batch.ops.len());
    for (i, op) in batch.ops.iter().enumerate() {
        if !op.target.exists() {
            continue;
        }
        let tmp_name = format!(".tdtool_undo_{stamp}_{i}");
        let tmp_path = op
            .target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(tmp_name);
        fs::rename(&op.target, &tmp_path)?;
        staged.push((tmp_path, &op.source));
    }

    let count = staged.len();
    for (tmp_path, original) in staged {
        fs::rename(&tmp_path, original)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn natural_sorting_orders_numbers_properly() {
        let mut names = vec!["img_10.png", "img_2.png", "img_1.png", "img_20.png"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["img_1.png", "img_2.png", "img_10.png", "img_20.png"]);
    }

    #[test]
    fn sequential_rename_shift_and_undo() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("shot_001.exr"), "1").unwrap();
        fs::write(dir.path().join("shot_002.exr"), "2").unwrap();
        fs::write(dir.path().join("shot_003.exr"), "3").unwrap();

        // Shift frame numbers by +1 (overlapping source & target names!)
        let cfg = RenameConfig {
            source_dir: dir.path().to_path_buf(),
            mode: RenameMode::Sequential {
                new_name: "shot".into(),
                start_num: 2,
                step: 1,
                padding: 3,
                separator: Separator::Underscore,
            },
            ..Default::default()
        };

        let plan = plan_rename(&cfg).unwrap();
        assert_eq!(plan.len(), 3);
        assert!(plan.iter().all(|p| p.status == RenameStatus::Ready));

        let batch = execute_rename(&cfg, &plan).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("shot_002.exr")).unwrap(), "1");
        assert_eq!(fs::read_to_string(dir.path().join("shot_003.exr")).unwrap(), "2");
        assert_eq!(fs::read_to_string(dir.path().join("shot_004.exr")).unwrap(), "3");

        let undone = undo_rename(&batch).unwrap();
        assert_eq!(undone, 3);
        assert_eq!(fs::read_to_string(dir.path().join("shot_001.exr")).unwrap(), "1");
        assert_eq!(fs::read_to_string(dir.path().join("shot_002.exr")).unwrap(), "2");
        assert_eq!(fs::read_to_string(dir.path().join("shot_003.exr")).unwrap(), "3");
    }

    #[test]
    fn prefix_suffix_regex_handles_multi_dot() {
        let mode = RenameMode::PrefixSuffix {
            prefix: "v2_".into(),
            suffix: "_final".into(),
            find: r"draft\d+".into(),
            replace: "comp".into(),
            use_regex: true,
        };
        let out = transform_filename("scene.draft04.exr", &mode, 0).unwrap();
        assert_eq!(out, "v2_scene.comp_final.exr");
    }
}
