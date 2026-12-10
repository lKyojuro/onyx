//! Embedded terminal session: shell process, reader thread, writer thread, parser wiring.

use crate::grid::{PromptState, Screen};
use crate::vt::Parser;
use onyx_core::{OnyxError, OnyxResult};
use onyx_windows::conpty::{ConPtySession, PtySize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Bytes read from the pseudo console per iteration.
const READ_BUFFER_BYTES: usize = 8_192;

/// Bytes of input a session buffers for the writer thread before [`TerminalSession::write`]
/// reports a full queue.
///
/// The bound exists so a shell that stops reading its stdin cannot make the queue grow without
/// limit; 1 MiB is above anything a keystroke or an ordinary paste needs and far below the
/// multi-megabyte measurements that made a blocking write freeze the window.
const INPUT_QUEUE_BYTES: usize = 1024 * 1024;

/// Messages a session buffers for the writer thread, so a burst of single keystrokes is bounded
/// even when it stays under [`INPUT_QUEUE_BYTES`].
const INPUT_QUEUE_MESSAGES: usize = 1024;

/// Largest block the writer thread hands to one write on the shell's stdin.
///
/// A multi-megabyte paste therefore reaches the pipe in pieces: a dead or closing pipe fails the
/// first chunk instead of after the whole payload, and every step leaves room for the writer to
/// notice that it has been shut down.
const INPUT_CHUNK_BYTES: usize = 64 * 1024;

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

/// PowerShell startup script that installs the Onyx prompt hook.
///
/// It is handed to the shell as the single argument of `-Command`, next to `-NoLogo -NoExit`, so
/// it runs once the profile has loaded and before the first prompt is printed. Three statements:
///
/// 1. Save whatever `prompt` the profile installed. PowerShell always defines one (the host's
///    default `PS C:\dir> `), so this never comes up empty, and wrapping it keeps a user's custom
///    prompt — including an Oh My Posh / Starship one — intact.
/// 2. `__onyxUrl` turns a path into the `file:` URL of an OSC 7 sequence through `[uri]`, which
///    percent-encodes spaces and non-ASCII bytes as UTF-8 and knows about UNC paths; only the empty
///    host has to be rewritten to `localhost`.
/// 3. The new `prompt` emits, in this order, `ESC ] 133 ; A BEL` (prompt begins, which the parser
///    reads as [`PromptState::Ready`]), `ESC ] 7 ; file://<host>/<cwd> BEL` (the working
///    directory) and then the saved prompt text. `[char]27`/`[char]7` stand in for the `` `e ``
///    escape, which Windows PowerShell 5.1 does not have, so one hook covers `pwsh.exe` and
///    `powershell.exe`.
///
/// A non-filesystem provider (the registry, a certificate store) has no path to report, so it emits
/// only the prompt marker and the last reported directory stays in place.
///
/// The text holds no double quote and no backslash: `onyx-windows` builds the command line itself
/// and would have to escape both, and an argument without them is quoted and passed through
/// verbatim, which is why this survives the trip into the child process unchanged.
const POWERSHELL_PROMPT_HOOK: &str = concat!(
    // Capture the profile's prompt function before replacing it.
    "$global:__onyxPrompt=$function:prompt;",
    // Path -> OSC 7 URL. `[uri]` escapes the path and fills in the UNC host.
    "function global:__onyxUrl([string]$p){try{$u=[uri]::new($p);$s=$u.AbsoluteUri;",
    "if($s.StartsWith('file:///')){$s='file://localhost/'+$s.Substring(8)};return $s}",
    "catch{return 'file://localhost/'}};",
    // The hook: prompt marker, working directory, then the wrapped prompt text.
    "function global:prompt{$e=[char]27;$b=[char]7;",
    "$c=$ExecutionContext.SessionState.Path.CurrentLocation;",
    "$t='';if($global:__onyxPrompt){$t=& $global:__onyxPrompt};if($null -eq $t){$t=''};",
    "$o=$e+']133;A'+$b;",
    "if($c.Provider.Name -eq 'FileSystem'){$o=$o+$e+']7;'+(__onyxUrl $c.Path)+$b};",
    "$o+$t}",
);

impl ShellKind {
    /// Maps the `terminal` config value (`"auto"`, `"wt"`, `"pwsh"`, `"cmd"`) to an embedded
    /// shell.
    ///
    /// `"auto"` and `"wt"` both mean "the best shell this host can run": Windows Terminal cannot
    /// host a pseudo console, so both resolve to PowerShell, which starts `pwsh.exe` when it is on
    /// `PATH` and falls back to `powershell.exe`. `"cmd"`/`"command-prompt"` select `cmd.exe`, and
    /// an unknown value keeps that PowerShell default rather than failing the panel.
    #[must_use]
    pub fn from_config(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command-prompt" => Self::Cmd,
            _ => Self::PowerShell,
        }
    }

    /// Executable and arguments for this shell.
    ///
    /// PowerShell gets a `-Command` prompt hook so the parser learns the working directory and the
    /// prompt state (see [`POWERSHELL_PROMPT_HOOK`]). `cmd.exe` has no equivalent hook — it offers
    /// no prompt function to override and `PROMPT` can only emit literal text, not the current
    /// directory as an escape sequence — so a `cmd.exe` session reports neither and the UI falls
    /// back to its own folder heuristic for it.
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
                        "-Command".to_string(),
                        POWERSHELL_PROMPT_HOOK.to_string(),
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

/// Host an OSC 7 `file:` URL carries for a local path.
///
/// `localhost` rather than an empty host: Windows Terminal, VS Code and the xterm convention all
/// report a host, and the parser only needs the path back.
const FILE_URL_HOST: &str = "localhost";

/// Strips a Win32 verbatim prefix, so `\\?\C:\dir` reports the same URL as `C:\dir`.
fn strip_verbatim_prefix(path: &str) -> &str {
    path.strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\\.\"))
        .unwrap_or(path)
}

/// Appends `text` percent-encoded, leaving the RFC 3986 unreserved set alone.
///
/// Multi-byte characters are encoded byte by byte, which is the UTF-8 percent-encoding the OSC 7
/// URL expects: `ü` becomes `%C3%BC`.
fn push_percent_encoded(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
}

/// Whether a path segment is a drive prefix such as `C:`.
fn is_drive_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(letter), Some(':'), None) if letter.is_ascii_alphabetic()
    )
}

/// Queue between the caller and the thread that writes to the shell's stdin.
///
/// A write into the pseudo console's input pipe blocks as soon as the pipe is full, which happens
/// with any shell that is busy or not reading its stdin and with any large paste. [`write`] used
/// to do that itself, from the key and paste handlers, and froze the window with it (measured:
/// 8.9 s for a 4 MiB paste, 29.8 s for 16 MiB against a child that never reads). The queue below
/// decouples the two: the writer thread owns the input pipe, so enqueueing never touches the
/// pseudo console and never blocks.
///
/// Both bounds are deliberate — [`INPUT_QUEUE_MESSAGES`] for a burst of keystrokes,
/// [`INPUT_QUEUE_BYTES`] for the bytes in flight. The byte bound limits the *backlog*, not a
/// single message: one write larger than the bound is still accepted while the queue is empty, so
/// a large paste is never rejected, and the queue can hold at most the bound plus that one write.
///
/// [`write`]: StdinWriter::send
#[derive(Debug)]
struct StdinWriter {
    state: Mutex<WriterState>,
    /// Bytes enqueued but not yet written, shared with the writer thread.
    queued_bytes: Arc<AtomicUsize>,
}

/// The two moving parts of [`StdinWriter`], behind one lock.
#[derive(Debug)]
struct WriterState {
    /// `Some` until the writer is shut down; dropping it makes the writer thread's `recv` fail,
    /// which ends that thread as soon as it is not parked in a write.
    sender: Option<SyncSender<Vec<u8>>>,
    /// The writer thread, joined by whoever releases the session.
    thread: Option<JoinHandle<()>>,
}

impl StdinWriter {
    /// Starts a thread that drains `sink`.
    fn spawn(sink: Box<dyn Write + Send>) -> OnyxResult<Self> {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Vec<u8>>(INPUT_QUEUE_MESSAGES);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let writer_bytes = Arc::clone(&queued_bytes);
        let spawned = std::thread::Builder::new()
            .name("onyx-terminal-writer".to_string())
            .spawn(move || writer_loop(sink, &receiver, &writer_bytes));
        match spawned {
            Ok(thread) => Ok(Self {
                state: Mutex::new(WriterState {
                    sender: Some(sender),
                    thread: Some(thread),
                }),
                queued_bytes,
            }),
            Err(error) => Err(OnyxError::Platform {
                message: format!("failed to start the terminal writer thread: {error}"),
            }),
        }
    }

    /// Queues `bytes` for the shell, or reports why they were not queued.
    ///
    /// Never blocks and never touches the input pipe.
    fn send(&self, bytes: &[u8]) -> OnyxResult<()> {
        let length = bytes.len();
        if !self.reserve(length) {
            return Err(queue_full_error(
                length,
                self.queued_bytes.load(Ordering::Relaxed),
            ));
        }
        let state = self.lock();
        let Some(sender) = state.sender.as_ref() else {
            self.release(length);
            return Err(session_gone_error(length));
        };
        match sender.try_send(bytes.to_vec()) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.release(length);
                Err(queue_full_error(
                    length,
                    self.queued_bytes.load(Ordering::Relaxed),
                ))
            }
            Err(TrySendError::Disconnected(_)) => {
                self.release(length);
                Err(session_gone_error(length))
            }
        }
    }

    /// Stops accepting input and hands the writer thread to the caller to join.
    ///
    /// Returning the handle instead of joining here keeps the caller — the UI thread — free: the
    /// thread is parked in a write at worst, and only ends once the pipe gives way.
    fn shutdown(&self) -> Option<JoinHandle<()>> {
        let mut state = self.lock();
        // Dropping the sender is the shutdown signal: `recv` fails and the loop ends.
        state.sender = None;
        state.thread.take()
    }

    /// Claims `length` bytes of the queue budget, or reports that the queue is full.
    fn reserve(&self, length: usize) -> bool {
        let mut queued = self.queued_bytes.load(Ordering::Relaxed);
        loop {
            // An empty queue accepts any single write, so a paste larger than the bound is never
            // rejected outright.
            if queued > 0 && queued.saturating_add(length) > INPUT_QUEUE_BYTES {
                return false;
            }
            match self.queued_bytes.compare_exchange_weak(
                queued,
                queued.saturating_add(length),
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => queued = actual,
            }
        }
    }

    /// Gives `length` bytes of the queue budget back.
    fn release(&self, length: usize) {
        let _ = self
            .queued_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |queued| {
                Some(queued.saturating_sub(length))
            });
    }

    fn lock(&self) -> MutexGuard<'_, WriterState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Writer thread: drains the queue into the shell's stdin until the queue or the pipe ends.
fn writer_loop(
    mut sink: Box<dyn Write + Send>,
    receiver: &Receiver<Vec<u8>>,
    queued_bytes: &AtomicUsize,
) {
    while let Ok(bytes) = receiver.recv() {
        let mut failure = None;
        for chunk in bytes.chunks(INPUT_CHUNK_BYTES) {
            if let Err(error) = sink.write_all(chunk) {
                failure = Some(error);
                break;
            }
        }
        let _ = queued_bytes.fetch_update(Ordering::AcqRel, Ordering::Relaxed, |queued| {
            Some(queued.saturating_sub(bytes.len()))
        });
        if let Some(error) = failure {
            // A closed input pipe is the normal way a session ends, so this is not an error the
            // user needs to see; the next `write` reports it with a message they can read.
            tracing::debug!(%error, "the terminal writer stopped: the shell input pipe is closed");
            break;
        }
    }
    // Nothing more can be delivered, so a later write must not claim the queue is merely full.
    queued_bytes.store(0, Ordering::Release);
}

/// Error for input that could not be queued because the backlog is full.
fn queue_full_error(length: usize, queued: usize) -> OnyxError {
    OnyxError::Platform {
        message: format!(
            "the shell is not reading its input: {queued} bytes are still queued, \
             so {length} bytes were not delivered"
        ),
    }
}

/// Error for input sent to a session that has already ended.
fn session_gone_error(length: usize) -> OnyxError {
    OnyxError::Platform {
        message: format!(
            "the terminal session has ended, so {length} bytes of input were not delivered"
        ),
    }
}

/// Releases a pseudo console and its writer thread off the calling thread.
///
/// `ClosePseudoConsole` is synchronous and can stall while `conhost` tears itself down (measured
/// at 2.7 ms with a deliberately full output pipe, and unbounded in principle), and this session
/// calls it from the UI thread — on `kill`, on `Drop` and from [`TerminalSession::poll_exited`].
/// Both are therefore handed to a short-lived worker that does two things in order:
///
/// 1. drop the console, which closes `conhost`, its pipes and the process handle — the output
///    pipe reaching EOF there is also what releases the reader thread from `ReadFile`;
/// 2. join the writer thread, whose `WriteFile` fails once the pipe's read end is gone with
///    `conhost`, so it cannot outlive the shell.
///
/// If the worker cannot be started, dropping the closure closes both inline on the calling
/// thread: slower, never wrong.
fn release_off_thread(pty: Option<ConPtySession>, writer: Option<JoinHandle<()>>) {
    if pty.is_none() && writer.is_none() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("onyx-terminal-teardown".to_string())
        .spawn(move || {
            drop(pty);
            if let Some(writer) = writer {
                let _ = writer.join();
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(
            %error,
            "failed to start the terminal teardown thread; released the console inline"
        );
    }
}

/// A running shell with its screen.
///
/// Output is parsed on a dedicated reader thread into a shared [`Screen`]; input goes through a
/// queue to a writer thread that owns the pseudo console's input pipe. The UI never blocks on
/// either: [`TerminalSession::generation`] changes whenever new output landed, so a renderer can
/// skip work on unchanged frames.
#[derive(Debug)]
pub struct TerminalSession {
    pty: Mutex<Option<ConPtySession>>,
    writer: StdinWriter,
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
        // The writer thread takes the input pipe, so no session lock is ever held across a write.
        let stdin = pty.take_writer().ok_or_else(|| OnyxError::Platform {
            message: "pseudo console produced no input pipe".to_string(),
        })?;
        // Failing here drops `pty`, which closes the console again: no handle is left behind.
        let writer = StdinWriter::spawn(Box::new(stdin))?;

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
            writer,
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

    /// Working directory the shell last reported through an OSC 7 sequence.
    ///
    /// Read straight out of the [`Screen`] — one lock, no cached copy, so the value is as fresh as
    /// the parser — and `None` until the shell has printed its first prompt, for a `cmd.exe`
    /// session (which has no prompt hook), and while the shell sits in a non-filesystem provider
    /// such as the registry.
    #[must_use]
    pub fn reported_cwd(&self) -> Option<PathBuf> {
        self.lock_screen().reported_cwd().map(Path::to_path_buf)
    }

    /// Prompt state the screen last saw, from the shell's OSC 133 marker.
    ///
    /// [`PromptState::Ready`] means the shell printed a prompt and is waiting for input, which is
    /// the only moment a `cd` may be typed into it; [`PromptState::Unknown`] is everything before
    /// the first prompt and every `cmd.exe` session.
    #[must_use]
    pub fn prompt_state(&self) -> PromptState {
        self.lock_screen().prompt_state()
    }

    /// Encodes `path` as the `file:` URL an OSC 7 sequence carries.
    ///
    /// This is the reference for what [`Self::reported_cwd`] hands back and what the injected
    /// PowerShell hook emits: separators become `/`, the drive letter is preceded by `/` and is the
    /// only segment whose `:` stays literal, everything outside the unreserved set is
    /// percent-encoded as UTF-8 (space becomes `%20`, `ü` becomes `%C3%BC`), and the host is
    /// `localhost`. A UNC path keeps its server as the host (`\\server\share\dir` becomes
    /// `file://server/share/dir`), and a verbatim `\\?\` prefix is dropped.
    ///
    /// The hook itself leans on .NET's `[uri]` escaping, which leaves more characters alone
    /// (`+`, `;`, `,`, and the sub-delimiters); this encoder escapes anything that is not
    /// unreserved. Both spellings decode to the same path, so the difference never reaches the UI.
    #[must_use]
    pub fn osc7_file_url(path: &Path) -> String {
        let raw = path.to_string_lossy();
        let forward = strip_verbatim_prefix(&raw).replace('\\', "/");
        let trimmed = forward.trim_end_matches('/');
        let trailing_slash = trimmed.len() != forward.len();
        let segments: Vec<&str> = trimmed
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();

        let mut url = String::from("file://");
        let rest: &[&str] = if forward.starts_with("//") {
            match segments.split_first() {
                Some((server, rest)) => {
                    push_percent_encoded(&mut url, server);
                    rest
                }
                None => {
                    url.push_str(FILE_URL_HOST);
                    &[]
                }
            }
        } else {
            url.push_str(FILE_URL_HOST);
            &segments
        };

        if rest.is_empty() {
            url.push('/');
        }
        for segment in rest {
            url.push('/');
            if is_drive_segment(segment) {
                url.push_str(segment);
            } else {
                push_percent_encoded(&mut url, segment);
            }
        }
        if trailing_slash && !url.ends_with('/') {
            url.push('/');
        }
        url
    }

    /// Writes user input to the shell's stdin.
    ///
    /// Returns once the bytes are queued — the call never touches the pseudo console, so a shell
    /// that has stopped reading its input cannot block the caller, which is the UI thread.
    ///
    /// An error means the input was **not** delivered and is worth showing to the user: the
    /// session has already ended, or the shell is not reading and the queue is full. An empty
    /// write carries no input and always succeeds.
    pub fn write(&self, bytes: &[u8]) -> OnyxResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.exited.load(Ordering::Relaxed) {
            return Err(session_gone_error(bytes.len()));
        }
        self.writer.send(bytes)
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

    /// Polls the shell process, latching the exit flag and releasing the console once it ended.
    ///
    /// Output EOF is not an exit signal: conhost owns the output pipe's write end and only closes
    /// it when the pseudo console closes, so a shell that exits on its own (a typed `exit`) is
    /// invisible to the reader thread. Polling the process is the signal, and closing the console
    /// once it fired is what actually ends conhost, the reader thread and the input pipe; without
    /// it all three keep the pseudo console alive until the session is killed or dropped.
    ///
    /// Idempotent: the console and the writer are taken out of the session, so a second call — or
    /// a later `kill`/`Drop` — finds nothing left to release and just reports the latched state.
    /// Callers that poll for screen changes call this alongside [`Self::generation`].
    pub fn poll_exited(&self) -> bool {
        if self.exited.load(Ordering::Relaxed) {
            return true;
        }
        let code = self.lock_pty().as_mut().and_then(ConPtySession::try_wait);
        if code.is_some() {
            self.exited.store(true, Ordering::Relaxed);
            self.release_console();
            return true;
        }
        // `kill` or the reader thread can latch the exit between the two checks above.
        self.exited.load(Ordering::Relaxed)
    }

    /// Terminates the shell and releases the pseudo console.
    ///
    /// The shell is terminated before this returns — in microseconds, so a session that is
    /// dropped on the way out of the app never leaves its shell behind — while `conhost`, both
    /// pipe ends and the writer thread are released on a worker (see [`release_off_thread`]), so
    /// the blocking part of the teardown never runs on the caller's thread.
    pub fn kill(&self) {
        self.exited.store(true, Ordering::Relaxed);
        if let Some(pty) = self.lock_pty().as_mut() {
            pty.terminate();
        }
        self.release_console();
    }

    /// Takes the console and the writer out of the session and releases both off this thread.
    ///
    /// The `take`s make the release idempotent: whichever caller gets there first owns it, and
    /// every later one sees `None`.
    fn release_console(&self) {
        let pty = self.lock_pty().take();
        let writer = self.writer.shutdown();
        release_off_thread(pty, writer);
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
        // `kill` terminates the shell inline and releases the console on a worker, so a session
        // dropped while the app shuts down cannot leave its shell running even if the worker is
        // cut off by the process exiting.
        self.kill();
    }
}

/// Reader thread: pulls pseudo console output into the screen through the parser.
///
/// Ends on EOF or on a read error — which is how the console closing releases it, since the output
/// pipe only reaches EOF once `conhost` is gone — and latches `exited`, so a session whose console
/// ended on its own never looks alive. Generic over the reader so a test can feed it without a
/// pseudo console.
fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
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
            // The UI notices the end of the output without waiting for the next `poll_exited`.
            generation.fetch_add(1, Ordering::Relaxed);
        });
    if let Err(error) = spawned {
        tracing::error!(%error, "failed to start the terminal reader thread");
        exited.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Writer sink that records everything it is given, standing in for the input pipe.
    #[derive(Debug, Clone, Default)]
    struct RecordingSink(Arc<Mutex<Vec<u8>>>);

    impl Write for RecordingSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl RecordingSink {
        /// Bytes recorded so far.
        fn recorded(&self) -> Vec<u8> {
            self.0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        }
    }

    /// Writer sink that parks inside `write` until it is released, like a shell that stopped
    /// reading its stdin.
    #[derive(Debug)]
    struct BlockingSink {
        release: Arc<AtomicBool>,
    }

    impl Write for BlockingSink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            while !self.release.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Writer sink that fails at once, like a pipe whose console is gone.
    #[derive(Debug)]
    struct ClosedSink;

    impl Write for ClosedSink {
        fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Builds a session over `sink` instead of a pseudo console.
    ///
    /// The console is `None`, exactly like a session whose console was already released, so the
    /// writer queue, the exit latch and the teardown are all testable without a shell.
    fn session_with_sink(sink: impl Write + Send + 'static) -> TerminalSession {
        let size = TerminalSize::new(80, 24);
        let writer = StdinWriter::spawn(Box::new(sink)).expect("start the writer thread");
        TerminalSession {
            pty: Mutex::new(None),
            writer,
            screen: Arc::new(Mutex::new(Screen::new(size.cols, size.rows))),
            generation: Arc::new(AtomicU64::new(1)),
            exited: Arc::new(AtomicBool::new(false)),
            shell: ShellKind::Cmd,
            size,
        }
    }

    /// Waits until `predicate` holds, so no test depends on a fixed sleep.
    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !predicate() {
            assert!(Instant::now() < deadline, "condition never became true");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Input queued on one thread has to reach the sink, byte for byte.
    #[test]
    fn queued_input_reaches_the_writer_sink() {
        let sink = RecordingSink::default();
        let session = session_with_sink(sink.clone());
        session.write(b"echo hi\r").expect("queue input");
        wait_until(|| sink.recorded() == b"echo hi\r");
        assert_eq!(sink.recorded(), b"echo hi\r");
        session.kill();
    }

    /// A paste larger than one chunk has to arrive whole: the chunking must not lose bytes.
    #[test]
    fn a_multi_chunk_write_is_delivered_whole() {
        let sink = RecordingSink::default();
        let session = session_with_sink(sink.clone());
        let payload = vec![b'a'; 3 * INPUT_CHUNK_BYTES + 17];
        session.write(&payload).expect("queue a multi-chunk write");
        wait_until(|| sink.recorded().len() == payload.len());
        assert_eq!(sink.recorded(), payload);
        session.kill();
    }

    /// The point of the writer thread: a shell that stops reading must make `write` report a full
    /// queue instead of blocking the caller.
    #[test]
    fn a_full_queue_is_reported_instead_of_blocking() {
        let release = Arc::new(AtomicBool::new(false));
        let session = session_with_sink(BlockingSink {
            release: Arc::clone(&release),
        });

        // One write larger than the byte bound is accepted while the queue is empty, so a large
        // paste is never dropped outright.
        session
            .write(&vec![b'x'; INPUT_QUEUE_BYTES])
            .expect("an empty queue accepts one write above the byte bound");

        // The writer is parked in the sink, so the backlog stays at the bound and the next write
        // has to be refused rather than block until the shell reads.
        let started = Instant::now();
        let error = session
            .write(b"y")
            .expect_err("a full queue has to be reported");
        let elapsed = started.elapsed();
        assert!(
            matches!(error, OnyxError::Platform { .. }),
            "unexpected error {error:?}"
        );
        assert!(
            error.to_string().contains("not reading"),
            "the message has to say why: {error}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "write blocked for {elapsed:?} instead of reporting the full queue"
        );

        // Let the sink drain so the writer thread can end and the session can be released.
        release.store(true, Ordering::Relaxed);
        session.kill();
    }

    /// A session whose writer is gone must report it instead of accepting input into nothing.
    #[test]
    fn write_reports_a_writer_that_is_gone() {
        let session = session_with_sink(ClosedSink);
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.write(b"x").is_ok() {
            assert!(
                Instant::now() < deadline,
                "input kept being accepted into a dead writer"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let error = session
            .write(b"x")
            .expect_err("a dead writer has to be reported");
        assert!(
            matches!(error, OnyxError::Platform { .. }),
            "unexpected error {error:?}"
        );
        assert!(
            error.to_string().contains("has ended"),
            "the message has to name the end of the session: {error}"
        );
        session.kill();
    }

    /// Input after a kill used to vanish with `Ok(())`; it has to be an error the UI can show.
    #[test]
    fn write_after_a_kill_is_reported() {
        let session = session_with_sink(RecordingSink::default());
        session.kill();
        let error = session
            .write(b"x")
            .expect_err("input after a kill has to be reported");
        assert!(
            matches!(error, OnyxError::Platform { .. }),
            "unexpected error {error:?}"
        );
        assert!(
            error.to_string().contains("has ended"),
            "the message has to name the end of the session: {error}"
        );
        // Nothing was input, so nothing was lost.
        assert!(
            session.write(b"").is_ok(),
            "an empty write carries no input"
        );
    }

    /// `poll_exited` has to latch, stay latched, and release the console exactly once, so that
    /// `kill` and `Drop` cannot close it a second time.
    #[test]
    fn poll_exited_and_kill_release_the_console_once() {
        let session = session_with_sink(RecordingSink::default());
        assert!(
            !session.poll_exited(),
            "a session without a console has nothing to reap"
        );
        session.kill();
        assert!(session.poll_exited(), "the exit has to stay latched");
        assert!(session.poll_exited(), "polling again reports the same exit");
        assert!(session.is_exited());
        // A second kill finds nothing to release and must not panic or close anything twice.
        session.kill();
        assert!(session.is_exited());
        drop(session);
    }

    /// The reader has to parse output and latch the end of the pipe on its own, which is what a
    /// closed pseudo console looks like to it; the generation bump is what wakes the UI.
    #[test]
    fn the_reader_thread_parses_output_and_latches_the_end_of_pipe() {
        let size = TerminalSize::new(20, 4);
        let screen = Arc::new(Mutex::new(Screen::new(size.cols, size.rows)));
        let generation = Arc::new(AtomicU64::new(1));
        let exited = Arc::new(AtomicBool::new(false));
        spawn_reader(
            std::io::Cursor::new(b"onyx".to_vec()),
            Arc::clone(&screen),
            Arc::clone(&generation),
            Arc::clone(&exited),
        );

        wait_until(|| exited.load(Ordering::Relaxed));
        assert!(
            generation.load(Ordering::Relaxed) > 1,
            "the reader has to bump the generation for the UI"
        );
        let row: String = {
            let screen = screen.lock().unwrap_or_else(|error| error.into_inner());
            screen.row(0).iter().map(|cell| cell.ch).collect()
        };
        assert!(row.contains("onyx"), "reader lost the output: {row:?}");
    }

    /// Builds the OSC 7 URL for `path`.
    fn url(path: &str) -> String {
        TerminalSession::osc7_file_url(Path::new(path))
    }

    /// Counts `needle` inside the prompt hook.
    fn occurrences(needle: &str) -> usize {
        POWERSHELL_PROMPT_HOOK.matches(needle).count()
    }

    /// The hook with every single-quoted literal removed.
    ///
    /// Brackets inside a literal — the `]` of the OSC terminators `']133;A'` and `']7;'` — belong to
    /// the escape sequence and must not count as code brackets, and `[char]7;` must not be mistaken
    /// for a directory report.
    fn without_literals() -> String {
        let mut code = String::new();
        let mut inside_literal = false;
        for character in POWERSHELL_PROMPT_HOOK.chars() {
            if character == '\'' {
                inside_literal = !inside_literal;
            } else if !inside_literal {
                code.push(character);
            }
        }
        code
    }

    #[test]
    fn osc7_url_reports_a_local_drive_path() {
        assert_eq!(url(r"C:\Users\zkxkx"), "file://localhost/C:/Users/zkxkx");
        assert_eq!(url("C:/Users/zkxkx"), "file://localhost/C:/Users/zkxkx");
    }

    #[test]
    fn osc7_url_escapes_spaces_and_non_ascii() {
        assert_eq!(url(r"C:\temp\a b"), "file://localhost/C:/temp/a%20b");
        assert_eq!(url("C:\\temp\\über"), "file://localhost/C:/temp/%C3%BCber");
        // A literal `%` or `#` would truncate or corrupt the URL, so both are escaped.
        assert_eq!(url(r"C:\temp\a#b%c"), "file://localhost/C:/temp/a%23b%25c");
    }

    #[test]
    fn osc7_url_keeps_the_root_slash_of_a_drive() {
        assert_eq!(url(r"C:\"), "file://localhost/C:/");
        assert_eq!(url("C:/"), "file://localhost/C:/");
        assert_eq!(url(r"C:\temp\sub\"), "file://localhost/C:/temp/sub/");
    }

    #[test]
    fn osc7_url_reports_unc_paths_with_their_server() {
        assert_eq!(url(r"\\server\share\dir"), "file://server/share/dir");
        assert_eq!(
            url(r"\\server\share dir\a b"),
            "file://server/share%20dir/a%20b"
        );
    }

    #[test]
    fn osc7_url_drops_the_verbatim_prefix() {
        assert_eq!(url(r"\\?\C:\tmp\x y"), "file://localhost/C:/tmp/x%20y");
        assert_eq!(url(r"\\.\C:\tmp"), "file://localhost/C:/tmp");
    }

    #[test]
    fn osc7_url_degrades_gracefully() {
        assert_eq!(url(""), "file://localhost/");
        assert_eq!(url("relative"), "file://localhost/relative");
    }

    #[test]
    fn prompt_hook_emits_each_osc_sequence_once() {
        assert_eq!(occurrences("']133;A'"), 1, "one prompt marker per prompt");
        assert_eq!(occurrences("']7;'"), 1, "one directory report per prompt");
        assert_eq!(
            occurrences("[char]27"),
            1,
            "ESC comes from a single [char]27"
        );
        assert_eq!(occurrences("[char]7"), 1, "BEL comes from a single [char]7");
        assert_eq!(occurrences("__onyxUrl"), 2, "one definition, one call");
        let prompt_at = POWERSHELL_PROMPT_HOOK.find("']133;A'").unwrap();
        let directory_at = POWERSHELL_PROMPT_HOOK.find("']7;'").unwrap();
        assert!(
            prompt_at < directory_at,
            "the prompt marker has to come before the directory"
        );
        assert!(
            POWERSHELL_PROMPT_HOOK.ends_with("$o+$t}"),
            "the prompt text is appended last, after both sequences"
        );
    }

    #[test]
    fn prompt_hook_wraps_the_profile_prompt() {
        assert_eq!(occurrences("$global:__onyxPrompt=$function:prompt"), 1);
        assert_eq!(occurrences("$t=& $global:__onyxPrompt"), 1);
        assert_eq!(
            occurrences("function global:prompt"),
            1,
            "the hook replaces the prompt function exactly once"
        );
    }

    #[test]
    fn prompt_hook_survives_the_command_line_quoting() {
        // `onyx-windows` quotes an argument with the C runtime rules and escapes every double
        // quote and trailing backslash run. A hook with neither needs no escaping, so the child
        // receives exactly this text.
        assert!(!POWERSHELL_PROMPT_HOOK.contains('"'), "no double quotes");
        assert!(!POWERSHELL_PROMPT_HOOK.contains('\\'), "no backslashes");
        assert!(
            POWERSHELL_PROMPT_HOOK.is_ascii(),
            "ASCII text crosses the UTF-16 command line unchanged"
        );
        assert_eq!(
            occurrences("'") % 2,
            0,
            "single quotes have to balance: {}",
            POWERSHELL_PROMPT_HOOK
        );
        let code = without_literals();
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            assert_eq!(
                code.matches(open).count(),
                code.matches(close).count(),
                "{open}{close} have to balance: {}",
                POWERSHELL_PROMPT_HOOK
            );
        }
    }

    #[test]
    fn powershell_command_line_carries_the_hook_once() {
        let (program, args) = ShellKind::PowerShell.command();
        assert!(
            matches!(program.as_str(), "pwsh.exe" | "powershell.exe"),
            "unexpected executable {program}"
        );
        assert_eq!(
            args.iter()
                .filter(|argument| argument.as_str() == "-Command")
                .count(),
            1,
            "one -Command switch"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some(POWERSHELL_PROMPT_HOOK)
        );
        assert!(args.iter().any(|argument| argument == "-NoLogo"));
        assert!(args.iter().any(|argument| argument == "-NoExit"));
    }

    #[test]
    fn cmd_gets_no_prompt_hook() {
        let (program, args) = ShellKind::Cmd.command();
        assert_eq!(program, "cmd.exe");
        assert!(
            args.is_empty(),
            "cmd.exe can report neither directory nor prompt state"
        );
    }

    #[test]
    fn from_config_treats_auto_like_wt() {
        for value in ["auto", "AUTO", " auto ", "wt", "pwsh", "powershell", ""] {
            assert_eq!(
                ShellKind::from_config(value),
                ShellKind::PowerShell,
                "{value:?} should select PowerShell"
            );
        }
        for value in ["cmd", " CMD ", "command-prompt", "Command-Prompt"] {
            assert_eq!(
                ShellKind::from_config(value),
                ShellKind::Cmd,
                "{value:?} should select cmd.exe"
            );
        }
    }

    /// Resolves both directory paths before comparing them so Windows 8.3 aliases match long names.
    fn same_directory(reported: &Path, expected: &Path) -> bool {
        let (Ok(reported), Ok(expected)) = (
            std::fs::canonicalize(reported),
            std::fs::canonicalize(expected),
        ) else {
            return false;
        };
        reported == expected
    }

    /// Renders the visible screen as text, for failure messages.
    fn screen_text(session: &TerminalSession) -> String {
        session.with_screen(|screen| {
            (0..screen.rows())
                .filter_map(|row| {
                    let text: String = screen.row(row).iter().map(|cell| cell.ch).collect();
                    let trimmed = text.trim_end();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                })
                .collect::<Vec<String>>()
                .join("\n")
        })
    }

    /// Whether any cell holds something other than a blank.
    fn has_text(session: &TerminalSession) -> bool {
        session.with_screen(|screen| {
            (0..screen.rows()).any(|row| screen.row(row).iter().any(|cell| cell.ch != ' '))
        })
    }

    /// End-to-end: a real PowerShell has to report its directory and its prompt state on its own.
    ///
    /// Ignored like the other ConPTY smoke tests because it starts a real shell.
    #[test]
    #[ignore = "starts a real PowerShell through ConPTY"]
    fn powershell_reports_its_directory_and_prompt_state() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let started = Instant::now();
        let session =
            TerminalSession::spawn(dir.path(), ShellKind::PowerShell, TerminalSize::DEFAULT)
                .expect("spawn PowerShell in the temporary directory");
        let deadline = started + Duration::from_secs(30);
        let mut first_output = None;
        let mut first_text = None;
        let mut first_ready = None;
        let mut reported = None;
        while Instant::now() < deadline {
            if first_output.is_none() && session.generation() > 1 {
                first_output = Some(started.elapsed());
            }
            if first_text.is_none() && has_text(&session) {
                first_text = Some(started.elapsed());
            }
            if first_ready.is_none() && session.prompt_state() == PromptState::Ready {
                first_ready = Some(started.elapsed());
            }
            match session.reported_cwd() {
                Some(cwd) if same_directory(&cwd, dir.path()) => {
                    reported = Some(cwd);
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        println!(
            "shell={} first_output={:?} first_text={:?} first_ready={:?} reported={:?}",
            session.shell().label(),
            first_output,
            first_text,
            first_ready,
            reported.as_deref()
        );
        let reported = reported.unwrap_or_else(|| {
            panic!(
                "shell never reported {:?}; screen:\n{}",
                dir.path(),
                screen_text(&session)
            )
        });
        assert!(same_directory(&reported, dir.path()));
        assert_eq!(
            session.prompt_state(),
            PromptState::Ready,
            "the prompt hook has to leave the parser in the ready state"
        );
        session.kill();
    }

    /// Documents the `cmd.exe` fallback: it has no hook, so the UI has to guess.
    #[test]
    #[ignore = "starts a real cmd.exe through ConPTY"]
    fn cmd_reports_neither_directory_nor_prompt_state() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let session = TerminalSession::spawn(dir.path(), ShellKind::Cmd, TerminalSize::DEFAULT)
            .expect("spawn cmd.exe in the temporary directory");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && session.generation() == 1 {
            std::thread::sleep(Duration::from_millis(25));
        }
        // The banner and the prompt arrive as one burst with no OSC sequence in between.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            session.prompt_state(),
            PromptState::Unknown,
            "cmd.exe emits no OSC 133 marker"
        );
        assert!(
            session.reported_cwd().is_none(),
            "cmd.exe emits no OSC 7 report"
        );
        session.kill();
    }
}
