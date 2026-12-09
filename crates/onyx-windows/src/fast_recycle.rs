//! Fast NTFS `$Recycle.Bin` deletion (Windows 10/11 `$I` V2 + `$R` rename),
//! with automatic fallback to COM `IFileOperation` for non-NTFS volumes,
//! uninitialized bins, or locked/cross-device paths.

use crate::to_wide_null;
use onyx_core::normalize_display_path;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, MAX_PATH};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify};
use windows::core::{PCWSTR, PWSTR};

const RECYCLE_V2_VERSION: u64 = 2;
/// 100-nanosecond intervals between 1601-01-01 (Windows FILETIME epoch) and 1970-01-01 (Unix epoch).
const FILETIME_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
const BASE36_CHARS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
static NEXT_BIN_SEQ: AtomicU64 = AtomicU64::new(0);

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned Win32 token handle opened by `OpenProcessToken`.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct LocalFreeGuard(PWSTR);

impl Drop for LocalFreeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW` and must be freed via `LocalFree`.
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0.cast::<c_void>()))) };
        }
    }
}

fn current_filetime_ticks() -> u64 {
    let since_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ticks = since_unix
        .as_secs()
        .saturating_mul(10_000_000)
        .saturating_add(u64::from(since_unix.subsec_nanos() / 100));
    FILETIME_UNIX_EPOCH_TICKS.saturating_add(ticks)
}

/// Encodes a Windows 10/11 `$I` V2 Recycle Bin metadata record for `original_path`.
#[must_use]
pub(crate) fn build_recycle_metadata_v2(
    original_path: &Path,
    file_size: u64,
    deletion_filetime: u64,
) -> Vec<u8> {
    let display = normalize_display_path(original_path);
    let mut utf16: Vec<u16> = OsStr::new(&display)
        .encode_wide_impl()
        .chain(std::iter::once(0u16))
        .collect();
    if utf16.is_empty() {
        utf16.push(0);
    }
    let char_count = u32::try_from(utf16.len()).unwrap_or(u32::MAX);

    let mut out = Vec::with_capacity(28 + utf16.len() * 2);
    out.extend_from_slice(&RECYCLE_V2_VERSION.to_le_bytes());
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&deletion_filetime.to_le_bytes());
    out.extend_from_slice(&char_count.to_le_bytes());
    for unit in utf16 {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

trait EncodeWideExt {
    fn encode_wide_impl(&self) -> std::os::windows::ffi::EncodeWide<'_>;
}

impl EncodeWideExt for OsStr {
    fn encode_wide_impl(&self) -> std::os::windows::ffi::EncodeWide<'_> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide()
    }
}

fn current_user_sid_string() -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `token` receives the opened query token.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) }.ok()?;
    let _token_guard = HandleGuard(token);

    let mut required_len = 0u32;
    // SAFETY: Querying required buffer size for `TokenUser` with `None` buffer is valid.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &raw mut required_len) };
    if required_len == 0 {
        return None;
    }

    let mut buf = vec![0u8; required_len as usize];
    // SAFETY: `buf` is sized to `required_len` bytes for `TOKEN_USER`.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            required_len,
            &raw mut required_len,
        )
    }
    .ok()?;

    if buf.len() < std::mem::size_of::<TOKEN_USER>() {
        return None;
    }
    // SAFETY: `GetTokenInformation(TokenUser)` initializes a `TOKEN_USER` struct at the start of `buf`.
    let token_user = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_pwstr = PWSTR::null();
    // SAFETY: `token_user.User.Sid` points inside `buf`; returned `sid_pwstr` is wrapped in `LocalFreeGuard`.
    unsafe { ConvertSidToStringSidW(token_user.User.Sid, &raw mut sid_pwstr) }.ok()?;
    let sid_guard = LocalFreeGuard(sid_pwstr);
    if sid_guard.0.is_null() {
        return None;
    }
    // SAFETY: `sid_guard.0` is a valid null-terminated UTF-16 string until `LocalFreeGuard` drops.
    let wide = unsafe { sid_guard.0.as_wide() };
    let sid = String::from_utf16_lossy(wide);
    (!sid.is_empty()).then_some(sid)
}

fn drive_letter_root(path: &Path) -> Option<String> {
    let display = normalize_display_path(path);
    let mut chars = display.chars();
    let letter = chars.next()?;
    let colon = chars.next()?;
    if letter.is_ascii_alphabetic() && colon == ':' {
        Some(format!("{}:\\", letter.to_ascii_uppercase()))
    } else {
        None
    }
}

fn volume_is_ntfs(drive_root: &str) -> bool {
    let root_w = to_wide_null(OsStr::new(drive_root));
    let mut fs_buf = vec![0u16; (MAX_PATH + 1) as usize];
    // SAFETY: `root_w` is null-terminated UTF-16 and `fs_buf` is a writable UTF-16 output slice.
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root_w.as_ptr()),
            None,
            None,
            None,
            None,
            Some(&mut fs_buf),
        )
    }
    .is_ok();
    ok && crate::wide_slice_to_string(&fs_buf).eq_ignore_ascii_case("NTFS")
}

fn next_base36_id() -> String {
    let now_mix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64 ^ (d.as_secs() << 16));
    let seq = NEXT_BIN_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let mut val = now_mix ^ seq.wrapping_mul(0x9E37_79B9) ^ (pid << 12);
    let mut chars = [b'0'; 6];
    for ch in chars.iter_mut().rev() {
        *ch = BASE36_CHARS[(val % 36) as usize];
        val /= 36;
    }
    String::from_utf8_lossy(&chars).into_owned()
}

struct TempFileGuard<'a> {
    path: &'a Path,
    active: bool,
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn fast_recycle_item_into_bin(src: &Path, bin_dir: &Path) -> std::io::Result<()> {
    fast_recycle_item_into_bin_with_id(src, bin_dir, next_base36_id)
}

fn fast_recycle_item_into_bin_with_id<F>(
    src: &Path,
    bin_dir: &Path,
    mut make_id: F,
) -> std::io::Result<()>
where
    F: FnMut() -> String,
{
    let meta = fs::symlink_metadata(src)?;
    if crate::thumbnails::is_cloud_placeholder(meta.file_attributes()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Cloud placeholder uses COM IFileOperation",
        ));
    }
    let ext_suffix = if meta.is_dir() {
        String::new()
    } else {
        src.extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .map_or_else(String::new, |e| format!(".{e}"))
    };
    let file_size = if meta.is_file() { meta.len() } else { 0 };
    let metadata_bytes = build_recycle_metadata_v2(src, file_size, current_filetime_ticks());

    // Stage the complete `$I` V2 record in a unique temporary file so `$I<id>` is never
    // exposed partially written and can be claimed atomically via `rename_without_replace`.
    let (temp_path, mut temp_file) = {
        let mut created = None;
        for _ in 0..32 {
            let candidate = bin_dir.join(format!(".onyx-meta-{}.tmp", next_base36_id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        created.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Exhausted temporary Recycle Bin metadata attempts",
            )
        })?
    };
    let mut temp_guard = TempFileGuard {
        path: &temp_path,
        active: true,
    };
    temp_file.write_all(&metadata_bytes)?;
    temp_file.sync_all()?;
    drop(temp_file);

    for _ in 0..32 {
        let id = make_id();
        let data_path = bin_dir.join(format!("$R{id}{ext_suffix}"));
        let info_path = bin_dir.join(format!("$I{id}{ext_suffix}"));
        if data_path.exists() || info_path.exists() {
            continue;
        }

        match crate::transfer::rename_without_replace(&temp_path, &info_path) {
            Ok(()) => {
                temp_guard.active = false;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }

        match crate::transfer::rename_without_replace(src, &data_path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let _ = fs::remove_file(&info_path);
                return Err(err);
            }
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "Exhausted Recycle Bin unique ID attempts",
    ))
}

/// Attempts to move `paths` into each volume's NTFS `$Recycle.Bin\<SID>` via fast atomic
/// rename + `$I` V2 metadata write. Returns any paths that could not be fast-recycled
/// so the caller can fall back to COM `IFileOperation`.
pub(crate) fn try_fast_recycle_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let Some(sid) = current_user_sid_string() else {
        return paths.to_vec();
    };

    let mut bin_cache: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut touched_bins: HashSet<PathBuf> = HashSet::new();
    let mut fallback = Vec::new();

    for path in paths {
        let Some(root) = drive_letter_root(path) else {
            fallback.push(path.clone());
            continue;
        };

        let bin_dir_opt = bin_cache
            .entry(root.clone())
            .or_insert_with(|| {
                if !volume_is_ntfs(&root) {
                    return None;
                }
                let candidate = PathBuf::from(format!("{root}$Recycle.Bin")).join(&sid);
                candidate.is_dir().then_some(candidate)
            })
            .clone();

        let Some(bin_dir) = bin_dir_opt else {
            fallback.push(path.clone());
            continue;
        };

        match fast_recycle_item_into_bin(path, &bin_dir) {
            Ok(()) => {
                touched_bins.insert(bin_dir);
            }
            Err(_) => {
                fallback.push(path.clone());
            }
        }
    }

    for bin_dir in touched_bins {
        let wide = to_wide_null(bin_dir.as_os_str());
        // SAFETY: `wide` is a valid null-terminated UTF-16 path for `SHChangeNotify`.
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                Some(wide.as_ptr().cast::<c_void>()),
                None,
            );
        }
    }

    fallback
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn metadata_v2_header_matches_windows_format() {
        let path = Path::new(r"\\?\C:\Users\Demo\report.txt");
        let bytes = build_recycle_metadata_v2(path, 4096, 133_000_000_000_000_000);

        assert_eq!(u64::from_le_bytes(bytes[0..8].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 4096);
        assert_eq!(
            u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            133_000_000_000_000_000
        );

        let expected_str = r"C:\Users\Demo\report.txt";
        let expected_chars = u32::try_from(expected_str.encode_utf16().count() + 1).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            expected_chars
        );

        let units: Vec<u16> = bytes[28..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(units.last().copied(), Some(0));
        let decoded = String::from_utf16(&units[..units.len() - 1]).unwrap();
        assert_eq!(decoded, expected_str);
    }

    #[test]
    fn fast_recycle_into_temp_bin_moves_file_and_folder_and_writes_metadata() {
        let tmp = TempDir::new().unwrap();
        let src_dir = tmp.path().join("source");
        let bin_dir = tmp.path().join("fake_bin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let file_a = src_dir.join("notes.md");
        fs::write(&file_a, b"# Onyx Fast Recycle").unwrap();
        let folder_b = src_dir.join("nested_dir");
        fs::create_dir_all(&folder_b).unwrap();
        fs::write(folder_b.join("inner.txt"), b"inside").unwrap();

        fast_recycle_item_into_bin(&file_a, &bin_dir).unwrap();
        fast_recycle_item_into_bin(&folder_b, &bin_dir).unwrap();

        assert!(!file_a.exists());
        assert!(!folder_b.exists());

        let mut entries: Vec<String> = fs::read_dir(&bin_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(entries.len(), 4);

        let md_info = entries
            .iter()
            .find(|n| n.starts_with("$I") && n.ends_with(".md"))
            .expect("expected $I*.md metadata file");
        let md_data = entries
            .iter()
            .find(|n| n.starts_with("$R") && n.ends_with(".md"))
            .expect("expected $R*.md payload file");

        assert_eq!(
            fs::read_to_string(bin_dir.join(md_data)).unwrap(),
            "# Onyx Fast Recycle"
        );
        let meta_bytes = fs::read(bin_dir.join(md_info)).unwrap();
        assert_eq!(u64::from_le_bytes(meta_bytes[0..8].try_into().unwrap()), 2);
        assert_eq!(
            u64::from_le_bytes(meta_bytes[8..16].try_into().unwrap()),
            "# Onyx Fast Recycle".len() as u64
        );
    }

    #[test]
    fn fast_recycle_skips_colliding_ids_without_clobbering_existing_bin_files() {
        let tmp = TempDir::new().unwrap();
        let src_dir = tmp.path().join("source");
        let bin_dir = tmp.path().join("fake_bin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let src_file = src_dir.join("report.txt");
        fs::write(&src_file, b"new-payload").unwrap();

        let existing_i = bin_dir.join("$IAAAAAA.txt");
        let existing_r = bin_dir.join("$RBBBBBB.txt");
        fs::write(&existing_i, b"existing-meta").unwrap();
        fs::write(&existing_r, b"existing-data").unwrap();

        let mut ids = ["AAAAAA", "BBBBBB", "CCCCCC"].into_iter();
        fast_recycle_item_into_bin_with_id(&src_file, &bin_dir, || ids.next().unwrap().to_string())
            .unwrap();

        assert!(!src_file.exists());
        assert_eq!(fs::read(&existing_i).unwrap(), b"existing-meta");
        assert_eq!(fs::read(&existing_r).unwrap(), b"existing-data");
        assert_eq!(
            fs::read(bin_dir.join("$RCCCCCC.txt")).unwrap(),
            b"new-payload"
        );
        assert!(bin_dir.join("$ICCCCCC.txt").is_file());
    }

    #[test]
    fn fast_recycle_cleans_up_info_file_when_data_rename_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let tmp = TempDir::new().unwrap();
        let src_dir = tmp.path().join("source");
        let bin_dir = tmp.path().join("fake_bin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let locked = src_dir.join("locked.txt");
        fs::write(&locked, b"locked-contents").unwrap();
        // Open without FILE_SHARE_DELETE so MoveFileExW fails on rename.
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&locked)
            .unwrap();

        let err = fast_recycle_item_into_bin(&locked, &bin_dir).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(locked.is_file());
        assert_eq!(fs::read_dir(&bin_dir).unwrap().count(), 0);
    }
}
