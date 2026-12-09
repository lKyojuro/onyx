//! NTFS USN Change Journal probing and incremental change reading via `DeviceIoControl`.

use crate::{to_wide_null, wide_slice_to_string};
use onyx_core::normalize_display_path;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, c_void};
use std::fmt;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ELEVATION_REQUIRED, ERROR_HANDLE_EOF,
    ERROR_INVALID_FUNCTION, ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED,
    ERROR_JOURNAL_NOT_ACTIVE, ERROR_NOT_SUPPORTED, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
    MAX_PATH, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, GetVolumeInformationW, OPEN_EXISTING, OpenFileById, VOLUME_NAME_DOS,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_BASIC_INFO_CHANGE, USN_REASON_CLOSE,
    USN_REASON_DATA_EXTEND, USN_REASON_DATA_OVERWRITE, USN_REASON_DATA_TRUNCATION,
    USN_REASON_EA_CHANGE, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME, USN_REASON_REPARSE_POINT_CHANGE,
    USN_REASON_SECURITY_CHANGE, USN_REASON_STREAM_CHANGE,
};
use windows::core::PCWSTR;

const USN_IO_BUFFER_BYTES: usize = 64 * 1024;
const MAX_FRN_CACHE_ENTRIES: usize = 16_384;
const USN_V2_MIN_RECORD_LEN: usize = 60;

/// Result of probing NTFS USN Change Journal capability for a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsnCapability {
    /// Volume supports NTFS USN journal and returned active journal metadata.
    Supported { journal_id: u64, next_usn: i64 },
    /// Volume is NTFS, but opening/querying the journal requires Administrator elevation.
    RequiresElevation,
    /// Volume uses a non-NTFS filesystem (e.g., FAT32, exFAT, ReFS).
    UnsupportedFilesystem(String),
    /// Journal could not be queried (e.g., journal inactive, UNC path, or I/O error).
    Unavailable(String),
}

/// A parsed NTFS USN Change Journal v2 record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub usn: i64,
    pub timestamp_filetime: i64,
    pub reason: u32,
    pub file_attributes: u32,
    pub file_name: String,
}

impl UsnRecord {
    /// Returns `true` if this record describes a directory.
    #[must_use]
    pub fn is_directory(&self) -> bool {
        (self.file_attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
    }

    /// Returns `true` if a file or directory was created.
    #[must_use]
    pub fn is_created(&self) -> bool {
        (self.reason & USN_REASON_FILE_CREATE) != 0
    }

    /// Returns `true` if a file or directory was deleted.
    #[must_use]
    pub fn is_deleted(&self) -> bool {
        (self.reason & USN_REASON_FILE_DELETE) != 0
    }

    /// Returns `true` if this record captures the old name before a rename/move.
    #[must_use]
    pub fn is_renamed_old(&self) -> bool {
        (self.reason & USN_REASON_RENAME_OLD_NAME) != 0
    }

    /// Returns `true` if this record captures the new name after a rename/move.
    #[must_use]
    pub fn is_renamed_new(&self) -> bool {
        (self.reason & USN_REASON_RENAME_NEW_NAME) != 0
    }

    /// Returns `true` if file data, attributes, timestamps, streams, or reparse info changed.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        const MODIFY_MASK: u32 = USN_REASON_DATA_OVERWRITE
            | USN_REASON_DATA_EXTEND
            | USN_REASON_DATA_TRUNCATION
            | USN_REASON_BASIC_INFO_CHANGE
            | USN_REASON_EA_CHANGE
            | USN_REASON_SECURITY_CHANGE
            | USN_REASON_STREAM_CHANGE
            | USN_REASON_REPARSE_POINT_CHANGE;
        (self.reason & MODIFY_MASK) != 0
    }

    /// Returns `true` if the USN handle-close flag is set.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        (self.reason & USN_REASON_CLOSE) != 0
    }
}

/// A batch of USN records together with the next USN cursor returned by NTFS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnBatch {
    pub next_usn: i64,
    pub records: Vec<UsnRecord>,
}

/// Structured error for opening or reading an NTFS USN Change Journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsnReadError {
    /// Accessing `\\.\X:` or reading USN records requires Administrator elevation.
    RequiresElevation,
    /// The requested USN cursor was deleted/wrapped or the journal is being deleted.
    JournalDeletedOrWrapped,
    /// The USN journal is not active on the NTFS volume.
    JournalNotActive,
    /// The volume uses a non-NTFS filesystem.
    UnsupportedFilesystem(String),
    /// Path is not anchored to a local drive letter or an unexpected I/O error occurred.
    Unavailable(String),
}

impl fmt::Display for UsnReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequiresElevation => {
                f.write_str("NTFS USN journal access requires Administrator elevation")
            }
            Self::JournalDeletedOrWrapped => {
                f.write_str("NTFS USN journal cursor wrapped or journal was deleted")
            }
            Self::JournalNotActive => f.write_str("NTFS USN journal is not active on this volume"),
            Self::UnsupportedFilesystem(fs) => {
                write!(
                    f,
                    "Volume filesystem '{fs}' does not support NTFS USN journal"
                )
            }
            Self::Unavailable(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for UsnReadError {}

/// Stateful NTFS USN Change Journal reader for a single local drive volume.
pub struct UsnVolumeReader {
    handle: HandleGuard,
    drive_letter: char,
    drive_root: String,
    journal_id: u64,
    frn_cache: HashMap<u64, PathBuf>,
    io_buf: Vec<u8>,
}

impl fmt::Debug for UsnVolumeReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsnVolumeReader")
            .field("drive_letter", &self.drive_letter)
            .field("drive_root", &self.drive_root)
            .field("journal_id", &self.journal_id)
            .field("cached_frns", &self.frn_cache.len())
            .finish_non_exhaustive()
    }
}

impl UsnVolumeReader {
    /// Opens the NTFS volume hosting `path` and queries the active USN journal metadata.
    ///
    /// Returns `(reader, current_next_usn)` on success.
    pub fn open(path: &Path) -> Result<(Self, i64), UsnReadError> {
        let Some((drive_root, device_path, drive_letter)) = extract_drive_volume(path) else {
            return Err(UsnReadError::Unavailable(format!(
                "Path '{}' is not anchored to a local drive letter",
                path.display()
            )));
        };

        let fs_name = query_filesystem_name(&drive_root).map_err(UsnReadError::Unavailable)?;
        if !fs_name.eq_ignore_ascii_case("NTFS") {
            return Err(UsnReadError::UnsupportedFilesystem(fs_name));
        }

        let device_w = to_wide_null(OsStr::new(&device_path));
        // SAFETY: `device_w` is null-terminated UTF-16 naming a local volume device (`\\.\X:`),
        // and any valid handle returned by `CreateFileW` is wrapped in RAII `HandleGuard`.
        let handle_result = unsafe {
            CreateFileW(
                PCWSTR(device_w.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };

        let handle = match handle_result {
            Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => HandleGuard(h),
            Ok(_) => {
                return Err(UsnReadError::Unavailable(format!(
                    "CreateFileW returned an invalid handle for '{device_path}'"
                )));
            }
            Err(err) => return Err(map_win32_open_error(&device_path, &err)),
        };

        let journal_data = query_journal_data(handle.0, &drive_root, &fs_name)?;
        Ok((
            Self {
                handle,
                drive_letter,
                drive_root,
                journal_id: journal_data.UsnJournalID,
                frn_cache: HashMap::new(),
                io_buf: vec![0u8; USN_IO_BUFFER_BYTES],
            },
            journal_data.NextUsn,
        ))
    }

    /// Returns the uppercase drive letter (`'A'..='Z'`) of this volume.
    #[must_use]
    pub fn drive_letter(&self) -> char {
        self.drive_letter
    }

    /// Returns the drive root (e.g. `"C:\\"`).
    #[must_use]
    pub fn drive_root(&self) -> &str {
        &self.drive_root
    }

    /// Returns the NTFS `UsnJournalID` captured when opening the volume.
    #[must_use]
    pub fn journal_id(&self) -> u64 {
        self.journal_id
    }

    /// Reads up to `max_records` USN records starting at `start_usn` without blocking.
    pub fn read_changes_since(
        &mut self,
        start_usn: i64,
        max_records: usize,
    ) -> Result<UsnBatch, UsnReadError> {
        let mut cursor = start_usn;
        let mut records = Vec::new();
        let target_limit = max_records.max(1);

        while records.len() < target_limit {
            let mut read_data = READ_USN_JOURNAL_DATA_V0 {
                StartUsn: cursor,
                ReasonMask: u32::MAX,
                ReturnOnlyOnClose: 0,
                Timeout: 0,
                BytesToWaitFor: 0,
                UsnJournalID: self.journal_id,
            };
            let mut bytes_returned: u32 = 0;

            // SAFETY: `self.handle.0` is an open volume handle, `read_data` is stack-allocated
            // with its exact size, and `self.io_buf` is a live writable buffer of `io_buf.len()` bytes.
            let ioctl_result = unsafe {
                DeviceIoControl(
                    self.handle.0,
                    FSCTL_READ_USN_JOURNAL,
                    Some((&raw mut read_data).cast::<c_void>()),
                    size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                    Some(self.io_buf.as_mut_ptr().cast::<c_void>()),
                    self.io_buf.len() as u32,
                    Some(&raw mut bytes_returned),
                    None,
                )
            };

            if let Err(err) = ioctl_result {
                let code = WIN32_ERROR::from_error(&err);
                if code == Some(ERROR_HANDLE_EOF) {
                    break;
                }
                if code == Some(ERROR_JOURNAL_ENTRY_DELETED)
                    || code == Some(ERROR_JOURNAL_DELETE_IN_PROGRESS)
                {
                    return Err(UsnReadError::JournalDeletedOrWrapped);
                }
                if code == Some(ERROR_JOURNAL_NOT_ACTIVE) {
                    return Err(UsnReadError::JournalNotActive);
                }
                if code == Some(ERROR_ACCESS_DENIED) || code == Some(ERROR_ELEVATION_REQUIRED) {
                    return Err(UsnReadError::RequiresElevation);
                }
                return Err(UsnReadError::Unavailable(format!(
                    "FSCTL_READ_USN_JOURNAL failed on '{}': {err}",
                    self.drive_root
                )));
            }

            let len = (bytes_returned as usize).min(self.io_buf.len());
            if len < 8 {
                break;
            }
            let batch = parse_usn_v2_buffer(&self.io_buf[..len])?;
            let batch_empty = batch.records.is_empty();
            let advanced = batch.next_usn > cursor;
            cursor = batch.next_usn;
            records.extend(batch.records);

            if batch_empty || !advanced {
                break;
            }
        }

        Ok(UsnBatch {
            next_usn: cursor,
            records,
        })
    }

    /// Resolves an NTFS parent directory File Reference Number (`FRN`) to its DOS path.
    pub fn resolve_parent_path(&mut self, parent_frn: u64) -> Option<PathBuf> {
        if let Some(cached) = self.frn_cache.get(&parent_frn) {
            return Some(cached.clone());
        }

        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                FileId: parent_frn as i64,
            },
        };

        // SAFETY: `self.handle.0` is a valid volume handle and `desc` describes a 64-bit NTFS FileId.
        // The returned handle is immediately wrapped in `HandleGuard`.
        let dir_handle = unsafe {
            OpenFileById(
                self.handle.0,
                &desc,
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        }
        .ok()?;

        if dir_handle.is_invalid() || dir_handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let dir_guard = HandleGuard(dir_handle);

        let mut buf = vec![0u16; (MAX_PATH + 1) as usize];
        // SAFETY: `dir_guard.0` is an open handle owned locally, and `buf` is a writable UTF-16 slice.
        let needed = unsafe { GetFinalPathNameByHandleW(dir_guard.0, &mut buf, VOLUME_NAME_DOS) };
        if needed == 0 {
            return None;
        }
        let actual_len = if (needed as usize) < buf.len() {
            needed as usize
        } else {
            buf.resize(needed as usize + 1, 0);
            // SAFETY: `buf` was resized to hold `needed + 1` UTF-16 code units.
            let second =
                unsafe { GetFinalPathNameByHandleW(dir_guard.0, &mut buf, VOLUME_NAME_DOS) };
            if second == 0 || (second as usize) >= buf.len() {
                return None;
            }
            second as usize
        };

        let raw = String::from_utf16_lossy(&buf[..actual_len]);
        let normalized = PathBuf::from(normalize_display_path(Path::new(&raw)));
        if self.frn_cache.len() >= MAX_FRN_CACHE_ENTRIES {
            self.frn_cache.clear();
        }
        self.frn_cache.insert(parent_frn, normalized.clone());
        Some(normalized)
    }

    /// Resolves a USN record's full filesystem path and invalidates cached renamed/deleted directories.
    pub fn resolve_record_path(&mut self, record: &UsnRecord) -> Option<PathBuf> {
        if record.is_directory() && (record.is_deleted() || record.is_renamed_old()) {
            self.frn_cache.remove(&record.file_reference_number);
        }
        let parent = self.resolve_parent_path(record.parent_file_reference_number)?;
        Some(parent.join(&record.file_name))
    }
}

/// Metadata entry yielded by NTFS Master File Table (`FSCTL_ENUM_USN_DATA`) enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MftEntry {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub file_attributes: u32,
    pub file_name: String,
}

impl MftEntry {
    /// Returns `true` if this MFT entry represents a directory.
    #[must_use]
    pub fn is_directory(&self) -> bool {
        (self.file_attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
    }
}

/// Resolves the 64-bit NTFS File Reference Number (`FRN`) for an existing file or directory.
#[must_use]
pub fn get_file_reference_number(path: &Path) -> Option<u64> {
    let wide = to_wide_null(path.as_os_str());
    // SAFETY: `wide` is null-terminated UTF-16 and `0` access queries metadata without locking.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let guard = HandleGuard(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `guard.0` is a valid open handle owned locally and `info` is stack-allocated.
    let ok = unsafe { GetFileInformationByHandle(guard.0, &raw mut info) };
    if ok.is_err() {
        return None;
    }
    Some((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

fn should_advance_mft_cursor(prev_frn: u64, next_frn: u64) -> bool {
    next_frn > prev_frn
}

/// Enumerates NTFS MFT entries on the volume hosting `volume_root` via `FSCTL_ENUM_USN_DATA`.
///
/// Stops at `ERROR_HANDLE_EOF` or once `max_records` entries have been collected. Non-elevated
/// processes receive `Err(UsnReadError::RequiresElevation)`.
pub fn enumerate_mft_volume_entries(
    volume_root: &Path,
    max_records: usize,
) -> Result<Vec<MftEntry>, UsnReadError> {
    let Some((drive_root, device_path, _)) = extract_drive_volume(volume_root) else {
        return Err(UsnReadError::Unavailable(format!(
            "Path '{}' is not anchored to a local drive letter",
            volume_root.display()
        )));
    };
    let fs_name = query_filesystem_name(&drive_root).map_err(UsnReadError::Unavailable)?;
    if !fs_name.eq_ignore_ascii_case("NTFS") {
        return Err(UsnReadError::UnsupportedFilesystem(fs_name));
    }

    let device_w = to_wide_null(OsStr::new(&device_path));
    // SAFETY: `device_w` is null-terminated UTF-16 naming a local volume device (`\\.\X:`);
    // any opened handle is wrapped immediately in RAII `HandleGuard`.
    let handle_result = unsafe {
        CreateFileW(
            PCWSTR(device_w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    let handle = match handle_result {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => HandleGuard(h),
        Ok(_) => {
            return Err(UsnReadError::Unavailable(format!(
                "CreateFileW returned an invalid handle for '{device_path}'"
            )));
        }
        Err(err) => return Err(map_win32_open_error(&device_path, &err)),
    };

    let journal_data = query_journal_data(handle.0, &drive_root, &fs_name)?;
    let limit = max_records.max(1);
    let mut enum_data = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: journal_data.NextUsn,
    };
    let mut io_buf = vec![0u8; USN_IO_BUFFER_BYTES];
    let mut entries = Vec::new();

    while entries.len() < limit {
        let mut bytes_returned: u32 = 0;
        // SAFETY: `handle.0` is an open volume handle, `enum_data` has its exact stack layout,
        // and `io_buf` is a live writable slice of `io_buf.len()` bytes.
        let ioctl_result = unsafe {
            DeviceIoControl(
                handle.0,
                FSCTL_ENUM_USN_DATA,
                Some((&raw mut enum_data).cast::<c_void>()),
                size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(io_buf.as_mut_ptr().cast::<c_void>()),
                io_buf.len() as u32,
                Some(&raw mut bytes_returned),
                None,
            )
        };

        if let Err(err) = ioctl_result {
            let code = WIN32_ERROR::from_error(&err);
            if code == Some(ERROR_HANDLE_EOF) {
                break;
            }
            if code == Some(ERROR_ACCESS_DENIED) || code == Some(ERROR_ELEVATION_REQUIRED) {
                return Err(UsnReadError::RequiresElevation);
            }
            return Err(UsnReadError::Unavailable(format!(
                "FSCTL_ENUM_USN_DATA failed on '{drive_root}': {err}"
            )));
        }

        let len = (bytes_returned as usize).min(io_buf.len());
        if len < 8 {
            break;
        }
        let batch = parse_usn_v2_buffer(&io_buf[..len])?;
        let batch_empty = batch.records.is_empty();
        let prev_frn = enum_data.StartFileReferenceNumber;
        let next_frn = batch.next_usn as u64;
        let advanced = should_advance_mft_cursor(prev_frn, next_frn);
        enum_data.StartFileReferenceNumber = next_frn;
        for rec in batch.records {
            if entries.len() >= limit {
                break;
            }
            entries.push(MftEntry {
                file_reference_number: rec.file_reference_number,
                parent_file_reference_number: rec.parent_file_reference_number,
                file_attributes: rec.file_attributes,
                file_name: rec.file_name,
            });
        }
        if batch_empty || !advanced {
            break;
        }
    }

    Ok(entries)
}

/// Aggregates recursive descendant item counts per directory FRN rooted at `root_frn`
/// in iterative post-order with cycle protection.
#[must_use]
pub fn build_mft_subtree_counts(entries: &[MftEntry], root_frn: u64) -> HashMap<u64, u64> {
    let mut children: HashMap<u64, Vec<(u64, bool)>> = HashMap::new();
    for entry in entries {
        if entry.file_reference_number == entry.parent_file_reference_number {
            continue;
        }
        children
            .entry(entry.parent_file_reference_number)
            .or_default()
            .push((entry.file_reference_number, entry.is_directory()));
    }

    let mut counts = HashMap::new();
    let mut visited = HashSet::new();
    let mut stack: Vec<(u64, bool)> = vec![(root_frn, false)];
    visited.insert(root_frn);

    while let Some((dir_frn, processed)) = stack.pop() {
        if processed {
            let mut total = 0u64;
            if let Some(kids) = children.get(&dir_frn) {
                for &(child_frn, is_dir) in kids {
                    total = total.saturating_add(1);
                    if is_dir {
                        total = total.saturating_add(counts.get(&child_frn).copied().unwrap_or(0));
                    }
                }
            }
            counts.insert(dir_frn, total);
        } else {
            stack.push((dir_frn, true));
            if let Some(kids) = children.get(&dir_frn) {
                for &(child_frn, is_dir) in kids {
                    if is_dir && visited.insert(child_frn) {
                        stack.push((child_frn, false));
                    }
                }
            }
        }
    }

    counts
}

/// Parses an output buffer produced by `FSCTL_READ_USN_JOURNAL` into `(next_usn, records)`.
///
/// Pure bounds-checked parsing with zero `unsafe` code; safely handles v2 records and skips
/// unknown/newer USN record versions without looping.
pub fn parse_usn_v2_buffer(buf: &[u8]) -> Result<UsnBatch, UsnReadError> {
    if buf.len() < 8 {
        return Err(UsnReadError::Unavailable(
            "USN journal response buffer shorter than 8-byte NextUsn header".to_string(),
        ));
    }

    let next_usn = i64::from_le_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    let mut records = Vec::new();
    let mut offset = 8usize;

    while offset < buf.len() {
        let header = buf
            .get(offset..offset + 8)
            .ok_or_else(|| UsnReadError::Unavailable("Truncated USN record header".to_string()))?;
        let record_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let major_version = u16::from_le_bytes([header[4], header[5]]);

        if record_len < 8 || offset.saturating_add(record_len) > buf.len() {
            return Err(UsnReadError::Unavailable(format!(
                "Invalid USN record length {record_len} at buffer offset {offset}"
            )));
        }

        let slice = &buf[offset..offset + record_len];
        if major_version == 2 {
            if record_len < USN_V2_MIN_RECORD_LEN {
                return Err(UsnReadError::Unavailable(format!(
                    "Truncated USN v2 record length {record_len}"
                )));
            }
            let file_reference_number = read_u64_le(slice, 8);
            let parent_file_reference_number = read_u64_le(slice, 16);
            let usn = read_i64_le(slice, 24);
            let timestamp_filetime = read_i64_le(slice, 32);
            let reason = read_u32_le(slice, 40);
            let file_attributes = read_u32_le(slice, 52);
            let file_name_len = read_u16_le(slice, 56) as usize;
            let file_name_offset = read_u16_le(slice, 58) as usize;

            if !file_name_len.is_multiple_of(2)
                || file_name_offset < USN_V2_MIN_RECORD_LEN
                || file_name_offset.saturating_add(file_name_len) > record_len
            {
                return Err(UsnReadError::Unavailable(
                    "Invalid UTF-16 filename bounds inside USN v2 record".to_string(),
                ));
            }

            let name_bytes = &slice[file_name_offset..file_name_offset + file_name_len];
            let units: Vec<u16> = name_bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let file_name = String::from_utf16_lossy(&units);

            records.push(UsnRecord {
                file_reference_number,
                parent_file_reference_number,
                usn,
                timestamp_filetime,
                reason,
                file_attributes,
                file_name,
            });
        }

        offset += record_len;
    }

    Ok(UsnBatch { next_usn, records })
}

/// Extracts the uppercase local drive letter (`'A'..='Z'`) from a Windows path, if present.
#[must_use]
pub fn extract_volume_letter(path: &Path) -> Option<char> {
    extract_drive_volume(path).map(|(_, _, letter)| letter)
}

fn read_u16_le(slice: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([slice[offset], slice[offset + 1]])
}

fn read_u32_le(slice: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
    ])
}

fn read_u64_le(slice: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
        slice[offset + 4],
        slice[offset + 5],
        slice[offset + 6],
        slice[offset + 7],
    ])
}

fn read_i64_le(slice: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
        slice[offset + 4],
        slice[offset + 5],
        slice[offset + 6],
        slice[offset + 7],
    ])
}

/// RAII guard for a Win32 kernel `HANDLE`.
struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is an owned Win32 handle opened by `CreateFileW` or `OpenFileById`.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Extracts `(drive_root, volume_device_path, drive_letter)` (e.g., `("C:\\", "\\\\.\\C:", 'C')`).
fn extract_drive_volume(path: &Path) -> Option<(String, String, char)> {
    let display = normalize_display_path(path);
    let mut chars = display.chars();
    let letter = chars.next()?;
    let colon = chars.next()?;
    if letter.is_ascii_alphabetic() && colon == ':' {
        let upper = letter.to_ascii_uppercase();
        Some((format!("{upper}:\\"), format!(r"\\.\{upper}:"), upper))
    } else {
        None
    }
}

fn query_filesystem_name(root: &str) -> Result<String, String> {
    let wide = to_wide_null(OsStr::new(root));
    let mut fs_buf = vec![0u16; (MAX_PATH + 1) as usize];

    // SAFETY: `wide` is null-terminated UTF-16 and `fs_buf` is a writable UTF-16 buffer.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(wide.as_ptr()),
            None,
            None,
            None,
            None,
            Some(&mut fs_buf),
        )
    }
    .map_err(|err| format!("GetVolumeInformationW failed for '{root}': {err}"))?;

    Ok(wide_slice_to_string(&fs_buf))
}

fn map_win32_open_error(device_path: &str, err: &windows::core::Error) -> UsnReadError {
    let code = WIN32_ERROR::from_error(err);
    if code == Some(ERROR_ACCESS_DENIED) || code == Some(ERROR_ELEVATION_REQUIRED) {
        UsnReadError::RequiresElevation
    } else {
        UsnReadError::Unavailable(format!("Failed to open volume '{device_path}': {err}"))
    }
}

fn query_journal_data(
    handle: HANDLE,
    drive_root: &str,
    fs_name: &str,
) -> Result<USN_JOURNAL_DATA_V0, UsnReadError> {
    let mut journal_data = USN_JOURNAL_DATA_V0::default();
    let mut bytes_returned: u32 = 0;

    // SAFETY: `handle` is an open volume handle, and `journal_data` is a stack-allocated
    // `USN_JOURNAL_DATA_V0` output buffer whose exact byte size is passed.
    let ioctl_result = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some((&raw mut journal_data).cast::<c_void>()),
            size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&raw mut bytes_returned),
            None,
        )
    };

    match ioctl_result {
        Ok(()) => Ok(journal_data),
        Err(err) => {
            let code = WIN32_ERROR::from_error(&err);
            if code == Some(ERROR_ACCESS_DENIED) || code == Some(ERROR_ELEVATION_REQUIRED) {
                Err(UsnReadError::RequiresElevation)
            } else if code == Some(ERROR_JOURNAL_NOT_ACTIVE) {
                Err(UsnReadError::JournalNotActive)
            } else if code == Some(ERROR_JOURNAL_DELETE_IN_PROGRESS) {
                Err(UsnReadError::JournalDeletedOrWrapped)
            } else if code == Some(ERROR_NOT_SUPPORTED) || code == Some(ERROR_INVALID_FUNCTION) {
                Err(UsnReadError::UnsupportedFilesystem(fs_name.to_string()))
            } else {
                Err(UsnReadError::Unavailable(format!(
                    "FSCTL_QUERY_USN_JOURNAL failed on '{drive_root}': {err}"
                )))
            }
        }
    }
}

/// Probes whether the volume hosting `path` supports querying the NTFS USN Change Journal.
#[must_use]
pub fn probe_ntfs_usn_capability(path: &Path) -> UsnCapability {
    let Some((drive_root, device_path, _)) = extract_drive_volume(path) else {
        return UsnCapability::Unavailable(format!(
            "Path '{}' is not anchored to a local drive letter",
            path.display()
        ));
    };

    let fs_name = match query_filesystem_name(&drive_root) {
        Ok(name) => name,
        Err(msg) => return UsnCapability::Unavailable(msg),
    };

    if !fs_name.eq_ignore_ascii_case("NTFS") {
        return UsnCapability::UnsupportedFilesystem(fs_name);
    }

    let device_w = to_wide_null(OsStr::new(&device_path));
    // SAFETY: `device_w` is a null-terminated UTF-16 volume device path; returned handle is wrapped in `HandleGuard`.
    let handle_result = unsafe {
        CreateFileW(
            PCWSTR(device_w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };

    let handle = match handle_result {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => HandleGuard(h),
        Ok(_) => {
            return UsnCapability::Unavailable(format!(
                "CreateFileW returned an invalid handle for '{device_path}'"
            ));
        }
        Err(err) => {
            return match map_win32_open_error(&device_path, &err) {
                UsnReadError::RequiresElevation => UsnCapability::RequiresElevation,
                UsnReadError::Unavailable(msg) => UsnCapability::Unavailable(msg),
                other => UsnCapability::Unavailable(other.to_string()),
            };
        }
    };

    match query_journal_data(handle.0, &drive_root, &fs_name) {
        Ok(journal_data) => UsnCapability::Supported {
            journal_id: journal_data.UsnJournalID,
            next_usn: journal_data.NextUsn,
        },
        Err(UsnReadError::RequiresElevation) => UsnCapability::RequiresElevation,
        Err(UsnReadError::UnsupportedFilesystem(fs)) => UsnCapability::UnsupportedFilesystem(fs),
        Err(UsnReadError::JournalNotActive) => UsnCapability::Unavailable(format!(
            "USN journal is not active on volume '{drive_root}'"
        )),
        Err(other) => UsnCapability::Unavailable(other.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn encode_usn_v2_record(
        frn: u64,
        parent_frn: u64,
        usn: i64,
        timestamp: i64,
        reason: u32,
        attrs: u32,
        name: &str,
    ) -> Vec<u8> {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let name_bytes_len = utf16.len() * 2;
        let unaligned_len = USN_V2_MIN_RECORD_LEN + name_bytes_len;
        let record_len = (unaligned_len + 7) & !7;
        let mut buf = vec![0u8; record_len];
        buf[0..4].copy_from_slice(&(record_len as u32).to_le_bytes());
        buf[4..6].copy_from_slice(&2u16.to_le_bytes()); // MajorVersion = 2
        buf[6..8].copy_from_slice(&0u16.to_le_bytes()); // MinorVersion = 0
        buf[8..16].copy_from_slice(&frn.to_le_bytes());
        buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
        buf[24..32].copy_from_slice(&usn.to_le_bytes());
        buf[32..40].copy_from_slice(&timestamp.to_le_bytes());
        buf[40..44].copy_from_slice(&reason.to_le_bytes());
        buf[52..56].copy_from_slice(&attrs.to_le_bytes());
        buf[56..58].copy_from_slice(&(name_bytes_len as u16).to_le_bytes());
        buf[58..60].copy_from_slice(&(USN_V2_MIN_RECORD_LEN as u16).to_le_bytes());
        for (i, unit) in utf16.iter().enumerate() {
            let start = USN_V2_MIN_RECORD_LEN + i * 2;
            buf[start..start + 2].copy_from_slice(&unit.to_le_bytes());
        }
        buf
    }

    #[test]
    fn extract_drive_volume_handles_standard_and_extended_paths() {
        assert_eq!(
            extract_drive_volume(Path::new(r"c:\Users\Test")),
            Some(("C:\\".to_string(), r"\\.\C:".to_string(), 'C'))
        );
        assert_eq!(
            extract_drive_volume(Path::new(r"\\?\D:\Onyx")),
            Some(("D:\\".to_string(), r"\\.\D:".to_string(), 'D'))
        );
        assert_eq!(extract_drive_volume(Path::new(r"\\server\share\dir")), None);
        assert_eq!(extract_volume_letter(Path::new(r"d:\Projects")), Some('D'));
    }

    #[test]
    fn probe_usn_on_temp_dir_returns_structured_result() {
        let temp = tempfile::TempDir::new().unwrap();
        let cap = probe_ntfs_usn_capability(temp.path());
        match cap {
            UsnCapability::Supported { .. }
            | UsnCapability::RequiresElevation
            | UsnCapability::UnsupportedFilesystem(_)
            | UsnCapability::Unavailable(_) => {}
        }
    }

    #[test]
    fn parse_usn_v2_buffer_parses_multiple_unicode_records_and_skips_v3() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&9001i64.to_le_bytes());
        raw.extend_from_slice(&encode_usn_v2_record(
            101,
            5,
            8000,
            123_456,
            USN_REASON_FILE_CREATE | USN_REASON_CLOSE,
            0x20,
            "bericht-€-日本語.txt",
        ));

        // Synthetic v3 record (16 bytes) that must be skipped safely.
        let mut v3 = vec![0u8; 16];
        v3[0..4].copy_from_slice(&16u32.to_le_bytes());
        v3[4..6].copy_from_slice(&3u16.to_le_bytes());
        raw.extend_from_slice(&v3);

        raw.extend_from_slice(&encode_usn_v2_record(
            202,
            10,
            8100,
            234_567,
            USN_REASON_FILE_DELETE | USN_REASON_CLOSE,
            FILE_ATTRIBUTE_DIRECTORY.0,
            "DeletedDir",
        ));

        let batch = parse_usn_v2_buffer(&raw).unwrap();
        assert_eq!(batch.next_usn, 9001);
        assert_eq!(batch.records.len(), 2);

        let first = &batch.records[0];
        assert_eq!(first.file_reference_number, 101);
        assert_eq!(first.parent_file_reference_number, 5);
        assert_eq!(first.usn, 8000);
        assert_eq!(first.file_name, "bericht-€-日本語.txt");
        assert!(first.is_created());
        assert!(first.is_closed());
        assert!(!first.is_directory());
        assert!(!first.is_deleted());

        let second = &batch.records[1];
        assert_eq!(second.file_name, "DeletedDir");
        assert!(second.is_directory());
        assert!(second.is_deleted());
        assert!(!second.is_created());
    }

    #[test]
    fn parse_usn_v2_buffer_rejects_corrupt_or_truncated_inputs() {
        assert!(parse_usn_v2_buffer(&[0u8; 4]).is_err());

        // Header only (valid empty batch).
        let empty = parse_usn_v2_buffer(&42i64.to_le_bytes()).unwrap();
        assert_eq!(empty.next_usn, 42);
        assert!(empty.records.is_empty());

        // Zero record length must fail instead of looping infinitely.
        let mut zero_len = Vec::new();
        zero_len.extend_from_slice(&10i64.to_le_bytes());
        zero_len.extend_from_slice(&[0u8; 16]);
        assert!(parse_usn_v2_buffer(&zero_len).is_err());

        // Record length exceeding buffer must fail cleanly.
        let mut overrun = Vec::new();
        overrun.extend_from_slice(&10i64.to_le_bytes());
        overrun.extend_from_slice(&256u32.to_le_bytes());
        overrun.extend_from_slice(&2u16.to_le_bytes());
        overrun.extend_from_slice(&0u16.to_le_bytes());
        assert!(parse_usn_v2_buffer(&overrun).is_err());

        // Bad filename length (odd UTF-16 byte count or past record end).
        let mut bad_name = Vec::new();
        bad_name.extend_from_slice(&10i64.to_le_bytes());
        let mut rec = encode_usn_v2_record(1, 2, 3, 4, USN_REASON_DATA_OVERWRITE, 0, "abc");
        rec[56..58].copy_from_slice(&999u16.to_le_bytes());
        bad_name.extend_from_slice(&rec);
        assert!(parse_usn_v2_buffer(&bad_name).is_err());
    }

    #[test]
    fn usn_record_flag_helpers_classify_reasons_accurately() {
        let rec = UsnRecord {
            file_reference_number: 1,
            parent_file_reference_number: 2,
            usn: 10,
            timestamp_filetime: 0,
            reason: USN_REASON_RENAME_NEW_NAME | USN_REASON_DATA_EXTEND,
            file_attributes: 0,
            file_name: "renamed.rs".to_string(),
        };
        assert!(rec.is_renamed_new());
        assert!(rec.is_modified());
        assert!(!rec.is_renamed_old());
        assert!(!rec.is_created());
        assert!(!rec.is_deleted());
        assert!(!rec.is_directory());
    }

    #[test]
    fn build_mft_subtree_counts_handles_hierarchy_and_cycles() {
        let dir_attr = FILE_ATTRIBUTE_DIRECTORY.0;
        let entries = vec![
            MftEntry {
                file_reference_number: 10,
                parent_file_reference_number: 1,
                file_attributes: dir_attr,
                file_name: "src".to_string(),
            },
            MftEntry {
                file_reference_number: 11,
                parent_file_reference_number: 10,
                file_attributes: 0x20,
                file_name: "lib.rs".to_string(),
            },
            MftEntry {
                file_reference_number: 12,
                parent_file_reference_number: 10,
                file_attributes: dir_attr,
                file_name: "nested".to_string(),
            },
            MftEntry {
                file_reference_number: 13,
                parent_file_reference_number: 12,
                file_attributes: 0x20,
                file_name: "deep.rs".to_string(),
            },
            // Self-parenting cycle guard check
            MftEntry {
                file_reference_number: 1,
                parent_file_reference_number: 12,
                file_attributes: dir_attr,
                file_name: "cycle".to_string(),
            },
        ];

        let counts = build_mft_subtree_counts(&entries, 1);
        assert_eq!(counts.get(&12), Some(&2)); // deep.rs + guarded cycle ref
        assert_eq!(counts.get(&10), Some(&4)); // lib.rs + nested + its 2 descendants
        assert_eq!(counts.get(&1), Some(&5)); // src + its 4 descendants
    }

    #[test]
    fn mft_frn_and_enum_return_structured_results_on_temp_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let frn = get_file_reference_number(dir.path());
        assert!(frn.is_some());

        let mft = enumerate_mft_volume_entries(dir.path(), 64);
        assert!(matches!(
            mft,
            Ok(_)
                | Err(UsnReadError::RequiresElevation)
                | Err(UsnReadError::UnsupportedFilesystem(_))
                | Err(UsnReadError::JournalNotActive)
                | Err(UsnReadError::Unavailable(_))
        ));
    }

    #[test]
    fn should_advance_mft_cursor_rejects_non_advancing_and_regressing_cursors() {
        assert!(should_advance_mft_cursor(0, 1));
        assert!(should_advance_mft_cursor(42, 100));
        assert!(should_advance_mft_cursor(0, u64::MAX));

        // Non-advancing cursors (including 0 -> 0) must stop enumeration.
        assert!(!should_advance_mft_cursor(0, 0));
        assert!(!should_advance_mft_cursor(100, 100));
        assert!(!should_advance_mft_cursor(u64::MAX, u64::MAX));

        // Regressing cursors (including reset to 0) must stop enumeration.
        assert!(!should_advance_mft_cursor(100, 99));
        assert!(!should_advance_mft_cursor(100, 0));

        // Simulated multi-batch MFT enumeration terminates when cursor stalls.
        let mut batch1 = Vec::new();
        batch1.extend_from_slice(&50u64.to_le_bytes());
        batch1.extend_from_slice(&encode_usn_v2_record(
            10,
            5,
            100,
            0,
            USN_REASON_FILE_CREATE,
            0x20,
            "first.txt",
        ));

        let mut batch2 = Vec::new();
        batch2.extend_from_slice(&50u64.to_le_bytes());
        batch2.extend_from_slice(&encode_usn_v2_record(
            20,
            5,
            200,
            0,
            USN_REASON_FILE_CREATE,
            0x20,
            "second.txt",
        ));

        let batches = [batch1, batch2];
        let mut cursor = 0u64;
        let mut collected = Vec::new();
        let mut iterations = 0usize;
        for raw in &batches {
            iterations += 1;
            let parsed = parse_usn_v2_buffer(raw).unwrap();
            let batch_empty = parsed.records.is_empty();
            let next_frn = parsed.next_usn as u64;
            let advanced = should_advance_mft_cursor(cursor, next_frn);
            cursor = next_frn;
            collected.extend(parsed.records);
            if batch_empty || !advanced {
                break;
            }
        }
        assert_eq!(iterations, 2);
        assert_eq!(cursor, 50);
        assert_eq!(collected.len(), 2);
    }
}
