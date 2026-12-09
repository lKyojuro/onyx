//! Embedded terminal session: shell process, reader thread, parser wiring.

use crate::grid::{PromptState, Screen};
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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

    /// Compares directories through their OSC 7 URLs, so separator style, verbatim prefixes and
    /// the drive letter's case cannot make an equal directory look different.
    fn same_directory(reported: &Path, expected: &Path) -> bool {
        TerminalSession::osc7_file_url(reported)
            .eq_ignore_ascii_case(&TerminalSession::osc7_file_url(expected))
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
