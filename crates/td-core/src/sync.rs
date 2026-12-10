use std::collections::HashSet;
use std::fs::{self, FileTimes};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use thiserror::Error;
use walkdir::WalkDir;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("Source directory does not exist: {0}")]
    MissingSource(PathBuf),
    #[error("Target directory is not set")]
    MissingTarget,
    #[error("Source and target directories cannot be the same")]
    SameDirectory,
    #[error("Target directory cannot be inside source directory")]
    TargetInsideSource,
    #[error("Invalid extra arguments: {0}")]
    InvalidArgs(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncBackend {
    BuiltIn,
    Rsync,
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub source: PathBuf,
    pub target: PathBuf,
    pub backend: SyncBackend,
    pub delete_extraneous: bool,
    pub dry_run: bool,
    pub preserve_timestamps: bool,
    pub mac_extended_attrs: bool,
    pub rsync_path: String,
    pub extra_rsync_args: String,
    pub exclude_patterns: Vec<String>,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            source: PathBuf::new(),
            target: PathBuf::new(),
            backend: SyncBackend::BuiltIn,
            delete_extraneous: false,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            rsync_path: "rsync".to_string(),
            extra_rsync_args: String::new(),
            exclude_patterns: vec![".DS_Store".into(), "Thumbs.db".into()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    CreateDir,
    CopyNew,
    UpdateFile,
    DeleteFile,
    DeleteDir,
    SkipUnchanged,
}

#[derive(Debug, Clone)]
pub struct SyncPlanItem {
    pub relative_path: PathBuf,
    pub action: SyncAction,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SyncPlan {
    pub items: Vec<SyncPlanItem>,
    pub total_copy_bytes: u64,
    pub copy_count: usize,
    pub update_count: usize,
    pub delete_count: usize,
    pub skip_count: usize,
}

#[derive(Debug, Clone)]
pub struct SyncSummary {
    pub dry_run: bool,
    pub copied: usize,
    pub updated: usize,
    pub deleted: usize,
    pub skipped: usize,
    pub bytes_transferred: u64,
    pub elapsed_secs: f64,
}

#[derive(Debug, Clone)]
pub enum SyncEvent {
    Log(String),
    Progress {
        completed: usize,
        total: usize,
        current_item: String,
    },
    Finished(SyncSummary),
    Cancelled,
    Error(String),
}

pub fn validate_sync_paths(source: &Path, target: &Path) -> Result<(), SyncError> {
    if source.as_os_str().is_empty() || !source.is_dir() {
        return Err(SyncError::MissingSource(source.to_path_buf()));
    }
    if target.as_os_str().is_empty() {
        return Err(SyncError::MissingTarget);
    }
    let canon_src = fs::canonicalize(source)?;
    if let Ok(canon_tgt) = fs::canonicalize(target) {
        if canon_src == canon_tgt {
            return Err(SyncError::SameDirectory);
        }
        if canon_tgt.starts_with(&canon_src) {
            return Err(SyncError::TargetInsideSource);
        }
    }
    Ok(())
}

fn is_excluded(rel: &Path, excludes: &[String]) -> bool {
    for component in rel.components() {
        let name = component.as_os_str().to_string_lossy();
        for pat in excludes {
            let pat = pat.trim();
            if pat.is_empty() {
                continue;
            }
            if let Some(ext) = pat.strip_prefix("*.") {
                if name.ends_with(&format!(".{ext}")) {
                    return true;
                }
            } else if name == pat {
                return true;
            }
        }
    }
    false
}

fn files_differ(src_meta: &fs::Metadata, dst_meta: &fs::Metadata) -> bool {
    if src_meta.len() != dst_meta.len() {
        return true;
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(src_t), Ok(dst_t)) => {
            let diff = src_t
                .duration_since(dst_t)
                .or_else(|_| dst_t.duration_since(src_t))
                .unwrap_or(Duration::ZERO);
            // 2-second window accounts for FAT32/exFAT/network filesystem timestamp rounding
            diff > Duration::from_secs(2)
        }
        _ => true,
    }
}

pub fn plan_builtin_sync(opts: &SyncOptions) -> Result<SyncPlan, SyncError> {
    validate_sync_paths(&opts.source, &opts.target)?;

    let mut plan = SyncPlan::default();
    let mut source_rel_set: HashSet<PathBuf> = HashSet::new();

    for entry in WalkDir::new(&opts.source).min_depth(1).follow_links(false) {
        let entry = entry.map_err(|e| {
            SyncError::Io(std::io::Error::other(format!("Walk source failed: {e}")))
        })?;
        let rel = entry
            .path()
            .strip_prefix(&opts.source)
            .unwrap_or(entry.path())
            .to_path_buf();

        if is_excluded(&rel, &opts.exclude_patterns) {
            continue;
        }
        source_rel_set.insert(rel.clone());

        let dst_path = opts.target.join(&rel);
        let src_meta = entry.metadata().map_err(|e| {
            SyncError::Io(std::io::Error::other(format!("Metadata failed: {e}")))
        })?;

        if src_meta.is_dir() {
            if !dst_path.is_dir() {
                plan.items.push(SyncPlanItem {
                    relative_path: rel,
                    action: SyncAction::CreateDir,
                    size_bytes: 0,
                });
            }
        } else if src_meta.is_file() {
            let size = src_meta.len();
            if !dst_path.exists() {
                plan.copy_count += 1;
                plan.total_copy_bytes += size;
                plan.items.push(SyncPlanItem {
                    relative_path: rel,
                    action: SyncAction::CopyNew,
                    size_bytes: size,
                });
            } else if let Ok(dst_meta) = fs::metadata(&dst_path) {
                if dst_meta.is_file() && !files_differ(&src_meta, &dst_meta) {
                    plan.skip_count += 1;
                    plan.items.push(SyncPlanItem {
                        relative_path: rel,
                        action: SyncAction::SkipUnchanged,
                        size_bytes: size,
                    });
                } else {
                    plan.update_count += 1;
                    plan.total_copy_bytes += size;
                    plan.items.push(SyncPlanItem {
                        relative_path: rel,
                        action: SyncAction::UpdateFile,
                        size_bytes: size,
                    });
                }
            }
        }
    }

    if opts.delete_extraneous && opts.target.is_dir() {
        let mut to_delete_files = Vec::new();
        let mut to_delete_dirs = Vec::new();
        for entry in WalkDir::new(&opts.target).min_depth(1).follow_links(false) {
            let entry = entry.map_err(|e| {
                SyncError::Io(std::io::Error::other(format!("Walk target failed: {e}")))
            })?;
            let rel = entry
                .path()
                .strip_prefix(&opts.target)
                .unwrap_or(entry.path())
                .to_path_buf();
            if is_excluded(&rel, &opts.exclude_patterns) {
                continue;
            }
            if !source_rel_set.contains(&rel) {
                if entry.file_type().is_dir() {
                    to_delete_dirs.push(rel);
                } else {
                    to_delete_files.push(rel);
                }
            }
        }
        // Delete files first, then directories deepest-first
        for rel in to_delete_files {
            plan.delete_count += 1;
            plan.items.push(SyncPlanItem {
                relative_path: rel,
                action: SyncAction::DeleteFile,
                size_bytes: 0,
            });
        }
        to_delete_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for rel in to_delete_dirs {
            plan.delete_count += 1;
            plan.items.push(SyncPlanItem {
                relative_path: rel,
                action: SyncAction::DeleteDir,
                size_bytes: 0,
            });
        }
    }

    Ok(plan)
}

pub fn build_rsync_args(opts: &SyncOptions) -> Result<Vec<String>, SyncError> {
    validate_sync_paths(&opts.source, &opts.target)?;

    let mut args = Vec::new();
    if opts.mac_extended_attrs {
        args.push("-avE".to_string());
    } else {
        args.push("-av".to_string());
    }
    if opts.dry_run {
        args.push("--dry-run".to_string());
    }
    if opts.delete_extraneous {
        args.push("--delete".to_string());
    }
    for pat in &opts.exclude_patterns {
        let pat = pat.trim();
        if !pat.is_empty() {
            args.push("--exclude".to_string());
            args.push(pat.to_string());
        }
    }
    if !opts.extra_rsync_args.trim().is_empty() {
        let extra = shell_words::split(&opts.extra_rsync_args)
            .map_err(|e| SyncError::InvalidArgs(e.to_string()))?;
        args.extend(extra);
    }

    // Trailing slash on source matches original TD-Tool behavior (copy contents into target)
    let mut src_str = opts.source.to_string_lossy().to_string();
    if !src_str.ends_with('/') && !src_str.ends_with('\\') {
        src_str.push('/');
    }
    args.push(src_str);
    args.push(opts.target.to_string_lossy().to_string());
    Ok(args)
}

pub fn format_rsync_command(opts: &SyncOptions) -> String {
    let bin = if opts.rsync_path.trim().is_empty() {
        "rsync"
    } else {
        opts.rsync_path.trim()
    };
    match build_rsync_args(opts) {
        Ok(args) => format!("{bin} {}", shell_words::join(&args)),
        Err(e) => format!("({e})"),
    }
}

pub fn run_sync(opts: SyncOptions, cancel: Arc<AtomicBool>, tx: Sender<SyncEvent>) {
    match opts.backend {
        SyncBackend::BuiltIn => run_builtin_sync(opts, cancel, tx),
        SyncBackend::Rsync => run_rsync_cli(opts, cancel, tx),
    }
}

fn run_builtin_sync(opts: SyncOptions, cancel: Arc<AtomicBool>, tx: Sender<SyncEvent>) {
    let started = Instant::now();
    let _ = tx.send(SyncEvent::Log(format!(
        "{} Built-in sync: {} -> {}",
        if opts.dry_run { "[DRY RUN]" } else { "[START]" },
        opts.source.display(),
        opts.target.display()
    )));

    let plan = match plan_builtin_sync(&opts) {
        Ok(p) => p,
        Err(e) => {
            let _ = tx.send(SyncEvent::Error(e.to_string()));
            return;
        }
    };

    let actionable: Vec<&SyncPlanItem> = plan
        .items
        .iter()
        .filter(|i| i.action != SyncAction::SkipUnchanged)
        .collect();
    let total = actionable.len();

    let _ = tx.send(SyncEvent::Log(format!(
        "Plan: {} new, {} updated, {} deleted, {} unchanged ({} to transfer)",
        plan.copy_count,
        plan.update_count,
        plan.delete_count,
        plan.skip_count,
        human_bytes(plan.total_copy_bytes)
    )));

    if !opts.dry_run
        && let Err(e) = fs::create_dir_all(&opts.target)
    {
        let _ = tx.send(SyncEvent::Error(format!(
            "Failed to create target directory: {e}"
        )));
        return;
    }

    let mut copied = 0usize;
    let mut updated = 0usize;
    let mut deleted = 0usize;
    let mut bytes_transferred = 0u64;

    for (idx, item) in actionable.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(SyncEvent::Log("Sync cancelled by user.".into()));
            let _ = tx.send(SyncEvent::Cancelled);
            return;
        }

        let src_path = opts.source.join(&item.relative_path);
        let dst_path = opts.target.join(&item.relative_path);
        let rel_display = item.relative_path.display().to_string();

        let _ = tx.send(SyncEvent::Progress {
            completed: idx,
            total,
            current_item: rel_display.clone(),
        });

        match item.action {
            SyncAction::CreateDir => {
                let _ = tx.send(SyncEvent::Log(format!("  [MKDIR]  {rel_display}")));
                if !opts.dry_run
                    && let Err(e) = fs::create_dir_all(&dst_path)
                {
                    let _ = tx.send(SyncEvent::Error(format!("mkdir {rel_display}: {e}")));
                    return;
                }
            }
            SyncAction::CopyNew | SyncAction::UpdateFile => {
                let tag = if item.action == SyncAction::CopyNew {
                    "COPY"
                } else {
                    "UPDATE"
                };
                let _ = tx.send(SyncEvent::Log(format!(
                    "  [{tag:6}] {rel_display} ({})",
                    human_bytes(item.size_bytes)
                )));
                if !opts.dry_run {
                    if let Some(parent) = dst_path.parent()
                        && let Err(e) = fs::create_dir_all(parent)
                    {
                        let _ = tx.send(SyncEvent::Error(format!("mkdir parent: {e}")));
                        return;
                    }
                    if let Err(e) = fs::copy(&src_path, &dst_path) {
                        let _ = tx.send(SyncEvent::Error(format!("copy {rel_display}: {e}")));
                        return;
                    }
                    if opts.preserve_timestamps
                        && let Ok(meta) = fs::metadata(&src_path)
                        && let Ok(mtime) = meta.modified()
                        && let Ok(f) = fs::File::options().write(true).open(&dst_path)
                    {
                        let _ = f.set_times(FileTimes::new().set_modified(mtime));
                    }
                }
                if item.action == SyncAction::CopyNew {
                    copied += 1;
                } else {
                    updated += 1;
                }
                bytes_transferred += item.size_bytes;
            }
            SyncAction::DeleteFile => {
                let _ = tx.send(SyncEvent::Log(format!("  [DELETE] {rel_display}")));
                if !opts.dry_run
                    && let Err(e) = fs::remove_file(&dst_path)
                {
                    let _ = tx.send(SyncEvent::Error(format!("delete {rel_display}: {e}")));
                    return;
                }
                deleted += 1;
            }
            SyncAction::DeleteDir => {
                let _ = tx.send(SyncEvent::Log(format!("  [RMDIR]  {rel_display}")));
                if !opts.dry_run && dst_path.exists() {
                    let _ = fs::remove_dir_all(&dst_path);
                }
                deleted += 1;
            }
            SyncAction::SkipUnchanged => {}
        }
    }

    let _ = tx.send(SyncEvent::Progress {
        completed: total,
        total,
        current_item: "Done".into(),
    });

    let summary = SyncSummary {
        dry_run: opts.dry_run,
        copied,
        updated,
        deleted,
        skipped: plan.skip_count,
        bytes_transferred,
        elapsed_secs: started.elapsed().as_secs_f64(),
    };
    let _ = tx.send(SyncEvent::Log(format!(
        "[DONE] {} in {:.2}s ({} copied, {} updated, {} deleted, {} skipped)",
        if opts.dry_run { "Dry run complete" } else { "Sync complete" },
        summary.elapsed_secs,
        summary.copied,
        summary.updated,
        summary.deleted,
        summary.skipped
    )));
    let _ = tx.send(SyncEvent::Finished(summary));
}

fn run_rsync_cli(opts: SyncOptions, cancel: Arc<AtomicBool>, tx: Sender<SyncEvent>) {
    let started = Instant::now();
    let args = match build_rsync_args(&opts) {
        Ok(a) => a,
        Err(e) => {
            let _ = tx.send(SyncEvent::Error(e.to_string()));
            return;
        }
    };
    let bin = if opts.rsync_path.trim().is_empty() {
        "rsync".to_string()
    } else {
        opts.rsync_path.trim().to_string()
    };

    let _ = tx.send(SyncEvent::Log(format!(
        "[RSYNC] {} {}",
        bin,
        shell_words::join(&args)
    )));

    let mut child = match Command::new(&bin)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(SyncEvent::Error(format!(
                "Failed to launch '{bin}': {e}. Try Built-in Sync mode or check the rsync path."
            )));
            return;
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let out_handle = stdout.map(|out| {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx_out.send(SyncEvent::Log(line));
            }
        })
    });

    let tx_err = tx.clone();
    let err_handle = stderr.map(|err| {
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx_err.send(SyncEvent::Log(format!("[stderr] {line}")));
            }
        })
    });

    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = out_handle {
                let _ = h.join();
            }
            if let Some(h) = err_handle {
                let _ = h.join();
            }
            let _ = tx.send(SyncEvent::Log("rsync cancelled by user.".into()));
            let _ = tx.send(SyncEvent::Cancelled);
            return;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(60)),
            Err(e) => {
                let _ = tx.send(SyncEvent::Error(format!("Error waiting for rsync: {e}")));
                return;
            }
        }
    };

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }

    if status.success() {
        let summary = SyncSummary {
            dry_run: opts.dry_run,
            copied: 0,
            updated: 0,
            deleted: 0,
            skipped: 0,
            bytes_transferred: 0,
            elapsed_secs: started.elapsed().as_secs_f64(),
        };
        let _ = tx.send(SyncEvent::Log(format!(
            "[DONE] rsync exited successfully in {:.2}s",
            summary.elapsed_secs
        )));
        let _ = tx.send(SyncEvent::Finished(summary));
    } else {
        let _ = tx.send(SyncEvent::Error(format!(
            "rsync exited with status: {status}"
        )));
    }
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

/// Helper for tests or status timestamps
pub fn now_hms() -> String {
    let dt: chrono::DateTime<chrono::Local> = SystemTime::now().into();
    dt.format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tempfile::tempdir;

    #[test]
    fn builtin_sync_copies_updates_skips_and_deletes() {
        let src = tempdir().unwrap();
        let dst = tempdir().unwrap();

        fs::create_dir_all(src.path().join("sub")).unwrap();
        fs::write(src.path().join("a.txt"), "hello world").unwrap();
        fs::write(src.path().join("sub/b.txt"), "nested").unwrap();
        fs::write(src.path().join(".DS_Store"), "ignore me").unwrap();
        fs::write(dst.path().join("stale.txt"), "old file").unwrap();

        let opts = SyncOptions {
            source: src.path().to_path_buf(),
            target: dst.path().to_path_buf(),
            backend: SyncBackend::BuiltIn,
            delete_extraneous: true,
            dry_run: false,
            ..Default::default()
        };

        let (tx, rx) = mpsc::channel();
        run_sync(opts.clone(), Arc::new(AtomicBool::new(false)), tx);

        let events: Vec<_> = rx.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, SyncEvent::Finished(_))));
        assert!(dst.path().join("a.txt").exists());
        assert!(dst.path().join("sub/b.txt").exists());
        assert!(!dst.path().join(".DS_Store").exists());
        assert!(!dst.path().join("stale.txt").exists());

        // Second run should skip all unchanged files
        let plan2 = plan_builtin_sync(&opts).unwrap();
        assert_eq!(plan2.copy_count, 0);
        assert_eq!(plan2.update_count, 0);
        assert_eq!(plan2.delete_count, 0);
        assert_eq!(plan2.skip_count, 2);
    }

    #[test]
    fn target_inside_source_rejected() {
        let src = tempdir().unwrap();
        let nested = src.path().join("child");
        fs::create_dir_all(&nested).unwrap();
        assert!(matches!(
            validate_sync_paths(src.path(), &nested),
            Err(SyncError::TargetInsideSource)
        ));
    }
}
