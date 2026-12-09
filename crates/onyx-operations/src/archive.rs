//! Safe archive listing, extraction (with strict path-traversal, symlink-escape,
//! and decompression-bomb guards), and atomic archive creation off the UI thread.
//!
//! Supports `.zip`, `.tar.gz`, `.tgz`, `.7z`, `.rar`, and `.iso` (read/extract) archives.

use crate::path_guard::{
    generate_auto_rename_path, is_reparse_or_symlink, is_same_normalized_path,
    is_same_or_descendant, validate_item_name,
};
use crate::types::{ConflictPolicy, OperationKind, OperationProgress, OperationReport};
use crate::undo::UndoAction;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use flate2::write::GzEncoder;
use flate2::{Compression, Crc, Decompress, FlushDecompress, Status};
use onyx_core::{
    ArchiveVirtualPath, FileEntry, FileKind, OnyxError, OnyxResult, infer_type_label,
    normalize_display_path,
};
use sevenz_rust2::{ArchiveReader, Password};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const ARCHIVE_CHUNK_BYTES: usize = 256 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static NEXT_ARCHIVE_OP_ID: AtomicU64 = AtomicU64::new(100_000);

/// Default maximum number of entries permitted in a single archive (50,000).
pub const DEFAULT_MAX_ARCHIVE_ENTRIES: usize = 50_000;

/// Default maximum total uncompressed bytes permitted when extracting an archive (4 GiB).
pub const DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Default maximum uncompressed-to-compressed ratio allowed before triggering bomb rejection.
pub const DEFAULT_MAX_COMPRESSION_RATIO: u64 = 200;

/// Minimum uncompressed byte threshold (1 MiB) before applying the compression ratio guard,
/// preventing false positives on small highly repetitive text files.
pub const RATIO_GUARD_MIN_UNCOMPRESSED_BYTES: u64 = 1024 * 1024;

/// Archive container formats supported by Onyx's archive engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    /// Standard ZIP archive (`.zip`).
    Zip,
    /// Gzip-compressed TAR archive (`.tar.gz`, `.tgz`).
    TarGz,
    /// 7-Zip archive (`.7z`).
    SevenZ,
    /// RAR4 / RAR5 archive (`.rar`, read & extract via Windows built-in `bsdtar`).
    Rar,
    /// ISO 9660 / UDF disk image (`.iso`, read & extract via Windows built-in `bsdtar`).
    Iso,
}

impl ArchiveFormat {
    /// Detects the archive format from a file path's extension (case-insensitive).
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let file_name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if file_name.ends_with(".tar.gz") || file_name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if file_name.ends_with(".zip") {
            Some(Self::Zip)
        } else if file_name.ends_with(".7z") {
            Some(Self::SevenZ)
        } else if file_name.ends_with(".rar") {
            Some(Self::Rar)
        } else if file_name.ends_with(".iso") {
            Some(Self::Iso)
        } else {
            None
        }
    }
}

/// Returns `true` if `path` has a supported archive extension (`.zip`, `.tar.gz`, `.tgz`, `.7z`, `.rar`, or `.iso`).
#[must_use]
pub fn is_supported_archive_path(path: &Path) -> bool {
    ArchiveFormat::from_path(path).is_some()
}

/// Metadata for a single member inside an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub name: String,
    pub relative_path: PathBuf,
    pub size: u64,
    pub compressed_size: u64,
    pub is_dir: bool,
    pub modified: Option<DateTime<Utc>>,
}

/// Resource limits enforced during archive listing and extraction to defend against zip bombs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_total_uncompressed_bytes: u64,
    pub max_compression_ratio: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ARCHIVE_ENTRIES,
            max_total_uncompressed_bytes: DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES,
            max_compression_ratio: DEFAULT_MAX_COMPRESSION_RATIO,
        }
    }
}

/// Asynchronously lists all entries in the archive at `archive_path` using default [`ArchiveLimits`].
pub async fn list_archive_entries(
    archive_path: PathBuf,
    cancel: CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    list_archive_entries_with_password(archive_path, None, cancel).await
}

/// Asynchronously lists all entries in the archive at `archive_path`, supplying an optional password
/// for encrypted `.7z` containers.
pub async fn list_archive_entries_with_password(
    archive_path: PathBuf,
    password: Option<String>,
    cancel: CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    tokio::task::spawn_blocking(move || {
        list_archive_entries_blocking(
            &archive_path,
            ArchiveLimits::default(),
            password.as_deref(),
            &cancel,
        )
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive list task join failed: {err}"),
    })?
}

/// Asynchronously lists all entries in the archive at `archive_path` enforcing `limits`.
pub async fn list_archive_entries_with_limits(
    archive_path: PathBuf,
    limits: ArchiveLimits,
    cancel: CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    tokio::task::spawn_blocking(move || {
        list_archive_entries_blocking(&archive_path, limits, None, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive list task join failed: {err}"),
    })?
}

/// Asynchronously extracts the archive at `archive_path` into `dest_dir` with strict
/// Zip-Slip traversal protection, default [`ArchiveLimits`], conflict resolution, and progress reporting.
pub async fn extract_archive(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    progress: Option<mpsc::Sender<OperationProgress>>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    extract_archive_with_password(archive_path, dest_dir, policy, None, progress, cancel).await
}

/// Asynchronously extracts the archive at `archive_path` into `dest_dir`, supplying an optional
/// password for encrypted `.7z` containers.
pub async fn extract_archive_with_password(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    password: Option<String>,
    progress: Option<mpsc::Sender<OperationProgress>>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let op_id = alloc_archive_op_id();
    tokio::task::spawn_blocking(move || {
        extract_archive_filtered_blocking(
            op_id,
            &archive_path,
            &dest_dir,
            policy,
            ArchiveLimits::default(),
            None,
            password.as_deref(),
            progress.as_ref(),
            &cancel,
        )
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive extract task join failed: {err}"),
    })?
}

/// Asynchronously extracts the archive at `archive_path` into `dest_dir` with custom [`ArchiveLimits`].
pub async fn extract_archive_with_limits(
    archive_path: PathBuf,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    progress: Option<mpsc::Sender<OperationProgress>>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let op_id = alloc_archive_op_id();
    tokio::task::spawn_blocking(move || {
        extract_archive_filtered_blocking(
            op_id,
            &archive_path,
            &dest_dir,
            policy,
            limits,
            None,
            None,
            progress.as_ref(),
            &cancel,
        )
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive extract task join failed: {err}"),
    })?
}

/// Projects flat `ArchiveEntry` records into direct child `FileEntry` items for `inner_dir`,
/// synthesizing implicit intermediate directories and producing `<archive>::<child>` virtual paths.
#[must_use]
pub fn list_archive_folder_entries(
    archive_path: &Path,
    inner_dir: &str,
    entries: &[ArchiveEntry],
) -> Vec<FileEntry> {
    let base = ArchiveVirtualPath::new(archive_path.to_path_buf(), inner_dir);
    let prefix = base.inner_path.as_str();
    let mut out: Vec<FileEntry> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for entry in entries {
        let rel_norm = entry.relative_path.to_string_lossy().replace('\\', "/");
        let clean = rel_norm.trim_matches('/');
        if clean.is_empty() {
            continue;
        }
        let rest = if prefix.is_empty() {
            clean
        } else {
            let Some(after) = clean
                .get(prefix.len()..)
                .filter(|_| {
                    clean.len() > prefix.len()
                        && clean[..prefix.len()].eq_ignore_ascii_case(prefix)
                        && clean.as_bytes()[prefix.len()] == b'/'
                })
                .map(|s| s.trim_start_matches('/'))
            else {
                continue;
            };
            after
        };
        if rest.is_empty() {
            continue;
        }

        let (child_name, has_more) = match rest.split_once('/') {
            Some((head, tail)) if !tail.is_empty() => (head, true),
            Some((head, _)) => (head, false),
            None => (rest, false),
        };
        if child_name.is_empty() {
            continue;
        }

        let is_child_dir = has_more || entry.is_dir;
        let child_key = child_name.to_ascii_lowercase();
        let modified = entry.modified.map(|dt| dt.timestamp());

        if let Some(&existing_idx) = seen.get(&child_key) {
            let existing = &mut out[existing_idx];
            if is_child_dir && !existing.is_dir() {
                existing.kind = FileKind::Directory;
                existing.size = 0;
                existing.extension = None;
                existing.type_label = "Archive folder".to_string();
            }
            if existing.modified.is_none() {
                existing.modified = modified;
            }
            continue;
        }

        let child_vpath = base.join(child_name);
        let extension = if is_child_dir {
            None
        } else {
            Path::new(child_name)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
        };
        let kind = if is_child_dir {
            FileKind::Directory
        } else {
            FileKind::File
        };
        let type_label = if is_child_dir {
            "Archive folder".to_string()
        } else {
            infer_type_label(FileKind::File, extension.as_deref())
        };

        seen.insert(child_key, out.len());
        out.push(FileEntry {
            path: child_vpath.to_path_buf(),
            name: child_name.to_string(),
            kind,
            size: if is_child_dir { 0 } else { entry.size },
            extension,
            modified,
            created: None,
            attributes: Default::default(),
            type_label,
            is_symlink: false,
            symlink_target: None,
        });
    }

    out
}

/// Asynchronously extracts only selected `inner_paths` (files or subdirectories) from `archive_path`
/// into `dest_dir`, rebasing extracted targets relative to each selected item's parent folder.
pub async fn extract_archive_members(
    archive_path: PathBuf,
    inner_paths: Vec<String>,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    progress: Option<mpsc::Sender<OperationProgress>>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    let Some(selection) = MemberSelection::new(&inner_paths) else {
        return Ok(OperationReport::default());
    };

    let op_id = alloc_archive_op_id();
    tokio::task::spawn_blocking(move || {
        extract_archive_filtered_blocking(
            op_id,
            &archive_path,
            &dest_dir,
            policy,
            ArchiveLimits::default(),
            Some(&selection),
            None,
            progress.as_ref(),
            &cancel,
        )
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Selective archive extract task join failed: {err}"),
    })?
}

/// Extracts a single file member from `archive_path` into a cached temporary file under `temp_root`,
/// capping total uncompressed size at `max_bytes` so Quick Look / Preview / Open stay safe and fast.
pub async fn extract_archive_member_to_temp(
    archive_path: PathBuf,
    inner_path: String,
    temp_root: PathBuf,
    max_bytes: u64,
    cancel: CancellationToken,
) -> OnyxResult<PathBuf> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    let Some(selection) = MemberSelection::new(std::slice::from_ref(&inner_path)) else {
        return Err(OnyxError::InvalidPath {
            message: format!("Empty archive member path '{inner_path}'"),
        });
    };

    let op_id = alloc_archive_op_id();
    tokio::task::spawn_blocking(move || {
        let meta = fs::metadata(&archive_path)?;
        let len = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0u64, |d| d.as_secs());

        let clean_inner = ArchiveVirtualPath::new(archive_path.clone(), &inner_path).inner_path;
        let leaf_name = clean_inner
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| OnyxError::InvalidPath {
                message: format!("Invalid archive member name '{inner_path}'"),
            })?;

        let cache_key = fnv1a_64_key(&archive_path, len, mtime, &clean_inner);
        let cache_dir = temp_root.join(format!("{cache_key:016x}"));
        let cached_file = cache_dir.join(leaf_name);

        if let Ok(existing_meta) = fs::symlink_metadata(&cached_file)
            && existing_meta.is_file()
            && !is_reparse_or_symlink(&existing_meta)
            && existing_meta.len() <= max_bytes
        {
            return Ok(cached_file);
        }

        let limits = ArchiveLimits {
            max_total_uncompressed_bytes: max_bytes.max(1),
            ..ArchiveLimits::default()
        };
        let report = extract_archive_filtered_blocking(
            op_id,
            &archive_path,
            &cache_dir,
            ConflictPolicy::Overwrite,
            limits,
            Some(&selection),
            None,
            None,
            &cancel,
        )?;

        if let Some(found) = report.succeeded.into_iter().find(|p| p.is_file()) {
            Ok(found)
        } else if cached_file.is_file() {
            Ok(cached_file)
        } else {
            Err(OnyxError::NotFound {
                path: PathBuf::from(clean_inner),
            })
        }
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive temp extract task join failed: {err}"),
    })?
}

/// Folder inside the user's temp directory that caches extracted archive members.
const ARCHIVE_PREVIEW_TEMP_DIR: &str = "onyx-archive-preview";

/// Root of the archive-preview cache that [`extract_archive_member_to_temp`] fills.
///
/// The cache lives under `%TEMP%` and is wiped by [`cleanup_archive_preview_temp_root`]
/// on start and exit, so extracted members never outlive the app.
#[must_use]
pub fn archive_preview_temp_root() -> PathBuf {
    std::env::temp_dir().join(ARCHIVE_PREVIEW_TEMP_DIR)
}

/// Deletes the archive-preview cache below `root`.
///
/// Best effort by design: a member still open in an external viewer keeps its file
/// locked, so cleanup removes what it can and reports whether anything is left behind
/// (`Ok(false)`) instead of failing startup or shutdown. A missing `root` counts as
/// already clean.
pub fn cleanup_archive_preview_temp_root(root: &Path) -> OnyxResult<bool> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(err) => return Err(OnyxError::Io(err)),
    };

    let mut cleaned = true;
    for entry in entries {
        let Ok(entry) = entry else {
            cleaned = false;
            continue;
        };
        let path = entry.path();
        let is_dir = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
        let removed = if is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        cleaned &= removed.is_ok();
    }

    if cleaned {
        match fs::remove_dir(root) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => cleaned = false,
            Err(err) => return Err(OnyxError::Io(err)),
        }
    }
    Ok(cleaned)
}

fn fnv1a_64_key(archive_path: &Path, len: u64, mtime: u64, inner: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(
        &mut hash,
        normalize_display_path(archive_path)
            .to_ascii_lowercase()
            .as_bytes(),
    );
    feed(&mut hash, &len.to_le_bytes());
    feed(&mut hash, &mtime.to_le_bytes());
    feed(&mut hash, inner.to_ascii_lowercase().as_bytes());
    hash
}

#[derive(Debug, Clone)]
struct MemberSelection {
    targets: Vec<String>,
}

impl MemberSelection {
    fn new(inner_paths: &[String]) -> Option<Self> {
        let mut targets: Vec<String> = inner_paths
            .iter()
            .map(|raw| ArchiveVirtualPath::new(PathBuf::from("a"), raw).inner_path)
            .filter(|s| !s.is_empty())
            .collect();
        targets.sort();
        targets.dedup();
        (!targets.is_empty()).then_some(Self { targets })
    }

    fn match_and_rebase(&self, rel_path: &Path) -> Option<PathBuf> {
        let norm = rel_path.to_string_lossy().replace('\\', "/");
        let clean = norm.trim_matches('/');
        if clean.is_empty() {
            return None;
        }
        let clean_lower = clean.to_ascii_lowercase();
        for sel in &self.targets {
            let sel_lower = sel.to_ascii_lowercase();
            let matches = clean_lower == sel_lower
                || (clean_lower.len() > sel_lower.len()
                    && clean_lower.starts_with(&sel_lower)
                    && clean_lower.as_bytes()[sel_lower.len()] == b'/');
            if matches {
                let base_parent_len = sel.rsplit_once('/').map_or(0, |(p, _)| p.len() + 1);
                let rebased = clean.get(base_parent_len..).unwrap_or(clean);
                if !rebased.is_empty() {
                    return Some(PathBuf::from(rebased));
                }
            }
        }
        None
    }
}

/// Asynchronously creates a ZIP archive at `dest_zip` containing `sources` (files and directories
/// recursively), writing atomically via a temporary file and cleaning up on cancellation or error.
pub async fn create_archive(
    sources: Vec<PathBuf>,
    dest_zip: PathBuf,
    progress: Option<mpsc::Sender<OperationProgress>>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let op_id = alloc_archive_op_id();
    tokio::task::spawn_blocking(move || {
        create_archive_blocking(op_id, &sources, &dest_zip, progress.as_ref(), &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("Archive create task join failed: {err}"),
    })?
}

fn alloc_archive_op_id() -> u64 {
    NEXT_ARCHIVE_OP_ID.fetch_add(1, Ordering::Relaxed)
}

fn send_progress(tx: Option<&mpsc::Sender<OperationProgress>>, snapshot: OperationProgress) {
    if let Some(sender) = tx {
        if snapshot.finished || snapshot.cancelled || snapshot.error.is_some() {
            let _ = sender.blocking_send(snapshot);
        } else {
            let _ = sender.try_send(snapshot);
        }
    }
}

fn open_archive_file(archive_path: &Path) -> OnyxResult<(File, ArchiveFormat)> {
    let mut file = match File::open(archive_path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(OnyxError::NotFound {
                path: archive_path.to_path_buf(),
            });
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return Err(OnyxError::PermissionDenied {
                path: archive_path.to_path_buf(),
            });
        }
        Err(err) => return Err(OnyxError::Io(err)),
    };

    if let Some(fmt) = ArchiveFormat::from_path(archive_path) {
        return Ok((file, fmt));
    }

    // Fallback to magic-byte sniffing for archives without a standard extension.
    let mut magic = [0u8; 8];
    let n = file.read(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;

    if n >= 2 && magic[0] == 0x1F && magic[1] == 0x8B {
        Ok((file, ArchiveFormat::TarGz))
    } else if n >= 4
        && (magic[..4] == *b"PK\x03\x04"
            || magic[..4] == *b"PK\x05\x06"
            || magic[..4] == *b"PK\x07\x08")
    {
        Ok((file, ArchiveFormat::Zip))
    } else if n >= 6 && magic[..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        Ok((file, ArchiveFormat::SevenZ))
    } else if (n >= 8 && magic[..8] == [0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x01, 0x00])
        || (n >= 7 && magic[..7] == [0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00])
    {
        Ok((file, ArchiveFormat::Rar))
    } else {
        Err(OnyxError::OperationFailed {
            message: format!(
                "Unsupported or unrecognized archive format: '{}'",
                archive_path.display()
            ),
        })
    }
}

fn open_zip_from_file(file: File, archive_path: &Path) -> OnyxResult<ZipArchive<File>> {
    ZipArchive::new(file).map_err(|err| OnyxError::OperationFailed {
        message: format!(
            "Invalid or corrupt ZIP archive '{}': {err}",
            archive_path.display()
        ),
    })
}

/// Bounded, ratio-checked, and cancellable gzip reader used for `.tar.gz` / `.tgz` streams.
struct GuardedGzipReader<'a> {
    decoder: MultiGzDecoder<File>,
    archive_label: String,
    compressed_archive_bytes: u64,
    decompressed_bytes: u64,
    max_stream_bytes: u64,
    limits: ArchiveLimits,
    cancel: &'a CancellationToken,
    abort_error: Rc<RefCell<Option<OnyxError>>>,
}

impl<'a> GuardedGzipReader<'a> {
    fn new(
        file: File,
        archive_path: &Path,
        limits: ArchiveLimits,
        cancel: &'a CancellationToken,
    ) -> OnyxResult<(Self, Rc<RefCell<Option<OnyxError>>>)> {
        let compressed_archive_bytes = file.metadata()?.len();
        let abort_error = Rc::new(RefCell::new(None));
        // Allow tar header/padding overhead above `max_total_uncompressed_bytes` while still
        // capping runaway gzip streams (e.g., gigabytes of zero-block padding with zero entries).
        let tar_overhead = (limits.max_entries.min(DEFAULT_MAX_ARCHIVE_ENTRIES) as u64)
            .saturating_mul(2048)
            .saturating_add(65_536);
        let max_stream_bytes = limits
            .max_total_uncompressed_bytes
            .saturating_add(tar_overhead);

        let reader = Self {
            decoder: MultiGzDecoder::new(file),
            archive_label: archive_path.display().to_string(),
            compressed_archive_bytes,
            decompressed_bytes: 0,
            max_stream_bytes,
            limits,
            cancel,
            abort_error: Rc::clone(&abort_error),
        };
        Ok((reader, abort_error))
    }

    fn record_abort(&self, err: OnyxError) {
        let mut slot = self.abort_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    }
}

impl Read for GuardedGzipReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            self.record_abort(OnyxError::Cancelled);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Archive operation cancelled",
            ));
        }

        let n = self.decoder.read(buf)?;
        if n == 0 {
            return Ok(0);
        }

        self.decompressed_bytes = self.decompressed_bytes.saturating_add(n as u64);
        if self.decompressed_bytes > self.max_stream_bytes {
            self.record_abort(OnyxError::OperationFailed {
                message: format!(
                    "Archive '{}' decompressed stream ({} bytes) exceeds maximum limit of {} bytes",
                    self.archive_label,
                    self.decompressed_bytes,
                    self.limits.max_total_uncompressed_bytes
                ),
            });
            return Err(io::Error::other("archive decompressed byte limit exceeded"));
        }

        if let Err(ratio_err) = check_entry_compression_ratio(
            &self.archive_label,
            self.decompressed_bytes,
            self.compressed_archive_bytes,
            self.limits,
        ) {
            self.record_abort(ratio_err);
            return Err(io::Error::other("archive compression ratio exceeded"));
        }

        Ok(n)
    }
}

fn take_abort_or_tar_error(
    abort_error: &Rc<RefCell<Option<OnyxError>>>,
    archive_path: &Path,
    err: io::Error,
) -> OnyxError {
    if let Some(recorded) = abort_error.borrow_mut().take() {
        return recorded;
    }
    OnyxError::OperationFailed {
        message: format!(
            "Invalid or corrupt TAR.GZ archive '{}': {err}",
            archive_path.display()
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TarEntryKind {
    File,
    Dir,
    SkipMetadata,
}

fn classify_tar_entry_type(raw_name: &str, entry_type: tar::EntryType) -> OnyxResult<TarEntryKind> {
    match entry_type {
        tar::EntryType::Regular | tar::EntryType::Continuous => Ok(TarEntryKind::File),
        tar::EntryType::Directory => Ok(TarEntryKind::Dir),
        tar::EntryType::Symlink => Err(OnyxError::InvalidPath {
            message: format!("Refusing symlink entry '{raw_name}' in archive"),
        }),
        tar::EntryType::Link => Err(OnyxError::InvalidPath {
            message: format!("Refusing hardlink entry '{raw_name}' in archive"),
        }),
        tar::EntryType::XGlobalHeader
        | tar::EntryType::XHeader
        | tar::EntryType::GNULongName
        | tar::EntryType::GNULongLink => Ok(TarEntryKind::SkipMetadata),
        other => Err(OnyxError::InvalidPath {
            message: format!("Refusing unsupported special archive entry '{raw_name}' ({other:?})"),
        }),
    }
}

/// Validates a TAR member's raw path bytes against traversal, drive-prefix, and invalid-name attacks.
///
/// Returns `Ok(None)` for harmless archive-root directory markers (`.` or `./`), and
/// `Ok(Some((normalized_raw_name, clean_relative_path)))` for valid entries.
fn validate_tar_entry_path(
    raw_bytes: &[u8],
    is_dir: bool,
) -> OnyxResult<Option<(String, PathBuf)>> {
    if raw_bytes.is_empty() || raw_bytes.contains(&0) {
        return Err(OnyxError::InvalidPath {
            message: "Unsafe archive entry path: empty or contains NUL byte".to_string(),
        });
    }

    let raw_name = std::str::from_utf8(raw_bytes).map_err(|_| OnyxError::InvalidPath {
        message: "Archive entry path is not valid UTF-8".to_string(),
    })?;

    if is_dir && (raw_name == "." || raw_name == "./") {
        return Ok(None);
    }

    // Real-world tarballs created with `tar -czf out.tar.gz .` commonly prefix entries with `./`.
    let candidate = raw_name.strip_prefix("./").unwrap_or(raw_name);
    let clean_rel = validate_safe_relative_path(candidate, Some(PathBuf::from(candidate)))?;
    Ok(Some((candidate.to_string(), clean_rel)))
}

fn tar_mtime_to_utc(mtime: io::Result<u64>) -> Option<DateTime<Utc>> {
    let secs = mtime.ok()?;
    if secs == 0 {
        return None;
    }
    let secs_i64 = i64::try_from(secs).ok()?;
    DateTime::from_timestamp(secs_i64, 0)
}

/// Validates an archive member's raw name and enclosed path against Zip-Slip traversal attacks.
///
/// Rejects:
/// - Any null byte, drive colon (`:`), or leading slash/backslash
/// - Any `".."` or `"."` segment in raw `/` or `\` splits
/// - Any entry for which `enclosed_name()` returns `None`
/// - Any non-`Component::Normal` component or invalid Windows filename component
fn validate_safe_relative_path(raw_name: &str, enclosed: Option<PathBuf>) -> OnyxResult<PathBuf> {
    if raw_name.is_empty() || raw_name.contains('\0') || raw_name.contains(':') {
        return Err(OnyxError::InvalidPath {
            message: format!("Unsafe archive entry path: '{raw_name}'"),
        });
    }

    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(OnyxError::InvalidPath {
            message: format!("Archive entry cannot be an absolute path: '{raw_name}'"),
        });
    }

    for segment in raw_name.split(['/', '\\']) {
        if segment == ".." || segment == "." {
            return Err(OnyxError::InvalidPath {
                message: format!("Zip-Slip path traversal rejected in archive entry: '{raw_name}'"),
            });
        }
    }

    let enclosed_path = enclosed.ok_or_else(|| OnyxError::InvalidPath {
        message: format!("Zip-Slip enclosed_name validation rejected entry: '{raw_name}'"),
    })?;

    let mut clean_rel = PathBuf::new();
    for comp in enclosed_path.components() {
        match comp {
            Component::Normal(os_str) => {
                let part = os_str.to_string_lossy();
                validate_item_name(&part)?;
                clean_rel.push(os_str);
            }
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Zip-Slip disallowed path component in archive entry: '{raw_name}'"
                    ),
                });
            }
        }
    }

    if clean_rel.as_os_str().is_empty() {
        return Err(OnyxError::InvalidPath {
            message: format!("Archive entry resolved to an empty relative path: '{raw_name}'"),
        });
    }

    Ok(clean_rel)
}

fn check_entry_compression_ratio(
    entry_name: &str,
    uncompressed_size: u64,
    compressed_size: u64,
    limits: ArchiveLimits,
) -> OnyxResult<()> {
    if limits.max_compression_ratio == 0 || uncompressed_size < RATIO_GUARD_MIN_UNCOMPRESSED_BYTES {
        return Ok(());
    }

    let effective_compressed = compressed_size.max(1);
    let ratio = uncompressed_size / effective_compressed;
    if ratio > limits.max_compression_ratio {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive entry '{entry_name}' exceeds maximum compression ratio ({ratio}:1 > {}:1)",
                limits.max_compression_ratio
            ),
        });
    }
    Ok(())
}

fn zip_datetime_to_utc(dt: Option<zip::DateTime>) -> Option<DateTime<Utc>> {
    let dt = dt?;
    let date = NaiveDate::from_ymd_opt(
        i32::from(dt.year()),
        u32::from(dt.month()),
        u32::from(dt.day()),
    )?;
    let naive_dt = date.and_hms_opt(
        u32::from(dt.hour()),
        u32::from(dt.minute()),
        u32::from(dt.second()),
    )?;
    Some(Utc.from_utc_datetime(&naive_dt))
}

const WIN_ATTR_REPARSE_POINT: u32 = 0x0400;
const POSIX_FILE_TYPE_MASK: u32 = 0o170_000;
const POSIX_SYMLINK_MODE: u32 = 0o120_000;

fn map_7z_error(archive_path: &Path, err: sevenz_rust2::Error) -> OnyxError {
    map_7z_error_with_password(archive_path, err, false)
}

fn looks_like_wrong_7z_password_detail(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("crc")
        || lower.contains("checksum")
        || lower.contains("decrypt")
        || lower.contains("corrupt")
        || lower.contains("lzma")
}

fn map_7z_error_with_password(
    archive_path: &Path,
    err: sevenz_rust2::Error,
    has_password: bool,
) -> OnyxError {
    match err {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            OnyxError::OperationFailed {
                message: if has_password {
                    format!(
                        "Incorrect password for encrypted .7z archive '{}'",
                        archive_path.display()
                    )
                } else {
                    format!(
                        "Password-protected .7z archives are not supported: '{}'",
                        archive_path.display()
                    )
                },
            }
        }
        sevenz_rust2::Error::Io(io_err, _) | sevenz_rust2::Error::FileOpen(io_err, _) => {
            match io_err.kind() {
                io::ErrorKind::NotFound => OnyxError::NotFound {
                    path: archive_path.to_path_buf(),
                },
                io::ErrorKind::PermissionDenied => OnyxError::PermissionDenied {
                    path: archive_path.to_path_buf(),
                },
                _ => {
                    let detail = io_err.to_string();
                    let message = if has_password && looks_like_wrong_7z_password_detail(&detail) {
                        format!(
                            "Incorrect password for encrypted .7z archive '{}': {detail}",
                            archive_path.display()
                        )
                    } else {
                        format!(
                            "Invalid or corrupt .7z archive '{}': {detail}",
                            archive_path.display()
                        )
                    };
                    OnyxError::OperationFailed { message }
                }
            }
        }
        other => {
            let detail = other.to_string();
            let message = if has_password && looks_like_wrong_7z_password_detail(&detail) {
                format!(
                    "Incorrect password for encrypted .7z archive '{}': {detail}",
                    archive_path.display()
                )
            } else {
                format!(
                    "Invalid or corrupt .7z archive '{}': {detail}",
                    archive_path.display()
                )
            };
            OnyxError::OperationFailed { message }
        }
    }
}

fn map_7z_data_read_error(
    archive_path: &Path,
    action: &str,
    raw_name: &str,
    has_password: bool,
    has_encrypted_entry: bool,
    err: io::Error,
) -> OnyxError {
    if has_password && has_encrypted_entry {
        OnyxError::OperationFailed {
            message: format!(
                "Incorrect password for encrypted .7z archive '{}': {err}",
                archive_path.display()
            ),
        }
    } else {
        OnyxError::OperationFailed {
            message: format!("{action} '{raw_name}': {err}"),
        }
    }
}

fn check_7z_entry_not_symlink(entry: &sevenz_rust2::ArchiveEntry) -> OnyxResult<()> {
    if entry.has_windows_attributes {
        let attrs = entry.windows_attributes;
        if (attrs & WIN_ATTR_REPARSE_POINT) != 0 {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Refusing symlink/reparse entry '{}' in .7z archive",
                    entry.name
                ),
            });
        }
        let posix_mode = attrs >> 16;
        if (posix_mode & POSIX_FILE_TYPE_MASK) == POSIX_SYMLINK_MODE {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Refusing POSIX symlink entry '{}' in .7z archive",
                    entry.name
                ),
            });
        }
    }
    if entry.is_anti_item {
        return Err(OnyxError::InvalidPath {
            message: format!(
                "Refusing unsupported anti-item entry '{}' in .7z archive",
                entry.name
            ),
        });
    }
    Ok(())
}

fn nt_time_to_utc(has_date: bool, nt_time: sevenz_rust2::NtTime) -> Option<DateTime<Utc>> {
    if !has_date {
        return None;
    }
    let raw = u64::from(nt_time);
    let unix_epoch_ticks = u64::from(sevenz_rust2::NtTime::UNIX_EPOCH);
    let ticks_since_unix = raw.checked_sub(unix_epoch_ticks)?;
    let secs = i64::try_from(ticks_since_unix / 10_000_000).ok()?;
    let nanos = u32::try_from((ticks_since_unix % 10_000_000) * 100).ok()?;
    DateTime::from_timestamp(secs, nanos)
}

fn check_7z_stream_limits(
    raw_name: &str,
    cumulative_uncompressed: u64,
    archive_file_len: u64,
    limits: ArchiveLimits,
) -> OnyxResult<()> {
    if cumulative_uncompressed > limits.max_total_uncompressed_bytes {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive total uncompressed size ({cumulative_uncompressed} bytes) exceeds limit of {} bytes",
                limits.max_total_uncompressed_bytes
            ),
        });
    }
    check_entry_compression_ratio(raw_name, cumulative_uncompressed, archive_file_len, limits)
}

fn list_archive_entries_blocking(
    archive_path: &Path,
    limits: ArchiveLimits,
    password: Option<&str>,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let (file, format) = open_archive_file(archive_path)?;
    match format {
        ArchiveFormat::Zip => list_zip_entries_blocking(file, archive_path, limits, cancel),
        ArchiveFormat::TarGz => list_tar_gz_entries_blocking(file, archive_path, limits, cancel),
        ArchiveFormat::SevenZ => {
            list_7z_entries_blocking(file, archive_path, limits, password, cancel)
        }
        ArchiveFormat::Rar | ArchiveFormat::Iso => {
            drop(file);
            list_rar_entries_blocking(archive_path, limits, cancel)
        }
    }
}

fn list_zip_entries_blocking(
    file: File,
    archive_path: &Path,
    limits: ArchiveLimits,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    let mut archive = open_zip_from_file(file, archive_path)?;
    let count = archive.len();
    if count > limits.max_entries {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive contains {count} entries, exceeding limit of {}",
                limits.max_entries
            ),
        });
    }

    let mut entries = Vec::with_capacity(count);
    let mut cumulative_uncompressed = 0u64;

    for idx in 0..count {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let entry = archive
            .by_index(idx)
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("Failed to read archive entry #{idx}: {err}"),
            })?;

        let raw_name = entry.name().to_string();
        let relative_path = validate_safe_relative_path(&raw_name, entry.enclosed_name())?;
        let size = entry.size();
        let compressed_size = entry.compressed_size();

        check_entry_compression_ratio(&raw_name, size, compressed_size, limits)?;
        cumulative_uncompressed = cumulative_uncompressed.saturating_add(size);
        if cumulative_uncompressed > limits.max_total_uncompressed_bytes {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive total uncompressed size ({cumulative_uncompressed} bytes) exceeds limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                ),
            });
        }

        let name = relative_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw_name.trim_end_matches(['/', '\\']).to_string());
        let is_dir = entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let modified = zip_datetime_to_utc(entry.last_modified());

        entries.push(ArchiveEntry {
            name,
            relative_path,
            size,
            compressed_size,
            is_dir,
            modified,
        });
    }

    Ok(entries)
}

fn list_tar_gz_entries_blocking(
    file: File,
    archive_path: &Path,
    limits: ArchiveLimits,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    let (reader, abort_error) = GuardedGzipReader::new(file, archive_path, limits, cancel)?;
    let mut archive = tar::Archive::new(reader);

    let tar_entries = archive
        .entries()
        .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;

    let mut entries = Vec::new();
    let mut cumulative_uncompressed = 0u64;

    for entry_res in tar_entries {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let entry =
            entry_res.map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;
        let entry_type = entry.header().entry_type();
        let raw_bytes = entry.path_bytes();
        let raw_preview = String::from_utf8_lossy(&raw_bytes);

        let is_dir = match classify_tar_entry_type(&raw_preview, entry_type)? {
            TarEntryKind::File => false,
            TarEntryKind::Dir => true,
            TarEntryKind::SkipMetadata => continue,
        };

        let Some((raw_name, relative_path)) = validate_tar_entry_path(&raw_bytes, is_dir)? else {
            continue;
        };

        if entries.len() >= limits.max_entries {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive contains more than {} entries, exceeding limit",
                    limits.max_entries
                ),
            });
        }

        let size = if is_dir {
            0
        } else {
            entry
                .header()
                .size()
                .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?
        };

        cumulative_uncompressed = cumulative_uncompressed.saturating_add(size);
        if cumulative_uncompressed > limits.max_total_uncompressed_bytes {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive total uncompressed size ({cumulative_uncompressed} bytes) exceeds limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                ),
            });
        }

        let name = relative_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw_name.trim_end_matches(['/', '\\']).to_string());
        let modified = tar_mtime_to_utc(entry.header().mtime());

        entries.push(ArchiveEntry {
            name,
            relative_path,
            size,
            compressed_size: 0,
            is_dir,
            modified,
        });
    }

    Ok(entries)
}

fn list_7z_entries_blocking(
    file: File,
    archive_path: &Path,
    limits: ArchiveLimits,
    password: Option<&str>,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    let archive_file_len = file.metadata()?.len();
    let has_password = password.is_some_and(|pw| !pw.is_empty());
    let sevenz_pw = match password {
        Some(pw) if !pw.is_empty() => Password::new(pw),
        _ => Password::empty(),
    };
    let reader = ArchiveReader::new(file, sevenz_pw)
        .map_err(|err| map_7z_error_with_password(archive_path, err, has_password))?;

    let count = reader.archive().files.len();
    if count > limits.max_entries {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive contains {count} entries, exceeding limit of {}",
                limits.max_entries
            ),
        });
    }

    let mut entries = Vec::with_capacity(count);
    let mut cumulative_uncompressed = 0u64;

    for entry in &reader.archive().files {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        check_7z_entry_not_symlink(entry)?;
        let raw_name = entry.name.as_str();
        let relative_path = validate_safe_relative_path(raw_name, Some(PathBuf::from(raw_name)))?;
        let is_dir = entry.is_directory || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let size = if is_dir { 0 } else { entry.size };
        let compressed_size = if is_dir { 0 } else { entry.compressed_size };

        cumulative_uncompressed = cumulative_uncompressed.saturating_add(size);
        check_7z_stream_limits(raw_name, cumulative_uncompressed, archive_file_len, limits)?;

        let name = relative_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw_name.trim_end_matches(['/', '\\']).to_string());
        let modified = nt_time_to_utc(entry.has_last_modified_date, entry.last_modified_date);

        entries.push(ArchiveEntry {
            name,
            relative_path,
            size,
            compressed_size,
            is_dir,
            modified,
        });
    }

    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn extract_archive_filtered_blocking(
    op_id: u64,
    archive_path: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    password: Option<&str>,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    let (file, format) = open_archive_file(archive_path)?;
    match format {
        ArchiveFormat::Zip => extract_zip_archive_blocking(
            op_id,
            file,
            archive_path,
            dest_dir,
            policy,
            limits,
            filter,
            progress,
            cancel,
        ),
        ArchiveFormat::TarGz => {
            drop(file);
            extract_tar_gz_archive_blocking(
                op_id,
                archive_path,
                dest_dir,
                policy,
                limits,
                filter,
                progress,
                cancel,
            )
        }
        ArchiveFormat::SevenZ => extract_7z_archive_blocking(
            op_id,
            file,
            archive_path,
            dest_dir,
            policy,
            limits,
            filter,
            password,
            progress,
            cancel,
        ),
        ArchiveFormat::Rar | ArchiveFormat::Iso => {
            drop(file);
            extract_rar_archive_blocking(
                op_id,
                archive_path,
                dest_dir,
                policy,
                limits,
                filter,
                progress,
                cancel,
            )
        }
    }
}

fn bsdtar_executable() -> PathBuf {
    let sys_tar = PathBuf::from(r"C:\Windows\System32\tar.exe");
    if sys_tar.is_file() {
        sys_tar
    } else {
        PathBuf::from("tar.exe")
    }
}

fn run_bsdtar_with_cancel(
    args: &[OsString],
    cancel: &CancellationToken,
) -> OnyxResult<std::process::Output> {
    let exe = bsdtar_executable();
    let mut cmd = Command::new(&exe);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| OnyxError::OperationFailed {
        message: format!(
            "Failed to launch Windows tar.exe ({}): {err}",
            exe.display()
        ),
    })?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let (status, stdout_bytes, stderr_bytes) = std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let wait_res = loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                break Err(OnyxError::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(err) => break Err(OnyxError::Io(err)),
            }
        };

        let out = out_handle.join().unwrap_or_default();
        let err = err_handle.join().unwrap_or_default();
        (wait_res, out, err)
    });

    let status = status?;
    Ok(std::process::Output {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

#[derive(Debug)]
struct ParsedBsdtarLine {
    is_dir: bool,
    size: u64,
    raw_name: String,
}

fn parse_bsdtar_verbose_line(raw_line: &str) -> OnyxResult<Option<ParsedBsdtarLine>> {
    let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
    if line.trim().is_empty() {
        return Ok(None);
    }

    // `bsdtar -tvf` writes `<mode> <links> <owner> <group> <size> <date-tok1> <date-tok2> <date-tok3> <path>`.
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut in_tok = false;
    let mut tok_start = 0usize;
    for (idx, ch) in line.char_indices() {
        if ch.is_ascii_whitespace() {
            if in_tok {
                spans.push((tok_start, idx));
                in_tok = false;
                if spans.len() == 8 {
                    break;
                }
            }
        } else if !in_tok {
            in_tok = true;
            tok_start = idx;
        }
    }
    if in_tok && spans.len() < 8 {
        spans.push((tok_start, line.len()));
    }
    if spans.len() < 8 {
        return Err(OnyxError::OperationFailed {
            message: format!("Unrecognized RAR listing line from bsdtar: '{line}'"),
        });
    }

    let mode = &line[spans[0].0..spans[0].1];
    if mode.starts_with('l') || mode.starts_with('h') {
        return Err(OnyxError::InvalidPath {
            message: format!("Refusing symlink or hardlink entry in RAR archive: '{line}'"),
        });
    }
    let is_dir = mode.starts_with('d');
    let size: u64 =
        line[spans[4].0..spans[4].1]
            .parse()
            .map_err(|_| OnyxError::OperationFailed {
                message: format!("Invalid size column in bsdtar listing: '{line}'"),
            })?;

    let after = spans[7].1;
    let raw_name = if line.as_bytes().get(after) == Some(&b' ') {
        &line[after + 1..]
    } else {
        line[after..].trim_start()
    };
    if raw_name.is_empty() {
        return Ok(None);
    }

    Ok(Some(ParsedBsdtarLine {
        is_dir,
        size,
        raw_name: raw_name.to_string(),
    }))
}

fn escape_bsdtar_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '[' | ']' | '*' | '?') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Longest command line Onyx hands to bsdtar, in bytes of member patterns.
///
/// `CreateProcessW` rejects command lines above 32767 UTF-16 characters; this budget
/// keeps room for the executable path, the fixed flags, and the per-argument quoting.
const BSDTAR_SELECTION_ARG_BUDGET: usize = 24_000;

/// Splits the selected archive members into bsdtar pattern batches that each fit one
/// Windows command line, keeping the extraction limited to those members however many
/// of them were selected.
fn bsdtar_selection_batches(entries: &[(ArchiveEntry, String, PathBuf)]) -> Vec<Vec<OsString>> {
    let mut batches: Vec<Vec<OsString>> = Vec::new();
    let mut batch: Vec<OsString> = Vec::new();
    let mut batch_bytes = 0usize;

    for (entry, raw_verbatim, _) in entries {
        let mut raw = raw_verbatim.replace('\\', "/");
        if entry.is_dir && !raw.ends_with('/') {
            raw.push('/');
        }
        let pattern = escape_bsdtar_pattern(&raw);
        // Windows wraps each argument in quotes and separates them with one space.
        let cost = pattern.len() + 3;
        if !batch.is_empty() && batch_bytes + cost > BSDTAR_SELECTION_ARG_BUDGET {
            batch_bytes = 0;
            batches.push(std::mem::take(&mut batch));
        }
        batch_bytes += cost;
        batch.push(OsString::from(pattern));
    }

    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

fn list_rar_entries_blocking(
    archive_path: &Path,
    limits: ArchiveLimits,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<ArchiveEntry>> {
    Ok(
        list_rar_entries_with_raw_blocking(archive_path, limits, cancel)?
            .into_iter()
            .map(|(entry, _)| entry)
            .collect(),
    )
}

fn list_rar_entries_with_raw_blocking(
    archive_path: &Path,
    limits: ArchiveLimits,
    cancel: &CancellationToken,
) -> OnyxResult<Vec<(ArchiveEntry, String)>> {
    let archive_meta = fs::metadata(archive_path)?;
    let archive_file_len = archive_meta.len();
    let display_archive = OsString::from(normalize_display_path(archive_path));

    let output = run_bsdtar_with_cancel(&[OsString::from("-tvf"), display_archive], cancel)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Failed to list .rar archive '{}': {}",
                archive_path.display(),
                stderr.trim()
            ),
        });
    }

    let listing = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    let mut cumulative_uncompressed = 0u64;

    for line in listing.lines() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let Some(parsed) = parse_bsdtar_verbose_line(line)? else {
            continue;
        };

        let raw_verbatim = parsed.raw_name.clone();
        let raw_trimmed = raw_verbatim.strip_prefix("./").unwrap_or(&raw_verbatim);
        if raw_trimmed == "." || raw_trimmed.is_empty() {
            continue;
        }
        let rel_path = validate_safe_relative_path(raw_trimmed, Some(PathBuf::from(raw_trimmed)))?;

        if entries.len() >= limits.max_entries {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive contains more than {} entries, exceeding limit",
                    limits.max_entries
                ),
            });
        }

        let is_dir = parsed.is_dir || raw_trimmed.ends_with('/') || raw_trimmed.ends_with('\\');
        let size = if is_dir { 0 } else { parsed.size };
        cumulative_uncompressed = cumulative_uncompressed.saturating_add(size);
        check_7z_stream_limits(
            raw_trimmed,
            cumulative_uncompressed,
            archive_file_len,
            limits,
        )?;

        let name = rel_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw_trimmed.trim_end_matches(['/', '\\']).to_string());

        entries.push((
            ArchiveEntry {
                name,
                relative_path: rel_path,
                size,
                compressed_size: 0,
                is_dir,
                modified: None,
            },
            raw_verbatim,
        ));
    }

    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn extract_rar_archive_blocking(
    op_id: u64,
    archive_path: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    fs::create_dir_all(dest_dir)?;
    let canon_dest_dir = fs::canonicalize(dest_dir)?;

    // Pass 1 (Pre-flight): verify every member path, entry count, size limit, and symlink absence
    // BEFORE spawning `tar -xf` so traversal or bomb archives never touch disk.
    let list_limits = if filter.is_some() {
        ArchiveLimits {
            max_total_uncompressed_bytes: limits
                .max_total_uncompressed_bytes
                .max(DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES),
            ..limits
        }
    } else {
        limits
    };
    let validated = list_rar_entries_with_raw_blocking(archive_path, list_limits, cancel)?;
    let mut selected_entries: Vec<(ArchiveEntry, String, PathBuf)> = Vec::new();
    let mut declared_total_bytes = 0u64;

    for (entry, raw_verbatim) in validated {
        let candidate_target = canon_dest_dir.join(&entry.relative_path);
        if !is_same_or_descendant(&canon_dest_dir, &candidate_target)
            || is_same_normalized_path(&canon_dest_dir, &candidate_target)
        {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Zip-Slip guard blocked RAR extraction outside destination: '{}'",
                    entry.relative_path.display()
                ),
            });
        }

        let target_rel = if let Some(sel) = filter {
            let Some(rebased) = sel.match_and_rebase(&entry.relative_path) else {
                continue;
            };
            rebased
        } else {
            entry.relative_path.clone()
        };

        if !entry.is_dir {
            declared_total_bytes = declared_total_bytes.saturating_add(entry.size);
            if declared_total_bytes > limits.max_total_uncompressed_bytes {
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Archive total uncompressed size ({declared_total_bytes} bytes) exceeds limit of {} bytes",
                        limits.max_total_uncompressed_bytes
                    ),
                });
            }
        }
        selected_entries.push((entry, raw_verbatim, target_rel));
    }

    if selected_entries.is_empty() {
        return Ok(OperationReport::default());
    }

    let stage_dir = tempfile::Builder::new()
        .prefix(".onyx_rar_stage_")
        .tempdir_in(dest_dir)?;
    let stage_root = stage_dir.path();

    // A selective extraction names its members on the bsdtar command line, which Windows
    // caps at 32k characters. Batches keep a large selection selective instead of falling
    // back to staging the whole archive, which would need the disk space of every member.
    let selection_batches = if filter.is_some() {
        bsdtar_selection_batches(&selected_entries)
    } else {
        vec![Vec::new()]
    };
    for patterns in selection_batches {
        let mut args = vec![
            OsString::from("-xf"),
            OsString::from(normalize_display_path(archive_path)),
            OsString::from("-C"),
            OsString::from(normalize_display_path(stage_root)),
        ];
        if !patterns.is_empty() {
            args.push(OsString::from("--"));
            args.extend(patterns);
        }

        let output = run_bsdtar_with_cancel(&args, cancel)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Failed to extract .rar archive '{}': {}",
                    archive_path.display(),
                    stderr.trim()
                ),
            });
        }
    }

    let total_items = selected_entries.len();
    let mut report = OperationReport::default();
    let mut recorded_succeeded = HashSet::<PathBuf>::new();
    let mut created_keys = HashSet::<String>::new();
    let mut overwritten_disk_keys = HashSet::<String>::new();
    let mut bytes_extracted = 0u64;
    let mut completed_items = 0usize;

    for (idx, (entry, _, rel_path)) in selected_entries.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let staged_path = stage_root.join(&entry.relative_path);
        let staged_meta = match fs::symlink_metadata(&staged_path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                completed_items += 1;
                continue;
            }
            Err(err) => return Err(OnyxError::Io(err)),
        };
        if is_reparse_or_symlink(&staged_meta) {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Refusing symlink/reparse staged from RAR archive: '{}'",
                    entry.relative_path.display()
                ),
            });
        }

        ensure_safe_parent_chain(dest_dir, &rel_path)?;
        let raw_name = entry.relative_path.to_string_lossy().replace('\\', "/");

        if entry.is_dir || staged_meta.is_dir() {
            extract_directory_entry(
                dest_dir,
                &raw_name,
                &rel_path,
                policy,
                &mut report,
                &mut recorded_succeeded,
            )?;
            completed_items += 1;
            continue;
        }

        let Some((target_path, existed_on_disk)) = resolve_file_target_path_with_status(
            dest_dir,
            &canon_dest_dir,
            &raw_name,
            &rel_path,
            policy,
            &mut report,
        )?
        else {
            completed_items += 1;
            continue;
        };

        let target_key = normalize_zip_target_key(&target_path);
        if existed_on_disk {
            if !created_keys.contains(&target_key) {
                overwritten_disk_keys.insert(target_key);
            }
        } else {
            created_keys.insert(target_key);
        }

        if let Some(parent_rel) = rel_path.parent()
            && !parent_rel.as_os_str().is_empty()
        {
            create_missing_dirs_under(
                dest_dir,
                parent_rel,
                &mut report.succeeded,
                &mut recorded_succeeded,
            )?;
        }

        let target_parent = target_path.parent().ok_or_else(|| OnyxError::InvalidPath {
            message: format!(
                "Target file path '{}' has no parent directory",
                target_path.display()
            ),
        })?;
        let temp_extract_path = target_parent.join(format!(
            ".onyx_extract_tmp_{}_{}_{}",
            std::process::id(),
            op_id,
            idx
        ));

        if let Err(err) = fs::rename(&staged_path, &temp_extract_path) {
            let mut src_f = File::open(&staged_path)?;
            let mut dst_f = File::create(&temp_extract_path)?;
            let mut copy_buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
            let copy_res = (|| -> OnyxResult<()> {
                loop {
                    if cancel.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    let n = src_f.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    dst_f.write_all(&copy_buf[..n])?;
                }
                dst_f.flush()?;
                dst_f.sync_all()?;
                Ok(())
            })();
            if let Err(copy_err) = copy_res {
                let _ = fs::remove_file(&temp_extract_path);
                return Err(copy_err);
            }
            let _ = err;
        }

        replace_file_atomically(&temp_extract_path, &target_path)?;
        bytes_extracted = bytes_extracted.saturating_add(staged_meta.len());
        if bytes_extracted > limits.max_total_uncompressed_bytes {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                ),
            });
        }
        if recorded_succeeded.insert(target_path.clone()) {
            report.succeeded.push(target_path);
        }
        completed_items += 1;

        send_progress(
            progress,
            OperationProgress {
                op_id,
                kind: OperationKind::ExtractArchive,
                current_item: raw_name,
                completed_items,
                total_items,
                bytes_copied: bytes_extracted,
                total_bytes: declared_total_bytes,
                finished: false,
                cancelled: false,
                error: None,
            },
        );
    }

    let undo_paths: Vec<PathBuf> = report
        .succeeded
        .iter()
        .filter(|p| !overwritten_disk_keys.contains(&normalize_zip_target_key(p)))
        .cloned()
        .collect();
    if !undo_paths.is_empty() {
        report.undo_action = Some(UndoAction::RecycleCreatedCopies(undo_paths));
    }

    send_progress(
        progress,
        OperationProgress {
            op_id,
            kind: OperationKind::ExtractArchive,
            current_item: String::new(),
            completed_items,
            total_items,
            bytes_copied: bytes_extracted,
            total_bytes: declared_total_bytes,
            finished: true,
            cancelled: false,
            error: None,
        },
    );

    Ok(report)
}

/// Resolves and creates a directory archive entry under `dest_dir`, enforcing conflict policy
/// and symlink safety, without adding pre-existing directories to `report.succeeded`.
fn extract_directory_entry(
    dest_dir: &Path,
    raw_name: &str,
    rel_path: &Path,
    policy: ConflictPolicy,
    report: &mut OperationReport,
    recorded_succeeded: &mut HashSet<PathBuf>,
) -> OnyxResult<()> {
    let desired_target = dest_dir.join(rel_path);
    match fs::symlink_metadata(&desired_target) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Refusing to extract into symlink/reparse directory '{}'",
                        desired_target.display()
                    ),
                });
            }
            if !meta.is_dir() {
                match policy {
                    ConflictPolicy::Skip => {
                        report.skipped.push(desired_target);
                    }
                    ConflictPolicy::Overwrite => {
                        return Err(OnyxError::OperationFailed {
                            message: format!(
                                "Cannot overwrite existing file '{}' with directory archive entry '{raw_name}'",
                                desired_target.display()
                            ),
                        });
                    }
                    ConflictPolicy::AutoRename => {
                        if let Some(parent_rel) = rel_path.parent()
                            && !parent_rel.as_os_str().is_empty()
                        {
                            create_missing_dirs_under(
                                dest_dir,
                                parent_rel,
                                &mut report.succeeded,
                                recorded_succeeded,
                            )?;
                        }
                        let renamed = generate_auto_rename_path(&desired_target)?;
                        fs::create_dir(&renamed)?;
                        if recorded_succeeded.insert(renamed.clone()) {
                            report.succeeded.push(renamed);
                        }
                    }
                    ConflictPolicy::Cancel => return Err(OnyxError::Cancelled),
                    ConflictPolicy::Fail => {
                        return Err(OnyxError::AlreadyExists {
                            path: desired_target,
                        });
                    }
                }
            }
            // Pre-existing directory: never push to `report.succeeded` so Undo never recycles it.
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create_missing_dirs_under(
                dest_dir,
                rel_path,
                &mut report.succeeded,
                recorded_succeeded,
            )?;
        }
        Err(err) => return Err(OnyxError::Io(err)),
    }
    Ok(())
}

/// Resolves the final file target path for a file archive entry, applying `policy` and verifying
/// that the resolved path (including any auto-renamed variant) remains strictly inside `canon_dest_dir`.
///
/// Returns `Ok(None)` if the entry should be skipped under `ConflictPolicy::Skip`,
/// or `Ok(Some((target_path, existed_on_disk)))`.
fn resolve_file_target_path_with_status(
    dest_dir: &Path,
    canon_dest_dir: &Path,
    raw_name: &str,
    rel_path: &Path,
    policy: ConflictPolicy,
    report: &mut OperationReport,
) -> OnyxResult<Option<(PathBuf, bool)>> {
    let desired_target = dest_dir.join(rel_path);
    let (target_path, existed_on_disk) = match fs::symlink_metadata(&desired_target) {
        Ok(meta) => match policy {
            ConflictPolicy::Skip => {
                report.skipped.push(desired_target);
                return Ok(None);
            }
            ConflictPolicy::Overwrite => {
                if is_reparse_or_symlink(&meta) {
                    return Err(OnyxError::InvalidPath {
                        message: format!(
                            "Refusing to overwrite symlink or reparse point '{}'",
                            desired_target.display()
                        ),
                    });
                }
                if meta.is_dir() {
                    return Err(OnyxError::OperationFailed {
                        message: format!(
                            "Cannot overwrite existing directory '{}' with file archive entry '{raw_name}'",
                            desired_target.display()
                        ),
                    });
                }
                (desired_target, true)
            }
            ConflictPolicy::AutoRename => (generate_auto_rename_path(&desired_target)?, false),
            ConflictPolicy::Cancel => return Err(OnyxError::Cancelled),
            ConflictPolicy::Fail => {
                return Err(OnyxError::AlreadyExists {
                    path: desired_target,
                });
            }
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => (desired_target, false),
        Err(err) => return Err(OnyxError::Io(err)),
    };

    // Final boundary check on resolved target path (including any auto-renamed variant).
    if !is_same_or_descendant(canon_dest_dir, &target_path)
        || is_same_normalized_path(canon_dest_dir, &target_path)
    {
        return Err(OnyxError::InvalidPath {
            message: format!(
                "Target path '{}' escaped destination directory '{}'",
                target_path.display(),
                dest_dir.display()
            ),
        });
    }

    Ok(Some((target_path, existed_on_disk)))
}

struct ValidatedZipEntry {
    idx: usize,
    raw_name: String,
    effective_rel: PathBuf,
    is_dir: bool,
    compressed_size: u64,
    uncompressed_size: u64,
    data_start: u64,
    compression: CompressionMethod,
    crc32: u32,
    encrypted: bool,
}

struct ZipExtractTask {
    idx: usize,
    raw_name: String,
    target_path: PathBuf,
    compressed_size: u64,
    uncompressed_size: u64,
    data_start: u64,
    compression: CompressionMethod,
    crc32: u32,
    encrypted: bool,
    existed_before: bool,
    existed_on_disk: bool,
}

fn normalize_zip_name_key(name: &OsStr) -> String {
    name.to_string_lossy()
        .trim_end_matches(['.', ' '])
        .to_uppercase()
}

fn normalize_zip_target_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        normalize_display_path(path).to_uppercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

fn generate_unique_zip_auto_rename_path(
    desired: &Path,
    planned_targets: &HashSet<String>,
) -> OnyxResult<PathBuf> {
    let parent = desired.parent().ok_or_else(|| OnyxError::InvalidPath {
        message: format!("Cannot derive parent directory for '{}'", desired.display()),
    })?;
    let file_name = desired
        .file_name()
        .ok_or_else(|| OnyxError::InvalidPath {
            message: format!("Missing file name in '{}'", desired.display()),
        })?
        .to_string_lossy();
    let stem = desired
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.into_owned());
    let ext = desired
        .extension()
        .map(|e| e.to_string_lossy().into_owned());

    for counter in 2u32..=100_000 {
        let candidate_name = match &ext {
            Some(extension) => format!("{stem} ({counter}).{extension}"),
            None => format!("{stem} ({counter})"),
        };
        let candidate = parent.join(candidate_name);
        let key = normalize_zip_target_key(&candidate);
        if fs::symlink_metadata(&candidate).is_err() && !planned_targets.contains(&key) {
            return Ok(candidate);
        }
    }

    Err(OnyxError::OperationFailed {
        message: format!("Exhausted auto-rename attempts for '{}'", desired.display()),
    })
}

fn is_lexical_safe_relative(rel_path: &Path) -> bool {
    !rel_path.as_os_str().is_empty()
        && rel_path
            .components()
            .all(|comp| matches!(comp, Component::Normal(_)))
}

fn preflight_zip_entries<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    cancel: &CancellationToken,
) -> OnyxResult<(usize, u64, Vec<ValidatedZipEntry>)> {
    let total_entries = archive.len();
    if total_entries > limits.max_entries {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive contains {total_entries} entries, exceeding limit of {}",
                limits.max_entries
            ),
        });
    }

    let mut validated_entries = Vec::with_capacity(total_entries);
    let mut declared_total_bytes = 0u64;

    for idx in 0..total_entries {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let entry = archive
            .by_index_raw(idx)
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("Failed to inspect archive entry #{idx}: {err}"),
            })?;

        let raw_name = entry.name().to_string();
        let rel_path = validate_safe_relative_path(&raw_name, entry.enclosed_name())?;
        if !is_lexical_safe_relative(&rel_path) {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Zip-Slip guard blocked extraction outside destination directory: '{raw_name}'"
                ),
            });
        }

        let size = entry.size();
        let compressed_size = entry.compressed_size();
        let is_dir = entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let compression = entry.compression();
        let crc32 = entry.crc32();
        let encrypted = entry.encrypted();
        let data_start = entry.data_start();
        let effective_rel = if let Some(sel) = filter {
            let Some(rebased) = sel.match_and_rebase(&rel_path) else {
                continue;
            };
            if !is_lexical_safe_relative(&rebased) {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Zip-Slip guard blocked rebased path outside destination directory: '{raw_name}'"
                    ),
                });
            }
            rebased
        } else {
            rel_path
        };

        check_entry_compression_ratio(&raw_name, size, compressed_size, limits)?;

        declared_total_bytes = declared_total_bytes.saturating_add(size);
        if declared_total_bytes > limits.max_total_uncompressed_bytes {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive uncompressed total ({declared_total_bytes} bytes) exceeds limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                ),
            });
        }

        validated_entries.push(ValidatedZipEntry {
            idx,
            raw_name,
            effective_rel,
            is_dir,
            compressed_size,
            uncompressed_size: size,
            data_start,
            compression,
            crc32,
            encrypted,
        });
    }

    let total_items = if filter.is_some() {
        validated_entries.len()
    } else {
        total_entries
    };
    Ok((total_items, declared_total_bytes, validated_entries))
}

fn task_write_path(task: &ZipExtractTask, op_id: u64) -> OnyxResult<PathBuf> {
    if task.existed_before {
        let target_parent = task
            .target_path
            .parent()
            .ok_or_else(|| OnyxError::InvalidPath {
                message: format!(
                    "Target file path '{}' has no parent directory",
                    task.target_path.display()
                ),
            })?;
        Ok(target_parent.join(format!(
            ".onyx_extract_tmp_{}_{}_{}",
            std::process::id(),
            op_id,
            task.idx
        )))
    } else {
        Ok(task.target_path.clone())
    }
}

fn emit_zip_task_progress(
    task: &ZipExtractTask,
    op_id: u64,
    total_items: usize,
    declared_total_bytes: u64,
    bytes_extracted: &AtomicU64,
    completed_items: &AtomicUsize,
    progress: Option<&mpsc::Sender<OperationProgress>>,
) {
    let done = completed_items.fetch_add(1, Ordering::Relaxed) + 1;
    let total_copied = bytes_extracted.load(Ordering::Relaxed);
    if progress.is_some() {
        send_progress(
            progress,
            OperationProgress {
                op_id,
                kind: OperationKind::ExtractArchive,
                current_item: task.raw_name.clone(),
                completed_items: done,
                total_items,
                bytes_copied: total_copied,
                total_bytes: declared_total_bytes,
                finished: false,
                cancelled: false,
                error: None,
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_deflate_slice_to_file(
    raw: &[u8],
    write_path: &Path,
    task: &ZipExtractTask,
    limits: ArchiveLimits,
    bytes_extracted: &AtomicU64,
    abort: &AtomicBool,
    stream_buf: &mut [u8],
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    let mut decoder = DeflateDecoder::new(raw);
    let mut out_file = File::create(write_path)?;
    let mut entry_bytes_written = 0u64;
    let mut crc = Crc::new();

    loop {
        if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
            return Err(OnyxError::Cancelled);
        }
        let n = decoder
            .read(stream_buf)
            .map_err(|err| OnyxError::OperationFailed {
                message: format!(
                    "Failed reading compressed data for '{}': {err}",
                    task.raw_name
                ),
            })?;
        if n == 0 {
            break;
        }
        entry_bytes_written = entry_bytes_written.saturating_add(n as u64);
        let total_now = bytes_extracted.fetch_add(n as u64, Ordering::Relaxed) + (n as u64);
        if total_now > limits.max_total_uncompressed_bytes {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                    limits.max_total_uncompressed_bytes
                ),
            });
        }
        check_entry_compression_ratio(
            &task.raw_name,
            entry_bytes_written,
            task.compressed_size,
            limits,
        )?;
        let chunk = &stream_buf[..n];
        crc.update(chunk);
        out_file.write_all(chunk)?;
    }

    if crc.sum() != task.crc32 {
        return Err(OnyxError::OperationFailed {
            message: format!("CRC32 mismatch extracting '{}'", task.raw_name),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_mapped_zip_task<'a>(
    mapped_bytes: &'a [u8],
    fallback_archive: &mut Option<ZipArchive<Cursor<&'a [u8]>>>,
    task: &ZipExtractTask,
    op_id: u64,
    total_items: usize,
    declared_total_bytes: u64,
    limits: ArchiveLimits,
    bytes_extracted: &AtomicU64,
    completed_items: &AtomicUsize,
    abort: &AtomicBool,
    decompressor: &mut Decompress,
    out_buf: &mut Vec<u8>,
    stream_buf: &mut [u8],
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
        return Err(OnyxError::Cancelled);
    }

    let raw_slice = if !task.encrypted
        && matches!(
            task.compression,
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
        task.data_start
            .checked_add(task.compressed_size)
            .and_then(|end| {
                let start = usize::try_from(task.data_start).ok()?;
                let end = usize::try_from(end).ok()?;
                mapped_bytes.get(start..end)
            })
    } else {
        None
    };

    let Some(raw) = raw_slice else {
        let archive = match fallback_archive {
            Some(archive) => archive,
            None => {
                let opened = ZipArchive::new(Cursor::new(mapped_bytes)).map_err(|err| {
                    OnyxError::OperationFailed {
                        message: format!("Invalid or corrupt ZIP archive: {err}"),
                    }
                })?;
                fallback_archive.insert(opened)
            }
        };
        return extract_single_zip_task(
            archive,
            task,
            op_id,
            total_items,
            declared_total_bytes,
            limits,
            bytes_extracted,
            completed_items,
            abort,
            stream_buf,
            progress,
            cancel,
        );
    };

    let write_path = task_write_path(task, op_id)?;
    let extract_res = (|| -> OnyxResult<()> {
        match task.compression {
            CompressionMethod::Stored => {
                let written_len = raw.len() as u64;
                let total_now =
                    bytes_extracted.fetch_add(written_len, Ordering::Relaxed) + written_len;
                if total_now > limits.max_total_uncompressed_bytes {
                    return Err(OnyxError::OperationFailed {
                        message: format!(
                            "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                            limits.max_total_uncompressed_bytes
                        ),
                    });
                }
                check_entry_compression_ratio(
                    &task.raw_name,
                    written_len,
                    task.compressed_size,
                    limits,
                )?;
                let mut crc = Crc::new();
                crc.update(raw);
                if crc.sum() != task.crc32 {
                    return Err(OnyxError::OperationFailed {
                        message: format!("CRC32 mismatch extracting '{}'", task.raw_name),
                    });
                }
                let mut out_file = File::create(&write_path)?;
                if !raw.is_empty() {
                    out_file.write_all(raw)?;
                }
                Ok(())
            }
            CompressionMethod::Deflated if task.uncompressed_size <= ARCHIVE_CHUNK_BYTES as u64 => {
                decompressor.reset(false);
                out_buf.clear();
                let needed = task.uncompressed_size as usize;
                if out_buf.capacity() < needed {
                    out_buf.reserve(needed - out_buf.capacity());
                }
                match decompressor.decompress_vec(raw, out_buf, FlushDecompress::Finish) {
                    Ok(Status::StreamEnd) => {
                        let written_len = out_buf.len() as u64;
                        let total_now =
                            bytes_extracted.fetch_add(written_len, Ordering::Relaxed) + written_len;
                        if total_now > limits.max_total_uncompressed_bytes {
                            return Err(OnyxError::OperationFailed {
                                message: format!(
                                    "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                                    limits.max_total_uncompressed_bytes
                                ),
                            });
                        }
                        check_entry_compression_ratio(
                            &task.raw_name,
                            written_len,
                            task.compressed_size,
                            limits,
                        )?;
                        let mut crc = Crc::new();
                        crc.update(out_buf);
                        if crc.sum() != task.crc32 {
                            return Err(OnyxError::OperationFailed {
                                message: format!("CRC32 mismatch extracting '{}'", task.raw_name),
                            });
                        }
                        let mut out_file = File::create(&write_path)?;
                        if !out_buf.is_empty() {
                            out_file.write_all(out_buf)?;
                        }
                        Ok(())
                    }
                    Ok(Status::Ok | Status::BufError) => stream_deflate_slice_to_file(
                        raw,
                        &write_path,
                        task,
                        limits,
                        bytes_extracted,
                        abort,
                        stream_buf,
                        cancel,
                    ),
                    Err(err) => Err(OnyxError::OperationFailed {
                        message: format!(
                            "Failed reading compressed data for '{}': {err}",
                            task.raw_name
                        ),
                    }),
                }
            }
            CompressionMethod::Deflated => stream_deflate_slice_to_file(
                raw,
                &write_path,
                task,
                limits,
                bytes_extracted,
                abort,
                stream_buf,
                cancel,
            ),
            _ => unreachable!("filtered by raw_slice match"),
        }
    })();

    if let Err(err) = extract_res {
        let _ = fs::remove_file(&write_path);
        return Err(err);
    }

    if task.existed_before {
        replace_file_atomically(&write_path, &task.target_path)?;
    }

    emit_zip_task_progress(
        task,
        op_id,
        total_items,
        declared_total_bytes,
        bytes_extracted,
        completed_items,
        progress,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_single_zip_task<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    task: &ZipExtractTask,
    op_id: u64,
    total_items: usize,
    declared_total_bytes: u64,
    limits: ArchiveLimits,
    bytes_extracted: &AtomicU64,
    completed_items: &AtomicUsize,
    abort: &AtomicBool,
    buf: &mut [u8],
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
        return Err(OnyxError::Cancelled);
    }

    let write_path = task_write_path(task, op_id)?;

    let extract_res = (|| -> OnyxResult<()> {
        let mut entry = archive
            .by_index(task.idx)
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("Failed to open archive entry '{}': {err}", task.raw_name),
            })?;

        let mut out_file = File::create(&write_path)?;
        let mut entry_bytes_written = 0u64;

        loop {
            if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
                return Err(OnyxError::Cancelled);
            }

            let n = entry.read(buf).map_err(|err| OnyxError::OperationFailed {
                message: format!(
                    "Failed reading compressed data for '{}': {err}",
                    task.raw_name
                ),
            })?;
            if n == 0 {
                break;
            }

            entry_bytes_written = entry_bytes_written.saturating_add(n as u64);
            let total_now = bytes_extracted.fetch_add(n as u64, Ordering::Relaxed) + (n as u64);

            // Runtime streaming guards against spoofed ZIP headers / zip bombs
            if total_now > limits.max_total_uncompressed_bytes {
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                        limits.max_total_uncompressed_bytes
                    ),
                });
            }
            check_entry_compression_ratio(
                &task.raw_name,
                entry_bytes_written,
                task.compressed_size,
                limits,
            )?;

            out_file.write_all(&buf[..n])?;
        }

        out_file.flush()?;
        Ok(())
    })();

    if let Err(err) = extract_res {
        let _ = fs::remove_file(&write_path);
        return Err(err);
    }

    if task.existed_before {
        replace_file_atomically(&write_path, &task.target_path)?;
    }

    emit_zip_task_progress(
        task,
        op_id,
        total_items,
        declared_total_bytes,
        bytes_extracted,
        completed_items,
        progress,
    );

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_zip_archive_blocking(
    op_id: u64,
    file: File,
    archive_path: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    let mapped = onyx_windows::MappedReadOnlyFile::open(archive_path).ok();
    enum ZipSource<'a> {
        Mapped(ZipArchive<Cursor<&'a [u8]>>),
        File(ZipArchive<File>),
    }

    let mut source = if let Some(ref mapped_file) = mapped {
        drop(file);
        let archive = ZipArchive::new(Cursor::new(mapped_file.as_bytes())).map_err(|err| {
            OnyxError::OperationFailed {
                message: format!(
                    "Invalid or corrupt ZIP archive '{}': {err}",
                    archive_path.display()
                ),
            }
        })?;
        ZipSource::Mapped(archive)
    } else {
        ZipSource::File(open_zip_from_file(file, archive_path)?)
    };

    fs::create_dir_all(dest_dir)?;
    let canon_dest_dir = fs::canonicalize(dest_dir)?;

    let (total_items, declared_total_bytes, validated_entries) = match &mut source {
        ZipSource::Mapped(archive) => preflight_zip_entries(archive, limits, filter, cancel)?,
        ZipSource::File(archive) => preflight_zip_entries(archive, limits, filter, cancel)?,
    };

    let mut report = OperationReport::default();
    let mut recorded_succeeded = HashSet::<PathBuf>::new();
    let mut checked_file_parents = HashSet::<String>::new();
    let mut existing_names_by_parent = HashMap::<String, Option<HashSet<String>>>::new();
    let mut planned_targets = HashSet::<String>::new();
    let mut overwritten_disk_keys = HashSet::<String>::new();
    let mut all_targets_unique = true;
    let mut file_tasks = Vec::with_capacity(validated_entries.len());
    let completed_items = AtomicUsize::new(0);
    let bytes_extracted = AtomicU64::new(0);

    // Plan phase: prepare directories and resolve conflicts up front so file extraction can fan out.
    for entry in validated_entries {
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::ExtractArchive,
                    current_item: entry.raw_name,
                    completed_items: completed_items.load(Ordering::Relaxed),
                    total_items,
                    bytes_copied: 0,
                    total_bytes: declared_total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }

        if entry.is_dir {
            ensure_safe_parent_chain(dest_dir, &entry.effective_rel)?;
            let prev_len = report.succeeded.len();
            extract_directory_entry(
                dest_dir,
                &entry.raw_name,
                &entry.effective_rel,
                policy,
                &mut report,
                &mut recorded_succeeded,
            )?;
            for created_dir in &report.succeeded[prev_len..] {
                existing_names_by_parent
                    .entry(normalize_zip_target_key(created_dir))
                    .or_insert_with(|| Some(HashSet::new()));
            }
            completed_items.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let parent_key = entry
            .effective_rel
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let parent_abs = if parent_key.as_os_str().is_empty() {
            dest_dir.to_path_buf()
        } else {
            dest_dir.join(&parent_key)
        };
        let parent_abs_key = normalize_zip_target_key(&parent_abs);
        if !checked_file_parents.contains(&parent_abs_key) {
            ensure_safe_parent_chain(dest_dir, &entry.effective_rel)?;
            if !parent_key.as_os_str().is_empty() {
                let prev_len = report.succeeded.len();
                create_missing_dirs_under(
                    dest_dir,
                    &parent_key,
                    &mut report.succeeded,
                    &mut recorded_succeeded,
                )?;
                for created_dir in &report.succeeded[prev_len..] {
                    existing_names_by_parent
                        .entry(normalize_zip_target_key(created_dir))
                        .or_insert_with(|| Some(HashSet::new()));
                }
            }
            checked_file_parents.insert(parent_abs_key.clone());
        }

        let desired_target = dest_dir.join(&entry.effective_rel);
        let desired_key = normalize_zip_target_key(&desired_target);
        let planned_conflict = planned_targets.contains(&desired_key);

        let (target_path, target_existed) = if planned_conflict {
            match policy {
                ConflictPolicy::Skip => {
                    report.skipped.push(desired_target);
                    completed_items.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                ConflictPolicy::Cancel => {
                    send_progress(
                        progress,
                        OperationProgress {
                            op_id,
                            kind: OperationKind::ExtractArchive,
                            current_item: entry.raw_name,
                            completed_items: completed_items.load(Ordering::Relaxed),
                            total_items,
                            bytes_copied: 0,
                            total_bytes: declared_total_bytes,
                            finished: true,
                            cancelled: true,
                            error: None,
                        },
                    );
                    return Err(OnyxError::Cancelled);
                }
                ConflictPolicy::Fail => {
                    return Err(OnyxError::AlreadyExists {
                        path: desired_target,
                    });
                }
                ConflictPolicy::Overwrite => (desired_target, false),
                ConflictPolicy::AutoRename => {
                    let renamed =
                        generate_unique_zip_auto_rename_path(&desired_target, &planned_targets)?;
                    if !is_same_or_descendant(&canon_dest_dir, &renamed)
                        || is_same_normalized_path(&canon_dest_dir, &renamed)
                    {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Target path '{}' escaped destination directory '{}'",
                                renamed.display(),
                                dest_dir.display()
                            ),
                        });
                    }
                    (renamed, false)
                }
            }
        } else {
            let file_key = entry
                .effective_rel
                .file_name()
                .map(normalize_zip_name_key)
                .unwrap_or_default();
            let dir_names = existing_names_by_parent
                .entry(parent_abs_key.clone())
                .or_insert_with(|| {
                    fs::read_dir(&parent_abs).ok().map(|entries| {
                        entries
                            .flatten()
                            .map(|e| normalize_zip_name_key(&e.file_name()))
                            .collect()
                    })
                });
            let needs_conflict_check = match dir_names {
                Some(names) => names.contains(&file_key),
                None => true,
            };

            if needs_conflict_check {
                let Some((resolved_path, existed_on_disk)) = resolve_file_target_path_with_status(
                    dest_dir,
                    &canon_dest_dir,
                    &entry.raw_name,
                    &entry.effective_rel,
                    policy,
                    &mut report,
                )?
                else {
                    completed_items.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let resolved_key = normalize_zip_target_key(&resolved_path);
                if policy == ConflictPolicy::AutoRename && planned_targets.contains(&resolved_key) {
                    let unique =
                        generate_unique_zip_auto_rename_path(&desired_target, &planned_targets)?;
                    if !is_same_or_descendant(&canon_dest_dir, &unique)
                        || is_same_normalized_path(&canon_dest_dir, &unique)
                    {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Target path '{}' escaped destination directory '{}'",
                                unique.display(),
                                dest_dir.display()
                            ),
                        });
                    }
                    (unique, false)
                } else {
                    (resolved_path, existed_on_disk)
                }
            } else {
                (desired_target, false)
            }
        };

        if let Some(target_file_name) = target_path.file_name() {
            let name_key = normalize_zip_name_key(target_file_name);
            let target_parent_key = target_path
                .parent()
                .map(normalize_zip_target_key)
                .unwrap_or_else(|| parent_abs_key.clone());
            if let Some(Some(names)) = existing_names_by_parent.get_mut(&target_parent_key) {
                names.insert(name_key);
            }
        }

        let target_key = normalize_zip_target_key(&target_path);
        if target_existed {
            overwritten_disk_keys.insert(target_key.clone());
        }
        let target_is_duplicate = !planned_targets.insert(target_key);
        if target_is_duplicate {
            all_targets_unique = false;
        }
        let existed_before = target_is_duplicate || target_existed;
        file_tasks.push(ZipExtractTask {
            idx: entry.idx,
            raw_name: entry.raw_name,
            target_path,
            compressed_size: entry.compressed_size,
            uncompressed_size: entry.uncompressed_size,
            data_start: entry.data_start,
            compression: entry.compression,
            crc32: entry.crc32,
            encrypted: entry.encrypted,
            existed_before,
            existed_on_disk: target_existed,
        });
    }

    let workers = onyx_windows::recommended_small_file_workers(archive_path, dest_dir)
        .min(file_tasks.len().max(1));
    let abort = AtomicBool::new(false);

    if let Some(ref mapped_file) = mapped {
        drop(source);
        let mapped_bytes = mapped_file.as_bytes();
        if file_tasks.len() >= 32 && workers > 1 && all_targets_unique {
            const CHUNK: usize = 16;
            let next_idx = AtomicUsize::new(0);
            let first_error: Mutex<Option<OnyxError>> = Mutex::new(None);
            let task_ref = &file_tasks;

            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        let mut decompressor = Decompress::new(false);
                        let mut out_buf = Vec::<u8>::with_capacity(ARCHIVE_CHUNK_BYTES);
                        let mut stream_buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
                        let mut fallback_archive: Option<ZipArchive<Cursor<&[u8]>>> = None;
                        loop {
                            if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
                                break;
                            }
                            let start = next_idx.fetch_add(CHUNK, Ordering::Relaxed);
                            if start >= task_ref.len() {
                                break;
                            }
                            let end = (start + CHUNK).min(task_ref.len());
                            for task in &task_ref[start..end] {
                                if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
                                    break;
                                }
                                if let Err(err) = extract_mapped_zip_task(
                                    mapped_bytes,
                                    &mut fallback_archive,
                                    task,
                                    op_id,
                                    total_items,
                                    declared_total_bytes,
                                    limits,
                                    &bytes_extracted,
                                    &completed_items,
                                    &abort,
                                    &mut decompressor,
                                    &mut out_buf,
                                    &mut stream_buf,
                                    progress,
                                    cancel,
                                ) {
                                    abort.store(true, Ordering::Relaxed);
                                    let mut guard = first_error
                                        .lock()
                                        .unwrap_or_else(|poison| poison.into_inner());
                                    if guard.is_none() {
                                        *guard = Some(err);
                                    }
                                    return;
                                }
                            }
                        }
                    });
                }
            });

            if let Some(err) = first_error
                .into_inner()
                .unwrap_or_else(|poison| poison.into_inner())
            {
                if matches!(err, OnyxError::Cancelled) {
                    send_progress(
                        progress,
                        OperationProgress {
                            op_id,
                            kind: OperationKind::ExtractArchive,
                            current_item: String::new(),
                            completed_items: completed_items.load(Ordering::Relaxed),
                            total_items,
                            bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                            total_bytes: declared_total_bytes,
                            finished: true,
                            cancelled: true,
                            error: None,
                        },
                    );
                }
                return Err(err);
            }
            if cancel.is_cancelled() {
                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::ExtractArchive,
                        current_item: String::new(),
                        completed_items: completed_items.load(Ordering::Relaxed),
                        total_items,
                        bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                        total_bytes: declared_total_bytes,
                        finished: true,
                        cancelled: true,
                        error: None,
                    },
                );
                return Err(OnyxError::Cancelled);
            }
        } else {
            let mut decompressor = Decompress::new(false);
            let mut out_buf = Vec::<u8>::with_capacity(ARCHIVE_CHUNK_BYTES);
            let mut stream_buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
            let mut fallback_archive: Option<ZipArchive<Cursor<&[u8]>>> = None;
            for task in &file_tasks {
                if let Err(err) = extract_mapped_zip_task(
                    mapped_bytes,
                    &mut fallback_archive,
                    task,
                    op_id,
                    total_items,
                    declared_total_bytes,
                    limits,
                    &bytes_extracted,
                    &completed_items,
                    &abort,
                    &mut decompressor,
                    &mut out_buf,
                    &mut stream_buf,
                    progress,
                    cancel,
                ) {
                    if matches!(err, OnyxError::Cancelled) {
                        send_progress(
                            progress,
                            OperationProgress {
                                op_id,
                                kind: OperationKind::ExtractArchive,
                                current_item: task.raw_name.clone(),
                                completed_items: completed_items.load(Ordering::Relaxed),
                                total_items,
                                bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                                total_bytes: declared_total_bytes,
                                finished: true,
                                cancelled: true,
                                error: None,
                            },
                        );
                    }
                    return Err(err);
                }
            }
        }
    } else if file_tasks.len() >= 32 && workers > 1 && all_targets_unique {
        drop(source);
        const CHUNK: usize = 16;
        let next_idx = AtomicUsize::new(0);
        let first_error: Mutex<Option<OnyxError>> = Mutex::new(None);
        let task_ref = &file_tasks;

        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut worker_archive = match File::open(archive_path)
                        .map_err(OnyxError::from)
                        .and_then(|f| open_zip_from_file(f, archive_path))
                    {
                        Ok(zip) => zip,
                        Err(err) => {
                            abort.store(true, Ordering::Relaxed);
                            let mut guard = first_error
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner());
                            if guard.is_none() {
                                *guard = Some(err);
                            }
                            return;
                        }
                    };
                    let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
                    loop {
                        if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
                            break;
                        }
                        let start = next_idx.fetch_add(CHUNK, Ordering::Relaxed);
                        if start >= task_ref.len() {
                            break;
                        }
                        let end = (start + CHUNK).min(task_ref.len());
                        for task in &task_ref[start..end] {
                            if cancel.is_cancelled() || abort.load(Ordering::Relaxed) {
                                break;
                            }
                            if let Err(err) = extract_single_zip_task(
                                &mut worker_archive,
                                task,
                                op_id,
                                total_items,
                                declared_total_bytes,
                                limits,
                                &bytes_extracted,
                                &completed_items,
                                &abort,
                                &mut buf,
                                progress,
                                cancel,
                            ) {
                                abort.store(true, Ordering::Relaxed);
                                let mut guard = first_error
                                    .lock()
                                    .unwrap_or_else(|poison| poison.into_inner());
                                if guard.is_none() {
                                    *guard = Some(err);
                                }
                                return;
                            }
                        }
                    }
                });
            }
        });

        if let Some(err) = first_error
            .into_inner()
            .unwrap_or_else(|poison| poison.into_inner())
        {
            if matches!(err, OnyxError::Cancelled) {
                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::ExtractArchive,
                        current_item: String::new(),
                        completed_items: completed_items.load(Ordering::Relaxed),
                        total_items,
                        bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                        total_bytes: declared_total_bytes,
                        finished: true,
                        cancelled: true,
                        error: None,
                    },
                );
            }
            return Err(err);
        }
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::ExtractArchive,
                    current_item: String::new(),
                    completed_items: completed_items.load(Ordering::Relaxed),
                    total_items,
                    bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                    total_bytes: declared_total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }
    } else {
        let ZipSource::File(mut archive) = source else {
            unreachable!("mapped path handled above");
        };
        let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
        for task in &file_tasks {
            if let Err(err) = extract_single_zip_task(
                &mut archive,
                task,
                op_id,
                total_items,
                declared_total_bytes,
                limits,
                &bytes_extracted,
                &completed_items,
                &abort,
                &mut buf,
                progress,
                cancel,
            ) {
                if matches!(err, OnyxError::Cancelled) {
                    send_progress(
                        progress,
                        OperationProgress {
                            op_id,
                            kind: OperationKind::ExtractArchive,
                            current_item: task.raw_name.clone(),
                            completed_items: completed_items.load(Ordering::Relaxed),
                            total_items,
                            bytes_copied: bytes_extracted.load(Ordering::Relaxed),
                            total_bytes: declared_total_bytes,
                            finished: true,
                            cancelled: true,
                            error: None,
                        },
                    );
                }
                return Err(err);
            }
        }
    }

    let mut undo_paths = Vec::new();
    let mut undo_seen = HashSet::new();
    for created_dir in &report.succeeded {
        let key = normalize_zip_target_key(created_dir);
        if !overwritten_disk_keys.contains(&key) && undo_seen.insert(key) {
            undo_paths.push(created_dir.clone());
        }
    }
    for task in file_tasks {
        let key = normalize_zip_target_key(&task.target_path);
        if recorded_succeeded.insert(task.target_path.clone()) {
            report.succeeded.push(task.target_path.clone());
        }
        if !task.existed_on_disk && !overwritten_disk_keys.contains(&key) && undo_seen.insert(key) {
            undo_paths.push(task.target_path);
        }
    }

    let final_completed = completed_items.load(Ordering::Relaxed);
    let final_bytes = bytes_extracted.load(Ordering::Relaxed);

    if !undo_paths.is_empty() {
        report.undo_action = Some(UndoAction::RecycleCreatedCopies(undo_paths));
    }

    send_progress(
        progress,
        OperationProgress {
            op_id,
            kind: OperationKind::ExtractArchive,
            current_item: String::new(),
            completed_items: final_completed,
            total_items,
            bytes_copied: final_bytes,
            total_bytes: declared_total_bytes,
            finished: true,
            cancelled: false,
            error: None,
        },
    );

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn extract_tar_gz_archive_blocking(
    op_id: u64,
    archive_path: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    fs::create_dir_all(dest_dir)?;
    let canon_dest_dir = fs::canonicalize(dest_dir)?;

    let stream_limits = if filter.is_some() {
        ArchiveLimits {
            max_total_uncompressed_bytes: limits
                .max_total_uncompressed_bytes
                .max(DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES),
            ..limits
        }
    } else {
        limits
    };

    // Pass 1 (Pre-flight): validate every entry's type, path containment, entry count,
    // declared total uncompressed size, and gzip stream limits BEFORE writing any files to disk.
    let (total_items, declared_total_bytes) = {
        let (preflight_file, _) = open_archive_file(archive_path)?;
        let (reader, abort_error) =
            GuardedGzipReader::new(preflight_file, archive_path, stream_limits, cancel)?;
        let mut archive = tar::Archive::new(reader);
        let tar_entries = archive
            .entries()
            .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;

        let mut count = 0usize;
        let mut selected_count = 0usize;
        let mut total_bytes = 0u64;

        for entry_res in tar_entries {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }

            let entry = entry_res
                .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;
            let entry_type = entry.header().entry_type();
            let raw_bytes = entry.path_bytes();
            let raw_preview = String::from_utf8_lossy(&raw_bytes);

            let is_dir = match classify_tar_entry_type(&raw_preview, entry_type)? {
                TarEntryKind::File => false,
                TarEntryKind::Dir => true,
                TarEntryKind::SkipMetadata => continue,
            };

            let Some((raw_name, rel_path)) = validate_tar_entry_path(&raw_bytes, is_dir)? else {
                continue;
            };

            count += 1;
            if count > limits.max_entries {
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Archive contains more than {} entries, exceeding limit",
                        limits.max_entries
                    ),
                });
            }

            let candidate_target = canon_dest_dir.join(&rel_path);
            if !is_same_or_descendant(&canon_dest_dir, &candidate_target)
                || is_same_normalized_path(&canon_dest_dir, &candidate_target)
            {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Path-traversal guard blocked extraction outside destination directory: '{raw_name}'"
                    ),
                });
            }

            let is_selected = filter.is_none_or(|sel| sel.match_and_rebase(&rel_path).is_some());
            if is_selected {
                selected_count += 1;
                if !is_dir {
                    let size = entry
                        .header()
                        .size()
                        .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;
                    total_bytes = total_bytes.saturating_add(size);
                    if total_bytes > limits.max_total_uncompressed_bytes {
                        return Err(OnyxError::OperationFailed {
                            message: format!(
                                "Archive uncompressed total ({total_bytes} bytes) exceeds limit of {} bytes",
                                limits.max_total_uncompressed_bytes
                            ),
                        });
                    }
                }
            }
        }

        let effective_items = if filter.is_some() {
            selected_count
        } else {
            count
        };
        (effective_items, total_bytes)
    };

    // Pass 2 (Extraction): stream entries safely into `dest_dir` with atomic temp-file writes,
    // runtime byte/ratio/cancellation guards, conflict resolution, and progress reporting.
    let (extract_file, _) = open_archive_file(archive_path)?;
    let (reader, abort_error) =
        GuardedGzipReader::new(extract_file, archive_path, stream_limits, cancel)?;
    let mut archive = tar::Archive::new(reader);
    let tar_entries = archive
        .entries()
        .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;

    let mut report = OperationReport::default();
    let mut recorded_succeeded = HashSet::<PathBuf>::new();
    let mut created_keys = HashSet::<String>::new();
    let mut overwritten_disk_keys = HashSet::<String>::new();
    let mut bytes_extracted = 0u64;
    let mut completed_items = 0usize;
    let mut entry_idx = 0usize;
    let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];

    for entry_res in tar_entries {
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::ExtractArchive,
                    current_item: String::new(),
                    completed_items,
                    total_items,
                    bytes_copied: bytes_extracted,
                    total_bytes: declared_total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }

        let mut entry =
            entry_res.map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;
        let entry_type = entry.header().entry_type();
        let raw_bytes = entry.path_bytes();
        let raw_preview = String::from_utf8_lossy(&raw_bytes);

        let is_dir = match classify_tar_entry_type(&raw_preview, entry_type)? {
            TarEntryKind::File => false,
            TarEntryKind::Dir => true,
            TarEntryKind::SkipMetadata => continue,
        };

        let Some((raw_name, rel_path)) = validate_tar_entry_path(&raw_bytes, is_dir)? else {
            continue;
        };

        entry_idx += 1;
        if entry_idx > limits.max_entries {
            return Err(OnyxError::OperationFailed {
                message: format!(
                    "Archive contains more than {} entries, exceeding limit",
                    limits.max_entries
                ),
            });
        }

        let rel_path = if let Some(sel) = filter {
            let Some(rebased) = sel.match_and_rebase(&rel_path) else {
                continue;
            };
            rebased
        } else {
            rel_path
        };

        // Ensure no ancestor directory between `dest_dir` and target is a symlink/junction.
        ensure_safe_parent_chain(dest_dir, &rel_path)?;

        if is_dir {
            extract_directory_entry(
                dest_dir,
                &raw_name,
                &rel_path,
                policy,
                &mut report,
                &mut recorded_succeeded,
            )?;
            completed_items += 1;
            continue;
        }

        let Some((target_path, existed_on_disk)) = resolve_file_target_path_with_status(
            dest_dir,
            &canon_dest_dir,
            &raw_name,
            &rel_path,
            policy,
            &mut report,
        )?
        else {
            completed_items += 1;
            continue;
        };

        let target_key = normalize_zip_target_key(&target_path);
        if existed_on_disk {
            if !created_keys.contains(&target_key) {
                overwritten_disk_keys.insert(target_key);
            }
        } else {
            created_keys.insert(target_key);
        }

        if let Some(parent_rel) = rel_path.parent()
            && !parent_rel.as_os_str().is_empty()
        {
            create_missing_dirs_under(
                dest_dir,
                parent_rel,
                &mut report.succeeded,
                &mut recorded_succeeded,
            )?;
        }

        let target_parent = target_path.parent().ok_or_else(|| OnyxError::InvalidPath {
            message: format!(
                "Target file path '{}' has no parent directory",
                target_path.display()
            ),
        })?;
        let temp_extract_path = target_parent.join(format!(
            ".onyx_extract_tmp_{}_{}_{}",
            std::process::id(),
            op_id,
            entry_idx
        ));

        let extract_res = (|| -> OnyxResult<()> {
            let mut out_file = File::create(&temp_extract_path)?;

            loop {
                if cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }

                let n = entry
                    .read(&mut buf)
                    .map_err(|err| take_abort_or_tar_error(&abort_error, archive_path, err))?;
                if n == 0 {
                    break;
                }

                bytes_extracted = bytes_extracted.saturating_add(n as u64);
                if bytes_extracted > limits.max_total_uncompressed_bytes {
                    return Err(OnyxError::OperationFailed {
                        message: format!(
                            "Archive extraction exceeded maximum uncompressed limit of {} bytes",
                            limits.max_total_uncompressed_bytes
                        ),
                    });
                }

                out_file.write_all(&buf[..n])?;

                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::ExtractArchive,
                        current_item: raw_name.clone(),
                        completed_items,
                        total_items,
                        bytes_copied: bytes_extracted,
                        total_bytes: declared_total_bytes,
                        finished: false,
                        cancelled: false,
                        error: None,
                    },
                );
            }

            out_file.flush()?;
            Ok(())
        })();

        if let Err(err) = extract_res {
            let _ = fs::remove_file(&temp_extract_path);
            if matches!(err, OnyxError::Cancelled) {
                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::ExtractArchive,
                        current_item: raw_name,
                        completed_items,
                        total_items,
                        bytes_copied: bytes_extracted,
                        total_bytes: declared_total_bytes,
                        finished: true,
                        cancelled: true,
                        error: None,
                    },
                );
            }
            return Err(err);
        }

        replace_file_atomically(&temp_extract_path, &target_path)?;

        if recorded_succeeded.insert(target_path.clone()) {
            report.succeeded.push(target_path);
        }
        completed_items += 1;

        send_progress(
            progress,
            OperationProgress {
                op_id,
                kind: OperationKind::ExtractArchive,
                current_item: raw_name,
                completed_items,
                total_items,
                bytes_copied: bytes_extracted,
                total_bytes: declared_total_bytes,
                finished: false,
                cancelled: false,
                error: None,
            },
        );
    }

    let undo_paths: Vec<PathBuf> = report
        .succeeded
        .iter()
        .filter(|p| !overwritten_disk_keys.contains(&normalize_zip_target_key(p)))
        .cloned()
        .collect();
    if !undo_paths.is_empty() {
        report.undo_action = Some(UndoAction::RecycleCreatedCopies(undo_paths));
    }

    send_progress(
        progress,
        OperationProgress {
            op_id,
            kind: OperationKind::ExtractArchive,
            current_item: String::new(),
            completed_items,
            total_items,
            bytes_copied: bytes_extracted,
            total_bytes: declared_total_bytes,
            finished: true,
            cancelled: false,
            error: None,
        },
    );

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn extract_7z_archive_blocking(
    op_id: u64,
    file: File,
    archive_path: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    limits: ArchiveLimits,
    filter: Option<&MemberSelection>,
    password: Option<&str>,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    let archive_file_len = file.metadata()?.len();
    let has_password = password.is_some_and(|pw| !pw.is_empty());
    let sevenz_pw = match password {
        Some(pw) if !pw.is_empty() => Password::new(pw),
        _ => Password::empty(),
    };
    let mut reader = ArchiveReader::new(file, sevenz_pw)
        .map_err(|err| map_7z_error_with_password(archive_path, err, has_password))?;

    let total_items = reader.archive().files.len();
    if total_items > limits.max_entries {
        return Err(OnyxError::OperationFailed {
            message: format!(
                "Archive contains {total_items} entries, exceeding limit of {}",
                limits.max_entries
            ),
        });
    }

    fs::create_dir_all(dest_dir)?;
    let canon_dest_dir = fs::canonicalize(dest_dir)?;

    let stream_limits = if filter.is_some() {
        ArchiveLimits {
            max_total_uncompressed_bytes: limits
                .max_total_uncompressed_bytes
                .max(DEFAULT_MAX_ARCHIVE_UNCOMPRESSED_BYTES),
            ..limits
        }
    } else {
        limits
    };

    // Pass 1 (Pre-flight): verify every entry's encryption status, symlink/reparse attributes,
    // path containment, entry count, declared uncompressed total, and archive-level ratio guard
    // BEFORE creating any entry directories or files inside `dest_dir`.
    let mut declared_total_bytes = 0u64;
    let mut full_declared_total = 0u64;
    let mut selected_count = 0usize;
    let mut has_encrypted_entry = false;
    for (idx, entry) in reader.archive().files.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        if reader.archive().is_file_encrypted(idx) {
            has_encrypted_entry = true;
            if !has_password {
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Password-protected .7z archives are not supported: '{}'",
                        archive_path.display()
                    ),
                });
            }
        }

        check_7z_entry_not_symlink(entry)?;
        let raw_name = entry.name.as_str();
        let rel_path = validate_safe_relative_path(raw_name, Some(PathBuf::from(raw_name)))?;
        let candidate_target = canon_dest_dir.join(&rel_path);

        if !is_same_or_descendant(&canon_dest_dir, &candidate_target)
            || is_same_normalized_path(&canon_dest_dir, &candidate_target)
        {
            return Err(OnyxError::InvalidPath {
                message: format!(
                    "Zip-Slip guard blocked extraction outside destination directory: '{raw_name}'"
                ),
            });
        }

        let is_dir = entry.is_directory || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let size = if is_dir { 0 } else { entry.size };
        full_declared_total = full_declared_total.saturating_add(size);
        check_7z_stream_limits(
            raw_name,
            full_declared_total,
            archive_file_len,
            stream_limits,
        )?;

        if filter.is_none_or(|sel| sel.match_and_rebase(&rel_path).is_some()) {
            selected_count += 1;
            declared_total_bytes = declared_total_bytes.saturating_add(size);
            check_7z_stream_limits(raw_name, declared_total_bytes, archive_file_len, limits)?;
        }
    }
    let total_items = if filter.is_some() {
        selected_count
    } else {
        total_items
    };

    // Pass 2 (Streaming extraction): stream entries via `for_each_entries`, preserving the first
    // `OnyxError` in `abort_error` so cancellation, traversal, and bomb rejections are never lost.
    let mut report = OperationReport::default();
    let mut recorded_succeeded = HashSet::<PathBuf>::new();
    let mut created_keys = HashSet::<String>::new();
    let mut overwritten_disk_keys = HashSet::<String>::new();
    let mut total_stream_bytes_drained = 0u64;
    let mut bytes_extracted = 0u64;
    let mut completed_items = 0usize;
    let mut entry_idx = 0usize;
    let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
    let mut abort_error: Option<OnyxError> = None;

    let emit_cancelled = |current_item: String, completed: usize, copied: u64| {
        send_progress(
            progress,
            OperationProgress {
                op_id,
                kind: OperationKind::ExtractArchive,
                current_item,
                completed_items: completed,
                total_items,
                bytes_copied: copied,
                total_bytes: declared_total_bytes,
                finished: true,
                cancelled: true,
                error: None,
            },
        );
    };

    let iter_res = reader.for_each_entries(|entry, data_reader| {
        if abort_error.is_some() {
            return Ok(false);
        }

        let raw_name = entry.name.clone();
        if cancel.is_cancelled() {
            emit_cancelled(raw_name, completed_items, bytes_extracted);
            abort_error = Some(OnyxError::Cancelled);
            return Ok(false);
        }

        entry_idx += 1;
        let parsed_rel =
            match validate_safe_relative_path(&raw_name, Some(PathBuf::from(&raw_name))) {
                Ok(p) => p,
                Err(err) => {
                    abort_error = Some(err);
                    return Ok(false);
                }
            };

        let is_dir = entry.is_directory || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let rel_path = if let Some(sel) = filter {
            if let Some(rebased) = sel.match_and_rebase(&parsed_rel) {
                rebased
            } else {
                if !is_dir {
                    let drain_res = (|| -> OnyxResult<()> {
                        loop {
                            if cancel.is_cancelled() {
                                return Err(OnyxError::Cancelled);
                            }
                            let n = data_reader.read(&mut buf).map_err(|err| {
                                map_7z_data_read_error(
                                    archive_path,
                                    "Failed draining unselected .7z entry",
                                    &raw_name,
                                    has_password,
                                    has_encrypted_entry,
                                    err,
                                )
                            })?;
                            if n == 0 {
                                break;
                            }
                            total_stream_bytes_drained =
                                total_stream_bytes_drained.saturating_add(n as u64);
                            check_7z_stream_limits(
                                &raw_name,
                                total_stream_bytes_drained,
                                archive_file_len,
                                stream_limits,
                            )?;
                        }
                        Ok(())
                    })();
                    if let Err(err) = drain_res {
                        abort_error = Some(err);
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
        } else {
            parsed_rel
        };

        if let Err(err) = ensure_safe_parent_chain(dest_dir, &rel_path) {
            abort_error = Some(err);
            return Ok(false);
        }

        if is_dir {
            if let Err(err) = extract_directory_entry(
                dest_dir,
                &raw_name,
                &rel_path,
                policy,
                &mut report,
                &mut recorded_succeeded,
            ) {
                if matches!(err, OnyxError::Cancelled) {
                    emit_cancelled(raw_name, completed_items, bytes_extracted);
                }
                abort_error = Some(err);
                return Ok(false);
            }
            completed_items += 1;
            return Ok(true);
        }

        let target_path = match resolve_file_target_path_with_status(
            dest_dir,
            &canon_dest_dir,
            &raw_name,
            &rel_path,
            policy,
            &mut report,
        ) {
            Ok(Some((path, existed_on_disk))) => {
                let target_key = normalize_zip_target_key(&path);
                if existed_on_disk {
                    if !created_keys.contains(&target_key) {
                        overwritten_disk_keys.insert(target_key);
                    }
                } else {
                    created_keys.insert(target_key);
                }
                path
            }
            Ok(None) => {
                // ConflictPolicy::Skip: drain the entry stream while still enforcing
                // cancellation and decompression-bomb limits so solid blocks stay aligned.
                let drain_res = (|| -> OnyxResult<()> {
                    loop {
                        if cancel.is_cancelled() {
                            return Err(OnyxError::Cancelled);
                        }
                        let n = data_reader.read(&mut buf).map_err(|err| {
                            map_7z_data_read_error(
                                archive_path,
                                "Failed draining skipped .7z entry",
                                &raw_name,
                                has_password,
                                has_encrypted_entry,
                                err,
                            )
                        })?;
                        if n == 0 {
                            break;
                        }
                        total_stream_bytes_drained =
                            total_stream_bytes_drained.saturating_add(n as u64);
                        check_7z_stream_limits(
                            &raw_name,
                            total_stream_bytes_drained,
                            archive_file_len,
                            stream_limits,
                        )?;
                    }
                    Ok(())
                })();

                if let Err(err) = drain_res {
                    if matches!(err, OnyxError::Cancelled) {
                        emit_cancelled(raw_name, completed_items, bytes_extracted);
                    }
                    abort_error = Some(err);
                    return Ok(false);
                }
                completed_items += 1;
                return Ok(true);
            }
            Err(err) => {
                if matches!(err, OnyxError::Cancelled) {
                    emit_cancelled(raw_name, completed_items, bytes_extracted);
                }
                abort_error = Some(err);
                return Ok(false);
            }
        };

        if let Some(parent_rel) = rel_path.parent()
            && !parent_rel.as_os_str().is_empty()
            && let Err(err) = create_missing_dirs_under(
                dest_dir,
                parent_rel,
                &mut report.succeeded,
                &mut recorded_succeeded,
            )
        {
            abort_error = Some(err);
            return Ok(false);
        }

        let target_parent = match target_path.parent() {
            Some(p) => p,
            None => {
                abort_error = Some(OnyxError::InvalidPath {
                    message: format!(
                        "Target file path '{}' has no parent directory",
                        target_path.display()
                    ),
                });
                return Ok(false);
            }
        };

        let temp_extract_path = target_parent.join(format!(
            ".onyx_extract_tmp_{}_{}_{}",
            std::process::id(),
            op_id,
            entry_idx
        ));

        let extract_res = (|| -> OnyxResult<()> {
            let mut out_file = File::create(&temp_extract_path)?;
            loop {
                if cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }
                let n = data_reader.read(&mut buf).map_err(|err| {
                    map_7z_data_read_error(
                        archive_path,
                        "Failed reading compressed data for",
                        &raw_name,
                        has_password,
                        has_encrypted_entry,
                        err,
                    )
                })?;
                if n == 0 {
                    break;
                }

                total_stream_bytes_drained = total_stream_bytes_drained.saturating_add(n as u64);
                check_7z_stream_limits(
                    &raw_name,
                    total_stream_bytes_drained,
                    archive_file_len,
                    stream_limits,
                )?;
                bytes_extracted = bytes_extracted.saturating_add(n as u64);
                check_7z_stream_limits(&raw_name, bytes_extracted, archive_file_len, limits)?;

                out_file.write_all(&buf[..n])?;

                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::ExtractArchive,
                        current_item: raw_name.clone(),
                        completed_items,
                        total_items,
                        bytes_copied: bytes_extracted,
                        total_bytes: declared_total_bytes,
                        finished: false,
                        cancelled: false,
                        error: None,
                    },
                );
            }

            out_file.flush()?;
            Ok(())
        })();

        if let Err(err) = extract_res {
            let _ = fs::remove_file(&temp_extract_path);
            if matches!(err, OnyxError::Cancelled) {
                emit_cancelled(raw_name, completed_items, bytes_extracted);
            }
            abort_error = Some(err);
            return Ok(false);
        }

        if let Err(err) = replace_file_atomically(&temp_extract_path, &target_path) {
            abort_error = Some(err);
            return Ok(false);
        }

        if recorded_succeeded.insert(target_path.clone()) {
            report.succeeded.push(target_path);
        }
        completed_items += 1;

        send_progress(
            progress,
            OperationProgress {
                op_id,
                kind: OperationKind::ExtractArchive,
                current_item: raw_name,
                completed_items,
                total_items,
                bytes_copied: bytes_extracted,
                total_bytes: declared_total_bytes,
                finished: false,
                cancelled: false,
                error: None,
            },
        );

        Ok(true)
    });

    if let Some(err) = abort_error {
        return Err(err);
    }
    iter_res.map_err(|err| map_7z_error_with_password(archive_path, err, has_password))?;

    let undo_paths: Vec<PathBuf> = report
        .succeeded
        .iter()
        .filter(|p| !overwritten_disk_keys.contains(&normalize_zip_target_key(p)))
        .cloned()
        .collect();
    if !undo_paths.is_empty() {
        report.undo_action = Some(UndoAction::RecycleCreatedCopies(undo_paths));
    }

    send_progress(
        progress,
        OperationProgress {
            op_id,
            kind: OperationKind::ExtractArchive,
            current_item: String::new(),
            completed_items,
            total_items,
            bytes_copied: bytes_extracted,
            total_bytes: declared_total_bytes,
            finished: true,
            cancelled: false,
            error: None,
        },
    );

    Ok(report)
}

/// Ensures every ancestor component under `dest_dir` for `rel_path` is a real directory
/// and never a symlink or Windows reparse point.
fn ensure_safe_parent_chain(dest_dir: &Path, rel_path: &Path) -> OnyxResult<()> {
    let mut cur = dest_dir.to_path_buf();
    if let Some(parent) = rel_path.parent() {
        for comp in parent.components() {
            if let Component::Normal(part) = comp {
                cur.push(part);
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if is_reparse_or_symlink(&meta) {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Zip-Slip symlink ancestor rejected: '{}'",
                                cur.display()
                            ),
                        });
                    }
                    if !meta.is_dir() {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Cannot extract through non-directory ancestor '{}'",
                                cur.display()
                            ),
                        });
                    }
                }
            }
        }
    }
    Ok(())
}

/// Creates missing directory components under `dest_dir` for `rel_dir` one level at a time,
/// refusing symlinks/reparse points and non-directory files, and recording ONLY newly created
/// directories into `succeeded`.
fn create_missing_dirs_under(
    dest_dir: &Path,
    rel_dir: &Path,
    succeeded: &mut Vec<PathBuf>,
    recorded: &mut HashSet<PathBuf>,
) -> OnyxResult<()> {
    let mut cur = dest_dir.to_path_buf();
    for comp in rel_dir.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Zip-Slip symlink directory rejected: '{}'",
                                cur.display()
                            ),
                        });
                    }
                    if !meta.is_dir() {
                        return Err(OnyxError::InvalidPath {
                            message: format!(
                                "Cannot extract through non-directory path '{}'",
                                cur.display()
                            ),
                        });
                    }
                    // Pre-existing directory: never add to `succeeded`.
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cur)?;
                    if recorded.insert(cur.clone()) {
                        succeeded.push(cur.clone());
                    }
                }
                Err(err) => return Err(OnyxError::Io(err)),
            }
        }
    }
    Ok(())
}

/// Atomically moves a finalized sibling temporary file `temp_path` over `target_path`.
///
/// Never deletes `target_path` beforehand and refuses to overwrite directories or symlinks/reparse points.
fn replace_file_atomically(temp_path: &Path, target_path: &Path) -> OnyxResult<()> {
    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                let _ = fs::remove_file(temp_path);
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Refusing to overwrite symlink or reparse point '{}'",
                        target_path.display()
                    ),
                });
            }
            if meta.is_dir() {
                let _ = fs::remove_file(temp_path);
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Refusing to overwrite existing directory '{}' with a file",
                        target_path.display()
                    ),
                });
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            let _ = fs::remove_file(temp_path);
            return Err(OnyxError::Io(err));
        }
    }

    if let Err(primary_err) = fs::rename(temp_path, target_path) {
        if let Ok(meta) = fs::symlink_metadata(target_path)
            && meta.is_file()
            && !is_reparse_or_symlink(&meta)
            && let Some(parent) = target_path.parent()
        {
            let backup_path = parent.join(format!(
                ".onyx_replace_bak_{}_{}",
                std::process::id(),
                alloc_archive_op_id()
            ));
            let _ = fs::remove_file(&backup_path);
            if fs::rename(target_path, &backup_path).is_ok() {
                match fs::rename(temp_path, target_path) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup_path);
                        return Ok(());
                    }
                    Err(replace_err) => {
                        let _ = fs::rename(&backup_path, target_path);
                        let _ = fs::remove_file(temp_path);
                        return Err(OnyxError::Io(replace_err));
                    }
                }
            }
        }
        let _ = fs::remove_file(temp_path);
        return Err(OnyxError::Io(primary_err));
    }

    Ok(())
}

#[derive(Debug)]
struct PendingArchiveSource {
    disk_path: PathBuf,
    archive_name: String,
    is_dir: bool,
    size: u64,
}

fn create_archive_blocking(
    op_id: u64,
    sources: &[PathBuf],
    dest_zip: &Path,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    if sources.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "Cannot create archive from an empty source list".to_string(),
        });
    }

    let dest_name = dest_zip
        .file_name()
        .ok_or_else(|| OnyxError::InvalidPath {
            message: format!(
                "Destination archive path '{}' has no file name",
                dest_zip.display()
            ),
        })?
        .to_string_lossy();
    validate_item_name(&dest_name)?;

    let parent_dir = dest_zip.parent().ok_or_else(|| OnyxError::InvalidPath {
        message: format!(
            "Destination archive path '{}' has no parent directory",
            dest_zip.display()
        ),
    })?;

    // Validate `dest_zip` BEFORE creating any directories or touching disk:
    // 1. Reject if `dest_zip` is an ancestor of (or identical to) any source path.
    for src in sources {
        if is_same_or_descendant(dest_zip, src) {
            return Err(OnyxError::RecursiveOperation {
                source_path: src.clone(),
                target_path: dest_zip.to_path_buf(),
            });
        }
    }

    // 2. Reject if `dest_zip` already exists as a directory or symlink/reparse point.
    match fs::symlink_metadata(dest_zip) {
        Ok(dest_meta) => {
            if is_reparse_or_symlink(&dest_meta) {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Destination archive path '{}' cannot be a symlink or reparse point",
                        dest_zip.display()
                    ),
                });
            }
            if dest_meta.is_dir() {
                return Err(OnyxError::InvalidPath {
                    message: format!(
                        "Destination archive path '{}' is an existing directory",
                        dest_zip.display()
                    ),
                });
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(OnyxError::PermissionDenied {
                path: dest_zip.to_path_buf(),
            });
        }
        Err(err) => return Err(OnyxError::Io(err)),
    }

    // 3. Validate all sources exist and refuse archiving a directory that contains `dest_zip`.
    for src in sources {
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(OnyxError::NotFound { path: src.clone() });
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(OnyxError::PermissionDenied { path: src.clone() });
            }
            Err(err) => return Err(OnyxError::Io(err)),
        };

        if is_same_normalized_path(src, dest_zip)
            || (meta.is_dir()
                && !is_reparse_or_symlink(&meta)
                && is_same_or_descendant(src, dest_zip))
        {
            return Err(OnyxError::RecursiveOperation {
                source_path: src.clone(),
                target_path: dest_zip.to_path_buf(),
            });
        }
    }

    if !parent_dir.as_os_str().is_empty() {
        fs::create_dir_all(parent_dir)?;
    }

    let format = ArchiveFormat::from_path(dest_zip).unwrap_or(ArchiveFormat::Zip);
    if matches!(format, ArchiveFormat::Rar | ArchiveFormat::Iso) {
        return Err(OnyxError::OperationFailed {
            message: "Creating .rar / .iso archives is not supported (read & extract only); use .zip or .7z instead."
                .to_string(),
        });
    }
    let temp_ext = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::TarGz => "tar.gz",
        ArchiveFormat::SevenZ | ArchiveFormat::Rar | ArchiveFormat::Iso => "7z",
    };
    let temp_zip = parent_dir.join(format!(
        ".onyx_archive_tmp_{}_{}.{temp_ext}",
        std::process::id(),
        op_id
    ));

    // Collect all non-symlink files and directories to archive while preventing directory cycles.
    let mut items = Vec::new();
    let mut visited_dirs = HashSet::new();
    let mut seen_archive_names = HashSet::new();

    for src in sources {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let item_name = src
            .file_name()
            .ok_or_else(|| OnyxError::InvalidPath {
                message: format!("Source path '{}' has no file name", src.display()),
            })?
            .to_string_lossy()
            .into_owned();

        collect_archive_items(
            src,
            &item_name,
            dest_zip,
            &temp_zip,
            &mut visited_dirs,
            &mut seen_archive_names,
            &mut items,
            cancel,
        )?;
    }

    let total_items = items.len();
    let total_bytes: u64 = items.iter().map(|i| i.size).sum();

    let result = match format {
        ArchiveFormat::Zip => write_archive_to_temp(
            op_id,
            &items,
            &temp_zip,
            total_items,
            total_bytes,
            progress,
            cancel,
        ),
        ArchiveFormat::TarGz => write_tar_gz_to_temp(
            op_id,
            &items,
            &temp_zip,
            total_items,
            total_bytes,
            progress,
            cancel,
        ),
        ArchiveFormat::SevenZ | ArchiveFormat::Rar | ArchiveFormat::Iso => write_7z_to_temp(
            op_id,
            &items,
            &temp_zip,
            total_items,
            total_bytes,
            progress,
            cancel,
        ),
    };

    if let Err(err) = result {
        let _ = fs::remove_file(&temp_zip);
        return Err(err);
    }

    // Atomically replace or move finalized temp archive to `dest_zip` without pre-deleting `dest_zip`.
    replace_file_atomically(&temp_zip, dest_zip)?;

    let report = OperationReport {
        succeeded: vec![dest_zip.to_path_buf()],
        failed: Vec::new(),
        skipped: Vec::new(),
        undo_action: Some(UndoAction::RecycleCreatedCopies(vec![
            dest_zip.to_path_buf(),
        ])),
        redo_action: None,
    };

    send_progress(
        progress,
        OperationProgress {
            op_id,
            kind: OperationKind::CreateArchive,
            current_item: String::new(),
            completed_items: total_items,
            total_items,
            bytes_copied: total_bytes,
            total_bytes,
            finished: true,
            cancelled: false,
            error: None,
        },
    );

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn collect_archive_items(
    disk_path: &Path,
    archive_rel: &str,
    dest_zip: &Path,
    temp_zip: &Path,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_archive_names: &mut HashSet<String>,
    items: &mut Vec<PendingArchiveSource>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }

    if is_same_normalized_path(disk_path, dest_zip) || is_same_normalized_path(disk_path, temp_zip)
    {
        return Ok(());
    }

    let meta = match fs::symlink_metadata(disk_path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OnyxError::NotFound {
                path: disk_path.to_path_buf(),
            });
        }
        Err(err) => return Err(OnyxError::Io(err)),
    };

    // Never follow symlinks or Windows junctions/reparse points into external or cyclic trees.
    if is_reparse_or_symlink(&meta) {
        tracing::debug!(path = %disk_path.display(), "Skipping symlink/reparse point during archive creation");
        return Ok(());
    }

    let normalized_rel = archive_rel.replace('\\', "/");

    if meta.is_file() {
        if seen_archive_names.insert(normalized_rel.clone()) {
            items.push(PendingArchiveSource {
                disk_path: disk_path.to_path_buf(),
                archive_name: normalized_rel,
                is_dir: false,
                size: meta.len(),
            });
        }
        return Ok(());
    }

    if meta.is_dir() {
        if let Ok(canon) = fs::canonicalize(disk_path)
            && !visited_dirs.insert(canon)
        {
            return Ok(());
        }

        let dir_entry_name = if normalized_rel.ends_with('/') {
            normalized_rel.clone()
        } else {
            format!("{normalized_rel}/")
        };

        if seen_archive_names.insert(dir_entry_name.clone()) {
            items.push(PendingArchiveSource {
                disk_path: disk_path.to_path_buf(),
                archive_name: dir_entry_name,
                is_dir: true,
                size: 0,
            });
        }

        let mut children = Vec::new();
        for entry_res in fs::read_dir(disk_path)? {
            let entry = entry_res?;
            children.push(entry.path());
        }
        children.sort();

        for child_path in children {
            let Some(child_name) = child_path.file_name() else {
                continue;
            };
            let child_rel = format!(
                "{}/{}",
                normalized_rel.trim_end_matches('/'),
                child_name.to_string_lossy()
            );
            collect_archive_items(
                &child_path,
                &child_rel,
                dest_zip,
                temp_zip,
                visited_dirs,
                seen_archive_names,
                items,
                cancel,
            )?;
        }
    }

    Ok(())
}

fn write_archive_to_temp(
    op_id: u64,
    items: &[PendingArchiveSource],
    temp_zip: &Path,
    total_items: usize,
    total_bytes: u64,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    let temp_file = File::create(temp_zip)?;
    let mut zip = ZipWriter::new(temp_file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(total_bytes > u64::from(u32::MAX));

    let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
    let mut bytes_written = 0u64;

    for (completed_items, item) in items.iter().enumerate() {
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::CreateArchive,
                    current_item: item.archive_name.clone(),
                    completed_items,
                    total_items,
                    bytes_copied: bytes_written,
                    total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }

        if item.is_dir {
            zip.add_directory(&item.archive_name, options)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!(
                        "Failed adding directory '{}' to archive: {err}",
                        item.archive_name
                    ),
                })?;
        } else {
            zip.start_file(&item.archive_name, options).map_err(|err| {
                OnyxError::OperationFailed {
                    message: format!(
                        "Failed starting archive entry '{}': {err}",
                        item.archive_name
                    ),
                }
            })?;

            let mut reader = File::open(&item.disk_path)?;
            loop {
                if cancel.is_cancelled() {
                    send_progress(
                        progress,
                        OperationProgress {
                            op_id,
                            kind: OperationKind::CreateArchive,
                            current_item: item.archive_name.clone(),
                            completed_items,
                            total_items,
                            bytes_copied: bytes_written,
                            total_bytes,
                            finished: true,
                            cancelled: true,
                            error: None,
                        },
                    );
                    return Err(OnyxError::Cancelled);
                }

                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                zip.write_all(&buf[..n])?;
                bytes_written = bytes_written.saturating_add(n as u64);

                send_progress(
                    progress,
                    OperationProgress {
                        op_id,
                        kind: OperationKind::CreateArchive,
                        current_item: item.archive_name.clone(),
                        completed_items,
                        total_items,
                        bytes_copied: bytes_written,
                        total_bytes,
                        finished: false,
                        cancelled: false,
                        error: None,
                    },
                );
            }
        }
    }

    let mut finished_file = zip.finish().map_err(|err| OnyxError::OperationFailed {
        message: format!("Failed finalizing ZIP archive: {err}"),
    })?;
    finished_file.flush()?;
    finished_file.sync_all()?;
    Ok(())
}

struct ProgressCancelReader<'a, R> {
    inner: R,
    op_id: u64,
    item_name: &'a str,
    completed_items: usize,
    total_items: usize,
    bytes_written: &'a mut u64,
    total_bytes: u64,
    progress: Option<&'a mpsc::Sender<OperationProgress>>,
    cancel: &'a CancellationToken,
    cancelled: &'a mut bool,
}

impl<R: Read> Read for ProgressCancelReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            *self.cancelled = true;
            send_progress(
                self.progress,
                OperationProgress {
                    op_id: self.op_id,
                    kind: OperationKind::CreateArchive,
                    current_item: self.item_name.to_string(),
                    completed_items: self.completed_items,
                    total_items: self.total_items,
                    bytes_copied: *self.bytes_written,
                    total_bytes: self.total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Archive creation cancelled",
            ));
        }

        let n = self.inner.read(buf)?;
        if n > 0 {
            *self.bytes_written = self.bytes_written.saturating_add(n as u64);
            send_progress(
                self.progress,
                OperationProgress {
                    op_id: self.op_id,
                    kind: OperationKind::CreateArchive,
                    current_item: self.item_name.to_string(),
                    completed_items: self.completed_items,
                    total_items: self.total_items,
                    bytes_copied: *self.bytes_written,
                    total_bytes: self.total_bytes,
                    finished: false,
                    cancelled: false,
                    error: None,
                },
            );
        }
        Ok(n)
    }
}

fn file_mtime_secs(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|sys| sys.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |dur| dur.as_secs())
}

fn write_tar_gz_to_temp(
    op_id: u64,
    items: &[PendingArchiveSource],
    temp_tar_gz: &Path,
    total_items: usize,
    total_bytes: u64,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    let temp_file = File::create(temp_tar_gz)?;
    let encoder = GzEncoder::new(temp_file, Compression::default());
    let mut builder = tar::Builder::new(encoder);

    let mut bytes_written = 0u64;

    for (completed_items, item) in items.iter().enumerate() {
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::CreateArchive,
                    current_item: item.archive_name.clone(),
                    completed_items,
                    total_items,
                    bytes_copied: bytes_written,
                    total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }

        let mtime = file_mtime_secs(&item.disk_path);

        if item.is_dir {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mode(0o755);
            header.set_mtime(mtime);
            header.set_cksum();

            builder
                .append_data(&mut header, &item.archive_name, io::empty())
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!(
                        "Failed adding directory '{}' to TAR.GZ archive: {err}",
                        item.archive_name
                    ),
                })?;
        } else {
            let file = File::open(&item.disk_path)?;
            let file_len = file.metadata()?.len();

            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(file_len);
            header.set_mode(0o644);
            header.set_mtime(mtime);
            header.set_cksum();

            let mut was_cancelled = false;
            let mut reader = ProgressCancelReader {
                inner: file.take(file_len),
                op_id,
                item_name: &item.archive_name,
                completed_items,
                total_items,
                bytes_written: &mut bytes_written,
                total_bytes,
                progress,
                cancel,
                cancelled: &mut was_cancelled,
            };

            let append_res = builder.append_data(&mut header, &item.archive_name, &mut reader);
            if was_cancelled {
                return Err(OnyxError::Cancelled);
            }
            append_res.map_err(|err| OnyxError::OperationFailed {
                message: format!(
                    "Failed adding file '{}' to TAR.GZ archive: {err}",
                    item.archive_name
                ),
            })?;
        }
    }

    let encoder = builder
        .into_inner()
        .map_err(|err| OnyxError::OperationFailed {
            message: format!("Failed finalizing TAR stream: {err}"),
        })?;
    let mut finished_file = encoder.finish().map_err(|err| OnyxError::OperationFailed {
        message: format!("Failed finalizing GZIP stream: {err}"),
    })?;
    finished_file.flush()?;
    finished_file.sync_all()?;
    Ok(())
}

fn write_7z_to_temp(
    op_id: u64,
    items: &[PendingArchiveSource],
    temp_7z: &Path,
    total_items: usize,
    total_bytes: u64,
    progress: Option<&mpsc::Sender<OperationProgress>>,
    cancel: &CancellationToken,
) -> OnyxResult<()> {
    let mut writer =
        sevenz_rust2::ArchiveWriter::create(temp_7z).map_err(|err| map_7z_error(temp_7z, err))?;
    let mut bytes_written = 0u64;

    for (completed_items, item) in items.iter().enumerate() {
        if cancel.is_cancelled() {
            send_progress(
                progress,
                OperationProgress {
                    op_id,
                    kind: OperationKind::CreateArchive,
                    current_item: item.archive_name.clone(),
                    completed_items,
                    total_items,
                    bytes_copied: bytes_written,
                    total_bytes,
                    finished: true,
                    cancelled: true,
                    error: None,
                },
            );
            return Err(OnyxError::Cancelled);
        }

        let mtime_secs = file_mtime_secs(&item.disk_path);
        let nt_time = (mtime_secs > 0)
            .then(|| {
                sevenz_rust2::NtTime::try_from(
                    UNIX_EPOCH + std::time::Duration::from_secs(mtime_secs),
                )
                .ok()
            })
            .flatten();

        if item.is_dir {
            let mut entry = sevenz_rust2::ArchiveEntry::new_directory(&item.archive_name);
            if let Some(nt) = nt_time {
                entry.has_last_modified_date = true;
                entry.last_modified_date = nt;
            }
            writer
                .push_archive_entry::<&[u8]>(entry, None)
                .map_err(|err| map_7z_error(temp_7z, err))?;
        } else {
            let file = File::open(&item.disk_path)?;
            let file_len = file.metadata()?.len();
            let mut entry = sevenz_rust2::ArchiveEntry::new_file(&item.archive_name);
            entry.size = file_len;
            if let Some(nt) = nt_time {
                entry.has_last_modified_date = true;
                entry.last_modified_date = nt;
            }

            let mut was_cancelled = false;
            let reader = ProgressCancelReader {
                inner: file.take(file_len),
                op_id,
                item_name: &item.archive_name,
                completed_items,
                total_items,
                bytes_written: &mut bytes_written,
                total_bytes,
                progress,
                cancel,
                cancelled: &mut was_cancelled,
            };

            let push_res = writer.push_archive_entry(entry, Some(reader));
            if was_cancelled {
                return Err(OnyxError::Cancelled);
            }
            push_res.map_err(|err| map_7z_error(temp_7z, err))?;
        }
    }

    let mut finished_file = writer.finish().map_err(|err| OnyxError::OperationFailed {
        message: format!("Failed finalizing 7z archive: {err}"),
    })?;
    finished_file.flush()?;
    finished_file.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn archive_create_list_and_extract_round_trip_preserves_nested_tree() {
        let temp = TempDir::new().unwrap();
        let src_root = temp.path().join("source_tree");
        let nested = src_root.join("nested").join("deep");
        fs::create_dir_all(&nested).unwrap();

        let top_file = temp.path().join("standalone.txt");
        fs::write(&top_file, b"standalone payload").unwrap();
        fs::write(src_root.join("readme.md"), b"# Project Readme\nLine 2").unwrap();
        fs::write(nested.join("config.toml"), b"key = \"value\"\n").unwrap();

        let zip_path = temp.path().join("bundle.zip");
        let (prog_tx, mut prog_rx) = mpsc::channel(32);

        let create_rep = create_archive(
            vec![top_file.clone(), src_root.clone()],
            zip_path.clone(),
            Some(prog_tx),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(create_rep.succeeded, vec![zip_path.clone()]);
        assert!(zip_path.is_file());

        let mut saw_finished_progress = false;
        while let Ok(p) = prog_rx.try_recv() {
            if p.finished {
                saw_finished_progress = true;
            }
        }
        assert!(saw_finished_progress);

        // List entries
        let entries = list_archive_entries(zip_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(entries.len() >= 4);
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("standalone.txt") && !e.is_dir)
        );
        assert!(entries.iter().any(|e| {
            e.relative_path
                == Path::new("source_tree")
                    .join("nested")
                    .join("deep")
                    .join("config.toml")
                && e.size == 14
        }));

        // Extract into clean destination
        let extract_dir = temp.path().join("extracted");
        let extract_rep = extract_archive(
            zip_path,
            extract_dir.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(extract_rep.failed.is_empty());
        assert_eq!(
            fs::read(extract_dir.join("standalone.txt")).unwrap(),
            b"standalone payload"
        );
        assert_eq!(
            fs::read(extract_dir.join("source_tree").join("readme.md")).unwrap(),
            b"# Project Readme\nLine 2"
        );
        assert_eq!(
            fs::read(
                extract_dir
                    .join("source_tree")
                    .join("nested")
                    .join("deep")
                    .join("config.toml")
            )
            .unwrap(),
            b"key = \"value\"\n"
        );
    }

    #[tokio::test]
    async fn extract_archive_rejects_zip_slip_traversal_attacks() {
        let temp = TempDir::new().unwrap();
        let malicious_zip = temp.path().join("malicious.zip");
        let dest_dir = temp.path().join("safe_dest");
        fs::create_dir_all(&dest_dir).unwrap();

        // Handcraft a malicious zip containing `../evil.txt`
        {
            let file = File::create(&malicious_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("../evil.txt", opts).unwrap();
            zip.write_all(b"pwned").unwrap();
            zip.finish().unwrap();
        }

        let extract_res = extract_archive(
            malicious_zip.clone(),
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(extract_res, Err(OnyxError::InvalidPath { .. })),
            "Expected InvalidPath for Zip-Slip attack, got: {extract_res:?}"
        );
        assert!(
            !temp.path().join("evil.txt").exists(),
            "Zip-Slip payload must never be written outside dest_dir"
        );

        // Also test backslash traversal `sub\..\..\evil2.txt`
        let malicious_backslash_zip = temp.path().join("malicious_backslash.zip");
        {
            let file = File::create(&malicious_backslash_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file(r"sub\..\..\evil2.txt", opts).unwrap();
            zip.write_all(b"pwned2").unwrap();
            zip.finish().unwrap();
        }

        let res2 = extract_archive(
            malicious_backslash_zip,
            dest_dir,
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(res2, Err(OnyxError::InvalidPath { .. })));
        assert!(!temp.path().join("evil2.txt").exists());
    }

    #[tokio::test]
    async fn extract_archive_respects_skip_autorename_overwrite_and_cancel_policies() {
        let temp = TempDir::new().unwrap();
        let src_file = temp.path().join("note.txt");
        fs::write(&src_file, b"from-archive").unwrap();

        let zip_path = temp.path().join("single.zip");
        create_archive(
            vec![src_file],
            zip_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let dest_dir = temp.path().join("out");
        fs::create_dir_all(&dest_dir).unwrap();
        let existing = dest_dir.join("note.txt");
        fs::write(&existing, b"existing-on-disk").unwrap();

        // 1. Skip -> leaves existing file untouched
        let skip_rep = extract_archive(
            zip_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Skip,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(skip_rep.skipped, vec![existing.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"existing-on-disk");

        // 2. AutoRename -> extracts as "note (2).txt"
        let rename_rep = extract_archive(
            zip_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::AutoRename,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let renamed_target = dest_dir.join("note (2).txt");
        assert_eq!(rename_rep.succeeded, vec![renamed_target.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"existing-on-disk");
        assert_eq!(fs::read(&renamed_target).unwrap(), b"from-archive");

        // 3. Cancel policy -> aborts with OnyxError::Cancelled on conflict
        let cancel_conflict_res = extract_archive(
            zip_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Cancel,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(cancel_conflict_res, Err(OnyxError::Cancelled)));

        // 4. Overwrite -> replaces existing file content
        let overwrite_rep = extract_archive(
            zip_path,
            dest_dir,
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(overwrite_rep.succeeded, vec![existing.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"from-archive");
    }

    #[tokio::test]
    async fn archive_operations_respect_cancellation_and_prevent_self_archiving() {
        let temp = TempDir::new().unwrap();
        let f = temp.path().join("data.bin");
        fs::write(&f, vec![42u8; 8192]).unwrap();
        let zip_path = temp.path().join("test.zip");

        // Pre-cancelled token on create_archive
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = create_archive(vec![f.clone()], zip_path.clone(), None, cancelled.clone())
            .await
            .unwrap_err();
        assert!(matches!(err, OnyxError::Cancelled));
        assert!(!zip_path.exists());

        // Self-archiving guard: trying to archive `temp.path()` into `temp.path().join("test.zip")`
        let self_err = create_archive(
            vec![temp.path().to_path_buf()],
            zip_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(self_err, OnyxError::RecursiveOperation { .. }));

        // Create valid archive, then test cancelled list & extract
        create_archive(vec![f], zip_path.clone(), None, CancellationToken::new())
            .await
            .unwrap();

        let list_err = list_archive_entries(zip_path.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert!(matches!(list_err, OnyxError::Cancelled));

        let extract_err = extract_archive(
            zip_path,
            temp.path().join("extract_cancelled"),
            ConflictPolicy::Overwrite,
            None,
            cancelled,
        )
        .await
        .unwrap_err();
        assert!(matches!(extract_err, OnyxError::Cancelled));
    }

    #[tokio::test]
    async fn create_archive_rejects_existing_directory_dest_without_deleting_it() {
        let temp = TempDir::new().unwrap();
        let src_file = temp.path().join("source.txt");
        fs::write(&src_file, b"important source").unwrap();

        // Existing directory with user files inside must NEVER be deleted when passed as `dest_zip`.
        let existing_dir = temp.path().join("important_dir.zip");
        fs::create_dir_all(existing_dir.join("sub")).unwrap();
        let canary = existing_dir.join("sub").join("do_not_delete.txt");
        fs::write(&canary, b"precious user data").unwrap();

        let err = create_archive(
            vec![src_file],
            existing_dir.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, OnyxError::InvalidPath { .. }),
            "Expected InvalidPath when dest_zip is an existing directory, got: {err:?}"
        );
        assert!(existing_dir.is_dir());
        assert_eq!(fs::read(&canary).unwrap(), b"precious user data");
    }

    #[tokio::test]
    async fn create_archive_rejects_dest_zip_that_is_ancestor_of_source() {
        let temp = TempDir::new().unwrap();
        let ancestor = temp.path().join("workspace_dir");
        let nested_dir = ancestor.join("sub");
        fs::create_dir_all(&nested_dir).unwrap();
        let src_file = nested_dir.join("code.rs");
        fs::write(&src_file, b"fn main() {}").unwrap();

        let err = create_archive(
            vec![src_file.clone()],
            ancestor.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, OnyxError::RecursiveOperation { .. }),
            "Expected RecursiveOperation when dest_zip is an ancestor of a source, got: {err:?}"
        );
        assert!(ancestor.is_dir());
        assert_eq!(fs::read(&src_file).unwrap(), b"fn main() {}");
    }

    #[tokio::test]
    async fn create_archive_atomically_replaces_existing_archive_file() {
        let temp = TempDir::new().unwrap();
        let f1 = temp.path().join("v1.txt");
        let f2 = temp.path().join("v2.txt");
        fs::write(&f1, b"version 1").unwrap();
        fs::write(&f2, b"version 2").unwrap();

        let zip_path = temp.path().join("atomic.zip");
        create_archive(vec![f1], zip_path.clone(), None, CancellationToken::new())
            .await
            .unwrap();

        create_archive(vec![f2], zip_path.clone(), None, CancellationToken::new())
            .await
            .unwrap();

        let entries = list_archive_entries(zip_path, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "v2.txt");
    }

    #[tokio::test]
    async fn extract_archive_overwrite_refuses_to_wipe_existing_dir_and_excludes_preexisting_dirs_from_succeeded()
     {
        let temp = TempDir::new().unwrap();

        // 1. Archive containing a file entry `collision` must NEVER wipe an existing directory `collision/`.
        let collision_zip = temp.path().join("collision.zip");
        {
            let file = File::create(&collision_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("collision", opts).unwrap();
            zip.write_all(b"file payload").unwrap();
            zip.finish().unwrap();
        }

        let dest_dir = temp.path().join("dest");
        let existing_collision_dir = dest_dir.join("collision");
        fs::create_dir_all(&existing_collision_dir).unwrap();
        let canary = existing_collision_dir.join("keep_me.txt");
        fs::write(&canary, b"user folder content").unwrap();

        let err = extract_archive(
            collision_zip,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, OnyxError::OperationFailed { .. }),
            "Expected OperationFailed on file-vs-directory collision, got: {err:?}"
        );
        assert!(existing_collision_dir.is_dir());
        assert_eq!(fs::read(&canary).unwrap(), b"user folder content");

        // 2. Pre-existing directories in `dest_dir` must NEVER be added to `report.succeeded` (or Undo).
        let nested_zip = temp.path().join("nested.zip");
        {
            let file = File::create(&nested_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.add_directory("preexisting_dir/", opts).unwrap();
            zip.start_file("preexisting_dir/new_from_zip.txt", opts)
                .unwrap();
            zip.write_all(b"extracted child").unwrap();
            zip.add_directory("brand_new_dir/", opts).unwrap();
            zip.start_file("brand_new_dir/inside.txt", opts).unwrap();
            zip.write_all(b"inside brand new").unwrap();
            zip.finish().unwrap();
        }

        let dest_dir2 = temp.path().join("dest2");
        let preexisting_dir = dest_dir2.join("preexisting_dir");
        fs::create_dir_all(&preexisting_dir).unwrap();
        let existing_user_file = preexisting_dir.join("user_keep.txt");
        fs::write(&existing_user_file, b"keep").unwrap();

        let rep = extract_archive(
            nested_zip,
            dest_dir2.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(
            !rep.succeeded.contains(&preexisting_dir),
            "Pre-existing directory must never be recorded in report.succeeded: {:?}",
            rep.succeeded
        );
        assert!(
            rep.succeeded
                .contains(&preexisting_dir.join("new_from_zip.txt"))
        );
        assert!(rep.succeeded.contains(&dest_dir2.join("brand_new_dir")));
        assert!(
            rep.succeeded
                .contains(&dest_dir2.join("brand_new_dir").join("inside.txt"))
        );
        assert_eq!(fs::read(&existing_user_file).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn extract_archive_overwrite_preserves_original_file_and_cleans_temp_on_limit_error() {
        let temp = TempDir::new().unwrap();
        let zip_path = temp.path().join("bomb_like.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("target.txt", opts).unwrap();
            zip.write_all(&vec![b'A'; 4096]).unwrap();
            zip.finish().unwrap();
        }

        let dest_dir = temp.path().join("dest_atomic");
        fs::create_dir_all(&dest_dir).unwrap();
        let existing_file = dest_dir.join("target.txt");
        fs::write(&existing_file, b"original intact content").unwrap();

        // Use a low uncompressed limit that triggers failure; verify original file is preserved and no temp files remain.
        let strict_limits = ArchiveLimits {
            max_entries: 100,
            max_total_uncompressed_bytes: 1024,
            max_compression_ratio: 200,
        };
        let res = extract_archive_with_limits(
            zip_path,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            strict_limits,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(res.is_err());
        assert_eq!(
            fs::read(&existing_file).unwrap(),
            b"original intact content"
        );

        let leftover_tmp = fs::read_dir(&dest_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".onyx_extract_tmp_")
            });
        assert!(
            !leftover_tmp,
            "Temporary extraction file must be cleaned up on error"
        );

        // Also corrupt the compressed payload bytes inside a valid-header ZIP so failure occurs mid-stream
        // AFTER creating `.onyx_extract_tmp_*`, proving atomic preservation of `existing_file` and temp cleanup.
        let corrupt_zip = temp.path().join("corrupt_crc.zip");
        {
            let file = File::create(&corrupt_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("target.txt", opts).unwrap();
            zip.write_all(b"payload whose CRC will not match after byte flip")
                .unwrap();
            zip.finish().unwrap();
        }
        let mut raw_zip_bytes = fs::read(&corrupt_zip).unwrap();
        if let Some(pos) = raw_zip_bytes.windows(7).position(|w| w == b"payload") {
            raw_zip_bytes[pos] ^= 0xFF;
        }
        fs::write(&corrupt_zip, &raw_zip_bytes).unwrap();

        let crc_res = extract_archive(
            corrupt_zip,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(crc_res.is_err(), "Corrupt CRC archive must fail extraction");
        assert_eq!(
            fs::read(&existing_file).unwrap(),
            b"original intact content",
            "Existing target file must remain untouched when extraction fails mid-stream"
        );
        let leftover_tmp2 = fs::read_dir(&dest_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".onyx_extract_tmp_")
            });
        assert!(
            !leftover_tmp2,
            "Temporary extraction file must be cleaned up on CRC failure"
        );
    }

    /// Writes a raw 512-byte tar header + padded payload directly into `tar_buf`,
    /// bypassing `tar::Builder` path sanitization so tests can craft hostile paths.
    fn push_raw_tar_entry(
        tar_buf: &mut Vec<u8>,
        raw_path: &str,
        entry_type: tar::EntryType,
        link_target: Option<&str>,
        data: &[u8],
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_size(data.len() as u64);
        header.set_mode(if entry_type.is_dir() { 0o755 } else { 0o644 });
        header.set_mtime(1_700_000_000);

        let raw_bytes = header.as_mut_bytes();
        let path_bytes = raw_path.as_bytes();
        assert!(
            path_bytes.len() <= 100,
            "test path exceeds 100-byte header field"
        );
        raw_bytes[..100].fill(0);
        raw_bytes[..path_bytes.len()].copy_from_slice(path_bytes);

        if let Some(target) = link_target {
            let target_bytes = target.as_bytes();
            assert!(
                target_bytes.len() <= 100,
                "test link target exceeds 100-byte header field"
            );
            raw_bytes[157..257].fill(0);
            raw_bytes[157..157 + target_bytes.len()].copy_from_slice(target_bytes);
        }

        header.set_cksum();
        tar_buf.extend_from_slice(header.as_bytes());
        tar_buf.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            tar_buf.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }

    fn write_gzipped_tar(dest: &Path, tar_buf: &[u8]) {
        let mut full_tar = tar_buf.to_vec();
        // Standard 1024-byte EOF zero blocks
        full_tar.extend(std::iter::repeat_n(0u8, 1024));
        let file = File::create(dest).unwrap();
        let mut encoder = GzEncoder::new(file, Compression::default());
        encoder.write_all(&full_tar).unwrap();
        encoder.finish().unwrap();
    }

    #[test]
    fn archive_format_detection_recognizes_zip_tar_gz_and_tgz() {
        assert_eq!(
            ArchiveFormat::from_path(Path::new("bundle.zip")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("BUNDLE.ZIP")),
            Some(ArchiveFormat::Zip)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("release.tar.gz")),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("RELEASE.TAR.GZ")),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("backup.tgz")),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("BACKUP.TGZ")),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(ArchiveFormat::from_path(Path::new("notes.txt")), None);
        assert!(is_supported_archive_path(Path::new("a.tar.gz")));
        assert!(is_supported_archive_path(Path::new("a.tgz")));
        assert!(is_supported_archive_path(Path::new("a.zip")));
        assert!(is_supported_archive_path(Path::new("a.rar")));
        assert!(!is_supported_archive_path(Path::new("a.txt")));
    }

    #[tokio::test]
    async fn tar_gz_and_tgz_create_list_and_extract_round_trip_preserves_nested_tree() {
        let temp = TempDir::new().unwrap();
        let src_root = temp.path().join("project");
        let nested = src_root.join("src").join("nested");
        fs::create_dir_all(&nested).unwrap();

        let top_file = temp.path().join("hello.txt");
        fs::write(&top_file, b"hello tar.gz").unwrap();
        fs::write(src_root.join("README.md"), b"# TarGz Test\n").unwrap();
        fs::write(nested.join("lib.rs"), b"pub fn answer() -> u32 { 42 }\n").unwrap();

        for ext in ["bundle.tar.gz", "bundle.tgz"] {
            let archive_path = temp.path().join(ext);
            let (prog_tx, mut prog_rx) = mpsc::channel(32);

            let create_rep = create_archive(
                vec![top_file.clone(), src_root.clone()],
                archive_path.clone(),
                Some(prog_tx),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(create_rep.succeeded, vec![archive_path.clone()]);
            assert!(archive_path.is_file());

            let mut saw_finished_create = false;
            while let Ok(p) = prog_rx.try_recv() {
                if p.finished {
                    saw_finished_create = true;
                }
            }
            assert!(saw_finished_create);

            let entries = list_archive_entries(archive_path.clone(), CancellationToken::new())
                .await
                .unwrap();
            assert!(
                entries
                    .iter()
                    .any(|e| e.relative_path == Path::new("hello.txt")
                        && !e.is_dir
                        && e.size == 12)
            );
            assert!(entries.iter().any(|e| {
                e.relative_path
                    == Path::new("project")
                        .join("src")
                        .join("nested")
                        .join("lib.rs")
                    && !e.is_dir
                    && e.size == 30
            }));

            let extract_dir = temp.path().join(format!("extracted_{ext}"));
            let (ext_tx, mut ext_rx) = mpsc::channel(32);
            let extract_rep = extract_archive(
                archive_path.clone(),
                extract_dir.clone(),
                ConflictPolicy::Fail,
                Some(ext_tx),
                CancellationToken::new(),
            )
            .await
            .unwrap();

            assert!(extract_rep.failed.is_empty());
            assert!(extract_rep.undo_action.is_some());
            assert_eq!(
                fs::read(extract_dir.join("hello.txt")).unwrap(),
                b"hello tar.gz"
            );
            assert_eq!(
                fs::read(extract_dir.join("project").join("README.md")).unwrap(),
                b"# TarGz Test\n"
            );
            assert_eq!(
                fs::read(
                    extract_dir
                        .join("project")
                        .join("src")
                        .join("nested")
                        .join("lib.rs")
                )
                .unwrap(),
                b"pub fn answer() -> u32 { 42 }\n"
            );

            let mut saw_finished_extract = false;
            while let Ok(p) = ext_rx.try_recv() {
                if p.finished {
                    saw_finished_extract = true;
                }
            }
            assert!(saw_finished_extract);
        }

        // Verify magic-byte fallback works when a `.tar.gz` has a non-standard extension.
        let renamed = temp.path().join("mystery.bin");
        fs::copy(temp.path().join("bundle.tar.gz"), &renamed).unwrap();
        let magic_entries = list_archive_entries(renamed, CancellationToken::new())
            .await
            .unwrap();
        assert!(magic_entries.iter().any(|e| e.name == "hello.txt"));
    }

    #[tokio::test]
    async fn tar_gz_handles_leading_dot_slash_and_root_dir_entries() {
        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("dot_slash.tar.gz");

        let mut tar_buf = Vec::new();
        push_raw_tar_entry(&mut tar_buf, "./", tar::EntryType::Directory, None, b"");
        push_raw_tar_entry(&mut tar_buf, "./dir/", tar::EntryType::Directory, None, b"");
        push_raw_tar_entry(
            &mut tar_buf,
            "./dir/file.txt",
            tar::EntryType::Regular,
            None,
            b"from dot slash",
        );
        write_gzipped_tar(&archive_path, &tar_buf);

        let entries = list_archive_entries(archive_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|e| { e.relative_path == Path::new("dir").join("file.txt") && !e.is_dir })
        );

        let dest = temp.path().join("out");
        extract_archive(
            archive_path,
            dest.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read(dest.join("dir").join("file.txt")).unwrap(),
            b"from dot slash"
        );
    }

    #[tokio::test]
    async fn tar_gz_rejects_path_traversal_absolute_and_windows_drive_paths() {
        let temp = TempDir::new().unwrap();
        let dest_dir = temp.path().join("safe_dest");
        fs::create_dir_all(&dest_dir).unwrap();

        let malicious_paths = [
            "../evil.txt",
            "sub/../../evil.txt",
            r"sub\..\..\evil.txt",
            "./../evil.txt",
            "/etc/passwd",
            r"\Windows\System32\evil.dll",
            r"C:\evil.txt",
            "C:evil.txt",
            "CON",
            "sub/NUL.txt",
        ];

        for (i, bad_path) in malicious_paths.iter().enumerate() {
            let archive_path = temp.path().join(format!("malicious_{i}.tar.gz"));
            let mut tar_buf = Vec::new();
            // Include a benign entry BEFORE the malicious one to prove pre-flight blocks
            // extraction before writing anything to disk.
            push_raw_tar_entry(
                &mut tar_buf,
                "benign_first.txt",
                tar::EntryType::Regular,
                None,
                b"should not be written",
            );
            push_raw_tar_entry(
                &mut tar_buf,
                bad_path,
                tar::EntryType::Regular,
                None,
                b"pwned",
            );
            write_gzipped_tar(&archive_path, &tar_buf);

            let list_res =
                list_archive_entries(archive_path.clone(), CancellationToken::new()).await;
            assert!(
                matches!(list_res, Err(OnyxError::InvalidPath { .. })),
                "Expected InvalidPath listing '{bad_path}', got: {list_res:?}"
            );

            let extract_res = extract_archive(
                archive_path,
                dest_dir.clone(),
                ConflictPolicy::Overwrite,
                None,
                CancellationToken::new(),
            )
            .await;
            assert!(
                matches!(extract_res, Err(OnyxError::InvalidPath { .. })),
                "Expected InvalidPath extracting '{bad_path}', got: {extract_res:?}"
            );
            assert!(
                !dest_dir.join("benign_first.txt").exists(),
                "Pre-flight must prevent partial extraction when '{bad_path}' is present"
            );
            assert!(!temp.path().join("evil.txt").exists());
        }
    }

    #[tokio::test]
    async fn tar_gz_rejects_symlink_and_hardlink_escape_entries() {
        let temp = TempDir::new().unwrap();
        let dest_dir = temp.path().join("safe_dest");
        fs::create_dir_all(&dest_dir).unwrap();

        // 1. Symlink escape attack (`escape_link -> ../`) followed by `escape_link/pwn.txt`
        let symlink_archive = temp.path().join("symlink_escape.tar.gz");
        {
            let mut tar_buf = Vec::new();
            push_raw_tar_entry(
                &mut tar_buf,
                "escape_link",
                tar::EntryType::Symlink,
                Some("../"),
                b"",
            );
            push_raw_tar_entry(
                &mut tar_buf,
                "escape_link/pwn.txt",
                tar::EntryType::Regular,
                None,
                b"escaped",
            );
            write_gzipped_tar(&symlink_archive, &tar_buf);
        }

        let list_res =
            list_archive_entries(symlink_archive.clone(), CancellationToken::new()).await;
        assert!(
            matches!(list_res, Err(OnyxError::InvalidPath { .. })),
            "Expected InvalidPath for symlink entry in list, got: {list_res:?}"
        );

        let extract_res = extract_archive(
            symlink_archive,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(extract_res, Err(OnyxError::InvalidPath { .. })),
            "Expected InvalidPath for symlink entry in extract, got: {extract_res:?}"
        );
        assert!(!temp.path().join("pwn.txt").exists());

        // 2. Hardlink escape attack
        let hardlink_archive = temp.path().join("hardlink_escape.tgz");
        {
            let mut tar_buf = Vec::new();
            push_raw_tar_entry(
                &mut tar_buf,
                "hard_pwn.txt",
                tar::EntryType::Link,
                Some("../outside.txt"),
                b"",
            );
            write_gzipped_tar(&hardlink_archive, &tar_buf);
        }

        let hard_res = extract_archive(
            hardlink_archive,
            dest_dir,
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(hard_res, Err(OnyxError::InvalidPath { .. })),
            "Expected InvalidPath for hardlink entry, got: {hard_res:?}"
        );
    }

    #[tokio::test]
    async fn tar_gz_enforces_entry_count_size_and_compression_ratio_bomb_limits() {
        let temp = TempDir::new().unwrap();

        // 1. Max entries limit
        let many_entries_archive = temp.path().join("many.tar.gz");
        {
            let mut tar_buf = Vec::new();
            for i in 0..5 {
                push_raw_tar_entry(
                    &mut tar_buf,
                    &format!("f_{i}.txt"),
                    tar::EntryType::Regular,
                    None,
                    b"x",
                );
            }
            write_gzipped_tar(&many_entries_archive, &tar_buf);
        }

        let entry_limit = ArchiveLimits {
            max_entries: 3,
            max_total_uncompressed_bytes: 1024 * 1024,
            max_compression_ratio: 200,
        };
        assert!(
            list_archive_entries_with_limits(
                many_entries_archive.clone(),
                entry_limit,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
        assert!(
            extract_archive_with_limits(
                many_entries_archive,
                temp.path().join("out_entries"),
                ConflictPolicy::Overwrite,
                entry_limit,
                None,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );

        // 2. Max total uncompressed bytes limit (and preserves existing files + leaves no temp files)
        let size_archive = temp.path().join("size_bomb.tar.gz");
        {
            let mut tar_buf = Vec::new();
            push_raw_tar_entry(
                &mut tar_buf,
                "target.txt",
                tar::EntryType::Regular,
                None,
                &vec![b'A'; 4096],
            );
            write_gzipped_tar(&size_archive, &tar_buf);
        }

        let dest_dir = temp.path().join("dest_size");
        fs::create_dir_all(&dest_dir).unwrap();
        let existing = dest_dir.join("target.txt");
        fs::write(&existing, b"keep intact").unwrap();

        let size_limit = ArchiveLimits {
            max_entries: 100,
            max_total_uncompressed_bytes: 1024,
            max_compression_ratio: 200,
        };
        assert!(
            list_archive_entries_with_limits(
                size_archive.clone(),
                size_limit,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
        assert!(
            extract_archive_with_limits(
                size_archive,
                dest_dir.clone(),
                ConflictPolicy::Overwrite,
                size_limit,
                None,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
        assert_eq!(fs::read(&existing).unwrap(), b"keep intact");
        let has_tmp = fs::read_dir(&dest_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".onyx_extract_tmp_")
            });
        assert!(!has_tmp);

        // 3. Compression-ratio gzip bomb (2 MiB of zeroes compresses to ~2 KiB -> ratio ~1000:1 > 50:1)
        let ratio_bomb = temp.path().join("ratio_bomb.tgz");
        {
            let mut tar_buf = Vec::new();
            push_raw_tar_entry(
                &mut tar_buf,
                "zeros.bin",
                tar::EntryType::Regular,
                None,
                &vec![0u8; 2 * 1024 * 1024],
            );
            write_gzipped_tar(&ratio_bomb, &tar_buf);
        }
        let ratio_limits = ArchiveLimits {
            max_entries: 100,
            max_total_uncompressed_bytes: 16 * 1024 * 1024,
            max_compression_ratio: 50,
        };
        let ratio_list_res = list_archive_entries_with_limits(
            ratio_bomb.clone(),
            ratio_limits,
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(ratio_list_res, Err(OnyxError::OperationFailed { .. })),
            "Expected OperationFailed for gzip ratio bomb in list, got: {ratio_list_res:?}"
        );
        let ratio_extract_res = extract_archive_with_limits(
            ratio_bomb,
            temp.path().join("out_ratio"),
            ConflictPolicy::Overwrite,
            ratio_limits,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(ratio_extract_res, Err(OnyxError::OperationFailed { .. })),
            "Expected OperationFailed for gzip ratio bomb in extract, got: {ratio_extract_res:?}"
        );
    }

    #[tokio::test]
    async fn tar_gz_respects_conflict_policies_and_preserves_preexisting_dirs() {
        let temp = TempDir::new().unwrap();
        let src_file = temp.path().join("note.txt");
        fs::write(&src_file, b"from-targz").unwrap();

        let archive_path = temp.path().join("single.tgz");
        create_archive(
            vec![src_file],
            archive_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let dest_dir = temp.path().join("out");
        fs::create_dir_all(&dest_dir).unwrap();
        let existing = dest_dir.join("note.txt");
        fs::write(&existing, b"existing").unwrap();

        // Skip
        let skip_rep = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Skip,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(skip_rep.skipped, vec![existing.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"existing");

        // AutoRename
        let rename_rep = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::AutoRename,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let renamed = dest_dir.join("note (2).txt");
        assert_eq!(rename_rep.succeeded, vec![renamed.clone()]);
        assert_eq!(fs::read(&renamed).unwrap(), b"from-targz");

        // Fail
        let fail_res = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(fail_res, Err(OnyxError::AlreadyExists { .. })));

        // Cancel
        let cancel_res = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Cancel,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(cancel_res, Err(OnyxError::Cancelled)));

        // Overwrite
        let overwrite_rep = extract_archive(
            archive_path,
            dest_dir,
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(overwrite_rep.succeeded, vec![existing.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"from-targz");
    }

    #[tokio::test]
    async fn tar_gz_respects_cancellation_and_rejects_corrupt_streams() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("data.bin");
        fs::write(&src, vec![7u8; 4096]).unwrap();
        let archive_path = temp.path().join("cancel.tar.gz");

        let cancelled = CancellationToken::new();
        cancelled.cancel();

        // Pre-cancelled create
        let create_err = create_archive(
            vec![src.clone()],
            archive_path.clone(),
            None,
            cancelled.clone(),
        )
        .await
        .unwrap_err();
        assert!(matches!(create_err, OnyxError::Cancelled));
        assert!(!archive_path.exists());

        // Create valid archive, then test cancelled list & extract
        create_archive(
            vec![src],
            archive_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let list_err = list_archive_entries(archive_path.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert!(matches!(list_err, OnyxError::Cancelled));

        let extract_err = extract_archive(
            archive_path,
            temp.path().join("cancel_out"),
            ConflictPolicy::Overwrite,
            None,
            cancelled,
        )
        .await
        .unwrap_err();
        assert!(matches!(extract_err, OnyxError::Cancelled));

        // Corrupt gzip stream
        let corrupt_path = temp.path().join("corrupt.tar.gz");
        fs::write(&corrupt_path, b"not a valid gzip stream at all").unwrap();
        let corrupt_list = list_archive_entries(corrupt_path.clone(), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(corrupt_list, OnyxError::OperationFailed { .. }));
        let corrupt_extract = extract_archive(
            corrupt_path,
            temp.path().join("corrupt_out"),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(corrupt_extract, OnyxError::OperationFailed { .. }));
    }

    fn write_test_7z(
        path: &Path,
        entries: Vec<(sevenz_rust2::ArchiveEntry, Option<Vec<u8>>)>,
        encrypt_password: Option<(&str, bool)>,
    ) {
        let mut writer = sevenz_rust2::ArchiveWriter::create(path).unwrap();
        if let Some((pw, encrypt_header)) = encrypt_password {
            writer.set_encrypt_header(encrypt_header);
            writer.set_content_methods(vec![
                sevenz_rust2::EncoderConfiguration::from(
                    sevenz_rust2::encoder_options::AesEncoderOptions::new(Password::new(pw)),
                ),
                sevenz_rust2::EncoderConfiguration::new(sevenz_rust2::EncoderMethod::LZMA2),
            ]);
        }
        for (entry, data) in entries {
            let reader = data.map(std::io::Cursor::new);
            writer.push_archive_entry(entry, reader).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn archive_format_detection_recognizes_7z() {
        assert_eq!(
            ArchiveFormat::from_path(Path::new("archive.7z")),
            Some(ArchiveFormat::SevenZ)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("ARCHIVE.7Z")),
            Some(ArchiveFormat::SevenZ)
        );
        assert!(is_supported_archive_path(Path::new("backup.7z")));
        assert!(is_supported_archive_path(Path::new("BACKUP.7Z")));
    }

    #[tokio::test]
    async fn sevenz_roundtrip_list_and_extract_preserves_dirs_files_and_timestamps() {
        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("bundle.7z");

        let mtime_secs = 1_700_000_000u64;
        let nt_mtime =
            sevenz_rust2::NtTime::try_from(UNIX_EPOCH + std::time::Duration::from_secs(mtime_secs))
                .unwrap();

        let dir_entry = sevenz_rust2::ArchiveEntry::new_directory("nested/sub");
        let mut file_entry = sevenz_rust2::ArchiveEntry::new_file("nested/sub/hello.txt");
        file_entry.has_last_modified_date = true;
        file_entry.last_modified_date = nt_mtime;
        let empty_file = sevenz_rust2::ArchiveEntry::new_file("empty.txt");
        let root_file = sevenz_rust2::ArchiveEntry::new_file("top.bin");

        write_test_7z(
            &archive_path,
            vec![
                (dir_entry, None),
                (file_entry, Some(b"hello 7z world".to_vec())),
                (empty_file, Some(Vec::new())),
                (root_file, Some(vec![1u8, 2, 3, 4])),
            ],
            None,
        );

        let listed = list_archive_entries(archive_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(listed.len(), 4);

        let hello_entry = listed
            .iter()
            .find(|e| e.relative_path == Path::new("nested").join("sub").join("hello.txt"))
            .unwrap();
        assert!(!hello_entry.is_dir);
        assert_eq!(hello_entry.size, 14);
        assert_eq!(
            hello_entry.modified,
            DateTime::from_timestamp(mtime_secs as i64, 0)
        );

        let sub_entry = listed
            .iter()
            .find(|e| e.relative_path == Path::new("nested").join("sub"))
            .unwrap();
        assert!(sub_entry.is_dir);

        let dest_dir = temp.path().join("extracted");
        let report = extract_archive(
            archive_path,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(
            fs::read(dest_dir.join("nested").join("sub").join("hello.txt")).unwrap(),
            b"hello 7z world"
        );
        assert_eq!(fs::read(dest_dir.join("empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest_dir.join("top.bin")).unwrap(), &[1, 2, 3, 4]);
        assert!(matches!(
            report.undo_action,
            Some(UndoAction::RecycleCreatedCopies(_))
        ));
        assert!(
            report
                .succeeded
                .contains(&dest_dir.join("nested").join("sub").join("hello.txt"))
        );
        assert!(report.succeeded.contains(&dest_dir.join("top.bin")));
    }

    #[tokio::test]
    async fn sevenz_magic_byte_sniffing_works_with_nonstandard_extension() {
        let temp = TempDir::new().unwrap();
        let raw_7z = temp.path().join("orig.7z");
        let disguised = temp.path().join("disguised.bin");

        write_test_7z(
            &raw_7z,
            vec![(
                sevenz_rust2::ArchiveEntry::new_file("payload.txt"),
                Some(b"magic-sniffed".to_vec()),
            )],
            None,
        );
        fs::rename(&raw_7z, &disguised).unwrap();

        let entries = list_archive_entries(disguised.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "payload.txt");

        let dest = temp.path().join("out");
        extract_archive(
            disguised,
            dest.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read(dest.join("payload.txt")).unwrap(),
            b"magic-sniffed"
        );
    }

    #[tokio::test]
    async fn sevenz_rejects_zip_slip_drive_paths_dos_names_and_symlinks_before_writing() {
        let temp = TempDir::new().unwrap();

        let hostile_cases = [
            "../evil.txt",
            "sub/../../escape.txt",
            r"C:\evil.txt",
            "CON",
            "nested/NUL.txt",
        ];

        for (idx, bad_name) in hostile_cases.iter().enumerate() {
            let archive_path = temp.path().join(format!("hostile_{idx}.7z"));
            write_test_7z(
                &archive_path,
                vec![
                    (
                        sevenz_rust2::ArchiveEntry::new_file("safe.txt"),
                        Some(b"should not be written".to_vec()),
                    ),
                    (
                        sevenz_rust2::ArchiveEntry::new_file(bad_name),
                        Some(b"bad".to_vec()),
                    ),
                ],
                None,
            );

            let list_err = list_archive_entries(archive_path.clone(), CancellationToken::new())
                .await
                .unwrap_err();
            assert!(
                matches!(list_err, OnyxError::InvalidPath { .. }),
                "Expected InvalidPath listing '{bad_name}', got: {list_err:?}"
            );

            let dest_dir = temp.path().join(format!("out_{idx}"));
            let extract_err = extract_archive(
                archive_path,
                dest_dir.clone(),
                ConflictPolicy::Overwrite,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(extract_err, OnyxError::InvalidPath { .. }),
                "Expected InvalidPath extracting '{bad_name}', got: {extract_err:?}"
            );
            assert_eq!(
                fs::read_dir(&dest_dir).unwrap().count(),
                0,
                "Pre-flight rejection for '{bad_name}' must leave dest_dir empty"
            );
        }

        // Symlink/reparse attribute rejections (Windows 0x0400 and POSIX 0o120000)
        for (idx, attrs) in [0x0400u32, 0x20 | 0x8000 | (0o120_777 << 16)]
            .into_iter()
            .enumerate()
        {
            let archive_path = temp.path().join(format!("symlink_{idx}.7z"));
            let mut entry = sevenz_rust2::ArchiveEntry::new_file("link");
            entry.has_windows_attributes = true;
            entry.windows_attributes = attrs;
            write_test_7z(&archive_path, vec![(entry, Some(b"target".to_vec()))], None);

            let list_err = list_archive_entries(archive_path.clone(), CancellationToken::new())
                .await
                .unwrap_err();
            assert!(matches!(list_err, OnyxError::InvalidPath { .. }));

            let dest_dir = temp.path().join(format!("sym_out_{idx}"));
            let extract_err = extract_archive(
                archive_path,
                dest_dir.clone(),
                ConflictPolicy::Overwrite,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
            assert!(matches!(extract_err, OnyxError::InvalidPath { .. }));
            assert_eq!(fs::read_dir(&dest_dir).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn sevenz_respects_all_conflict_policies() {
        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("conflict.7z");
        write_test_7z(
            &archive_path,
            vec![
                (
                    sevenz_rust2::ArchiveEntry::new_file("note.txt"),
                    Some(b"from-7z".to_vec()),
                ),
                (
                    sevenz_rust2::ArchiveEntry::new_file("extra.txt"),
                    Some(b"second-file".to_vec()),
                ),
            ],
            None,
        );

        let dest_dir = temp.path().join("out");
        fs::create_dir_all(&dest_dir).unwrap();
        let existing = dest_dir.join("note.txt");
        fs::write(&existing, b"existing").unwrap();

        // Skip
        let skip_rep = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Skip,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(skip_rep.skipped, vec![existing.clone()]);
        assert_eq!(fs::read(&existing).unwrap(), b"existing");
        assert_eq!(
            fs::read(dest_dir.join("extra.txt")).unwrap(),
            b"second-file"
        );
        fs::remove_file(dest_dir.join("extra.txt")).unwrap();

        // AutoRename
        let rename_rep = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::AutoRename,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let renamed = dest_dir.join("note (2).txt");
        assert_eq!(fs::read(&renamed).unwrap(), b"from-7z");
        assert!(rename_rep.succeeded.contains(&renamed));
        assert_eq!(fs::read(&existing).unwrap(), b"existing");
        fs::remove_file(&renamed).unwrap();
        fs::remove_file(dest_dir.join("extra.txt")).unwrap();

        // Fail
        let fail_res = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(fail_res, Err(OnyxError::AlreadyExists { .. })));

        // Cancel
        let cancel_res = extract_archive(
            archive_path.clone(),
            dest_dir.clone(),
            ConflictPolicy::Cancel,
            None,
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(cancel_res, Err(OnyxError::Cancelled)));

        // Overwrite
        let overwrite_rep = extract_archive(
            archive_path,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(overwrite_rep.succeeded.contains(&existing));
        assert_eq!(fs::read(&existing).unwrap(), b"from-7z");
        assert_eq!(
            fs::read(dest_dir.join("extra.txt")).unwrap(),
            b"second-file"
        );
    }

    #[tokio::test]
    async fn sevenz_enforces_max_entries_byte_limit_and_compression_ratio_guards() {
        let temp = TempDir::new().unwrap();

        // max_entries guard
        let many_path = temp.path().join("many.7z");
        write_test_7z(
            &many_path,
            vec![
                (
                    sevenz_rust2::ArchiveEntry::new_file("a.txt"),
                    Some(b"a".to_vec()),
                ),
                (
                    sevenz_rust2::ArchiveEntry::new_file("b.txt"),
                    Some(b"b".to_vec()),
                ),
                (
                    sevenz_rust2::ArchiveEntry::new_file("c.txt"),
                    Some(b"c".to_vec()),
                ),
            ],
            None,
        );
        let entry_limits = ArchiveLimits {
            max_entries: 2,
            ..ArchiveLimits::default()
        };
        assert!(matches!(
            list_archive_entries_with_limits(
                many_path.clone(),
                entry_limits,
                CancellationToken::new()
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        let many_out = temp.path().join("many_out");
        assert!(matches!(
            extract_archive_with_limits(
                many_path,
                many_out.clone(),
                ConflictPolicy::Overwrite,
                entry_limits,
                None,
                CancellationToken::new(),
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        assert!(!many_out.exists());

        // max_total_uncompressed_bytes guard
        let sized_path = temp.path().join("sized.7z");
        write_test_7z(
            &sized_path,
            vec![(
                sevenz_rust2::ArchiveEntry::new_file("big.bin"),
                Some(vec![42u8; 4096]),
            )],
            None,
        );
        let byte_limits = ArchiveLimits {
            max_total_uncompressed_bytes: 1024,
            ..ArchiveLimits::default()
        };
        assert!(matches!(
            list_archive_entries_with_limits(
                sized_path.clone(),
                byte_limits,
                CancellationToken::new()
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        let sized_out = temp.path().join("sized_out");
        assert!(matches!(
            extract_archive_with_limits(
                sized_path,
                sized_out.clone(),
                ConflictPolicy::Overwrite,
                byte_limits,
                None,
                CancellationToken::new(),
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        assert_eq!(fs::read_dir(&sized_out).unwrap().count(), 0);

        // Compression-ratio bomb guard (2 MiB of zeros compresses > 1000:1)
        let bomb_path = temp.path().join("bomb.7z");
        write_test_7z(
            &bomb_path,
            vec![(
                sevenz_rust2::ArchiveEntry::new_file("zeros.bin"),
                Some(vec![0u8; 2 * 1024 * 1024]),
            )],
            None,
        );
        assert!(matches!(
            list_archive_entries_with_limits(
                bomb_path.clone(),
                ArchiveLimits::default(),
                CancellationToken::new(),
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        let bomb_out = temp.path().join("bomb_out");
        assert!(matches!(
            extract_archive_with_limits(
                bomb_path,
                bomb_out.clone(),
                ConflictPolicy::Overwrite,
                ArchiveLimits::default(),
                None,
                CancellationToken::new(),
            )
            .await,
            Err(OnyxError::OperationFailed { .. })
        ));
        assert_eq!(fs::read_dir(&bomb_out).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn sevenz_cancellation_cleans_up_temp_files() {
        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("large.7z");
        // Multi-file, multi-chunk incompressible payload (> ARCHIVE_CHUNK_BYTES = 256 KiB per file)
        // stored with COPY for fast deterministic test execution.
        let chunk: Vec<u8> = (0..(512 * 1024)).map(|i| (i % 251) as u8).collect();
        {
            let mut writer = sevenz_rust2::ArchiveWriter::create(&archive_path).unwrap();
            writer.set_content_methods(vec![sevenz_rust2::EncoderConfiguration::new(
                sevenz_rust2::EncoderMethod::COPY,
            )]);
            for idx in 0..8 {
                let entry = sevenz_rust2::ArchiveEntry::new_file(&format!("part_{idx}.bin"));
                writer
                    .push_archive_entry(entry, Some(std::io::Cursor::new(chunk.clone())))
                    .unwrap();
            }
            writer.finish().unwrap();
        }

        let pre_cancel = CancellationToken::new();
        pre_cancel.cancel();
        assert!(matches!(
            list_archive_entries(archive_path.clone(), pre_cancel.clone()).await,
            Err(OnyxError::Cancelled)
        ));
        assert!(matches!(
            extract_archive(
                archive_path.clone(),
                temp.path().join("pre_cancel_out"),
                ConflictPolicy::Overwrite,
                None,
                pre_cancel,
            )
            .await,
            Err(OnyxError::Cancelled)
        ));

        // Mid-stream cancellation on first progress chunk from a parallel OS thread.
        let mid_cancel = CancellationToken::new();
        let cancel_clone = mid_cancel.clone();
        let (tx, mut rx) = mpsc::channel::<OperationProgress>(16);
        let watcher = std::thread::spawn(move || {
            while let Some(snap) = rx.blocking_recv() {
                if !snap.finished {
                    cancel_clone.cancel();
                    break;
                }
            }
        });

        let dest_dir = temp.path().join("mid_cancel_out");
        let res = extract_archive(
            archive_path,
            dest_dir.clone(),
            ConflictPolicy::Overwrite,
            Some(tx),
            mid_cancel,
        )
        .await;
        watcher.join().unwrap();
        assert!(
            matches!(res, Err(OnyxError::Cancelled)),
            "Expected Err(Cancelled), got: {res:?}"
        );

        for entry in fs::read_dir(&dest_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".onyx_extract_tmp_"),
                "Found leftover temp file after cancellation: {name}"
            );
        }
        assert!(!dest_dir.join("part_7.bin").exists());
    }

    #[tokio::test]
    async fn sevenz_rejects_encrypted_archives() {
        let temp = TempDir::new().unwrap();

        // Encrypted header .7z
        let enc_header_path = temp.path().join("enc_header.7z");
        write_test_7z(
            &enc_header_path,
            vec![(
                sevenz_rust2::ArchiveEntry::new_file("secret.txt"),
                Some(b"top secret".to_vec()),
            )],
            Some(("hunter2", true)),
        );

        let list_err = list_archive_entries(enc_header_path.clone(), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(
                list_err,
                OnyxError::OperationFailed { ref message }
                    if message.contains("Password-protected .7z archives are not supported")
            ),
            "Unexpected error: {list_err:?}"
        );
        let extract_err = extract_archive(
            enc_header_path,
            temp.path().join("enc_header_out"),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            extract_err,
            OnyxError::OperationFailed { ref message }
                if message.contains("Password-protected .7z archives are not supported")
        ));

        // Content-encrypted (unencrypted header) .7z
        let enc_content_path = temp.path().join("enc_content.7z");
        write_test_7z(
            &enc_content_path,
            vec![(
                sevenz_rust2::ArchiveEntry::new_file("secret.txt"),
                Some(b"top secret".to_vec()),
            )],
            Some(("hunter2", false)),
        );
        let enc_content_out = temp.path().join("enc_content_out");
        let extract_content_err = extract_archive(
            enc_content_path,
            enc_content_out.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            extract_content_err,
            OnyxError::OperationFailed { ref message }
                if message.contains("Password-protected .7z archives are not supported")
        ));
        assert_eq!(fs::read_dir(&enc_content_out).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn sevenz_encrypted_archive_lists_and_extracts_with_password() {
        let temp = TempDir::new().unwrap();

        for (name, encrypt_header) in [("enc_header.7z", true), ("enc_content.7z", false)] {
            let path = temp.path().join(name);
            write_test_7z(
                &path,
                vec![(
                    sevenz_rust2::ArchiveEntry::new_file("secret.txt"),
                    Some(b"secret payload".to_vec()),
                )],
                Some(("secret123", encrypt_header)),
            );

            let entries = list_archive_entries_with_password(
                path.clone(),
                Some("secret123".to_string()),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert!(entries.iter().any(|e| e.name == "secret.txt"));

            let wrong_out = temp.path().join(format!("{name}_wrong"));
            let err = extract_archive_with_password(
                path.clone(),
                wrong_out,
                ConflictPolicy::Overwrite,
                Some("wrong".to_string()),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("Incorrect password"));

            let ok_out = temp.path().join(format!("{name}_ok"));
            extract_archive_with_password(
                path,
                ok_out.clone(),
                ConflictPolicy::Overwrite,
                Some("secret123".to_string()),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(
                fs::read_to_string(ok_out.join("secret.txt")).unwrap(),
                "secret payload"
            );
        }
    }

    #[tokio::test]
    async fn create_archive_7z_roundtrip_list_extract_and_cancel() {
        let temp = TempDir::new().unwrap();
        let src_dir = temp.path().join("src_7z");
        let sub_dir = src_dir.join("nested").join("deep");
        fs::create_dir_all(&sub_dir).unwrap();

        let utf8_file = sub_dir.join("grüße.txt");
        let empty_file = src_dir.join("empty.txt");
        let bin_file = temp.path().join("payload.bin");
        let bin_bytes: Vec<u8> = (0u8..=255).cycle().take(8192).collect();

        fs::write(&utf8_file, "Hallo 7z Welt! €").unwrap();
        fs::write(&empty_file, b"").unwrap();
        fs::write(&bin_file, &bin_bytes).unwrap();

        let dest_7z = temp.path().join("packed.7z");
        let (tx, mut rx) = mpsc::channel(32);
        let report = create_archive(
            vec![src_dir, bin_file],
            dest_7z.clone(),
            Some(tx),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.succeeded, vec![dest_7z.clone()]);
        assert!(dest_7z.exists());

        let mut saw_progress = false;
        while let Ok(p) = rx.try_recv() {
            if p.kind == OperationKind::CreateArchive {
                saw_progress = true;
            }
        }
        assert!(saw_progress);

        let listed = list_archive_entries(dest_7z.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(listed.iter().any(|e| {
            e.relative_path
                == Path::new("src_7z")
                    .join("nested")
                    .join("deep")
                    .join("grüße.txt")
                && !e.is_dir
        }));
        assert!(
            listed
                .iter()
                .any(|e| e.relative_path == Path::new("src_7z").join("empty.txt") && e.size == 0)
        );
        assert!(
            listed
                .iter()
                .any(|e| e.relative_path == Path::new("payload.bin") && e.size == 8192)
        );

        let extracted = temp.path().join("out_7z");
        extract_archive(
            dest_7z,
            extracted.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(extracted.join("src_7z/nested/deep/grüße.txt")).unwrap(),
            "Hallo 7z Welt! €"
        );
        assert_eq!(fs::read(extracted.join("src_7z/empty.txt")).unwrap(), b"");
        assert_eq!(fs::read(extracted.join("payload.bin")).unwrap(), bin_bytes);

        // Cancelled creation removes partial temp files and leaves no destination file.
        let cancelled_7z = temp.path().join("cancelled.7z");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let cancel_err = create_archive(
            vec![temp.path().join("src_7z")],
            cancelled_7z.clone(),
            None,
            cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(cancel_err, OnyxError::Cancelled));
        assert!(!cancelled_7z.exists());
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn push_rar5_vint(buf: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn push_rar5_block(archive: &mut Vec<u8>, body: &[u8], data: &[u8]) {
        let mut sized_body = Vec::new();
        push_rar5_vint(&mut sized_body, body.len() as u64);
        sized_body.extend_from_slice(body);
        let crc = crc32_ieee(&sized_body);
        archive.extend_from_slice(&crc.to_le_bytes());
        archive.extend_from_slice(&sized_body);
        archive.extend_from_slice(data);
    }

    /// Builds a valid uncompressed (Store) RAR5 archive in pure Rust for test verification.
    fn build_minimal_rar5_stored_archive(entries: &[(&str, bool, &[u8])]) -> Vec<u8> {
        let mut out = vec![0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x01, 0x00];

        // Main archive header (type = 1, flags = 0, archive_flags = 0).
        let mut main_body = Vec::new();
        push_rar5_vint(&mut main_body, 1);
        push_rar5_vint(&mut main_body, 0);
        push_rar5_vint(&mut main_body, 0);
        push_rar5_block(&mut out, &main_body, &[]);

        for &(name, is_dir, payload) in entries {
            let mut body = Vec::new();
            push_rar5_vint(&mut body, 2); // File header
            if is_dir {
                push_rar5_vint(&mut body, 0); // header flags: no data area
                push_rar5_vint(&mut body, 0x0001); // directory flag
                push_rar5_vint(&mut body, 0); // unpacked size
                push_rar5_vint(&mut body, 0x10); // FILE_ATTRIBUTE_DIRECTORY
            } else {
                push_rar5_vint(&mut body, 0x0002); // data area present
                push_rar5_vint(&mut body, payload.len() as u64); // data size
                push_rar5_vint(&mut body, 0x0004); // file flags: CRC32 present
                push_rar5_vint(&mut body, payload.len() as u64); // unpacked size
                push_rar5_vint(&mut body, 0x20); // FILE_ATTRIBUTE_ARCHIVE
                body.extend_from_slice(&crc32_ieee(payload).to_le_bytes());
            }
            push_rar5_vint(&mut body, 0); // compression info: Store, v0
            push_rar5_vint(&mut body, 0); // Host OS: Windows
            let name_bytes = name.as_bytes();
            push_rar5_vint(&mut body, name_bytes.len() as u64);
            body.extend_from_slice(name_bytes);
            push_rar5_block(&mut out, &body, if is_dir { &[] } else { payload });
        }

        // End of archive header (type = 5, flags = 0, end_flags = 0).
        let mut end_body = Vec::new();
        push_rar5_vint(&mut end_body, 5);
        push_rar5_vint(&mut end_body, 0);
        push_rar5_vint(&mut end_body, 0);
        push_rar5_block(&mut out, &end_body, &[]);

        out
    }

    #[test]
    fn rar_bsdtar_parser_handles_locale_dates_spaces_and_rejects_links() {
        let dir_line =
            parse_bsdtar_verbose_line("drwxrwxrwx  0 0      0           0 Dez 03 00:07 sub dir/")
                .unwrap()
                .unwrap();
        assert!(dir_line.is_dir);
        assert_eq!(dir_line.size, 0);
        assert_eq!(dir_line.raw_name, "sub dir/");

        let file_line = parse_bsdtar_verbose_line(
            "-rw-rw-rw-  0 0      0          42 Dec 03  2025 my folder/hello world.txt",
        )
        .unwrap()
        .unwrap();
        assert!(!file_line.is_dir);
        assert_eq!(file_line.size, 42);
        assert_eq!(file_line.raw_name, "my folder/hello world.txt");

        assert!(
            parse_bsdtar_verbose_line("lrwxrwxrwx 0 0 0 0 Dez 03 00:07 link -> ../etc").is_err()
        );
        assert!(
            parse_bsdtar_verbose_line("hrw-rw-rw- 0 0 0 0 Dez 03 00:07 h link to /etc").is_err()
        );
    }

    #[tokio::test]
    async fn rar_format_list_extract_magic_sniffing_and_zip_slip_guards() {
        let temp = tempfile::TempDir::new().unwrap();
        assert_eq!(
            ArchiveFormat::from_path(Path::new("bundle.RAR")),
            Some(ArchiveFormat::Rar)
        );
        assert!(is_supported_archive_path(Path::new("bundle.rar")));

        let rar_bytes = build_minimal_rar5_stored_archive(&[
            ("docs", true, b""),
            ("docs/readme.txt", false, b"Hello RAR5 Onyx!"),
            ("top.bin", false, b"12345678"),
        ]);
        let rar_path = temp.path().join("sample.rar");
        fs::write(&rar_path, &rar_bytes).unwrap();

        // Also test magic-byte sniffing with non-archive extension.
        let spoof_path = temp.path().join("sample.dat");
        fs::write(&spoof_path, &rar_bytes).unwrap();
        assert_eq!(
            open_archive_file(&spoof_path).unwrap().1,
            ArchiveFormat::Rar
        );

        let entries = list_archive_entries(rar_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            entries.iter().any(|e| !e.is_dir
                && e.relative_path == Path::new("docs/readme.txt")
                && e.size == 16)
        );
        assert!(
            entries
                .iter()
                .any(|e| !e.is_dir && e.relative_path == Path::new("top.bin") && e.size == 8)
        );

        let out_dir = temp.path().join("rar_out");
        let report = extract_archive(
            rar_path.clone(),
            out_dir.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(out_dir.join("docs/readme.txt")).unwrap(),
            "Hello RAR5 Onyx!"
        );
        assert_eq!(fs::read(out_dir.join("top.bin")).unwrap(), b"12345678");
        assert!(report.undo_action.is_some());

        // Traversal attempt inside RAR5 must be blocked before touching destination.
        let evil_rar = temp.path().join("evil.rar");
        fs::write(
            &evil_rar,
            build_minimal_rar5_stored_archive(&[("../escape.txt", false, b"bad")]),
        )
        .unwrap();
        let evil_out = temp.path().join("evil_out");
        let err = extract_archive(
            evil_rar,
            evil_out.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, OnyxError::InvalidPath { .. }));
        assert!(!temp.path().join("escape.txt").exists());
    }

    #[tokio::test]
    async fn virtual_folder_projection_selective_copy_out_and_temp_extract_work_across_formats() {
        let temp = tempfile::TempDir::new().unwrap();
        let src_root = temp.path().join("src");
        fs::create_dir_all(src_root.join("sub/nested")).unwrap();
        fs::write(src_root.join("root.txt"), "root body").unwrap();
        fs::write(src_root.join("sub/nested/deep.txt"), "deep body").unwrap();

        // Build both .zip and .rar fixtures.
        let zip_path = temp.path().join("proj.zip");
        create_archive(
            vec![src_root.clone()],
            zip_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let rar_path = temp.path().join("proj.rar");
        fs::write(
            &rar_path,
            build_minimal_rar5_stored_archive(&[
                ("sub/nested/deep.txt", false, b"deep rar"),
                ("root.txt", false, b"root rar"),
            ]),
        )
        .unwrap();

        // Virtual folder projection synthesizes implicit `sub` folder for RAR without explicit dir entry.
        let rar_entries = list_archive_entries(rar_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        let root_children = list_archive_folder_entries(&rar_path, "", &rar_entries);
        assert!(root_children.iter().any(|e| e.name == "sub" && e.is_dir()));
        assert!(
            root_children
                .iter()
                .any(|e| e.name == "root.txt" && !e.is_dir())
        );

        let nested_children = list_archive_folder_entries(&rar_path, "sub/nested", &rar_entries);
        assert_eq!(nested_children.len(), 1);
        assert_eq!(nested_children[0].name, "deep.txt");
        assert_eq!(
            nested_children[0].path,
            ArchiveVirtualPath::new(rar_path.clone(), "sub/nested/deep.txt").to_path_buf()
        );

        // Selective copy-out from ZIP (single nested file + folder).
        let copy_out_zip = temp.path().join("copy_zip");
        extract_archive_members(
            zip_path.clone(),
            vec!["src/sub/nested/deep.txt".to_string()],
            copy_out_zip.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(copy_out_zip.join("deep.txt")).unwrap(),
            "deep body"
        );
        assert!(!copy_out_zip.join("root.txt").exists());

        // Selective copy-out from RAR (rebased nested folder).
        let copy_out_rar = temp.path().join("copy_rar");
        extract_archive_members(
            rar_path.clone(),
            vec!["sub/nested".to_string()],
            copy_out_rar.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(copy_out_rar.join("nested/deep.txt")).unwrap(),
            "deep rar"
        );
        assert!(!copy_out_rar.join("root.txt").exists());

        // Single-file temp extraction caches cleanly for Quick Look / Open.
        let temp_cache = temp.path().join("temp_cache");
        let temp_file = extract_archive_member_to_temp(
            rar_path,
            "sub/nested/deep.txt".to_string(),
            temp_cache,
            1024 * 1024,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(fs::read_to_string(&temp_file).unwrap(), "deep rar");
    }

    fn stored_rar_member(name: &str) -> (ArchiveEntry, String, PathBuf) {
        (
            ArchiveEntry {
                name: name.to_string(),
                relative_path: PathBuf::from(name),
                size: 8,
                compressed_size: 8,
                is_dir: false,
                modified: None,
            },
            name.to_string(),
            PathBuf::from(name),
        )
    }

    #[test]
    fn bsdtar_selection_batches_keep_small_selections_in_one_run() {
        let mut entries = vec![stored_rar_member("docs/readme.txt")];
        entries.push((
            ArchiveEntry {
                name: "docs".to_string(),
                relative_path: PathBuf::from("docs"),
                size: 0,
                compressed_size: 0,
                is_dir: true,
                modified: None,
            },
            "docs".to_string(),
            PathBuf::from("docs"),
        ));
        entries.push(stored_rar_member("glob[1]*.txt"));

        let batches = bsdtar_selection_batches(&entries);
        assert_eq!(batches.len(), 1);
        assert_eq!(
            batches[0],
            vec![
                OsString::from("docs/readme.txt"),
                // A directory keeps a trailing slash so bsdtar takes its whole subtree.
                OsString::from("docs/"),
                // bsdtar's own wildcards are escaped so the literal member matches.
                OsString::from("glob\\[1\\]\\*.txt"),
            ]
        );
    }

    #[test]
    fn bsdtar_selection_batches_split_large_selections_without_losing_members() {
        let entries: Vec<(ArchiveEntry, String, PathBuf)> = (0..5_000)
            .map(|idx| stored_rar_member(&format!("bulk/member_{idx:05}.bin")))
            .collect();

        let batches = bsdtar_selection_batches(&entries);
        assert!(
            batches.len() > 1,
            "a selection larger than one command line must be split"
        );
        assert!(batches.iter().all(|batch| !batch.is_empty()));
        for batch in &batches {
            let bytes: usize = batch.iter().map(|pattern| pattern.len() + 3).sum();
            assert!(
                bytes <= BSDTAR_SELECTION_ARG_BUDGET,
                "batch of {bytes} bytes exceeds the command-line budget"
            );
        }

        let mut patterns: Vec<&OsString> = batches.iter().flatten().collect();
        let total = patterns.len();
        patterns.sort();
        patterns.dedup();
        assert_eq!(total, entries.len());
        assert_eq!(
            patterns.len(),
            entries.len(),
            "batching must not drop or repeat a member"
        );
    }

    #[tokio::test]
    async fn rar_selective_extract_above_64_members_stays_selective() {
        // Enough members that their patterns no longer fit one Windows command line, so the
        // extraction has to run as several bsdtar invocations instead of staging everything.
        const MEMBERS: usize = 1_120;
        const SELECTED: usize = 1_100;
        let temp = TempDir::new().unwrap();

        let members: Vec<(String, bool, Vec<u8>)> = (0..MEMBERS)
            .map(|idx| {
                (
                    format!("bulk/member_{idx:04}.bin"),
                    false,
                    format!("payload-{idx:04}").into_bytes(),
                )
            })
            .collect();
        let fixture: Vec<(&str, bool, &[u8])> = members
            .iter()
            .map(|(name, is_dir, body)| (name.as_str(), *is_dir, body.as_slice()))
            .collect();
        let rar_path = temp.path().join("bulk.rar");
        fs::write(&rar_path, build_minimal_rar5_stored_archive(&fixture)).unwrap();

        let selected: Vec<String> = (0..SELECTED)
            .map(|idx| format!("bulk/member_{idx:04}.bin"))
            .collect();
        let out_dir = temp.path().join("bulk_out");
        extract_archive_members(
            rar_path,
            selected,
            out_dir.clone(),
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        for idx in 0..SELECTED {
            let name = format!("member_{idx:04}.bin");
            assert_eq!(
                fs::read_to_string(out_dir.join(&name)).unwrap(),
                format!("payload-{idx:04}"),
                "selected member {name} must be extracted"
            );
        }
        for idx in SELECTED..MEMBERS {
            let name = format!("member_{idx:04}.bin");
            assert!(
                !out_dir.join(&name).exists(),
                "unselected member {name} must stay inside the archive"
            );
        }
        // The staging folder lives next to the destination and is gone once extraction ends.
        assert!(
            fs::read_dir(&out_dir).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".onyx_")),
            "staging folder must be cleaned up"
        );
    }

    #[test]
    fn archive_preview_temp_cleanup_removes_every_cache_entry() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("onyx-archive-preview");
        let cached = root.join("0123456789abcdef");
        fs::create_dir_all(&cached).unwrap();
        fs::write(cached.join("member.txt"), b"cached member").unwrap();
        fs::write(root.join("stray.bin"), b"stray").unwrap();

        assert!(cleanup_archive_preview_temp_root(&root).unwrap());
        assert!(!root.exists());
        // A folder that is already gone counts as clean, so start/exit cleanup is idempotent.
        assert!(cleanup_archive_preview_temp_root(&root).unwrap());
        assert!(archive_preview_temp_root().ends_with("onyx-archive-preview"));
    }

    #[tokio::test]
    async fn zip_case_duplicate_entries_with_many_files_honor_conflict_policies() {
        let temp = TempDir::new().unwrap();
        let zip_path = temp.path().join("case_dups.zip");

        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file("sub/Foo.txt", opts).unwrap();
            zip.write_all(b"first-payload").unwrap();
            for i in 0..32 {
                zip.start_file(format!("sub/extra_{i:02}.txt"), opts)
                    .unwrap();
                zip.write_all(format!("extra-{i}").as_bytes()).unwrap();
            }
            zip.start_file("sub/foo.txt", opts).unwrap();
            zip.write_all(b"second-payload").unwrap();
            zip.finish().unwrap();
        }

        // 1. Skip: keeps the first entry's contents and records the duplicate in `skipped`.
        let skip_dest = temp.path().join("out_skip");
        let skip_rep = extract_archive(
            zip_path.clone(),
            skip_dest.clone(),
            ConflictPolicy::Skip,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(skip_dest.join("sub").join("Foo.txt")).unwrap(),
            "first-payload"
        );
        assert_eq!(skip_rep.skipped.len(), 1);

        // 2. Overwrite: runs safely without parallel race; second payload wins.
        let overwrite_dest = temp.path().join("out_overwrite");
        let overwrite_rep = extract_archive(
            zip_path.clone(),
            overwrite_dest.clone(),
            ConflictPolicy::Overwrite,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(overwrite_dest.join("sub").join("Foo.txt")).unwrap(),
            "second-payload"
        );
        assert!(matches!(
            overwrite_rep.undo_action,
            Some(UndoAction::RecycleCreatedCopies(ref paths)) if !paths.is_empty()
        ));

        // 3. AutoRename: preserves both files cleanly.
        let rename_dest = temp.path().join("out_autorename");
        extract_archive(
            zip_path.clone(),
            rename_dest.clone(),
            ConflictPolicy::AutoRename,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(rename_dest.join("sub").join("Foo.txt")).unwrap(),
            "first-payload"
        );
        assert_eq!(
            fs::read_to_string(rename_dest.join("sub").join("foo (2).txt")).unwrap(),
            "second-payload"
        );

        // 4. Fail: rejects intra-archive case-duplicate collision.
        let fail_dest = temp.path().join("out_fail");
        let fail_err = extract_archive(
            zip_path,
            fail_dest,
            ConflictPolicy::Fail,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(fail_err, OnyxError::AlreadyExists { .. }));
    }

    #[tokio::test]
    async fn extract_archive_member_to_temp_allows_small_member_from_large_archive() {
        let temp = TempDir::new().unwrap();
        // Deterministic pseudo-random incompressible payload (64 KiB) so ratio stays ~1:1.
        let mut big_payload = vec![0u8; 64 * 1024];
        let mut state: u32 = 0x1234_5678;
        for byte in &mut big_payload {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        let small_payload = vec![b'k'; 1024];
        let max_bytes = 4096u64;

        // 1. ZIP
        let zip_path = temp.path().join("mixed.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file("big.bin", opts).unwrap();
            zip.write_all(&big_payload).unwrap();
            zip.start_file("nested/small.txt", opts).unwrap();
            zip.write_all(&small_payload).unwrap();
            zip.finish().unwrap();
        }
        let zip_preview = extract_archive_member_to_temp(
            zip_path.clone(),
            "nested/small.txt".to_string(),
            temp.path().join("cache_zip"),
            max_bytes,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&zip_preview).unwrap(), small_payload);
        assert!(
            extract_archive_member_to_temp(
                zip_path,
                "big.bin".to_string(),
                temp.path().join("cache_zip_fail"),
                max_bytes,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );

        // 2. TAR.GZ
        let tgz_path = temp.path().join("mixed.tar.gz");
        {
            let file = File::create(&tgz_path).unwrap();
            let enc = GzEncoder::new(file, Compression::default());
            let mut tar_builder = tar::Builder::new(enc);
            let mut h_big = tar::Header::new_gnu();
            h_big.set_size(big_payload.len() as u64);
            h_big.set_mode(0o644);
            h_big.set_cksum();
            tar_builder
                .append_data(&mut h_big, "big.bin", &big_payload[..])
                .unwrap();

            let mut h_small = tar::Header::new_gnu();
            h_small.set_size(small_payload.len() as u64);
            h_small.set_mode(0o644);
            h_small.set_cksum();
            tar_builder
                .append_data(&mut h_small, "nested/small.txt", &small_payload[..])
                .unwrap();
            tar_builder.into_inner().unwrap().finish().unwrap();
        }
        let tgz_preview = extract_archive_member_to_temp(
            tgz_path.clone(),
            "nested/small.txt".to_string(),
            temp.path().join("cache_tgz"),
            max_bytes,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&tgz_preview).unwrap(), small_payload);
        assert!(
            extract_archive_member_to_temp(
                tgz_path,
                "big.bin".to_string(),
                temp.path().join("cache_tgz_fail"),
                max_bytes,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );

        // 3. 7Z (solid-style block with unselected big entry before small entry)
        let sevenz_path = temp.path().join("mixed.7z");
        write_test_7z(
            &sevenz_path,
            vec![
                (
                    sevenz_rust2::ArchiveEntry::new_file("big.bin"),
                    Some(big_payload),
                ),
                (
                    sevenz_rust2::ArchiveEntry::new_file("nested/small.txt"),
                    Some(small_payload.clone()),
                ),
            ],
            None,
        );
        let sz_preview = extract_archive_member_to_temp(
            sevenz_path.clone(),
            "nested/small.txt".to_string(),
            temp.path().join("cache_7z"),
            max_bytes,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&sz_preview).unwrap(), small_payload);
        assert!(
            extract_archive_member_to_temp(
                sevenz_path,
                "big.bin".to_string(),
                temp.path().join("cache_7z_fail"),
                max_bytes,
                CancellationToken::new(),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn add_to_zip_rejects_unsafe_target_dir_and_prevents_file_over_dir_corruption() {
        let temp = TempDir::new().unwrap();
        let zip_path = temp.path().join("edit.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.add_directory("docs/", opts).unwrap();
            zip.start_file("docs/old.txt", opts).unwrap();
            zip.write_all(b"old inside dir").unwrap();
            zip.add_directory(r"bsdir\", opts).unwrap();
            zip.finish().unwrap();
        }

        let payload = temp.path().join("docs");
        fs::write(&payload, b"file replacing dir").unwrap();

        // Reject unsafe `target_inner_dir` values (Zip-Slip / drive / reserved name).
        for bad_dir in ["../evil", "sub/../evil", "C:foo", "CON"] {
            let err = add_to_zip(
                zip_path.clone(),
                bad_dir.to_string(),
                vec![payload.clone()],
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, OnyxError::InvalidPath { .. }),
                "Expected InvalidPath for '{bad_dir}', got: {err:?}"
            );
        }

        // Adding a file named `docs` removes `docs/` AND its descendant `docs/old.txt`.
        add_to_zip(
            zip_path.clone(),
            String::new(),
            vec![payload],
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let entries = list_archive_entries(zip_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(!entries.iter().any(|e| {
            e.relative_path == Path::new("docs/old.txt")
                || (e.relative_path == Path::new("docs") && e.is_dir)
        }));
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("docs") && !e.is_dir)
        );

        // Renaming a backslash-terminated directory entry preserves its directory status.
        rename_in_zip(
            zip_path.clone(),
            "bsdir".to_string(),
            "renamed_dir".to_string(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let renamed_entries = list_archive_entries(zip_path, CancellationToken::new())
            .await
            .unwrap();
        assert!(
            renamed_entries
                .iter()
                .any(|e| e.relative_path == Path::new("renamed_dir") && e.is_dir)
        );
    }
}

fn normalize_zip_inner_path(raw: &str) -> String {
    raw.replace('\\', "/")
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn zip_cmp_key(norm: &str) -> String {
    #[cfg(windows)]
    {
        norm.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        norm.to_string()
    }
}

fn zip_entry_matches_target(entry_name: &str, target: &str) -> bool {
    let norm = normalize_zip_inner_path(entry_name);
    norm == target || norm.starts_with(&format!("{target}/"))
}

fn zip_sibling_temp_path(archive_path: &Path) -> OnyxResult<PathBuf> {
    let op_id = NEXT_ARCHIVE_OP_ID.fetch_add(1, Ordering::Relaxed);
    let parent = archive_path
        .parent()
        .ok_or_else(|| OnyxError::InvalidPath {
            message: format!(
                "Archive path '{}' has no parent directory",
                archive_path.display()
            ),
        })?;
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.zip".to_string());
    Ok(parent.join(format!(
        ".{name}.onyx.edit.{}.{op_id}.tmp",
        std::process::id()
    )))
}

fn ensure_zip_archive(archive_path: &Path) -> OnyxResult<()> {
    if ArchiveFormat::from_path(archive_path) != Some(ArchiveFormat::Zip) {
        return Err(OnyxError::OperationFailed {
            message: "In-place editing is currently supported for .zip archives only.".to_string(),
        });
    }
    Ok(())
}

/// Removes one or more members (files or folders) from an existing `.zip` archive atomically.
///
/// If cancelled or if any I/O error occurs, the original `.zip` remains completely untouched.
pub async fn remove_from_zip(
    archive_path: PathBuf,
    inner_paths: Vec<String>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    tokio::task::spawn_blocking(move || {
        remove_from_zip_blocking(&archive_path, &inner_paths, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("ZIP remove task join failed: {err}"),
    })?
}

fn remove_from_zip_blocking(
    archive_path: &Path,
    inner_paths: &[String],
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    ensure_zip_archive(archive_path)?;
    let targets: Vec<String> = inner_paths
        .iter()
        .map(|p| normalize_zip_inner_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if targets.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "No archive entries specified to remove".to_string(),
        });
    }

    let temp_path = zip_sibling_temp_path(archive_path)?;
    let write_res: OnyxResult<usize> = (|| {
        let src_file = File::open(archive_path)?;
        let mut reader = open_zip_from_file(src_file, archive_path)?;
        let dst_file = File::create(&temp_path)?;
        let mut writer = ZipWriter::new(dst_file);
        let mut removed = 0usize;

        for idx in 0..reader.len() {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let entry = reader
                .by_index_raw(idx)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Failed to read ZIP entry #{idx}: {err}"),
                })?;
            let is_removed = targets
                .iter()
                .any(|t| zip_entry_matches_target(entry.name(), t));
            if is_removed {
                removed += 1;
            } else {
                writer
                    .raw_copy_file(entry)
                    .map_err(|err| OnyxError::OperationFailed {
                        message: format!("Failed to copy ZIP entry: {err}"),
                    })?;
            }
        }
        if removed == 0 {
            return Err(OnyxError::OperationFailed {
                message: "None of the selected entries exist in the ZIP archive".to_string(),
            });
        }
        writer.finish().map_err(|err| OnyxError::OperationFailed {
            message: format!("Failed to finalize edited ZIP archive: {err}"),
        })?;
        drop(reader);
        Ok(removed)
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    replace_file_atomically(&temp_path, archive_path)?;
    Ok(OperationReport {
        succeeded: vec![archive_path.to_path_buf()],
        ..OperationReport::default()
    })
}

/// Renames a single file or folder inside an existing `.zip` archive atomically.
pub async fn rename_in_zip(
    archive_path: PathBuf,
    old_inner_path: String,
    new_name: String,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    tokio::task::spawn_blocking(move || {
        rename_in_zip_blocking(&archive_path, &old_inner_path, &new_name, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("ZIP rename task join failed: {err}"),
    })?
}

fn rename_in_zip_blocking(
    archive_path: &Path,
    old_inner_path: &str,
    new_name: &str,
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    ensure_zip_archive(archive_path)?;
    let trimmed_new = new_name.trim();
    validate_item_name(trimmed_new)?;
    let old_norm = normalize_zip_inner_path(old_inner_path);
    if old_norm.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "Source archive entry path cannot be empty".to_string(),
        });
    }
    let new_norm = match old_norm.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{trimmed_new}"),
        None => trimmed_new.to_string(),
    };
    if new_norm == old_norm {
        return Ok(OperationReport {
            skipped: vec![archive_path.to_path_buf()],
            ..OperationReport::default()
        });
    }

    let temp_path = zip_sibling_temp_path(archive_path)?;
    let write_res: OnyxResult<()> = (|| {
        let src_file = File::open(archive_path)?;
        let mut reader = open_zip_from_file(src_file, archive_path)?;

        // Check for target collision before writing.
        for idx in 0..reader.len() {
            let entry = reader
                .by_index_raw(idx)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Failed to inspect ZIP entry #{idx}: {err}"),
                })?;
            let cur = normalize_zip_inner_path(entry.name());
            if cur == new_norm || cur.starts_with(&format!("{new_norm}/")) {
                return Err(OnyxError::OperationFailed {
                    message: format!("An entry named '{new_norm}' already exists in this archive"),
                });
            }
        }

        let dst_file = File::create(&temp_path)?;
        let mut writer = ZipWriter::new(dst_file);
        let mut matched = false;
        let old_prefix = format!("{old_norm}/");

        for idx in 0..reader.len() {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let entry = reader
                .by_index_raw(idx)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Failed to read ZIP entry #{idx}: {err}"),
                })?;
            let raw_name = entry.name().to_string();
            let norm = normalize_zip_inner_path(&raw_name);
            let is_dir_trailing =
                entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
            if norm == old_norm {
                matched = true;
                let target = if is_dir_trailing {
                    format!("{new_norm}/")
                } else {
                    new_norm.clone()
                };
                writer.raw_copy_file_rename(entry, &target).map_err(|err| {
                    OnyxError::OperationFailed {
                        message: format!("Failed to rename ZIP entry: {err}"),
                    }
                })?;
            } else if let Some(rest) = norm.strip_prefix(&old_prefix) {
                matched = true;
                let target = if is_dir_trailing {
                    format!("{new_norm}/{rest}/")
                } else {
                    format!("{new_norm}/{rest}")
                };
                writer.raw_copy_file_rename(entry, &target).map_err(|err| {
                    OnyxError::OperationFailed {
                        message: format!("Failed to rename nested ZIP entry: {err}"),
                    }
                })?;
            } else {
                writer
                    .raw_copy_file(entry)
                    .map_err(|err| OnyxError::OperationFailed {
                        message: format!("Failed to copy ZIP entry: {err}"),
                    })?;
            }
        }
        if !matched {
            return Err(OnyxError::OperationFailed {
                message: format!("Archive entry '{old_norm}' was not found"),
            });
        }
        writer.finish().map_err(|err| OnyxError::OperationFailed {
            message: format!("Failed to finalize renamed ZIP archive: {err}"),
        })?;
        drop(reader);
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    replace_file_atomically(&temp_path, archive_path)?;
    Ok(OperationReport {
        succeeded: vec![archive_path.to_path_buf()],
        ..OperationReport::default()
    })
}

/// Adds local files/folders into an existing `.zip` archive under `target_inner_dir` atomically.
pub async fn add_to_zip(
    archive_path: PathBuf,
    target_inner_dir: String,
    sources: Vec<PathBuf>,
    cancel: CancellationToken,
) -> OnyxResult<OperationReport> {
    tokio::task::spawn_blocking(move || {
        add_to_zip_blocking(&archive_path, &target_inner_dir, &sources, &cancel)
    })
    .await
    .map_err(|err| OnyxError::OperationFailed {
        message: format!("ZIP add task join failed: {err}"),
    })?
}

fn add_to_zip_blocking(
    archive_path: &Path,
    target_inner_dir: &str,
    sources: &[PathBuf],
    cancel: &CancellationToken,
) -> OnyxResult<OperationReport> {
    if cancel.is_cancelled() {
        return Err(OnyxError::Cancelled);
    }
    ensure_zip_archive(archive_path)?;
    if sources.is_empty() {
        return Err(OnyxError::InvalidPath {
            message: "No source files specified to add to archive".to_string(),
        });
    }
    for src in sources {
        if is_same_or_descendant(archive_path, src) {
            return Err(OnyxError::RecursiveOperation {
                source_path: src.clone(),
                target_path: archive_path.to_path_buf(),
            });
        }
    }

    let prefix = if target_inner_dir.is_empty() {
        String::new()
    } else {
        let safe_dir =
            validate_safe_relative_path(target_inner_dir, Some(PathBuf::from(target_inner_dir)))?;
        safe_dir.to_string_lossy().replace('\\', "/")
    };
    let temp_path = zip_sibling_temp_path(archive_path)?;
    let mut visited_dirs = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut items = Vec::new();
    for src in sources {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        let item_name = src
            .file_name()
            .ok_or_else(|| OnyxError::InvalidPath {
                message: format!("Source path '{}' has no file name", src.display()),
            })?
            .to_string_lossy()
            .into_owned();
        let rel = if prefix.is_empty() {
            item_name
        } else {
            format!("{prefix}/{item_name}")
        };
        collect_archive_items(
            src,
            &rel,
            archive_path,
            &temp_path,
            &mut visited_dirs,
            &mut seen_names,
            &mut items,
            cancel,
        )?;
    }

    let mut incoming_keys = HashSet::<String>::new();
    let mut incoming_file_prefixes = Vec::<String>::new();
    let mut incoming_ancestor_keys = HashSet::<String>::new();
    for it in &items {
        let norm = normalize_zip_inner_path(&it.archive_name);
        let key = zip_cmp_key(&norm);
        if !it.is_dir {
            incoming_file_prefixes.push(format!("{key}/"));
        }
        let mut cur = key.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if !parent.is_empty() {
                incoming_ancestor_keys.insert(parent.to_string());
            }
            cur = parent;
        }
        incoming_keys.insert(key);
    }
    let total_bytes: u64 = items.iter().map(|i| i.size).sum();

    let write_res: OnyxResult<()> = (|| {
        let src_file = File::open(archive_path)?;
        let mut reader = open_zip_from_file(src_file, archive_path)?;
        let dst_file = File::create(&temp_path)?;
        let mut writer = ZipWriter::new(dst_file);

        for idx in 0..reader.len() {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let entry = reader
                .by_index_raw(idx)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Failed to read ZIP entry #{idx}: {err}"),
                })?;
            let raw_name = entry.name();
            let existing_is_dir =
                entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
            let norm = normalize_zip_inner_path(raw_name);
            let existing_key = zip_cmp_key(&norm);
            let replaced_by_file_descendant = incoming_file_prefixes
                .iter()
                .any(|pfx| existing_key.starts_with(pfx));
            let replaced_by_incoming_child =
                !existing_is_dir && incoming_ancestor_keys.contains(&existing_key);
            if incoming_keys.contains(&existing_key)
                || replaced_by_file_descendant
                || replaced_by_incoming_child
            {
                continue;
            }
            writer
                .raw_copy_file(entry)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("Failed to copy existing ZIP entry: {err}"),
                })?;
        }
        drop(reader);

        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(total_bytes > u64::from(u32::MAX));
        let mut buf = vec![0u8; ARCHIVE_CHUNK_BYTES];
        for item in &items {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            if item.is_dir {
                writer
                    .add_directory(&item.archive_name, options)
                    .map_err(|err| OnyxError::OperationFailed {
                        message: format!("Failed to add directory '{}': {err}", item.archive_name),
                    })?;
            } else {
                writer
                    .start_file(&item.archive_name, options)
                    .map_err(|err| OnyxError::OperationFailed {
                        message: format!("Failed to add file '{}': {err}", item.archive_name),
                    })?;
                let mut f = File::open(&item.disk_path)?;
                loop {
                    if cancel.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    writer.write_all(&buf[..n])?;
                }
            }
        }
        writer.finish().map_err(|err| OnyxError::OperationFailed {
            message: format!("Failed to finalize updated ZIP archive: {err}"),
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    replace_file_atomically(&temp_path, archive_path)?;
    Ok(OperationReport {
        succeeded: vec![archive_path.to_path_buf()],
        ..OperationReport::default()
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod zip_edit_and_iso_tests {
    use super::*;

    #[test]
    fn iso_format_detection_is_case_insensitive() {
        assert_eq!(
            ArchiveFormat::from_path(Path::new("ubuntu.iso")),
            Some(ArchiveFormat::Iso)
        );
        assert_eq!(
            ArchiveFormat::from_path(Path::new("DISC.ISO")),
            Some(ArchiveFormat::Iso)
        );
        assert!(is_supported_archive_path(Path::new("installer.iso")));
    }

    #[tokio::test]
    async fn zip_in_place_add_rename_remove_roundtrip_and_cancel_preserves_original() {
        let temp = tempfile::TempDir::new().unwrap();
        let src_dir = temp.path().join("seed");
        fs::create_dir(&src_dir).unwrap();
        let alpha = src_dir.join("alpha.txt");
        let beta = src_dir.join("beta.txt");
        fs::write(&alpha, b"alpha body").unwrap();
        fs::write(&beta, b"beta body").unwrap();

        let zip_path = temp.path().join("bundle.zip");
        create_archive(
            vec![alpha, beta],
            zip_path.clone(),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        // Add gamma.txt inside docs/
        let gamma = temp.path().join("gamma.txt");
        fs::write(&gamma, b"gamma body").unwrap();
        add_to_zip(
            zip_path.clone(),
            "docs".to_string(),
            vec![gamma],
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let entries = list_archive_entries(zip_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("docs/gamma.txt"))
        );

        // Rename alpha.txt -> renamed.txt
        rename_in_zip(
            zip_path.clone(),
            "alpha.txt".to_string(),
            "renamed.txt".to_string(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let entries = list_archive_entries(zip_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            !entries
                .iter()
                .any(|e| e.relative_path == Path::new("alpha.txt"))
        );
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("renamed.txt"))
        );

        // Remove beta.txt
        remove_from_zip(
            zip_path.clone(),
            vec!["beta.txt".to_string()],
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let entries = list_archive_entries(zip_path.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert!(
            !entries
                .iter()
                .any(|e| e.relative_path == Path::new("beta.txt"))
        );
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("renamed.txt"))
        );
        assert!(
            entries
                .iter()
                .any(|e| e.relative_path == Path::new("docs/gamma.txt"))
        );

        // Cancelled remove leaves original ZIP byte-for-byte intact and no temp files behind.
        let before_bytes = fs::read(&zip_path).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = remove_from_zip(zip_path.clone(), vec!["renamed.txt".to_string()], cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, OnyxError::Cancelled));
        assert_eq!(fs::read(&zip_path).unwrap(), before_bytes);

        let leftover_temps = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftover_temps, 0);
    }
}
