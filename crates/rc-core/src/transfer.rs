use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use flume::{Receiver, Sender};
use rc_vfs::normalize_long_path;
use thiserror::Error;
use uuid::Uuid;

const CHUNK_SIZE: usize = 1024 * 1024; // 1 MB streaming buffer

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Copy,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    Pending,
    Running,
    Paused,
    WaitingConflict,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub job_id: u64,
    pub kind: TransferKind,
    pub status: TransferStatus,
    pub current_file: Option<PathBuf>,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_per_sec: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ConflictInfo {
    pub job_id: u64,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_modified: Option<SystemTime>,
    pub dst_modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    Overwrite,
    Skip,
    AutoRename,
    OverwriteIfNewer,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConflictDecision {
    pub choice: ConflictChoice,
    pub apply_to_all: bool,
}

#[derive(Debug, Clone)]
pub struct TransferJob {
    pub id: u64,
    pub kind: TransferKind,
    pub sources: Vec<PathBuf>,
    pub destination_dir: PathBuf,
    /// Optional wildcard mask filter (e.g. `*.rs;*.toml | target*`).
    pub mask_filter: Option<String>,
}

#[derive(Debug, Error)]
pub enum TransferError {
    #[error("cannot copy or move directory into itself: {src} -> {dst}")]
    SelfContainment { src: PathBuf, dst: PathBuf },
    #[error("transfer cancelled")]
    Cancelled,
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug)]
pub enum TransferEvent {
    Progress(TransferProgress),
    Conflict {
        info: ConflictInfo,
        respond: Sender<ConflictDecision>,
    },
    Finished(TransferProgress),
}

#[derive(Debug, Clone)]
pub struct TransferControl {
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    resume_notify: Arc<(Mutex<()>, Condvar)>,
}

impl Default for TransferControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TransferControl {
    pub fn new() -> Self {
        Self {
            paused: Arc::new(AtomicBool::new(false)),
            cancelled: Arc::new(AtomicBool::new(false)),
            resume_notify: Arc::new((Mutex::new(()), Condvar::new())),
        }
    }

    pub fn pause(&self) {
        let (lock, _) = &*self.resume_notify;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        let (lock, cvar) = &*self.resume_notify;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.paused.store(false, Ordering::SeqCst);
        cvar.notify_all();
    }

    pub fn cancel(&self) {
        let (lock, cvar) = &*self.resume_notify;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cancelled.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        cvar.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Blocks while paused, returning the total paused duration so throughput excludes pause time.
    fn wait_if_paused_sync(&self) -> Result<Duration, TransferError> {
        if self.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        if !self.is_paused() {
            return Ok(Duration::ZERO);
        }
        let pause_start = Instant::now();
        let (lock, cvar) = &*self.resume_notify;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while self.is_paused() && !self.is_cancelled() {
            let (next_guard, _) = cvar
                .wait_timeout(guard, Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
        }
        if self.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        Ok(pause_start.elapsed())
    }
}

/// Async folder size calculator that skips symlinks and Windows cloud placeholders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderSizeStats {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
}

pub async fn calculate_folder_size(root: PathBuf, cancel: Arc<AtomicBool>) -> u64 {
    tokio::task::spawn_blocking(move || folder_size_sync(&root, &cancel))
        .await
        .unwrap_or(0)
}

pub async fn calculate_items_size_with_progress<F>(
    paths: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> (FolderSizeStats, bool)
where
    F: FnMut(FolderSizeStats) + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut stats = FolderSizeStats::default();
        let mut last_report = Instant::now();
        let cancelled = items_size_sync(
            &paths,
            &cancel,
            &mut stats,
            &mut last_report,
            &mut on_progress,
        );
        (stats, cancelled)
    })
    .await
    .unwrap_or((FolderSizeStats::default(), true))
}

/// Synchronously calculate folder size in bytes, returning `None` if cancelled so callers
/// never cache truncated partial sizes.
pub fn folder_size_cancellable_sync(root: &Path, cancel: &AtomicBool) -> Option<u64> {
    let mut stats = FolderSizeStats::default();
    let mut last_report = Instant::now();
    let mut noop = |_s: FolderSizeStats| {};
    let cancelled = items_size_sync(
        &[root.to_path_buf()],
        cancel,
        &mut stats,
        &mut last_report,
        &mut noop,
    );
    if cancelled {
        None
    } else {
        Some(stats.bytes)
    }
}

fn folder_size_sync(root: &Path, cancel: &AtomicBool) -> u64 {
    folder_size_cancellable_sync(root, cancel).unwrap_or(0)
}

#[cfg(windows)]
fn is_cloud_placeholder_meta(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    (meta.file_attributes()
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
        != 0
}

#[cfg(not(windows))]
fn is_cloud_placeholder_meta(_meta: &fs::Metadata) -> bool {
    false
}

fn items_size_sync<F>(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    stats: &mut FolderSizeStats,
    last_report: &mut Instant,
    on_progress: &mut F,
) -> bool
where
    F: FnMut(FolderSizeStats),
{
    let mut stack = Vec::new();
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    let count_root_dirs = roots.len() > 1;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut record_file = |meta: &fs::Metadata, stats: &mut FolderSizeStats| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                return;
            }
        }
        stats.files = stats.files.saturating_add(1);
        stats.bytes = stats.bytes.saturating_add(meta.len());
    };
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let root_norm = normalize_long_path(root);
        match fs::symlink_metadata(&root_norm) {
            Ok(meta) => {
                if rc_vfs::is_symlink_or_junction_at(&root_norm, &meta)
                    || is_cloud_placeholder_meta(&meta)
                {
                    continue;
                }
                let ft = meta.file_type();
                if ft.is_dir() {
                    if count_root_dirs {
                        stats.dirs = stats.dirs.saturating_add(1);
                    }
                    stack.push(root.clone());
                } else if ft.is_file() {
                    record_file(&meta, stats);
                }
            }
            Err(_) => continue,
        }
    }

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let Ok(rd) = fs::read_dir(normalize_long_path(&dir)) else {
            continue;
        };
        for item in rd {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            let Ok(dir_entry) = item else {
                continue;
            };
            let entry_path = dir_entry.path();
            let entry_norm = normalize_long_path(&entry_path);
            let Ok(meta) = fs::symlink_metadata(&entry_norm) else {
                continue;
            };
            if rc_vfs::is_symlink_or_junction_at(&entry_norm, &meta)
                || is_cloud_placeholder_meta(&meta)
            {
                continue;
            }
            let ft = meta.file_type();
            if ft.is_dir() {
                stats.dirs = stats.dirs.saturating_add(1);
                stack.push(entry_path);
            } else if ft.is_file() {
                record_file(&meta, stats);
            }
            if last_report.elapsed().as_millis() >= 100 {
                *last_report = Instant::now();
                on_progress(*stats);
            }
        }
    }
    false
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    let norm = normalize_long_path(path);
    let mut missing = Vec::new();
    let mut cur = norm.as_path();
    let out = loop {
        if let Ok(mut c) = fs::canonicalize(cur) {
            for part in missing.into_iter().rev() {
                c.push(part);
            }
            break c;
        }
        if let Some(name) = cur.file_name() {
            missing.push(name.to_os_string());
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break norm.clone(),
        }
    };
    #[cfg(windows)]
    {
        let stripped = rc_vfs::strip_extended_path_prefix(&out.to_string_lossy());
        return PathBuf::from(stripped.to_lowercase());
    }
    #[cfg(not(windows))]
    {
        out
    }
}

fn src_dedup_key(path: &Path, is_symlink: bool) -> PathBuf {
    if is_symlink {
        let parent = path
            .parent()
            .map(canonical_or_normalized)
            .unwrap_or_default();
        let name = path
            .file_name()
            .map(|n| {
                #[cfg(windows)]
                {
                    n.to_string_lossy().to_lowercase()
                }
                #[cfg(not(windows))]
                {
                    n.to_string_lossy().into_owned()
                }
            })
            .unwrap_or_default();
        return parent.join(name);
    }
    canonical_or_normalized(path)
}

fn is_same_path_entry(a: &Path, b: &Path, is_symlink: bool) -> bool {
    src_dedup_key(a, is_symlink) == src_dedup_key(b, is_symlink)
}

fn prune_overlapping_sources(sources: &[PathBuf]) -> Vec<PathBuf> {
    if sources.len() <= 1 {
        return sources.to_vec();
    }
    struct Item {
        idx: usize,
        path: PathBuf,
        key: PathBuf,
        is_symlink: bool,
        is_dir: bool,
    }
    let mut items: Vec<Item> = sources
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let norm = normalize_long_path(p);
            let meta = fs::symlink_metadata(&norm).ok();
            let is_symlink = meta
                .as_ref()
                .is_some_and(|m| rc_vfs::is_symlink_or_junction_at(&norm, m));
            let is_dir = !is_symlink && meta.as_ref().is_some_and(|m| m.file_type().is_dir());
            let key = src_dedup_key(p, is_symlink);
            Item {
                idx,
                path: p.clone(),
                key,
                is_symlink,
                is_dir,
            }
        })
        .collect();
    items.sort_by_key(|it| (it.key.components().count(), it.idx));

    let mut kept_dirs: Vec<PathBuf> = Vec::new();
    let mut kept_keys: HashSet<(PathBuf, bool)> = HashSet::new();
    let mut kept: Vec<(usize, PathBuf)> = Vec::new();
    for it in items {
        if !kept_keys.insert((it.key.clone(), it.is_symlink)) {
            continue;
        }
        if kept_dirs.iter().any(|d| it.key.starts_with(d)) {
            continue;
        }
        if it.is_dir {
            kept_dirs.push(it.key);
        }
        kept.push((it.idx, it.path));
    }
    kept.sort_by_key(|(idx, _)| *idx);
    kept.into_iter().map(|(_, p)| p).collect()
}

fn is_same_path(a: &Path, b: &Path) -> bool {
    canonical_or_normalized(a) == canonical_or_normalized(b)
}

fn is_same_dir(src: &Path, dst_dir: &Path) -> bool {
    src.parent()
        .is_some_and(|parent| is_same_path(parent, dst_dir))
}

fn is_self_contained(src: &Path, dst_dir: &Path) -> bool {
    let src_canon = canonical_or_normalized(src);
    let dst_canon = canonical_or_normalized(dst_dir);
    dst_canon == src_canon || dst_canon.starts_with(&src_canon)
}

fn dest_entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(normalize_long_path(path)).is_ok()
}

fn truncate_to_filename_limit(s: &str, max_bytes: usize, max_utf16: usize) -> &str {
    let mut end = 0;
    let mut utf16 = 0;
    for (idx, ch) in s.char_indices() {
        let next_bytes = idx + ch.len_utf8();
        let next_utf16 = utf16 + ch.len_utf16();
        if next_bytes > max_bytes || next_utf16 > max_utf16 {
            break;
        }
        end = next_bytes;
        utf16 = next_utf16;
    }
    &s[..end]
}

fn auto_rename_dest(dst: &Path, src_is_dir: bool) -> PathBuf {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = rc_vfs::split_name_ext(&name, src_is_dir);
    for i in 1..=10_000 {
        let suffix = if ext.is_empty() {
            format!(" ({i})")
        } else {
            format!(" ({i}).{ext}")
        };
        let suffix_utf16 = suffix.encode_utf16().count();
        if suffix.len() >= 255 || suffix_utf16 >= 255 {
            break;
        }
        let max_bytes = 255usize.saturating_sub(suffix.len());
        let max_utf16 = 255usize.saturating_sub(suffix_utf16);
        let trunc_stem = truncate_to_filename_limit(&stem, max_bytes, max_utf16);
        let candidate = format!("{trunc_stem}{suffix}");
        let path = parent.join(candidate);
        if !dest_entry_exists(&path) {
            return path;
        }
    }
    parent.join(format!(
        "{}_{}",
        truncate_to_filename_limit(&name, 200, 200),
        Uuid::new_v4()
    ))
}

#[derive(Debug, Default)]
pub struct TransferEngine;

impl TransferEngine {
    pub fn spawn_job(job: TransferJob, control: TransferControl) -> Receiver<TransferEvent> {
        let (tx, rx) = flume::unbounded();
        let job_id = job.id;
        let kind = job.kind;
        let tx_worker = tx.clone();
        let spawn_res = std::thread::Builder::new()
            .name(format!("rc-transfer-{job_id}"))
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute_job_sync(job, control, &tx_worker)
                }));
                let final_progress = match res {
                    Ok(p) => p,
                    Err(panic_payload) => {
                        let msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                            (*s).to_string()
                        } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "transfer worker panicked".to_string()
                        };
                        TransferProgress {
                            job_id,
                            kind,
                            status: TransferStatus::Failed,
                            current_file: None,
                            bytes_done: 0,
                            bytes_total: 0,
                            files_done: 0,
                            files_total: 0,
                            bytes_per_sec: 0,
                            error: Some(msg),
                        }
                    }
                };
                let _ = tx_worker.send(TransferEvent::Finished(final_progress));
            });
        if let Err(e) = spawn_res {
            let _ = tx.send(TransferEvent::Finished(TransferProgress {
                job_id,
                kind,
                status: TransferStatus::Failed,
                current_file: None,
                bytes_done: 0,
                bytes_total: 0,
                files_done: 0,
                files_total: 0,
                bytes_per_sec: 0,
                error: Some(format!("failed to spawn transfer thread: {e}")),
            }));
        }
        rx
    }
}

struct FileOp {
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    is_dir: bool,
    is_symlink: bool,
}

fn collect_ops(
    kind: TransferKind,
    sources: &[PathBuf],
    dst_dir: &Path,
    mask: Option<&crate::mask::MaskFilter>,
) -> Result<(Vec<FileOp>, u64), TransferError> {
    let mut ops = Vec::new();
    let mut total_bytes = 0u64;
    for src in sources {
        let same_dir = is_same_dir(src, dst_dir);
        if same_dir && kind == TransferKind::Move {
            continue;
        }
        let src_norm = normalize_long_path(src);
        let meta = fs::symlink_metadata(&src_norm).map_err(|source| TransferError::Io {
            path: src.clone(),
            source,
        })?;
        let name = src.file_name().ok_or_else(|| TransferError::Io {
            path: src.clone(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name"),
        })?;
        let name_str = name.to_string_lossy();
        let is_dir =
            meta.file_type().is_dir() && !rc_vfs::is_symlink_or_junction_at(&src_norm, &meta);
        if !is_dir && mask.is_some_and(|m| !m.matches(&name_str, false)) {
            continue;
        }
        let mut target = dst_dir.join(name);
        if same_dir && kind == TransferKind::Copy && dest_entry_exists(&target) {
            target = auto_rename_dest(&target, meta.file_type().is_dir());
        }
        if rc_vfs::is_symlink_or_junction_at(&src_norm, &meta) {
            ops.push(FileOp {
                src: src.clone(),
                dst: target,
                size: 0,
                is_dir: false,
                is_symlink: true,
            });
        } else if meta.file_type().is_dir() {
            if is_self_contained(src, dst_dir) {
                return Err(TransferError::SelfContainment {
                    src: src.clone(),
                    dst: target,
                });
            }
            walk_dir_ops(src, &target, mask, &mut ops, &mut total_bytes)?;
        } else if meta.file_type().is_file() {
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            ops.push(FileOp {
                src: src.clone(),
                dst: target,
                size,
                is_dir: false,
                is_symlink: false,
            });
        } else {
            tracing::warn!(path = %src.display(), "skipping special non-regular file during transfer");
        }
    }
    Ok((ops, total_bytes))
}

fn walk_dir_ops(
    src_dir: &Path,
    dst_dir: &Path,
    mask: Option<&crate::mask::MaskFilter>,
    ops: &mut Vec<FileOp>,
    total_bytes: &mut u64,
) -> Result<(), TransferError> {
    let dir_op_index = ops.len();
    ops.push(FileOp {
        src: src_dir.to_path_buf(),
        dst: dst_dir.to_path_buf(),
        size: 0,
        is_dir: true,
        is_symlink: false,
    });
    let rd = fs::read_dir(normalize_long_path(src_dir)).map_err(|source| TransferError::Io {
        path: src_dir.to_path_buf(),
        source,
    })?;
    for item in rd {
        let entry = item.map_err(|source| TransferError::Io {
            path: src_dir.to_path_buf(),
            source,
        })?;
        let child_src = entry.path();
        let child_name = entry.file_name();
        let child_name_str = child_name.to_string_lossy();
        let child_dst = dst_dir.join(&child_name);
        let child_norm = normalize_long_path(&child_src);
        let meta = fs::symlink_metadata(&child_norm).map_err(|source| TransferError::Io {
            path: child_src.clone(),
            source,
        })?;
        // Never follow directory symlinks or NTFS junctions during recursive copy/move.
        if rc_vfs::is_symlink_or_junction_at(&child_norm, &meta) {
            if mask.is_some_and(|m| !m.matches(&child_name_str, false)) {
                continue;
            }
            ops.push(FileOp {
                src: child_src,
                dst: child_dst,
                size: 0,
                is_dir: false,
                is_symlink: true,
            });
        } else if meta.file_type().is_dir() {
            walk_dir_ops(&child_src, &child_dst, mask, ops, total_bytes)?;
        } else if meta.file_type().is_file() {
            if mask.is_some_and(|m| !m.matches(&child_name_str, false)) {
                continue;
            }
            let size = meta.len();
            *total_bytes = total_bytes.saturating_add(size);
            ops.push(FileOp {
                src: child_src,
                dst: child_dst,
                size,
                is_dir: false,
                is_symlink: false,
            });
        } else {
            tracing::warn!(path = %child_src.display(), "skipping special non-regular file during transfer");
        }
    }
    // When a mask filter is active, avoid creating empty directories with zero matched items.
    if mask.is_some() && ops.len() == dir_op_index + 1 {
        ops.pop();
    }
    Ok(())
}

fn execute_job_sync(
    job: TransferJob,
    control: TransferControl,
    tx: &Sender<TransferEvent>,
) -> TransferProgress {
    let start = Instant::now();
    let mut progress = TransferProgress {
        job_id: job.id,
        kind: job.kind,
        status: TransferStatus::Running,
        current_file: None,
        bytes_done: 0,
        bytes_total: 0,
        files_done: 0,
        files_total: 0,
        bytes_per_sec: 0,
        error: None,
    };

    let sources = prune_overlapping_sources(&job.sources);
    let compiled_mask = job
        .mask_filter
        .as_deref()
        .map(crate::mask::MaskFilter::parse)
        .filter(|m| !m.is_empty());
    let mut paused_elapsed = Duration::ZERO;

    // Fast path for Move: try O(1) non-replacing move per top-level item if target doesn't exist
    // and no wildcard mask filter is active.
    if job.kind == TransferKind::Move && compiled_mask.is_none() {
        let mut remaining = Vec::new();
        for src in &sources {
            match control.wait_if_paused_sync() {
                Ok(d) => paused_elapsed = paused_elapsed.saturating_add(d),
                Err(TransferError::Cancelled) => {
                    progress.status = TransferStatus::Cancelled;
                    return progress;
                }
                Err(_) => {}
            }
            let name = match src.file_name() {
                Some(n) => n,
                None => continue,
            };
            let dst = job.destination_dir.join(name);
            let src_norm = normalize_long_path(src);
            let dst_norm = normalize_long_path(&dst);
            let meta = fs::symlink_metadata(&src_norm);
            let mut is_regular_file = false;
            if let Ok(m) = &meta {
                let is_link = rc_vfs::is_symlink_or_junction_at(&src_norm, m);
                is_regular_file = !is_link && m.file_type().is_file();
                if m.file_type().is_dir()
                    && !is_link
                    && is_self_contained(src, &job.destination_dir)
                {
                    progress.status = TransferStatus::Failed;
                    progress.error = Some(
                        TransferError::SelfContainment {
                            src: src.clone(),
                            dst,
                        }
                        .to_string(),
                    );
                    return progress;
                }
            }
            let same_dir = is_same_dir(src, &job.destination_dir);
            if same_dir {
                continue;
            }
            if dest_entry_exists(&dst) {
                remaining.push(src.clone());
                continue;
            }
            // For regular files on Unix, prefer atomic `hard_link` + `unlink` so a concurrent
            // destination file can never be silently overwritten by `rename`.
            let fast_moved = {
                #[cfg(unix)]
                {
                    if is_regular_file {
                        match fs::hard_link(&src_norm, &dst_norm) {
                            Ok(()) => {
                                if fs::remove_file(&src_norm).is_ok() {
                                    true
                                } else {
                                    let _ = fs::remove_file(&dst_norm);
                                    false
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                            Err(_) => {
                                !dest_entry_exists(&dst) && fs::rename(&src_norm, &dst_norm).is_ok()
                            }
                        }
                    } else {
                        !dest_entry_exists(&dst) && fs::rename(&src_norm, &dst_norm).is_ok()
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = is_regular_file;
                    !dest_entry_exists(&dst) && fs::rename(&src_norm, &dst_norm).is_ok()
                }
            };
            if fast_moved {
                progress.files_done += 1;
                progress.files_total += 1;
            } else {
                remaining.push(src.clone());
            }
        }
        if remaining.is_empty() {
            progress.status = TransferStatus::Completed;
            return progress;
        }
        return run_stream_ops(
            job.id,
            job.kind,
            &remaining,
            &job.destination_dir,
            compiled_mask.as_ref(),
            control,
            tx,
            progress,
            start,
            paused_elapsed,
        );
    }

    run_stream_ops(
        job.id,
        job.kind,
        &sources,
        &job.destination_dir,
        compiled_mask.as_ref(),
        control,
        tx,
        progress,
        start,
        paused_elapsed,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_stream_ops(
    job_id: u64,
    kind: TransferKind,
    sources: &[PathBuf],
    dst_dir: &Path,
    mask: Option<&crate::mask::MaskFilter>,
    control: TransferControl,
    tx: &Sender<TransferEvent>,
    mut progress: TransferProgress,
    start: Instant,
    mut paused_elapsed: Duration,
) -> TransferProgress {
    let (ops, total_bytes) = match collect_ops(kind, sources, dst_dir, mask) {
        Ok(v) => v,
        Err(e) => {
            progress.status = TransferStatus::Failed;
            progress.error = Some(e.to_string());
            return progress;
        }
    };
    progress.files_total += ops.iter().filter(|o| !o.is_dir).count();
    progress.bytes_total = total_bytes;
    let _ = tx.send(TransferEvent::Progress(progress.clone()));

    let mut sticky_choice: Option<ConflictChoice> = None;
    let mut moved_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_src: HashSet<PathBuf> = HashSet::new();
    let mut copy_buf = vec![0u8; CHUNK_SIZE];

    for op in &ops {
        match control.wait_if_paused_sync() {
            Ok(d) => paused_elapsed = paused_elapsed.saturating_add(d),
            Err(TransferError::Cancelled) => {
                progress.status = TransferStatus::Cancelled;
                return progress;
            }
            Err(_) => {}
        }
        if !op.is_dir && !seen_src.insert(src_dedup_key(&op.src, op.is_symlink)) {
            progress.bytes_total = progress.bytes_total.saturating_sub(op.size);
            continue;
        }
        if op.is_dir {
            if let Err(source) = fs::create_dir_all(normalize_long_path(&op.dst)) {
                progress.status = TransferStatus::Failed;
                progress.error = Some(source.to_string());
                return progress;
            }
            if kind == TransferKind::Move {
                moved_dirs.push(op.src.clone());
            }
            continue;
        }

        progress.current_file = Some(op.src.clone());
        let mut target_dst = op.dst.clone();

        // Guard against ever overwriting/deleting the exact same source file.
        if is_same_path_entry(&op.src, &target_dst, op.is_symlink) {
            progress.bytes_total = progress.bytes_total.saturating_sub(op.size);
            progress.files_done += 1;
            continue;
        }

        if dest_entry_exists(&target_dst) {
            let src_meta = fs::symlink_metadata(normalize_long_path(&op.src)).ok();
            let dst_meta = fs::symlink_metadata(normalize_long_path(&target_dst)).ok();
            let choice = if let Some(c) = sticky_choice {
                c
            } else {
                progress.status = TransferStatus::WaitingConflict;
                let _ = tx.send(TransferEvent::Progress(progress.clone()));
                let (resp_tx, resp_rx) = flume::bounded(1);
                let info = ConflictInfo {
                    job_id,
                    source: op.src.clone(),
                    destination: target_dst.clone(),
                    src_size: src_meta.as_ref().map(|m| m.len()).unwrap_or(op.size),
                    dst_size: dst_meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    src_modified: src_meta.as_ref().and_then(|m| m.modified().ok()),
                    dst_modified: dst_meta.as_ref().and_then(|m| m.modified().ok()),
                };
                if tx
                    .send(TransferEvent::Conflict {
                        info,
                        respond: resp_tx,
                    })
                    .is_err()
                {
                    progress.status = TransferStatus::Cancelled;
                    return progress;
                }
                loop {
                    if control.is_cancelled() {
                        break ConflictChoice::Cancel;
                    }
                    match resp_rx.recv_timeout(Duration::from_millis(120)) {
                        Ok(decision) => {
                            if decision.apply_to_all {
                                sticky_choice = Some(decision.choice);
                            }
                            break decision.choice;
                        }
                        Err(flume::RecvTimeoutError::Timeout) => continue,
                        Err(flume::RecvTimeoutError::Disconnected) => {
                            break ConflictChoice::Cancel;
                        }
                    }
                }
            };
            progress.status = TransferStatus::Running;
            match choice {
                ConflictChoice::Skip => {
                    progress.bytes_total = progress.bytes_total.saturating_sub(op.size);
                    progress.files_done += 1;
                    continue;
                }
                ConflictChoice::OverwriteIfNewer => {
                    let sm = src_meta.and_then(|m| m.modified().ok());
                    let dm = dst_meta.and_then(|m| m.modified().ok());
                    // Treat missing timestamps conservatively (overwrite), and allow 2s FAT32 rounding.
                    if let (Some(s), Some(d)) = (sm, dm) {
                        let s_newer = s
                            .duration_since(d)
                            .map(|dur| dur > Duration::from_secs(2))
                            .unwrap_or(false);
                        if !s_newer {
                            progress.bytes_total = progress.bytes_total.saturating_sub(op.size);
                            progress.files_done += 1;
                            continue;
                        }
                    }
                }
                ConflictChoice::AutoRename => {
                    target_dst = auto_rename_dest(&target_dst, op.is_dir);
                }
                ConflictChoice::Overwrite => {}
                ConflictChoice::Cancel => {
                    progress.status = TransferStatus::Cancelled;
                    return progress;
                }
            }
        }

        if let Some(parent) = target_dst.parent() {
            if let Err(source) = fs::create_dir_all(normalize_long_path(parent)) {
                progress.status = TransferStatus::Failed;
                progress.error = Some(source.to_string());
                return progress;
            }
        }

        let copy_res = if op.is_symlink {
            copy_symlink(&op.src, &target_dst)
        } else {
            stream_copy_file(
                &op.src,
                &target_dst,
                &control,
                &mut progress,
                start,
                &mut paused_elapsed,
                tx,
                &mut copy_buf,
            )
        };

        match copy_res {
            Ok(()) => {
                if kind == TransferKind::Move {
                    let src_norm = normalize_long_path(&op.src);
                    let rm_res = if op.is_symlink {
                        remove_symlink_path(&src_norm)
                    } else {
                        let cleared = clear_readonly_if_windows(&src_norm);
                        let res = fs::remove_file(&src_norm);
                        if res.is_err() && cleared {
                            restore_readonly_if_windows(&src_norm);
                        }
                        res
                    };
                    if let Err(source) = rm_res {
                        progress.status = TransferStatus::Failed;
                        progress.error = Some(source.to_string());
                        return progress;
                    }
                }
                progress.files_done += 1;
                let _ = tx.send(TransferEvent::Progress(progress.clone()));
            }
            Err(TransferError::Cancelled) => {
                progress.status = TransferStatus::Cancelled;
                return progress;
            }
            Err(e) => {
                progress.status = TransferStatus::Failed;
                progress.error = Some(e.to_string());
                return progress;
            }
        }
    }

    // Only remove source directories that are completely empty (never `remove_dir_all`!).
    // Any skipped, failed, or newly-created files inside source dirs are strictly preserved.
    if kind == TransferKind::Move {
        moved_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for dir in moved_dirs {
            let dir_norm = normalize_long_path(&dir);
            let cleared = clear_readonly_if_windows(&dir_norm);
            if fs::remove_dir(&dir_norm).is_err() && cleared {
                restore_readonly_if_windows(&dir_norm);
            }
        }
    }

    progress.status = TransferStatus::Completed;
    progress
}

fn clear_readonly_if_windows(path: &Path) -> bool {
    #[cfg(windows)]
    {
        if let Ok(meta) = fs::symlink_metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                return fs::set_permissions(path, perms).is_ok();
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn restore_readonly_if_windows(path: &Path) {
    #[cfg(windows)]
    {
        if let Ok(meta) = fs::symlink_metadata(path) {
            let mut perms = meta.permissions();
            perms.set_readonly(true);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

fn remove_symlink_path(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        let is_dir_link = fs::symlink_metadata(path)
            .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0)
            .unwrap_or(false);
        if is_dir_link {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

fn copy_symlink(src: &Path, dst: &Path) -> Result<(), TransferError> {
    let src_norm = normalize_long_path(src);
    let dst_norm = normalize_long_path(dst);
    let link_target = fs::read_link(&src_norm).map_err(|source| TransferError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    // Create symlink at a temp sibling first so an existing destination is never deleted on failure.
    let tmp_link = dst_norm
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".rc_lnk_{}", Uuid::new_v4()));
    #[cfg(unix)]
    let create_res = std::os::unix::fs::symlink(&link_target, &tmp_link);
    #[cfg(windows)]
    let create_res = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        let is_dir_link = fs::symlink_metadata(&src_norm)
            .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0)
            .unwrap_or(false);
        if is_dir_link {
            std::os::windows::fs::symlink_dir(&link_target, &tmp_link)
        } else {
            std::os::windows::fs::symlink_file(&link_target, &tmp_link)
        }
    };
    create_res.map_err(|source| TransferError::Io {
        path: dst.to_path_buf(),
        source,
    })?;

    if let Err(first_err) = fs::rename(&tmp_link, &dst_norm) {
        if let Ok(dmeta) = fs::symlink_metadata(&dst_norm) {
            if dmeta.file_type().is_dir() && !rc_vfs::is_symlink_or_junction_at(&dst_norm, &dmeta) {
                let _ = remove_symlink_path(&tmp_link);
                return Err(TransferError::Io {
                    path: dst.to_path_buf(),
                    source: first_err,
                });
            }
            let bak_link = dst_norm
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!(".rc_bak_{}", Uuid::new_v4()));
            if fs::rename(&dst_norm, &bak_link).is_err() {
                let _ = remove_symlink_path(&tmp_link);
                return Err(TransferError::Io {
                    path: dst.to_path_buf(),
                    source: first_err,
                });
            }
            if let Err(source) = fs::rename(&tmp_link, &dst_norm) {
                let _ = fs::rename(&bak_link, &dst_norm);
                let _ = remove_symlink_path(&tmp_link);
                return Err(TransferError::Io {
                    path: dst.to_path_buf(),
                    source,
                });
            }
            clear_readonly_if_windows(&bak_link);
            let _ = remove_symlink_path(&bak_link);
        } else {
            let _ = remove_symlink_path(&tmp_link);
            return Err(TransferError::Io {
                path: dst.to_path_buf(),
                source: first_err,
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stream_copy_file(
    src: &Path,
    dst: &Path,
    control: &TransferControl,
    progress: &mut TransferProgress,
    start: Instant,
    paused_elapsed: &mut Duration,
    tx: &Sender<TransferEvent>,
    buf: &mut [u8],
) -> Result<(), TransferError> {
    let src_norm = normalize_long_path(src);
    let dst_norm = normalize_long_path(dst);
    // Refuse replacing an existing directory with a file (never strand it as `.rc_bak_*`).
    if let Ok(dmeta) = fs::symlink_metadata(&dst_norm) {
        if dmeta.file_type().is_dir() && !rc_vfs::is_symlink_or_junction_at(&dst_norm, &dmeta) {
            return Err(TransferError::Io {
                path: dst.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::IsADirectory,
                    "cannot overwrite a directory with a file",
                ),
            });
        }
    }
    let src_meta = fs::symlink_metadata(&src_norm).map_err(|source| TransferError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let mtime = src_meta.modified().ok();
    let src_perms = src_meta.permissions();

    let tmp_name = format!(".rc_part_{}", Uuid::new_v4());
    let tmp_path = dst_norm
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);

    let result = (|| -> Result<(), TransferError> {
        let mut reader = File::open(&src_norm).map_err(|source| TransferError::Io {
            path: src.to_path_buf(),
            source,
        })?;
        let mut writer = File::create(&tmp_path).map_err(|source| TransferError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        let mut last_emit = Instant::now();

        loop {
            let paused = control.wait_if_paused_sync()?;
            *paused_elapsed = paused_elapsed.saturating_add(paused);
            let n = reader.read(buf).map_err(|source| TransferError::Io {
                path: src.to_path_buf(),
                source,
            })?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|source| TransferError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            progress.bytes_done = progress.bytes_done.saturating_add(n as u64);
            let elapsed = start
                .elapsed()
                .saturating_sub(*paused_elapsed)
                .as_secs_f64()
                .max(0.001);
            progress.bytes_per_sec = (progress.bytes_done as f64 / elapsed) as u64;
            if last_emit.elapsed().as_millis() >= 60 {
                let _ = tx.send(TransferEvent::Progress(progress.clone()));
                last_emit = Instant::now();
            }
        }
        writer.sync_all().map_err(|source| TransferError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        drop(writer);

        if let Some(mt) = mtime {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(&tmp_path) {
                let _ = f.set_modified(mt);
            }
        }
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(&tmp_path, src_perms);
        }

        if let Err(first_err) = fs::rename(&tmp_path, &dst_norm) {
            if dest_entry_exists(&dst_norm) {
                // Safe backup swap: never delete the existing destination before the replacement succeeds.
                let bak_name = format!(".rc_bak_{}", Uuid::new_v4());
                let bak_path = dst_norm
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(bak_name);
                fs::rename(&dst_norm, &bak_path).map_err(|_| TransferError::Io {
                    path: dst.to_path_buf(),
                    source: first_err,
                })?;
                if let Err(source) = fs::rename(&tmp_path, &dst_norm) {
                    let _ = fs::rename(&bak_path, &dst_norm);
                    return Err(TransferError::Io {
                        path: dst.to_path_buf(),
                        source,
                    });
                }
                clear_readonly_if_windows(&bak_path);
                let _ = remove_symlink_path(&bak_path);
            } else {
                return Err(TransferError::Io {
                    path: dst.to_path_buf(),
                    source: first_err,
                });
            }
        }
        #[cfg(windows)]
        {
            if src_perms.readonly() {
                let _ = fs::set_permissions(&dst_norm, src_perms);
            }
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streaming_copy_and_self_containment_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(src_dir.join("sub")).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("a.bin"), vec![42u8; 2048]).unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 1,
                kind: TransferKind::Copy,
                sources: vec![src_dir.clone()],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        let mut finished = None;
        while let Ok(ev) = rx.recv() {
            if let TransferEvent::Finished(p) = ev {
                finished = Some(p);
                break;
            }
        }
        assert_eq!(finished.unwrap().status, TransferStatus::Completed);
        assert_eq!(fs::read(dst_dir.join("src/a.bin")).unwrap().len(), 2048);

        // Self-containment must fail cleanly.
        let rx2 = TransferEngine::spawn_job(
            TransferJob {
                id: 2,
                kind: TransferKind::Copy,
                sources: vec![src_dir.clone()],
                destination_dir: src_dir.join("sub"),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        let mut failed = None;
        while let Ok(ev) = rx2.recv() {
            if let TransferEvent::Finished(p) = ev {
                failed = Some(p);
                break;
            }
        }
        assert_eq!(failed.unwrap().status, TransferStatus::Failed);
    }

    #[tokio::test]
    async fn conflict_resolution_overwrite_and_autorename() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("a.txt");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(&src, b"new").unwrap();
        fs::write(dst_dir.join("a.txt"), b"old").unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 3,
                kind: TransferKind::Copy,
                sources: vec![src],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        while let Ok(ev) = rx.recv() {
            match ev {
                TransferEvent::Conflict { respond, .. } => {
                    respond
                        .send(ConflictDecision {
                            choice: ConflictChoice::AutoRename,
                            apply_to_all: true,
                        })
                        .unwrap();
                }
                TransferEvent::Finished(p) => {
                    assert_eq!(p.status, TransferStatus::Completed);
                    break;
                }
                TransferEvent::Progress(_) => {}
            }
        }
        assert_eq!(fs::read(dst_dir.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(dst_dir.join("a (1).txt")).unwrap(), b"new");
    }

    #[tokio::test]
    async fn cancelled_transfer_leaves_no_partial_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("file.bin");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(&src, vec![7u8; 4096]).unwrap();
        let ctrl = TransferControl::new();
        ctrl.cancel();
        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 4,
                kind: TransferKind::Copy,
                sources: vec![src],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            ctrl,
        );
        while let Ok(ev) = rx.recv() {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Cancelled);
                break;
            }
        }
        assert_eq!(fs::read_dir(&dst_dir).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn folder_size_skips_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("local.bin"), vec![0u8; 100]).unwrap();
        fs::write(outside.join("big.bin"), vec![0u8; 10_000]).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();

        let size = calculate_folder_size(root, Arc::new(AtomicBool::new(false))).await;
        assert_eq!(size, 100);
    }

    #[test]
    fn move_dir_with_skip_preserves_skipped_source_files() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src_root");
        let dst_dir = tmp.path().join("dst_root");
        fs::create_dir_all(src_dir.join("folder")).unwrap();
        fs::create_dir_all(dst_dir.join("folder")).unwrap();
        fs::write(src_dir.join("folder/keep.txt"), b"source-keep").unwrap();
        fs::write(src_dir.join("folder/move_me.txt"), b"moved").unwrap();
        fs::write(dst_dir.join("folder/keep.txt"), b"existing-dst").unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 99,
                kind: TransferKind::Move,
                sources: vec![src_dir.join("folder")],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        for ev in rx {
            match ev {
                TransferEvent::Conflict { respond, .. } => {
                    let _ = respond.send(ConflictDecision {
                        choice: ConflictChoice::Skip,
                        apply_to_all: false,
                    });
                }
                TransferEvent::Finished(p) => {
                    assert_eq!(p.status, TransferStatus::Completed);
                    break;
                }
                TransferEvent::Progress(_) => {}
            }
        }
        // Skipped source file MUST still exist and destination MUST remain intact.
        assert_eq!(
            fs::read(src_dir.join("folder/keep.txt")).unwrap(),
            b"source-keep"
        );
        assert_eq!(
            fs::read(dst_dir.join("folder/keep.txt")).unwrap(),
            b"existing-dst"
        );
        assert_eq!(
            fs::read(dst_dir.join("folder/move_me.txt")).unwrap(),
            b"moved"
        );
        assert!(!src_dir.join("folder/move_me.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_preserves_symlinks_without_dereferencing() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let real_file = src_dir.join("real.txt");
        fs::write(&real_file, b"real").unwrap();
        std::os::unix::fs::symlink(&real_file, src_dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing"), src_dir.join("broken")).unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 100,
                kind: TransferKind::Copy,
                sources: vec![src_dir.join("link.txt"), src_dir.join("broken")],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        for ev in rx {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Completed);
                break;
            }
        }
        assert!(fs::symlink_metadata(dst_dir.join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(fs::symlink_metadata(dst_dir.join("broken"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[tokio::test]
    async fn calculate_items_size_counts_files_and_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("a");
        let nested = dir_a.join("sub");
        let file_b = tmp.path().join("b.bin");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir_a.join("one.bin"), vec![0u8; 40]).unwrap();
        fs::write(nested.join("two.bin"), vec![0u8; 60]).unwrap();
        fs::write(&file_b, vec![0u8; 25]).unwrap();

        let (single, cancelled) = calculate_items_size_with_progress(
            vec![dir_a.clone()],
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .await;
        assert!(!cancelled);
        assert_eq!(single.bytes, 100);
        assert_eq!(single.files, 2);
        assert_eq!(single.dirs, 1);

        let (multi, cancelled) = calculate_items_size_with_progress(
            vec![dir_a, file_b],
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .await;
        assert!(!cancelled);
        assert_eq!(multi.bytes, 125);
        assert_eq!(multi.files, 3);
        assert_eq!(multi.dirs, 2);
    }

    #[test]
    fn spawn_job_works_without_tokio_reactor() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let f = src_dir.join("drag.txt");
        fs::write(&f, b"hello drag").unwrap();

        // Copy directly on a plain thread (no tokio runtime) — must never panic!
        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 10,
                kind: TransferKind::Copy,
                sources: vec![f.clone()],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        let mut ok = false;
        while let Ok(ev) = rx.recv() {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Completed);
                ok = true;
                break;
            }
        }
        assert!(ok);
        assert_eq!(fs::read(dst_dir.join("drag.txt")).unwrap(), b"hello drag");

        // Same-dir copy auto-renames without overwriting or failing.
        let rx_same = TransferEngine::spawn_job(
            TransferJob {
                id: 11,
                kind: TransferKind::Copy,
                sources: vec![f.clone()],
                destination_dir: src_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        while let Ok(ev) = rx_same.recv() {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Completed);
                break;
            }
        }
        assert!(src_dir.join("drag (1).txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn seen_src_keeps_symlink_and_target_distinct() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let real = src_dir.join("real.txt");
        let link = src_dir.join("link.txt");
        fs::write(&real, b"payload").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 201,
                kind: TransferKind::Copy,
                sources: vec![real, link],
                destination_dir: dst_dir.clone(),
                mask_filter: None,
            },
            TransferControl::new(),
        );
        for ev in rx {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Completed);
                assert_eq!(p.files_done, 2);
                break;
            }
        }
        assert!(dst_dir.join("real.txt").is_file());
        assert!(fs::symlink_metadata(dst_dir.join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn collect_ops_skips_special_files() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let dst_dir = tmp.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("regular.txt"), b"ok").unwrap();
        let fifo = src_dir.join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        let (ops, total_bytes) =
            collect_ops(TransferKind::Copy, &[src_dir], &dst_dir, None).unwrap();
        let file_ops: Vec<_> = ops.iter().filter(|o| !o.is_dir).collect();
        assert_eq!(file_ops.len(), 1);
        assert_eq!(file_ops[0].src.file_name().unwrap(), "regular.txt");
        assert_eq!(total_bytes, 2);
    }

    #[test]
    fn prune_overlapping_sources_removes_descendants_and_dups() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("a");
        let sub = dir_a.join("sub");
        let file_in_sub = sub.join("f.txt");
        let other = tmp.path().join("other.txt");
        fs::create_dir_all(&sub).unwrap();
        fs::write(&file_in_sub, b"1").unwrap();
        fs::write(&other, b"2").unwrap();

        let pruned = prune_overlapping_sources(&[
            file_in_sub,
            dir_a.clone(),
            sub,
            other.clone(),
            dir_a.clone(),
        ]);
        assert_eq!(pruned, vec![dir_a, other]);
    }

    #[test]
    fn canonical_or_normalized_missing_root_does_not_duplicate_tail() {
        let fake = Path::new("/__rc_nonexistent_root_987654__/a/b");
        let res = canonical_or_normalized(fake);
        let s = res.to_string_lossy().replace('\\', "/");
        assert_eq!(s.matches("a/b").count(), 1, "unexpected path: {s}");
    }

    #[test]
    fn auto_rename_dest_respects_filename_byte_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let long_stem = "汉".repeat(100); // 300 UTF-8 bytes
        let dst = tmp.path().join(format!("{long_stem}.txt"));
        let renamed = auto_rename_dest(&dst, false);
        let name = renamed.file_name().unwrap().to_string_lossy();
        assert!(name.len() <= 255, "name too long: {} bytes", name.len());
        assert!(name.ends_with(" (1).txt"), "unexpected name: {name}");
    }

    #[test]
    fn folder_size_cancellable_returns_none_when_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("a.bin"), b"123").unwrap();
        let cancel = AtomicBool::new(true);
        assert_eq!(folder_size_cancellable_sync(tmp.path(), &cancel), None);
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(folder_size_cancellable_sync(tmp.path(), &cancel), Some(3));
    }

    #[test]
    fn copy_with_mask_filter_skips_unmatched_and_empty_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(src.join("keep_dir")).unwrap();
        fs::create_dir_all(src.join("empty_dir")).unwrap();
        fs::write(src.join("keep_dir/main.rs"), b"fn main() {}").unwrap();
        fs::write(src.join("keep_dir/notes.txt"), b"ignore").unwrap();
        fs::write(src.join("empty_dir/temp.tmp"), b"ignore").unwrap();
        fs::create_dir_all(&dst).unwrap();

        let rx = TransferEngine::spawn_job(
            TransferJob {
                id: 301,
                kind: TransferKind::Copy,
                sources: vec![src],
                destination_dir: dst.clone(),
                mask_filter: Some("*.rs".into()),
            },
            TransferControl::new(),
        );
        for ev in rx {
            if let TransferEvent::Finished(p) = ev {
                assert_eq!(p.status, TransferStatus::Completed);
                assert_eq!(p.files_done, 1);
            }
        }
        assert!(dst.join("src/keep_dir/main.rs").is_file());
        assert!(!dst.join("src/keep_dir/notes.txt").exists());
        assert!(!dst.join("src/empty_dir").exists());
    }
}
