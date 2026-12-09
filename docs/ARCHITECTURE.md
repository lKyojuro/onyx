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
- **Grid shape** is measured, not assumed: the panel takes the `M` advance of the configured face (Cascadia Mono, fallback Consolas) at the configured font size — 8–28 px, default 12.5 px — with a row box of `1.28 ×` that size, and the resulting cell count is clamped to 4–500 columns and 2–200 rows before it reaches the pseudo console. `Screen` keeps 2,000 scrollback lines by default.

### Threading Model

- **Spawn** happens once, on the UI thread: on the first open of the panel, on "Restart shell here", and once after the first frame for a panel that the session file restored as open. It is the only synchronous step in the path; the pipe is then owned by a worker.
- **Reader thread** (`onyx-terminal-reader`): blocking 8 KiB reads from the output pipe, parsing each chunk into the shared `Mutex<Screen>` and bumping an `AtomicU64` generation counter afterwards. It never touches GPUI state.
- **Wake loop**: a 25 ms `cx.background_executor()` timer that exists only while the panel is visible and is dropped when the panel closes or the explorer is released. Each tick compares the session generation and the exit flag with what the panel last painted, and calls `cx.notify()` at most once — so a `cargo build` outputting thousands of chunks per second costs one repaint per tick, not one per chunk.
- **Render cache**: `TerminalRowsCache` copies the `Screen` out under the mutex only when the generation or the exit flag changed, then groups cells into styled runs. `sync_terminal_for_render` runs once per frame before the panel is mounted, so the panel only ever paints a cache that matches the current session.
- **Generation counter**: bumped by the reader thread per read, by `TerminalSession::resize`, and by scrollback scrolling. The UI never holds the screen mutex across a frame; `with_screen` copies what it needs and releases.
- **Follow-the-folder writes** are also driven from the same tick (`try_apply_terminal_cwd`), so a queued `cd` needs no timer of its own.

### Input, Clipboard and Selection

Input leaves the panel over two paths — a keystroke and a paste — and both end in the same single write to the pseudo console. Selection never leaves the panel; it ends in the clipboard.

- **Keystrokes.** The panel's `on_key_down` listener runs before the explorer root's handler and first asks `classify_terminal_key` whether the chord is the panel's own (`Ctrl+Shift+C` copies, `Ctrl+V` / `Ctrl+Shift+V` / `Shift+Insert` paste, `Ctrl+A` selects the visible screen, `Escape` clears a selection before it hands the keyboard back). Everything else becomes `KeyMods { ctrl, alt, shift, character_input }`, with `character_input` copied from `KeyDownEvent::prefer_character_input`; `encode_key` turns that into the bytes a VT expects and `TerminalSession::write` puts them on the shell's stdin. The flag is what separates `AltGr` from a control chord: Windows reports Right Alt as `Ctrl+Alt`, but for a keystroke whose text the platform produced itself the character is sent as UTF-8 instead of `Ctrl`-folded, while a real `Ctrl+C` still goes out as `0x03`.
- **Paste.** Clipboard text from `cx.read_from_clipboard()` goes to `terminal_paste_bytes` → `onyx_terminal::encode_paste(text, bracketed)`, with `bracketed` read from the live `Screen` (`bracketed_paste_enabled`, following `CSI ? 2004 h` / `CSI ? 2004 l`). Every line break collapses to the one `\r` a terminal sends, one trailing break is dropped so a paste never runs itself, and the `CSI 200 ~` … `CSI 201 ~` markers go out only to a shell that asked for them. The bytes take the same `write` path as a keystroke.
- **Selection.** A pointer position becomes a cell through `terminal_cell_at(pointer, origin, metrics, cols, rows)`, where `origin` is the painted top-left corner of cell `(0, 0)`, recorded every frame from the grid's prepaint bounds — so hit testing follows the panel wherever it is docked. A drag extends a `TerminalSelection` clamped to the grid, a double-click takes the maximal non-blank run under the pointer, a third press the whole row. It is painted as **one rect per selected row**, inside that row and behind its style runs, so the grid keeps one element per line instead of one rectangle per cell; `Ctrl+Shift+C` turns it back into text row by row, trailing blanks trimmed and lines joined with `\r\n`. A selection survives output — a running build must not steal it mid-copy — but is dropped by a plain click, by `Escape` (first press clears, second press releases the keyboard) and by any scroll, because its corners are *visible* rows: after a scroll the same range would name different text, and anchoring it to absolute scrollback lines would need a `Screen` mapping the core crate does not expose.

### Cells, Reflow, Colour and Cursor

- **A wide glyph is two columns and two cells.** `char_width` decides the width from one sorted table of inclusive ranges — the East-Asian `W`/`F` ranges plus the emoji-presentation ranges — and returns `CellWidth::Narrow` for everything it does not know, because a wrong guess would shift every following cell. `Screen::put_cell` then writes the glyph into a `CellWidth::Wide` cell and a `CellWidth::Continuation` cell directly beside it, which carries no character of its own (its `ch` is a space) and exists only so a row is always exactly `cols` cells. A wide glyph that would land on the last column moves whole to the next line; overwriting, erasing or shifting either half blanks the other, so no row ever holds half a glyph.
- **Continuation cells are skipped, never painted.** `group_row_runs` drops them and counts each remaining cell's columns — `2` for a `Wide` cell, `1` for anything else — so a run is painted `columns * cell_w` wide and the text after an emoji stays on its column; `terminal_selection_text` emits no character for them. Hit-testing and copy snap to glyph boundaries (`glyph_start_col`, `glyph_span_end`, `terminal_painted_span`), so half a wide glyph is never highlighted, selected or copied. The remaining painter limit is honest: the *box* of a run is column-exact, while the glyphs inside it are laid out by the font's own advances, so a face whose advance differs from the measured `M` can drift within a long run.
- **A width change reflows.** `Screen::resize` joins scrollback and viewport into logical lines, splits them again at the new right margin and splits the result back into history and viewport, bottom-anchored, so narrowing and widening restores the lines. Only a wrap at the margin is undone — a per-row `soft_wrap` flag marks it — while a hard line break stays. Trailing blanks are trimmed before a line is re-split, tabs stay cursor jumps, a wide glyph on a one-column grid is stored narrow, and while the alternate screen is active the visible buffer is merely re-gridded because a full-screen program repaints itself.
- **Colour comes from the theme for the base 16 and from the xterm cube above that.** `TerminalPalette::for_theme` derives ANSI `0..=15` from the Onyx theme (grey ramp for slots 0/7/8/15, the conventional hue wheel for 1–6 and 9–14 leaned towards the theme's `danger`/`success`/`warning`/accent, with relative luminance fixed per theme mode so all twelve are equally readable) and hands everything else to `palette_color`'s cube and greyscale ramp, so 256-colour output looks the same in every theme. `bold` moves a base colour to its bright half.
- **The cursor is the shape the shell asked for.** `DECSCUSR` (`CSI Ps SP q`) sets `CursorShape` — `3`/`4` underline, `5`/`6` bar, anything else block — and the panel paints it in the cell box the grid already laid out (a 2 px bar on the cell's left edge, a 2 px underline along its bottom), so it follows a zoom level and the dock side without its own arithmetic. It blinks only while the panel holds the keyboard, the shell is alive and reduced motion is off; the phase rides on the existing 25 ms tick, so a blink costs one `notify` per phase and never a second timer.

### Hard Constraint 1: Output EOF Is Not Shell Exit

`conhost.exe` owns the write end of the output pipe and outlives its client, so the pipe never reaches EOF when the shell exits; EOF only follows `ClosePseudoConsole`. A typed `exit` is therefore invisible to the reader thread, and output still queued when the last client exits can be dropped by `conhost`.

Consequence: the exit state cannot be derived from the read loop. `ConPtySession::try_wait` polls `WaitForSingleObject(handle, 0)` + `GetExitCodeProcess`, `TerminalSession::poll_exited` latches the result, and the wake loop calls it on every tick. The panel paints a "(process exited)" footer from that flag — its height is taken out of the grid's pixel budget, so the last line of output stays visible — and reopening the panel spawns a fresh shell instead of typing into a dead pipe. The `cmd.exe` round-trip test keeps its shell alive with `/k` for the same reason.

### Hard Constraint 2: A Typed `cd` Is Still the Fallback

A plain `cmd.exe` reports nothing about itself, so for that shell the panel knows only the folder it last sent it to (`terminal_cwd`). Following the active folder is then a best-effort `cd` typed like a user would type it — `cd /d "<path>"` for `cmd.exe`, `Set-Location -LiteralPath '<path>'` for PowerShell (apostrophes in the path are doubled for the literal form). It is written only when both gates hold:

1. the panel does not hold the keyboard (`terminal_has_focus`), so a half-typed command line is never followed by a stray `cd`, and
2. the shell may take a line: `terminal_cd_is_safe` — the output has been quiet for 700 ms (`TERMINAL_IDLE_BEFORE_CD`) and no command is known to be running. A prompt marker does not authorise the write on its own: `Ready` and `Unknown` both need the quiet window, `Running` never qualifies (see [Shell Integration](#shell-integration) for why the marker is necessary but not sufficient).

If either gate fails the folder stays in `terminal_pending_cwd` and the same wake tick retries it; opening the panel focuses the shell, so following starts only after the user hands the keyboard back with `Esc` or a click into a file pane. `terminal_follow_folder` (default on) turns the whole path off, virtual folders (archives, remotes, the Recycle Bin) leave the shell where it is, and "Restart shell here" is the escape hatch that re-establishes a known directory by starting a new process in the active folder.

### Shell Integration

PowerShell closes most of that gap from the inside: `ShellKind::command` passes a `-Command` prompt hook next to `-NoLogo -NoExit`, and the hook saves whatever `prompt` the profile installed, replaces it, and emits `ESC ] 133 ; A BEL` (prompt begins) followed by `ESC ] 7 ; file://<host>/<cwd> BEL` (working directory) before returning the wrapped prompt text. Both are built with `[char]27`/`[char]7` so `powershell.exe` 5.1 works as well as `pwsh.exe`, and a user's Oh My Posh or Starship prompt keeps rendering. A non-filesystem provider (the registry, a certificate store) has no path to report, so it emits only the prompt marker.

- **Parser side.** `finish_osc` reads exactly three OSC codes: the title (0/2), the working directory (7, decoded from a `file:` URL into a Windows path) and the prompt markers (133). `133;A`/`B`/`D` set `PromptState::Ready`, `133;C` sets `Running`, anything else leaves the previous state alone. `Screen::reported_cwd` and `Screen::prompt_state` are plain getters; `TerminalSession` re-exposes them so the UI needs no lock.
- **UI side.** The 25 ms wake tick calls `adopt_terminal_reported_cwd`, which overwrites `terminal_cwd` with the shell's own report when it differs and the directory exists, and drops a queued `cd` the shell has already reached. The header badge renders `terminal_cwd`, so it follows a `cd` typed into the shell one tick later instead of staying on the folder Onyx last sent. `sync_terminal_cwd` compares against `terminal_current_directory()` — the report when there is one, the remembered folder otherwise — so a shell that already sits in the browsed folder is never sent a redundant `cd`.
- **The marker is not a pre-exec marker yet, so it does not shorten the gate.** The hook runs before PowerShell reads a line, so `133;C` never arrives and `PromptState::Running` is never produced in practice: a session busy printing still reports `Ready`. `terminal_cd_is_safe(prompt, idle)` is therefore idle-only for both marker states and false for `Running` (`Ready | Unknown => idle`, `Running => false`), so the marker is necessary but not sufficient and the 700 ms quiet window stays in force for PowerShell exactly as for `cmd.exe`. A folder change made while a long command prints is queued in `terminal_pending_cwd` and written on the first wake tick that finds the panel unfocused and the output quiet; a command that never falls silent never receives one. A pre-exec hook (`133;C` from a `PSConsoleHostReadLine`/pre-command path) is the follow-up that would make the marker authoritative and let that path drop the quiet window.

### Pointer Routing

One decision stands between a pointer event and the shell: `TerminalMouseModes::route(shift)`. It reads `MouseProtocol` and the SGR flag from the live screen (`?9`/`?1000`/`?1002`/`?1003` and `?1006`), and reports the event to the program only while a protocol is active **and** Shift is not held — the Windows Terminal convention, which keeps text selection reachable inside a full-screen program. Everything else stays local: a left press focuses and anchors a selection, the drag extends it, the right press opens the panel's own menu, the wheel scrolls the scrollback. A dead shell reports nothing (`TerminalMouseModes::default`), so its panel behaves like a plain grid again.

- **Encoding.** `onyx_terminal::mouse::encode_mouse` takes a 1-based cell plus `MouseInput` and returns `None` for an event the protocol does not cover (`?9` has no release and no motion; `?1000` has no motion at all; `?1002`/`?1003` both arrive as `AnyMotion`). Motion is encoded as the motion bit with the "no button" code, because the report carries no button of its own. SGR writes `CSI < Cb ; col ; row M` (`m` for a release) and clamps nothing but zero; the legacy form writes `CSI M` plus three offset bytes and clamps coordinates to `223`, because `223 + 32` is the last byte it can write.
- **Wheel.** The same rule decides the wheel: with a protocol active and Shift not held, one notch becomes `WheelUp`/`WheelDown` for the program; otherwise `terminal_scroll_delta` turns the wheel pixels into grid lines and `Screen::scroll` moves the viewport, where a positive delta walks towards the newest line and a negative one back into history. A gesture keeps its route for its whole duration, because the drag state remembers where it started, so releasing Shift mid-drag cannot split one drag between the program and a selection.

The reasoning behind these choices — including why neither an external terminal nor a hand-embedded `conhost` window is used, and why the parser was written rather than taken from `alacritty_terminal` or Zed's GPL-3.0 terminal crate — is in [ADR 0005](decisions/0005-embedded-conpty-terminal.md). The manual click-through script for the GUI path is [TERMINAL-MANUAL.md](TERMINAL-MANUAL.md); nothing in it had been verified by hand when this section was written.
