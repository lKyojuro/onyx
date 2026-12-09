//! Embedded terminal panel: session lifecycle, grid measurement, output wake loop, input
//! routing, and session persistence.
//!
//! Cost model: nothing here runs until the panel is opened. Opening spawns the pseudo console
//! once ([`OnyxExplorer::ensure_terminal_session`]), starts a 25 ms generation poll that only
//! exists while the panel is visible, and drops that poll when it closes. Output itself is
//! parsed on the session's own reader thread; the UI only rebuilds [`TerminalRowsCache`] when
//! the generation counter moved, so a burst of bytes costs one render, not one per byte.

use super::*;
use crate::components::terminal_panel::{self, TerminalCellMetrics, TerminalRun, group_row_runs};
use onyx_terminal::{Cursor, KeyMods, ShellKind, TerminalSession, TerminalSize, encode_key};

/// Cadence of the output poll while the panel is visible.
const TERMINAL_WAKE_INTERVAL: Duration = Duration::from_millis(25);

/// Height of the window chrome around the workspace (tab strip, navigation bar, toolbar and
/// status bar). `workspace_files_height` subtracts the same constant, so the dock's cap and the
/// panes' budget agree.
pub(crate) const WORKSPACE_CHROME_HEIGHT: f32 = 178.0;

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

/// Rows of the grid, rebuilt only when the session generation (or the exit flag) changes.
#[derive(Debug, Default)]
pub(crate) struct TerminalRowsCache {
    /// Session generation these rows were built from.
    generation: u64,
    cols: u16,
    rows: u16,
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
        cx.notify();
    }

    /// Hides the panel and stops polling. The shell keeps its scrollback so reopening resumes
    /// the same session; only dropping the explorer ends the process.
    pub fn close_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            return;
        }
        self.terminal_visible = false;
        // Dropping the task cancels the poll: no timer, no notify, no render while docked away.
        self.terminal_wake_task = None;
        self.release_terminal_focus(window, cx);
        self.persist_terminal_layout();
        cx.notify();
    }

    /// Hands the keyboard back to the active file pane; the dock stays open.
    pub(crate) fn release_terminal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_focus = self.pane_focus_handle(self.active_pane).clone();
        if self.terminal_focus.is_focused(window) {
            window.focus(&pane_focus, cx);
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

    /// Re-measures the monospace cell and resizes the pseudo console to the panel.
    pub(crate) fn refresh_terminal_size(&mut self, cx: &mut Context<Self>) {
        if self.terminal.is_none() {
            return;
        }
        let box_size = (self.viewport_size.0, self.terminal_panel_height());
        let remeasure = self.terminal_measured_box.is_none_or(|last| {
            (last.0 - box_size.0).abs() > 0.5 || (last.1 - box_size.1).abs() > 0.5
        });
        if remeasure {
            self.terminal_cell_metrics = measure_terminal_cell_metrics(cx);
            self.terminal_measured_box = Some(box_size);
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

    /// Sends raw bytes to the shell's stdin.
    pub(crate) fn write_terminal_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let Some(session) = self.terminal.as_ref() else {
            return;
        };
        if let Err(error) = session.write(bytes) {
            // A failed write leaves the session running, so it is reported, not painted over
            // the grid.
            self.status_message = Some(format!("Terminal input failed: {error}"));
            cx.notify();
        }
    }

    /// Rebuilds the render rows when the session produced output or exited.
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
    }

    /// Polls the session generation while the panel is visible.
    ///
    /// One `cx.notify()` per tick at most, instead of one per output chunk: the reader thread
    /// bumps the counter for every read, and a `cargo build` would otherwise schedule
    /// thousands of frames a second.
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
                    if generation != explorer.terminal_generation
                        || exited != explorer.terminal_rows_cache.exited
                    {
                        explorer.terminal_generation = generation;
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
        cx.notify();
    }

    /// Routes one keystroke to the shell while the panel has focus.
    ///
    /// The panel's own listener runs during the bubble phase of the focused node, before the
    /// explorer root's handler, so Ctrl+C, Ctrl+W, Ctrl+A and Tab reach the shell instead of
    /// Onyx's shortcuts. Escape hands the keyboard back to the file pane without closing the
    /// dock.
    pub(crate) fn handle_terminal_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            // Escape gives the keyboard back to the file pane instead of closing the dock; the
            // panel keeps running behind Ctrl+` and the close button.
            self.release_terminal_focus(window, cx);
            cx.stop_propagation();
            return;
        }
        let mods = KeyMods {
            ctrl: ev.keystroke.modifiers.control,
            alt: ev.keystroke.modifiers.alt,
            shift: ev.keystroke.modifiers.shift,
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
        // Everything else belongs to the shell, including keys Onyx would otherwise claim.
        cx.stop_propagation();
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

    /// Wheel scrolling over the panel moves the screen's scrollback, never the file list.
    pub(crate) fn scroll_terminal(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            cx.notify();
        }
    }

    /// Runs the shell's own clear command; cheaper than clearing the grid behind its back.
    pub(crate) fn clear_terminal_screen(&mut self, cx: &mut Context<Self>) {
        let Some((shell, scroll_offset)) = self.terminal.as_ref().map(|session| {
            (
                session.shell(),
                session.with_screen(|screen| screen.scroll_offset()),
            )
        }) else {
            return;
        };
        if scroll_offset > 0 {
            self.scroll_terminal_to_bottom(cx);
            return;
        }
        let command = match shell {
            ShellKind::Cmd => "cls\r",
            ShellKind::PowerShell => "Clear-Host\r",
        };
        self.write_terminal_input(command.as_bytes(), cx);
        cx.notify();
    }

    /// Per-frame hook: keeps the session, the grid size and the cached rows in step.
    ///
    /// Called once from `Render::render`, before the panel is mounted, so the panel only ever
    /// renders a cache that matches the current session generation.
    pub(crate) fn sync_terminal_for_render(&mut self, cx: &mut Context<Self>) {
        if !self.terminal_visible {
            return;
        }
        if self.terminal.is_none() && self.terminal_error.is_none() {
            // Restored as open from the session file: create the shell now, after Frame 1, and
            // never during startup of a window whose panel is closed.
            self.ensure_terminal_session(cx);
        }
        // A finished splitter drag leaves a new height behind; write it down once the gesture
        // is over instead of on every drag frame.
        if self.splitter_drag.is_none() && self.terminal_height != self.terminal_persisted_height {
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
        let store = self.config_store.clone();
        let gate = Arc::clone(&self.session_write_gate);
        let visible = self.terminal_visible;
        let height = self.terminal_height;
        self.runtime.spawn_blocking(move || {
            let _guard = gate.lock();
            let mut session = store.load_session();
            session.terminal_visible = visible;
            session.terminal_height = height;
            session.sanitize();
            let _ = store.save_session(&session);
        });
    }
}

/// Measures the monospace face the grid paints with.
///
/// A font-system advance lookup, not shaping and not I/O; the result is memoised in
/// `terminal_cell_metrics` and only re-measured when the panel's pixel box changes.
fn measure_terminal_cell_metrics(cx: &mut Context<OnyxExplorer>) -> TerminalCellMetrics {
    let text_system = cx.text_system();
    let font_id = text_system.resolve_font(&terminal_panel::terminal_font());
    text_system
        .advance(font_id, px(terminal_panel::TERMINAL_FONT_SIZE), 'M')
        .ok()
        .map_or_else(TerminalCellMetrics::default, |advance| {
            TerminalCellMetrics::with_measured_advance(f32::from(advance.width))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
