//! Reversible per-user (`HKCU\Software\Classes`) default file manager registration.

use crate::to_wide_null;
use onyx_core::{OnyxError, OnyxResult};
use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::PCWSTR;

const MANAGED_SHELL_ROOTS: [&str; 3] = [
    r"Software\Classes\Directory\shell",
    r"Software\Classes\Drive\shell",
    r"Software\Classes\Folder\shell",
];

const WIN_E_CLSID_ROOT: &str = r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const WIN_E_COMMAND_SUBKEY: &str = r"shell\opennewwindow\command";
const EXPLORER_BACKUP_ROOT: &str = r"Software\Onyx\ExplorerBackup";

/// Formats the `Win+E` open-new-window command `"<exe>"` for `exe_path`.
#[must_use]
pub fn format_win_e_command(exe_path: &Path) -> String {
    format!("\"{}\"", exe_path.display())
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this guard.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Formats the shell open command `"<exe>" "%1"` for `exe_path`.
#[must_use]
pub fn format_shell_open_command(exe_path: &Path) -> String {
    format!("\"{}\" \"%1\"", exe_path.display())
}

fn extract_invoked_exe(command: &str) -> &str {
    let trimmed = command.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    }
}

/// Returns `true` when `command` invokes `exe_path` (matching quoted or unquoted executable path,
/// ASCII case-insensitively on Windows).
#[must_use]
pub fn command_matches_exe(command: &str, exe_path: &Path) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let invoked = extract_invoked_exe(trimmed);
    let normalize = |raw: &str| {
        raw.trim()
            .strip_prefix(r"\\?\")
            .unwrap_or(raw.trim())
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let expected = normalize(&exe_path.to_string_lossy());
    !expected.is_empty() && normalize(invoked) == expected
}

fn command_targets_onyx(command: &str, exe_path: &Path) -> bool {
    if command_matches_exe(command, exe_path)
        || sibling_launcher_exe(exe_path).is_some_and(|stub| command_matches_exe(command, &stub))
    {
        return true;
    }
    let invoked = extract_invoked_exe(command);
    Path::new(invoked)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("onyx.exe") || name.eq_ignore_ascii_case("onyx-launch.exe")
        })
}

fn read_hkcu_string(subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let value_w = value_name.map(|v| to_wide_null(OsStr::new(v)));
    let value_ptr = value_w
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let mut byte_len: u32 = 0;

    // SAFETY: `subkey_w` and `value_ptr` are valid null-terminated UTF-16 strings (or null for default value).
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            value_ptr,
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
    // SAFETY: `buf` holds at least `byte_len` bytes for the `REG_SZ` query.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            value_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut byte_len),
        )
    };
    if status.is_err() {
        return None;
    }
    Some(crate::wide_slice_to_string(&buf))
}

fn write_hkcu_string(subkey: &str, value_name: Option<&str>, data: &str) -> OnyxResult<()> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let mut key = HKEY::default();
    // SAFETY: `subkey_w` is null-terminated UTF-16 and `key` receives the opened handle.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &raw mut key,
            None,
        )
    }
    .ok()
    .map_err(|err| OnyxError::Platform {
        message: format!("RegCreateKeyExW failed for HKCU\\{subkey}: {err}"),
    })?;
    let _guard = RegKeyGuard(key);

    let value_w = value_name.map(|v| to_wide_null(OsStr::new(v)));
    let value_ptr = value_w
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let data_w = to_wide_null(OsStr::new(data));
    // SAFETY: `data_w` is null-terminated UTF-16; `align_to` is unnecessary since byte count is `len * 2`.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            data_w.as_ptr().cast::<u8>(),
            std::mem::size_of_val(data_w.as_slice()),
        )
    };
    // SAFETY: `key` is an open writable registry handle and `bytes` is a valid UTF-16 null-terminated buffer.
    unsafe { RegSetValueExW(key, value_ptr, None, REG_SZ, Some(bytes)) }
        .ok()
        .map_err(|err| OnyxError::Platform {
            message: format!("RegSetValueExW failed for HKCU\\{subkey}: {err}"),
        })?;
    Ok(())
}

fn delete_hkcu_tree_if_exists(subkey: &str) -> OnyxResult<()> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    // SAFETY: `subkey_w` is a valid null-terminated UTF-16 subkey path under `HKEY_CURRENT_USER`.
    let res = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr())) };
    if res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    res.ok().map_err(|err| OnyxError::Platform {
        message: format!("RegDeleteTreeW failed for HKCU\\{subkey}: {err}"),
    })?;
    Ok(())
}

fn delete_hkcu_value_if_exists(subkey: &str, value_name: Option<&str>) -> OnyxResult<()> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let mut key = HKEY::default();
    // SAFETY: `subkey_w` is null-terminated UTF-16 and `key` receives the opened handle.
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_WRITE | KEY_READ,
            &raw mut key,
        )
    };
    if open_res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    open_res.ok().map_err(|err| OnyxError::Platform {
        message: format!("RegOpenKeyExW failed for HKCU\\{subkey}: {err}"),
    })?;
    let _guard = RegKeyGuard(key);

    let value_w = value_name.map(|v| to_wide_null(OsStr::new(v)));
    let value_ptr = value_w
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    // SAFETY: `key` is an open writable registry handle; `value_ptr` is null for `(Default)` or null-terminated UTF-16.
    let del_res = unsafe { RegDeleteValueW(key, value_ptr) };
    if del_res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    del_res.ok().map_err(|err| OnyxError::Platform {
        message: format!("RegDeleteValueW failed for HKCU\\{subkey}: {err}"),
    })?;
    Ok(())
}

fn delete_hkcu_default_if_open(subkey: &str) -> OnyxResult<()> {
    if read_hkcu_string(subkey, None).as_deref() != Some("open") {
        return Ok(());
    }
    delete_hkcu_value_if_exists(subkey, None)
}

fn snapshot_reg_value(
    backup_key: &str,
    flag_name: &str,
    value_name: &str,
    existing: Option<&str>,
) -> OnyxResult<()> {
    if let Some(val) = existing {
        write_hkcu_string(backup_key, Some(flag_name), "1")?;
        write_hkcu_string(backup_key, Some(value_name), val)?;
    } else {
        write_hkcu_string(backup_key, Some(flag_name), "0")?;
    }
    Ok(())
}

fn restore_reg_value(
    backup_key: &str,
    had_value: bool,
    saved_name: &str,
    target_key: &str,
    target_value: Option<&str>,
) -> OnyxResult<()> {
    if had_value {
        let saved = read_hkcu_string(backup_key, Some(saved_name)).unwrap_or_default();
        write_hkcu_string(target_key, target_value, &saved)
    } else {
        delete_hkcu_value_if_exists(target_key, target_value)
    }
}

fn set_default_file_manager_under_roots(
    roots: &[&str],
    backup_root: &str,
    exe_path: &Path,
    enable: bool,
) -> OnyxResult<()> {
    if enable {
        let command = format_shell_open_command(exe_path);
        for (idx, root) in roots.iter().enumerate() {
            let command_key = format!(r"{root}\open\command");
            let backup_key = format!(r"{backup_root}\Shell_{idx}");
            if read_hkcu_string(&backup_key, Some("HasBackup")).as_deref() != Some("1") {
                let prev_cmd = read_hkcu_string(&command_key, None);
                if prev_cmd
                    .as_deref()
                    .is_none_or(|c| !command_targets_onyx(c, exe_path))
                {
                    let prev_root_default = read_hkcu_string(root, None);
                    let prev_delegate = read_hkcu_string(&command_key, Some("DelegateExecute"));
                    snapshot_reg_value(
                        &backup_key,
                        "HadRootDefault",
                        "RootDefault",
                        prev_root_default.as_deref(),
                    )?;
                    snapshot_reg_value(&backup_key, "HadCommand", "Command", prev_cmd.as_deref())?;
                    snapshot_reg_value(
                        &backup_key,
                        "HadDelegateExecute",
                        "DelegateExecute",
                        prev_delegate.as_deref(),
                    )?;
                    write_hkcu_string(&backup_key, Some("HasBackup"), "1")?;
                }
            }

            write_hkcu_string(root, None, "open")?;
            write_hkcu_string(&command_key, None, &command)?;
            // Clear `DelegateExecute` so Windows Explorer's COM verb delegate does not override `command`.
            write_hkcu_string(&command_key, Some("DelegateExecute"), "")?;
        }
    } else {
        for (idx, root) in roots.iter().enumerate() {
            let open_key = format!(r"{root}\open");
            let command_key = format!(r"{root}\open\command");
            let backup_key = format!(r"{backup_root}\Shell_{idx}");
            if read_hkcu_string(&backup_key, Some("HasBackup")).as_deref() == Some("1") {
                if read_hkcu_string(&backup_key, Some("HadRootDefault")).as_deref() == Some("1") {
                    let saved_root =
                        read_hkcu_string(&backup_key, Some("RootDefault")).unwrap_or_default();
                    write_hkcu_string(root, None, &saved_root)?;
                } else {
                    delete_hkcu_default_if_open(root)?;
                }

                let had_cmd =
                    read_hkcu_string(&backup_key, Some("HadCommand")).as_deref() == Some("1");
                let had_del = read_hkcu_string(&backup_key, Some("HadDelegateExecute")).as_deref()
                    == Some("1");
                if had_cmd || had_del {
                    restore_reg_value(&backup_key, had_cmd, "Command", &command_key, None)?;
                    restore_reg_value(
                        &backup_key,
                        had_del,
                        "DelegateExecute",
                        &command_key,
                        Some("DelegateExecute"),
                    )?;
                } else {
                    delete_hkcu_tree_if_exists(&open_key)?;
                }
                delete_hkcu_tree_if_exists(&backup_key)?;
            } else if read_hkcu_string(&command_key, None)
                .as_deref()
                .is_some_and(|cmd| command_targets_onyx(cmd, exe_path))
            {
                delete_hkcu_tree_if_exists(&open_key)?;
                delete_hkcu_default_if_open(root)?;
            }
        }
    }
    Ok(())
}

fn is_default_file_manager_under_roots(roots: &[&str], exe_path: &Path) -> bool {
    roots.iter().all(|root| {
        let command_key = format!(r"{root}\open\command");
        read_hkcu_string(&command_key, None).is_some_and(|cmd| command_matches_exe(&cmd, exe_path))
    })
}

fn current_exe_path() -> OnyxResult<PathBuf> {
    std::env::current_exe().map_err(|err| OnyxError::Platform {
        message: format!("Failed to locate current executable path: {err}"),
    })
}

/// Returns the sibling `onyx-launch.exe` path next to `exe_path`, when one can be formed.
#[must_use]
pub fn sibling_launcher_exe(exe_path: &Path) -> Option<PathBuf> {
    exe_path.parent().map(|dir| dir.join("onyx-launch.exe"))
}

/// Prefers a sibling `onyx-launch.exe` stub when present on disk so shell verbs and `Win+E`
/// wake a warm Onyx instance without loading the full `onyx.exe` binary.
#[must_use]
pub fn preferred_launcher_exe(exe_path: &Path) -> PathBuf {
    if let Some(launcher) = sibling_launcher_exe(exe_path)
        && launcher.is_file()
    {
        return launcher;
    }
    exe_path.to_path_buf()
}

/// Returns `true` if Onyx (`std::env::current_exe()` or its sibling `onyx-launch.exe`) is
/// currently registered as the per-user default file manager in `HKCU\Software\Classes`.
#[must_use]
pub fn is_default_file_manager() -> bool {
    let Ok(exe) = current_exe_path() else {
        return false;
    };
    is_default_file_manager_under_roots(&MANAGED_SHELL_ROOTS, &exe)
        || sibling_launcher_exe(&exe)
            .is_some_and(|stub| is_default_file_manager_under_roots(&MANAGED_SHELL_ROOTS, &stub))
}

/// Registers or unregisters Onyx (`onyx-launch.exe` when present next to `onyx.exe`, otherwise
/// `std::env::current_exe()`) as the per-user default file manager under `HKCU\Software\Classes`
/// (`Directory`, `Drive`, and `Folder`), notifying Windows Shell immediately without requiring
/// Administrator privileges.
pub fn set_default_file_manager(enable: bool) -> OnyxResult<()> {
    let exe = preferred_launcher_exe(&current_exe_path()?);
    set_default_file_manager_under_roots(&MANAGED_SHELL_ROOTS, EXPLORER_BACKUP_ROOT, &exe, enable)?;
    notify_shell_associations_changed();
    Ok(())
}

fn is_win_e_intercept_under_root(clsid_root: &str, exe_path: &Path) -> bool {
    let command_key = format!(r"{clsid_root}\{WIN_E_COMMAND_SUBKEY}");
    read_hkcu_string(&command_key, None).is_some_and(|cmd| command_matches_exe(&cmd, exe_path))
}

fn set_win_e_intercept_under_root(
    clsid_root: &str,
    backup_root: &str,
    exe_path: &Path,
    enable: bool,
) -> OnyxResult<()> {
    let command_key = format!(r"{clsid_root}\{WIN_E_COMMAND_SUBKEY}");
    let win_e_backup_key = format!(r"{backup_root}\WinE");
    if enable {
        if read_hkcu_string(&win_e_backup_key, Some("HasBackup")).as_deref() != Some("1") {
            let prev_cmd = read_hkcu_string(&command_key, None);
            if prev_cmd
                .as_deref()
                .is_none_or(|c| !command_targets_onyx(c, exe_path))
            {
                let prev_delegate = read_hkcu_string(&command_key, Some("DelegateExecute"));
                snapshot_reg_value(
                    &win_e_backup_key,
                    "HadCommand",
                    "Command",
                    prev_cmd.as_deref(),
                )?;
                snapshot_reg_value(
                    &win_e_backup_key,
                    "HadDelegateExecute",
                    "DelegateExecute",
                    prev_delegate.as_deref(),
                )?;
                write_hkcu_string(&win_e_backup_key, Some("HasBackup"), "1")?;
            }
        }
        let command = format_win_e_command(exe_path);
        write_hkcu_string(&command_key, None, &command)?;
        // Clear `DelegateExecute` so Explorer's default handler does not bypass `command`.
        write_hkcu_string(&command_key, Some("DelegateExecute"), "")?;
    } else if read_hkcu_string(&win_e_backup_key, Some("HasBackup")).as_deref() == Some("1") {
        let had_cmd =
            read_hkcu_string(&win_e_backup_key, Some("HadCommand")).as_deref() == Some("1");
        let had_del =
            read_hkcu_string(&win_e_backup_key, Some("HadDelegateExecute")).as_deref() == Some("1");
        if had_cmd || had_del {
            restore_reg_value(&win_e_backup_key, had_cmd, "Command", &command_key, None)?;
            restore_reg_value(
                &win_e_backup_key,
                had_del,
                "DelegateExecute",
                &command_key,
                Some("DelegateExecute"),
            )?;
        } else {
            delete_hkcu_tree_if_exists(clsid_root)?;
        }
        delete_hkcu_tree_if_exists(&win_e_backup_key)?;
    } else if read_hkcu_string(&command_key, None)
        .as_deref()
        .is_some_and(|cmd| command_targets_onyx(cmd, exe_path))
    {
        delete_hkcu_tree_if_exists(clsid_root)?;
    }
    Ok(())
}

fn notify_shell_associations_changed() {
    // SAFETY: `SHCNE_ASSOCCHANGED` with `SHCNF_IDLIST` and null pointers notifies Shell of association updates.
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

/// Returns `true` if `Win+E` (This PC CLSID `opennewwindow`) currently targets Onyx in `HKCU`.
#[must_use]
pub fn is_win_e_intercept_enabled() -> bool {
    let Ok(exe) = current_exe_path() else {
        return false;
    };
    is_win_e_intercept_under_root(WIN_E_CLSID_ROOT, &exe)
        || sibling_launcher_exe(&exe)
            .is_some_and(|stub| is_win_e_intercept_under_root(WIN_E_CLSID_ROOT, &stub))
}

/// Enables or disables per-user `Win+E` interception via
/// `HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command`.
pub fn set_win_e_intercept(enable: bool) -> OnyxResult<()> {
    let exe = preferred_launcher_exe(&current_exe_path()?);
    set_win_e_intercept_under_root(WIN_E_CLSID_ROOT, EXPLORER_BACKUP_ROOT, &exe, enable)?;
    notify_shell_associations_changed();
    Ok(())
}

/// One-click rollback restoring Windows File Explorer as default for both folder/drive verbs
/// and the `Win+E` hotkey override under `HKCU`.
pub fn restore_windows_explorer_defaults() -> OnyxResult<()> {
    let exe = current_exe_path().unwrap_or_default();
    set_default_file_manager_under_roots(&MANAGED_SHELL_ROOTS, EXPLORER_BACKUP_ROOT, &exe, false)?;
    set_win_e_intercept_under_root(WIN_E_CLSID_ROOT, EXPLORER_BACKUP_ROOT, &exe, false)?;
    notify_shell_associations_changed();
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct IsolatedRegCleanup(String);

    impl Drop for IsolatedRegCleanup {
        fn drop(&mut self) {
            let _ = delete_hkcu_tree_if_exists(&self.0);
        }
    }

    #[test]
    fn shell_open_command_formatting_and_matching() {
        let exe = Path::new(r"C:\Users\Test\Desktop\onyx.exe");
        let cmd = format_shell_open_command(exe);
        assert_eq!(cmd, "\"C:\\Users\\Test\\Desktop\\onyx.exe\" \"%1\"");
        assert!(command_matches_exe(&cmd, exe));
        assert!(command_matches_exe(
            "\"c:/users/test/desktop/ONYX.EXE\" \"%1\"",
            exe
        ));
        assert!(!command_matches_exe(
            "\"C:\\Windows\\explorer.exe\" \"%1\"",
            exe
        ));
    }

    #[test]
    fn isolated_hkcu_registration_roundtrips_and_cleans_up() {
        let base = format!(
            r"Software\Onyx\TestDefaultFileManager_{}",
            std::process::id()
        );
        let _cleanup = IsolatedRegCleanup(base.clone());
        let backup = format!(r"{base}\Backup");
        let roots = [
            format!(r"{base}\Directory\shell"),
            format!(r"{base}\Drive\shell"),
            format!(r"{base}\Folder\shell"),
        ];
        let root_refs: Vec<&str> = roots.iter().map(String::as_str).collect();
        let exe = Path::new(r"D:\Onyx\target\release\onyx.exe");

        assert!(!is_default_file_manager_under_roots(&root_refs, exe));

        set_default_file_manager_under_roots(&root_refs, &backup, exe, true).unwrap();
        assert!(is_default_file_manager_under_roots(&root_refs, exe));
        for root in &root_refs {
            assert_eq!(read_hkcu_string(root, None).as_deref(), Some("open"));
            let cmd_key = format!(r"{root}\open\command");
            assert_eq!(
                read_hkcu_string(&cmd_key, Some("DelegateExecute")).as_deref(),
                Some("")
            );
        }

        set_default_file_manager_under_roots(&root_refs, &backup, exe, false).unwrap();
        assert!(!is_default_file_manager_under_roots(&root_refs, exe));
        for root in &root_refs {
            assert_eq!(read_hkcu_string(root, None), None);
        }
    }

    #[test]
    fn isolated_win_e_intercept_roundtrips_and_rolls_back() {
        let base = format!(r"Software\Onyx\TestWinEIntercept_{}", std::process::id());
        let _cleanup = IsolatedRegCleanup(base.clone());
        let backup = format!(r"{base}\Backup");
        let clsid_root = format!(r"{base}\CLSID\{{52205fd8-5dfb-447d-801a-d0b52f2e83e1}}");
        let exe = Path::new(r"D:\Onyx\target\release\onyx.exe");

        assert!(!is_win_e_intercept_under_root(&clsid_root, exe));

        set_win_e_intercept_under_root(&clsid_root, &backup, exe, true).unwrap();
        assert!(is_win_e_intercept_under_root(&clsid_root, exe));
        let cmd_key = format!(r"{clsid_root}\{WIN_E_COMMAND_SUBKEY}");
        assert_eq!(
            read_hkcu_string(&cmd_key, None).as_deref(),
            Some("\"D:\\Onyx\\target\\release\\onyx.exe\"")
        );
        assert_eq!(
            read_hkcu_string(&cmd_key, Some("DelegateExecute")).as_deref(),
            Some("")
        );

        set_win_e_intercept_under_root(&clsid_root, &backup, exe, false).unwrap();
        assert!(!is_win_e_intercept_under_root(&clsid_root, exe));
        assert_eq!(read_hkcu_string(&cmd_key, None), None);
    }

    #[test]
    fn win_e_snapshot_restores_previous_third_party_handler_and_preserves_backup_across_reapply() {
        let base = format!(r"Software\Onyx\TestWinESnapshot_{}", std::process::id());
        let _cleanup = IsolatedRegCleanup(base.clone());
        let backup = format!(r"{base}\Backup");
        let clsid_root = format!(r"{base}\CLSID\{{52205fd8-5dfb-447d-801a-d0b52f2e83e1}}");
        let cmd_key = format!(r"{clsid_root}\{WIN_E_COMMAND_SUBKEY}");
        let prior_cmd = r#""C:\Tools\OtherFM.exe""#;
        let prior_delegate = "{11111111-2222-3333-4444-555555555555}";

        write_hkcu_string(&cmd_key, None, prior_cmd).unwrap();
        write_hkcu_string(&cmd_key, Some("DelegateExecute"), prior_delegate).unwrap();

        let exe_v1 = Path::new(r"C:\Program Files\Onyx\onyx-launch.exe");
        set_win_e_intercept_under_root(&clsid_root, &backup, exe_v1, true).unwrap();
        assert!(is_win_e_intercept_under_root(&clsid_root, exe_v1));

        // Re-apply after install path change / upgrade must keep the original non-Onyx snapshot.
        let exe_v2 = Path::new(r"D:\Portable\Onyx\onyx.exe");
        set_win_e_intercept_under_root(&clsid_root, &backup, exe_v2, true).unwrap();
        assert!(is_win_e_intercept_under_root(&clsid_root, exe_v2));

        set_win_e_intercept_under_root(&clsid_root, &backup, exe_v2, false).unwrap();
        assert_eq!(read_hkcu_string(&cmd_key, None).as_deref(), Some(prior_cmd));
        assert_eq!(
            read_hkcu_string(&cmd_key, Some("DelegateExecute")).as_deref(),
            Some(prior_delegate)
        );
        assert_eq!(
            read_hkcu_string(&format!(r"{backup}\WinE"), Some("HasBackup")),
            None
        );
    }

    #[test]
    fn default_file_manager_snapshot_restores_previous_shell_verbs() {
        let base = format!(r"Software\Onyx\TestShellSnapshot_{}", std::process::id());
        let _cleanup = IsolatedRegCleanup(base.clone());
        let backup = format!(r"{base}\Backup");
        let roots = [
            format!(r"{base}\Directory\shell"),
            format!(r"{base}\Drive\shell"),
            format!(r"{base}\Folder\shell"),
        ];
        let root_refs: Vec<&str> = roots.iter().map(String::as_str).collect();
        let dir_cmd_key = format!(r"{}\open\command", roots[0]);
        let prior_dir_cmd = r#""C:\Tools\OtherFM.exe" "%1""#;

        write_hkcu_string(&roots[0], None, "custom_open").unwrap();
        write_hkcu_string(&dir_cmd_key, None, prior_dir_cmd).unwrap();

        let exe = Path::new(r"C:\Program Files\Onyx\onyx.exe");
        set_default_file_manager_under_roots(&root_refs, &backup, exe, true).unwrap();
        assert!(is_default_file_manager_under_roots(&root_refs, exe));

        set_default_file_manager_under_roots(&root_refs, &backup, exe, false).unwrap();
        assert_eq!(
            read_hkcu_string(&roots[0], None).as_deref(),
            Some("custom_open")
        );
        assert_eq!(
            read_hkcu_string(&dir_cmd_key, None).as_deref(),
            Some(prior_dir_cmd)
        );
        assert_eq!(read_hkcu_string(&roots[1], None), None);
        assert_eq!(
            read_hkcu_string(&format!(r"{}\open\command", roots[1]), None),
            None
        );
        assert_eq!(read_hkcu_string(&roots[2], None), None);
        assert_eq!(
            read_hkcu_string(&format!(r"{}\open\command", roots[2]), None),
            None
        );
    }

    #[test]
    fn no_backup_disable_preserves_third_party_handlers_and_removes_onyx() {
        let base = format!(r"Software\Onyx\TestNoBackupGuard_{}", std::process::id());
        let _cleanup = IsolatedRegCleanup(base.clone());
        let backup = format!(r"{base}\Backup");
        let roots = [
            format!(r"{base}\Directory\shell"),
            format!(r"{base}\Drive\shell"),
            format!(r"{base}\Folder\shell"),
        ];
        let root_refs: Vec<&str> = roots.iter().map(String::as_str).collect();
        let exe = Path::new(r"C:\Program Files\Onyx\onyx.exe");

        // Directory has a third-party file manager and no HasBackup="1".
        let third_party_cmd = r#""C:\Tools\OtherFM.exe" "%1""#;
        let dir_cmd_key = format!(r"{}\open\command", roots[0]);
        write_hkcu_string(&roots[0], None, "open").unwrap();
        write_hkcu_string(&dir_cmd_key, None, third_party_cmd).unwrap();
        write_hkcu_string(&dir_cmd_key, Some("DelegateExecute"), "{99999999-0000}").unwrap();

        // Drive has an Onyx registration without a backup entry.
        let drive_cmd_key = format!(r"{}\open\command", roots[1]);
        write_hkcu_string(&roots[1], None, "open").unwrap();
        write_hkcu_string(&drive_cmd_key, None, &format_shell_open_command(exe)).unwrap();

        set_default_file_manager_under_roots(&root_refs, &backup, exe, false).unwrap();

        assert_eq!(read_hkcu_string(&roots[0], None).as_deref(), Some("open"));
        assert_eq!(
            read_hkcu_string(&dir_cmd_key, None).as_deref(),
            Some(third_party_cmd)
        );
        assert_eq!(
            read_hkcu_string(&dir_cmd_key, Some("DelegateExecute")).as_deref(),
            Some("{99999999-0000}")
        );
        assert_eq!(read_hkcu_string(&roots[1], None), None);
        assert_eq!(read_hkcu_string(&drive_cmd_key, None), None);

        // Win+E CLSID owned by a third-party file manager without HasBackup="1" must also survive.
        let clsid_root = format!(r"{base}\CLSID\{{52205fd8-5dfb-447d-801a-d0b52f2e83e1}}");
        let win_e_cmd_key = format!(r"{clsid_root}\{WIN_E_COMMAND_SUBKEY}");
        let third_party_win_e = r#""C:\Tools\OtherFM.exe""#;
        write_hkcu_string(&win_e_cmd_key, None, third_party_win_e).unwrap();

        set_win_e_intercept_under_root(&clsid_root, &backup, exe, false).unwrap();
        assert_eq!(
            read_hkcu_string(&win_e_cmd_key, None).as_deref(),
            Some(third_party_win_e)
        );
    }
}
