//! Embedded terminal panel: session lifecycle, grid measurement, output wake loop, input
//! routing, selection and clipboard, the panel's own context menu, dock placement,
//! follow-the-folder `cd` writes and session persistence.
//!
//! Cost model: nothing here runs until the panel is opened. Opening spawns the pseudo console
//! once ([`OnyxExplorer::ensure_terminal_session`]), starts a 25 ms generation poll that only
//! exists while the panel is visible, and drops that poll when it closes. Output itself is
//! parsed on the session's own reader thread; the UI only rebuilds [`TerminalRowsCache`] when
//! the generation counter moved, so a burst of bytes costs one render, not one per byte.
//!
//! # Following the active folder
//!
//! The shell is a child process with its own working directory. Two signals tie it to the panel:
//!
//! - **The shell's own report.** A shell integration hook prints `OSC 7` with the working
//!   directory and `OSC 133` marks around every prompt; the parser turns those into
//!   [`Screen::reported_cwd`] and [`Screen::prompt_state`]. A report wins over everything the UI
//!   remembered (see [`OnyxExplorer::adopt_terminal_reported_cwd`]), so a `cd` typed into the
//!   shell, a script or a `git checkout` cannot leave the header or the follow bookkeeping
//!   stale.
//! - **The typed `cd`.** `cmd.exe` and a PowerShell without the hook report nothing, so the panel
//!   keeps the folder it sent the shell to ([`OnyxExplorer::terminal_cwd`]) and types a `cd`
//!   when the user browses elsewhere - only when that cannot disturb anything: never while the
//!   panel holds the keyboard, never while the shell says it runs a command
//!   ([`PromptState::Running`]), and otherwise only once the shell has been quiet for
//!   [`TERMINAL_IDLE_BEFORE_CD`] ([`OnyxExplorer::try_apply_terminal_cwd`]). A prompt marker
//!   does not shorten that window: the hook emits `133;A` but no `133;C`, so a running command
//!   also reads as [`PromptState::Ready`].
//!
//! Restarting the shell in the active folder ([`OnyxExplorer::restart_terminal_shell`]) stays the
//! escape hatch for a shell that reports nothing at all.
//!
//! # What may be written into the shell
//!
//! Only two features write without a keystroke from the user: the follow-the-folder `cd` and the
//! panel's Clear ([`OnyxExplorer::clear_terminal_screen`]). Both pass the same gate - the prompt
//! state and the quiet window ([`terminal_cd_is_safe`], [`terminal_session_is_idle`]) plus the
//! keyboard (the panel never writes while it holds the focus) - because a command spliced into a
//! running program's stdin, or appended to a half-typed line at a prompt, is exactly the defect
//! the gate exists to prevent. A refused Clear therefore writes no command at all: it either
//! sends the redraw byte (`Ctrl+L`) that a program handles, or nothing, and says which in the
//! status bar ([`terminal_clear_route`]).
//!
//! # Pointer routing
//!
//! A program that asked for mouse reports (DEC `?9`, `?1000`, `?1002`, `?1003`) gets every press,
//! release, motion and wheel notch as a VT mouse report, encoded by
//! [`onyx_terminal::mouse::encode_mouse`]; holding Shift keeps the pointer and the wheel local,
//! the Windows Terminal convention. With no report requested - and always for a dead shell - the
//! panel keeps the event for itself: focus and a selection anchor on the left button, the drag
//! extends, the right button opens the panel's own menu, the wheel scrolls the scrollback.
//! [`TerminalMouseModes::route`] is that whole decision, and
//! [`OnyxExplorer::scroll_terminal`] is where a wheel notch is either reported or scrolled.

use super::*;
use crate::components::terminal_panel::{
    self, TERMINAL_CURSOR_BLINK_INTERVAL, TerminalCellMetrics, TerminalCellPos, TerminalKeyAction,
    TerminalMenuAction, TerminalMenuState, TerminalRun, TerminalSelection, classify_terminal_key,
    classify_terminal_selection_key, group_row_runs, is_terminal_release_focus_key,
    terminal_snap_to_glyph,
};
use onyx_config::{
    DEFAULT_TERMINAL_FONT_SIZE, TerminalFontFamily, clamp_terminal_font_size,
    step_terminal_font_size,
};
use onyx_terminal::{
    Cursor, KeyMods, Screen, ShellKind, TerminalSession, TerminalSize, encode_key,
    grid::{MouseProtocol, PromptState},
    mouse::{MouseAction, MouseButtonKind, MouseInput, encode_mouse},
};

/// Cadence of the output poll while the panel is visible.
const TERMINAL_WAKE_INTERVAL: Duration = Duration::from_millis(25);

/// How long a second press on the same cell still counts as a double click.
///
/// Windows' double-click time is a `GetDoubleClickTime()` value, and this crate holds no Win32
/// access; 500 ms is its default, and both presses have to land on the very same cell, so a fixed
/// window is not noticeable. It only matters for the routed press path, which is handed a
/// position but not the platform's click count.
const TERMINAL_CLICK_INTERVAL: Duration = Duration::from_millis(500);

/// How long the shell must go without new output before a `cd` may be typed into it.
///
/// Below that the shell still looks busy - it is printing a build, a prompt with a slow
/// profile script, or the answer to the user's last command - and a `cd` would be spliced into
/// that output.
pub(crate) const TERMINAL_IDLE_BEFORE_CD: Duration = Duration::from_millis(700);

/// Height of the window chrome around the workspace (tab strip, navigation bar, toolbar and
/// status bar). `workspace_files_height` subtracts the same constant, so the dock's cap and the
/// panes' budget agree.
pub(crate) const WORKSPACE_CHROME_HEIGHT: f32 = 178.0;

/// Byte a keyboard sends for `Ctrl+L`: form feed.
///
/// This is what Clear writes when it may not type a command. A line editor (PowerShell's
/// PSReadLine binds it to `ClearScreen`) and every full-screen program (`vim`, `less`, `htop`)
/// read it as "redraw the screen", and it can never turn into a command line: there is no
/// carriage return in it.
const TERMINAL_REDRAW_BYTE: u8 = 0x0C;

/// Keys a Windows keyboard can report for the grave/backquote key.
///
/// German layouts have no dedicated grave key: the key next to Backspace is a dead acute
/// (`´`) and Shift turns it into a backquote, so the acute names are accepted too. The raw
/// character is checked as well, because the reported key name differs between layouts.
const TERMINAL_GRAVE_KEYS: [&str; 4] = ["`", "grave", "backquote", "dead_grave"];

/// Whether `ev` is the toggle chord's key on this layout.
fn is_terminal_toggle_key(ev: &KeyDownEvent) -> bool {
    TERMINAL_GRAVE_KEYS.contains(&ev.keystroke.key.as_str())
        || matches!(ev.keystroke.key_char.as_deref(), Some("`" | "´"))
}

/// Where one pointer event over the grid goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalPointerRoute {
    /// Encoded as a mouse report and written to the program's stdin; the panel does nothing else
    /// with the event, so a click never becomes a selection and a report on top of it.
    Report,
    /// The panel keeps the event: focus, selection, its own menu or the scrollback.
    Local,
}

/// What a Clear request may do with the shell it found.
///
/// The three outcomes of [`terminal_clear_route`], in the order the gate tries them: type the
/// shell's own clear command, redraw through it, or leave it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalClearRoute {
    /// Type the shell's own clear command (`cls` / `Clear-Host`).
    ShellCommand,
    /// Write the redraw byte `Ctrl+L`: a program and a line editor handle it, and it can never
    /// become a command line.
    Redraw,
    /// Write nothing at all, because the only byte left would land in a line the user is typing.
    HoldBack,
}

/// The modifiers one mouse report carries.
///
/// The report format has a flag each for Shift, Alt and Control, and none for the Windows key.
/// Shift is read from here rather than from a second source because it is also the modifier that
/// forces an event to stay local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct TerminalReportModifiers {
    /// Shift: keeps the pointer and the wheel local (the Windows Terminal convention).
    pub shift: bool,
    /// Alt, reported as the Meta flag.
    pub alt: bool,
    /// Control, reported as its own flag.
    pub ctrl: bool,
}

impl TerminalReportModifiers {
    /// The report modifiers of a GPUI modifier state.
    #[must_use]
    fn from_gpui(modifiers: &gpui_kit::Modifiers) -> Self {
        Self {
            shift: modifiers.shift,
            alt: modifiers.alt,
            ctrl: modifiers.control,
        }
    }
}

/// What the program in the panel asked for with the DEC private mouse modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct TerminalMouseModes {
    /// Reporting mode the program chose; [`MouseProtocol::Off`] means the pointer is the UI's.
    pub protocol: MouseProtocol,
    /// Whether the bytes use the SGR (`CSI < … M/m`) form instead of the legacy X10 one.
    pub sgr: bool,
}

impl TerminalMouseModes {
    /// Whether a pointer event belongs to the program, given the modifier that overrides it.
    ///
    /// This is the whole routing decision: a dead shell and [`MouseProtocol::Off`] leave every
    /// event to the panel, Shift always does - the panel cannot do a selection otherwise - and
    /// every other reporting mode takes the event.
    #[must_use]
    pub(crate) fn route(self, shift: bool) -> TerminalPointerRoute {
        if self.protocol == MouseProtocol::Off || shift {
            TerminalPointerRoute::Local
        } else {
            TerminalPointerRoute::Report
        }
    }

    /// Whether the program asked for reports at all, wheel and motion included.
    #[must_use]
    pub(crate) fn is_reporting(self) -> bool {
        self.protocol != MouseProtocol::Off
    }
}

/// Pointer state the grid's listeners keep between events.
///
/// The routed listeners hand over a button and a position rather than the event itself, so what
/// the modifiers were and which button a report left down has to be remembered here. A report
/// keeps the flags it was pressed with (`on_modifiers_changed` refreshes them for the hover
/// paths), so a Shift released mid-drag cannot split one gesture between the program and the
/// panel.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TerminalPointerState {
    /// Modifiers the next report carries.
    modifiers: TerminalReportModifiers,
    /// Button the program has down because its press was reported.
    reported_button: Option<MouseButtonKind>,
    /// Last press the panel handled itself, for counting double and triple clicks.
    click: Option<TerminalClick>,
}

/// One press the panel handled itself, so a rapid second press can select a word.
#[derive(Debug, Clone, Copy)]
struct TerminalClick {
    /// When the press happened.
    at: Instant,
    /// Cell it landed on.
    cell: TerminalCellPos,
    /// How many presses in a row this was, capped at three so a fourth keeps the row.
    count: usize,
}

/// Rows of the grid, rebuilt only when the session generation (or the exit flag) changes.
#[derive(Debug, Default)]
pub(crate) struct TerminalRowsCache {
    /// Session generation these rows were built from.
    generation: u64,
    /// Column count of the grid these rows came from.
    pub(crate) cols: u16,
    /// Row count of the grid these rows came from.
    pub(crate) rows: u16,
    pub(crate) cursor: Cursor,
    pub(crate) scroll_offset: usize,
    pub(crate) exited: bool,
    pub(crate) lines: Vec<Vec<TerminalRun>>,
}

impl TerminalRowsCache {
    /// Whether the cache needs rebuilding for `generation`/`exited`.
    fn is_stale(&self, generation: u64, exited: bool) -> bool {
        self.generation != generation || self.exited != exited
    }

    /// Copies the current screen into styled runs.
    fn rebuild(&mut self, session: &TerminalSession) {
        self.generation = session.generation();
        self.exited = session.is_exited();
        session.with_screen(|screen| {
            self.cols = screen.cols();
            self.rows = screen.rows();
            self.cursor = screen.cursor();
            self.scroll_offset = screen.scroll_offset();
            self.lines.clear();
            self.lines.reserve(usize::from(screen.rows()));
            for row in 0..screen.rows() {
                self.lines.push(group_row_runs(screen.row(row)));
            }
        });
    }
}

/// Rows and columns of the last rendered grid, for the panel's accessibility description.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct TerminalGridSize {
    pub cols: u16,
    pub rows: u16,
}

impl OnyxExplorer {
    /// Opens the docked terminal, or closes it when it is already open.
    pub fn toggle_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_visible {
            self.close_terminal_panel(window, cx);
        } else {
            self.open_terminal_panel(window, cx);
        }
    }

    /// Shows the panel, spawns the shell on first use, and gives it the keyboard.
    pub fn open_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_visible = true;
        self.ensure_terminal_session(cx);
        self.refresh_terminal_size(cx);
        self.start_terminal_wake_loop(cx);
        self.persist_terminal_layout();
        window.focus(&self.terminal_focus, cx);
        // Focus moves without a frame, so record it here: a following `cd` must never be
        // spliced into what the user is typing.
        self.terminal_has_focus = true;
        cx.notify();
    }

    /// Hides the panel and stops polling. The shell keeps its scrollback so reopening resumes
    /// the same session; only dropping the explorer ends the process.
    pub fn close_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            return;
        }
        self.terminal_visible = false;
        self.clear_pending_terminal_cwd();
        // Dropping the task cancels the poll: no timer, no notify, no render while docked away.
        self.terminal_wake_task = None;
        // The panel's own menu has no panel to point at any more.
        self.terminal_menu = None;
        self.release_terminal_focus(window, cx);
        self.persist_terminal_layout();
        cx.notify();
    }

    /// Docks the panel to `dock`, re-measures the grid and persists the choice.
    ///
    /// The panel keeps its session across a dock change: only where it paints (and therefore
    /// the pseudo console's column count) moves.
    pub fn set_terminal_dock(&mut self, dock: TerminalDock, cx: &mut Context<Self>) {
        if self.terminal_dock == dock {
            return;
        }
        self.terminal_dock = dock;
        self.refresh_terminal_size(cx);
        self.persist_terminal_layout();
        self.status_message = Some(format!(
            "Terminal docked {}.",
            dock.label().to_ascii_lowercase()
        ));
        cx.notify();
    }

    /// Docks the panel to `dock`, opening it when it is closed, and gives it the keyboard.
    ///
    /// This is what the "Terminal: Dock Bottom/Left/Right" palette commands run, so asking for
    /// a dock never leaves the user with a hidden panel.
    pub fn dock_terminal_panel(
        &mut self,
        dock: TerminalDock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_terminal_dock(dock, cx);
        if self.terminal_visible {
            self.focus_terminal_panel(window, cx);
        } else {
            self.open_terminal_panel(window, cx);
        }
    }

    /// Drops a `cd` that was queued while the shell was busy or focused.
    pub(crate) fn clear_pending_terminal_cwd(&mut self) {
        self.terminal_cwd_request.cancel();
        self.terminal_pending_cwd = None;
    }

    pub(super) fn terminal_tab_in_pane(&self, pane: PaneId) -> Option<(PaneId, u64)> {
        self.pane_tabs(pane)
            .get(self.pane_active_tab_index(pane))
            .map(|tab| (pane, tab.id))
    }

    pub(super) fn detach_terminal_tab(&mut self, tab: (PaneId, u64)) {
        if self.terminal_tab == Some(tab) {
            self.terminal_tab = None;
            self.clear_pending_terminal_cwd();
        }
    }

    /// Cycles the panel through [`TerminalDock::ALL`]; the header button calls this.
    pub fn cycle_terminal_dock(&mut self, cx: &mut Context<Self>) {
        let next = self.terminal_dock.next();
        self.set_terminal_dock(next, cx);
    }

    /// Hands the keyboard back to the active file pane; the dock stays open.
    pub(crate) fn release_terminal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_focus = self.pane_focus_handle(self.active_pane).clone();
        if self.terminal_focus.is_focused(window) {
            window.focus(&pane_focus, cx);
            self.terminal_has_focus = false;
            cx.notify();
        }
    }

    /// Folder the shell runs in: the active pane's directory, or home for virtual folders
    /// (archives, remotes, the Recycle Bin) that cannot host a process.
    #[must_use]
    pub(crate) fn terminal_working_directory(&self) -> Option<PathBuf> {
        let path = self.active_directory();
        if path.is_dir() {
            return Some(path);
        }
        if self.home_path.is_dir() {
            return Some(self.home_path.clone());
        }
        None
    }

    /// Spawns the pseudo console for the active folder unless one is already running.
    ///
    /// `TerminalSession::spawn` creates the process and hands the output pipe to the crate's
    /// reader thread, so the UI thread never touches the pipe afterwards. Creating the process
    /// is the one synchronous step, and it only happens the first time the panel is opened.
    pub(crate) fn ensure_terminal_session(&mut self, cx: &mut Context<Self>) {
        if self
            .terminal
            .as_ref()
            .is_some_and(|session| !session.is_exited())
        {
            return;
        }
        self.clear_pending_terminal_cwd();
        self.terminal_tab = None;
        if self.terminal.take().is_some() {
            // The shell exited: drop the dead pseudo console so reopening the panel starts a
            // fresh one instead of typing into a closed pipe.
            self.terminal_rows_cache = TerminalRowsCache::default();
        }
        let Some(cwd) = self.terminal_working_directory() else {
            self.terminal_error =
                Some("No local folder is available to start a shell in.".to_string());
            cx.notify();
            return;
        };
        let shell = ShellKind::from_config(self.config.normalized_terminal());
        match TerminalSession::spawn(&cwd, shell, TerminalSize::DEFAULT) {
            Ok(session) => {
                self.terminal_generation = session.generation();
                let pane = if self.dual_pane {
                    self.active_pane
                } else {
                    PaneId::Primary
                };
                self.terminal_tab = self.terminal_tab_in_pane(pane);
                self.terminal_cwd = Some(cwd);
                self.terminal_error = None;
                self.terminal_rows_cache = TerminalRowsCache::default();
                self.terminal = Some(session);
            }
            Err(error) => {
                self.terminal = None;
                self.terminal_cwd = Some(cwd.clone());
                self.terminal_error = Some(format!(
                    "Could not start {} in {}: {error}",
                    shell.label(),
                    cwd.display()
                ));
            }
        }
        cx.notify();
    }

    /// Pixel height of the panel, from the persisted preference and the window height.
    ///
    /// Delegates to the splitter's geometry so the dock and the file panes agree on how much
    /// room the workspace has left.
    #[must_use]
    pub(crate) fn terminal_panel_height(&self) -> f32 {
        splitter::compute_terminal_panel_height(
            self.terminal_visible,
            self.terminal_height,
            self.viewport_size.1,
            WORKSPACE_CHROME_HEIGHT,
        )
    }

    /// Width the side-docked panel column takes out of a workspace that is `content_w` wide.
    ///
    /// Delegates to the splitter's geometry, which also owns the collapse decision for a window
    /// that cannot host both the panel and a usable file pane.
    #[must_use]
    pub(crate) fn terminal_side_width(&self, content_w: f32) -> f32 {
        if !self.terminal_dock.is_side() {
            return 0.0;
        }
        let sidebar_w = if self.sidebar_visible {
            onyx_config::clamp_sidebar_width(self.sidebar_width) + splitter::SPLITTER_WIDTH
        } else {
            0.0
        };
        let preview_w = if self.preview_visible {
            onyx_config::clamp_preview_width(self.preview_width).unwrap_or(if self.dual_pane {
                onyx_config::DEFAULT_PREVIEW_WIDTH_DUAL
            } else {
                onyx_config::DEFAULT_PREVIEW_WIDTH_SINGLE
            }) + splitter::SPLITTER_WIDTH
        } else {
            0.0
        };
        splitter::compute_terminal_side_width(
            self.terminal_visible,
            self.terminal_width,
            content_w,
            sidebar_w,
            preview_w,
        )
    }

    /// Width the side dock takes out of the workspace row: the panel column and its splitter.
    #[must_use]
    pub(crate) fn terminal_side_space_width(&self, content_w: f32) -> f32 {
        let width = self.terminal_side_width(content_w);
        if width > 0.0 {
            width + splitter::SPLITTER_WIDTH
        } else {
            0.0
        }
    }

    /// Rendered pixel width of the panel under the current dock.
    ///
    /// The bottom dock spans the window; a side dock is the clamped column width, which is
    /// `0.0` when the window cannot host it.
    #[must_use]
    pub(crate) fn terminal_panel_width(&self) -> f32 {
        let (pad_left, pad_right, _) = self.workspace_frame_pads();
        let content_w = (self.viewport_size.0 - pad_left - pad_right).max(0.0);
        self.terminal_side_width(content_w)
    }

    /// Pixel box the panel occupies, which is what the grid is measured against.
    #[must_use]
    pub(crate) fn terminal_panel_box(&self) -> (f32, f32) {
        if self.terminal_dock.is_side() {
            (self.terminal_panel_width(), self.workspace_files_height())
        } else {
            (self.viewport_size.0, self.terminal_panel_height())
        }
    }

    /// Whether the panel has room to be mounted: width for a side dock, height for the bottom
    /// dock.
    #[must_use]
    pub(crate) fn terminal_panel_has_room(&self) -> bool {
        if !self.terminal_visible {
            return false;
        }
        if self.terminal_dock.is_side() {
            self.terminal_panel_width() > 0.0
        } else {
            self.terminal_panel_height() > 0.0
        }
    }

    /// Re-measures the monospace cell and resizes the pseudo console to the panel.
    ///
    /// This is the one path a zoom level has to touch: the cell metrics are shaped for the
    /// configured font size, and the pseudo console is resized afterwards from the metrics that
    /// came out, exactly as it is after a dock or splitter change.
    pub(crate) fn refresh_terminal_size(&mut self, cx: &mut Context<Self>) {
        if self.terminal.is_none() {
            return;
        }
        let box_size = self.terminal_panel_box();
        let font_size = self.config.clamped_terminal_font_size();
        let family = self.config.terminal_font_family;
        let remeasure = self.terminal_measured_box.is_none_or(|last| {
            (last.0 - box_size.0).abs() > 0.5 || (last.1 - box_size.1).abs() > 0.5
        }) || (self.terminal_measured_font_size - font_size).abs() > 0.001
            || self.terminal_measured_font_family != family;
        if remeasure {
            self.terminal_cell_metrics = measure_terminal_cell_metrics(cx, font_size, family);
            self.terminal_measured_box = Some(box_size);
            self.terminal_measured_font_size = font_size;
            self.terminal_measured_font_family = family;
        }
        // An exited shell also pays for its footer row, so the grid keeps its last line.
        let footer_h = if self.terminal_rows_cache.exited {
            terminal_panel::TERMINAL_EXIT_FOOTER_HEIGHT
        } else {
            0.0
        };
        let size = terminal_panel::terminal_size_for_panel(
            box_size.0,
            box_size.1 - footer_h,
            self.terminal_cell_metrics,
        );
        if let Some(session) = self.terminal.as_mut()
            && session.size() != size
        {
            session.resize(size);
            self.terminal_generation = session.generation();
        }
    }

    /// Sends raw bytes to the shell's stdin and reports whether that failed.
    ///
    /// A failed write leaves the session running, so it is reported instead of painted over the
    /// grid. The caller decides when to repaint, which is what lets the 25 ms wake loop fold a
    /// failed `cd` into the one `notify` it owes per tick.
    fn send_terminal_input(&mut self, bytes: &[u8]) -> bool {
        let Some(session) = self.terminal.as_ref() else {
            return false;
        };
        match session.write(bytes) {
            Ok(()) => false,
            Err(error) => {
                self.status_message = Some(format!("Terminal input failed: {error}"));
                true
            }
        }
    }

    /// Sends raw bytes to the shell's stdin, repainting only when the write failed.
    pub(crate) fn write_terminal_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if self.send_terminal_input(bytes) {
            cx.notify();
        }
    }

    /// Rebuilds the render rows when the session produced output or exited.
    ///
    /// The selection is kept across output (a running build must not steal it mid-copy) but
    /// clamped to the grid, so a resize cannot leave corners pointing outside the screen.
    pub(crate) fn refresh_terminal_rows_cache(&mut self) {
        let Some(session) = self.terminal.as_ref() else {
            return;
        };
        let generation = session.generation();
        let exited = session.is_exited();
        if self.terminal_rows_cache.is_stale(generation, exited) {
            self.terminal_rows_cache.rebuild(session);
        }
        self.terminal_generation = generation;
        if let Some(selection) = self.terminal_selection {
            let cols = self.terminal_rows_cache.cols;
            let rows = self.terminal_rows_cache.rows;
            if cols == 0 || rows == 0 {
                self.terminal_selection = None;
            } else {
                let clamped = selection.clamped(cols, rows);
                if clamped != selection {
                    self.terminal_selection = Some(clamped);
                }
            }
        }
    }

    /// Polls the session generation while the panel is visible.
    ///
    /// One `cx.notify()` per tick, whatever the tick found to do - never one per output chunk and
    /// never one per signal: the reader thread bumps the counter for every read, and a
    /// `cargo build` would otherwise schedule thousands of frames a second. Every step below only
    /// raises a `dirty` flag, and the single `notify` at the end turns the whole tick into at
    /// most one frame.
    fn start_terminal_wake_loop(&mut self, cx: &mut Context<Self>) {
        if self.terminal_wake_task.is_some() || self.terminal.is_none() {
            return;
        }
        self.terminal_wake_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TERMINAL_WAKE_INTERVAL).await;
                let Ok(keep_running) = this.update(cx, |explorer, cx| {
                    if !explorer.terminal_visible {
                        return false;
                    }
                    let Some(session) = explorer.terminal.as_ref() else {
                        return false;
                    };
                    let generation = session.generation();
                    let exited = session.poll_exited();
                    // Everything the tick discovers lands in this one flag, so the documented
                    // "at most one notify per tick" stays true whatever the tick had to do.
                    let mut dirty = false;
                    if generation != explorer.terminal_generation
                        || exited != explorer.terminal_rows_cache.exited
                    {
                        explorer.terminal_generation = generation;
                        // Fresh output: the shell is busy, so a following `cd` has to wait.
                        explorer.terminal_last_output_at = Instant::now();
                        dirty = true;
                    }
                    // A shell that reports its own folder through `OSC 7` is the truth about
                    // where it is; adopting it here keeps the header and the follow logic from
                    // going stale after a `cd` typed into the shell.
                    if explorer.adopt_terminal_reported_cwd() {
                        dirty = true;
                    }
                    // A `cd` that was held back lands here, one tick after the shell is free.
                    // It repaints too when the queued folder is gone: the header shows it.
                    if explorer.try_apply_terminal_cwd() {
                        dirty = true;
                    }
                    // The cursor blink rides on this same tick: one notify per phase flip,
                    // never a second timer.
                    if explorer.advance_terminal_cursor_blink(Instant::now(), cx.reduce_motion()) {
                        dirty = true;
                    }
                    if dirty {
                        cx.notify();
                    }
                    true
                }) else {
                    // The explorer was dropped; stop polling.
                    return;
                };
                if !keep_running {
                    return;
                }
            }
        }));
    }

    /// Moves keyboard focus into the panel and makes sure a shell exists.
    pub(crate) fn focus_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            self.open_terminal_panel(window, cx);
            return;
        }
        self.ensure_terminal_session(cx);
        window.focus(&self.terminal_focus, cx);
        self.terminal_has_focus = true;
        cx.notify();
    }

    /// Routes one keystroke to the shell while the panel has focus.
    ///
    /// The panel's own listener runs during the bubble phase of the focused node, before the
    /// explorer root's handler, so Ctrl+C, Ctrl+W, Ctrl+A and Tab reach the shell instead of
    /// Onyx's shortcuts - unless one of the panel's few own chords applies.
    ///
    /// Which chord means what is decided by the panel's two tables and nowhere else:
    /// [`is_terminal_release_focus_key`] owns `Ctrl+Shift+Escape` (hand the keyboard back),
    /// [`classify_terminal_selection_key`] owns the chords that depend on the selection (with a
    /// selection `Escape` drops it and `Ctrl+C` copies it), and [`classify_terminal_key`] owns
    /// everything else. A bare `Escape` without a selection therefore reaches the shell, which is
    /// what lets `vim` leave insert mode and `less` close its help; the handler only executes the
    /// action a table produced ([`terminal_key_route`]).
    ///
    /// `KeyDownEvent::prefer_character_input` is passed through as
    /// [`KeyMods::character_input`]: Windows reports Right Alt (AltGr) as Ctrl+Alt, and only that
    /// flag says the keystroke produced real text (`@ € { } [ ] \ | ~` on a German layout)
    /// instead of a control chord.
    pub(crate) fn handle_terminal_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An open context menu owns the keyboard first: arrows move the highlight, Enter runs the
        // row, Escape closes. Any other key closes it and falls through to the shell.
        if self.handle_terminal_menu_key(ev, cx) {
            cx.stop_propagation();
            return;
        }
        let modifiers = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        let route = terminal_key_route(
            key,
            modifiers.control,
            modifiers.alt,
            modifiers.shift,
            ev.prefer_character_input,
            self.terminal_selection.is_some(),
        );
        let action = match route {
            TerminalKeyRoute::ReleaseFocus => {
                // The dock stays open; the file pane takes the keyboard back.
                self.release_terminal_focus(window, cx);
                cx.stop_propagation();
                return;
            }
            TerminalKeyRoute::Action(action) => action,
        };
        match action {
            TerminalKeyAction::Copy => self.copy_terminal_selection(cx),
            TerminalKeyAction::Paste => self.paste_terminal_clipboard(cx),
            TerminalKeyAction::SelectAll => self.select_terminal_screen(cx),
            // Zooming is handled here, before the explorer root sees the keystroke, so
            // Ctrl+plus never steps the file grid while the shell holds the keyboard. Outside
            // the panel the same chords keep their existing meaning.
            TerminalKeyAction::ZoomIn => self.zoom_terminal_font(1, cx),
            TerminalKeyAction::ZoomOut => self.zoom_terminal_font(-1, cx),
            TerminalKeyAction::ZoomReset => self.reset_terminal_font_size(cx),
            // `Escape` over a selection, from the table that reads the selection: drop it and
            // keep the keyboard where it is, so the next `Escape` is the shell's.
            TerminalKeyAction::ClearSelection => self.clear_terminal_selection(cx),
            TerminalKeyAction::SendToShell => {
                let mods = KeyMods {
                    ctrl: modifiers.control,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                    character_input: ev.prefer_character_input,
                };
                let key_char = ev
                    .keystroke
                    .key_char
                    .as_deref()
                    .and_then(|text| text.chars().next());
                if let Some(bytes) = encode_key(key, key_char, mods) {
                    self.write_terminal_input(&bytes, cx);
                }
                // Typing always pulls the viewport back to the line the shell is writing to.
                self.scroll_terminal_to_bottom(cx);
            }
        }
        // Everything else belongs to the shell, including keys Onyx would otherwise claim.
        cx.stop_propagation();
    }

    /// Pastes the clipboard into the shell as one bracketed-paste-safe edit.
    ///
    /// The text goes through `terminal_paste_bytes`, which turns every line break into the one
    /// Enter byte a terminal sends, drops one trailing line break (so a line copied with its
    /// newline never runs by itself) and, when the shell asked for bracketed paste with
    /// `CSI ? 2004 h`, wraps the payload in `CSI 200 ~` … `CSI 201 ~` so a three-line paste
    /// arrives as one edit instead of three commands.
    pub(crate) fn paste_terminal_clipboard(&mut self, cx: &mut Context<Self>) {
        if self
            .terminal
            .as_ref()
            .is_none_or(|session| session.is_exited())
        {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        if text.is_empty() {
            self.status_message = Some("The clipboard holds no text to paste.".to_string());
            cx.notify();
            return;
        }
        let bracketed = self
            .terminal
            .as_ref()
            .is_some_and(|session| session.with_screen(Screen::bracketed_paste_enabled));
        let bytes = terminal_panel::terminal_paste_bytes(&text, bracketed);
        if bytes.is_empty() {
            return;
        }
        let lines = text.lines().count().max(1);
        self.write_terminal_input(&bytes, cx);
        if bracketed && lines > 1 {
            self.status_message = Some(format!("Pasted {lines} lines."));
        }
        self.scroll_terminal_to_bottom(cx);
        cx.notify();
    }

    /// Sets the grid font size, re-measuring the cell and resizing the pseudo console.
    ///
    /// The size is clamped (see [`clamp_terminal_font_size`]), persisted with the rest of the
    /// config, and turned into a new grid size through
    /// [`OnyxExplorer::refresh_terminal_size`] - the same path a dock change or a splitter drag
    /// takes, so a zoom can never leave the shell's column count behind the painted one.
    pub fn set_terminal_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = clamp_terminal_font_size(size);
        if (self.config.clamped_terminal_font_size() - size).abs() < f32::EPSILON {
            return;
        }
        self.config.terminal_font_size = size;
        self.persist_config();
        self.refresh_terminal_size(cx);
        self.status_message = Some(format!("Terminal font size: {size} px."));
        cx.notify();
    }

    /// Picks the monospace face of the grid, re-measuring the cell and resizing the console.
    ///
    /// The advance width differs between faces, so this takes the same re-measure path a zoom
    /// does instead of assuming the grid keeps its columns.
    pub fn set_terminal_font_family(&mut self, family: TerminalFontFamily, cx: &mut Context<Self>) {
        if self.config.terminal_font_family == family {
            return;
        }
        self.config.terminal_font_family = family;
        self.persist_config();
        self.refresh_terminal_size(cx);
        self.status_message = Some(format!("Terminal font: {}.", family.label()));
        cx.notify();
    }

    /// Moves the grid font size `steps` zoom steps, one pixel each.
    pub fn zoom_terminal_font(&mut self, steps: i32, cx: &mut Context<Self>) {
        let size = step_terminal_font_size(self.config.clamped_terminal_font_size(), steps);
        self.set_terminal_font_size(size, cx);
    }

    /// Puts the grid font size back to [`DEFAULT_TERMINAL_FONT_SIZE`], the reset entry.
    pub fn reset_terminal_font_size(&mut self, cx: &mut Context<Self>) {
        if (self.config.clamped_terminal_font_size() - DEFAULT_TERMINAL_FONT_SIZE).abs()
            < f32::EPSILON
        {
            self.status_message = Some("Terminal font size is already at its default.".to_string());
            cx.notify();
            return;
        }
        self.set_terminal_font_size(DEFAULT_TERMINAL_FONT_SIZE, cx);
    }

    /// Advances the cursor blink phase, and reports whether the painted phase changed.
    ///
    /// The cursor blinks only while the panel holds the keyboard, the shell is alive and motion
    /// is allowed ([`Context::reduce_motion`]); otherwise it stays solid, so a reduced-motion
    /// theme gets a steady block and an unfocused panel has nothing to repaint. Called from the
    /// existing 25 ms wake loop, so a blink costs one `notify` per phase - twice a second - and
    /// never a timer of its own.
    pub(crate) fn advance_terminal_cursor_blink(
        &mut self,
        now: Instant,
        reduce_motion: bool,
    ) -> bool {
        let shell_alive = self
            .terminal
            .as_ref()
            .is_some_and(|session| !session.is_exited());
        if !terminal_cursor_blinks(
            self.terminal_visible && self.terminal_has_focus,
            shell_alive,
            reduce_motion,
        ) {
            // Nothing to blink: paint a solid cursor and let the next phase start fresh.
            self.terminal_cursor_blink_at = now;
            let changed = !self.terminal_cursor_on;
            self.terminal_cursor_on = true;
            return changed;
        }
        if now.saturating_duration_since(self.terminal_cursor_blink_at)
            < TERMINAL_CURSOR_BLINK_INTERVAL
        {
            return false;
        }
        self.terminal_cursor_blink_at = now;
        self.terminal_cursor_on = !self.terminal_cursor_on;
        true
    }

    /// Copies the selected cells to the clipboard as text, one `\r\n` separated line per row.
    pub(crate) fn copy_terminal_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.terminal_selection else {
            return;
        };
        let cols = self.terminal_rows_cache.cols;
        let rows = self.terminal_rows_cache.rows;
        let Some(session) = self.terminal.as_ref() else {
            return;
        };
        let text = session.with_screen(|screen| {
            terminal_panel::terminal_selection_text(screen, selection, cols, rows)
        });
        if text.is_empty() {
            self.status_message = Some("Nothing to copy in the selection.".to_string());
            cx.notify();
            return;
        }
        let lines = text.lines().count().max(1);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status_message = Some(if lines > 1 {
            format!("Copied {lines} lines to the clipboard.")
        } else {
            "Copied the selected text to the clipboard.".to_string()
        });
        cx.notify();
    }

    /// Selects the whole visible screen, the terminal counterpart of Ctrl+A.
    pub(crate) fn select_terminal_screen(&mut self, cx: &mut Context<Self>) {
        let cols = self.terminal_rows_cache.cols;
        let rows = self.terminal_rows_cache.rows;
        if cols == 0 || rows == 0 {
            return;
        }
        self.terminal_selection = Some(TerminalSelection::screen(cols, rows));
        self.terminal_selection_anchor = None;
        cx.notify();
    }

    /// Drops the selection, if there is one.
    pub(crate) fn clear_terminal_selection(&mut self, cx: &mut Context<Self>) {
        self.terminal_selection_anchor = None;
        if self.terminal_selection.take().is_some() {
            cx.notify();
        }
    }

    /// Cell under a window position, from the cell origin the last frame painted.
    ///
    /// A pointer on the right half of a wide glyph lands on its continuation column, which
    /// carries no character; the cell is pulled back to the column the glyph starts at, so a
    /// click either half behaves the same for selection, word lookup and the copy that
    /// follows.
    #[must_use]
    pub(crate) fn terminal_pointer_cell(&self, pointer: (f32, f32)) -> Option<TerminalCellPos> {
        let origin = (*self.terminal_grid_origin.borrow())?;
        let cols = self.terminal_rows_cache.cols;
        let rows = self.terminal_rows_cache.rows;
        if cols == 0 || rows == 0 {
            return None;
        }
        let cell = terminal_panel::terminal_cell_at(
            pointer,
            origin,
            self.terminal_cell_metrics,
            cols,
            rows,
        );
        let session = self.terminal.as_ref()?;
        Some(session.with_screen(|screen| terminal_snap_to_glyph(screen.row(cell.row), cell)))
    }

    /// What the program in the panel asked for with the DEC private mouse modes.
    ///
    /// An exited shell asked for nothing: its mode bits are as dead as its pipes.
    #[must_use]
    pub(crate) fn terminal_mouse_modes(&self) -> TerminalMouseModes {
        self.terminal
            .as_ref()
            .filter(|session| !session.is_exited())
            .map_or(TerminalMouseModes::default(), |session| {
                session.with_screen(|screen| TerminalMouseModes {
                    protocol: screen.mouse_protocol(),
                    sgr: screen.mouse_sgr(),
                })
            })
    }

    /// What the shell last said about its prompt through `OSC 133`.
    ///
    /// [`PromptState::Unknown`] for a shell without the integration hook, which is what keeps the
    /// historical quiet-window heuristic in charge for `cmd.exe`.
    #[must_use]
    pub(crate) fn terminal_prompt_state(&self) -> PromptState {
        self.terminal
            .as_ref()
            .map_or(PromptState::Unknown, |session| {
                session.with_screen(Screen::prompt_state)
            })
    }

    /// Folder the shell is in now: its own `OSC 7` report when it has one, otherwise the folder
    /// the panel last sent it to.
    #[must_use]
    pub(crate) fn terminal_current_directory(&self) -> Option<PathBuf> {
        self.reported_terminal_cwd()
            .or_else(|| self.terminal_cwd.clone())
    }

    /// Whether the running shell can report its own working directory.
    ///
    /// `false` means [`OnyxExplorer::terminal_cwd`] - and with it the folder the panel shows - is
    /// only where Onyx last *sent* the shell, not where the shell is: a `cd` typed by hand, a
    /// script or a `git checkout` moves the shell without the UI hearing about it. A hint that
    /// claims a folder should use this to say "last known folder" instead of stating a fact.
    #[must_use]
    pub(crate) fn terminal_shell_reports_folder(&self) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|session| terminal_shell_has_prompt_hook(session.shell()))
    }

    /// Folder the shell still has to move to, while a queued `cd` waits for the shell to be quiet.
    ///
    /// This is what the panel's header renders as a "waits for the shell" hint next to the folder
    /// it shows. With follow-the-folder on and a chatty shell - a build, a watch task, a prompt
    /// script that prints - the queued folder can wait a long time, and without the hint the
    /// panel would keep showing the old folder with no sign that a move is pending, which is how
    /// a silently stuck `cd` looked.
    #[must_use]
    pub(crate) fn terminal_pending_folder(&self) -> Option<&Path> {
        self.terminal_pending_cwd.as_deref()
    }

    /// The shell's own idea of its working directory, when it reports one.
    #[must_use]
    fn reported_terminal_cwd(&self) -> Option<PathBuf> {
        self.terminal.as_ref().and_then(|session| {
            session.with_screen(|screen| screen.reported_cwd().map(Path::to_path_buf))
        })
    }

    /// Adopts the shell's own working directory, so a `cd` typed into the shell, a script or a
    /// `git checkout` cannot leave Onyx's idea of the folder behind.
    ///
    /// Returns whether the panel has something new to show: the recorded folder moved, or a
    /// queued `cd` was dropped because the shell already sits there. A shell without the
    /// integration hook reports nothing and the typed-`cd` bookkeeping stays exactly as it was.
    ///
    /// # No filesystem check on this path
    ///
    /// This runs from both the wake loop and [`OnyxExplorer::sync_terminal_for_render`], so it is
    /// a per-frame function, and it used to call `is_dir()` on the report. On a mapped drive
    /// whose server has gone away that call is an SMB round trip that blocks the UI thread for
    /// the whole timeout - once per frame, from a value the shell itself just printed. The check
    /// is gone rather than cached: a report is the shell's statement about *itself*, and
    /// second-guessing it cannot make it truer (the shell stays where it is whether or not the
    /// folder still answers). Everything that does need a usable local folder validates it on a
    /// path that is not per-frame - [`OnyxExplorer::terminal_working_directory`] before spawning,
    /// the `Open folder here` menu entry, and the shell's own refused `cd`, whose write failure
    /// [`OnyxExplorer::send_terminal_input`] reports. Caching per generation would only shrink
    /// the stall to once per output burst, which is still one blocking round trip inside a
    /// frame while the shell is busy.
    fn adopt_terminal_reported_cwd(&mut self) -> bool {
        let Some(reported) = self.reported_terminal_cwd() else {
            return false;
        };
        adopt_reported_folder(
            &mut self.terminal_cwd,
            &mut self.terminal_pending_cwd,
            &reported,
        )
    }

    /// Remembers the modifier keys for the pointer paths that cannot read the window.
    ///
    /// The routed listeners hand over a button and a position, not the event, so the window's
    /// `modifiers_changed` events are the only live source for a hover or a release. A press
    /// refreshes the same field from the window itself, which is authoritative.
    pub(crate) fn note_terminal_pointer_modifiers(&mut self, modifiers: gpui_kit::Modifiers) {
        self.terminal_pointer.modifiers = TerminalReportModifiers::from_gpui(&modifiers);
    }

    /// Routes a press over the grid: as a mouse report to the program, or as the panel's own
    /// focus, selection and context menu.
    ///
    /// A program that asked for reports does not read the keyboard for pointer input, so a press
    /// that is not forwarded leaves `vim`, `htop` or `less` looking frozen. Shift keeps the press
    /// local - that is the Windows Terminal convention, and without it a selection inside a
    /// full-screen program would be impossible.
    pub(crate) fn terminal_pointer_press(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The listener has no event to read the modifiers from, so the window answers for the
        // press itself; the value is remembered for the move and release that follow.
        let modifiers = TerminalReportModifiers::from_gpui(&window.modifiers());
        self.terminal_pointer.modifiers = modifiers;
        let Some(kind) = terminal_mouse_button_kind(button) else {
            // Back and forward have no VT report, and window navigation is not the panel's.
            return;
        };
        let pointer = terminal_pointer_point(position);
        if self.terminal_mouse_modes().route(modifiers.shift) == TerminalPointerRoute::Report {
            if button == MouseButton::Left {
                // A click into a full-screen program still puts the keyboard in the panel.
                self.focus_terminal_panel(window, cx);
            }
            self.close_terminal_context_menu(cx);
            // The program's own click handling replaces the panel's selection.
            self.clear_terminal_selection(cx);
            self.terminal_pointer.reported_button = Some(kind);
            self.terminal_pointer.click = None;
            self.report_terminal_mouse(pointer, MouseAction::Press(kind), modifiers, cx);
            // The program owns the press: no selection, no menu on top of it.
            cx.stop_propagation();
            return;
        }
        // Local: exactly the behaviour a click had before mouse reports existed.
        match button {
            MouseButton::Left => {
                let Some(cell) = self.terminal_pointer_cell(pointer) else {
                    return;
                };
                self.focus_terminal_panel(window, cx);
                self.close_terminal_context_menu(cx);
                let click_count = self.next_terminal_click_count(cell);
                self.start_terminal_selection_at(cell, click_count, cx);
            }
            MouseButton::Right => self.open_terminal_context_menu_at(pointer, window, cx),
            _ => {}
        }
    }

    /// Routes a movement over the grid: a motion report to the program, or the panel's own drag.
    pub(crate) fn terminal_pointer_move(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let pointer = terminal_pointer_point(position);
        let modifiers = self.terminal_pointer.modifiers;
        // A drag that started locally stays local: Shift may come off in the middle of a
        // selection without the rest of the gesture going to the program.
        let local_drag = self.terminal_selection_anchor.is_some();
        if !local_drag
            && self.terminal_mouse_modes().route(modifiers.shift) == TerminalPointerRoute::Report
        {
            // `encode_mouse` knows which protocols report motion at all (`?9` and `?1000` do
            // not); the modes that asked for it get every move.
            if self.report_terminal_mouse(pointer, MouseAction::Move, modifiers, cx) {
                cx.stop_propagation();
            }
            return;
        }
        self.update_terminal_selection(pointer, cx);
    }

    /// Routes a button release: the matching report, or the end of the panel's own drag.
    pub(crate) fn terminal_pointer_release(
        &mut self,
        button: MouseButton,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = terminal_mouse_button_kind(button) else {
            return;
        };
        let pointer = terminal_pointer_point(position);
        let modifiers = self.terminal_pointer.modifiers;
        let reported_press = self.terminal_pointer.reported_button == Some(kind);
        if reported_press {
            self.terminal_pointer.reported_button = None;
        }
        // A release belongs to whatever the press did: once the program has the button down it
        // has to see it go up, and a drag the panel started has to end in the panel.
        let local_drag = self.terminal_selection_anchor.is_some();
        if !local_drag
            && (reported_press
                || self.terminal_mouse_modes().route(modifiers.shift)
                    == TerminalPointerRoute::Report)
        {
            self.report_terminal_mouse(pointer, MouseAction::Release(kind), modifiers, cx);
            return;
        }
        self.end_terminal_selection(cx);
    }

    /// Bytes for one mouse report, written to the shell.
    ///
    /// Returns `false` when there is nothing to report: no cell under the pointer, or a protocol
    /// that does not carry this action at all (`?9` has neither release nor motion).
    fn report_terminal_mouse(
        &mut self,
        pointer: (f32, f32),
        action: MouseAction,
        modifiers: TerminalReportModifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let modes = self.terminal_mouse_modes();
        let Some((col, row)) = self.terminal_mouse_cell(pointer) else {
            return false;
        };
        let input = MouseInput {
            col,
            row,
            action,
            shift: modifiers.shift,
            alt: modifiers.alt,
            ctrl: modifiers.ctrl,
        };
        let Some(bytes) = encode_mouse(&input, modes.protocol, modes.sgr) else {
            return false;
        };
        self.write_terminal_input(&bytes, cx);
        true
    }

    /// Pointer cell in the 1-based form a mouse report carries.
    fn terminal_mouse_cell(&self, pointer: (f32, f32)) -> Option<(u16, u16)> {
        let cell = self.terminal_pointer_cell(pointer)?;
        Some((cell.col.saturating_add(1), cell.row.saturating_add(1)))
    }

    /// Reports a wheel notch to the program when it asked for pointer reports.
    ///
    /// Returns `true` when the notch was the program's, so the caller leaves the scrollback
    /// alone - `less`, `vim` and `htop` scroll their own viewport. Shift keeps the wheel local,
    /// as does a protocol without wheel reports, which leaves today's scrollback scrolling in
    /// place.
    fn report_terminal_wheel(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) -> bool {
        let Some(action) = terminal_wheel_action(&ev.delta) else {
            return false;
        };
        let modes = self.terminal_mouse_modes();
        let modifiers = TerminalReportModifiers::from_gpui(&ev.modifiers);
        if !modes.is_reporting() || modifiers.shift {
            return false;
        }
        let pointer = terminal_pointer_point(ev.position);
        self.report_terminal_mouse(pointer, action, modifiers, cx)
    }

    /// Click count of a press the panel handles itself.
    ///
    /// The routed listeners hand over a position rather than the platform's click count, so a
    /// press on the same cell within [`TERMINAL_CLICK_INTERVAL`] continues a run: two presses
    /// select the word, a third the whole row, and a fourth keeps the row.
    fn next_terminal_click_count(&mut self, cell: TerminalCellPos) -> usize {
        let now = Instant::now();
        let count = self.terminal_pointer.click.map_or(1, |last| {
            let quick = now.saturating_duration_since(last.at) <= TERMINAL_CLICK_INTERVAL;
            if quick && last.cell == cell {
                (last.count.saturating_add(1)).min(3)
            } else {
                1
            }
        });
        self.terminal_pointer.click = Some(TerminalClick {
            at: now,
            cell,
            count,
        });
        count
    }

    /// Starts a selection at `cell` for a press that was clicked `click_count` times.
    fn start_terminal_selection_at(
        &mut self,
        cell: TerminalCellPos,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        match click_count {
            0 | 1 => {
                // The drag that may follow decides what is selected, so a plain click clears.
                self.terminal_selection = None;
                self.terminal_selection_anchor = Some(cell);
            }
            2 => {
                self.terminal_selection_anchor = None;
                self.terminal_selection = self.terminal.as_ref().map(|session| {
                    session.with_screen(|screen| {
                        terminal_panel::terminal_word_at(screen.row(cell.row), cell)
                    })
                });
            }
            _ => {
                self.terminal_selection_anchor = None;
                self.terminal_selection = Some(TerminalSelection::row(
                    cell.row,
                    self.terminal_rows_cache.cols,
                ));
            }
        }
        cx.notify();
    }

    /// Extends an active drag to `pointer`, clamping to the grid edges.
    pub(crate) fn update_terminal_selection(
        &mut self,
        pointer: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        let Some(anchor) = self.terminal_selection_anchor else {
            return;
        };
        let Some(cell) = self.terminal_pointer_cell(pointer) else {
            return;
        };
        let cols = self.terminal_rows_cache.cols.max(1);
        let rows = self.terminal_rows_cache.rows.max(1);
        let selection = TerminalSelection::new(anchor, cell).clamped(cols, rows);
        if self.terminal_selection != Some(selection) {
            self.terminal_selection = Some(selection);
            cx.notify();
        }
    }

    /// Ends a drag; a press that never moved selects nothing.
    ///
    /// Only a drag that actually had an anchor is collapsed, so a double-click on a one-character
    /// token keeps its selection.
    pub(crate) fn end_terminal_selection(&mut self, cx: &mut Context<Self>) {
        let dragged = self.terminal_selection_anchor.take().is_some();
        if dragged
            && self
                .terminal_selection
                .is_some_and(|selection| selection.is_degenerate())
        {
            self.terminal_selection = None;
            cx.notify();
        }
    }

    /// Opens the panel's own context menu at a window position, taking the keyboard with it.
    fn open_terminal_context_menu_at(
        &mut self,
        pointer: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_terminal_panel(window, cx);
        self.terminal_menu = Some(TerminalMenuState::new(pointer));
        cx.notify();
    }

    /// Closes the panel's own context menu, if it is open.
    pub(crate) fn close_terminal_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.terminal_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Rows the panel's context menu shows right now.
    #[must_use]
    pub(crate) fn terminal_menu_items(&self) -> Vec<terminal_panel::TerminalMenuItem> {
        terminal_panel::terminal_menu_items(
            self.terminal_selection.is_some(),
            self.terminal
                .as_ref()
                .is_some_and(|session| !session.is_exited()),
        )
    }

    /// Keyboard navigation of the open context menu.
    ///
    /// Returns `true` when the keystroke belonged to the menu. Any other key closes the menu and
    /// returns `false`, so typing dismisses it and still reaches the shell.
    pub(crate) fn handle_terminal_menu_key(
        &mut self,
        ev: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut menu) = self.terminal_menu else {
            return false;
        };
        let items = self.terminal_menu_items();
        match ev.keystroke.key.as_str() {
            "escape" => self.close_terminal_context_menu(cx),
            "down" => {
                menu.move_focus(1, &items);
                self.terminal_menu = Some(menu);
                cx.notify();
            }
            "up" => {
                menu.move_focus(-1, &items);
                self.terminal_menu = Some(menu);
                cx.notify();
            }
            "enter" => {
                if let Some(action) = menu.focused_action(&items) {
                    self.execute_terminal_menu_action(action, cx);
                } else {
                    self.close_terminal_context_menu(cx);
                }
            }
            _ => {
                self.close_terminal_context_menu(cx);
                return false;
            }
        }
        true
    }

    /// Runs one entry of the panel's context menu.
    pub(crate) fn execute_terminal_menu_action(
        &mut self,
        action: TerminalMenuAction,
        cx: &mut Context<Self>,
    ) {
        self.close_terminal_context_menu(cx);
        match action {
            TerminalMenuAction::Copy => self.copy_terminal_selection(cx),
            TerminalMenuAction::Paste => self.paste_terminal_clipboard(cx),
            TerminalMenuAction::OpenFolderHere => {
                // The folder the shell is known to run in - its own report when it sends one,
                // the typed `cd` otherwise - and the browsing folder when that is unknown or no
                // longer local.
                let target = self
                    .terminal_current_directory()
                    .filter(|path| path.is_dir())
                    .unwrap_or_else(|| self.active_directory());
                if target.is_dir() {
                    self.navigate_to(target, cx);
                }
            }
            TerminalMenuAction::RestartShellHere => self.restart_terminal_shell(cx),
            TerminalMenuAction::Clear => self.clear_terminal_screen(cx),
        }
    }

    /// Global Ctrl+grave toggle, dispatched in the capture phase from the explorer root so it
    /// works from the file panes, the sidebar and the terminal itself.
    ///
    /// Ctrl+Plus and Ctrl+Minus stay with the font-size shortcuts; on a German keyboard the
    /// chord is Ctrl+Shift+` (the acute key next to Backspace).
    pub(crate) fn handle_terminal_shortcut(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = &ev.keystroke.modifiers;
        if !mods.control
            || mods.alt
            || !is_terminal_toggle_key(ev)
            || self.active_modal_surface().is_some()
        {
            return false;
        }
        self.toggle_terminal_panel(window, cx);
        cx.stop_propagation();
        true
    }

    /// Wheel scrolling over the panel: a mouse report to the program, or the screen's scrollback.
    ///
    /// This is the one wheel path the panel has, so the routing lives here rather than in a
    /// second listener: a program that asked for mouse reports gets the notch as a report (see
    /// [`OnyxExplorer::report_terminal_wheel`]) and the scrollback does not move, which is what
    /// makes `less`, `vim` and `htop` scroll their own view. Everything else - no reports, Shift
    /// held, or a protocol without wheel reports - scrolls the scrollback as before.
    ///
    /// A selection is dropped whenever the viewport actually moves: selection corners are
    /// visible rows, and after a scroll those rows hold different text, so keeping the range
    /// would copy something the user never marked. Anchoring it to absolute scrollback lines
    /// needs a `Screen` mapping the core crate does not expose yet.
    pub(crate) fn scroll_terminal(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.report_terminal_wheel(ev, cx) {
            cx.stop_propagation();
            return;
        }
        let cell_h = self.terminal_cell_metrics.cell_h;
        let lines = terminal_panel::terminal_scroll_delta(wheel_pixels(&ev.delta, cell_h), cell_h);
        if lines == 0 {
            return;
        }
        let Some(session) = self.terminal.as_ref() else {
            return;
        };
        if session.scroll_screen(lines) {
            self.terminal_generation = session.generation();
            self.terminal_selection = None;
            self.terminal_selection_anchor = None;
            cx.notify();
        }
    }

    /// Returns the viewport to the live line.
    pub(crate) fn scroll_terminal_to_bottom(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.terminal.as_ref() else {
            return;
        };
        // `Screen` only exposes `scroll(delta)` to the session, so scroll by exactly the
        // distance that is left instead of guessing at a large sentinel delta.
        let remaining = session.with_screen(|screen| {
            screen
                .scrollback_len()
                .saturating_sub(screen.scroll_offset())
        });
        if remaining == 0 {
            return;
        }
        let delta = i32::try_from(remaining).unwrap_or(i32::MAX);
        if session.scroll_screen(delta) {
            self.terminal_generation = session.generation();
            // Jumping back to the live line changes what the selected rows hold.
            self.terminal_selection = None;
            self.terminal_selection_anchor = None;
            cx.notify();
        }
    }

    /// Follows directory changes made in the shell's own explorer tab.
    /// The shell may be busy when navigation happens, so the wake loop retries the queued change.
    pub(crate) fn sync_terminal_cwd(
        &mut self,
        pane: PaneId,
        target: &Path,
        cx: &mut Context<Self>,
    ) {
        if !self.config.terminal_follow_folder
            || !self.terminal_visible
            || !terminal_tab_can_follow(self.terminal_tab, self.terminal_tab_in_pane(pane))
            || self
                .terminal
                .as_ref()
                .is_none_or(TerminalSession::is_exited)
        {
            return;
        }
        self.clear_pending_terminal_cwd();
        if Self::is_recycle_bin_path(target) {
            return;
        }
        let target_key = normalize_folder_key(target);
        if self
            .terminal_current_directory()
            .as_deref()
            .is_some_and(|cwd| normalize_folder_key(cwd) == target_key)
        {
            return;
        }

        // Verify the target on a worker; network and virtual paths may not be local directories.
        let target = target.to_path_buf();
        let cancel = CancellationToken::new();
        self.terminal_cwd_request = cancel.clone();
        let request = cancel.clone();
        let (tx, rx) = oneshot::channel();
        self.runtime.spawn_blocking(move || {
            if !request.is_cancelled() {
                let _ = tx.send(target.is_dir().then_some(target));
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(target)) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    if !cancel.is_cancelled() {
                        explorer.terminal_pending_cwd = Some(target);
                        explorer.try_apply_terminal_cwd();
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Writes the pending `cd` once the shell may take one and the panel is not focused.
    ///
    /// Runs from the navigation hook and from the 25 ms wake loop, so a folder queued up while
    /// the shell was busy lands as soon as it is free, without any timer of its own. "Free"
    /// always means quiet output: with the integration hook the marker sharpens which folder is
    /// current, but it cannot prove the shell sits at a prompt, so [`PromptState::Ready`] and
    /// [`PromptState::Unknown`] both wait for the quiet window and [`PromptState::Running`]
    /// never writes ([`terminal_cd_is_safe`]).
    ///
    /// Returns whether the panel has something new to show. A refused write returns `false` and
    /// changes nothing, so the wake loop can treat a quiet tick as no work at all; anything that
    /// moves [`OnyxExplorer::terminal_cwd`] or drops the queued folder - the folder the panel and
    /// the "waits for the shell" hint render - returns `true`. The repaint itself is the caller's:
    /// the tick folds this into its single `notify`.
    fn try_apply_terminal_cwd(&mut self) -> bool {
        let Some(target) = self.terminal_pending_cwd.clone() else {
            return false;
        };
        if !self.config.terminal_follow_folder
            || !self.terminal_visible
            || self.terminal_tab.is_none()
        {
            self.terminal_pending_cwd = None;
            return true;
        }
        if self.terminal_has_focus {
            // Typing into the shell: wait until the keyboard is elsewhere.
            return false;
        }
        let idle = terminal_session_is_idle(self.terminal_last_output_at, Instant::now());
        if !terminal_cd_is_safe(self.terminal_prompt_state(), idle) {
            // The shell is running a command, or it is still printing and reports no prompt.
            return false;
        }
        let Some(shell) = self
            .terminal
            .as_ref()
            .filter(|session| !session.is_exited())
            .map(TerminalSession::shell)
        else {
            self.terminal_pending_cwd = None;
            return true;
        };
        let command = terminal_cd_command(shell, &target);
        // A failed write is reported by the send itself; the folder bookkeeping moves either way
        // and the panel has to repaint for it.
        self.send_terminal_input(command.as_bytes());
        self.terminal_cwd = Some(target);
        self.terminal_pending_cwd = None;
        // The shell echoes the command, so treat it as busy again for the idle gate.
        self.terminal_last_output_at = Instant::now();
        true
    }

    /// Drops the running shell and starts a fresh one in the active folder.
    ///
    /// Scrollback is lost, and that is the point: a command that moved the shell somewhere the
    /// UI cannot see is forgotten, and the replacement process starts in the folder the user is
    /// browsing. The grid and the wake loop are rebuilt for the new session.
    pub fn restart_terminal_shell(&mut self, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            return;
        }
        // Dropping the session closes the pseudo console and ends its reader thread.
        self.terminal = None;
        self.terminal_wake_task = None;
        self.terminal_rows_cache = TerminalRowsCache::default();
        self.terminal_cwd = None;
        self.clear_pending_terminal_cwd();
        self.terminal_error = None;
        self.terminal_measured_box = None;
        self.terminal_has_focus = false;
        self.terminal_selection = None;
        self.terminal_selection_anchor = None;
        self.terminal_menu = None;
        // A new process starts with no reports asked for and no button held.
        self.terminal_pointer = TerminalPointerState::default();
        self.ensure_terminal_session(cx);
        self.terminal_last_output_at = Instant::now();
        self.refresh_terminal_size(cx);
        self.start_terminal_wake_loop(cx);
        let folder = self
            .terminal_cwd
            .clone()
            .unwrap_or_else(|| self.active_directory());
        self.status_message = Some(format!("Shell restarted in {}.", folder.display()));
        cx.notify();
    }

    /// Clears the grid through the shell, under the same gate the typed `cd` uses.
    ///
    /// Clear is the second and last feature that writes without a keystroke, so it asks exactly
    /// the question [`OnyxExplorer::try_apply_terminal_cwd`] asks: the keyboard is elsewhere, the
    /// shell is not running a command, and it has been quiet for [`TERMINAL_IDLE_BEFORE_CD`].
    /// Only then is `cls` / `Clear-Host` typed. A refused Clear never types a command at all -
    /// `cls\r` handed to a running `npm run dev` is input, and `cls\r` appended to a half-typed
    /// line runs that garbage - it either writes the redraw byte `Ctrl+L`, which a line editor
    /// and a full-screen program handle as "redraw", or nothing ([`terminal_clear_route`]). The
    /// status bar says which, so a Clear that did not clear is never silent.
    ///
    /// The screen *content* is not Onyx's to clear: [`TerminalSession::with_screen`] hands out an
    /// immutable [`Screen`], so the grid behind the shell's back is not reachable from here -
    /// hence the redraw byte rather than a local wipe.
    pub(crate) fn clear_terminal_screen(&mut self, cx: &mut Context<Self>) {
        let Some((shell, scroll_offset, exited)) = self.terminal.as_ref().map(|session| {
            (
                session.shell(),
                session.with_screen(|screen| screen.scroll_offset()),
                session.is_exited(),
            )
        }) else {
            return;
        };
        if scroll_offset > 0 {
            // Scrolled back: the first Clear returns to the live line, as it always did.
            self.scroll_terminal_to_bottom(cx);
            return;
        }
        if exited {
            // Nothing can be written into a dead pipe, and claiming otherwise would be the one
            // thing this panel is not allowed to do.
            self.status_message =
                Some("The shell has exited; restart it to clear the screen.".to_string());
            cx.notify();
            return;
        }
        let idle = terminal_session_is_idle(self.terminal_last_output_at, Instant::now());
        let route = terminal_clear_route(
            self.terminal_prompt_state(),
            idle,
            self.terminal_has_focus,
            self.terminal_shell_reports_folder(),
        );
        match route {
            TerminalClearRoute::ShellCommand => {
                let command = terminal_clear_command(shell);
                self.write_terminal_input(command.as_bytes(), cx);
                // The shell echoes the command, so treat it as busy again for the idle gate.
                self.terminal_last_output_at = Instant::now();
                self.status_message = Some(format!("Cleared the screen with {}.", shell.label()));
            }
            TerminalClearRoute::Redraw => {
                self.write_terminal_input(&[TERMINAL_REDRAW_BYTE], cx);
                self.status_message = Some(
                    "The shell is busy or holds the keyboard, so Onyx sent Ctrl+L instead of a \
                     clear command."
                        .to_string(),
                );
            }
            TerminalClearRoute::HoldBack => {
                self.status_message = Some(
                    "The shell holds the keyboard, and a redraw byte would land in the line being \
                     typed; nothing was written."
                        .to_string(),
                );
            }
        }
        cx.notify();
    }

    /// Per-frame hook: keeps the session, the grid size and the cached rows in step.
    ///
    /// Called once from `Render::render`, before the panel is mounted, so the panel only ever
    /// renders a cache that matches the current session generation.
    pub(crate) fn sync_terminal_for_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            // A closed panel takes no `cd`; nothing may stay queued behind it.
            self.clear_pending_terminal_cwd();
            self.terminal_has_focus = false;
            return;
        }
        // The frame is the only place the focus owner can be read, so remember it for the
        // follow-the-folder write that runs from the wake loop.
        self.terminal_has_focus = self.terminal_focus.is_focused(window);
        if self.terminal.is_none() && self.terminal_error.is_none() {
            // Restored as open from the session file: create the shell now, after Frame 1, and
            // never during startup of a window whose panel is closed. This is the whole restore
            // path - it spawns one process in the active folder with the shell the config names
            // (`ShellKind::from_config`) and leaves the dock side, height and width that
            // `initial_session` already restored untouched.
            self.ensure_terminal_session(cx);
        }
        // The shell's own report wins over the typed-`cd` bookkeeping, so the header badge is
        // right on this frame even after a `cd` the UI did not type.
        self.adopt_terminal_reported_cwd();
        // A finished splitter drag leaves a new height behind; write it down once the gesture
        // is over instead of on every drag frame.
        if self.splitter_drag.is_none()
            && (self.terminal_height != self.terminal_persisted_height
                || self.terminal_width != self.terminal_persisted_width)
        {
            self.persist_terminal_layout();
        }
        self.refresh_terminal_rows_cache();
        self.refresh_terminal_size(cx);
    }

    /// Rows and columns of the last built grid.
    #[must_use]
    pub(crate) fn terminal_grid_size(&self) -> TerminalGridSize {
        TerminalGridSize {
            cols: self.terminal_rows_cache.cols,
            rows: self.terminal_rows_cache.rows,
        }
    }

    /// Persists panel visibility and height beside the sidebar and preview layout keys.
    ///
    /// Takes the same write gate as the rest of the layout so a concurrent save cannot lose
    /// either side's fields.
    pub(super) fn persist_terminal_layout(&mut self) {
        self.terminal_persisted_height = self.terminal_height;
        self.terminal_persisted_width = self.terminal_width;
        let store = self.config_store.clone();
        let gate = Arc::clone(&self.session_write_gate);
        let visible = self.terminal_visible;
        let height = self.terminal_height;
        let dock = self.terminal_dock;
        let width = self.terminal_width;
        self.runtime.spawn_blocking(move || {
            let _guard = gate.lock();
            let mut session = store.load_session();
            session.terminal_visible = visible;
            session.terminal_height = height;
            session.terminal_dock = dock;
            session.terminal_width = width;
            session.sanitize();
            let _ = store.save_session(&session);
        });
    }
}

/// `cd` command for `shell` that moves it to `path`, terminated by the carriage return a
/// keystroke would add.
///
/// `cmd.exe` needs `/d` to switch drives and understands a double-quoted argument;
/// PowerShell's `Set-Location -LiteralPath` treats its argument literally, so only the single
/// quote needs doubling. Windows paths cannot contain `"`, so the `cmd` form needs no escaping.
#[must_use]
pub(crate) fn terminal_cd_command(shell: ShellKind, path: &Path) -> String {
    let path = path.display().to_string();
    match shell {
        ShellKind::Cmd => format!("cd /d \"{path}\"\r"),
        ShellKind::PowerShell => {
            let literal = path.replace('\'', "''");
            format!("Set-Location -LiteralPath '{literal}'\r")
        }
    }
}

/// Whether the cursor blinks: only while the panel holds the keyboard, the shell is alive and
/// motion is allowed.
///
/// A steady cursor otherwise, so an unfocused or reduced-motion panel never schedules a frame of
/// its own for the blink.
#[must_use]
fn terminal_cursor_blinks(focused: bool, shell_alive: bool, reduce_motion: bool) -> bool {
    focused && shell_alive && !reduce_motion
}

/// What one keystroke in the focused panel means.
///
/// [`terminal_key_route`] produces this, so which table decides a chord is a value the code can
/// be read (and tested) against instead of a branch order spread over two files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalKeyRoute {
    /// Hand the keyboard back to the file pane; `Ctrl+Shift+Escape`.
    ReleaseFocus,
    /// Run the panel's own action, or send the keystroke to the shell.
    Action(TerminalKeyAction),
}

/// The route of one keystroke, from the panel's three tables and nowhere else.
///
/// The order is the whole decision, and it is the same order the panel's own listener walks:
///
/// 1. `Ctrl+Shift+Escape` ([`is_terminal_release_focus_key`]) hands the keyboard back. It has to
///    be asked first: `classify_terminal_key` sends every unclaimed `Escape` to the shell, so a
///    later check would let the chord write `ESC` instead of releasing the focus.
/// 2. A chord whose meaning depends on the selection ([`classify_terminal_selection_key`]): with
///    a selection `Escape` drops it and `Ctrl+C` copies it. It needs the selection state, which
///    is why it cannot live in the other table.
/// 3. Everything else ([`classify_terminal_key`]), including the chords that fall through the
///    selection table - a bare `Escape` and a plain `Ctrl+C` without a selection both reach the
///    shell, as `vim`, `less` and readline need.
///
/// `character_input` is the platform's `prefer_character_input`, so an `AltGr` chord is text and
/// never a shortcut.
#[must_use]
fn terminal_key_route(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    character_input: bool,
    has_selection: bool,
) -> TerminalKeyRoute {
    if is_terminal_release_focus_key(key, ctrl, alt, shift, character_input) {
        return TerminalKeyRoute::ReleaseFocus;
    }
    let action =
        classify_terminal_selection_key(key, ctrl, alt, shift, character_input, has_selection)
            .unwrap_or_else(|| classify_terminal_key(key, ctrl, alt, shift, character_input));
    TerminalKeyRoute::Action(action)
}

/// Applies one `OSC 7` report to the panel's folder bookkeeping, without touching the filesystem.
///
/// `reported` is adopted as it stands; see
/// [`OnyxExplorer::adopt_terminal_reported_cwd`] for why this path must not call `is_dir()`.
/// Returns whether anything the panel renders changed: the recorded folder moved, or a `cd`
/// queued for exactly that folder was dropped because the shell already sits there (the
/// "waits for the shell" hint disappears).
#[must_use]
fn adopt_reported_folder(
    cwd: &mut Option<PathBuf>,
    pending: &mut Option<PathBuf>,
    reported: &Path,
) -> bool {
    let key = normalize_folder_key(reported);
    let moved = cwd
        .as_deref()
        .is_none_or(|current| normalize_folder_key(current) != key);
    if moved {
        *cwd = Some(reported.to_path_buf());
    }
    let queued_done = pending
        .as_deref()
        .is_some_and(|queued| normalize_folder_key(queued) == key);
    if queued_done {
        *pending = None;
    }
    moved || queued_done
}

/// The clear command of `shell`, terminated by the carriage return a keystroke would add.
///
/// `cls` is a `cmd.exe` builtin and `Clear-Host` PowerShell's function for the same thing; both
/// clear the scrollback of the console they run in, which is what makes them cheaper than
/// repainting a grid the shell would overwrite on its next line anyway.
#[must_use]
fn terminal_clear_command(shell: ShellKind) -> String {
    match shell {
        ShellKind::Cmd => "cls\r".to_string(),
        ShellKind::PowerShell => "Clear-Host\r".to_string(),
    }
}

/// What Clear may do with the shell, given the same inputs the `cd` gate reads.
///
/// - The shell's own clear command needs the *whole* `cd` gate to pass: the panel is not holding
///   the keyboard and [`terminal_cd_is_safe`] agrees, i.e. no command is running and the screen
///   has been quiet for [`TERMINAL_IDLE_BEFORE_CD`]. That is the fix for a Clear that typed
///   `cls\r` into whatever happened to be reading stdin.
/// - The redraw byte `Ctrl+L` needs no such promise, because it is not a command line: a
///   full-screen program repaints on it, and PowerShell's line editor binds it to `ClearScreen`,
///   which clears the screen and keeps the line the user has typed so far. It is written
///   whenever the refusal cannot be about a split prompt line - a command is running
///   ([`PromptState::Running`]), or the shell is one whose line editor survives the byte
///   (`redraw_keeps_prompt_line`).
/// - Otherwise nothing is written. That is the `cmd.exe` case with the keyboard in the panel and
///   no command running: `cmd.exe` has no line editor of its own, so a form feed would be
///   inserted into the half-typed command line and could end up inside the command the user
///   runs. A Clear that writes nothing and says so is better than one that corrupts input.
#[must_use]
fn terminal_clear_route(
    prompt: PromptState,
    idle: bool,
    focused: bool,
    redraw_keeps_prompt_line: bool,
) -> TerminalClearRoute {
    if !focused && terminal_cd_is_safe(prompt, idle) {
        return TerminalClearRoute::ShellCommand;
    }
    if prompt == PromptState::Running || redraw_keeps_prompt_line {
        return TerminalClearRoute::Redraw;
    }
    TerminalClearRoute::HoldBack
}

/// Whether `shell` is started with Onyx's prompt hook, so it reports its own folder.
///
/// Only PowerShell is spawned with `POWERSHELL_PROMPT_HOOK` (`ShellKind::command` in
/// `onyx-terminal`): it overrides the `prompt` function to emit `OSC 7` and `OSC 133`.
/// `cmd.exe` has no prompt function to override and a `PROMPT` that can only print literal text,
/// so it reports neither its folder nor its prompt state and Onyx has to guess.
///
/// The same session is the one whose line editor binds `Ctrl+L` to `ClearScreen` without throwing
/// away the typed line, which is why [`terminal_clear_route`] asks the same question.
#[must_use]
fn terminal_shell_has_prompt_hook(shell: ShellKind) -> bool {
    matches!(shell, ShellKind::PowerShell)
}

/// Whether the shell has been quiet long enough for a `cd` to be safe.
///
/// `last_output_at` is the last moment the session generation moved, so "idle" means the
/// shell has not painted anything for [`TERMINAL_IDLE_BEFORE_CD`].
#[must_use]
pub(crate) fn terminal_session_is_idle(last_output_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_output_at) >= TERMINAL_IDLE_BEFORE_CD
}

/// Whether a queued `cd` may be typed into the shell now.
///
/// The shell's own `OSC 133` marks are the better signal whenever they exist, because silence
/// says nothing about whether a command is running: a `npm run dev` that has not printed for a
/// minute is silent and busy at the same time.
///
/// - [`PromptState::Unknown`] - no hook, no marker: the historical quiet-window heuristic.
/// - [`PromptState::Ready`] - the shell reported a prompt, but the hook emits `OSC 133;A` and
///   never `133;C`, so a *running* command still reads as `Ready`. A marker alone therefore
///   does not authorise the write: the screen must be quiet as well, exactly as without a
///   hook. Anything else would type a `cd` into the stdin of a running build.
/// - [`PromptState::Running`] - a command line was accepted and is executing; anything written
///   would land on its stdin, so the `cd` waits however quiet the output is.
#[must_use]
fn terminal_cd_is_safe(prompt: PromptState, idle: bool) -> bool {
    match prompt {
        PromptState::Ready | PromptState::Unknown => idle,
        PromptState::Running => false,
    }
}

/// Window position of a pointer event as the plain pair the hit test takes.
fn terminal_pointer_point(position: Point<Pixels>) -> (f32, f32) {
    (f32::from(position.x), f32::from(position.y))
}

/// The report button for a GPUI button; the navigation buttons have no VT report.
fn terminal_mouse_button_kind(button: MouseButton) -> Option<MouseButtonKind> {
    match button {
        MouseButton::Left => Some(MouseButtonKind::Left),
        MouseButton::Right => Some(MouseButtonKind::Right),
        MouseButton::Middle => Some(MouseButtonKind::Middle),
        MouseButton::Navigate(_) => None,
    }
}

/// Wheel direction of a scroll delta, as the report a program expects.
///
/// A [`ScrollDelta`] is positive away from the user - `WM_MOUSEWHEEL` forwards the wheel with a
/// positive delta - which is the notch a VT reports as button 4, [`MouseAction::WheelUp`]. A
/// Shift+wheel arrives as a horizontal delta with no vertical component and stays local, and the
/// magnitude is the platform's lines-per-notch setting rather than a count of notches, so one
/// event is one report.
#[must_use]
fn terminal_wheel_action(delta: &ScrollDelta) -> Option<MouseAction> {
    let y = match delta {
        ScrollDelta::Lines(lines) => lines.y,
        ScrollDelta::Pixels(pixels) => f32::from(pixels.y),
    };
    if !y.is_finite() || y == 0.0 {
        return None;
    }
    Some(if y > 0.0 {
        MouseAction::WheelUp
    } else {
        MouseAction::WheelDown
    })
}

/// Measures the monospace face the grid paints with at `font_size`.
///
/// A font-system advance lookup, not shaping and not I/O; the result is memoised in
/// `terminal_cell_metrics` and only re-measured when the panel's pixel box, the zoom level or
/// the chosen face changes.
fn measure_terminal_cell_metrics(
    cx: &mut Context<OnyxExplorer>,
    font_size: f32,
    family: TerminalFontFamily,
) -> TerminalCellMetrics {
    let text_system = cx.text_system();
    let font_id = text_system.resolve_font(&terminal_panel::terminal_font(family));
    text_system
        .advance(font_id, px(font_size), 'M')
        .ok()
        .map_or_else(
            || TerminalCellMetrics::for_font_size(font_size),
            |advance| {
                TerminalCellMetrics::with_measured_advance(f32::from(advance.width), font_size)
            },
        )
}

fn terminal_tab_can_follow(owner: Option<(PaneId, u64)>, source: Option<(PaneId, u64)>) -> bool {
    owner.is_some() && owner == source
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_follows_only_the_tab_that_opened_the_shell() {
        let owner = Some((PaneId::Primary, 1));
        assert!(terminal_tab_can_follow(owner, owner));
        assert!(!terminal_tab_can_follow(owner, Some((PaneId::Primary, 2))));
        assert!(!terminal_tab_can_follow(
            owner,
            Some((PaneId::Secondary, 1))
        ));
        assert!(!terminal_tab_can_follow(None, None));
    }

    #[test]
    fn cache_is_stale_only_when_generation_or_exit_changes() {
        let mut cache = TerminalRowsCache::default();
        assert!(cache.is_stale(1, false));
        cache.generation = 1;
        assert!(!cache.is_stale(1, false));
        assert!(cache.is_stale(2, false));
        assert!(cache.is_stale(1, true));
        cache.exited = true;
        assert!(!cache.is_stale(1, true));
    }

    /// Builds a key-down event the way the platform would report one.
    fn key_down(key: &str, key_char: Option<&str>) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui_kit::Keystroke {
                key: key.into(),
                key_char: key_char.map(Into::into),
                ..gpui_kit::Keystroke::default()
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn a_cd_command_matches_the_shell_it_is_written_to() {
        // cmd.exe needs /d to leave the current drive; the path is double quoted.
        let cmd = terminal_cd_command(ShellKind::Cmd, Path::new(r"D:\Onyx\crates"));
        assert_eq!(cmd, "cd /d \"D:\\Onyx\\crates\"\r");
        // PowerShell takes a literal path, wrapped in single quotes.
        let ps = terminal_cd_command(ShellKind::PowerShell, Path::new(r"D:\Onyx\crates"));
        assert_eq!(ps, "Set-Location -LiteralPath 'D:\\Onyx\\crates'\r");
        // A folder name with an apostrophe doubles it instead of breaking the literal.
        let quoted = terminal_cd_command(ShellKind::PowerShell, Path::new(r"C:\Users\Nyx's files"));
        assert_eq!(
            quoted,
            "Set-Location -LiteralPath 'C:\\Users\\Nyx''s files'\r"
        );
        // Both forms end with the carriage return a keystroke would add.
        assert!(cmd.ends_with('\r') && ps.ends_with('\r'));
    }

    #[test]
    fn a_cd_only_lands_once_the_shell_has_been_quiet_for_the_idle_gate() {
        let now = Instant::now();
        assert!(!terminal_session_is_idle(now, now));
        assert!(!terminal_session_is_idle(
            now,
            now + Duration::from_millis(699)
        ));
        assert!(terminal_session_is_idle(now, now + TERMINAL_IDLE_BEFORE_CD));
        assert!(terminal_session_is_idle(now, now + Duration::from_secs(5)));
        // A clock that appears to run backwards is never "idle enough".
        assert!(!terminal_session_is_idle(now + Duration::from_secs(1), now));
    }

    #[test]
    fn only_a_focused_live_shell_with_motion_allowed_blinks() {
        assert!(terminal_cursor_blinks(true, true, false));
        // An unfocused panel keeps a steady cursor: nothing to repaint twice a second.
        assert!(!terminal_cursor_blinks(false, true, false));
        // A dead shell has no cursor to blink at all.
        assert!(!terminal_cursor_blinks(true, false, false));
        // Reduced motion wins over everything.
        assert!(!terminal_cursor_blinks(true, true, true));
        assert!(!terminal_cursor_blinks(false, false, true));
    }

    #[test]
    fn toggle_chord_accepts_us_grave_and_german_acute() {
        // US layout: the dedicated grave key.
        assert!(is_terminal_toggle_key(&key_down("`", None)));
        assert!(is_terminal_toggle_key(&key_down("grave", None)));
        // German layout: Shift turns the acute key next to Backspace into a backquote.
        assert!(is_terminal_toggle_key(&key_down("acute", Some("`"))));
        assert!(is_terminal_toggle_key(&key_down("dead_acute", Some("´"))));
        // The font-size keys must not toggle the panel.
        assert!(!is_terminal_toggle_key(&key_down("=", Some("+"))));
        assert!(!is_terminal_toggle_key(&key_down("-", Some("-"))));
        assert!(!is_terminal_toggle_key(&key_down("tab", None)));
    }

    /// The whole pointer routing table: protocol × Shift.
    #[test]
    fn a_report_is_forwarded_exactly_when_the_protocol_asks_and_shift_is_off() {
        let modes = |protocol| TerminalMouseModes {
            protocol,
            sgr: false,
        };
        for protocol in [
            MouseProtocol::X10,
            MouseProtocol::Button,
            MouseProtocol::AnyMotion,
        ] {
            // The program asked for the pointer: everything it reports belongs to it.
            assert_eq!(
                modes(protocol).route(false),
                TerminalPointerRoute::Report,
                "{protocol:?} without Shift"
            );
            // Shift is the local override: selection and scrollback stay reachable.
            assert_eq!(
                modes(protocol).route(true),
                TerminalPointerRoute::Local,
                "{protocol:?} with Shift"
            );
            assert!(modes(protocol).is_reporting());
        }
        // No protocol: every event is the panel's, with or without Shift.
        assert_eq!(
            modes(MouseProtocol::Off).route(false),
            TerminalPointerRoute::Local
        );
        assert_eq!(
            modes(MouseProtocol::Off).route(true),
            TerminalPointerRoute::Local
        );
        assert!(!modes(MouseProtocol::Off).is_reporting());
        // Nothing is reported for a session that never asked: the default is `Off`.
        assert_eq!(
            TerminalMouseModes::default().route(false),
            TerminalPointerRoute::Local
        );
    }

    #[test]
    fn the_gpui_modifiers_map_onto_the_report_flags() {
        let modifiers = gpui_kit::Modifiers {
            control: true,
            alt: true,
            shift: true,
            ..gpui_kit::Modifiers::default()
        };
        let report = TerminalReportModifiers::from_gpui(&modifiers);
        assert!(report.shift && report.alt && report.ctrl);
        // The Windows key has no flag in the report format and is ignored.
        let platform_only = gpui_kit::Modifiers {
            platform: true,
            ..gpui_kit::Modifiers::default()
        };
        assert_eq!(
            TerminalReportModifiers::from_gpui(&platform_only),
            TerminalReportModifiers::default()
        );
    }

    #[test]
    fn every_button_but_the_navigation_ones_has_a_report_button() {
        assert_eq!(
            terminal_mouse_button_kind(MouseButton::Left),
            Some(MouseButtonKind::Left)
        );
        assert_eq!(
            terminal_mouse_button_kind(MouseButton::Right),
            Some(MouseButtonKind::Right)
        );
        assert_eq!(
            terminal_mouse_button_kind(MouseButton::Middle),
            Some(MouseButtonKind::Middle)
        );
        // Back and forward are window navigation, not a VT report.
        assert_eq!(
            terminal_mouse_button_kind(MouseButton::Navigate(NavigationDirection::Back)),
            None
        );
        assert_eq!(
            terminal_mouse_button_kind(MouseButton::Navigate(NavigationDirection::Forward)),
            None
        );
    }

    #[test]
    fn a_wheel_notch_away_from_the_user_is_a_wheel_up_report() {
        // `WM_MOUSEWHEEL` sends the wheel-up notch as a positive delta.
        let up = ScrollDelta::Lines(point(0.0, 3.0));
        let down = ScrollDelta::Lines(point(0.0, -3.0));
        assert_eq!(terminal_wheel_action(&up), Some(MouseAction::WheelUp));
        assert_eq!(terminal_wheel_action(&down), Some(MouseAction::WheelDown));
        // A precise (touchpad) delta follows the same sign.
        let precise_up = ScrollDelta::Pixels(point(px(0.0), px(53.0)));
        assert_eq!(
            terminal_wheel_action(&precise_up),
            Some(MouseAction::WheelUp)
        );
        // Shift+wheel arrives as a horizontal delta: nothing vertical to report.
        let horizontal = ScrollDelta::Lines(point(3.0, 0.0));
        assert_eq!(terminal_wheel_action(&horizontal), None);
        // A sub-line delta from a trackpad pan is not a notch either.
        assert_eq!(
            terminal_wheel_action(&ScrollDelta::Pixels(point(px(0.0), px(0.0)))),
            None
        );
        assert_eq!(
            terminal_wheel_action(&ScrollDelta::Lines(point(0.0, f32::NAN))),
            None
        );
    }

    #[test]
    fn a_cd_needs_quiet_output_whatever_the_shell_reports() {
        // `Ready` does not authorise the write on its own: the prompt hook never emits
        // `133;C`, so a running command still looks ready. The screen must be quiet too.
        assert!(!terminal_cd_is_safe(PromptState::Ready, false));
        assert!(terminal_cd_is_safe(PromptState::Ready, true));
        // No marker (cmd.exe): the historical heuristic decides, unchanged.
        assert!(!terminal_cd_is_safe(PromptState::Unknown, false));
        assert!(terminal_cd_is_safe(PromptState::Unknown, true));
        // A running command never gets a `cd`, however quiet it has been.
        assert!(!terminal_cd_is_safe(PromptState::Running, false));
        assert!(!terminal_cd_is_safe(PromptState::Running, true));
    }

    /// The whole key routing table, from the three tables the panel exposes.
    #[test]
    fn escape_drops_a_selection_reaches_the_shell_otherwise_and_ctrl_shift_escape_lets_go() {
        // `Ctrl+Shift+Escape` hands the keyboard back, and it does so before any table that
        // would otherwise send an `Escape` to the shell.
        assert_eq!(
            terminal_key_route("escape", true, false, true, false, false),
            TerminalKeyRoute::ReleaseFocus
        );
        assert_eq!(
            terminal_key_route("escape", true, false, true, false, true),
            TerminalKeyRoute::ReleaseFocus
        );
        // With a selection a bare `Escape` drops it - and only the bare key: `Shift+Escape` and
        // `Ctrl+Escape` are the shell's.
        assert_eq!(
            terminal_key_route("escape", false, false, false, false, true),
            TerminalKeyRoute::Action(TerminalKeyAction::ClearSelection)
        );
        for (ctrl, shift) in [(false, true), (true, false)] {
            assert_eq!(
                terminal_key_route("escape", ctrl, false, shift, false, true),
                TerminalKeyRoute::Action(TerminalKeyAction::SendToShell),
                "Ctrl {ctrl}, Shift {shift}"
            );
        }
        // Without a selection a bare `Escape` is the shell's: that is what lets `vim` leave
        // insert mode and `less` close its help.
        assert_eq!(
            terminal_key_route("escape", false, false, false, false, false),
            TerminalKeyRoute::Action(TerminalKeyAction::SendToShell)
        );
        // `Ctrl+C` copies only while something is selected; otherwise it is `SIGINT`. The
        // dedicated `Ctrl+Shift+C` copies either way, from the selection-independent table.
        assert_eq!(
            terminal_key_route("c", true, false, false, false, true),
            TerminalKeyRoute::Action(TerminalKeyAction::Copy)
        );
        assert_eq!(
            terminal_key_route("c", true, false, false, false, false),
            TerminalKeyRoute::Action(TerminalKeyAction::SendToShell)
        );
        assert_eq!(
            terminal_key_route("c", true, false, true, false, false),
            TerminalKeyRoute::Action(TerminalKeyAction::Copy)
        );
        // The rest of the panel's table is unchanged, with and without a selection.
        for has_selection in [false, true] {
            assert_eq!(
                terminal_key_route("v", true, false, false, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::Paste)
            );
            assert_eq!(
                terminal_key_route("insert", false, false, true, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::Paste)
            );
            assert_eq!(
                terminal_key_route("a", true, false, true, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::SelectAll)
            );
            assert_eq!(
                terminal_key_route("=", true, false, false, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::ZoomIn)
            );
            assert_eq!(
                terminal_key_route("-", true, false, false, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::ZoomOut)
            );
            assert_eq!(
                terminal_key_route("0", true, false, false, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::ZoomReset)
            );
            // Plain `Ctrl+A` stays readline's line start, and `AltGr` chords stay text.
            assert_eq!(
                terminal_key_route("a", true, false, false, false, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::SendToShell)
            );
            assert_eq!(
                terminal_key_route("v", true, true, false, true, has_selection),
                TerminalKeyRoute::Action(TerminalKeyAction::SendToShell)
            );
        }
        // A character the layout produced (AltGr) is never a shortcut - not even the release
        // chord, and not even with a selection.
        assert_eq!(
            terminal_key_route("escape", true, false, true, true, true),
            TerminalKeyRoute::Action(TerminalKeyAction::SendToShell)
        );
    }

    #[test]
    fn clear_types_a_command_only_under_the_very_gate_the_cd_uses() {
        // Whatever the prompt state, the quiet window and the keyboard, Clear types the shell's
        // own clear command exactly when the `cd` gate would authorise a write - and never into
        // a shell that holds the keyboard.
        for prompt in [
            PromptState::Ready,
            PromptState::Unknown,
            PromptState::Running,
        ] {
            for idle in [false, true] {
                for focused in [false, true] {
                    for hook in [false, true] {
                        let route = terminal_clear_route(prompt, idle, focused, hook);
                        let cd_may_write = !focused && terminal_cd_is_safe(prompt, idle);
                        assert_eq!(
                            route == TerminalClearRoute::ShellCommand,
                            cd_may_write,
                            "{prompt:?}, idle {idle}, focused {focused}, hook {hook}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_refused_clear_writes_a_redraw_or_nothing_but_never_a_command() {
        // A running command has stdin it may answer to: the redraw byte goes to the program.
        assert_eq!(
            terminal_clear_route(PromptState::Running, false, false, false),
            TerminalClearRoute::Redraw
        );
        assert_eq!(
            terminal_clear_route(PromptState::Running, true, true, false),
            TerminalClearRoute::Redraw
        );
        // PowerShell's line editor survives the byte, so even with the keyboard in the panel a
        // redraw clears the screen and keeps the half-typed line.
        assert_eq!(
            terminal_clear_route(PromptState::Ready, true, true, true),
            TerminalClearRoute::Redraw
        );
        // A busy screen on a shell that reports its folder: redraw rather than a command.
        assert_eq!(
            terminal_clear_route(PromptState::Ready, false, false, true),
            TerminalClearRoute::Redraw
        );
        // cmd.exe at a prompt with the keyboard in the panel: cmd has no line editor of its own,
        // so a form feed could land inside the command the user is typing. Nothing is written.
        assert_eq!(
            terminal_clear_route(PromptState::Unknown, true, true, false),
            TerminalClearRoute::HoldBack
        );
        assert_eq!(
            terminal_clear_route(PromptState::Unknown, false, true, false),
            TerminalClearRoute::HoldBack
        );
    }

    #[test]
    fn a_clear_command_matches_the_shell_it_is_written_to() {
        assert_eq!(terminal_clear_command(ShellKind::Cmd), "cls\r");
        assert_eq!(
            terminal_clear_command(ShellKind::PowerShell),
            "Clear-Host\r"
        );
        // The redraw byte is a form feed, and carries no carriage return that could run anything.
        assert_eq!(TERMINAL_REDRAW_BYTE, 0x0C);
    }

    #[test]
    fn only_the_shell_with_the_prompt_hook_can_report_its_folder() {
        // PowerShell is spawned with `POWERSHELL_PROMPT_HOOK`, which is what reports `OSC 7`.
        assert!(terminal_shell_has_prompt_hook(ShellKind::PowerShell));
        // cmd.exe has no prompt function to override: its badge only knows where Onyx sent it.
        assert!(!terminal_shell_has_prompt_hook(ShellKind::Cmd));
    }

    #[test]
    fn a_reported_folder_is_adopted_without_asking_the_filesystem() {
        // `Q:` is not a drive on a test machine and stands for the share that does not answer:
        // the report is adopted as it stands, because a `is_dir()` on this path is exactly the
        // SMB stall that used to sit in the frame path.
        let reported = Path::new(r"Q:\share\gone");
        let mut cwd = Some(PathBuf::from(r"C:\elsewhere"));
        // The queued `cd` targets the folder the shell now reports.
        let mut pending = Some(PathBuf::from(r"Q:\share\gone"));
        assert!(adopt_reported_folder(&mut cwd, &mut pending, reported));
        assert_eq!(cwd.as_deref(), Some(reported));
        // The queued `cd` is dropped: the shell is there, nothing left to type.
        assert_eq!(pending, None);
        // A second report of the same folder changes nothing, so the wake loop stays quiet.
        assert!(!adopt_reported_folder(&mut cwd, &mut pending, reported));
        // A queued folder the shell now sits in is dropped even when the record did not move.
        let mut cwd = Some(PathBuf::from(r"C:\same"));
        let mut pending = Some(PathBuf::from(r"c:\SAME\"));
        assert!(adopt_reported_folder(
            &mut cwd,
            &mut pending,
            Path::new(r"C:\same")
        ));
        assert_eq!(pending, None);
        assert_eq!(cwd.as_deref(), Some(Path::new(r"C:\same")));
    }
}
