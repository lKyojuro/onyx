//! Embedded terminal session: shell process, reader thread, parser wiring.

use crate::grid::Screen;
use crate::vt::Parser;
use onyx_core::{OnyxError, OnyxResult};
use onyx_windows::conpty::{ConPtySession, PtySize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Bytes read from the pseudo console per iteration.
const READ_BUFFER_BYTES: usize = 8_192;

/// Smallest and largest grid the session accepts, so a degenerate panel cannot
/// make the shell unusable.
const MIN_COLS: u16 = 4;
const MIN_ROWS: u16 = 2;
const MAX_COLS: u16 = 500;
const MAX_ROWS: u16 = 200;

/// Grid size of a terminal in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSize {
    /// Default grid for a panel that has not been laid out yet.
    pub const DEFAULT: Self = Self {
        cols: 120,
        rows: 24,
    };

    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.clamp(MIN_COLS, MAX_COLS),
            rows: rows.clamp(MIN_ROWS, MAX_ROWS),
        }
    }

    /// Derives a grid from a pixel viewport and a measured cell size.
    #[must_use]
    pub fn from_pixels(width_px: f32, height_px: f32, cell_w_px: f32, cell_h_px: f32) -> Self {
        if !width_px.is_finite() || !height_px.is_finite() || cell_w_px <= 0.0 || cell_h_px <= 0.0 {
            return Self::DEFAULT;
        }
        let cols = (width_px / cell_w_px).floor();
        let rows = (height_px / cell_h_px).floor();
        let cols = if cols.is_finite() && cols > 0.0 {
            u16::try_from(cols as u32).unwrap_or(MAX_COLS)
        } else {
            Self::DEFAULT.cols
        };
        let rows = if rows.is_finite() && rows > 0.0 {
            u16::try_from(rows as u32).unwrap_or(MAX_ROWS)
        } else {
            Self::DEFAULT.rows
        };
        Self::new(cols, rows)
    }

    #[must_use]
    pub const fn pty_size(self) -> PtySize {
        PtySize {
            cols: self.cols,
            rows: self.rows,
        }
    }
}

/// Shell a session runs inside its pseudo console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellKind {
    /// PowerShell 7 when installed, otherwise Windows PowerShell.
    #[default]
    PowerShell,
    /// `cmd.exe`.
    Cmd,
}

impl ShellKind {
    /// Maps the `terminal` config value (`"wt"`, `"pwsh"`, `"cmd"`) to an embedded shell.
    ///
    /// Windows Terminal cannot host a pseudo console, so `"wt"` falls back to PowerShell.
    #[must_use]
    pub fn from_config(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command-prompt" => Self::Cmd,
            _ => Self::PowerShell,
        }
    }

    /// Executable and arguments for this shell.
    fn command(self) -> (String, Vec<String>) {
        match self {
            Self::Cmd => ("cmd.exe".to_string(), Vec::new()),
            Self::PowerShell => {
                let executable = if which_on_path("pwsh.exe").is_some() {
                    "pwsh.exe"
                } else {
                    "powershell.exe"
                };
                (
                    executable.to_string(),
                    vec![
                        "-NoLogo".to_string(),
                        "-NoExit".to_string(),
                        "-ExecutionPolicy".to_string(),
                        "Bypass".to_string(),
                    ],
                )
            }
        }
    }

    /// Human readable name for the panel header.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Cmd => "Command Prompt",
        }
    }
}

/// Resolves an executable name against `PATH`.
fn which_on_path(executable: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(executable))
        .find(|candidate| candidate.is_file())
}

/// A running shell with its screen.
///
/// Output is parsed on a dedicated reader thread into a shared [`Screen`]; the UI
/// never blocks on the pseudo console. [`TerminalSession::generation`] changes whenever
/// new output landed, so a renderer can skip work on unchanged frames.
#[derive(Debug)]
pub struct TerminalSession {
    pty: Mutex<Option<ConPtySession>>,
    screen: Arc<Mutex<Screen>>,
    generation: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
    shell: ShellKind,
    size: TerminalSize,
}

impl TerminalSession {
    /// Spawns `shell` inside a pseudo console rooted at `cwd`.
    pub fn spawn(cwd: &Path, shell: ShellKind, size: TerminalSize) -> OnyxResult<Self> {
        if !cwd.is_dir() {
            return Err(OnyxError::NotFound {
                path: cwd.to_path_buf(),
            });
        }
        let (program, args) = shell.command();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut pty = ConPtySession::spawn(&program, &args, cwd, size.pty_size())?;
        let reader = pty.take_reader().ok_or_else(|| OnyxError::Platform {
            message: "pseudo console produced no output pipe".to_string(),
        })?;

        let screen = Arc::new(Mutex::new(Screen::new(size.cols, size.rows)));
        let generation = Arc::new(AtomicU64::new(1));
        let exited = Arc::new(AtomicBool::new(false));
        spawn_reader(
            reader,
            Arc::clone(&screen),
            Arc::clone(&generation),
            Arc::clone(&exited),
        );

        Ok(Self {
            pty: Mutex::new(Some(pty)),
            screen,
            generation,
            exited,
            shell,
            size,
        })
    }

    /// Shell this session runs.
    #[must_use]
    pub fn shell(&self) -> ShellKind {
        self.shell
    }

    /// Current grid size.
    #[must_use]
    pub fn size(&self) -> TerminalSize {
        self.size
    }

    /// Writes user input to the shell's stdin.
    pub fn write(&self, bytes: &[u8]) -> OnyxResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.lock_pty()
            .as_mut()
            .map_or(Ok(()), |pty| pty.write(bytes))
    }

    /// Resizes the grid and the pseudo console; no-op for equal sizes.
    pub fn resize(&mut self, size: TerminalSize) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.lock_screen().resize(size.cols, size.rows);
        if let Some(pty) = self.lock_pty().as_mut()
            && let Err(error) = pty.resize(size.pty_size())
        {
            tracing::warn!(%error, "failed to resize the pseudo console");
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Monotonic counter bumped on every screen change.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Runs `read` against the screen under the session lock.
    pub fn with_screen<R>(&self, read: impl FnOnce(&Screen) -> R) -> R {
        read(&self.lock_screen())
    }

    /// Scrolling is a screen mutation; kept here so the UI never touches the lock type.
    pub fn scroll_screen(&self, delta: i32) -> bool {
        let moved = self.lock_screen().scroll(delta);
        if moved {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        moved
    }

    /// Whether the shell process has terminated.
    #[must_use]
    pub fn is_exited(&self) -> bool {
        self.exited.load(Ordering::Relaxed)
    }

    /// Polls the shell process, latching the exit flag once it has terminated.
    ///
    /// Output EOF is not an exit signal: conhost owns the output pipe's write end and only
    /// closes it when the pseudo console closes, so a shell that exits on its own (a typed
    /// `exit`) is invisible to the reader thread. Callers that poll for screen changes call
    /// this alongside [`Self::generation`].
    pub fn poll_exited(&self) -> bool {
        if self.exited.load(Ordering::Relaxed) {
            return true;
        }
        let code = self.lock_pty().as_mut().and_then(ConPtySession::try_wait);
        if code.is_some() {
            self.exited.store(true, Ordering::Relaxed);
        }
        code.is_some()
    }

    /// Terminates the shell and releases the pseudo console.
    pub fn kill(&self) {
        if let Some(pty) = self.lock_pty().take() {
            drop(pty);
        }
        self.exited.store(true, Ordering::Relaxed);
    }

    fn lock_pty(&self) -> MutexGuard<'_, Option<ConPtySession>> {
        self.pty.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn lock_screen(&self) -> MutexGuard<'_, Screen> {
        self.screen
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Reader thread: pulls pseudo console output into the screen through the parser.
fn spawn_reader(
    mut reader: std::fs::File,
    screen: Arc<Mutex<Screen>>,
    generation: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
) {
    let reader_exited = Arc::clone(&exited);
    let spawned = std::thread::Builder::new()
        .name("onyx-terminal-reader".to_string())
        .spawn(move || {
            let mut parser = Parser::new();
            let mut buffer = [0u8; READ_BUFFER_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        let mut screen = screen.lock().unwrap_or_else(|error| error.into_inner());
                        parser.advance(&mut screen, &buffer[..read]);
                        drop(screen);
                        generation.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            reader_exited.store(true, Ordering::Relaxed);
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "failed to start the terminal reader thread");
        exited.store(true, Ordering::Relaxed);
    }
}
