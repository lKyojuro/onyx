//! Windows pseudo console (`ConPTY`) sessions for embedding a shell in Onyx.
//!
//! [`ConPtySession`] owns everything a `ConPTY` shell needs: a pseudoconsole created with
//! `CreatePseudoConsole`, two anonymous pipes, and the child process started with
//! `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`. The parent keeps the writable end of the input pipe
//! and the readable end of the output pipe and hands them to the caller as
//! [`std::fs::File`]s, so output can be drained on a blocking reader thread while input stays
//! usable for keystrokes.
//!
//! Handle ownership is the whole point of this module: every raw `HANDLE` and `HPCON` sits in
//! a small RAII guard, so each one is released exactly once — no leak on an error path, no
//! double close when `kill` runs before `Drop`.
//!
//! Three behaviours of `ConPTY` shape the code below and are worth knowing before changing it:
//!
//! * The pseudoconsole takes the pipe ends it is created with and duplicates them into its
//!   host process (`conhost.exe --headless`), so the pipes never need to be inheritable and
//!   our copies of the console-side ends are closed as soon as the child starts.
//! * The child has to be started with `STARTF_USESTDHANDLES` and three null standard handles.
//!   Without it the shell keeps its inherited standard streams, writes straight past the
//!   pseudoconsole, and only the console's own control output ever reaches the pipes.
//! * The output pipe does **not** reach EOF when the shell exits; `conhost` owns the write end
//!   and outlives its client, so EOF only follows `ClosePseudoConsole`. A UI therefore has to
//!   poll [`ConPtySession::try_wait`] for shell exit instead of waiting for the reader to end,
//!   and output still queued when the last client exits can be dropped by `conhost`.
//!
//! Typical use (see `onyx-terminal`): [`ConPtySession::spawn`],
//! [`ConPtySession::take_reader`], [`ConPtySession::take_writer`], [`ConPtySession::resize`],
//! poll [`ConPtySession::try_wait`], and finally [`ConPtySession::kill`] or a plain drop.
//!
//! Both pipe ends can be handed out, so the session itself never has to be held while a call
//! blocks: a reader thread can sit in `ReadFile` and a writer thread in `WriteFile` while the
//! owner keeps polling and resizing. [`ConPtySession`] is `Send` — the handle guards carry a
//! documented `unsafe impl Send` — so a caller can also release the session on a worker thread
//! instead of paying for `ClosePseudoConsole` on the UI thread.

use onyx_core::{OnyxError, OnyxResult};
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::windows::io::FromRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{Error, PCWSTR, PWSTR};

/// Number of process-thread attributes installed on the child: only the pseudoconsole.
const ATTRIBUTE_COUNT: u32 = 1;

/// Requested kernel buffer size of both anonymous pipes.
///
/// Shell output arrives in bursts and is drained by a reader thread, so a buffer larger than
/// the 4 KiB anonymous-pipe default keeps `conhost` from stalling on a busy child.
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Exit code handed to `TerminateProcess` by [`ConPtySession::kill`].
const KILL_EXIT_CODE: u32 = 1;

/// Bound on how long [`ConPtySession::kill`] waits for a terminated child.
///
/// `TerminateProcess` signals the process handle as soon as the kernel finishes tearing the
/// child down, which normally takes well under a millisecond. Waiting for it (bounded, not
/// `INFINITE`) keeps `ClosePseudoConsole` from racing a still-attached client, which is the
/// documented way to make closing a pseudoconsole block.
const TERMINATE_WAIT_MILLIS: u32 = 200;

/// Facility code of an `HRESULT` that wraps a plain `GetLastError` value.
const FACILITY_WIN32: u32 = 7;

/// Size of a pseudo console in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl PtySize {
    #[must_use]
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self { cols, rows }
    }
}

/// A shell process attached to its own pseudo console.
#[derive(Debug)]
pub struct ConPtySession {
    size: PtySize,
    /// The pseudoconsole itself; `None` once the session has been killed.
    pseudo_console: Option<OwnedPseudoConsole>,
    /// The child process, kept alive so `try_wait` can poll its exit status.
    process: Option<OwnedHandle>,
    /// Write end of the input pipe, the shell's stdin.
    stdin: Option<File>,
    /// Read end of the output pipe, the shell's stdout until `take_reader` moves it out.
    stdout: Option<File>,
    /// Exit code observed by a previous `try_wait`, so polling stays stable.
    exit_code: Option<u32>,
}

impl ConPtySession {
    /// Starts `program` with `args` attached to a fresh pseudo console rooted at `cwd`.
    pub fn spawn(program: &str, args: &[&str], cwd: &Path, size: PtySize) -> OnyxResult<Self> {
        if program.trim().is_empty() {
            return Err(OnyxError::Platform {
                message: "cannot spawn a pseudo console without a program".to_string(),
            });
        }
        let dimensions = console_size(size)?;

        // Input pipe: the read end feeds the pseudoconsole, the write end is the shell's stdin.
        // Output pipe: the write end feeds the pseudoconsole, the read end is the shell's
        // stdout. The pseudoconsole duplicates the ends it is given, so the pipes stay
        // non-inheritable and nothing leaks into the child or into `conhost`.
        let (console_input, stdin) = create_pipe("pseudo console input pipe")?;
        let (stdout, console_output) = create_pipe("pseudo console output pipe")?;

        // SAFETY: both handles are live pipe ends owned by this function and stay valid for the
        // call. `CreatePseudoConsole` duplicates them into its host process; our copies are
        // closed by the guards once the child has started.
        let pseudo_console = unsafe {
            CreatePseudoConsole(dimensions, console_input.raw(), console_output.raw(), 0)
        }
        .map_err(|error| platform_error("failed to create the pseudo console", &error))?;
        let pseudo_console = OwnedPseudoConsole::new(pseudo_console)?;

        let attributes = ProcThreadAttributes::new(ATTRIBUTE_COUNT)?;
        let console_handle = pseudo_console.raw();
        // SAFETY: `console_handle` is the live `HPCON` owned by `pseudo_console`, which outlives
        // the process creation below. The attribute is the handle *value* — the kernel stores it
        // and duplicates it into the child, exactly as the Windows SDK sample and `winconpty`
        // pass it; handing it a pointer to the handle instead leaves the child with an unusable
        // console (`STATUS_DLL_INIT_FAILED`).
        unsafe {
            UpdateProcThreadAttribute(
                attributes.list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(console_handle.0 as *const c_void),
                std::mem::size_of::<HPCON>(),
                None,
                None,
            )
        }
        .map_err(|error| {
            platform_error("failed to attach the pseudo console to the child", &error)
        })?;

        // `cb` must cover the whole `STARTUPINFOEXW`: the kernel only reads `lpAttributeList`
        // when it is sized that way. `STARTF_USESTDHANDLES` with three null handles is what makes
        // the child open the pseudo console for its standard streams instead of inheriting the
        // parent's console; without it the shell keeps talking to whatever console we were
        // started from and nothing but the console's own control output reaches the pipes.
        let startup_info = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: u32::try_from(std::mem::size_of::<STARTUPINFOEXW>()).unwrap_or(u32::MAX),
                dwFlags: STARTF_USESTDHANDLES,
                ..Default::default()
            },
            lpAttributeList: attributes.list,
        };

        // `CreateProcessW` may modify the command line buffer, hence the `Vec`.
        let mut command_line = build_command_line(program, args);
        let current_dir = crate::to_wide_null(cwd.as_os_str());
        let mut process_info = PROCESS_INFORMATION::default();

        // SAFETY: `command_line` and `current_dir` are NUL-terminated UTF-16 buffers that outlive
        // the call, `startup_info.StartupInfo` is the leading field of a `STARTUPINFOEXW` whose
        // attribute list is still initialised, and `process_info` is a valid out parameter that
        // the kernel leaves zeroed on failure. Handles are not inherited: the child needs none
        // of ours, it gets its console from the attribute.
        let created = unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR::from_raw(command_line.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                None,
                PCWSTR::from_raw(current_dir.as_ptr()),
                &startup_info.StartupInfo,
                &mut process_info,
            )
        };
        if let Err(error) = created {
            return Err(platform_error(
                &format!("failed to start `{program}`"),
                &error,
            ));
        }

        // We never use the primary thread handle; wrapping and dropping it closes it now, so it
        // cannot leak even if the process handle below turns out to be unusable.
        drop(OwnedHandle::new(process_info.hThread));
        let process =
            OwnedHandle::new(process_info.hProcess).ok_or_else(|| OnyxError::Platform {
                message: format!("starting `{program}` yielded no process handle"),
            })?;

        // The pseudoconsole duplicated both console-side ends when it was created, so our copies
        // go now: keeping the output write end open would keep the pipe alive (and the reader
        // thread blocked) even after the console is gone.
        drop(console_input);
        drop(console_output);

        Ok(Self {
            size,
            pseudo_console: Some(pseudo_console),
            process: Some(process),
            stdin: Some(stdin.into_file()),
            stdout: Some(stdout.into_file()),
            exit_code: None,
        })
    }

    /// Hands the output pipe to the caller, which owns it from then on.
    pub fn take_reader(&mut self) -> Option<std::fs::File> {
        self.stdout.take()
    }

    /// Hands the input pipe to the caller, which owns it from then on.
    ///
    /// This is the way to feed a shell without ever blocking the session's owner: the caller
    /// keeps the returned file on its own thread, so a `WriteFile` that stalls on a full pipe
    /// stalls that thread instead of whoever holds this session. Once taken, [`Self::write`]
    /// reports the input pipe as closed and `kill`/`Drop` no longer close it — the caller's
    /// `File` does, whenever its writer thread lets go of it.
    pub fn take_writer(&mut self) -> Option<std::fs::File> {
        self.stdin.take()
    }

    /// Writes user input to the shell's stdin.
    ///
    /// Blocks until the pipe has room, which is why a caller that owns this session from a UI
    /// thread should [`Self::take_writer`] the pipe onto a writer thread instead.
    pub fn write(&mut self, bytes: &[u8]) -> OnyxResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(OnyxError::Platform {
                message: "the pseudo console input pipe is closed".to_string(),
            });
        };
        // `io::Error` already renders the OS error code, e.g. "The pipe is being closed.
        // (os error 232)", which is what a caller needs for a dead shell.
        stdin.write_all(bytes).map_err(|error| OnyxError::Platform {
            message: format!("failed to write to the pseudo console: {error}"),
        })
    }

    /// Resizes the pseudo console, which propagates `SIGWINCH`-like reflow to the shell.
    pub fn resize(&mut self, size: PtySize) -> OnyxResult<()> {
        let dimensions = console_size(size)?;
        let Some(pseudo_console) = self.pseudo_console.as_ref() else {
            return Err(OnyxError::Platform {
                message: "the pseudo console is closed".to_string(),
            });
        };
        // SAFETY: `pseudo_console` holds a live `HPCON` that this session owns exclusively and
        // releases only in `kill`/`Drop`.
        unsafe { ResizePseudoConsole(pseudo_console.raw(), dimensions) }
            .map_err(|error| platform_error("failed to resize the pseudo console", &error))?;
        // Only remember the new grid once the console accepted it, so `size` keeps describing
        // what the shell was actually told.
        self.size = size;
        Ok(())
    }

    /// Current console size.
    #[must_use]
    pub fn size(&self) -> PtySize {
        self.size
    }

    /// Non-blocking exit poll; `Some(code)` once the shell has terminated.
    pub fn try_wait(&mut self) -> Option<u32> {
        if let Some(code) = self.exit_code {
            return Some(code);
        }
        let process = self.process.as_ref()?.raw();
        // SAFETY: `process` is a live process handle owned by this session; a zero timeout makes
        // the call a pure state query that never blocks the caller.
        let waited = unsafe { WaitForSingleObject(process, 0) };
        if waited != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: `process` is a live process handle and `&mut code` is a valid out pointer.
        // `WaitForSingleObject` already proved the process exited, so the code is final and can
        // never be the `STILL_ACTIVE` sentinel.
        match unsafe { GetExitCodeProcess(process, &mut code) } {
            Ok(()) => {
                self.exit_code = Some(code);
                Some(code)
            }
            Err(error) => {
                tracing::warn!(%error, "failed to read the pseudo console shell exit code");
                None
            }
        }
    }

    /// Terminates the shell and releases the pseudo console.
    ///
    /// The terminate half is cheap and happens inline so a caller can rely on the shell being gone
    /// when this returns; the console itself is closed here too, which is why a UI is expected to
    /// run the whole release on a worker thread — `ClosePseudoConsole` can stall while `conhost`
    /// tears itself down (measured at 2.7 ms with a full output pipe, unbounded in principle). The
    /// `Send` guards below allow exactly that.
    pub fn kill(&mut self) {
        self.terminate();
        // Order matters when tearing down: drop the input write end first so conhost sees EOF on
        // its stdin, then any output read end we still hold (a reader thread that already took it
        // keeps its own), and only then close the pseudoconsole.
        self.stdin = None;
        self.stdout = None;
        // Record the exit status if it is already visible, so a later `try_wait` agrees with
        // whatever the caller observed after the kill.
        let _ = self.try_wait();
        if let Some(pseudo_console) = self.pseudo_console.take() {
            drop(pseudo_console);
        }
    }

    /// Terminates the shell process, leaving the console and the pipes to [`Self::kill`].
    ///
    /// Split out so a caller can kill the shell — which must not outlive its owner, even when the
    /// process exits right after — without paying for the console teardown on the same thread.
    /// Bounded by [`TERMINATE_WAIT_MILLIS`] and normally sub-millisecond; idempotent, because a
    /// second terminate on a dead child only reports that it is gone.
    pub fn terminate(&mut self) {
        if let Some(process) = self.process.as_ref().map(OwnedHandle::raw) {
            // SAFETY: `process` is a live process handle owned by this session. Failing to
            // terminate (already gone, or access denied on a protected child) is not fatal.
            match unsafe { TerminateProcess(process, KILL_EXIT_CODE) } {
                Ok(()) => {
                    // SAFETY: same live handle; the bounded wait keeps the caller responsive.
                    unsafe { WaitForSingleObject(process, TERMINATE_WAIT_MILLIS) };
                }
                Err(error) => {
                    tracing::debug!(%error, "the pseudo console shell was already gone");
                }
            }
        }
    }
}

impl Drop for ConPtySession {
    fn drop(&mut self) {
        // Releases the process handle, the pipe `File`s and the pseudoconsole through `kill`; the
        // guards make this idempotent, so a `kill` followed by a drop closes nothing twice.
        self.kill();
    }
}

/// Wraps a freshly created `HPCON`, closing it exactly once on drop.
#[derive(Debug)]
struct OwnedPseudoConsole(HPCON);

// SAFETY: same reasoning as `OwnedHandle`. `HPCON` wraps a `*mut c_void`, but the value is an
// opaque console reference that `ResizePseudoConsole` and `ClosePseudoConsole` accept on any
// thread, and this guard is its only owner, so moving it to a worker cannot interleave two closes.
// Not `Sync`, so two threads can never close the same console.
unsafe impl Send for OwnedPseudoConsole {}

impl OwnedPseudoConsole {
    /// Takes ownership of `console`, rejecting a null or `-1` handle.
    fn new(console: HPCON) -> OnyxResult<Self> {
        if console.is_invalid() {
            return Err(OnyxError::Platform {
                message: "CreatePseudoConsole returned an invalid pseudo console handle"
                    .to_string(),
            });
        }
        Ok(Self(console))
    }

    /// Borrows the raw handle for a Win32 call that does not take ownership.
    fn raw(&self) -> HPCON {
        self.0
    }
}

impl Drop for OwnedPseudoConsole {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is the live pseudoconsole handle this guard owns exclusively and
            // closes exactly once; `ClosePseudoConsole` takes the handle by value and leaves no
            // stale one behind.
            unsafe { ClosePseudoConsole(self.0) };
        }
    }
}

/// Owns a raw Win32 `HANDLE` and closes it exactly once on drop.
#[derive(Debug)]
struct OwnedHandle(HANDLE);

// SAFETY: `HANDLE` is `*mut c_void` only because that is how Win32 spells a handle. A handle is a
// process-wide reference to a kernel object, not an address into this process, and every Win32
// call that takes one accepts it from any thread — the SDK's own samples hand handles to worker
// threads. Moving this guard is therefore safe as long as it stays the single owner: nothing
// clones it, `into_raw` and `into_file` hand ownership over instead of copying it, and every
// method borrows it or consumes `self`. It is deliberately **not** `Sync`, because two threads
// closing one owned handle is exactly the double close the guard exists to prevent.
unsafe impl Send for OwnedHandle {}

impl OwnedHandle {
    /// Takes ownership of `handle`, returning `None` for a null or `INVALID_HANDLE_VALUE`.
    fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() {
            None
        } else {
            Some(Self(handle))
        }
    }

    /// Borrows the raw handle for a Win32 call that does not take ownership.
    fn raw(&self) -> HANDLE {
        self.0
    }

    /// Gives up ownership without closing, for conversion into an owning [`File`].
    fn into_raw(self) -> HANDLE {
        let this = std::mem::ManuallyDrop::new(self);
        this.0
    }

    /// Moves the handle into a [`File`], which then owns (and closes) it.
    fn into_file(self) -> File {
        let raw = self.into_raw().0;
        // SAFETY: `into_raw` handed over the only owning reference, so the returned `File` becomes
        // the sole owner and closes the pipe handle exactly once when dropped.
        unsafe { File::from_raw_handle(raw) }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a live handle this guard owns exclusively; `into_raw` forgets the
            // guard and `drop` is the only other path that touches ownership, so it is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// An initialised `PROC_THREAD_ATTRIBUTE_LIST` plus the buffer backing it.
#[derive(Debug)]
struct ProcThreadAttributes {
    /// Backing store the kernel writes its attribute table into. It must stay put for the whole
    /// life of the list, which is why the list is never built from a temporary.
    buffer: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl ProcThreadAttributes {
    /// Allocates and initialises an attribute list with room for `attribute_count` entries.
    fn new(attribute_count: u32) -> OnyxResult<Self> {
        let mut size = 0usize;
        // SAFETY: `None` makes this the documented size query and `&mut size` is a valid out
        // pointer. The call reports failure for a null list by design, so its result carries no
        // information; the size it wrote is all that matters.
        let _ =
            unsafe { InitializeProcThreadAttributeList(None, attribute_count, None, &mut size) };
        if size == 0 {
            return Err(OnyxError::Platform {
                message: "InitializeProcThreadAttributeList reported an empty attribute list"
                    .to_string(),
            });
        }

        // `usize` words keep the buffer pointer-aligned, which the list requires for the pointers
        // it stores internally.
        let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast::<c_void>());
        // SAFETY: `buffer` is at least `size` bytes (the size the query asked for), is
        // pointer-aligned, and lives next to the list in the same struct, so the kernel's writes
        // stay in bounds and the pointer stays valid until `DeleteProcThreadAttributeList`.
        unsafe { InitializeProcThreadAttributeList(Some(list), attribute_count, None, &mut size) }
            .map_err(|error| {
                platform_error("failed to initialise the child attribute list", &error)
            })?;

        Ok(Self { buffer, list })
    }
}

impl Drop for ProcThreadAttributes {
    fn drop(&mut self) {
        // SAFETY: reached only after `new` initialised `self.list`; the list is deleted once and
        // before its backing `buffer` is freed, because the body of `drop` runs before fields.
        unsafe { DeleteProcThreadAttributeList(self.list) };
        let _ = &self.buffer;
    }
}

/// Creates both ends of a non-inheritable anonymous pipe.
///
/// Non-inheritable is deliberate: `CreatePseudoConsole` duplicates the ends it needs into
/// `conhost`, so neither the child nor the console host ever inherits a handle of ours.
fn create_pipe(context: &str) -> OnyxResult<(OwnedHandle, OwnedHandle)> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: both out pointers refer to live locals, `None` selects the default (non-inheritable)
    // security attributes, and the requested buffer size is a plain length.
    unsafe { CreatePipe(&mut read, &mut write, None, PIPE_BUFFER_BYTES) }
        .map_err(|error| platform_error(context, &error))?;

    let read = OwnedHandle::new(read).ok_or_else(|| OnyxError::Platform {
        message: format!("{context}: CreatePipe produced an invalid read handle"),
    })?;
    let write = OwnedHandle::new(write).ok_or_else(|| OnyxError::Platform {
        message: format!("{context}: CreatePipe produced an invalid write handle"),
    })?;
    Ok((read, write))
}

/// Validates a requested grid and converts it to the `COORD` `ConPTY` expects.
///
/// `COORD` is signed and a zero-sized console is rejected by `CreatePseudoConsole`, so both
/// limits are enforced here instead of being left to a confusing Win32 failure.
fn console_size(size: PtySize) -> OnyxResult<COORD> {
    if size.cols == 0 || size.rows == 0 {
        return Err(OnyxError::Platform {
            message: format!(
                "pseudo console needs a non-empty grid, got {}x{}",
                size.cols, size.rows
            ),
        });
    }
    Ok(COORD {
        X: clamp_dimension(size.cols),
        Y: clamp_dimension(size.rows),
    })
}

/// Clamps a cell count into the signed range `COORD` can express.
fn clamp_dimension(value: u16) -> i16 {
    i16::try_from(value).unwrap_or(i16::MAX)
}

/// Builds the mutable, NUL-terminated UTF-16 command line for `CreateProcessW`.
///
/// A child parses its command line with the C runtime rules rather than with a list of
/// arguments, so the quoting below has to match them exactly; `program` is quoted with the same
/// rules as every argument.
fn build_command_line(program: &str, args: &[&str]) -> Vec<u16> {
    let mut line = String::new();
    append_quoted_argument(&mut line, program);
    for arg in args {
        line.push(' ');
        append_quoted_argument(&mut line, arg);
    }
    line.encode_utf16().chain(std::iter::once(0u16)).collect()
}

/// Appends one argument to `line`, quoting and escaping it where the child would otherwise split
/// it or read it differently.
fn append_quoted_argument(line: &mut String, argument: &str) {
    let needs_quotes = argument.is_empty()
        || argument
            .chars()
            .any(|character| matches!(character, ' ' | '\t' | '\n' | '\u{b}' | '"'));
    if !needs_quotes {
        line.push_str(argument);
        return;
    }

    line.push('"');
    let mut backslashes = 0usize;
    for character in argument.chars() {
        match character {
            // Backslashes are literal unless they precede a quote, so count them and decide when
            // the run ends.
            '\\' => backslashes += 1,
            '"' => {
                // Doubling keeps the run literal, the extra one escapes the quote itself.
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                line.push(character);
            }
        }
    }
    // A trailing run would escape the closing quote, so it is doubled as well.
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

/// Maps a failed Win32 call to [`OnyxError::Platform`], keeping the error code readable.
fn platform_error(context: &str, error: &Error) -> OnyxError {
    let hresult = error.code().0 as u32;
    if (hresult >> 16) & 0x1FFF == FACILITY_WIN32 {
        OnyxError::Platform {
            message: format!(
                "{context}: Win32 error {} (HRESULT 0x{hresult:08X}): {error}",
                hresult & 0xFFFF
            ),
        }
    } else {
        OnyxError::Platform {
            message: format!("{context}: HRESULT 0x{hresult:08X}: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{Duration, Instant};

    /// Builds a command line and returns it as text without the trailing NUL.
    fn command_line_text(program: &str, args: &[&str]) -> String {
        let wide = build_command_line(program, args);
        assert_eq!(
            wide.last().copied(),
            Some(0u16),
            "command lines must be NUL terminated"
        );
        String::from_utf16_lossy(&wide[..wide.len().saturating_sub(1)])
    }

    #[test]
    fn plain_arguments_are_not_quoted() {
        assert_eq!(
            command_line_text("pwsh.exe", &["-NoLogo", "-NoExit"]),
            "pwsh.exe -NoLogo -NoExit"
        );
    }

    #[test]
    fn spaces_force_quotes() {
        assert_eq!(
            command_line_text("cmd.exe", &["/c", "echo hello world"]),
            r#"cmd.exe /c "echo hello world""#
        );
    }

    #[test]
    fn tabs_also_force_quotes() {
        assert_eq!(command_line_text("cmd.exe", &["a\tb"]), "cmd.exe \"a\tb\"");
    }

    #[test]
    fn embedded_quotes_are_escaped() {
        assert_eq!(
            command_line_text("cmd.exe", &["say \"hi\""]),
            r#"cmd.exe "say \"hi\"""#
        );
    }

    #[test]
    fn trailing_backslashes_are_doubled_before_the_closing_quote() {
        assert_eq!(
            command_line_text("cmd.exe", &[r"C:\dir with space\"]),
            r#"cmd.exe "C:\dir with space\\""#
        );
    }

    #[test]
    fn interior_backslashes_stay_literal() {
        assert_eq!(
            command_line_text("cmd.exe", &[r"C:\dir with space\x"]),
            r#"cmd.exe "C:\dir with space\x""#
        );
    }

    #[test]
    fn empty_arguments_stay_empty() {
        assert_eq!(command_line_text("cmd.exe", &["", "x"]), r#"cmd.exe "" x"#);
    }

    #[test]
    fn degenerate_sizes_are_rejected() {
        assert!(console_size(PtySize::new(0, 24)).is_err());
        assert!(console_size(PtySize::new(80, 0)).is_err());
    }

    #[test]
    fn sizes_map_onto_the_coordinate_columns_first() {
        assert_eq!(
            console_size(PtySize::new(120, 30)).ok().map(|c| (c.X, c.Y)),
            Some((120, 30))
        );
    }

    #[test]
    fn oversized_dimensions_clamp_instead_of_wrapping() {
        assert_eq!(
            console_size(PtySize::new(u16::MAX, u16::MAX))
                .ok()
                .map(|c| (c.X, c.Y)),
            Some((i16::MAX, i16::MAX))
        );
    }

    /// A session can be released from a worker thread, which is what lets a caller keep
    /// `ClosePseudoConsole` off its UI thread.
    #[test]
    fn a_session_can_be_released_on_a_worker() {
        fn assert_send<T: Send>() {}
        assert_send::<ConPtySession>();
    }

    /// Closing the read end of a pipe makes a write that is blocked on it return with an error.
    ///
    /// This is the property the terminal's teardown relies on: a writer thread parked inside
    /// `WriteFile` because the child stopped reading is released by closing the pseudoconsole,
    /// which takes `conhost` — and with it the pipe's read end — away from under the write.
    #[test]
    fn closing_the_read_end_unblocks_a_blocked_write() {
        use std::io::Write;

        let (read_end, write_end) = match create_pipe("unblock test pipe") {
            Ok(pipe) => pipe,
            Err(error) => panic!("could not create the test pipe: {error}"),
        };
        // Far more than the 64 KiB pipe buffer, so the write has to block.
        let payload = vec![0u8; 4 * 1024 * 1024];
        let writer = std::thread::spawn(move || {
            let mut file = write_end.into_file();
            file.write_all(&payload)
        });

        // Give the writer time to fill the pipe and park in `WriteFile`.
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            !writer.is_finished(),
            "the write finished although nobody drained the pipe"
        );

        drop(read_end);
        let released_by = Instant::now() + Duration::from_secs(10);
        while !writer.is_finished() && Instant::now() < released_by {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            writer.is_finished(),
            "the blocked write did not return after the read end closed"
        );
        match writer.join() {
            Ok(outcome) => assert!(
                outcome.is_err(),
                "a write into a pipe whose read end is gone has to fail, got {outcome:?}"
            ),
            Err(_) => panic!("the writer thread panicked"),
        }
    }

    /// Real-shell round trip against `cmd.exe`: covers spawning a pseudo console, writing input,
    /// resizing, reading output, exit reporting and receiver EOF after the console closes.
    ///
    /// Ignored by default because it starts a real child process and takes a full process round
    /// trip, which makes it unsuitable for the fast unit-test suite:
    /// `cargo test -p onyx-windows -- --ignored`.
    ///
    /// The shell is kept alive with `/k` on purpose: `conhost` discards output that is still
    /// queued when its last client exits, so an `echo` that runs and exits immediately can be
    /// lost even though the child succeeded.
    #[test]
    #[ignore = "spawns a real cmd.exe process"]
    fn cmd_exe_round_trip() -> OnyxResult<()> {
        let mut session = ConPtySession::spawn(
            "cmd.exe",
            &["/d", "/k"],
            &std::env::temp_dir(),
            PtySize::new(80, 20),
        )?;
        assert_eq!(session.size(), PtySize::new(80, 20));

        let mut reader = session.take_reader().ok_or_else(|| OnyxError::Platform {
            message: "the pseudo console produced no output pipe".to_string(),
        })?;
        // The reader blocks per chunk and forwards it, so the test can look at output while the
        // console is still alive. A closed channel means the pipe reported EOF.
        let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        if sender.send(buffer[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });

        // Resizing must reach the console, and a degenerate grid must be refused without
        // clobbering the size the shell was told about.
        session.resize(PtySize::new(100, 30))?;
        assert_eq!(session.size(), PtySize::new(100, 30));
        assert!(session.resize(PtySize::new(0, 30)).is_err());
        assert_eq!(session.size(), PtySize::new(100, 30));

        // Drive the shell over the stdin pipe and wait for real echo output.
        session.write(b"echo onyx-conpty\r\n")?;
        let mut output = String::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !output.contains("onyx-conpty") && Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => output.push_str(&String::from_utf8_lossy(&chunk)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            output.contains("onyx-conpty"),
            "the shell never echoed our input, output was {output:?}"
        );
        assert_eq!(
            session.try_wait(),
            None,
            "a live shell must not report an exit code"
        );

        // `exit` has to terminate the shell and be visible through `try_wait`.
        session.write(b"exit\r\n")?;
        assert_eq!(
            wait_for_exit(&mut session, Duration::from_secs(30)),
            Some(0),
            "cmd.exe should exit with 0, output was {:?}",
            output
        );

        // EOF follows `ClosePseudoConsole`, not the shell exiting; `kill` must produce it.
        session.kill();
        let mut eof = false;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match receiver.recv_timeout(Duration::from_millis(200)) {
                Ok(chunk) => output.push_str(&String::from_utf8_lossy(&chunk)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    eof = true;
                    break;
                }
            }
        }
        assert!(eof, "the output pipe stayed open after kill()");

        // Killing again and dropping must not close any handle twice.
        session.kill();
        assert_eq!(session.try_wait(), Some(0));
        drop(session);
        Ok(())
    }

    /// Polls `try_wait` until the child exits or `timeout` elapses.
    fn wait_for_exit(session: &mut ConPtySession, timeout: Duration) -> Option<u32> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(code) = session.try_wait() {
                return Some(code);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}
