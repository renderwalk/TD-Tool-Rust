use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::Local;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use walkdir::WalkDir;
use xxhash_rust::xxh3::Xxh3;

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
    #[error("Checksum mismatch for {path}: src={src_hex} dst={dst_hex}")]
    ChecksumMismatch {
        path: String,
        src_hex: String,
        dst_hex: String,
    },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncBackend {
    BuiltIn,
    Rsync,
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub source: PathBuf,
    pub target: PathBuf,
    /// Optional additional destination folders copied to simultaneously.
    pub extra_targets: Vec<PathBuf>,
    pub backend: SyncBackend,
    pub delete_extraneous: bool,
    pub dry_run: bool,
    pub preserve_timestamps: bool,
    pub mac_extended_attrs: bool,
    /// Verify copied/updated files bit-for-bit using streaming XXH3-64 checksums.
    pub verify_checksums: bool,
    /// Resume partially written `.tdpart` files from interrupted transfers.
    pub resume_partial: bool,
    /// Quarantine deleted/overwritten files into TD-Tool recovery history so they can be restored.
    pub recoverable_delete: bool,
    pub rsync_path: String,
    pub extra_rsync_args: String,
    pub exclude_patterns: Vec<String>,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            source: PathBuf::new(),
            target: PathBuf::new(),
            extra_targets: Vec::new(),
            backend: SyncBackend::BuiltIn,
            delete_extraneous: false,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            verify_checksums: true,
            resume_partial: true,
            recoverable_delete: true,
            rsync_path: "rsync".to_string(),
            extra_rsync_args: String::new(),
            exclude_patterns: vec![".DS_Store".into(), "Thumbs.db".into()],
        }
    }
}

impl SyncOptions {
    pub fn all_targets(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if !self.target.as_os_str().is_empty() {
            out.push(self.target.clone());
        }
        for t in &self.extra_targets {
            if !t.as_os_str().is_empty() && !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferRecord {
    pub relative_path: String,
    pub destination: String,
    pub action: String,
    pub size_bytes: u64,
    pub checksum_xxh3: Option<String>,
    pub verified: bool,
    pub resumed_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransferReport {
    pub timestamp: String,
    pub source: String,
    pub destinations: Vec<String>,
    pub dry_run: bool,
    pub verify_checksums: bool,
    pub copied: usize,
    pub updated: usize,
    pub deleted: usize,
    pub skipped: usize,
    pub verified_count: usize,
    pub bytes_transferred: u64,
    pub elapsed_secs: f64,
    pub throughput_mb_s: f64,
    pub records: Vec<TransferRecord>,
}

impl TransferReport {
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# TD-Tool Production Transfer Report\n\n");
        md.push_str(&format!("- **Timestamp:** {}\n", self.timestamp));
        md.push_str(&format!("- **Source:** `{}`\n", self.source));
        md.push_str(&format!(
            "- **Destinations ({}):** {}\n",
            self.destinations.len(),
            self.destinations
                .iter()
                .map(|d| format!("`{d}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        md.push_str(&format!(
            "- **Mode:** {}{}\n",
            if self.dry_run { "Dry Run" } else { "Live Transfer" },
            if self.verify_checksums {
                " · XXH3-64 Checksum Verified"
            } else {
                ""
            }
        ));
        md.push_str(&format!(
            "- **Summary:** {} copied, {} updated, {} deleted, {} skipped, {} checksum-verified\n",
            self.copied, self.updated, self.deleted, self.skipped, self.verified_count
        ));
        md.push_str(&format!(
            "- **Transferred:** {} in {:.2}s ({:.1} MB/s)\n\n",
            human_bytes(self.bytes_transferred),
            self.elapsed_secs,
            self.throughput_mb_s
        ));
        md.push_str("| Action | Relative Path | Destination | Size | XXH3-64 | Verified |\n");
        md.push_str("| :--- | :--- | :--- | ---: | :--- | :---: |\n");
        for r in &self.records {
            md.push_str(&format!(
                "| {} | `{}` | `{}` | {} | `{}` | {} |\n",
                r.action,
                r.relative_path,
                r.destination,
                human_bytes(r.size_bytes),
                r.checksum_xxh3.as_deref().unwrap_or("-"),
                if r.verified { "PASS" } else { "-" }
            ));
        }
        md
    }

    pub fn to_csv(&self) -> String {
        let mut out = String::from(
            "action,relative_path,destination,size_bytes,checksum_xxh3,verified,resumed_bytes\n",
        );
        for r in &self.records {
            let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\n",
                esc(&r.action),
                esc(&r.relative_path),
                esc(&r.destination),
                r.size_bytes,
                esc(r.checksum_xxh3.as_deref().unwrap_or("")),
                r.verified,
                r.resumed_bytes
            ));
        }
        out
    }
}

pub fn export_transfer_report(report: &TransferReport, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("md")
        .to_lowercase();
    let content = match ext.as_str() {
        "json" => serde_json::to_string_pretty(report)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        "csv" => report.to_csv(),
        _ => report.to_markdown(),
    };
    fs::write(path, content)
}

/// Quarantine record for recoverable Sync deletes & overwrites.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRecoveryEntry {
    pub original_path: PathBuf,
    pub backup_path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRecoveryBatch {
    pub id: String,
    pub timestamp: String,
    pub source: PathBuf,
    pub entries: Vec<SyncRecoveryEntry>,
}

pub fn sync_recovery_root() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "renderwalk", "TD-Tool")?;
    Some(dirs.data_local_dir().join("sync_recovery"))
}

pub fn sync_recovery_history_path() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("com", "renderwalk", "TD-Tool")?;
    Some(dirs.config_dir().join("sync_recovery_history.json"))
}

pub fn load_sync_recovery_history() -> Vec<SyncRecoveryBatch> {
    let Some(path) = sync_recovery_history_path() else {
        return Vec::new();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<SyncRecoveryBatch>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_sync_recovery_history(history: &[SyncRecoveryBatch]) {
    let Some(path) = sync_recovery_history_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let trimmed = if history.len() > 25 {
        &history[history.len() - 25..]
    } else {
        history
    };
    if let Ok(json) = serde_json::to_string_pretty(trimmed) {
        let _ = fs::write(path, json);
    }
}

pub fn restore_sync_recovery_batch(batch: &SyncRecoveryBatch) -> Result<usize, SyncError> {
    let mut restored = 0usize;
    for entry in &batch.entries {
        if !entry.backup_path.is_file() {
            continue;
        }
        if let Some(parent) = entry.original_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&entry.backup_path, &entry.original_path)?;
        restored += 1;
    }
    Ok(restored)
}

fn quarantine_file(
    batch_id: &str,
    original_path: &Path,
    rel: &Path,
    reason: &str,
) -> Option<SyncRecoveryEntry> {
    if !original_path.is_file() {
        return None;
    }
    let root = sync_recovery_root()?;
    let backup_path = root.join(batch_id).join(rel);
    if let Some(parent) = backup_path.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    fs::copy(original_path, &backup_path).ok()?;
    Some(SyncRecoveryEntry {
        original_path: original_path.to_path_buf(),
        backup_path,
        reason: reason.to_string(),
    })
}

#[derive(Debug, Clone)]
pub struct SyncSummary {
    pub dry_run: bool,
    pub copied: usize,
    pub updated: usize,
    pub deleted: usize,
    pub skipped: usize,
    pub verified_count: usize,
    pub bytes_transferred: u64,
    pub elapsed_secs: f64,
    pub report: TransferReport,
    pub recovery_batch: Option<SyncRecoveryBatch>,
}

#[derive(Debug, Clone)]
pub enum SyncEvent {
    Log(String),
    Progress {
        completed: usize,
        total: usize,
        current_item: String,
    },
    Finished(Box<SyncSummary>),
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

/// Fast streaming XXH3-64 file checksum.
pub fn compute_file_xxh3(path: &Path) -> std::io::Result<u64> {
    let mut file = File::open(path)?;
    let mut hasher = Xxh3::new();
    let mut buf = vec![0u8; 512 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.digest())
}

pub struct CopyFileResult {
    pub checksum_hex: Option<String>,
    pub verified: bool,
    pub resumed_bytes: u64,
    pub bytes_written: u64,
}

/// Resumable, chunked, XXH3-verified file copy using a `.tdpart` staging file.
pub fn copy_file_resumable_verified(
    src: &Path,
    dst: &Path,
    resume_partial: bool,
    verify_checksums: bool,
    cancel: &AtomicBool,
) -> Result<CopyFileResult, SyncError> {
    let src_len = fs::metadata(src)?.len();
    let mut part_name = dst.file_name().unwrap_or_default().to_os_string();
    part_name.push(".tdpart");
    let part_path = dst.with_file_name(part_name);

    let mut resumed_bytes = 0u64;
    let mut out_file = if resume_partial
        && part_path.is_file()
        && let Ok(pm) = fs::metadata(&part_path)
        && pm.len() > 0
        && pm.len() < src_len
    {
        resumed_bytes = pm.len();
        fs::OpenOptions::new().append(true).open(&part_path)?
    } else {
        File::create(&part_path)?
    };

    let mut in_file = File::open(src)?;
    if resumed_bytes > 0 {
        in_file.seek(SeekFrom::Start(resumed_bytes))?;
    }

    let mut buf = vec![0u8; 512 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            // Keep `.tdpart` on disk when `resume_partial` is enabled so next run resumes!
            if !resume_partial {
                let _ = fs::remove_file(&part_path);
            }
            return Err(SyncError::Io(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Transfer cancelled",
            )));
        }
        let n = in_file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out_file.write_all(&buf[..n])?;
        written += n as u64;
    }
    out_file.flush()?;
    drop(out_file);

    // Promote completed `.tdpart` atomically into final destination path
    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    fs::rename(&part_path, dst)?;

    let (checksum_hex, verified) = if verify_checksums {
        let src_hash = compute_file_xxh3(src)?;
        let dst_hash = compute_file_xxh3(dst)?;
        let src_hex = format!("{src_hash:016x}");
        let dst_hex = format!("{dst_hash:016x}");
        if src_hash != dst_hash {
            return Err(SyncError::ChecksumMismatch {
                path: dst.display().to_string(),
                src_hex,
                dst_hex,
            });
        }
        (Some(dst_hex), true)
    } else {
        (None, false)
    };

    Ok(CopyFileResult {
        checksum_hex,
        verified,
        resumed_bytes,
        bytes_written: written,
    })
}

fn is_excluded(rel: &Path, excludes: &[String]) -> bool {
    for component in rel.components() {
        let name = component.as_os_str().to_string_lossy();
        if name.ends_with(".tdpart") {
            return true;
        }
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
            diff > Duration::from_secs(2)
        }
        _ => true,
    }
}

pub fn plan_builtin_sync(opts: &SyncOptions) -> Result<SyncPlan, SyncError> {
    plan_builtin_sync_for_target(&opts.source, &opts.target, opts)
}

pub fn plan_builtin_sync_for_target(
    source: &Path,
    target: &Path,
    opts: &SyncOptions,
) -> Result<SyncPlan, SyncError> {
    validate_sync_paths(source, target)?;

    let mut plan = SyncPlan::default();
    let mut source_rel_set: HashSet<PathBuf> = HashSet::new();

    for entry in WalkDir::new(source).min_depth(1).follow_links(false) {
        let entry = entry.map_err(|e| {
            SyncError::Io(std::io::Error::other(format!("Walk source failed: {e}")))
        })?;
        let rel = entry
            .path()
            .strip_prefix(source)
            .unwrap_or(entry.path())
            .to_path_buf();

        if is_excluded(&rel, &opts.exclude_patterns) {
            continue;
        }
        source_rel_set.insert(rel.clone());

        let dst_path = target.join(&rel);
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

    if opts.delete_extraneous && target.is_dir() {
        let mut to_delete_files = Vec::new();
        let mut to_delete_dirs = Vec::new();
        for entry in WalkDir::new(target).min_depth(1).follow_links(false) {
            let entry = entry.map_err(|e| {
                SyncError::Io(std::io::Error::other(format!("Walk target failed: {e}")))
            })?;
            let rel = entry
                .path()
                .strip_prefix(target)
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
    if opts.resume_partial {
        args.push("--partial".to_string());
    }
    if opts.verify_checksums {
        args.push("--checksum".to_string());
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

struct TargetRunStats {
    copied: usize,
    updated: usize,
    deleted: usize,
    skipped: usize,
    verified_count: usize,
    bytes_transferred: u64,
    records: Vec<TransferRecord>,
    recovery_entries: Vec<SyncRecoveryEntry>,
}

fn run_single_target_sync(
    target: &Path,
    dest_label: &str,
    opts: &SyncOptions,
    batch_id: &str,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<SyncEvent>,
) -> Result<TargetRunStats, String> {
    let plan = plan_builtin_sync_for_target(&opts.source, target, opts)
        .map_err(|e| format!("[{dest_label}] {e}"))?;

    let actionable: Vec<&SyncPlanItem> = plan
        .items
        .iter()
        .filter(|i| i.action != SyncAction::SkipUnchanged)
        .collect();
    let total = actionable.len();

    let _ = tx.send(SyncEvent::Log(format!(
        "[{dest_label}] Plan: {} new, {} updated, {} deleted, {} unchanged ({} to transfer)",
        plan.copy_count,
        plan.update_count,
        plan.delete_count,
        plan.skip_count,
        human_bytes(plan.total_copy_bytes)
    )));

    if !opts.dry_run
        && let Err(e) = fs::create_dir_all(target)
    {
        return Err(format!("[{dest_label}] Failed to create target directory: {e}"));
    }

    let mut stats = TargetRunStats {
        copied: 0,
        updated: 0,
        deleted: 0,
        skipped: plan.skip_count,
        verified_count: 0,
        bytes_transferred: 0,
        records: Vec::new(),
        recovery_entries: Vec::new(),
    };

    for (idx, item) in actionable.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("__CANCELLED__".into());
        }

        let src_path = opts.source.join(&item.relative_path);
        let dst_path = target.join(&item.relative_path);
        let rel_display = item.relative_path.display().to_string();

        let _ = tx.send(SyncEvent::Progress {
            completed: idx,
            total,
            current_item: format!("{dest_label}: {rel_display}"),
        });

        match item.action {
            SyncAction::CreateDir => {
                let _ = tx.send(SyncEvent::Log(format!("  [MKDIR]  {dest_label}/{rel_display}")));
                if !opts.dry_run
                    && let Err(e) = fs::create_dir_all(&dst_path)
                {
                    return Err(format!("mkdir {rel_display}: {e}"));
                }
            }
            SyncAction::CopyNew | SyncAction::UpdateFile => {
                let tag = if item.action == SyncAction::CopyNew {
                    "COPY"
                } else {
                    "UPDATE"
                };

                let mut checksum_hex = None;
                let mut verified = false;
                let mut resumed_bytes = 0u64;

                if !opts.dry_run {
                    if let Some(parent) = dst_path.parent()
                        && let Err(e) = fs::create_dir_all(parent)
                    {
                        return Err(format!("mkdir parent: {e}"));
                    }
                    // Quarantine overwritten file before replacing
                    if item.action == SyncAction::UpdateFile
                        && opts.recoverable_delete
                        && dst_path.is_file()
                        && let Some(entry) =
                            quarantine_file(batch_id, &dst_path, &item.relative_path, "overwritten")
                    {
                        stats.recovery_entries.push(entry);
                    }
                    match copy_file_resumable_verified(
                        &src_path,
                        &dst_path,
                        opts.resume_partial,
                        opts.verify_checksums,
                        cancel,
                    ) {
                        Ok(res) => {
                            checksum_hex = res.checksum_hex;
                            verified = res.verified;
                            resumed_bytes = res.resumed_bytes;
                            if verified {
                                stats.verified_count += 1;
                            }
                        }
                        Err(SyncError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted => {
                            return Err("__CANCELLED__".into());
                        }
                        Err(e) => return Err(format!("copy {rel_display}: {e}")),
                    }
                    if opts.preserve_timestamps
                        && let Ok(meta) = fs::metadata(&src_path)
                        && let Ok(mtime) = meta.modified()
                        && let Ok(f) = fs::File::options().write(true).open(&dst_path)
                    {
                        let _ = f.set_times(FileTimes::new().set_modified(mtime));
                    }
                }

                let extra_info = match (&checksum_hex, resumed_bytes > 0) {
                    (Some(h), true) => format!(" [XXH3:{h} RESUMED {}]", human_bytes(resumed_bytes)),
                    (Some(h), false) => format!(" [XXH3:{h}]"),
                    (None, true) => format!(" [RESUMED {}]", human_bytes(resumed_bytes)),
                    (None, false) => String::new(),
                };
                let _ = tx.send(SyncEvent::Log(format!(
                    "  [{tag:6}] {dest_label}/{rel_display} ({}){extra_info}",
                    human_bytes(item.size_bytes)
                )));

                if item.action == SyncAction::CopyNew {
                    stats.copied += 1;
                } else {
                    stats.updated += 1;
                }
                stats.bytes_transferred += item.size_bytes;
                stats.records.push(TransferRecord {
                    relative_path: rel_display,
                    destination: target.display().to_string(),
                    action: tag.to_string(),
                    size_bytes: item.size_bytes,
                    checksum_xxh3: checksum_hex,
                    verified,
                    resumed_bytes,
                });
            }
            SyncAction::DeleteFile => {
                let _ = tx.send(SyncEvent::Log(format!("  [DELETE] {dest_label}/{rel_display}")));
                if !opts.dry_run {
                    if opts.recoverable_delete
                        && let Some(entry) =
                            quarantine_file(batch_id, &dst_path, &item.relative_path, "deleted")
                    {
                        stats.recovery_entries.push(entry);
                    }
                    if let Err(e) = fs::remove_file(&dst_path) {
                        return Err(format!("delete {rel_display}: {e}"));
                    }
                }
                stats.deleted += 1;
                stats.records.push(TransferRecord {
                    relative_path: rel_display,
                    destination: target.display().to_string(),
                    action: "DELETE".into(),
                    size_bytes: 0,
                    checksum_xxh3: None,
                    verified: false,
                    resumed_bytes: 0,
                });
            }
            SyncAction::DeleteDir => {
                let _ = tx.send(SyncEvent::Log(format!("  [RMDIR]  {dest_label}/{rel_display}")));
                if !opts.dry_run && dst_path.exists() {
                    let _ = fs::remove_dir_all(&dst_path);
                }
                stats.deleted += 1;
            }
            SyncAction::SkipUnchanged => {}
        }
    }

    let _ = tx.send(SyncEvent::Progress {
        completed: total,
        total,
        current_item: format!("{dest_label}: Done"),
    });

    Ok(stats)
}

fn run_builtin_sync(opts: SyncOptions, cancel: Arc<AtomicBool>, tx: Sender<SyncEvent>) {
    let started = Instant::now();
    let targets = opts.all_targets();
    if targets.is_empty() {
        let _ = tx.send(SyncEvent::Error(SyncError::MissingTarget.to_string()));
        return;
    }

    let _ = tx.send(SyncEvent::Log(format!(
        "{} Built-in sync: {} -> {} destination(s) [verify={}, resume={}, recoverable={}]",
        if opts.dry_run { "[DRY RUN]" } else { "[START]" },
        opts.source.display(),
        targets.len(),
        opts.verify_checksums,
        opts.resume_partial,
        opts.recoverable_delete
    )));

    let batch_id = Local::now().format("sync_%Y%m%d_%H%M%S").to_string();
    let results: Mutex<Vec<Result<TargetRunStats, String>>> = Mutex::new(Vec::new());

    // Fan out across all destinations simultaneously when multiple targets are configured
    std::thread::scope(|s| {
        for (idx, tgt) in targets.iter().enumerate() {
            let label = tgt
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("dest{}", idx + 1));
            let opts_ref = &opts;
            let cancel_ref = &cancel;
            let tx_clone = tx.clone();
            let batch_ref = &batch_id;
            let res_ref = &results;
            s.spawn(move || {
                let r = run_single_target_sync(
                    tgt, &label, opts_ref, batch_ref, cancel_ref, &tx_clone,
                );
                res_ref.lock().unwrap().push(r);
            });
        }
    });

    let mut copied = 0usize;
    let mut updated = 0usize;
    let mut deleted = 0usize;
    let mut skipped = 0usize;
    let mut verified_count = 0usize;
    let mut bytes_transferred = 0u64;
    let mut records = Vec::new();
    let mut recovery_entries = Vec::new();

    for res in results.into_inner().unwrap() {
        match res {
            Ok(st) => {
                copied += st.copied;
                updated += st.updated;
                deleted += st.deleted;
                skipped += st.skipped;
                verified_count += st.verified_count;
                bytes_transferred += st.bytes_transferred;
                records.extend(st.records);
                recovery_entries.extend(st.recovery_entries);
            }
            Err(e) if e == "__CANCELLED__" => {
                let _ = tx.send(SyncEvent::Log("Sync cancelled by user.".into()));
                let _ = tx.send(SyncEvent::Cancelled);
                return;
            }
            Err(e) => {
                let _ = tx.send(SyncEvent::Error(e));
                return;
            }
        }
    }

    let elapsed_secs = started.elapsed().as_secs_f64();
    let throughput_mb_s = if elapsed_secs > 0.001 {
        (bytes_transferred as f64 / (1024.0 * 1024.0)) / elapsed_secs
    } else {
        0.0
    };

    let recovery_batch = if !recovery_entries.is_empty() {
        let batch = SyncRecoveryBatch {
            id: batch_id,
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            source: opts.source.clone(),
            entries: recovery_entries,
        };
        let mut hist = load_sync_recovery_history();
        hist.push(batch.clone());
        save_sync_recovery_history(&hist);
        Some(batch)
    } else {
        None
    };

    let report = TransferReport {
        timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        source: opts.source.display().to_string(),
        destinations: targets.iter().map(|t| t.display().to_string()).collect(),
        dry_run: opts.dry_run,
        verify_checksums: opts.verify_checksums,
        copied,
        updated,
        deleted,
        skipped,
        verified_count,
        bytes_transferred,
        elapsed_secs,
        throughput_mb_s,
        records,
    };

    let summary = SyncSummary {
        dry_run: opts.dry_run,
        copied,
        updated,
        deleted,
        skipped,
        verified_count,
        bytes_transferred,
        elapsed_secs,
        report,
        recovery_batch,
    };

    let _ = tx.send(SyncEvent::Log(format!(
        "[DONE] {} in {:.2}s ({} copied, {} updated, {} deleted, {} skipped, {} XXH3 verified, {:.1} MB/s)",
        if opts.dry_run { "Dry run complete" } else { "Sync complete" },
        summary.elapsed_secs,
        summary.copied,
        summary.updated,
        summary.deleted,
        summary.skipped,
        summary.verified_count,
        throughput_mb_s
    )));
    let _ = tx.send(SyncEvent::Finished(Box::new(summary)));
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
        let elapsed_secs = started.elapsed().as_secs_f64();
        let report = TransferReport {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            source: opts.source.display().to_string(),
            destinations: vec![opts.target.display().to_string()],
            dry_run: opts.dry_run,
            verify_checksums: opts.verify_checksums,
            elapsed_secs,
            ..Default::default()
        };
        let summary = SyncSummary {
            dry_run: opts.dry_run,
            copied: 0,
            updated: 0,
            deleted: 0,
            skipped: 0,
            verified_count: 0,
            bytes_transferred: 0,
            elapsed_secs,
            report,
            recovery_batch: None,
        };
        let _ = tx.send(SyncEvent::Log(format!(
            "[DONE] rsync exited successfully in {:.2}s",
            summary.elapsed_secs
        )));
        let _ = tx.send(SyncEvent::Finished(Box::new(summary)));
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
            recoverable_delete: false,
            ..Default::default()
        };

        let (tx, rx) = mpsc::channel();
        run_sync(opts.clone(), Arc::new(AtomicBool::new(false)), tx);

        let events: Vec<_> = rx.try_iter().collect();
        let finished = events.iter().find_map(|e| match e {
            SyncEvent::Finished(s) => Some(s),
            _ => None,
        });
        let summary = finished.expect("Finished event");
        assert_eq!(summary.verified_count, 2);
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
    fn multi_dest_resumable_xxh3_sync_and_report_export() {
        let src = tempdir().unwrap();
        let dst1 = tempdir().unwrap();
        let dst2 = tempdir().unwrap();
        let report_dir = tempdir().unwrap();

        let payload = "0123456789ABCDEF".repeat(256);
        fs::write(src.path().join("shot.exr"), &payload).unwrap();
        // Simulate an interrupted `.tdpart` partial file in dst1 (first 100 bytes already written)
        fs::write(dst1.path().join("shot.exr.tdpart"), &payload.as_bytes()[..100]).unwrap();

        let opts = SyncOptions {
            source: src.path().to_path_buf(),
            target: dst1.path().to_path_buf(),
            extra_targets: vec![dst2.path().to_path_buf()],
            verify_checksums: true,
            resume_partial: true,
            recoverable_delete: false,
            ..Default::default()
        };

        let (tx, rx) = mpsc::channel();
        run_sync(opts, Arc::new(AtomicBool::new(false)), tx);

        let summary = rx
            .try_iter()
            .find_map(|e| match e {
                SyncEvent::Finished(s) => Some(s),
                _ => None,
            })
            .unwrap();
        assert_eq!(summary.copied, 2);
        assert_eq!(summary.verified_count, 2);
        assert_eq!(fs::read_to_string(dst1.path().join("shot.exr")).unwrap(), payload);
        assert_eq!(fs::read_to_string(dst2.path().join("shot.exr")).unwrap(), payload);
        assert!(!dst1.path().join("shot.exr.tdpart").exists());

        let md_path = report_dir.path().join("transfer_report.md");
        let csv_path = report_dir.path().join("transfer_report.csv");
        export_transfer_report(&summary.report, &md_path).unwrap();
        export_transfer_report(&summary.report, &csv_path).unwrap();
        let md = fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("XXH3-64 Checksum Verified"));
        assert!(md.contains("shot.exr"));
        let csv = fs::read_to_string(&csv_path).unwrap();
        assert!(csv.contains("checksum_xxh3"));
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
