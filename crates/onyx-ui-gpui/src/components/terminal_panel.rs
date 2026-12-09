//! Docked Terminal panel matching the workspace dock (`preview_pane.rs` chrome, `splitter.rs`
//! geometry).
//!
//! The panel paints in one of three places, all decided by [`TerminalDock`]: a full-width row
//! under the workspace (bottom), or a column before the sidebar (left) / after the preview pane
//! (right). The same body renders in every case; only the box and the edge that carries the
//! hairline change.
//!
//! The panel is a thin renderer over `onyx_terminal`'s [`Screen`]: the explorer owns the
//! session, measures the grid and rebuilds [`TerminalRun`] rows only when the session
//! generation changed. Everything that can be decided without a frame lives in the pure
//! helpers below ([`group_row_runs`], [`terminal_size_for_panel`], [`run_colors`],
//! [`terminal_cell_at`], [`terminal_selection_text`], [`classify_terminal_key`],
//! [`terminal_menu_items`]) so it is unit tested instead of clicked through.
//!
//! # Selection, clipboard and the panel's own menu
//!
//! Text selection is a pair of grid cells ([`TerminalSelection`]) painted as one rect per
//! selected row inside that row, so the grid keeps its one-element-per-line layout with grouped
//! style runs. The pointer maps to a cell through [`terminal_cell_at`], fed with the origin of
//! cell `(0, 0)` that the painted rows report every frame. Copy turns the cells into text with
//! [`terminal_selection_text`] and paste hands clipboard text to `onyx_terminal::encode_paste`,
//! both decided here rather than in the panel's paint code.
//!
//! The right-click menu is this panel's own ([`TerminalMenuState`], [`TerminalMenuAction`])
//! rather than `components/context_menu.rs`: that menu is built around file targets
//! (`ContextMenuTarget::{Item, Background, ColumnHeader, RecycleItem, RecycleBackground}`),
//! derives its entries from the file panes' tag and "open in app" model and dispatches through
//! the shared file action handler, so five terminal rows would have to be threaded through the
//! file panes' entry table. The local menu reuses the same look (width, row height, card chrome,
//! glyph + label + shortcut) and is mounted by the explorer root so it can overhang the dock.
//!
//! [`Screen`]: onyx_terminal::Screen

use crate::components::tooltip::with_tooltip;
use crate::components::{FluentButtonProps, fluent_button, fluent_chip};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_SM};
use gpui_kit::{
    AnyElement, Context, Font, FontFallbacks, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Role,
    ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Window, anchored, deferred, div,
    point, prelude::FluentBuilder, px, rgb, transparent_black,
};
use onyx_config::TerminalDock;
use onyx_terminal::{Cell, Color, Cursor, CursorShape, Screen, TerminalSize, palette_color};

/// Monospace face of the grid; shipped with Windows Terminal on Windows 11.
pub const TERMINAL_FONT_FAMILY: &str = "Cascadia Mono";
/// Face used when Cascadia Mono is not installed; every Windows has it.
pub const TERMINAL_FALLBACK_FONT_FAMILY: &str = "Consolas";
/// Font size of one grid cell.
pub const TERMINAL_FONT_SIZE: f32 = 12.5;
/// Fixed line box of one grid row. Rendering and measurement share it so rows never drift.
pub const TERMINAL_LINE_HEIGHT: f32 = 16.0;
/// Advance width assumed until the face has been measured, `0.6 em` of Cascadia Mono.
pub const TERMINAL_CELL_WIDTH_ESTIMATE: f32 = 7.5;
/// Height of the panel header chrome.
pub const TERMINAL_HEADER_HEIGHT: f32 = 34.0;
/// Height of the "(process exited)" footer.
pub const TERMINAL_EXIT_FOOTER_HEIGHT: f32 = 22.0;
/// Horizontal padding around the cell grid.
pub const TERMINAL_GRID_PAD_X: f32 = 10.0;
/// Vertical padding above the cell grid.
pub const TERMINAL_GRID_PAD_Y: f32 = 6.0;
/// Width of the panel's own context menu, the file panes' menu width.
pub const TERMINAL_MENU_WIDTH: f32 = 248.0;
/// Height of one row of that menu, the file panes' menu row height.
pub const TERMINAL_MENU_ROW_HEIGHT: f32 = 30.0;
/// Height of the hairline that separates the clipboard rows from the shell rows.
const TERMINAL_MENU_SEPARATOR_HEIGHT: f32 = 9.0;

/// Width of one cell and of one row of the monospace grid, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalCellMetrics {
    pub cell_w: f32,
    pub cell_h: f32,
}

impl Default for TerminalCellMetrics {
    fn default() -> Self {
        Self {
            cell_w: TERMINAL_CELL_WIDTH_ESTIMATE,
            cell_h: TERMINAL_LINE_HEIGHT,
        }
    }
}

impl TerminalCellMetrics {
    /// Metrics for a measured `M` advance width.
    ///
    /// The line box stays at [`TERMINAL_LINE_HEIGHT`]: the grid sets it explicitly, so
    /// taking the font's own ascent + descent would only desynchronize rows from the PTY's
    /// row count.
    #[must_use]
    pub fn with_measured_advance(advance_w: f32) -> Self {
        let cell_w = if advance_w.is_finite() && advance_w >= 1.0 {
            advance_w
        } else {
            TERMINAL_CELL_WIDTH_ESTIMATE
        };
        Self {
            cell_w,
            cell_h: TERMINAL_LINE_HEIGHT,
        }
    }
}

/// Inner pixel box of the grid inside a panel that is `panel_w` × `panel_h` pixels.
#[must_use]
pub fn terminal_grid_box(panel_w: f32, panel_h: f32) -> (f32, f32) {
    let inner_w = (panel_w - TERMINAL_GRID_PAD_X * 2.0).max(0.0);
    let inner_h = (panel_h - TERMINAL_HEADER_HEIGHT - TERMINAL_GRID_PAD_Y * 2.0).max(0.0);
    (inner_w, inner_h)
}

/// Grid size the pseudo console should adopt for a panel of that pixel size.
#[must_use]
pub fn terminal_size_for_panel(
    panel_w: f32,
    panel_h: f32,
    metrics: TerminalCellMetrics,
) -> TerminalSize {
    let (inner_w, inner_h) = terminal_grid_box(panel_w, panel_h);
    TerminalSize::from_pixels(inner_w, inner_h, metrics.cell_w, metrics.cell_h)
}

/// Screen-space scroll delta for a wheel delta in pixels.
///
/// `Screen::scroll` counts negative deltas as "back into history", so a wheel-up (which
/// `wheel_pixels` already reports as positive) becomes a negative delta here, and a wheel-down
/// returns towards the live bottom.
#[must_use]
pub fn terminal_scroll_delta(wheel_px: f32, cell_h: f32) -> i32 {
    if !wheel_px.is_finite() || cell_h <= 0.0 {
        return 0;
    }
    let lines = (wheel_px / cell_h).round();
    if lines.abs() < 1.0 {
        return 0;
    }
    // A wheel notch is one to three lines; anything bigger is a clipped hit test, not a
    // request to jump scrollback.
    let clamped = lines.clamp(-64.0, 64.0);
    -(clamped as i32)
}

/// SGR attributes of a run, as far as painting is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalRunStyle {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
}

impl TerminalRunStyle {
    /// Style of one cell.
    #[must_use]
    pub fn from_cell(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            bold: cell.bold,
            dim: cell.dim,
            italic: cell.italic,
            underline: cell.underline,
            inverse: cell.inverse,
            strikethrough: cell.strikethrough,
        }
    }
}

/// A horizontal run of cells sharing one style, painted as a single text element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRun {
    pub text: SharedString,
    pub style: TerminalRunStyle,
    pub cells: u16,
}

/// Groups one screen row into runs of identical style.
///
/// Trailing spaces with the default background are dropped: they paint nothing, and a
/// full-width run of them would force a text element per row for no visible gain.
#[must_use]
pub fn group_row_runs(cells: &[Cell]) -> Vec<TerminalRun> {
    let mut runs: Vec<TerminalRun> = Vec::new();
    let mut pending: Option<(TerminalRunStyle, String, u16)> = None;

    for cell in painted_cells(cells) {
        let style = TerminalRunStyle::from_cell(cell);
        let extends = pending
            .as_ref()
            .is_some_and(|(pending_style, _, _)| *pending_style == style);
        if extends {
            if let Some((_, text, count)) = pending.as_mut() {
                text.push(cell.ch);
                *count = count.saturating_add(1);
            }
            continue;
        }
        if let Some((style, text, count)) = pending.replace((style, String::from(cell.ch), 1)) {
            runs.push(TerminalRun {
                text: text.into(),
                style,
                cells: count,
            });
        }
    }
    if let Some((style, text, count)) = pending {
        runs.push(TerminalRun {
            text: text.into(),
            style,
            cells: count,
        });
    }
    runs
}

/// Row slice up to the last cell that paints something.
fn painted_cells(cells: &[Cell]) -> &[Cell] {
    let mut end = cells.len();
    while let Some(cell) = end.checked_sub(1).and_then(|idx| cells.get(idx)) {
        if cell.ch == ' ' && cell.bg == Color::Default {
            end -= 1;
        } else {
            break;
        }
    }
    cells.get(..end).unwrap_or(&[])
}

/// Resolves a terminal colour against the panel's default foreground or background.
#[must_use]
pub fn resolve_color(color: Color, default: Hsla) -> Hsla {
    match color {
        Color::Default => default,
        Color::Indexed(index) => rgb_from(palette_color(index)),
        Color::Rgb(r, g, b) => rgb_from((r, g, b)),
    }
}

fn rgb_from((r, g, b): (u8, u8, u8)) -> Hsla {
    rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into()
}

/// Bold brightens the eight base palette entries, the way a VT does.
fn brightened(color: Color) -> Color {
    match color {
        Color::Indexed(index) if index < 8 => Color::Indexed(index.saturating_add(8)),
        other => other,
    }
}

/// Foreground and background a run paints with; `inverse` swaps them and `dim` fades the
/// foreground.
#[must_use]
pub fn run_colors(style: TerminalRunStyle, default_fg: Hsla, default_bg: Hsla) -> (Hsla, Hsla) {
    let fg_color = if style.bold {
        brightened(style.fg)
    } else {
        style.fg
    };
    let fg = resolve_color(fg_color, default_fg);
    let bg = resolve_color(style.bg, default_bg);
    let (fg, bg) = if style.inverse { (bg, fg) } else { (fg, bg) };
    let fg = if style.dim { fg.opacity(0.65) } else { fg };
    (fg, bg)
}

/// Whether a run paints a background of its own.
fn run_paints_background(style: TerminalRunStyle) -> bool {
    style.bg != Color::Default || style.inverse
}

// ---- Selection geometry and text ------------------------------------------------

/// One grid coordinate: a zero-based row and column inside the visible screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct TerminalCellPos {
    /// Zero-based row counted from the top of the visible screen.
    pub row: u16,
    /// Zero-based column counted from the left edge of the grid.
    pub col: u16,
}

impl TerminalCellPos {
    /// A cell at `row`/`col`.
    #[must_use]
    pub const fn new(row: u16, col: u16) -> Self {
        Self { row, col }
    }
}

/// A cell range in the visible grid: where the gesture started and where it is now.
///
/// The two corners are stored as given, so a drag from bottom-right to top-left selects the
/// same cells as the other way round; [`TerminalSelection::ordered`] normalizes them. The
/// selection is anchored to *visible* rows, which is why it is dropped as soon as the viewport
/// scrolls (see `OnyxExplorer::scroll_terminal`): scrolling redefines what a row means, and
/// keeping the range would silently point at different text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TerminalSelection {
    /// Cell the gesture started on.
    pub anchor: TerminalCellPos,
    /// Cell the pointer is on now.
    pub focus: TerminalCellPos,
}

impl TerminalSelection {
    /// A selection from `anchor` to `focus`.
    #[must_use]
    pub const fn new(anchor: TerminalCellPos, focus: TerminalCellPos) -> Self {
        Self { anchor, focus }
    }

    /// The whole row `row`, from column 0 to the last column.
    #[must_use]
    pub const fn row(row: u16, cols: u16) -> Self {
        let last = cols.saturating_sub(1);
        Self::new(
            TerminalCellPos::new(row, 0),
            TerminalCellPos::new(row, last),
        )
    }

    /// The whole visible screen.
    #[must_use]
    pub const fn screen(cols: u16, rows: u16) -> Self {
        Self::new(
            TerminalCellPos::new(0, 0),
            TerminalCellPos::new(rows.saturating_sub(1), cols.saturating_sub(1)),
        )
    }

    /// Whether both corners are the same cell, i.e. a click without a drag selected nothing.
    #[must_use]
    pub fn is_degenerate(&self) -> bool {
        self.anchor == self.focus
    }

    /// The two corners as (top-left, bottom-right) in row-major order.
    #[must_use]
    pub fn ordered(&self) -> (TerminalCellPos, TerminalCellPos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    /// The same selection with both corners clamped into a `cols` × `rows` grid.
    #[must_use]
    pub fn clamped(&self, cols: u16, rows: u16) -> Self {
        let max_row = rows.saturating_sub(1);
        let max_col = cols.saturating_sub(1);
        let clamp = |cell: TerminalCellPos| {
            TerminalCellPos::new(cell.row.min(max_row), cell.col.min(max_col))
        };
        Self::new(clamp(self.anchor), clamp(self.focus))
    }

    /// Half-open column range `[start, end)` the selection covers in `row`.
    ///
    /// Rows between the two corners are selected to the full `cols` width, so a multi-line
    /// selection includes trailing blanks of the middle lines before
    /// [`terminal_selection_text`] trims them.
    #[must_use]
    pub fn span_in_row(&self, row: u16, cols: u16) -> Option<(u16, u16)> {
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        let first = if row == start.row { start.col } else { 0 };
        let last = if row == end.row {
            end.col.min(cols.saturating_sub(1))
        } else {
            cols.saturating_sub(1)
        };
        if last < first {
            return None;
        }
        Some((first, last.saturating_add(1)))
    }
}

/// Where a pointer position lands in the grid.
///
/// `pointer` and `origin` are window coordinates; `origin` is the top-left corner of cell
/// `(0, 0)`, recorded from the painted rows, so the hit test follows the panel wherever it is
/// docked. Positions outside the grid clamp to the nearest edge, which is what a drag past the
/// last column should do.
#[must_use]
pub fn terminal_cell_at(
    pointer: (f32, f32),
    origin: (f32, f32),
    metrics: TerminalCellMetrics,
    cols: u16,
    rows: u16,
) -> TerminalCellPos {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let cell_w = if metrics.cell_w.is_finite() && metrics.cell_w > 0.0 {
        metrics.cell_w
    } else {
        TERMINAL_CELL_WIDTH_ESTIMATE
    };
    let cell_h = if metrics.cell_h.is_finite() && metrics.cell_h > 0.0 {
        metrics.cell_h
    } else {
        TERMINAL_LINE_HEIGHT
    };
    let col = ((pointer.0 - origin.0) / cell_w).floor();
    let row = ((pointer.1 - origin.1) / cell_h).floor();
    let col = if col.is_finite() { col } else { 0.0 };
    let row = if row.is_finite() { row } else { 0.0 };
    // `as` on a clamped, finite f32 is exact for the ranges a grid can have.
    let col = col.clamp(0.0, f32::from(cols.saturating_sub(1))) as u16;
    let row = row.clamp(0.0, f32::from(rows.saturating_sub(1))) as u16;
    TerminalCellPos::new(row, col)
}

/// Whether `ch` belongs to a selectable word; every non-blank character does.
fn is_word_char(ch: char) -> bool {
    !ch.is_whitespace()
}

/// The character painted in `col` of `cells`, treating columns past the row as blanks.
fn char_in_row(cells: &[Cell], col: u16) -> char {
    cells.get(usize::from(col)).map_or(' ', |cell| cell.ch)
}

/// The word under `pos`, or the blank run when the cell is empty.
///
/// A "word" is a maximal run of non-blank characters, so paths and URLs come out whole; the
/// run is clamped to the row, never wrapping into the next line.
#[must_use]
pub fn terminal_word_at(cells: &[Cell], pos: TerminalCellPos) -> TerminalSelection {
    let word = is_word_char(char_in_row(cells, pos.col));
    let mut first = pos.col;
    while first > 0 && is_word_char(char_in_row(cells, first - 1)) == word {
        first -= 1;
    }
    let mut last = pos.col;
    let end = u16::try_from(cells.len()).unwrap_or(u16::MAX);
    while last + 1 < end && is_word_char(char_in_row(cells, last + 1)) == word {
        last += 1;
    }
    TerminalSelection::new(
        TerminalCellPos::new(pos.row, first),
        TerminalCellPos::new(pos.row, last),
    )
}

/// One grid row of cells: what [`terminal_selection_text`] reads from.
///
/// Implemented for [`Screen`] (the live grid) and for a plain `Vec<Vec<Cell>>` (the unit tests
/// and any future snapshot), so the text builder never needs a session.
pub trait TerminalRowSource {
    /// The cells of `row`, or an empty slice when the row does not exist.
    fn row_cells(&self, row: u16) -> &[Cell];
}

impl TerminalRowSource for Screen {
    fn row_cells(&self, row: u16) -> &[Cell] {
        self.row(row)
    }
}

impl TerminalRowSource for [Vec<Cell>] {
    fn row_cells(&self, row: u16) -> &[Cell] {
        self.get(usize::from(row)).map_or(&[], Vec::as_slice)
    }
}

impl TerminalRowSource for Vec<Vec<Cell>> {
    fn row_cells(&self, row: u16) -> &[Cell] {
        self.as_slice().row_cells(row)
    }
}

/// The selected cells as text: one line per selected row, trailing blanks trimmed.
///
/// Lines are joined with `\r\n`, which is what Windows applications paste from the clipboard
/// and what `cmd.exe` / Word / Notepad expect. The result carries no trailing line break, so
/// pasting it into an editor or a command line never runs anything by itself. Trailing rows
/// that turned out blank are dropped, which is what makes a drag past the prompt copy the
/// command output only. An empty string means "nothing to copy".
#[must_use]
pub fn terminal_selection_text(
    source: &impl TerminalRowSource,
    selection: TerminalSelection,
    cols: u16,
    rows: u16,
) -> String {
    if cols == 0 || rows == 0 {
        return String::new();
    }
    let (start, end) = selection.ordered();
    let mut lines: Vec<String> = Vec::new();
    let last_row = end.row.min(rows.saturating_sub(1));
    for row in start.row..=last_row {
        let Some((first, last)) = selection.span_in_row(row, cols) else {
            continue;
        };
        let cells = source.row_cells(row);
        let mut line = String::with_capacity(usize::from(last - first));
        for col in first..last {
            line.push(char_in_row(cells, col));
        }
        while line.ends_with(' ') {
            line.pop();
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\r\n")
}

/// Bytes a clipboard paste writes to the shell.
///
/// The routing decision lives here so it is testable without a session: line breaks become the
/// one `\r` a terminal sends for Enter, exactly one trailing line break is dropped (a paste must
/// never run itself), and `bracketed` - the shell's `CSI ? 2004 h` state - wraps the payload so a
/// multi-line paste arrives as one edit instead of one command per line.
#[must_use]
pub fn terminal_paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    onyx_terminal::encode_paste(text, bracketed)
}

/// What the panel does with one keystroke that reaches it while it has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKeyAction {
    /// Copy the selected cells to the clipboard (`Ctrl+Shift+C`).
    Copy,
    /// Paste the clipboard into the shell (`Ctrl+V`, `Ctrl+Shift+V`, `Shift+Insert`).
    Paste,
    /// Select the visible screen (`Ctrl+A`).
    SelectAll,
    /// Drop the selection before anything else happens (`Escape`).
    ClearSelection,
    /// Everything else: the keystroke belongs to the shell, including `Ctrl+C` (SIGINT).
    SendToShell,
}

/// The action a keystroke maps to inside the terminal panel.
///
/// `character_input` is the platform's `prefer_character_input`: when it is set the keystroke
/// is a *character* the layout produced (AltGr on a German keyboard reports Ctrl+Alt there),
/// so it must never be read as a shortcut - `AltGr+V` types nothing but must not paste, and
/// `AltGr+A` must not select everything.
#[must_use]
pub fn classify_terminal_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    character_input: bool,
) -> TerminalKeyAction {
    if character_input {
        return TerminalKeyAction::SendToShell;
    }
    let key = key.to_ascii_lowercase();
    if key == "escape" {
        return TerminalKeyAction::ClearSelection;
    }
    if alt {
        // Alt chords are ESC-prefixed input for the shell (or Onyx shortcuts), never these.
        return TerminalKeyAction::SendToShell;
    }
    match key.as_str() {
        "c" if ctrl && shift => TerminalKeyAction::Copy,
        "v" if ctrl => TerminalKeyAction::Paste,
        "insert" if shift && !ctrl => TerminalKeyAction::Paste,
        "a" if ctrl && !shift => TerminalKeyAction::SelectAll,
        _ => TerminalKeyAction::SendToShell,
    }
}

/// One entry of the panel's own context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMenuAction {
    /// Copy the selected cells to the clipboard.
    Copy,
    /// Paste the clipboard into the shell.
    Paste,
    /// Navigate the active file pane to the folder the shell runs in.
    OpenFolderHere,
    /// Drop the shell and start a new one in the active folder.
    RestartShellHere,
    /// Clear the screen through the shell's own command.
    Clear,
}

/// One rendered row of the panel's context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalMenuItem {
    /// Action the row runs.
    pub action: TerminalMenuAction,
    /// Label shown to the user.
    pub label: &'static str,
    /// Leading icon.
    pub glyph: OnyxGlyph,
    /// Shortcut hint on the right, when the action has one.
    pub shortcut: Option<&'static str>,
    /// Whether the action can run right now.
    pub enabled: bool,
}

/// The context menu of the terminal panel, top to bottom.
///
/// `can_copy` is "a selection exists", `has_session` is "a live shell is attached"; without a
/// shell there is nothing to paste into or to clear.
#[must_use]
pub fn terminal_menu_items(can_copy: bool, has_session: bool) -> Vec<TerminalMenuItem> {
    vec![
        TerminalMenuItem {
            action: TerminalMenuAction::Copy,
            label: "Copy",
            glyph: OnyxGlyph::Copy,
            shortcut: Some("Ctrl+Shift+C"),
            enabled: can_copy,
        },
        TerminalMenuItem {
            action: TerminalMenuAction::Paste,
            label: "Paste",
            glyph: OnyxGlyph::Paste,
            shortcut: Some("Ctrl+V"),
            enabled: has_session,
        },
        TerminalMenuItem {
            action: TerminalMenuAction::OpenFolderHere,
            label: "Open this folder in the explorer",
            glyph: OnyxGlyph::Folder,
            shortcut: None,
            enabled: true,
        },
        TerminalMenuItem {
            action: TerminalMenuAction::RestartShellHere,
            label: "Restart shell here",
            glyph: OnyxGlyph::Refresh,
            shortcut: None,
            enabled: has_session,
        },
        TerminalMenuItem {
            action: TerminalMenuAction::Clear,
            label: "Clear",
            glyph: OnyxGlyph::Trash,
            shortcut: None,
            enabled: has_session,
        },
    ]
}

/// Open state of the panel's own context menu.
///
/// The menu is small and terminal-specific (copy, paste, folder, restart, clear), so it lives in
/// the panel instead of `components/context_menu.rs`: that menu is built around file targets,
/// the file panes' tag model and the shell's native menu, and reusing it would mean bending the
/// file panes' entry table for five rows that never share an action with them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalMenuState {
    /// Window coordinates of the right-click that opened the menu.
    pub anchor: (f32, f32),
    /// Row the keyboard is on, if any.
    pub focused: Option<usize>,
}

impl TerminalMenuState {
    /// A menu anchored at `anchor` with nothing highlighted yet.
    #[must_use]
    pub const fn new(anchor: (f32, f32)) -> Self {
        Self {
            anchor,
            focused: None,
        }
    }

    /// Moves the highlight `delta` rows, wrapping and skipping disabled entries.
    ///
    /// `items` is the full row list, so a menu whose shell has exited still highlights what it
    /// can. From no highlight, a downward move lands on the first enabled row and an upward move
    /// on the last.
    pub fn move_focus(&mut self, delta: isize, items: &[TerminalMenuItem]) {
        let enabled: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.enabled)
            .map(|(index, _)| index)
            .collect();
        if enabled.is_empty() {
            self.focused = None;
            return;
        }
        let count = i64::try_from(enabled.len()).unwrap_or(i64::MAX);
        let position = self
            .focused
            .and_then(|focused| enabled.iter().position(|&index| index == focused));
        let step: i64 = if delta < 0 { -1 } else { 1 };
        let steps = i64::try_from(delta.unsigned_abs()).unwrap_or(i64::MAX);
        let base = match (position, delta < 0) {
            (Some(position), _) => i64::try_from(position).unwrap_or(0),
            (None, true) => 0,
            (None, false) => count.saturating_sub(1),
        };
        let next = (base + step.saturating_mul(steps)).rem_euclid(count);
        self.focused = enabled.get(usize::try_from(next).unwrap_or(0)).copied();
    }

    /// The action the highlighted row would run, if it is enabled.
    #[must_use]
    pub fn focused_action(&self, items: &[TerminalMenuItem]) -> Option<TerminalMenuAction> {
        let item = items.get(self.focused?)?;
        item.enabled.then_some(item.action)
    }
}

pub(crate) fn terminal_font() -> Font {
    Font {
        family: SharedString::from(TERMINAL_FONT_FAMILY),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            TERMINAL_FALLBACK_FONT_FAMILY.to_string(),
        ])),
        ..Font::default()
    }
}

/// Renders the bottom-docked terminal panel, or `None` while it is hidden or docked to a
/// side.
///
/// The height comes from `splitter::compute_terminal_panel_height`, the same helper the
/// workspace uses to shrink the file panes, so the two can never disagree.
pub fn render_terminal_panel(
    explorer: &OnyxExplorer,
    window: &mut Window,
    cx: &mut Context<OnyxExplorer>,
) -> Option<AnyElement> {
    if !explorer.terminal_visible || explorer.terminal_dock.is_side() {
        return None;
    }
    build_terminal_panel(explorer, window, cx, false)
}

/// Renders the terminal panel as a left or right column, or `None` while it is hidden, docked
/// at the bottom, or the window is too narrow for it.
///
/// The width comes from `splitter::compute_terminal_side_width`, the same helper the workspace
/// uses to shrink the file panes' width, so the two can never disagree.
pub fn render_terminal_side_panel(
    explorer: &OnyxExplorer,
    window: &mut Window,
    cx: &mut Context<OnyxExplorer>,
) -> Option<AnyElement> {
    if !explorer.terminal_visible || !explorer.terminal_dock.is_side() {
        return None;
    }
    if explorer.terminal_panel_width() <= 0.0 {
        return None;
    }
    build_terminal_panel(explorer, window, cx, true)
}

/// Builds the panel for either mount; `side` swaps the box and the hairline edge.
fn build_terminal_panel(
    explorer: &OnyxExplorer,
    window: &mut Window,
    cx: &mut Context<OnyxExplorer>,
    side: bool,
) -> Option<AnyElement> {
    if !explorer.terminal_visible {
        return None;
    }
    let theme = explorer.theme;
    let height = explorer.terminal_panel_height();
    let width = explorer.terminal_panel_width();
    let focused = explorer.terminal_focus.is_focused(window);

    // A spawn failure has no session to draw, so it replaces the grid; a failure while the shell
    // still runs is reported in the status bar and the grid stays visible.
    let body = match explorer.terminal_error.as_deref() {
        Some(message) if explorer.terminal.is_none() => render_terminal_error(message, theme),
        _ => render_terminal_grid(explorer, focused, theme, cx),
    };

    let mut panel = div()
        .id(if side {
            "onyx-terminal-panel-side"
        } else {
            "onyx-terminal-panel"
        })
        .role(Role::Group)
        .aria_label("Terminal")
        .aria_description("Embedded shell for the active folder. Escape returns to the file list.")
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .overflow_hidden()
        .bg(theme.bg_code())
        .border_color(theme.border_subtle());

    // The hairline sits on the edge the panel borders: above the bottom dock, on the inner side
    // of a side column.
    panel = match (side, explorer.terminal_dock) {
        (false, _) => panel.w_full().h(px(height)).border_t_1(),
        (true, TerminalDock::Left) => panel.w(px(width)).h_full().border_r_1(),
        (true, _) => panel.w(px(width)).h_full().border_l_1(),
    };

    panel = panel
        .track_focus(&explorer.terminal_focus)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, _: &MouseDownEvent, window, cx| {
                // Any click inside the panel dismisses the panel's own context menu first, so it
                // never floats over a fresh selection, and ends a drag whose release was missed.
                explorer.close_terminal_context_menu(cx);
                explorer.end_terminal_selection(cx);
                explorer.focus_terminal_panel(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_scroll(cx.listener(|explorer, ev: &ScrollEvent, window, cx| {
            explorer.scroll_terminal(ev, window, cx);
            cx.stop_propagation();
        }))
        .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
            explorer.handle_terminal_key_down(ev, window, cx);
        }))
        .child(render_terminal_header(explorer, theme, cx))
        .child(body);

    if explorer.terminal_rows_cache.exited {
        panel = panel.child(render_terminal_exit_footer(theme));
    }

    Some(panel.into_any_element())
}

fn render_terminal_header(
    explorer: &OnyxExplorer,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> AnyElement {
    let shell_label = explorer
        .terminal
        .as_ref()
        .map_or("Shell", |session| session.shell().label());
    let cwd = explorer.terminal_cwd.as_ref().map_or_else(
        || explorer.active_directory().display().to_string(),
        |path| path.display().to_string(),
    );

    let mut header = div()
        .id("onyx-terminal-header")
        .role(Role::Group)
        .aria_label("Terminal header")
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(TERMINAL_HEADER_HEIGHT))
        .flex_shrink_0()
        .pl(px(12.0))
        .pr(px(8.0))
        .gap(px(8.0))
        .bg(theme.bg_surface_alt())
        .border_b_1()
        .border_color(theme.border_subtle())
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(render_glyph(
                    OnyxGlyph::Terminal,
                    px(14.0),
                    theme.text_secondary(),
                )),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(FONT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(shell_label),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .rounded(RADIUS_SM)
                .px(px(6.0))
                .py(px(2.0))
                .bg(theme.bg_badge())
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .whitespace_nowrap()
                .child(cwd),
        );

    if explorer.terminal_rows_cache.scroll_offset > 0 {
        header = header.child(with_tooltip(
            fluent_chip(
                "terminal-scroll-bottom".into(),
                "Latest",
                false,
                true,
                theme,
                Some(Box::new(cx.listener(|explorer, _, _, cx| {
                    explorer.scroll_terminal_to_bottom(cx);
                }))),
            )
            .aria_label("Scroll to the latest terminal output"),
            "Jump to the latest output",
            None,
            theme,
        ));
    }

    if explorer.terminal.is_some() {
        header = header.child(with_tooltip(
            fluent_chip(
                "terminal-clear".into(),
                "Clear",
                false,
                true,
                theme,
                Some(Box::new(cx.listener(|explorer, _, _, cx| {
                    explorer.clear_terminal_screen(cx);
                }))),
            )
            .aria_label("Clear the terminal screen"),
            "Clear the screen",
            None,
            theme,
        ));
    }

    if explorer.terminal.is_some() {
        // A command can move the shell somewhere the UI cannot see; this drops it and starts a
        // fresh process in the folder the user is browsing.
        header = header.child(with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "terminal-restart-btn".into(),
                    glyph: Some(OnyxGlyph::Refresh),
                    label: None,
                    active: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.restart_terminal_shell(cx);
                }),
            )
            .aria_label("Restart the shell in the active folder"),
            "Restart shell here (clears scrollback)",
            None,
            theme,
        ));
    }

    // The dock button shows where the panel is docked now and cycles on click.
    let dock = explorer.terminal_dock;
    let dock_glyph = match dock {
        TerminalDock::Bottom => OnyxGlyph::PanelBottom,
        TerminalDock::Left => OnyxGlyph::PanelLeft,
        TerminalDock::Right => OnyxGlyph::PanelRight,
    };
    header = header.child(with_tooltip(
        fluent_button(
            FluentButtonProps {
                id: "terminal-dock-btn".into(),
                glyph: Some(dock_glyph),
                label: None,
                active: false,
                enabled: true,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.cycle_terminal_dock(cx);
            }),
        )
        .aria_label(format!(
            "Terminal dock: {}. Switch to the next side",
            dock.label()
        )),
        format!("Dock: {} (click to cycle)", dock.label()),
        None,
        theme,
    ));

    header
        .child(with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "terminal-close-btn".into(),
                    glyph: Some(OnyxGlyph::Close),
                    label: None,
                    active: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.close_terminal_panel(window, cx);
                }),
            )
            .aria_label("Close the terminal panel")
            .aria_keyshortcuts("Ctrl+`"),
            "Close terminal",
            Some("Ctrl+`"),
            theme,
        ))
        .into_any_element()
}

fn render_terminal_grid(
    explorer: &OnyxExplorer,
    focused: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> AnyElement {
    let metrics = explorer.terminal_cell_metrics;
    let cache = &explorer.terminal_rows_cache;
    let grid_size = explorer.terminal_grid_size();
    let cols = cache.cols;
    // Built once per frame: a run only clones the (Arc-backed) font, it never rebuilds the
    // fallback list.
    let font = terminal_font();

    // The painted rows are the only exact source for where cell (0, 0) is on screen; the
    // pointer handlers need it to turn a window position into a cell.
    let origin_slot = explorer.terminal_grid_origin.clone();
    let origin_recorder = move |bounds: Vec<gpui_kit::Bounds<gpui_kit::Pixels>>,
                                _: &mut Window,
                                _: &mut gpui_kit::App| {
        if let Some(first) = bounds.first() {
            *origin_slot.borrow_mut() =
                Some((f32::from(first.origin.x), f32::from(first.origin.y)));
        }
    };

    let mut grid = div()
        // Before `id`, because the prepaint listener is an inherent `Div` method and `id` hands
        // the element to the interactive wrapper.
        .on_children_prepainted(origin_recorder)
        .id("onyx-terminal-grid")
        .role(Role::Log)
        .aria_label("Terminal output")
        .aria_description(format!(
            "{} columns by {} rows{}. Drag to select, Ctrl+Shift+C copies, Ctrl+V pastes.",
            grid_size.cols,
            grid_size.rows,
            if explorer.terminal_selection.is_some() {
                ", text selected"
            } else {
                ""
            }
        ))
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .pl(px(TERMINAL_GRID_PAD_X))
        .pr(px(TERMINAL_GRID_PAD_X))
        .pt(px(TERMINAL_GRID_PAD_Y))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, ev: &MouseDownEvent, window, cx| {
                explorer.begin_terminal_selection(ev, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, ev: &MouseDownEvent, window, cx| {
                explorer.open_terminal_context_menu(ev, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_move(cx.listener(|explorer, ev: &MouseMoveEvent, _, cx| {
            if ev.pressed_button == Some(MouseButton::Left) {
                let pointer = (f32::from(ev.position.x), f32::from(ev.position.y));
                explorer.update_terminal_selection(pointer, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                explorer.end_terminal_selection(cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                explorer.end_terminal_selection(cx);
            }),
        );

    if cache.lines.is_empty() {
        grid = grid.child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child("Starting shell…"),
        );
    }

    for (index, runs) in cache.lines.iter().enumerate() {
        let mut row = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(px(metrics.cell_h));
        // The row's slice of the selection is the row's first child, so the text runs paint on
        // top of it and stay fully opaque. One rect per selected row, never one per cell.
        if let Some(selection) = explorer.terminal_selection
            && let Ok(row_index) = u16::try_from(index)
            && let Some((first, last)) = selection.span_in_row(row_index, cols)
        {
            row = row.child(render_terminal_selection_span(first, last, metrics, theme));
        }
        for run in runs {
            row = row.child(render_terminal_run(run, metrics, theme, &font));
        }
        grid = grid.child(row);
    }

    // The cursor block only means something while typing into the panel, and only when the
    // viewport shows the line the shell is writing to.
    if focused && cache.cursor.visible && cache.scroll_offset == 0 && !cache.exited {
        grid = grid.child(render_terminal_cursor(&cache.cursor, metrics, theme));
    }

    grid.into_any_element()
}

/// One row's slice of the selection, painted behind that row's text.
///
/// `first` is inclusive and `last` exclusive, both in columns, and both already clamped to the
/// row, so the rect needs no padding maths of its own: it is laid out inside the row.
fn render_terminal_selection_span(
    first: u16,
    last: u16,
    metrics: TerminalCellMetrics,
    theme: OnyxTheme,
) -> AnyElement {
    let left = f32::from(first) * metrics.cell_w;
    let width = (f32::from(last) - f32::from(first)).max(0.0) * metrics.cell_w;
    div()
        .absolute()
        .left(px(left))
        .top(px(0.0))
        .w(px(width))
        .h(px(metrics.cell_h))
        .bg(theme.accent_color().opacity(0.3))
        .into_any_element()
}

fn render_terminal_run(
    run: &TerminalRun,
    metrics: TerminalCellMetrics,
    theme: OnyxTheme,
    font: &Font,
) -> AnyElement {
    let (fg, bg) = run_colors(run.style, theme.text_primary(), theme.bg_code());
    let mut cell = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .h(px(metrics.cell_h))
        .w(px(f32::from(run.cells) * metrics.cell_w))
        .overflow_hidden()
        .whitespace_nowrap()
        .font(font.clone())
        .text_size(px(TERMINAL_FONT_SIZE))
        .line_height(px(TERMINAL_LINE_HEIGHT))
        .text_color(fg);
    if run_paints_background(run.style) {
        cell = cell.bg(bg);
    }
    if run.style.bold {
        cell = cell.font_weight(FontWeight::BOLD);
    }
    if run.style.italic {
        cell = cell.italic();
    }
    if run.style.underline {
        cell = cell.underline();
    }
    if run.style.strikethrough {
        cell = cell.line_through();
    }
    cell.child(run.text.clone()).into_any_element()
}

fn render_terminal_cursor(
    cursor: &Cursor,
    metrics: TerminalCellMetrics,
    theme: OnyxTheme,
) -> AnyElement {
    let left = TERMINAL_GRID_PAD_X + f32::from(cursor.col) * metrics.cell_w;
    let top = TERMINAL_GRID_PAD_Y + f32::from(cursor.row) * metrics.cell_h;
    let color = theme.accent_effective();
    let block = div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .rounded(px(1.0));
    let block = match cursor.shape {
        CursorShape::Bar => block.left(px(left - 1.0)).w(px(2.0)).h(px(metrics.cell_h)),
        CursorShape::Underline => block
            .top(px(top + metrics.cell_h - 2.0))
            .w(px(metrics.cell_w))
            .h(px(2.0)),
        CursorShape::Block => block.w(px(metrics.cell_w)).h(px(metrics.cell_h)),
    };
    block.bg(color.opacity(0.55)).into_any_element()
}

fn render_terminal_error(message: &str, theme: OnyxTheme) -> AnyElement {
    div()
        .id("onyx-terminal-error")
        .role(Role::Status)
        .aria_label("Terminal unavailable")
        .flex()
        .flex_row()
        .items_center()
        .flex_1()
        .min_h(px(0.0))
        .gap(px(8.0))
        .px(px(14.0))
        .py(px(10.0))
        .child(render_glyph(OnyxGlyph::Warning, px(16.0), theme.warning()))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(message.to_string()),
        )
        .into_any_element()
}

fn render_terminal_exit_footer(theme: OnyxTheme) -> AnyElement {
    div()
        .id("onyx-terminal-exit-footer")
        .role(Role::Status)
        .aria_label("The shell process exited")
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .w_full()
        .h(px(TERMINAL_EXIT_FOOTER_HEIGHT))
        .px(px(12.0))
        .gap(px(6.0))
        .border_t_1()
        .border_color(theme.border_subtle())
        .text_size(FONT_XS)
        .text_color(theme.text_muted())
        .child("(process exited)")
        .child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child("· reopen the panel (Ctrl+`) to start a new shell"),
        )
        .into_any_element()
}

/// Renders the panel's own context menu as a deferred window overlay, or `None` while closed.
///
/// Mounted by the explorer root (not by the panel) so it is not clipped by the panel's
/// `overflow_hidden`: a bottom dock is short, and a five-row menu has to be able to overhang
/// it. `anchored` positions the card in window coordinates and snaps it back inside the window
/// at the screen edges; the transparent backdrop closes it on any click outside.
pub fn render_terminal_context_menu(
    explorer: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<AnyElement> {
    let menu = *explorer.terminal_menu.as_ref()?;
    let theme = explorer.theme;
    let items = explorer.terminal_menu_items();

    let mut card = div()
        .id("onyx-terminal-menu")
        .role(Role::Menu)
        .aria_label("Terminal menu")
        .flex()
        .flex_col()
        .w(px(TERMINAL_MENU_WIDTH))
        .p(px(6.0))
        .gap(px(1.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(theme.border_strong())
        .bg(theme.bg_elevated())
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        });

    for (index, item) in items.iter().enumerate() {
        // Copy/Paste above, the shell commands below, like the file panes' menu groups.
        if index == 2 {
            card = card.child(
                div()
                    .id("onyx-terminal-menu-sep")
                    .w_full()
                    .h(px(TERMINAL_MENU_SEPARATOR_HEIGHT))
                    .flex()
                    .items_center()
                    .px(px(8.0))
                    .child(div().w_full().h(px(1.0)).bg(theme.border_subtle())),
            );
        }
        card = card.child(render_terminal_menu_row(
            index,
            *item,
            menu.focused == Some(index),
            theme,
            cx,
        ));
    }

    let backdrop = div()
        .id("onyx-terminal-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, _, _, cx| {
                explorer.close_terminal_context_menu(cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, _, _, cx| {
                explorer.close_terminal_context_menu(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            anchored()
                .position(point(px(menu.anchor.0), px(menu.anchor.1)))
                .snap_to_window_with_margin(px(8.0))
                .child(card),
        );

    Some(deferred(backdrop).with_priority(31).into_any_element())
}

/// One row of the panel's context menu, styled like the file panes' menu rows.
fn render_terminal_menu_row(
    index: usize,
    item: TerminalMenuItem,
    highlighted: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> AnyElement {
    let enabled = item.enabled;
    let hovered = highlighted && enabled;
    let icon_color = if hovered {
        theme.accent_bright()
    } else {
        theme.text_secondary()
    };
    let mut row = div()
        .id(("onyx-terminal-menu-row", index))
        .role(Role::MenuItem)
        .aria_label(item.label)
        .aria_selected(hovered)
        .when_some(item.shortcut, |row, shortcut| {
            row.aria_keyshortcuts(shortcut)
        })
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(TERMINAL_MENU_ROW_HEIGHT))
        .px(px(10.0))
        .gap(px(9.0))
        .rounded(RADIUS_SM)
        .bg(if hovered {
            theme.bg_hover()
        } else {
            transparent_black()
        })
        .opacity(if enabled { 1.0 } else { 0.42 });

    if enabled {
        let action = item.action;
        row = row
            .cursor_pointer()
            .hover(move |style| style.bg(theme.bg_hover()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |explorer, _, _, cx| {
                cx.stop_propagation();
                explorer.execute_terminal_menu_action(action, cx);
            }));
    }

    row.child(
        div()
            .flex()
            .items_center()
            .justify_center()
            .w(px(16.0))
            .flex_shrink_0()
            .child(render_glyph(item.glyph, px(15.0), icon_color)),
    )
    .child(
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(FONT_SM)
            .font_weight(if hovered {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(theme.text_primary())
            .child(item.label),
    )
    .when_some(item.shortcut, |row, shortcut| {
        row.child(
            div()
                .flex_shrink_0()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(shortcut),
        )
    })
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(ch: char, fg: Color, bg: Color) -> Cell {
        Cell {
            ch,
            fg,
            bg,
            ..Cell::default()
        }
    }

    fn row(text: &str) -> Vec<Cell> {
        text.chars().map(Cell::blank).collect()
    }

    #[test]
    fn identical_styles_merge_into_one_run() {
        let cells = row("hello");
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text.as_ref(), "hello");
        assert_eq!(runs[0].cells, 5);
        assert_eq!(runs[0].style, TerminalRunStyle::default());
    }

    #[test]
    fn style_changes_split_runs_and_keep_cell_counts() {
        let mut cells = row("abcd");
        cells[1].fg = Color::Indexed(2);
        cells[2].fg = Color::Indexed(2);
        cells[3].underline = true;
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].text.as_ref(), "a");
        assert_eq!(runs[1].text.as_ref(), "bc");
        assert_eq!(runs[1].cells, 2);
        assert!(runs[2].style.underline);
        assert_eq!(runs.iter().map(|run| run.cells).sum::<u16>(), 4);
    }

    #[test]
    fn trailing_default_blanks_are_not_painted() {
        let cells = row("ls   ");
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text.as_ref(), "ls");
        assert_eq!(runs[0].cells, 2);

        // A coloured background keeps its trailing spaces, they paint.
        let mut coloured = row("x  ");
        coloured[2].bg = Color::Indexed(4);
        let runs = group_row_runs(&coloured);
        assert_eq!(runs.iter().map(|run| run.cells).sum::<u16>(), 3);

        assert!(group_row_runs(&row("     ")).is_empty());
        assert!(group_row_runs(&[]).is_empty());
    }

    #[test]
    fn panel_box_and_cell_metrics_become_a_terminal_size() {
        // 1200 wide, 240 tall: 1180 usable px / 7.5 = 157 columns, (240 - 34 - 12) / 16 = 12 rows.
        let metrics = TerminalCellMetrics::default();
        let size = terminal_size_for_panel(1200.0, 240.0, metrics);
        assert_eq!(size.cols, 157);
        assert_eq!(size.rows, 12);

        // A collapsed panel still yields a usable shell: the size clamps, never zero.
        let tiny = terminal_size_for_panel(10.0, 10.0, metrics);
        assert!(tiny.cols >= 4);
        assert!(tiny.rows >= 2);

        // A wider face fits fewer columns.
        let wide = terminal_size_for_panel(
            1200.0,
            240.0,
            TerminalCellMetrics::with_measured_advance(15.0),
        );
        assert!(wide.cols < size.cols);
    }

    #[test]
    fn measured_advance_rejects_junk_and_keeps_the_fixed_line_box() {
        assert!((TerminalCellMetrics::with_measured_advance(8.4).cell_w - 8.4).abs() < 1e-4);
        assert_eq!(
            TerminalCellMetrics::with_measured_advance(f32::NAN).cell_w,
            TERMINAL_CELL_WIDTH_ESTIMATE
        );
        assert_eq!(
            TerminalCellMetrics::with_measured_advance(0.0).cell_w,
            TERMINAL_CELL_WIDTH_ESTIMATE
        );
        assert!(
            (TerminalCellMetrics::with_measured_advance(9.0).cell_h - TERMINAL_LINE_HEIGHT).abs()
                < 1e-4
        );
    }

    #[test]
    fn wheel_pixels_map_to_whole_grid_lines_with_history_upwards() {
        assert_eq!(terminal_scroll_delta(0.0, TERMINAL_LINE_HEIGHT), 0);
        // Wheel up (positive pixels) walks back into history: a negative screen delta.
        assert_eq!(terminal_scroll_delta(16.0, TERMINAL_LINE_HEIGHT), -1);
        assert_eq!(terminal_scroll_delta(48.0, TERMINAL_LINE_HEIGHT), -3);
        // Wheel down returns towards the live bottom.
        assert_eq!(terminal_scroll_delta(-32.0, TERMINAL_LINE_HEIGHT), 2);
        // Sub-line jitter must not scroll at all.
        assert_eq!(terminal_scroll_delta(4.0, TERMINAL_LINE_HEIGHT), 0);
        assert_eq!(terminal_scroll_delta(f32::NAN, TERMINAL_LINE_HEIGHT), 0);
        assert_eq!(terminal_scroll_delta(1000.0, TERMINAL_LINE_HEIGHT), -63);
        assert_eq!(terminal_scroll_delta(1000.0, 0.0), 0);
    }

    #[test]
    fn inverse_swaps_foreground_and_background() {
        let theme_fg: Hsla = rgb(0x00ff00).into();
        let theme_bg: Hsla = rgb(0x000000).into();
        let plain = TerminalRunStyle::default();
        let (fg, bg) = run_colors(plain, theme_fg, theme_bg);
        assert_eq!(fg, theme_fg);
        assert_eq!(bg, theme_bg);

        let inverse = TerminalRunStyle {
            inverse: true,
            ..plain
        };
        let (fg, bg) = run_colors(inverse, theme_fg, theme_bg);
        assert_eq!(fg, theme_bg);
        assert_eq!(bg, theme_fg);
        assert!(run_paints_background(inverse));
        assert!(!run_paints_background(plain));
    }

    #[test]
    fn bold_brightens_only_base_palette_entries() {
        let style = TerminalRunStyle {
            fg: Color::Indexed(1),
            bold: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(style, rgb(0xffffff).into(), rgb(0x000000).into());
        assert_eq!(fg, resolve_color(Color::Indexed(9), rgb(0xffffff).into()));

        let truecolor = TerminalRunStyle {
            fg: Color::Rgb(10, 20, 30),
            bold: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(truecolor, rgb(0xffffff).into(), rgb(0x000000).into());
        assert_eq!(
            fg,
            resolve_color(Color::Rgb(10, 20, 30), rgb(0xffffff).into())
        );

        let dimmed = TerminalRunStyle {
            dim: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(dimmed, rgb(0xffffff).into(), rgb(0x000000).into());
        assert!(fg.a < 1.0);
    }

    #[test]
    fn palette_colors_resolve_to_rgb() {
        let default: Hsla = rgb(0x123456).into();
        assert_eq!(resolve_color(Color::Default, default), default);
        let (r, g, b) = palette_color(9);
        let expected: Hsla = rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into();
        assert_eq!(resolve_color(Color::Indexed(9), default), expected);
        let truecolor: Hsla = rgb(0x0a141e).into();
        assert_eq!(resolve_color(Color::Rgb(10, 20, 30), default), truecolor);
    }

    #[test]
    fn run_style_tracks_every_cell_attribute() {
        let mut styled = Cell::blank('x');
        styled.bold = true;
        styled.italic = true;
        styled.strikethrough = true;
        styled.inverse = true;
        styled.dim = true;
        let style = TerminalRunStyle::from_cell(&styled);
        assert!(style.bold && style.italic && style.strikethrough && style.inverse && style.dim);
        assert!(!style.underline);
        assert_ne!(style, TerminalRunStyle::from_cell(&Cell::blank('x')));
    }

    #[test]
    fn background_change_starts_a_new_run() {
        let cells = vec![
            cell('a', Color::Default, Color::Default),
            cell('b', Color::Indexed(4), Color::Indexed(4)),
            cell('c', Color::Indexed(4), Color::Indexed(4)),
        ];
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text.as_ref(), "a");
        assert_eq!(runs[1].text.as_ref(), "bc");
    }

    /// One grid row of `cols` cells holding `text`, padded with blanks.
    fn row_cells(text: &str, cols: usize) -> Vec<Cell> {
        let mut cells: Vec<Cell> = text.chars().map(Cell::blank).collect();
        while cells.len() < cols {
            cells.push(Cell::blank(' '));
        }
        cells
    }

    /// `rows` rows of `cols` blank-padded cells, filled from `texts` top to bottom.
    fn screen_rows(rows: usize, cols: usize, texts: &[&str]) -> Vec<Vec<Cell>> {
        (0..rows)
            .map(|row| row_cells(texts.get(row).copied().unwrap_or(""), cols))
            .collect()
    }

    #[test]
    fn hit_testing_maps_pixels_to_cells_and_clamps_to_the_grid() {
        let metrics = TerminalCellMetrics::default(); // 7.5 x 16
        let origin = (100.0, 50.0);
        assert_eq!(
            terminal_cell_at(origin, origin, metrics, 80, 24),
            TerminalCellPos::new(0, 0)
        );
        // One measured step right and one line down.
        assert_eq!(
            terminal_cell_at((107.5, 50.0), origin, metrics, 80, 24),
            TerminalCellPos::new(0, 1)
        );
        assert_eq!(
            terminal_cell_at((100.0, 66.0), origin, metrics, 80, 24),
            TerminalCellPos::new(1, 0)
        );
        // A drag past the last column or row clamps to the edge instead of running away.
        assert_eq!(
            terminal_cell_at((9_999.0, 9_999.0), origin, metrics, 80, 24),
            TerminalCellPos::new(23, 79)
        );
        assert_eq!(
            terminal_cell_at((-500.0, -500.0), origin, metrics, 80, 24),
            TerminalCellPos::new(0, 0)
        );
        // Junk metrics and an empty grid still produce an in-range cell.
        let broken = TerminalCellMetrics {
            cell_w: 0.0,
            cell_h: f32::NAN,
        };
        assert_eq!(
            terminal_cell_at((120.0, 60.0), origin, broken, 0, 0),
            TerminalCellPos::new(0, 0)
        );
    }

    #[test]
    fn selection_orders_its_corners_whichever_way_the_drag_went() {
        // The corner on the earlier row is the start, even when it sits further right: a
        // terminal selection starts mid-line, covers the lines between and ends mid-line.
        let down_right =
            TerminalSelection::new(TerminalCellPos::new(1, 20), TerminalCellPos::new(3, 4));
        assert_eq!(
            down_right.ordered(),
            (TerminalCellPos::new(1, 20), TerminalCellPos::new(3, 4))
        );
        // Dragging the other way selects exactly the same cells.
        let up_left =
            TerminalSelection::new(TerminalCellPos::new(3, 4), TerminalCellPos::new(1, 20));
        assert_eq!(up_left.ordered(), down_right.ordered());
        // Whole rows and whole screens are special cases of the same type.
        assert_eq!(
            TerminalSelection::row(2, 10).ordered(),
            (TerminalCellPos::new(2, 0), TerminalCellPos::new(2, 9))
        );
        assert_eq!(
            TerminalSelection::screen(10, 3).ordered(),
            (TerminalCellPos::new(0, 0), TerminalCellPos::new(2, 9))
        );
        // A press without a drag is degenerate and ends up selecting nothing.
        let click = TerminalSelection::new(TerminalCellPos::new(1, 1), TerminalCellPos::new(1, 1));
        assert!(click.is_degenerate());
        assert!(!up_left.is_degenerate());
    }

    #[test]
    fn a_row_span_is_first_to_last_on_the_edges_and_full_width_between_them() {
        let selection =
            TerminalSelection::new(TerminalCellPos::new(1, 3), TerminalCellPos::new(3, 5));
        // From column 3 of the first line to the end of that line, the lines in between in
        // full, and the last line from its start to column 5.
        assert_eq!(selection.span_in_row(0, 10), None);
        assert_eq!(selection.span_in_row(1, 10), Some((3, 10)));
        assert_eq!(selection.span_in_row(2, 10), Some((0, 10)));
        assert_eq!(selection.span_in_row(3, 10), Some((0, 6)));
        assert_eq!(selection.span_in_row(4, 10), None);
        // Corners past the grid clamp to the last column.
        let wide = TerminalSelection::new(TerminalCellPos::new(0, 0), TerminalCellPos::new(0, 999));
        assert_eq!(wide.span_in_row(0, 10), Some((0, 10)));
        assert_eq!(
            wide.clamped(10, 2),
            TerminalSelection::new(TerminalCellPos::new(0, 0), TerminalCellPos::new(0, 9))
        );
    }

    #[test]
    fn selection_text_is_one_line_per_row_with_crlf_and_trimmed_blanks() {
        let grid = screen_rows(4, 12, &["dir /b", "cargo build", "", ""]);
        let selection =
            TerminalSelection::new(TerminalCellPos::new(0, 0), TerminalCellPos::new(1, 11));
        // Trailing blanks are trimmed per row and the two blank rows below the prompt are
        // dropped, so a drag past the last line copies only what was written.
        assert_eq!(
            terminal_selection_text(&grid, selection, 12, 4),
            "dir /b\r\ncargo build"
        );
        // A one-cell selection copies just that cell.
        let single = TerminalSelection::new(TerminalCellPos::new(0, 4), TerminalCellPos::new(0, 4));
        assert_eq!(terminal_selection_text(&grid, single, 12, 4), "/");
        // Selecting only blank cells copies nothing at all.
        let blanks = TerminalSelection::new(TerminalCellPos::new(2, 0), TerminalCellPos::new(3, 9));
        assert_eq!(terminal_selection_text(&grid, blanks, 12, 4), "");
        // Out-of-range rows are clamped to the screen.
        let tail = TerminalSelection::new(TerminalCellPos::new(3, 0), TerminalCellPos::new(9, 9));
        assert_eq!(terminal_selection_text(&grid, tail, 12, 4), "");
        // A zero-sized grid has nothing to copy.
        assert_eq!(terminal_selection_text(&grid, selection, 0, 4), "");
        // A middle row is copied to the end of the line, not to the last selected column.
        let middle = TerminalSelection::new(TerminalCellPos::new(0, 4), TerminalCellPos::new(1, 1));
        assert_eq!(terminal_selection_text(&grid, middle, 12, 4), "/b\r\nca");
    }

    #[test]
    fn word_selection_stops_at_blanks_and_stays_on_its_row() {
        let cells = row_cells("cd C:\\Onyx docs", 24);
        // Inside `C:\Onyx` the whole token is selected, punctuation included.
        assert_eq!(
            terminal_word_at(&cells, TerminalCellPos::new(2, 6)),
            TerminalSelection::new(TerminalCellPos::new(2, 3), TerminalCellPos::new(2, 9))
        );
        // Clicking the blank between the tokens selects the blank run, not a word.
        let blanks = terminal_word_at(&cells, TerminalCellPos::new(2, 10));
        assert_eq!(blanks.anchor.col, 10);
        assert_eq!(blanks.focus.col, 10);
        // Past the written text the run is the blank tail between the last token and the row
        // end, so a double-click there copies nothing.
        let tail = terminal_word_at(&cells, TerminalCellPos::new(0, 23));
        assert_eq!(tail.anchor.col, 15);
        assert_eq!(tail.focus.col, 23);
        // An empty row never panics; its blank run starts at the first column.
        let empty = terminal_word_at(&[], TerminalCellPos::new(1, 5));
        assert_eq!(
            empty,
            TerminalSelection::new(TerminalCellPos::new(1, 0), TerminalCellPos::new(1, 5))
        );
    }

    #[test]
    fn key_classification_keeps_ctrl_c_as_sigint_and_altgr_as_text() {
        use TerminalKeyAction::{ClearSelection, Copy, Paste, SelectAll, SendToShell};
        // The panel's own chords.
        assert_eq!(classify_terminal_key("c", true, false, true, false), Copy);
        assert_eq!(classify_terminal_key("v", true, false, false, false), Paste);
        assert_eq!(classify_terminal_key("v", true, false, true, false), Paste);
        assert_eq!(
            classify_terminal_key("insert", false, false, true, false),
            Paste
        );
        assert_eq!(
            classify_terminal_key("a", true, false, false, false),
            SelectAll
        );
        assert_eq!(
            classify_terminal_key("escape", false, false, false, false),
            ClearSelection
        );
        // Ctrl+C without Shift stays SIGINT, and everything else is the shell's.
        assert_eq!(
            classify_terminal_key("c", true, false, false, false),
            SendToShell
        );
        assert_eq!(
            classify_terminal_key("d", true, false, false, false),
            SendToShell
        );
        assert_eq!(
            classify_terminal_key("tab", false, false, false, false),
            SendToShell
        );
        assert_eq!(
            classify_terminal_key("insert", false, false, false, false),
            SendToShell
        );
        // AltGr on a German layout reports Ctrl+Alt but produces a character, so it must never
        // be read as one of the chords above.
        for key in ["a", "v", "c", "escape", "insert"] {
            assert_eq!(
                classify_terminal_key(key, true, true, false, true),
                SendToShell,
                "AltGr+{key} is text"
            );
        }
        // Plain Alt chords are ESC-prefixed input for the shell.
        assert_eq!(
            classify_terminal_key("v", false, true, false, false),
            SendToShell
        );
        assert_eq!(
            classify_terminal_key("c", true, true, true, false),
            SendToShell
        );
    }

    #[test]
    fn a_paste_never_runs_itself_and_is_bracketed_only_when_asked_for() {
        // A multi-line paste becomes one edit made of the terminal's own Enter byte.
        assert_eq!(
            terminal_paste_bytes("cargo build\r\ncd ..\r\n", false),
            b"cargo build\rcd ..".to_vec()
        );
        // The trailing newline is dropped, so pasting a copied line never runs it.
        assert_eq!(terminal_paste_bytes("dir\n", false), b"dir".to_vec());
        assert_eq!(
            terminal_paste_bytes("dir\n", true),
            b"\x1b[200~dir\x1b[201~".to_vec()
        );
        // A line break on its own has nothing to paste.
        assert!(terminal_paste_bytes("\n", false).is_empty());
        assert!(terminal_paste_bytes("\n", true).is_empty());
        assert!(terminal_paste_bytes("", false).is_empty());
        // Bracketed, the shell receives the whole buffer between the markers.
        assert_eq!(
            terminal_paste_bytes("a\nb", true),
            b"\x1b[200~a\rb\x1b[201~".to_vec()
        );
    }

    #[test]
    fn menu_items_follow_what_the_panel_can_do_right_now() {
        let idle = terminal_menu_items(false, true);
        assert_eq!(idle.len(), 5);
        assert_eq!(idle[0].action, TerminalMenuAction::Copy);
        assert!(!idle[0].enabled, "nothing selected, nothing to copy");
        assert_eq!(idle[1].action, TerminalMenuAction::Paste);
        assert!(idle[1].enabled);
        assert_eq!(idle[2].action, TerminalMenuAction::OpenFolderHere);
        assert!(idle[2].enabled, "the folder is always worth opening");
        assert_eq!(idle[3].action, TerminalMenuAction::RestartShellHere);
        assert!(idle[3].enabled);
        assert_eq!(idle[4].action, TerminalMenuAction::Clear);

        let selected = terminal_menu_items(true, true);
        assert!(selected[0].enabled);

        // Without a live shell only "open this folder" survives.
        let dead = terminal_menu_items(false, false);
        assert!(!dead[0].enabled);
        assert!(!dead[1].enabled);
        assert!(dead[2].enabled);
        assert!(!dead[3].enabled);
        assert!(!dead[4].enabled);
    }

    #[test]
    fn menu_focus_wraps_and_skips_disabled_rows() {
        let items = terminal_menu_items(false, false);
        let mut menu = TerminalMenuState::new((10.0, 20.0));
        assert_eq!(menu.focused, None);
        // The first step down lands on the first enabled row: "open this folder".
        menu.move_focus(1, &items);
        assert_eq!(menu.focused, Some(2));
        assert_eq!(
            menu.focused_action(&items),
            Some(TerminalMenuAction::OpenFolderHere)
        );
        // It is the only enabled row, so it stays put in both directions.
        menu.move_focus(1, &items);
        assert_eq!(menu.focused, Some(2));
        menu.move_focus(-1, &items);
        assert_eq!(menu.focused, Some(2));
        // Stepping up from nothing also lands on the only enabled row.
        let mut wrap = TerminalMenuState::new((0.0, 0.0));
        wrap.move_focus(-1, &items);
        assert_eq!(wrap.focused, Some(2));

        // With every row enabled the highlight walks the whole list and wraps.
        let all = terminal_menu_items(true, true);
        let mut full = TerminalMenuState::new((0.0, 0.0));
        full.move_focus(1, &all);
        assert_eq!(full.focused, Some(0));
        full.move_focus(1, &all);
        assert_eq!(full.focused, Some(1));
        full.move_focus(-2, &all);
        assert_eq!(full.focused, Some(4));
        full.move_focus(1, &all);
        assert_eq!(full.focused, Some(0));
        assert_eq!(full.focused_action(&all), Some(TerminalMenuAction::Copy));
    }
}
