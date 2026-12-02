//! Per-user Windows startup registration under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use crate::to_wide_null;
use onyx_core::{OnyxError, OnyxResult};
use std::ffi::{OsStr, c_void};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::PCWSTR;

/// Standard Windows per-user Run registry key.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Registry value name for Onyx autostart.
pub const ONYX_RUN_VALUE_NAME: &str = "Onyx";

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this guard.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Formats `"<exe_path>" --background` for Windows autostart.
#[must_use]
pub fn format_startup_command(exe_path: &Path) -> String {
    format!("\"{}\" --background", exe_path.display())
}

/// Returns `true` when `command` launches `exe_path` with `--background`.
#[must_use]
pub fn command_matches_startup(command: &str, exe_path: &Path) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (invoked, rest) = if let Some(after_open_quote) = trimmed.strip_prefix('"') {
        let Some((exe, tail)) = after_open_quote.split_once('"') else {
            return false;
        };
        (exe, tail)
    } else if let Some((exe, tail)) = trimmed.split_once(char::is_whitespace) {
        (exe, tail)
    } else {
        (trimmed, "")
    };

    let normalize = |raw: &str| {
        raw.trim()
            .strip_prefix(r"\\?\")
            .unwrap_or(raw.trim())
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let expected = normalize(&exe_path.to_string_lossy());
    if expected.is_empty() || normalize(invoked) != expected {
        return false;
    }

    rest.split_whitespace().any(|arg| arg == "--background")
}

fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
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
    // SAFETY: `buf` holds at least `byte_len` bytes for the `REG_SZ` query.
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
    Some(crate::wide_slice_to_string(&buf))
}

fn write_hkcu_string(subkey: &str, value_name: &str, data: &str) -> OnyxResult<()> {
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

    let value_w = to_wide_null(OsStr::new(value_name));
    let data_w = to_wide_null(OsStr::new(data));
    // SAFETY: `data_w` is a null-terminated UTF-16 buffer whose byte count is `len * 2`.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            data_w.as_ptr().cast::<u8>(),
            std::mem::size_of_val(data_w.as_slice()),
        )
    };
    // SAFETY: `key` is an open writable registry handle and `bytes` holds valid `REG_SZ` UTF-16 data.
    unsafe { RegSetValueExW(key, PCWSTR(value_w.as_ptr()), None, REG_SZ, Some(bytes)) }
        .ok()
        .map_err(|err| OnyxError::Platform {
            message: format!("RegSetValueExW failed for HKCU\\{subkey}\\{value_name}: {err}"),
        })?;
    Ok(())
}

fn delete_hkcu_value_if_exists(subkey: &str, value_name: &str) -> OnyxResult<()> {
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

    let value_w = to_wide_null(OsStr::new(value_name));
    // SAFETY: `key` is an open writable registry handle and `value_w` is null-terminated UTF-16.
    let del_res = unsafe { RegDeleteValueW(key, PCWSTR(value_w.as_ptr())) };
    if del_res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    del_res.ok().map_err(|err| OnyxError::Platform {
        message: format!("RegDeleteValueW failed for HKCU\\{subkey}\\{value_name}: {err}"),
    })?;
    Ok(())
}

fn current_exe_path() -> OnyxResult<PathBuf> {
    std::env::current_exe().map_err(|err| OnyxError::Platform {
        message: format!("Failed to locate current executable path: {err}"),
    })
}

fn is_launch_at_startup_in(subkey: &str, value_name: &str, exe_path: &Path) -> bool {
    read_hkcu_string(subkey, value_name).is_some_and(|cmd| command_matches_startup(&cmd, exe_path))
}

fn set_launch_at_startup_in(
    subkey: &str,
    value_name: &str,
    exe_path: &Path,
    enable: bool,
) -> OnyxResult<()> {
    if enable {
        let cmd = format_startup_command(exe_path);
        write_hkcu_string(subkey, value_name, &cmd)
    } else {
        delete_hkcu_value_if_exists(subkey, value_name)
    }
}

/// Returns `true` if the current Onyx executable is registered under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Onyx` with `--background`.
#[must_use]
pub fn is_launch_at_startup() -> bool {
    let Ok(exe) = current_exe_path() else {
        return false;
    };
    is_launch_at_startup_in(RUN_SUBKEY, ONYX_RUN_VALUE_NAME, &exe)
}

/// Enables or disables per-user Windows sign-in launch (`"<exe>" --background`) under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Onyx`.
pub fn set_launch_at_startup(enable: bool) -> OnyxResult<()> {
    let exe = current_exe_path()?;
    set_launch_at_startup_in(RUN_SUBKEY, ONYX_RUN_VALUE_NAME, &exe, enable)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::RegDeleteTreeW;

    struct IsolatedRegCleanup(String);

    impl Drop for IsolatedRegCleanup {
        fn drop(&mut self) {
            let subkey_w = to_wide_null(OsStr::new(&self.0));
            // SAFETY: `subkey_w` is a test-only subkey under `HKEY_CURRENT_USER`.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr())) };
        }
    }

    #[test]
    fn startup_command_formatting_and_matching() {
        let exe = Path::new(r"C:\Users\Test\Desktop\onyx.exe");
        let cmd = format_startup_command(exe);
        assert_eq!(cmd, "\"C:\\Users\\Test\\Desktop\\onyx.exe\" --background");
        assert!(command_matches_startup(&cmd, exe));
        assert!(command_matches_startup(
            "\"c:/users/test/desktop/ONYX.EXE\" --background",
            exe
        ));
        // Missing `--background` or different executable must not match.
        assert!(!command_matches_startup(
            "\"C:\\Users\\Test\\Desktop\\onyx.exe\"",
            exe
        ));
        assert!(!command_matches_startup(
            "\"C:\\Other\\app.exe\" --background",
            exe
        ));
    }

    #[test]
    fn isolated_hkcu_startup_registration_roundtrips_without_touching_siblings() {
        let test_subkey = format!(r"Software\Onyx\TestStartup_{}", std::process::id());
        let _cleanup = IsolatedRegCleanup(test_subkey.clone());
        let exe = Path::new(r"D:\Onyx\target\release\onyx.exe");

        // Plant a sibling startup entry to verify disabling Onyx never deletes other entries.
        write_hkcu_string(&test_subkey, "SiblingApp", "\"C:\\Sibling\\app.exe\"").unwrap();
        assert!(!is_launch_at_startup_in(
            &test_subkey,
            ONYX_RUN_VALUE_NAME,
            exe
        ));

        set_launch_at_startup_in(&test_subkey, ONYX_RUN_VALUE_NAME, exe, true).unwrap();
        assert!(is_launch_at_startup_in(
            &test_subkey,
            ONYX_RUN_VALUE_NAME,
            exe
        ));
        assert_eq!(
            read_hkcu_string(&test_subkey, ONYX_RUN_VALUE_NAME).as_deref(),
            Some("\"D:\\Onyx\\target\\release\\onyx.exe\" --background")
        );

        set_launch_at_startup_in(&test_subkey, ONYX_RUN_VALUE_NAME, exe, false).unwrap();
        assert!(!is_launch_at_startup_in(
            &test_subkey,
            ONYX_RUN_VALUE_NAME,
            exe
        ));
        assert_eq!(read_hkcu_string(&test_subkey, ONYX_RUN_VALUE_NAME), None);
        // Sibling entry must survive intact.
        assert_eq!(
            read_hkcu_string(&test_subkey, "SiblingApp").as_deref(),
            Some("\"C:\\Sibling\\app.exe\"")
        );

        // Removing when already absent is a clean no-op.
        set_launch_at_startup_in(&test_subkey, ONYX_RUN_VALUE_NAME, exe, false).unwrap();
    }
}
