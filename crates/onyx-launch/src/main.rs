#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

//! Ultra-lightweight launcher stub for Onyx.
//!
//! Avoids loading the ~29 MB main `onyx.exe` binary (and its GPUI/DX11/SQLite
//! dependencies) whenever a warm Onyx instance is already listening on the
//! per-user Named Pipe. If no instance is running, spawns the sibling `onyx.exe`
//! with the original arguments.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const RECYCLE_BIN_CLSID: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
const THIS_PC_CLSID: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

#[derive(Debug, PartialEq, Eq)]
enum StubAction {
    /// Forward to a running Onyx instance via Named Pipe, falling back to `onyx.exe`.
    ForwardOrSpawn { path: Option<PathBuf> },
    /// Background launch: exit immediately if an instance is already alive.
    Background,
    /// Unhandled Windows Shell namespace CLSID: pass straight to `explorer.exe`.
    ShellPassthrough(String),
    /// Flags that require invoking `onyx.exe` directly (`--new-window`, `--version`, etc.).
    SpawnDirect,
}

fn normalize_shell_arg(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

fn classify_args(args: &[OsString]) -> StubAction {
    let mut explicit_path: Option<PathBuf> = None;
    let mut background = false;
    let mut iter = args.iter();

    while let Some(arg) = iter.next() {
        let Some(flag) = arg.to_str() else {
            if explicit_path.replace(PathBuf::from(arg)).is_some() {
                return StubAction::SpawnDirect;
            }
            continue;
        };
        match flag {
            "--version" | "-V" | "--smoke-test" | "--new-window" => {
                return StubAction::SpawnDirect;
            }
            "--background" => background = true,
            "--" => {
                let Some(next) = iter.next() else {
                    return StubAction::SpawnDirect;
                };
                if explicit_path.replace(PathBuf::from(next)).is_some() {
                    return StubAction::SpawnDirect;
                }
            }
            _ if flag.starts_with('-') => return StubAction::SpawnDirect,
            _ => {
                if explicit_path.replace(PathBuf::from(arg)).is_some() {
                    return StubAction::SpawnDirect;
                }
            }
        }
    }

    if background {
        return StubAction::Background;
    }

    if let Some(raw_path) = explicit_path.as_ref() {
        let raw_str = raw_path.to_string_lossy();
        let cleaned = normalize_shell_arg(&raw_str);
        if cleaned.eq_ignore_ascii_case(RECYCLE_BIN_CLSID) {
            explicit_path = Some(PathBuf::from("shell:RecycleBinFolder"));
        } else if cleaned.eq_ignore_ascii_case(THIS_PC_CLSID) {
            explicit_path = None;
        } else if cleaned.starts_with("::") {
            return StubAction::ShellPassthrough(cleaned);
        } else if cleaned != raw_str {
            explicit_path = Some(PathBuf::from(cleaned));
        }
    }

    StubAction::ForwardOrSpawn {
        path: explicit_path,
    }
}

fn sibling_onyx_exe(current_exe: &Path) -> Option<PathBuf> {
    let dir = current_exe.parent()?;
    Some(dir.join("onyx.exe"))
}

/// Spawns the sibling `onyx.exe` with `raw_args`, reporting why it could not start.
fn spawn_onyx(raw_args: &[OsString]) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|err| format!("could not locate onyx-launch.exe: {err}"))?;
    spawn_sibling_onyx(&current_exe, raw_args)
}

/// Spawns `onyx.exe` next to `current_exe`; a caller whose stub is missing from disk
/// (or whose sibling is absent) gets an error instead of a silent success.
fn spawn_sibling_onyx(current_exe: &Path, raw_args: &[OsString]) -> Result<(), String> {
    let onyx_exe = sibling_onyx_exe(current_exe).ok_or_else(|| {
        format!(
            "onyx-launch.exe has no parent directory to find onyx.exe in: {}",
            current_exe.display()
        )
    })?;
    Command::new(&onyx_exe)
        .args(raw_args)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not start {}: {err}", onyx_exe.display()))
}

fn main() -> ExitCode {
    let result = run();
    if let Err(message) = &result {
        eprintln!("onyx-launch: {message}");
    }
    exit_code(result)
}

/// Maps the launch result onto the process exit code: any failure to hand the launch
/// over or spawn `onyx.exe` must be visible to launchers and scripts.
fn exit_code(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn run() -> Result<(), String> {
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match classify_args(&raw_args) {
        StubAction::ForwardOrSpawn { path } => {
            if onyx_windows::try_send_to_existing_instance(path.as_deref()) {
                return Ok(());
            }
            spawn_onyx(&raw_args)?;
        }
        StubAction::Background => {
            if onyx_windows::is_existing_instance_running() {
                return Ok(());
            }
            spawn_onyx(&raw_args)?;
        }
        StubAction::ShellPassthrough(target) => {
            Command::new("explorer.exe")
                .arg(target)
                .spawn()
                .map(|_| ())
                .map_err(|err| format!("could not start explorer.exe: {err}"))?;
        }
        StubAction::SpawnDirect => {
            spawn_onyx(&raw_args)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn classifies_common_launch_arguments() {
        assert_eq!(
            classify_args(&os(&[])),
            StubAction::ForwardOrSpawn { path: None }
        );
        assert_eq!(
            classify_args(&os(&["--background"])),
            StubAction::Background
        );
        assert_eq!(
            classify_args(&os(&["--new-window"])),
            StubAction::SpawnDirect
        );
        assert_eq!(
            classify_args(&os(&["C:\""])),
            StubAction::ForwardOrSpawn {
                path: Some(PathBuf::from("C:\\"))
            }
        );
        assert_eq!(
            classify_args(&os(&[RECYCLE_BIN_CLSID])),
            StubAction::ForwardOrSpawn {
                path: Some(PathBuf::from("shell:RecycleBinFolder"))
            }
        );
        assert_eq!(
            classify_args(&os(&[THIS_PC_CLSID])),
            StubAction::ForwardOrSpawn { path: None }
        );
        assert_eq!(
            classify_args(&os(&["::{26EE0668-A00A-44D7-9371-BEB064C98683}"])),
            StubAction::ShellPassthrough("::{26EE0668-A00A-44D7-9371-BEB064C98683}".to_string())
        );
    }

    #[test]
    fn resolves_sibling_onyx_executable() {
        let stub = Path::new(r"C:\Tools\Onyx\onyx-launch.exe");
        assert_eq!(
            sibling_onyx_exe(stub),
            Some(PathBuf::from(r"C:\Tools\Onyx\onyx.exe"))
        );
    }

    #[test]
    fn missing_onyx_exe_fails_instead_of_exiting_zero() {
        // A stub whose sibling was removed must report the failure, so the exit code
        // tells a launcher that nothing was started.
        let stub = Path::new(r"C:\Tools\Onyx\gone\onyx-launch.exe");
        let err = match spawn_sibling_onyx(stub, &[]) {
            Ok(()) => panic!("a missing onyx.exe must not report success"),
            Err(err) => err,
        };
        assert!(err.contains("onyx.exe"), "unexpected error: {err}");
        assert_eq!(exit_code(Err(err)), ExitCode::FAILURE);
    }

    #[test]
    fn successful_launch_reports_success() {
        assert_eq!(exit_code(Ok(())), ExitCode::SUCCESS);
    }
}
