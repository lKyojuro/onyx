//! Windows Shell actions: file opening, Open With, Properties dialog, Terminal launch,
//! and safe Recycle Bin deletion via COM `IFileOperation`.

use crate::com::ComGuard;
use crate::to_wide_null;
use onyx_core::{OnyxError, OnyxResult, normalize_display_path};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CREATE_NEW_CONSOLE, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_RECYCLEONDELETE,
    FileOperation, IFileOperation, IShellItem, SEE_MASK_INVOKEIDLIST, SHCreateItemFromParsingName,
    SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SW_SHOWNORMAL, SystemParametersInfoW,
};
use windows::core::PCWSTR;

/// Opens a file or folder with its registered default Windows shell handler (`ShellExecuteW`).
pub fn open_file(path: &Path) -> OnyxResult<()> {
    if !path.exists() {
        return Err(OnyxError::NotFound {
            path: path.to_path_buf(),
        });
    }

    let _com = ComGuard::init_sta().ok();
    let verb_w = to_wide_null(OsStr::new("open"));
    let path_display = normalize_display_path(path);
    let path_w = to_wide_null(OsStr::new(&path_display));

    // SAFETY: Both `verb_w` and `path_w` are valid null-terminated UTF-16 strings.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    if (result.0 as isize) > 32 {
        Ok(())
    } else {
        Err(OnyxError::Platform {
            message: format!(
                "ShellExecuteW failed to open '{}' (code {})",
                path.display(),
                result.0 as isize
            ),
        })
    }
}

/// Displays the Windows "Open With" dialog for `path`.
pub fn open_with_dialog(path: &Path) -> OnyxResult<()> {
    if !path.exists() {
        return Err(OnyxError::NotFound {
            path: path.to_path_buf(),
        });
    }

    let path_display = normalize_display_path(path);
    Command::new("rundll32.exe")
        .arg("shell32.dll,OpenAs_RunDLL")
        .arg(&path_display)
        .spawn()
        .map(|_| ())
        .map_err(|err| OnyxError::Platform {
            message: format!(
                "Failed to launch Open With dialog for '{}': {err}",
                path.display()
            ),
        })
}

/// Sets the Windows desktop wallpaper to `path` via `SystemParametersInfoW(SPI_SETDESKWALLPAPER)`.
pub fn set_desktop_wallpaper(path: &Path) -> OnyxResult<()> {
    if !path.is_file() {
        return Err(OnyxError::NotFound {
            path: path.to_path_buf(),
        });
    }

    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path_display = normalize_display_path(&resolved);
    let mut path_w = to_wide_null(OsStr::new(&path_display));

    // SAFETY: `path_w` is a null-terminated UTF-16 image path outliving `SystemParametersInfoW`.
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(path_w.as_mut_ptr().cast::<std::ffi::c_void>()),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .map_err(|err| OnyxError::Platform {
        message: format!(
            "Failed to set desktop background to '{}': {err}",
            path.display()
        ),
    })
}

/// Sets the Windows 10/11 Lock Screen image to `path` via the per-user WinRT
/// `Windows.System.UserProfile.LockScreen::SetImageFileAsync` API (no admin required).
pub fn set_lock_screen_wallpaper(path: &Path) -> OnyxResult<()> {
    if !path.is_file() {
        return Err(OnyxError::NotFound {
            path: path.to_path_buf(),
        });
    }

    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path_display = normalize_display_path(&resolved);
    const SCRIPT: &str = concat!(
        "$ErrorActionPreference='Stop';",
        "Add-Type -AssemblyName System.Runtime.WindowsRuntime;",
        "$asTaskG=([System.WindowsRuntimeSystemExtensions].GetMethods()|Where-Object{$_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'})[0];",
        "$asTaskA=([System.WindowsRuntimeSystemExtensions].GetMethods()|Where-Object{$_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncAction'})[0];",
        "[Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime]|Out-Null;",
        "[Windows.System.UserProfile.LockScreen,Windows.System.UserProfile,ContentType=WindowsRuntime]|Out-Null;",
        "$ft=$asTaskG.MakeGenericMethod([Windows.Storage.StorageFile]).Invoke($null,@([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:ONYX_LOCKSCREEN_PATH)));",
        "$ft.Wait(-1)|Out-Null;",
        "$lt=$asTaskA.Invoke($null,@([Windows.System.UserProfile.LockScreen]::SetImageFileAsync($ft.Result)));",
        "$lt.Wait(-1)|Out-Null;"
    );

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SCRIPT,
        ])
        .env("ONYX_LOCKSCREEN_PATH", &path_display)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|err| OnyxError::Platform {
            message: format!("Failed to invoke WinRT LockScreen API: {err}"),
        })?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(OnyxError::Platform {
            message: if stderr.is_empty() {
                format!(
                    "Setting lock screen image failed (exit code {:?})",
                    output.status.code()
                )
            } else {
                format!("Setting lock screen image failed: {stderr}")
            },
        })
    }
}

/// Displays the native Windows Shell Properties dialog for `path`.
pub fn show_properties_dialog(path: &Path) -> OnyxResult<()> {
    if !path.exists() {
        return Err(OnyxError::NotFound {
            path: path.to_path_buf(),
        });
    }

    let _com = ComGuard::init_sta()?;
    let verb_w = to_wide_null(OsStr::new("properties"));
    let path_display = normalize_display_path(path);
    let path_w = to_wide_null(OsStr::new(&path_display));

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(path_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: `sei.cbSize` matches `SHELLEXECUTEINFOW` and both UTF-16 buffers outlive the call.
    unsafe { ShellExecuteExW(&raw mut sei) }.map_err(|err| OnyxError::Platform {
        message: format!(
            "ShellExecuteExW(properties) failed for '{}': {err}",
            path.display()
        ),
    })
}

/// Launches Windows Terminal (`wt.exe -d <dir>`), falling back to `powershell.exe` in `dir`
/// if Windows Terminal is not installed.
pub fn launch_terminal(dir: &Path) -> OnyxResult<()> {
    launch_terminal_with_profile(dir, TerminalProfile::WindowsTerminal)
}

/// Terminal application to open for a file or directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalProfile {
    WindowsTerminal,
    PowerShell,
    Cmd,
}

/// Opens the selected terminal profile in `dir` or in the containing directory of a file.
/// The Windows Terminal profile falls back to Windows PowerShell if its launcher fails.
pub fn launch_terminal_with_profile(dir: &Path, profile: TerminalProfile) -> OnyxResult<()> {
    if !dir.exists() {
        return Err(OnyxError::NotFound {
            path: dir.to_path_buf(),
        });
    }

    let absolute = std::path::absolute(dir)?;
    let target_dir = if absolute.is_dir() {
        absolute.as_path()
    } else {
        absolute.parent().unwrap_or(&absolute)
    };

    let launch_console = |program| {
        Command::new(program)
            .current_dir(target_dir)
            .creation_flags(CREATE_NEW_CONSOLE.0)
            .spawn()
            .map(|_| ())
            .map_err(|error| OnyxError::Platform {
                message: format!(
                    "Failed to launch {program} in '{}': {error}",
                    target_dir.display()
                ),
            })
    };
    match profile {
        TerminalProfile::PowerShell => launch_console("powershell.exe"),
        TerminalProfile::Cmd => launch_console("cmd.exe"),
        TerminalProfile::WindowsTerminal => {
            let terminal = Command::new("wt.exe")
                .arg("-d")
                .arg(normalize_display_path(target_dir))
                .spawn();
            if let Err(error) = terminal {
                tracing::debug!(%error, "wt.exe unavailable; falling back to powershell.exe");
                return launch_console("powershell.exe").map_err(|fallback| OnyxError::Platform {
                    message: format!("Could not launch wt.exe: {error}. {fallback}"),
                });
            }
            Ok(())
        }
    }
}

/// Moves `paths` safely to the Windows Recycle Bin using COM `IFileOperation` on a dedicated
/// STA thread.
///
/// This function NEVER performs permanent deletion; it configures `IFileOperation` with
/// `FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOFX_RECYCLEONDELETE`.
pub fn recycle_paths(paths: &[PathBuf]) -> OnyxResult<()> {
    if paths.is_empty() {
        return Ok(());
    }

    let mut abs_paths = Vec::with_capacity(paths.len());
    for path in paths {
        if std::fs::symlink_metadata(path).is_err() {
            return Err(OnyxError::NotFound { path: path.clone() });
        }
        let abs = if path.is_absolute() {
            path.clone()
        } else {
            std::env::current_dir()?.join(path)
        };
        abs_paths.push(abs);
    }

    let fallback = crate::fast_recycle::try_fast_recycle_paths(&abs_paths);
    if fallback.is_empty() {
        return Ok(());
    }
    let fallback_strings: Vec<String> =
        fallback.iter().map(|p| normalize_display_path(p)).collect();

    // Run on a dedicated OS thread to guarantee a clean STA apartment (`IFileOperation` requires STA).
    let handle = std::thread::Builder::new()
        .name("onyx-recycle-sta".to_string())
        .spawn(move || recycle_paths_sta(&fallback_strings))
        .map_err(|err| OnyxError::Platform {
            message: format!("Failed to spawn STA thread for Recycle Bin operation: {err}"),
        })?;

    handle.join().map_err(|_| OnyxError::Platform {
        message: "Recycle Bin STA worker thread panicked".to_string(),
    })?
}

fn recycle_paths_sta(paths: &[String]) -> OnyxResult<()> {
    let _com = ComGuard::init_sta()?;

    // SAFETY: COM is initialized in STA mode on this dedicated thread; `FileOperation` is a
    // standard Windows Shell CLSID implementing `IFileOperation`.
    let file_op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL) }
        .map_err(|err| OnyxError::Platform {
            message: format!("Failed to create IFileOperation instance: {err}"),
        })?;

    let flags =
        FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOFX_RECYCLEONDELETE;

    // SAFETY: `file_op` is a valid COM interface pointer on this STA thread.
    unsafe { file_op.SetOperationFlags(flags) }.map_err(|err| OnyxError::Platform {
        message: format!("IFileOperation::SetOperationFlags failed: {err}"),
    })?;

    let mut failed = Vec::new();
    let mut queued_paths = Vec::new();

    for path_str in paths {
        let wide = to_wide_null(OsStr::new(path_str));
        // SAFETY: `wide` is a valid null-terminated UTF-16 path and `IShellItem` is requested.
        let item: IShellItem =
            match unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) } {
                Ok(item) => item,
                Err(err) => {
                    failed.push(format!("{path_str} (SHCreateItemFromParsingName: {err})"));
                    continue;
                }
            };

        // SAFETY: `file_op` and `item` are valid COM objects on the same STA thread.
        if let Err(err) = unsafe { file_op.DeleteItem(&item, None) } {
            failed.push(format!("{path_str} (DeleteItem: {err})"));
            continue;
        }
        queued_paths.push(path_str.as_str());
    }

    let mut perform_err: Option<String> = None;
    let mut aborted = false;
    if !queued_paths.is_empty() {
        // SAFETY: All queued items are valid and flags explicitly enforce Recycle Bin behavior.
        if let Err(err) = unsafe { file_op.PerformOperations() } {
            perform_err = Some(err.to_string());
        } else {
            // SAFETY: Querying abort status after `PerformOperations` is valid on `file_op`.
            aborted = unsafe { file_op.GetAnyOperationsAborted() }
                .map(|b| b.as_bool())
                .unwrap_or(false);
        }
    }

    for path_str in &queued_paths {
        if std::fs::symlink_metadata(path_str).is_ok() {
            failed.push((*path_str).to_string());
        }
    }

    if perform_err.is_some() || aborted || !failed.is_empty() {
        let mut details = Vec::new();
        if let Some(err) = perform_err {
            details.push(format!("PerformOperations failed: {err}"));
        }
        if aborted {
            details.push("operation aborted".to_string());
        }
        if !failed.is_empty() {
            details.push(format!("failed paths: {}", failed.join(", ")));
        }
        return Err(OnyxError::OperationFailed {
            message: format!("Recycle Bin operation failed ({})", details.join("; ")),
        });
    }

    Ok(())
}

/// An installed external application capable of opening a directory (e.g. Antigravity, VS Code, Zed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderApp {
    pub id: String,
    pub label: String,
    pub executable: PathBuf,
    pub extra_args: Vec<String>,
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_in_known_locations(relative_paths: &[(&str, &str)]) -> Option<PathBuf> {
    for (env_key, rel) in relative_paths {
        if let Some(base) = std::env::var_os(env_key) {
            let candidate = PathBuf::from(base).join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Discovers installed external editors/IDEs that can open a directory on Windows,
/// plus Windows Explorer as a built-in fallback. Safe to call off the UI thread.
#[must_use]
pub fn discover_installed_folder_apps() -> Vec<FolderApp> {
    struct Probe {
        id: &'static str,
        label: &'static str,
        path_names: &'static [&'static str],
        known: &'static [(&'static str, &'static str)],
    }

    const PROBES: &[Probe] = &[
        Probe {
            id: "antigravity",
            label: "Antigravity",
            path_names: &["agy.exe", "agy.cmd", "Antigravity.exe"],
            known: &[
                ("LOCALAPPDATA", r"agy\bin\agy.exe"),
                ("LOCALAPPDATA", r"Programs\Antigravity\Antigravity.exe"),
            ],
        },
        Probe {
            id: "vscode",
            label: "VS Code",
            path_names: &["code.cmd", "code.exe", "Code.exe"],
            known: &[
                ("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"),
                ("ProgramFiles", r"Microsoft VS Code\Code.exe"),
            ],
        },
        Probe {
            id: "vscode-insiders",
            label: "VS Code Insiders",
            path_names: &["code-insiders.cmd", "Code - Insiders.exe"],
            known: &[(
                "LOCALAPPDATA",
                r"Programs\Microsoft VS Code Insiders\Code - Insiders.exe",
            )],
        },
        Probe {
            id: "cursor",
            label: "Cursor",
            path_names: &["cursor.cmd", "Cursor.exe"],
            known: &[("LOCALAPPDATA", r"Programs\cursor\Cursor.exe")],
        },
        Probe {
            id: "windsurf",
            label: "Windsurf",
            path_names: &["windsurf.cmd", "Windsurf.exe"],
            known: &[("LOCALAPPDATA", r"Programs\Windsurf\Windsurf.exe")],
        },
        Probe {
            id: "zed",
            label: "Zed",
            path_names: &["zed.exe", "Zed.exe"],
            known: &[("LOCALAPPDATA", r"Programs\Zed\bin\Zed.exe")],
        },
        Probe {
            id: "sublime",
            label: "Sublime Text",
            path_names: &["subl.exe", "sublime_text.exe"],
            known: &[("ProgramFiles", r"Sublime Text\subl.exe")],
        },
        Probe {
            id: "rustrover",
            label: "RustRover",
            path_names: &["rustrover64.exe", "rustrover.cmd", "rustrover.bat"],
            known: &[],
        },
        Probe {
            id: "idea",
            label: "IntelliJ IDEA",
            path_names: &["idea64.exe", "idea.cmd", "idea.bat"],
            known: &[],
        },
    ];

    let mut apps = Vec::new();
    for probe in PROBES {
        // Prefer direct known `.exe` over `.cmd` shims where available, otherwise PATH.
        let resolved =
            find_in_known_locations(probe.known).or_else(|| find_on_path(probe.path_names));
        if let Some(executable) = resolved {
            apps.push(FolderApp {
                id: probe.id.to_string(),
                label: probe.label.to_string(),
                executable,
                extra_args: Vec::new(),
            });
        }
    }

    apps.push(FolderApp {
        id: "explorer".to_string(),
        label: "Windows Explorer".to_string(),
        executable: PathBuf::from("explorer.exe"),
        extra_args: Vec::new(),
    });

    apps
}

/// Launches `executable` with `extra_args` and `dir` as the target directory.
/// `.cmd` / `.bat` shims are invoked via `cmd.exe /C` with `CREATE_NO_WINDOW`
/// so no console window flashes on screen.
pub fn launch_folder_in_app(
    dir: &Path,
    executable: &Path,
    extra_args: &[String],
) -> OnyxResult<()> {
    if !dir.exists() {
        return Err(OnyxError::NotFound {
            path: dir.to_path_buf(),
        });
    }

    let dir_display = normalize_display_path(dir);
    let is_batch = executable
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

    let mut cmd = if is_batch {
        let mut c = Command::new("cmd.exe");
        c.arg("/C").arg(executable);
        c.creation_flags(CREATE_NO_WINDOW.0);
        c
    } else {
        Command::new(executable)
    };

    cmd.args(extra_args)
        .arg(&dir_display)
        .spawn()
        .map_err(|err| OnyxError::Platform {
            message: format!(
                "Failed to open '{}' in '{}': {err}",
                dir.display(),
                executable.display()
            ),
        })?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn missing_paths_return_not_found() {
        let missing = PathBuf::from(r"C:\__onyx_nonexistent_path_404__\file.txt");
        assert!(matches!(
            open_file(&missing),
            Err(OnyxError::NotFound { .. })
        ));
        assert!(matches!(
            open_with_dialog(&missing),
            Err(OnyxError::NotFound { .. })
        ));
        assert!(matches!(
            show_properties_dialog(&missing),
            Err(OnyxError::NotFound { .. })
        ));
        assert!(matches!(
            launch_terminal(&missing),
            Err(OnyxError::NotFound { .. })
        ));
        assert!(matches!(
            recycle_paths(&[missing]),
            Err(OnyxError::NotFound { .. })
        ));
    }

    #[test]
    fn recycle_empty_slice_is_noop() {
        assert!(recycle_paths(&[]).is_ok());
    }

    #[test]
    fn recycle_paths_sta_reports_partial_failures_and_locked_files() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;
        use tempfile::TempDir;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing_item.txt");
        let locked = dir.path().join("locked_item.txt");
        std::fs::write(&locked, b"locked").unwrap();

        // Hold an exclusive-delete lock so IFileOperation cannot move the file to Recycle Bin.
        let _lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&locked)
            .unwrap();

        let batch = vec![
            normalize_display_path(&missing),
            normalize_display_path(&locked),
        ];
        let err = recycle_paths_sta(&batch).unwrap_err();
        let message = match err {
            OnyxError::OperationFailed { message } => message,
            other => panic!("expected OperationFailed, got {other:?}"),
        };
        assert!(
            message.contains("missing_item.txt"),
            "missing item should be reported in {message}"
        );
        assert!(
            message.contains("locked_item.txt"),
            "locked item still on disk should be reported in {message}"
        );
        assert!(locked.is_file());

        // Public entry point must also fail rather than silently succeeding on a locked file.
        let public_err = recycle_paths(std::slice::from_ref(&locked)).unwrap_err();
        assert!(matches!(public_err, OnyxError::OperationFailed { .. }));
        assert!(locked.is_file());
    }
}
