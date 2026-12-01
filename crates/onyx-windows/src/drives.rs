//! Logical drive, Cloud storage, WSL distro, and mapped network drive enumeration via Win32 APIs.

use crate::{to_wide_null, wide_slice_to_string};
use onyx_core::{DriveInfo, DriveKind};
use std::collections::HashSet;
use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::core::{PCWSTR, PWSTR};

const DRIVE_REMOVABLE_TYPE: u32 = 2;
const DRIVE_FIXED_TYPE: u32 = 3;
const DRIVE_REMOTE_TYPE: u32 = 4;
const DRIVE_CDROM_TYPE: u32 = 5;
const DRIVE_RAMDISK_TYPE: u32 = 6;

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this guard.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn normalize_drive_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().trim_end_matches(['\\', '/']);
    let base = if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    };
    base.replace('/', "\\").to_ascii_lowercase()
}

fn open_hkcu_read(subkey: &str) -> Option<RegKeyGuard> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let mut handle = HKEY::default();
    // SAFETY: `subkey_w` is a null-terminated UTF-16 subkey path and `handle` receives the opened key.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_READ,
            &raw mut handle,
        )
    };
    status.ok().ok().map(|()| RegKeyGuard(handle))
}

fn enum_hkcu_subkeys(subkey: &str) -> Vec<String> {
    let Some(guard) = open_hkcu_read(subkey) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = vec![0u16; (MAX_PATH + 1) as usize];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `guard.0` is an open registry key and `name_buf` is a writable UTF-16 buffer.
        let status = unsafe {
            RegEnumKeyExW(
                guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS || status.is_err() {
            break;
        }
        let len = (name_len as usize).min(name_buf.len());
        names.push(String::from_utf16_lossy(&name_buf[..len]));
        index = index.saturating_add(1);
    }
    names
}

fn read_hkcu_sz(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let value_w = to_wide_null(OsStr::new(value_name));
    let mut byte_len: u32 = 0;

    // SAFETY: `subkey_w` and `value_w` are valid null-terminated UTF-16 strings.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&raw mut byte_len),
        )
    };
    if status.is_err() || byte_len < 2 {
        return None;
    }

    let word_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; word_len];
    // SAFETY: `buf` is sized to hold at least `byte_len` bytes from `RegGetValueW`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut byte_len),
        )
    };
    if status.is_err() {
        return None;
    }
    let decoded = wide_slice_to_string(&buf);
    (!decoded.trim().is_empty()).then_some(decoded)
}

fn push_unique_drive(drives: &mut Vec<DriveInfo>, seen: &mut HashSet<String>, drive: DriveInfo) {
    let key = normalize_drive_key(&drive.root);
    if !key.is_empty() && seen.insert(key) {
        drives.push(drive);
    }
}

fn append_remembered_network_drives(drives: &mut Vec<DriveInfo>, seen: &mut HashSet<String>) {
    for letter in enum_hkcu_subkeys("Network") {
        let mut chars = letter.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if !first.is_ascii_alphabetic() || chars.next().is_some() {
            continue;
        }
        let upper = first.to_ascii_uppercase();
        let root = PathBuf::from(format!("{upper}:\\"));
        let remote_label = read_hkcu_sz(&format!(r"Network\{letter}"), "RemotePath")
            .unwrap_or_else(|| "Network Drive".to_string());
        push_unique_drive(
            drives,
            seen,
            DriveInfo {
                root,
                label: remote_label,
                filesystem: "SMB".to_string(),
                kind: DriveKind::Network,
                total_bytes: 0,
                free_bytes: 0,
            },
        );
    }
}

fn append_cloud_drives(drives: &mut Vec<DriveInfo>, seen: &mut HashSet<String>) {
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();

    for (var, fallback_label) in [
        ("OneDriveConsumer", "OneDrive (Personal)"),
        ("OneDriveCommercial", "OneDrive (Work)"),
        ("OneDrive", "OneDrive"),
    ] {
        if let Some(raw) = std::env::var_os(var)
            && !raw.is_empty()
        {
            let path = PathBuf::from(raw);
            let label = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_label)
                .to_string();
            candidates.push((path, label));
        }
    }

    for account in enum_hkcu_subkeys(r"Software\Microsoft\OneDrive\Accounts") {
        let subkey = format!(r"Software\Microsoft\OneDrive\Accounts\{account}");
        if let Some(folder) = read_hkcu_sz(&subkey, "UserFolder") {
            let path = PathBuf::from(folder);
            let label = read_hkcu_sz(&subkey, "DisplayName")
                .or_else(|| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| format!("OneDrive ({account})"));
            candidates.push((path, label));
        }
    }

    for clsid in
        enum_hkcu_subkeys(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace")
    {
        let bag_key = format!(r"Software\Classes\CLSID\{clsid}\Instance\InitPropertyBag");
        let Some(raw_folder) = read_hkcu_sz(&bag_key, "TargetFolderPath") else {
            continue;
        };
        let path = PathBuf::from(onyx_core::expand_env_vars(raw_folder.trim()));
        let label = read_hkcu_sz(&format!(r"Software\Classes\CLSID\{clsid}"), "")
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Cloud Drive".to_string());
        candidates.push((path, label));
    }

    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let home = PathBuf::from(profile);
        for (dir_name, label) in [
            ("Dropbox", "Dropbox"),
            ("Google Drive", "Google Drive"),
            ("iCloudDrive", "iCloud Drive"),
            ("Proton Drive", "Proton Drive"),
            ("Nextcloud", "Nextcloud"),
            ("MEGA", "MEGA"),
        ] {
            candidates.push((home.join(dir_name), label.to_string()));
        }
    }

    for (path, label) in candidates {
        if path.is_dir() {
            push_unique_drive(
                drives,
                seen,
                DriveInfo {
                    root: path,
                    label,
                    filesystem: "Cloud".to_string(),
                    kind: DriveKind::Cloud,
                    total_bytes: 0,
                    free_bytes: 0,
                },
            );
        }
    }
}

fn append_wsl_distros(drives: &mut Vec<DriveInfo>, seen: &mut HashSet<String>) {
    let lxss_root = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
    for guid in enum_hkcu_subkeys(lxss_root) {
        let subkey = format!(r"{lxss_root}\{guid}");
        let Some(distro) = read_hkcu_sz(&subkey, "DistributionName") else {
            continue;
        };
        let root = PathBuf::from(format!(r"\\wsl.localhost\{distro}"));
        push_unique_drive(
            drives,
            seen,
            DriveInfo {
                root,
                label: distro,
                filesystem: "WSL".to_string(),
                kind: DriveKind::Wsl,
                total_bytes: 0,
                free_bytes: 0,
            },
        );
    }
}

fn map_drive_kind(drive_type: u32) -> DriveKind {
    match drive_type {
        DRIVE_FIXED_TYPE => DriveKind::Fixed,
        DRIVE_REMOVABLE_TYPE => DriveKind::Removable,
        DRIVE_REMOTE_TYPE => DriveKind::Network,
        DRIVE_CDROM_TYPE => DriveKind::CdRom,
        DRIVE_RAMDISK_TYPE => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    }
}

/// Enumerates all mounted logical drives on Windows along with volume label, filesystem,
/// drive kind, total bytes, and available free bytes.
#[must_use]
pub fn enumerate_drives() -> Vec<DriveInfo> {
    // SAFETY: Passing `None` queries the required buffer size in UTF-16 code units.
    let required = unsafe { GetLogicalDriveStringsW(None) };
    if required == 0 {
        return Vec::new();
    }

    let mut buffer = vec![0u16; required as usize + 1];
    // SAFETY: `buffer` is a valid mutable slice large enough to hold the drive strings.
    let written = unsafe { GetLogicalDriveStringsW(Some(&mut buffer)) };
    if written == 0 {
        return Vec::new();
    }

    let mut drives = Vec::new();
    let mut seen = HashSet::new();
    let valid_slice = &buffer[..(written as usize).min(buffer.len())];

    for root_slice in valid_slice.split(|&ch| ch == 0) {
        if root_slice.is_empty() {
            continue;
        }

        let root_str = String::from_utf16_lossy(root_slice);
        let mut root_wide = Vec::with_capacity(root_slice.len() + 1);
        root_wide.extend_from_slice(root_slice);
        root_wide.push(0);
        let root_pcwstr = PCWSTR(root_wide.as_ptr());

        // SAFETY: `root_pcwstr` points to a valid null-terminated UTF-16 drive root path.
        let kind = map_drive_kind(unsafe { GetDriveTypeW(root_pcwstr) });

        let mut volume_name = vec![0u16; (MAX_PATH + 1) as usize];
        let mut fs_name = vec![0u16; (MAX_PATH + 1) as usize];

        // SAFETY: `root_pcwstr` is null-terminated; output slices are writable UTF-16 buffers.
        let vol_ok = unsafe {
            GetVolumeInformationW(
                root_pcwstr,
                Some(&mut volume_name),
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        }
        .is_ok();

        let (label, filesystem) = if vol_ok {
            (
                wide_slice_to_string(&volume_name),
                wide_slice_to_string(&fs_name),
            )
        } else {
            (String::new(), String::new())
        };

        let mut free_available = 0u64;
        let mut total_bytes = 0u64;
        // SAFETY: `root_pcwstr` is null-terminated and pointers target stack-allocated `u64`s.
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                root_pcwstr,
                Some(&raw mut free_available),
                Some(&raw mut total_bytes),
                None,
            )
        }
        .is_ok();

        if !space_ok {
            free_available = 0;
            total_bytes = 0;
        }

        push_unique_drive(
            &mut drives,
            &mut seen,
            DriveInfo {
                root: PathBuf::from(root_str),
                label,
                filesystem,
                kind,
                total_bytes,
                free_bytes: free_available,
            },
        );
    }

    append_remembered_network_drives(&mut drives, &mut seen);
    append_cloud_drives(&mut drives, &mut seen);
    append_wsl_distros(&mut drives, &mut seen);

    drives
}

/// Returns the available free disk space (in bytes, respecting user quotas) on the volume
/// hosting `path`.
///
/// If `path` does not yet exist on disk, walks up its ancestors until an existing directory
/// is located.
#[must_use]
pub fn free_disk_space(path: &Path) -> Option<u64> {
    let target_dir = if path.is_dir() {
        path
    } else {
        path.ancestors().find(|ancestor| ancestor.is_dir())?
    };

    let wide = to_wide_null(target_dir.as_os_str());
    let mut free_available = 0u64;

    // SAFETY: `wide` is null-terminated UTF-16 and `free_available` is a valid mutable `u64`.
    let result = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&raw mut free_available),
            None,
            None,
        )
    };

    result.ok().map(|()| free_available)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_drives_finds_at_least_one_drive() {
        let drives = enumerate_drives();
        assert!(
            !drives.is_empty(),
            "Windows host should report at least one logical drive"
        );
        assert!(drives.iter().any(|d| d.total_bytes > 0));
    }

    #[test]
    fn free_disk_space_works_for_existing_and_nonexistent_child() {
        let temp = tempfile::TempDir::new().unwrap();
        let space_existing = free_disk_space(temp.path());
        assert!(space_existing.is_some());

        let nested = temp.path().join("does_not_exist_yet").join("sub");
        let space_nested = free_disk_space(&nested);
        assert!(space_nested.is_some());
    }

    #[test]
    fn push_unique_drive_deduplicates_case_and_trailing_slashes() {
        let mut drives = Vec::new();
        let mut seen = HashSet::new();

        push_unique_drive(
            &mut drives,
            &mut seen,
            DriveInfo {
                root: PathBuf::from(r"C:\"),
                label: "Windows".into(),
                filesystem: "NTFS".into(),
                kind: DriveKind::Fixed,
                total_bytes: 100,
                free_bytes: 50,
            },
        );
        push_unique_drive(
            &mut drives,
            &mut seen,
            DriveInfo {
                root: PathBuf::from("c:/"),
                label: "Duplicate".into(),
                filesystem: "SMB".into(),
                kind: DriveKind::Network,
                total_bytes: 0,
                free_bytes: 0,
            },
        );
        push_unique_drive(
            &mut drives,
            &mut seen,
            DriveInfo {
                root: PathBuf::from(r"\\wsl.localhost\Ubuntu"),
                label: "Ubuntu".into(),
                filesystem: "WSL".into(),
                kind: DriveKind::Wsl,
                total_bytes: 0,
                free_bytes: 0,
            },
        );
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].label, "Windows");
        assert_eq!(drives[1].kind, DriveKind::Wsl);
    }
}
