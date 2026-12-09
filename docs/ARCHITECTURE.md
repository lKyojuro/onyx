# Onyx System Architecture

## Overview

Onyx follows a layered, dependency-inverted Rust workspace architecture where core engines are completely decoupled from the GPUI presentation layer and Win32 platform APIs.

```text
onyx-ui-gpui (binary: onyx.exe — GPUI + gpui-fast DirectX 11 UI & Tokio runtime bridge)
 ├── onyx-core        (Domain Model: FileEntry, NavHistory, TabState, NaturalSort, Filter/Group, Errors)
 ├── onyx-config      (Persistence: atomic TOML settings, favorites, session restore)
 ├── onyx-cache       (Bounded LRU caches + SQLite metadata/icon/index store)
 ├── onyx-windows     (Platform Layer: Win32, COM, Shell, Recycle Bin, DWM, Icons, Drives, DnD, Clipboard)
 ├── onyx-fs          (Filesystem Engine: async enumeration, cancellation, watchers, folder sizes, long paths)
 ├── onyx-operations  (File Operations: copy, move, rename, recycle, undo journal, conflicts, ZIP/TGZ archives)
 ├── onyx-search      (Search Engine: Phase A streaming walk + Phase B SQLite FTS5 & USN)
 └── onyx-preview     (Preview Engine: bounded text/code/markdown/image/metadata previews & thumbnails)
```

## Threading Model

- **Main / UI Thread**: Exclusively runs the GPUI event loop (`gpui-kit` + `gpui-fast` on DirectX 11 / DirectWrite). Never performs disk I/O, directory walks, or blocking COM operations.
- **Tokio Async Runtime**: Coordinates navigation requests, cancellation tokens, debounced directory watchers, search, preview decoding, and file operation task dispatch.
- **Blocking / Rayon Worker Pools**: Executes directory enumeration (`ReadDir`), parallel sorting, image decoding, SQLite queries, and STA-initialized COM Shell calls (`IFileOperation`, `SHGetFileInfoW`, `ShellExecuteExW`, `DoDragDrop`).
- **UI State Synchronization**: Worker tasks deliver snapshots and incremental updates via GPUI async tasks and `Entity::update` guarded by per-pane `GenerationId` checks so superseded results are never applied.

## Data Integrity & Safety Boundaries

1. All `unsafe` Win32/COM interop is isolated inside `onyx-windows` and audited with `// SAFETY:` invariants and RAII guards (`ComGuard`, `HIconGuard`, `HBitmapGuard`).
2. `onyx-operations` prevents recursive self-copy/self-move (copying a directory into its own descendant), validates free disk space where queryable, respects conflict policies (`Ask`, `Skip`, `Overwrite`, `Rename`), and routes standard deletion exclusively to the Windows Recycle Bin.
3. `onyx-config` persists configuration and session state using temp-file + flush + atomic replace to prevent corruption on unexpected power loss or crash.
4. `onyx-preview` treats every file as untrusted input with strict byte limits, decode timeouts, and zero active content execution.

## Embedded Terminal

The docked terminal follows the same layering as the rest of Onyx: Win32 at the bottom, no UI dependency in the middle, GPUI only on top.

```text
onyx-ui-gpui  explorer/terminal.rs          session lifecycle, grid measurement, 25 ms wake loop,
                                            dock placement, follow-the-folder writes, persistence
              components/terminal_panel.rs  header, run-based grid painter, cursor, exit footer
              components/splitter.rs        dock geometry (bottom height, side width), drag splitters
     │
onyx-terminal (UI-free; depends only on onyx-core, onyx-windows and tracing)
              session.rs   TerminalSession: shell process, reader thread, generation counter
              vt.rs        incremental VT/ANSI parser — bytes in, Screen out
              grid.rs      Screen: cells, cursor, scrollback, palette — what the renderer reads
              input.rs     encode_key: one keystroke → the bytes a VT expects on stdin
     │
onyx-windows  conpty.rs     ConPTY session: CreatePseudoConsole, pipes, child process, resize,
                            non-blocking exit poll, RAII for every HANDLE and HPCON
```

- **`onyx-windows::conpty`** is the only place that knows Win32 here. `ConPtySession` creates the pseudoconsole, starts the child with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` and `STARTF_USESTDHANDLES` plus three null standard handles, and hands the parent's ends of the two pipes (requested at 64 KiB) to the caller as `std::fs::File`s. Every `HANDLE`/`HPCON` sits in an RAII guard, so `kill` followed by `drop` closes nothing twice. All `unsafe` blocks carry `// SAFETY:` comments.
- **`onyx-terminal`** owns everything below the UI and nothing above it: the parser, the grid, the session and the key encoder. It has no GPUI dependency, so the panel renders its `Screen` itself instead of a widget.
- **Shell choice** reuses `default_terminal`: `"cmd"` runs `cmd.exe`, `"pwsh"` runs `pwsh.exe` when it is on `PATH` and `powershell.exe` otherwise (`-NoLogo -NoExit -ExecutionPolicy Bypass`). `"wt"` — the config default — falls back to PowerShell, because Windows Terminal cannot host a pseudo console.
- **Grid shape** is measured, not assumed: the panel takes the `M` advance of Cascadia Mono (fallback Consolas) at 12.5 px with a fixed 16 px line box, and the resulting cell count is clamped to 4–500 columns and 2–200 rows before it reaches the pseudo console. `Screen` keeps 2,000 scrollback lines by default.

### Threading Model

- **Spawn** happens once, on the UI thread: on the first open of the panel, on "Restart shell here", and once after the first frame for a panel that the session file restored as open. It is the only synchronous step in the path; the pipe is then owned by a worker.
- **Reader thread** (`onyx-terminal-reader`): blocking 8 KiB reads from the output pipe, parsing each chunk into the shared `Mutex<Screen>` and bumping an `AtomicU64` generation counter afterwards. It never touches GPUI state.
- **Wake loop**: a 25 ms `cx.background_executor()` timer that exists only while the panel is visible and is dropped when the panel closes or the explorer is released. Each tick compares the session generation and the exit flag with what the panel last painted, and calls `cx.notify()` at most once — so a `cargo build` outputting thousands of chunks per second costs one repaint per tick, not one per chunk.
- **Render cache**: `TerminalRowsCache` copies the `Screen` out under the mutex only when the generation or the exit flag changed, then groups cells into styled runs. `sync_terminal_for_render` runs once per frame before the panel is mounted, so the panel only ever paints a cache that matches the current session.
- **Generation counter**: bumped by the reader thread per read, by `TerminalSession::resize`, and by scrollback scrolling. The UI never holds the screen mutex across a frame; `with_screen` copies what it needs and releases.
- **Follow-the-folder writes** are also driven from the same tick (`try_apply_terminal_cwd`), so a queued `cd` needs no timer of its own.

### Hard Constraint 1: Output EOF Is Not Shell Exit

`conhost.exe` owns the write end of the output pipe and outlives its client, so the pipe never reaches EOF when the shell exits; EOF only follows `ClosePseudoConsole`. A typed `exit` is therefore invisible to the reader thread, and output still queued when the last client exits can be dropped by `conhost`.

Consequence: the exit state cannot be derived from the read loop. `ConPtySession::try_wait` polls `WaitForSingleObject(handle, 0)` + `GetExitCodeProcess`, `TerminalSession::poll_exited` latches the result, and the wake loop calls it on every tick. The panel paints a "(process exited)" footer from that flag — its height is taken out of the grid's pixel budget, so the last line of output stays visible — and reopening the panel spawns a fresh shell instead of typing into a dead pipe. The `cmd.exe` round-trip test keeps its shell alive with `/k` for the same reason.

### Hard Constraint 2: A Typed `cd` Is a Heuristic

Nothing in a plain `cmd.exe` or PowerShell session reports its working directory to the parent. The panel knows only the folder it last sent the shell to (`terminal_cwd`); a `cd ..` the user types, or a command that changes directory, moves the shell somewhere the UI cannot see.

Consequence: following the active folder is a best-effort `cd` typed like a user would type it — `cd /d "<path>"` for `cmd.exe`, `Set-Location -LiteralPath '<path>'` for PowerShell (apostrophes in the path are doubled for the literal form). It is written only when both gates hold:

1. the panel does not hold the keyboard (`terminal_has_focus`), so a half-typed command line is never followed by a stray `cd`, and
2. the session generation has not moved for 700 ms (`TERMINAL_IDLE_BEFORE_CD`), so the `cd` is not spliced into the output of a running command.

If either gate fails the folder stays in `terminal_pending_cwd` and the same wake tick retries it; opening the panel focuses the shell, so following starts only after the user hands the keyboard back with `Esc` or a click into a file pane. `terminal_follow_folder` (default on) turns the whole path off, virtual folders (archives, remotes, the Recycle Bin) leave the shell where it is, and "Restart shell here" is the escape hatch that re-establishes a known directory by starting a new process in the active folder. Replacing the heuristic needs shell integration (OSC 7 for the working directory, OSC 133 for prompt marks), which the parser does not implement.

The reasoning behind these choices — including why neither an external terminal nor a hand-embedded `conhost` window is used, and why the parser was written rather than taken from `alacritty_terminal` or Zed's GPL-3.0 terminal crate — is in [ADR 0005](decisions/0005-embedded-conpty-terminal.md). The manual click-through script for the GUI path is [TERMINAL-MANUAL.md](TERMINAL-MANUAL.md); nothing in it had been verified by hand when this section was written.
