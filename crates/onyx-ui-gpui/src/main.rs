#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

mod components;
mod explorer;
mod icons;
mod led_pill;
mod search_index;
mod theme;

use explorer::{
    StartupBootstrap, default_initial_path, open_explorer_window, start_preflight_enumeration,
};
use onyx_config::ConfigStore;
use onyx_core::GenerationId;
use onyx_fs::{EnumerationOptions, FsEngine};
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;

type AppResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

const MIN_ASYNC_WORKERS: usize = 2;
const MAX_ASYNC_WORKERS: usize = 4;
const MAX_BLOCKING_THREADS: usize = 32;

const RECYCLE_BIN_CLSID: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
const THIS_PC_CLSID: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// Parameters of a window launch, after single-instance forwarding was skipped.
#[derive(Debug, Default)]
struct WindowLaunch {
    /// Path given on the command line, forwarded to the running instance.
    explicit_path: Option<PathBuf>,
    /// Open a window even when an instance already listens on the IPC pipe.
    new_window: bool,
    /// Start warm in the background without stealing the foreground.
    background: bool,
}

#[derive(Debug)]
enum Launch {
    Version,
    Smoke,
    RestoreExplorerDefaults,
    UninstallCleanup,
    ShellPassthrough(String),
    Window(WindowLaunch),
}

fn launch_mode() -> AppResult<Launch> {
    let mut launch = WindowLaunch::default();
    let mut args = std::env::args_os().skip(1);
    let mut mode = None;
    while let Some(arg) = args.next() {
        let Some(flag) = arg.to_str() else {
            set_explicit_path(&mut launch, arg.into())?;
            continue;
        };
        match flag {
            "--version" | "-V" => mode = Some(Launch::Version),
            "--smoke-test" => mode = Some(Launch::Smoke),
            "--restore-explorer-defaults" => mode = Some(Launch::RestoreExplorerDefaults),
            "--uninstall-cleanup" => mode = Some(Launch::UninstallCleanup),
            "--new-window" => launch.new_window = true,
            "--background" => launch.background = true,
            "--" => {
                let path = args.next().ok_or("missing path after --")?;
                set_explicit_path(&mut launch, path.into())?;
            }
            _ if flag.starts_with('-') => return Err(format!("unknown option: {flag}").into()),
            _ => set_explicit_path(&mut launch, arg.into())?,
        }
    }

    if let Some(mode) = mode {
        if launch.explicit_path.is_some() || launch.new_window || launch.background {
            return Err("standalone mode flags do not take a path or window flags".into());
        }
        return Ok(mode);
    }

    if let Some(raw_path) = launch.explicit_path.as_ref() {
        let raw_str = raw_path.to_string_lossy();
        let cleaned = normalize_shell_arg(&raw_str);
        if cleaned.eq_ignore_ascii_case(RECYCLE_BIN_CLSID) {
            launch.explicit_path = Some(PathBuf::from("shell:RecycleBinFolder"));
        } else if cleaned.eq_ignore_ascii_case(THIS_PC_CLSID) {
            launch.explicit_path = None;
        } else if cleaned.starts_with("::") {
            return Ok(Launch::ShellPassthrough(cleaned));
        } else if cleaned != raw_str {
            launch.explicit_path = Some(PathBuf::from(cleaned));
        }
    }

    Ok(Launch::Window(launch))
}

/// Cleans trailing quotes produced when Windows Shell passes `"C:\"` as `"\"C:\\\""` -> `C:\"`.
fn normalize_shell_arg(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

fn set_explicit_path(launch: &mut WindowLaunch, path: PathBuf) -> AppResult<()> {
    if launch.explicit_path.replace(path).is_some() {
        return Err("only one path can be opened per launch".into());
    }
    Ok(())
}

fn async_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(MIN_ASYNC_WORKERS, |n| n.get())
        .clamp(MIN_ASYNC_WORKERS, MAX_ASYNC_WORKERS)
}

fn build_runtime() -> AppResult<Arc<Runtime>> {
    Ok(Arc::new(
        Builder::new_multi_thread()
            .worker_threads(async_worker_threads())
            .max_blocking_threads(MAX_BLOCKING_THREADS)
            .enable_all()
            .build()?,
    ))
}

fn main() -> AppResult<()> {
    onyx_windows::attach_parent_console();
    let mode = launch_mode()?;

    match mode {
        Launch::Version => {
            println!("onyx {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Launch::Smoke => build_runtime()?.block_on(smoke_test()),
        Launch::RestoreExplorerDefaults => {
            onyx_windows::restore_windows_explorer_defaults()?;
            println!("Restored previous Windows Explorer / Win+E defaults.");
            Ok(())
        }
        Launch::UninstallCleanup => {
            let _ = onyx_windows::restore_windows_explorer_defaults();
            let _ = onyx_windows::set_launch_at_startup(false);
            let _ = onyx_operations::cleanup_archive_preview_temp_root(
                &onyx_operations::archive_preview_temp_root(),
            );
            Ok(())
        }
        Launch::ShellPassthrough(target) => {
            let _ = std::process::Command::new("explorer.exe")
                .arg(target)
                .spawn();
            Ok(())
        }
        Launch::Window(launch) => {
            // Warm re-launch: a running Onyx takes the path and this process exits
            // before the Tokio runtime or the GPUI application exists, so a second
            // launch costs one `CreateFileW` on the IPC pipe.
            if !launch.new_window {
                if launch.background {
                    if onyx_windows::is_existing_instance_running() {
                        return Ok(());
                    }
                } else if onyx_windows::try_send_to_existing_instance(
                    launch.explicit_path.as_deref(),
                ) {
                    return Ok(());
                }
            }

            let is_primary_window =
                !launch.new_window || !onyx_windows::is_existing_instance_running();
            // Cache hygiene: only the primary window owns the archive-preview cache, so a
            // `--new-window` sibling never clears members the owning window is showing.
            if is_primary_window {
                let _ = onyx_operations::cleanup_archive_preview_temp_root(
                    &onyx_operations::archive_preview_temp_root(),
                );
            }
            let runtime = build_runtime()?;
            let initial_path = default_initial_path(launch.explicit_path);

            // Synchronously read persisted theme, layout, and window bounds (<1 ms)
            // before GPUI creates the window to eliminate any Frame 1 flash.
            let config_store = ConfigStore::default_location();
            let initial_config = config_store.load_config();
            let initial_session = config_store.load_session();

            // Start enumerating the initial folder on Tokio concurrently while
            // GPUI initializes DirectX and opens the window.
            let preflight = start_preflight_enumeration(&runtime, &initial_path, &initial_config);

            let bootstrap = StartupBootstrap {
                config_store,
                initial_config,
                initial_session,
                preflight,
                started_in_background: launch.background,
                is_primary_window,
            };
            run_window(runtime, initial_path, bootstrap);
            if is_primary_window {
                let _ = onyx_operations::cleanup_archive_preview_temp_root(
                    &onyx_operations::archive_preview_temp_root(),
                );
            }
            Ok(())
        }
    }
}

async fn smoke_test() -> AppResult<()> {
    let dir = std::env::current_dir().unwrap_or_else(|_| default_initial_path(None));
    let cancel = CancellationToken::new();
    let entries = FsEngine::new()
        .enumerate_dir(
            dir.clone(),
            GenerationId::new(1),
            EnumerationOptions::default(),
            cancel,
        )
        .await?;
    println!(
        "smoke-test: ok | backend=gpui-fast path={} entries={}",
        dir.display(),
        entries.len()
    );
    Ok(())
}

fn run_window(runtime: Arc<Runtime>, initial_path: PathBuf, bootstrap: StartupBootstrap) {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        if let Err(err) = open_explorer_window(runtime, initial_path, bootstrap, cx) {
            eprintln!("failed to open Onyx GPUI window: {err}");
            cx.quit();
        }
    });
}
