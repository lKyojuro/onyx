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
//! helpers below ([`group_row_runs`], [`TerminalPalette::for_theme`], [`run_colors`],
//! [`terminal_size_for_panel`], [`TerminalCellMetrics`], [`terminal_cell_at`],
//! [`terminal_snap_to_glyph`], [`terminal_selection_text`], [`terminal_painted_span`],
//! [`classify_terminal_key`], [`classify_terminal_selection_key`], [`terminal_menu_items`],
//! [`TerminalHeaderLayout`], [`split_run_at_column`], [`terminal_selection_slice_in`]) so it is
//! unit tested instead of clicked through.
//!
//! # The keyboard belongs to the shell
//!
//! The panel claims only the chords a Windows Terminal user expects it to: `Ctrl+Shift+C`
//! copies, `Ctrl+V` / `Ctrl+Shift+V` / `Shift+Insert` paste, `Ctrl+Shift+A` selects the screen
//! and `Ctrl+plus` / `Ctrl+minus` / `Ctrl+0` zoom. Everything else - `Ctrl+C` as `SIGINT`,
//! `Ctrl+A` as readline's line start, `Ctrl+D`, `Tab`, plain `Escape` - is the shell's.
//!
//! Beyond that table, three chords are the panel's own and none of them takes a key a shell
//! program needs. Handing the keyboard back to the file list moved off `Escape` onto
//! [`TERMINAL_RELEASE_FOCUS_SHORTCUT`] ([`is_terminal_release_focus_key`]), so `vim` can leave
//! insert mode and `less` can close its help. The other two read the selection and are
//! classified by [`classify_terminal_selection_key`] in front of the table above: with a
//! selection `Ctrl+C` copies it and `Escape` drops it, and without one both keys reach the
//! shell.
//!
//! # Columns, not characters
//!
//! A row holds one cell per *column*. A CJK glyph or an emoji is a wide cell plus a continuation
//! cell that carries no character of its own, so a run is painted `columns * cell_w` wide and
//! the continuation contributes neither text nor a column: that is what keeps an `ls` of emoji
//! file names column-true. Selection, hit-testing and copy work in the same column space and
//! snap to glyph boundaries ([`terminal_snap_to_glyph`], [`glyph_start_col`]), so half a wide
//! glyph is never selected, highlighted or copied.
//!
//! # Appearance
//!
//! Colours come from the Onyx theme rather than the fixed xterm table ([`TerminalPalette`]),
//! the cursor takes the shape `DECSCUSR` asked for, and both the font size (the `Ctrl+plus` /
//! `Ctrl+minus` / `Ctrl+0` zoom) and the row box follow the configured size through
//! [`TerminalCellMetrics`].
//!
//! # Selection, clipboard and the panel's own menu
//!
//! Text selection is a pair of grid cells ([`TerminalSelection`]) painted into the runs it
//! covers, so the grid keeps its one-element-per-line layout with grouped style runs. The rect
//! of a slice sits *inside* the run that owns those columns: above the run's own background, so
//! a selection stays visible on coloured output (`git diff`, `bat`), and below the run's text,
//! so the glyphs stay fully opaque. The columns a selection covers past the end of the written
//! text have no run to live in and are painted as a row-level rect. The pointer maps to a cell
//! through [`terminal_cell_at`], fed with the origin of cell `(0, 0)` that the painted rows
//! report every frame. Copy turns the cells into text with [`terminal_selection_text`] and
//! paste hands clipboard text to `onyx_terminal::encode_paste`, both decided here rather than in
//! the panel's paint code.
//!
//! Every press, move and release on the grid is *also* forwarded to the explorer's pointer
//! router (`terminal_pointer_press` / `terminal_pointer_move` / `terminal_pointer_release`),
//! which turns it into a mouse report while the program in the shell has asked for one
//! (`?1000`/`?1006`). The routing decision and the report encoding live there; the panel only
//! wires the events and keeps its selection gesture for a plain shell, so a click is a copy
//! gesture in `cmd.exe` and a click in `vim`.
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
use crate::components::{ClickHandler, FluentButtonProps, fluent_button};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_PILL, RADIUS_SM};
use gpui_kit::{
    AnyElement, ClickEvent, Context, Font, FontFallbacks, FontFeatures, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Role, ScrollEvent, SharedString, StatefulInteractiveElement,
    Styled, Window, anchored, deferred, div, point, prelude::FluentBuilder, px, rgb,
    transparent_black,
};
use onyx_config::{TerminalDock, TerminalFontFamily};
use onyx_terminal::grid::CellWidth;
use onyx_terminal::{Cell, Color, Cursor, CursorShape, Screen, TerminalSize, palette_color};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Font size of one grid cell at the default zoom level.
///
/// The live value is [`onyx_config::AppConfig::terminal_font_size`], which the panel's zoom
/// shortcuts rewrite; this constant is what the config field defaults to, so a fresh profile
/// paints exactly the size the panel always had.
pub const TERMINAL_FONT_SIZE: f32 = onyx_config::DEFAULT_TERMINAL_FONT_SIZE;
/// Line box of one grid row at the default font size. Rendering and measurement share it so
/// rows never drift.
pub const TERMINAL_LINE_HEIGHT: f32 = 16.0;
/// Ratio of the row box to the font size: `1.28`, the line box Cascadia Mono needs at the
/// default size. A zoom keeps the ratio, so a cell never clips the glyph it holds.
const TERMINAL_LINE_HEIGHT_RATIO: f32 = TERMINAL_LINE_HEIGHT / TERMINAL_FONT_SIZE;
/// Thickness of a `Bar` or `Underline` cursor, in pixels.
pub const TERMINAL_CURSOR_THICKNESS: f32 = 2.0;
/// Length of one cursor blink phase. Two phases make the classic ~1 Hz blink.
pub const TERMINAL_CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// Advance width assumed until the face has been measured, `0.6 em` of Cascadia Mono.
pub const TERMINAL_CELL_WIDTH_ESTIMATE: f32 = 7.5;
/// Height of the panel header chrome.
pub const TERMINAL_HEADER_HEIGHT: f32 = 34.0;
/// Panel width below which the header switches to its compact layout, the one that survives
/// [`onyx_config::MIN_TERMINAL_WIDTH`].
///
/// The full row carries the shell's name, the folder badge and four buttons; at 240 px that
/// adds up to more than the panel has, and the row's only shrinkable child (the badge) was
/// squeezed to nothing while the buttons clipped. Below this width the shell's name moves into
/// the icon's tooltip and the two shell commands move into the overflow menu, which leaves the
/// folder the room it needs to stay readable.
pub const TERMINAL_HEADER_COMPACT_WIDTH: f32 = 320.0;
/// Panel width below which the header drops the [`TERMINAL_PENDING_HINT_LABEL`] hint.
///
/// The hint is the first thing to go when the row runs out of room, because the folder badge -
/// the thing the user actually reads - is the only child that can shrink: below this width the
/// hint would take its space and the path would ellipsize to nothing. The budget is the row's
/// fixed chrome (20 px padding, the 14 px icon, up to 100 px of shell name, ~150 px of buttons
/// and 8 px between each of the eight children) plus a 140 px path and the ~150 px hint.
pub const TERMINAL_HEADER_HINT_WIDTH: f32 = 600.0;
/// The hint the header shows while a `cd` waits for the shell to be quiet.
pub const TERMINAL_PENDING_HINT_LABEL: &str = "waiting for the shell";
/// The chord that toggles the whole panel, spelled once so tooltips, key shortcuts and hints
/// cannot drift apart into the two different spellings the panel used to mix.
pub const TERMINAL_TOGGLE_SHORTCUT: &str = "Ctrl+`";
/// The chord that hands the keyboard back to the file list.
///
/// It used to be plain `Escape`, which meant the shell never saw one: `vim` stayed in insert
/// mode and `less` never closed its help. `Ctrl+Shift+Escape` is out of the way of every shell
/// program and of Windows Terminal's own chords.
pub const TERMINAL_RELEASE_FOCUS_SHORTCUT: &str = "Ctrl+Shift+Escape";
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

/// Width of one cell and of one row of the monospace grid, in pixels, at the zoom level the
/// grid paints with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalCellMetrics {
    /// Advance width of one narrow cell.
    pub cell_w: f32,
    /// Height of one grid row.
    pub cell_h: f32,
    /// Font size the grid shapes and paints with, in logical pixels.
    pub font_size: f32,
}

impl Default for TerminalCellMetrics {
    fn default() -> Self {
        Self::for_font_size(TERMINAL_FONT_SIZE)
    }
}

impl TerminalCellMetrics {
    /// Metrics for `font_size` before the face has been measured.
    ///
    /// The row box follows the font size (see [`terminal_line_height`]); the advance width
    /// stays the `0.6 em` estimate until [`TerminalCellMetrics::with_measured_advance`] hands
    /// in the shaped value.
    #[must_use]
    pub fn for_font_size(font_size: f32) -> Self {
        let font_size = sane_font_size(font_size);
        Self {
            cell_w: TERMINAL_CELL_WIDTH_ESTIMATE * font_size / TERMINAL_FONT_SIZE,
            cell_h: terminal_line_height(font_size),
            font_size,
        }
    }

    /// Metrics for a measured `M` advance width at `font_size`.
    ///
    /// The line box follows the font size instead of the font's own ascent + descent: the grid
    /// sets it explicitly, so taking the face's metrics would only desynchronize rows from the
    /// PTY's row count.
    #[must_use]
    pub fn with_measured_advance(advance_w: f32, font_size: f32) -> Self {
        let font_size = sane_font_size(font_size);
        let cell_w = if advance_w.is_finite() && advance_w >= 1.0 {
            advance_w
        } else {
            TERMINAL_CELL_WIDTH_ESTIMATE * font_size / TERMINAL_FONT_SIZE
        };
        Self {
            cell_w,
            cell_h: terminal_line_height(font_size),
            font_size,
        }
    }
}

/// A font size the grid can paint with: falls back to [`TERMINAL_FONT_SIZE`] for junk and for
/// values below one pixel.
fn sane_font_size(font_size: f32) -> f32 {
    if font_size.is_finite() && font_size >= 1.0 {
        font_size
    } else {
        TERMINAL_FONT_SIZE
    }
}

/// Height of one grid row for `font_size`, keeping the default row box's ratio to its glyph.
///
/// Rounded to whole pixels so a row never lands on a half pixel, where GPUI would smear the
/// box drawing characters `ls` and `mc` paint.
#[must_use]
pub fn terminal_line_height(font_size: f32) -> f32 {
    (sane_font_size(font_size) * TERMINAL_LINE_HEIGHT_RATIO).round()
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

/// Screen lines to scroll for a wheel delta in pixels, positive towards the live bottom.
///
/// The sign follows the *wheel*, not the pixel axis, and both sides it sits between already
/// agree on that: [`wheel_pixels`] reports a notch rolled downwards as a positive pixel count
/// (the same value the file pane adds to its downward-growing offset), and
/// [`Screen::scroll`] counts positive deltas as "towards the live bottom" while negative ones
/// walk back into history. So the pixel sign passes straight through - a wheel-down returns
/// `> 0` and a wheel-up `< 0`. Negating it here as well would flip the viewport against the
/// wheel, which is exactly the reported bug: wheeling down jumped into the past.
///
/// Sub-line jitter (a high-resolution touchpad tick) yields `0`, and the magnitude is clamped
/// so a clipped hit test cannot sweep the whole scrollback.
///
/// [`wheel_pixels`]: crate::components::smooth_scroll::wheel_pixels
/// [`Screen::scroll`]: onyx_terminal::Screen::scroll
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
    clamped as i32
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
    /// Grid columns the run covers, which is not its character count: a double-width glyph
    /// covers two columns, and its continuation cell covers none of its own.
    pub columns: u16,
}

/// Columns one cell occupies: `Narrow` 1, `Wide` 2, `Continuation` none.
///
/// The renderer multiplies columns by the cell width, so this is the only place the two have to
/// agree with [`onyx_terminal::grid::CellWidth`].
#[must_use]
pub fn cell_columns(cell: &Cell) -> u16 {
    match cell.width {
        CellWidth::Narrow => 1,
        CellWidth::Wide => 2,
        CellWidth::Continuation => 0,
    }
}

/// Groups one screen row into runs of identical style.
///
/// Runs count *columns*, not cells: the second column of a CJK or emoji glyph is a
/// `Continuation` cell with no character of its own, so it contributes no text and one column
/// that belongs to the wide glyph before it. A wide glyph therefore paints `2 * cell_w` and
/// everything after it stays aligned with the grid, which is what keeps `ls` column-true in a
/// folder of emoji file names.
///
/// Trailing spaces with the default background are dropped: they paint nothing, and a
/// full-width run of them would force a text element per row for no visible gain.
#[must_use]
pub fn group_row_runs(cells: &[Cell]) -> Vec<TerminalRun> {
    let mut runs: Vec<TerminalRun> = Vec::new();
    let mut pending: Option<(TerminalRunStyle, String, u16)> = None;

    for cell in painted_cells(cells) {
        if cell.is_continuation() {
            // The right half of the glyph the previous cell started. The wide cell before it
            // already counted both columns, so this one adds neither a column nor a character.
            continue;
        }
        let style = TerminalRunStyle::from_cell(cell);
        let columns = cell_columns(cell).max(1);
        let extends = pending
            .as_ref()
            .is_some_and(|(pending_style, _, _)| *pending_style == style);
        if extends {
            if let Some((_, text, count)) = pending.as_mut() {
                text.push(cell.ch);
                *count = count.saturating_add(columns);
            }
            continue;
        }
        if let Some((style, text, count)) = pending.replace((style, String::from(cell.ch), columns))
        {
            runs.push(TerminalRun {
                text: text.into(),
                style,
                columns: count,
            });
        }
    }
    if let Some((style, text, columns)) = pending {
        runs.push(TerminalRun {
            text: text.into(),
            style,
            columns,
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

/// One painted piece of a [`TerminalRun`]: the run's text, cut where a block cursor sits.
///
/// A run paints as one text element, which cannot show a block cursor: the cursor has to invert
/// exactly one cell of it. So the run is cut into at most three pieces - before the cursor cell,
/// the cursor cell itself, and after it - and only the middle one is painted with its
/// foreground and background swapped. Without a cursor on the run there is one piece and the
/// run paints exactly as it always did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRunPiece {
    /// Text of the piece, which is one character for a cursor piece.
    pub text: SharedString,
    /// Style of the cells the piece came from, before the cursor's inversion.
    pub style: TerminalRunStyle,
    /// Columns the piece covers, which is what the row's box arithmetic adds up.
    pub columns: u16,
    /// Whether this piece is the cell a block cursor sits on, and is painted inverted.
    pub cursor: bool,
}

/// Columns one character of run text covers: 2 for a wide glyph, 1 for anything else.
///
/// A continuation column carries no character of its own - [`group_row_runs`] never puts one in
/// a run's text - so it cannot occur here.
fn char_columns(ch: char) -> u16 {
    match onyx_terminal::grid::char_width(ch) {
        CellWidth::Wide => 2,
        _ => 1,
    }
}

/// Cuts `run` into pieces so the cell under a block cursor can be painted inverted.
///
/// `run_start` is the run's first grid column and `cursor` the column the block cursor sits on,
/// if it sits on this row at all. A cursor that is outside the run leaves it whole - one piece,
/// painted exactly as before - and a cursor on the second column of a wide glyph inverts that
/// glyph rather than half a cell.
///
/// The pieces always add up to `run.columns`: the caller lays the row out by adding them, so a
/// split that would not add up is dropped and the run painted whole.
#[must_use]
pub fn split_run_at_column(
    run: &TerminalRun,
    run_start: u16,
    cursor: Option<u16>,
) -> Vec<TerminalRunPiece> {
    let whole = |run: &TerminalRun| {
        vec![TerminalRunPiece {
            text: run.text.clone(),
            style: run.style,
            columns: run.columns,
            cursor: false,
        }]
    };
    let Some(cursor) = cursor.filter(|column| *column >= run_start) else {
        return whole(run);
    };

    let mut before = String::new();
    let mut before_columns: u16 = 0;
    let mut cursor_text = String::new();
    let mut cursor_columns: u16 = 0;
    let mut after = String::new();
    let mut after_columns: u16 = 0;
    let mut columns: u16 = 0;
    for ch in run.text.chars() {
        let width = char_columns(ch);
        let start = run_start.saturating_add(columns);
        if cursor_text.is_empty() && cursor < start.saturating_add(width) {
            cursor_text.push(ch);
            cursor_columns = width;
        } else if cursor_text.is_empty() {
            before.push(ch);
            before_columns = before_columns.saturating_add(width);
        } else {
            after.push(ch);
            after_columns = after_columns.saturating_add(width);
        }
        columns = columns.saturating_add(width);
    }
    if cursor_text.is_empty()
        || cursor_columns
            .saturating_add(before_columns)
            .saturating_add(after_columns)
            != run.columns
    {
        return whole(run);
    }

    let mut pieces = Vec::with_capacity(3);
    if !before.is_empty() {
        pieces.push(TerminalRunPiece {
            text: before.into(),
            style: run.style,
            columns: before_columns,
            cursor: false,
        });
    }
    pieces.push(TerminalRunPiece {
        text: cursor_text.into(),
        style: run.style,
        columns: cursor_columns,
        cursor: true,
    });
    if !after.is_empty() {
        pieces.push(TerminalRunPiece {
            text: after.into(),
            style: run.style,
            columns: after_columns,
            cursor: false,
        });
    }
    pieces
}

/// The slice of `[first, last)` that a run covering `run_columns` columns from `run_start`
/// covers, in columns relative to that run.
///
/// A selection is one rect per run, painted inside the run so it lands above the run's own
/// background and below its text. `None` means the run is not selected at all.
#[must_use]
pub fn terminal_selection_slice_in(
    run_start: u16,
    run_columns: u16,
    selection: Option<(u16, u16)>,
) -> Option<(u16, u16)> {
    let (first, last) = selection?;
    let run_end = run_start.saturating_add(run_columns);
    let start = first.max(run_start);
    let end = last.min(run_end);
    if start >= end {
        return None;
    }
    Some((start - run_start, end - run_start))
}

/// Number of ANSI colours derived from the Onyx theme. Indices `16..=255` keep the xterm cube
/// from [`palette_color`], so 256-colour output looks the same in every theme.
pub const TERMINAL_ANSI_BASE_LEN: usize = 16;
/// How far the twelve colour slots lean from the conventional ANSI hue towards the theme's own
/// semantic colour of that meaning: enough for the panel to look like Onyx, not enough to stop
/// `ESC[34m` being blue.
const TERMINAL_PALETTE_TINT: f32 = 0.35;
/// Angle of the colour wheel, as a fraction of it, within which that lean applies at all.
const TERMINAL_PALETTE_TINT_REACH: f32 = 0.25;

/// Grid colours for one Onyx theme: the default foreground and background plus the 16 base
/// ANSI entries.
///
/// The panel used to paint the fixed xterm table, which is wrong in two ways: `ESC[33m` came out
/// as a bright yellow that is illegible on the light theme, and none of the sixteen had anything
/// to do with the Onyx palette. [`TerminalPalette::for_theme`] derives them instead:
///
/// - Slots `0`, `7`, `8` and `15` are a grey ramp between the theme's background and its text
///   colour, ordered black → bright black → white → bright white. On a light theme the same
///   four steps come out as dark greys, because a near-white `white` on a pale surface is
///   unreadable and the xterm table has no answer for it.
/// - Slots `1..=6` and `9..=14` keep the conventional hue wheel (red, green, yellow, blue,
///   magenta, cyan) and lean each hue towards the theme's semantic colour of the same meaning -
///   `danger` for red and magenta, `success` for green, `warning` for yellow, the accent for
///   blue and cyan. Each slot's *relative luminance* is then fixed per theme mode instead of
///   its HSL lightness, because the hue wheel is not equally bright: a green at 40% lightness is
///   twice as luminous as a blue at 40%. That is what makes all twelve equally readable, and
///   what `bold` moves to the bright half of.
/// - The default foreground and background are the theme's text and code colours, so unstyled
///   output matches the rest of the panel in every palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalPalette {
    /// Default foreground, painted for [`Color::Default`] in a cell.
    pub default_fg: Hsla,
    /// Default background, the colour of the grid cell itself.
    pub default_bg: Hsla,
    /// The 16 base ANSI entries as RGB.
    base: [(u8, u8, u8); TERMINAL_ANSI_BASE_LEN],
}

impl TerminalPalette {
    /// Derives the palette from `theme`; see the type documentation for the rules.
    #[must_use]
    pub fn for_theme(theme: OnyxTheme) -> Self {
        let default_fg = theme.text_primary();
        let default_bg = theme.bg_code();
        let bg = rgb8_of(default_bg);
        let fg = rgb8_of(default_fg);
        // A grey `t` of the way from the background towards the text colour.
        let grey = |t: f32| mix_rgb(bg, fg, t);
        // Distance from the background towards the text colour, black first and bright white
        // last. On a pale theme the same four steps come out as dark greys, which is what keeps
        // `black` and `white` readable instead of painting near-white on near-white.
        let (black, bright_black, white, bright_white) = if theme.dark_mode {
            (0.36, 0.52, 0.78, 1.0)
        } else {
            (1.0, 0.70, 0.60, 0.52)
        };
        // The conventional hue wheel (red, green, yellow, blue, magenta, cyan), each leaned
        // towards the theme's own semantic colour of that meaning. The lean is a blend rather
        // than a copy: a user with a red accent must still get a blue `ESC[34m`, or half the
        // coloured output in a shell would come out the same colour.
        let accent = rgb_hue(rgb8_of(theme.accent_color()));
        let danger = rgb_hue(rgb8_of(theme.danger()));
        let hues = [
            tint_hue(0.00, danger),
            tint_hue(0.33, rgb_hue(rgb8_of(theme.success()))),
            tint_hue(0.16, rgb_hue(rgb8_of(theme.warning()))),
            tint_hue(0.64, accent),
            tint_hue(0.85, danger),
            tint_hue(0.50, accent),
        ];
        // Saturation and *relative luminance* per half, not HSL lightness: the hue wheel is not
        // equally bright - a green at 40% lightness is twice as luminous as a blue at 40% - and
        // only a luminance target keeps all twelve colour slots equally readable.
        let (normal, bright) = if theme.dark_mode {
            ((0.62, 0.30), (0.80, 0.50))
        } else {
            ((0.64, 0.21), (0.80, 0.10))
        };
        let mut base = [(0u8, 0u8, 0u8); TERMINAL_ANSI_BASE_LEN];
        base[0] = grey(black);
        base[7] = grey(white);
        base[8] = grey(bright_black);
        base[15] = grey(bright_white);
        for (slot, hue) in hues.iter().enumerate() {
            // Slots 1-6 are the normal half, 9-14 the bright half of the same hue wheel.
            if let Some(index) = slot.checked_add(1) {
                base[index] = hue_at_luminance(*hue, normal.0, normal.1);
            }
            if let Some(index) = slot.checked_add(9) {
                base[index] = hue_at_luminance(*hue, bright.0, bright.1);
            }
        }
        separate_collisions(&mut base);
        Self {
            default_fg,
            default_bg,
            base,
        }
    }

    /// Any of the 256 ANSI indices: `0..=15` from the theme, the rest from the xterm cube.
    #[must_use]
    pub fn color(&self, index: u8) -> (u8, u8, u8) {
        match self.base.get(usize::from(index)) {
            Some(color) => *color,
            None => palette_color(index),
        }
    }

    /// Resolves a cell colour, falling back to `default` for [`Color::Default`].
    #[must_use]
    pub fn resolve(&self, color: Color, default: Hsla) -> Hsla {
        match color {
            Color::Default => default,
            Color::Indexed(index) => rgb_from(self.color(index)),
            Color::Rgb(r, g, b) => rgb_from((r, g, b)),
        }
    }
}

fn rgb_from((r, g, b): (u8, u8, u8)) -> Hsla {
    rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into()
}

/// One of the theme's colours as 8-bit RGB, which is the space the palette maths works in.
fn rgb8_of(color: Hsla) -> (u8, u8, u8) {
    let rgba = color.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    (channel(rgba.r), channel(rgba.g), channel(rgba.b))
}

/// `from` blended `t` of the way towards `to`, per channel.
fn mix_rgb(from: (u8, u8, u8), to: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| {
        (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (
        blend(from.0, to.0),
        blend(from.1, to.1),
        blend(from.2, to.2),
    )
}

/// Relative luminance of an 8-bit RGB colour, on the WCAG scale where black is `0.0` and white
/// is `1.0`.
fn relative_luminance((r, g, b): (u8, u8, u8)) -> f32 {
    let channel = |value: u8| {
        let value = f32::from(value) / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// A colour of `hue` and `saturation` at a target relative luminance.
///
/// The lightness that lands on the target is binary-searched: luminance rises monotonically
/// with lightness, so eighteen halvings are exact to a fraction of a percent and the palette
/// stays deterministic (no sampling, no randomness).
fn hue_at_luminance(hue: f32, saturation: f32, target: f32) -> (u8, u8, u8) {
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..18 {
        let mid = (low + high) / 2.0;
        if relative_luminance(hsl_rgb(hue, saturation, mid)) < target {
            low = mid;
        } else {
            high = mid;
        }
    }
    hsl_rgb(hue, saturation, (low + high) / 2.0)
}

/// Leans the conventional ANSI hue `conventional` towards `theme_hue`.
///
/// The lean fades out with the distance between the two: an accent that happens to sit where
/// the slot already is (a cyan accent for `blue`) tints the palette recognisably, while an
/// accent of a different colour altogether is ignored instead of repainting `blue` orange.
fn tint_hue(conventional: f32, theme_hue: f32) -> f32 {
    let mut delta = (theme_hue - conventional).rem_euclid(1.0);
    if delta > 0.5 {
        delta -= 1.0;
    }
    let closeness = 1.0 - (delta.abs() / TERMINAL_PALETTE_TINT_REACH).min(1.0);
    (conventional + delta * TERMINAL_PALETTE_TINT * closeness).rem_euclid(1.0)
}

/// Hue of an RGB colour as a fraction of the colour wheel, `0.0..1.0`.
fn rgb_hue((r, g, b): (u8, u8, u8)) -> f32 {
    let (r, g, b) = (
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    if chroma <= f32::EPSILON {
        return 0.0;
    }
    let hue = if max == r {
        ((g - b) / chroma).rem_euclid(6.0)
    } else if max == g {
        (b - r) / chroma + 2.0
    } else {
        (r - g) / chroma + 4.0
    };
    (hue / 6.0).rem_euclid(1.0)
}

/// HSL to RGB for the palette maths; `h` is a fraction of the wheel, `s` and `l` are `0..=1`.
fn hsl_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let second = chroma * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let base = match (h * 6.0) as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let m = l - chroma / 2.0;
    let channel = |value: f32| ((value + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (channel(base.0), channel(base.1), channel(base.2))
}

/// Nudges base entries apart until all sixteen are distinct.
///
/// A theme whose accent, `success` and `warning` hues coincide (a monochrome custom theme, say)
/// would otherwise collapse several slots onto one colour, and two `ls` file kinds would become
/// indistinguishable. The nudge only moves lightness by a few percent, so the colour keeps its
/// meaning.
fn separate_collisions(base: &mut [(u8, u8, u8); TERMINAL_ANSI_BASE_LEN]) {
    for index in 1..base.len() {
        let mut attempt: u32 = 0;
        while base[..index].contains(&base[index]) && attempt < 12 {
            attempt += 1;
            let step = u8::try_from(attempt).map_or(12, |value| value.saturating_mul(6));
            let (r, g, b) = base[index];
            // Away from mid grey, so the nudge makes the entry more readable, never flatter.
            base[index] = if u16::from(r) + u16::from(g) + u16::from(b) > 3 * 128 {
                (
                    r.saturating_sub(step),
                    g.saturating_sub(step),
                    b.saturating_sub(step),
                )
            } else {
                (
                    r.saturating_add(step),
                    g.saturating_add(step),
                    b.saturating_add(step),
                )
            };
        }
    }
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
pub fn run_colors(style: TerminalRunStyle, palette: TerminalPalette) -> (Hsla, Hsla) {
    let fg_color = if style.bold {
        brightened(style.fg)
    } else {
        style.fg
    };
    let fg = palette.resolve(fg_color, palette.default_fg);
    let bg = palette.resolve(style.bg, palette.default_bg);
    let (fg, bg) = if style.inverse { (bg, fg) } else { (fg, bg) };
    let fg = if style.dim { fg.opacity(0.65) } else { fg };
    (fg, bg)
}

/// Whether a run paints a background of its own.
fn run_paints_background(style: TerminalRunStyle) -> bool {
    style.bg != Color::Default || style.inverse
}

/// Foreground, background and "paints a background" for one painted piece of a run.
///
/// A piece under a block cursor is *inverted*: the resolved foreground and background swap, and
/// the cell always paints that background, so the block is a solid pair of the run's own colours
/// with the glyph still readable inside it. The previous implementation laid a 55%-opacity block
/// over the character, which dimmed exactly the glyph the user was looking at.
#[must_use]
pub fn piece_colors(piece: &TerminalRunPiece, palette: TerminalPalette) -> (Hsla, Hsla, bool) {
    let (fg, bg) = run_colors(piece.style, palette);
    if piece.cursor {
        (bg, fg, true)
    } else {
        (fg, bg, run_paints_background(piece.style))
    }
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
///
/// A continuation column reports the blank it stores, so callers that read text walk glyphs with
/// [`glyph_start_col`] instead.
fn char_in_row(cells: &[Cell], col: u16) -> char {
    cells.get(usize::from(col)).map_or(' ', |cell| cell.ch)
}

/// First column of the glyph covering `col`.
///
/// A wide glyph is stored as two cells, and its second one carries no character, so a position
/// inside it has to be pulled back to the column the glyph starts at before anything reads the
/// character, the style, or the selection text. A narrow column is its own start.
#[must_use]
pub fn glyph_start_col(cells: &[Cell], col: u16) -> u16 {
    let mut col = col;
    while col > 0
        && cells
            .get(usize::from(col))
            .is_some_and(Cell::is_continuation)
    {
        col -= 1;
    }
    col
}

/// Last column of the glyph covering `col`; the second column of a wide glyph, or `col` itself.
#[must_use]
pub fn glyph_end_col(cells: &[Cell], col: u16) -> u16 {
    cells.get(usize::from(col)).map_or(col, |cell| {
        col.saturating_add(cell_columns(cell).saturating_sub(1))
    })
}

/// `end`, an exclusive column bound, pushed past any continuation columns it stops on.
///
/// Selection spans and copy ranges are column ranges, and a wide glyph's second column is not a
/// glyph of its own: half of it would highlight without copying, or copy without highlighting.
fn glyph_span_end(cells: &[Cell], end: u16, cols: u16) -> u16 {
    let mut end = end;
    while end < cols
        && cells
            .get(usize::from(end))
            .is_some_and(Cell::is_continuation)
    {
        end += 1;
    }
    end
}

/// The columns a selection paints in `row`, widened so a wide glyph is never half selected.
///
/// `first` is pulled back to the first column of the glyph it lands in and `last` (exclusive)
/// is pushed past that glyph's continuation column, so the highlighted rectangle covers exactly
/// the characters [`terminal_selection_text`] copies.
#[must_use]
pub fn terminal_painted_span(
    cells: &[Cell],
    selection: TerminalSelection,
    row: u16,
    cols: u16,
) -> Option<(u16, u16)> {
    let (first, last) = selection.span_in_row(row, cols)?;
    let first = glyph_start_col(cells, first);
    Some((first, glyph_span_end(cells, last, cols)))
}

/// `pos` pulled back onto the first column of the glyph it landed on.
///
/// Hit-testing maps a pointer position to a column, and a click on the right half of a CJK
/// glyph or an emoji lands on its continuation column. Selections, word lookups and the copy
/// path all start on the glyph's own column, so clicking either half behaves the same.
#[must_use]
pub fn terminal_snap_to_glyph(cells: &[Cell], pos: TerminalCellPos) -> TerminalCellPos {
    TerminalCellPos::new(pos.row, glyph_start_col(cells, pos.col))
}

/// The glyph covering `col` is a word character; a continuation column asks about its own glyph.
fn is_word_col(cells: &[Cell], col: u16) -> bool {
    is_word_char(char_in_row(cells, glyph_start_col(cells, col)))
}

/// The word under `pos`, or the blank run when the cell is empty.
///
/// A "word" is a maximal run of non-blank characters, so paths and URLs come out whole; the
/// run is clamped to the row, never wrapping into the next line. Both ends land on glyph
/// boundaries, so double-clicking either half of a CJK character or an emoji selects the whole
/// glyph rather than half of it.
#[must_use]
pub fn terminal_word_at(cells: &[Cell], pos: TerminalCellPos) -> TerminalSelection {
    let start = glyph_start_col(cells, pos.col);
    let word = is_word_col(cells, start);
    let mut first = start;
    while first > 0 {
        let previous = glyph_start_col(cells, first - 1);
        if is_word_col(cells, previous) != word {
            break;
        }
        first = previous;
    }
    let mut last = glyph_end_col(cells, start);
    let end = u16::try_from(cells.len()).unwrap_or(u16::MAX);
    while last + 1 < end && is_word_col(cells, last + 1) == word {
        last = glyph_end_col(cells, last + 1);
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
///
/// A continuation column contributes no character: it is the second half of the wide glyph to
/// its left, which the clipboard receives once, with nothing inserted after it.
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
        // A range that starts or ends inside a wide glyph copies the whole glyph: half of one
        // is not text anyone meant to select.
        let first = glyph_start_col(cells, first);
        let last = glyph_span_end(cells, last, cols);
        let mut line = String::with_capacity(usize::from(last.saturating_sub(first)));
        for col in first..last {
            match cells.get(usize::from(col)) {
                Some(cell) if cell.is_continuation() => {}
                Some(cell) => line.push(cell.ch),
                None => line.push(' '),
            }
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
    /// Copy the selected cells to the clipboard (`Ctrl+Shift+C`, and `Ctrl+C` while something
    /// is selected - see [`classify_terminal_selection_key`]).
    Copy,
    /// Paste the clipboard into the shell (`Ctrl+V`, `Ctrl+Shift+V`, `Shift+Insert`).
    Paste,
    /// Select the visible screen (`Ctrl+Shift+A`).
    SelectAll,
    /// Drop the selection instead of sending the key on (`Escape` while something is
    /// selected - see [`classify_terminal_selection_key`]).
    ClearSelection,
    /// One zoom step up (`Ctrl+=`, `Ctrl++`, `Ctrl+plus`).
    ZoomIn,
    /// One zoom step down (`Ctrl+-`, `Ctrl+minus`).
    ZoomOut,
    /// Back to the default font size (`Ctrl+0`).
    ZoomReset,
    /// Everything else: the keystroke belongs to the shell, including `Ctrl+C` (SIGINT),
    /// `Ctrl+A` (readline's line start) and plain `Escape`.
    SendToShell,
}

/// The action a keystroke maps to inside the terminal panel, for every chord that means the
/// same thing whether or not the grid has a selection.
///
/// The chords that do depend on a selection are not in this table: `Escape` and `Ctrl+C` are
/// classified by [`classify_terminal_selection_key`], which the panel asks first, and which
/// hands them back here (where they fall through to [`TerminalKeyAction::SendToShell`]) when
/// nothing is selected.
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
    if alt {
        // Alt chords are ESC-prefixed input for the shell (or Onyx shortcuts), never these.
        return TerminalKeyAction::SendToShell;
    }
    match key.as_str() {
        "c" if ctrl && shift => TerminalKeyAction::Copy,
        "v" if ctrl => TerminalKeyAction::Paste,
        "insert" if shift && !ctrl => TerminalKeyAction::Paste,
        // Plain `Ctrl+A` is readline's line start, so selecting the screen needs Shift - the
        // same split Windows Terminal makes.
        "a" if ctrl && shift => TerminalKeyAction::SelectAll,
        // Zoom, the way Windows Terminal spells it: the plus may arrive as the shifted equals
        // key, as a `+` character, or as the numeric keypad's own `add` key.
        "=" | "+" | "plus" | "add" if ctrl => TerminalKeyAction::ZoomIn,
        "-" | "minus" | "subtract" if ctrl => TerminalKeyAction::ZoomOut,
        "0" if ctrl && !shift => TerminalKeyAction::ZoomReset,
        _ => TerminalKeyAction::SendToShell,
    }
}

/// The action of a keystroke that only means something while the grid has a selection.
///
/// Two chords follow the selection, the way they do in Windows Terminal:
///
/// - `Ctrl+C` copies the selected cells when there are any, and is `SIGINT` (`^C` to the shell)
///   when there are not. The panel used to require `Ctrl+Shift+C` and always send `^C` for the
///   plain chord, so the copy shortcut every other Windows application honours did nothing.
/// - `Escape` drops the selection when there is one, and otherwise belongs to the shell - it is
///   the one key `vim` needs to leave insert mode and `less` to close its help. The panel used
///   to swallow every `Escape` and hand the keyboard back to the file list, so a shell program
///   never saw one; [`TERMINAL_RELEASE_FOCUS_SHORTCUT`] does that now.
///
/// `None` means the chord is not the selection's: the caller then asks
/// [`classify_terminal_key`], which owns every chord whose meaning does not change with the
/// selection. Only [`TerminalKeyAction::Copy`] and [`TerminalKeyAction::ClearSelection`] can come
/// out of this function.
#[must_use]
pub fn classify_terminal_selection_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    character_input: bool,
    has_selection: bool,
) -> Option<TerminalKeyAction> {
    if !has_selection || character_input || alt {
        // Nothing selected, nothing to drop or copy; and a character the layout produced
        // (AltGr) is text even when something is selected.
        return None;
    }
    match key.to_ascii_lowercase().as_str() {
        // `Ctrl+Escape` and `Shift+Escape` are the shell's; only the bare key drops a selection.
        "escape" if !ctrl && !shift => Some(TerminalKeyAction::ClearSelection),
        // `Ctrl+Shift+C` is in the other table: it copies with or without a selection.
        "c" if ctrl && !shift => Some(TerminalKeyAction::Copy),
        _ => None,
    }
}

/// Whether this keystroke hands the keyboard back to the file list
/// ([`TERMINAL_RELEASE_FOCUS_SHORTCUT`]).
#[must_use]
pub fn is_terminal_release_focus_key(
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    character_input: bool,
) -> bool {
    !character_input && ctrl && !alt && shift && key.eq_ignore_ascii_case("escape")
}

/// [`TERMINAL_TOGGLE_SHORTCUT`] as running text, for hints and descriptions: the chord in
/// parentheses, ready to follow the sentence it belongs to.
#[must_use]
pub fn terminal_toggle_shortcut_hint() -> String {
    format!("({TERMINAL_TOGGLE_SHORTCUT})")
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

/// The grid's font at the configured family.
///
/// The other face is always the fallback, so a machine without Cascadia Mono (or without
/// Consolas) still gets a monospace grid instead of a proportional one. Programming ligatures
/// are switched off on purpose: a terminal must paint exactly the characters the shell wrote, and
/// `->` turning into an arrow glyph breaks column alignment in a grid measured per character.
pub(crate) fn terminal_font(family: TerminalFontFamily) -> Font {
    Font {
        family: SharedString::from(family.family()),
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            family.fallback().to_string(),
        ])),
        features: FontFeatures(Arc::new(vec![
            (String::from("calt"), 0),
            (String::from("liga"), 0),
        ])),
        ..Font::default()
    }
}

/// What the panel header shows at the width it has.
///
/// The header row holds the shell's name, the folder badge and up to four buttons, and only the
/// badge can give way: the buttons are `flex_shrink_0` and the panel clips its overflow, so at
/// [`onyx_config::MIN_TERMINAL_WIDTH`] the buttons were cut off and the folder - squeezed to
/// nothing - disappeared. The compact layout gives the folder the row instead: the shell's name
/// survives as the icon's tooltip and the two shell commands move into the overflow menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalHeaderLayout {
    /// Whether the shell's name is spelled out next to the icon; without it the icon carries
    /// the name in its tooltip.
    pub shell_label: bool,
    /// Whether `Clear` and `Restart` live in the overflow menu rather than in the row.
    pub collapsed_actions: bool,
    /// Whether the row has room for the [`TERMINAL_PENDING_HINT_LABEL`] hint next to the folder
    /// badge. It is dropped long before the folder, and the close button is never dropped.
    pub pending_hint: bool,
}

impl TerminalHeaderLayout {
    /// The layout for a panel `panel_w` pixels wide.
    #[must_use]
    pub fn for_width(panel_w: f32) -> Self {
        // Every comparison against a NaN width is false, so this spelling keeps junk widths on
        // the narrow layouts instead of handing them the full row.
        let wide_enough = |threshold: f32| panel_w >= threshold;
        let compact = !wide_enough(TERMINAL_HEADER_COMPACT_WIDTH);
        Self {
            shell_label: !compact,
            collapsed_actions: compact,
            pending_hint: wide_enough(TERMINAL_HEADER_HINT_WIDTH),
        }
    }
}

/// The folder badge's tooltip.
///
/// A shell with the prompt hook (`PowerShell`) reports the folder it runs in, so the badge can
/// state it: the tooltip is nothing but the path it could not show. `cmd.exe` reports nothing,
/// and there the badge shows the last folder Onyx *sent* the shell to - which is a different
/// claim, so the tooltip has to spell it out instead of presenting a hope as a fact.
#[must_use]
pub fn terminal_folder_tooltip(cwd: &str, shell_reports_folder: bool) -> String {
    if shell_reports_folder {
        cwd.to_string()
    } else {
        format!("Last folder Onyx sent the shell to: {cwd}")
    }
}

/// The "waiting for the shell" hint's tooltip: which folder is queued, and what it waits for.
///
/// A queued `cd` lands only once the shell has printed nothing for the idle window and the panel
/// has lost the keyboard ([`OnyxExplorer::try_apply_terminal_cwd`]), so on a chatty shell it can
/// wait a long time; without this the header would keep showing the old folder as if nothing
/// were pending.
#[must_use]
pub fn terminal_pending_hint_tooltip(pending: &str) -> String {
    format!(
        "Queued folder: {pending}. Onyx types the cd once the shell has been quiet and the panel is not focused."
    )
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
        .aria_description(format!(
            "Embedded shell for the active folder. {TERMINAL_RELEASE_FOCUS_SHORTCUT} returns to the file list; Escape is sent to the shell, and clears a selection first."
        ))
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
            // The panel's listener runs during the bubble phase of the focused node, before the
            // explorer root's handler, so the chords decided here never reach the file panes.
            //
            // `Ctrl+Shift+Escape` hands the keyboard back to the file list, `Escape` drops a
            // selection when there is one, and `Ctrl+C` copies one instead of signalling the
            // shell. Everything else - plain `Escape` and `Ctrl+C` included, which is what `vim`
            // and `less` live on - is delegated, so the shell's own chords are untouched.
            //
            // An open context menu keeps the keyboard for itself, so a click-opened menu does
            // not lose its `Escape` and arrow keys to this.
            let modifiers = &ev.keystroke.modifiers;
            let key = ev.keystroke.key.as_str();
            let character_input = ev.prefer_character_input;
            if explorer.terminal_menu.is_none() {
                if is_terminal_release_focus_key(
                    key,
                    modifiers.control,
                    modifiers.alt,
                    modifiers.shift,
                    character_input,
                ) {
                    explorer.release_terminal_focus(window, cx);
                    cx.stop_propagation();
                    return;
                }
                let action = classify_terminal_selection_key(
                    key,
                    modifiers.control,
                    modifiers.alt,
                    modifiers.shift,
                    character_input,
                    explorer.terminal_selection.is_some(),
                );
                match action {
                    Some(TerminalKeyAction::Copy) => {
                        explorer.copy_terminal_selection(cx);
                        cx.stop_propagation();
                        return;
                    }
                    Some(TerminalKeyAction::ClearSelection) => {
                        explorer.clear_terminal_selection(cx);
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            explorer.handle_terminal_key_down(ev, window, cx);
        }))
        .child(render_terminal_header(explorer, theme, cx))
        .child(body);

    if explorer.terminal_rows_cache.exited {
        panel = panel.child(render_terminal_exit_footer(theme));
    }

    Some(panel.into_any_element())
}

/// The panel header: the shell's name, the folder it runs in, and the panel's own buttons.
///
/// At [`TERMINAL_HEADER_COMPACT_WIDTH`] the row runs out of room (see
/// [`TerminalHeaderLayout`]): the name moves into the icon's tooltip, the folder keeps a
/// head-ellipsized path - the leaf is the part worth reading - with the whole path in a
/// tooltip, and `Clear` and `Restart` move into the overflow menu. That menu is the panel's own
/// context menu, which already carries both commands and is mounted above the dock by the
/// explorer root, so a squeezed dock cannot clip it.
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
    let layout = TerminalHeaderLayout::for_width(explorer.terminal_panel_box().0);
    let has_shell = explorer.terminal.is_some();

    // The icon stands for the panel. In the compact layout it is also the only place the
    // shell's name survives, so it carries the name in a tooltip there.
    let icon = div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(render_glyph(
            OnyxGlyph::Terminal,
            px(14.0),
            theme.text_secondary(),
        ));
    let icon = if layout.shell_label {
        icon.into_any_element()
    } else {
        // Without the label the icon is the only thing naming the shell, so it says the name to
        // a screen reader as well as in its tooltip.
        with_tooltip(
            icon.id("onyx-terminal-shell-icon").aria_label(shell_label),
            shell_label,
            None,
            theme,
        )
        .into_any_element()
    };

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
        .child(icon);

    if layout.shell_label {
        header = header.child(
            div()
                .flex_shrink_0()
                .text_size(FONT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(shell_label),
        );
    }

    // The folder the shell runs in. It is the row's only shrinkable child, so it is also the
    // one that gives way: it head-ellipsizes instead of pushing the buttons out of the panel,
    // and its tooltip holds the path the row could not show. Whether that path is a fact or a
    // hope depends on the shell: see [`terminal_folder_tooltip`].
    let folder_tooltip = terminal_folder_tooltip(&cwd, explorer.terminal_shell_reports_folder());
    header = header.child(with_tooltip(
        div()
            .id("onyx-terminal-cwd")
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .rounded(RADIUS_SM)
            .px(px(6.0))
            .py(px(2.0))
            .bg(theme.bg_badge())
            .text_size(FONT_XS)
            .text_color(theme.text_muted())
            .child(cwd),
        folder_tooltip,
        None,
        theme,
    ));

    // A queued `cd` - follow-the-folder with a busy shell - is otherwise invisible: the badge
    // keeps showing the folder the shell sits in and nothing says a move is waiting. The hint
    // is read straight off the queue every frame, so it clears itself when the `cd` is typed
    // or the queue is dropped; it gives way to the folder before the folder gives way to the
    // buttons (`TerminalHeaderLayout::pending_hint`).
    let pending = explorer
        .terminal_pending_folder()
        .filter(|_| layout.pending_hint);
    if let Some(pending) = pending {
        header = header.child(render_terminal_pending_hint(pending, theme));
    }

    if explorer.terminal_rows_cache.scroll_offset > 0 {
        header = header.child(render_terminal_action_chip(
            "terminal-scroll-bottom",
            "Latest",
            "Scroll to the latest terminal output",
            "Jump to the latest output",
            theme,
            Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.scroll_terminal_to_bottom(cx);
            })),
        ));
    }

    if has_shell && !layout.collapsed_actions {
        header = header.child(render_terminal_action_chip(
            "terminal-clear",
            "Clear",
            "Clear the terminal screen",
            "Clear the screen",
            theme,
            Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.clear_terminal_screen(cx);
            })),
        ));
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

    if has_shell && layout.collapsed_actions {
        header = header.child(with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "terminal-more-btn".into(),
                    glyph: Some(OnyxGlyph::ChevronDown),
                    label: None,
                    active: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, ev: &ClickEvent, _, cx| {
                    // The panel's menu opens where the user clicked - the same anchor the
                    // right-click uses - so it never lands under the pointer.
                    let position = ev.position();
                    explorer.terminal_menu = Some(TerminalMenuState::new((
                        f32::from(position.x),
                        f32::from(position.y),
                    )));
                    cx.notify();
                }),
            )
            .aria_label("More terminal actions: clear the screen and restart the shell"),
            "Clear and restart the shell",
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
            .aria_keyshortcuts(TERMINAL_TOGGLE_SHORTCUT),
            "Close terminal",
            Some(TERMINAL_TOGGLE_SHORTCUT),
            theme,
        ))
        .into_any_element()
}

/// A header pill that runs an action when it is clicked, and is announced as a button.
///
/// `fluent_chip`'s interactive form carries `aria_toggled`, which tells a screen reader these
/// pills are on/off switches. `Latest`, `Clear` and the overflow are push buttons, so they are
/// built here with the look of a chip but the role of a button and no toggle state.
fn render_terminal_action_chip(
    id: &'static str,
    label: &'static str,
    aria_label: &'static str,
    tooltip: &'static str,
    theme: OnyxTheme,
    on_click: ClickHandler,
) -> AnyElement {
    let chip = div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria_label)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(px(22.0))
        .px(px(9.0))
        .rounded(RADIUS_PILL)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_badge())
        .text_size(FONT_XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_secondary())
        .cursor_pointer()
        .hover(move |style| style.bg(theme.bg_hover()).text_color(theme.text_primary()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(label);
    with_tooltip(chip, tooltip, None, theme).into_any_element()
}

/// The "waiting for the shell" hint next to the folder badge.
///
/// A read-only pill, not a button: there is nothing to press about a queued `cd`. It is dimmed
/// against the badge it sits beside so it reads as a footnote to the folder, and its tooltip
/// names the queued folder and says what the queue is waiting for
/// ([`terminal_pending_hint_tooltip`]).
fn render_terminal_pending_hint(pending: &Path, theme: OnyxTheme) -> AnyElement {
    let tooltip = terminal_pending_hint_tooltip(&pending.display().to_string());
    let hint = div()
        .id("onyx-terminal-pending")
        .role(Role::Label)
        .aria_label(tooltip.clone())
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(px(22.0))
        .px(px(8.0))
        .rounded(RADIUS_PILL)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_badge())
        .text_size(FONT_XS)
        .text_color(theme.text_muted())
        .whitespace_nowrap()
        .child(TERMINAL_PENDING_HINT_LABEL);
    with_tooltip(hint, tooltip, None, theme).into_any_element()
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
    let font = terminal_font(explorer.config.terminal_font_family);
    // One palette per frame, derived from the theme the panel paints with.
    let palette = TerminalPalette::for_theme(theme);
    // The painted selection is glyph-aligned, which needs the row's cells; one screen read per
    // frame while something is selected, instead of one per row.
    let selection_spans = terminal_selection_spans(explorer, cols);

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
            "{} columns by {} rows{}. Drag to select, Ctrl+C or Ctrl+Shift+C copies, Ctrl+V pastes, Ctrl+Shift+A selects everything.",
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
        // The grid is text, so it takes the text cursor - a terminal is where the typing goes.
        .cursor_text()
        .pl(px(TERMINAL_GRID_PAD_X))
        .pr(px(TERMINAL_GRID_PAD_X))
        .pt(px(TERMINAL_GRID_PAD_Y))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, ev: &MouseDownEvent, window, cx| {
                // The router owns this press: with mouse reporting on (`?1000`/`?1006`) it
                // reports the click to the program, otherwise it runs exactly the selection
                // gesture the panel always had, so the grid does not repeat either decision.
                explorer.terminal_pointer_press(MouseButton::Left, ev.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, ev: &MouseDownEvent, window, cx| {
                // Same split: a report to the program, or the panel's own context menu.
                explorer.terminal_pointer_press(MouseButton::Right, ev.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_move(cx.listener(|explorer, ev: &MouseMoveEvent, _, cx| {
            // Unconditional: a motion report needs the move even with no button held, and the
            // router decides between reporting it and extending the panel's own drag.
            explorer.terminal_pointer_move(ev.position, cx);
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|explorer, ev: &MouseUpEvent, _, cx| {
                explorer.terminal_pointer_release(MouseButton::Left, ev.position, cx);
            }),
        )
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(|explorer, ev: &MouseUpEvent, _, cx| {
                explorer.terminal_pointer_release(MouseButton::Right, ev.position, cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|explorer, ev: &MouseUpEvent, _, cx| {
                // A release outside the grid is still the end of the gesture: without it the
                // router would keep the button down and the next hover would drag or report.
                explorer.terminal_pointer_release(MouseButton::Left, ev.position, cx);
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

    // The cursor only means something while typing into the panel, and only when the viewport
    // shows the line the shell is writing to. Its blink phase is owned by the wake loop, so a
    // frame never has to read the clock here.
    let cursor_cell = if focused
        && cache.cursor.visible
        && cache.scroll_offset == 0
        && !cache.exited
        && explorer.terminal_cursor_on
    {
        Some(TerminalCellPos::new(cache.cursor.row, cache.cursor.col))
    } else {
        None
    };
    // A block cursor inverts the cell it sits on, so the row that paints that cell has to know
    // about it; a bar and an underline are their own overlay and need none of this.
    let block_cursor = cursor_cell.filter(|_| cache.cursor.shape == CursorShape::Block);

    let mut row_index: u16 = 0;
    for (index, runs) in cache.lines.iter().enumerate() {
        let mut row = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(px(metrics.cell_h));
        let span = selection_spans.get(index).copied().flatten();
        // Columns of the selection past the last run have no run to live in, so they keep a
        // row-level rect behind the (empty) text: that is what highlights the tail of a line
        // shorter than the selection, and a blank line inside one.
        let painted_columns = runs.iter().map(|run| run.columns).sum::<u16>();
        if let Some((first, last)) = span {
            let tail_first = first.max(painted_columns);
            if tail_first < last {
                row = row.child(render_terminal_selection_span(
                    tail_first, last, metrics, theme,
                ));
            }
        }
        // The rest of the selection is painted inside the runs it covers, which puts it above
        // their backgrounds - a selection stays visible on `git diff` output - and below their
        // text, so the glyphs keep their colour.
        let cursor_column = block_cursor
            .filter(|cell| cell.row == row_index)
            .map(|cell| cell.col);
        let mut column: u16 = 0;
        for run in runs {
            for piece in split_run_at_column(run, column, cursor_column) {
                let slice = terminal_selection_slice_in(column, piece.columns, span);
                row = row.child(render_terminal_run(
                    &piece, slice, metrics, &font, palette, theme,
                ));
                column = column.saturating_add(piece.columns);
            }
        }
        grid = grid.child(row);
        row_index = row_index.saturating_add(1);
    }

    if let Some(cell) = cursor_cell {
        // The bar and the underline are always an overlay. A block is only one where no run
        // covers its cell - a blank past the end of the line, which is where most prompts sit -
        // because everywhere else the run already painted the inverted cell.
        let covered = cache
            .lines
            .get(usize::from(cell.row))
            .is_some_and(|runs| runs.iter().map(|run| run.columns).sum::<u16>() > cell.col);
        if cache.cursor.shape != CursorShape::Block || !covered {
            grid = grid.child(render_terminal_cursor(
                &cache.cursor,
                metrics,
                palette.default_fg,
                theme,
            ));
        }
    }

    grid.into_any_element()
}

/// The selection's painted spans, one entry per visible row, glyph-aligned.
///
/// Reads the screen once for the whole frame and only while something is selected; without a
/// selection the loop over the rows has nothing to draw and no lock is taken at all.
fn terminal_selection_spans(explorer: &OnyxExplorer, cols: u16) -> Vec<Option<(u16, u16)>> {
    let Some(selection) = explorer.terminal_selection else {
        return Vec::new();
    };
    let rows = explorer.terminal_rows_cache.rows;
    let Some(session) = explorer.terminal.as_ref() else {
        return Vec::new();
    };
    session.with_screen(|screen| {
        (0..rows)
            .map(|row| terminal_painted_span(screen.row(row), selection, row, cols))
            .collect()
    })
}

/// One painted slice of the selection, in columns relative to the element that carries it.
///
/// `first` is inclusive and `last` exclusive, both already clamped to the row and widened to
/// whole glyphs, so the rect needs no padding maths of its own. It is used in the two places a
/// selection can land: inside the run that covers those columns, where it paints above that
/// run's own background and below its text, and at the row level for the columns past the last
/// run - a short line under a wide selection, or a blank line inside one.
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
        // The theme's own selection colour, the one the file pane, the palette and the settings
        // paint with - not a translucency invented here.
        .bg(theme.bg_selected())
        .into_any_element()
}

/// One painted piece of a run: its text, its style, and the selection slice it carries.
///
/// The box is `columns * cell_w` wide, not `chars * cell_w`: a wide glyph covers two columns
/// with one character, so a CJK or emoji line keeps every following column where the grid says
/// it is. The font size comes from the same metrics the cell width was measured at, so a zoom
/// level paints glyphs and boxes from one source.
///
/// `selection` is in columns relative to the piece. It is painted as this element's first
/// child - above the piece's own background, below its text - so a selection shows on coloured
/// output and the glyphs under it stay fully opaque.
fn render_terminal_run(
    piece: &TerminalRunPiece,
    selection: Option<(u16, u16)>,
    metrics: TerminalCellMetrics,
    font: &Font,
    palette: TerminalPalette,
    theme: OnyxTheme,
) -> AnyElement {
    // A block cursor inverts its cell rather than painting over it: the glyph keeps its shape
    // and the cell keeps a full contrast pair, instead of a translucent block dimming the
    // character the user is looking at.
    let (fg, bg, paints_background) = piece_colors(piece, palette);
    let mut cell = div()
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .h(px(metrics.cell_h))
        .w(px(f32::from(piece.columns) * metrics.cell_w))
        .overflow_hidden()
        .whitespace_nowrap()
        .font(font.clone())
        .text_size(px(metrics.font_size))
        .line_height(px(metrics.cell_h))
        .text_color(fg);
    if paints_background {
        cell = cell.bg(bg);
    }
    if let Some((first, last)) = selection {
        cell = cell.child(render_terminal_selection_span(first, last, metrics, theme));
    }
    let style = piece.style;
    if style.bold {
        cell = cell.font_weight(FontWeight::BOLD);
    }
    if style.italic {
        cell = cell.italic();
    }
    if style.underline {
        cell = cell.underline();
    }
    if style.strikethrough {
        cell = cell.line_through();
    }
    cell.child(piece.text.clone()).into_any_element()
}

/// The cursor shape that is painted as its own overlay.
///
/// `Bar` is a [`TERMINAL_CURSOR_THICKNESS`] wide bar on the cell's left edge (where the next
/// character will land), `Underline` the same thickness along its bottom, and `Block` only
/// appears here for a cell no run covers (a blank past the end of the line): a block over real
/// text is painted by inverting that cell in [`render_terminal_run`], so the character under the
/// cursor stays readable instead of being dimmed by a translucent overlay.
fn render_terminal_cursor(
    cursor: &Cursor,
    metrics: TerminalCellMetrics,
    default_fg: Hsla,
    theme: OnyxTheme,
) -> AnyElement {
    let left = TERMINAL_GRID_PAD_X + f32::from(cursor.col) * metrics.cell_w;
    let top = TERMINAL_GRID_PAD_Y + f32::from(cursor.row) * metrics.cell_h;
    let color = theme.accent_effective();
    let thickness = TERMINAL_CURSOR_THICKNESS;
    let block = div().absolute().left(px(left)).top(px(top));
    let block = match cursor.shape {
        CursorShape::Bar => block
            .w(px(thickness))
            .h(px(metrics.cell_h))
            // A bar is drawn as a full block of its own colour, not a faded one: at 2 px the
            // translucency would read as a grey smear.
            .bg(color.opacity(0.9)),
        CursorShape::Underline => block
            .top(px(top + metrics.cell_h - thickness))
            .w(px(metrics.cell_w))
            .h(px(thickness))
            .bg(color.opacity(0.9)),
        // An inverted empty cell is a solid block of the text colour, which is what the shell
        // is about to write over.
        CursorShape::Block => block
            .w(px(metrics.cell_w))
            .h(px(metrics.cell_h))
            .bg(default_fg),
    };
    block.into_any_element()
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
                .child(format!(
                    "· reopen the panel {} to start a new shell",
                    terminal_toggle_shortcut_hint()
                )),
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
    use crate::components::smooth_scroll::wheel_pixels;
    use crate::theme::ThemePalette;
    use gpui_kit::ScrollDelta;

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
        assert_eq!(runs[0].columns, 5);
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
        assert_eq!(runs[1].columns, 2);
        assert!(runs[2].style.underline);
        assert_eq!(runs.iter().map(|run| run.columns).sum::<u16>(), 4);
    }

    #[test]
    fn trailing_default_blanks_are_not_painted() {
        let cells = row("ls   ");
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text.as_ref(), "ls");
        assert_eq!(runs[0].columns, 2);

        // A coloured background keeps its trailing spaces, they paint.
        let mut coloured = row("x  ");
        coloured[2].bg = Color::Indexed(4);
        let runs = group_row_runs(&coloured);
        assert_eq!(runs.iter().map(|run| run.columns).sum::<u16>(), 3);

        assert!(group_row_runs(&row("     ")).is_empty());
        assert!(group_row_runs(&[]).is_empty());
    }

    #[test]
    fn the_grid_font_pairs_the_chosen_face_and_switches_ligatures_off() {
        for family in TerminalFontFamily::ALL {
            let font = terminal_font(family);
            assert_eq!(font.family.as_ref(), family.family());
            let fallbacks = font
                .fallbacks
                .as_ref()
                .map(FontFallbacks::fallback_list)
                .unwrap_or_default();
            assert_eq!(fallbacks, [family.fallback().to_string()]);
            // Ligatures stay off: `->` must render as two cells, not one arrow.
            let features = font.features.tag_value_list();
            assert!(features.contains(&(String::from("liga"), 0)));
            assert!(features.contains(&(String::from("calt"), 0)));
        }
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
            TerminalCellMetrics::with_measured_advance(15.0, TERMINAL_FONT_SIZE),
        );
        assert!(wide.cols < size.cols);
    }

    #[test]
    fn measured_advance_rejects_junk_and_keeps_the_line_box_on_the_font_size() {
        let measured = TerminalCellMetrics::with_measured_advance(8.4, TERMINAL_FONT_SIZE);
        assert!((measured.cell_w - 8.4).abs() < 1e-4);
        assert_eq!(
            TerminalCellMetrics::with_measured_advance(f32::NAN, TERMINAL_FONT_SIZE).cell_w,
            TERMINAL_CELL_WIDTH_ESTIMATE
        );
        assert_eq!(
            TerminalCellMetrics::with_measured_advance(0.0, TERMINAL_FONT_SIZE).cell_w,
            TERMINAL_CELL_WIDTH_ESTIMATE
        );
        assert!(
            (TerminalCellMetrics::with_measured_advance(9.0, TERMINAL_FONT_SIZE).cell_h
                - TERMINAL_LINE_HEIGHT)
                .abs()
                < 1e-4
        );
    }

    #[test]
    fn a_zoom_level_scales_the_cell_box_with_the_font() {
        // The default zoom reproduces the fixed metrics the panel always had.
        let base = TerminalCellMetrics::for_font_size(TERMINAL_FONT_SIZE);
        assert_eq!(base, TerminalCellMetrics::default());
        assert!((base.cell_h - TERMINAL_LINE_HEIGHT).abs() < 1e-4);
        assert!((base.cell_w - TERMINAL_CELL_WIDTH_ESTIMATE).abs() < 1e-4);
        assert!((base.font_size - 12.5).abs() < 1e-4);

        // Twice the font size is twice the row box and twice the unmeasured advance.
        let doubled = TerminalCellMetrics::for_font_size(TERMINAL_FONT_SIZE * 2.0);
        assert!((doubled.cell_h - TERMINAL_LINE_HEIGHT * 2.0).abs() < 1e-4);
        assert!((doubled.cell_w - TERMINAL_CELL_WIDTH_ESTIMATE * 2.0).abs() < 1e-4);
        assert!((doubled.font_size - 25.0).abs() < 1e-4);

        // The row box stays on whole pixels, and junk falls back to the default zoom.
        assert!((terminal_line_height(8.0) - 10.0).abs() < 1e-4);
        assert!((terminal_line_height(28.0) - 36.0).abs() < 1e-4);
        assert!((terminal_line_height(13.0) - 17.0).abs() < 1e-4);
        assert!((terminal_line_height(f32::NAN) - TERMINAL_LINE_HEIGHT).abs() < 1e-4);
        assert!(
            (TerminalCellMetrics::for_font_size(0.0).font_size - TERMINAL_FONT_SIZE).abs() < 1e-4
        );
    }

    #[test]
    fn a_bigger_font_fits_fewer_columns_and_rows_in_the_same_panel() {
        let small = terminal_size_for_panel(
            1_200.0,
            240.0,
            TerminalCellMetrics::with_measured_advance(7.5, TERMINAL_FONT_SIZE),
        );
        let large = terminal_size_for_panel(
            1_200.0,
            240.0,
            TerminalCellMetrics::with_measured_advance(15.0, 25.0),
        );
        assert!(large.cols < small.cols);
        assert!(large.rows < small.rows);
    }

    #[test]
    fn wheel_pixels_map_to_whole_grid_lines() {
        assert_eq!(terminal_scroll_delta(0.0, TERMINAL_LINE_HEIGHT), 0);
        // Wheel down (positive pixels) walks towards the live bottom: a positive screen delta.
        assert_eq!(terminal_scroll_delta(16.0, TERMINAL_LINE_HEIGHT), 1);
        assert_eq!(terminal_scroll_delta(48.0, TERMINAL_LINE_HEIGHT), 3);
        // Wheel up returns into history: a negative screen delta.
        assert_eq!(terminal_scroll_delta(-32.0, TERMINAL_LINE_HEIGHT), -2);
        // Sub-line jitter must not scroll at all.
        assert_eq!(terminal_scroll_delta(4.0, TERMINAL_LINE_HEIGHT), 0);
        assert_eq!(terminal_scroll_delta(f32::NAN, TERMINAL_LINE_HEIGHT), 0);
        assert_eq!(terminal_scroll_delta(1000.0, TERMINAL_LINE_HEIGHT), 63);
        assert_eq!(terminal_scroll_delta(1000.0, 0.0), 0);
    }

    #[test]
    fn the_wheel_not_the_pixel_axis_sets_the_direction() {
        // The sign convention of `wheel_pixels`, restated here so this test documents why: GPUI
        // reports a notch rolled *downwards* as a negative line delta, and `wheel_pixels` turns
        // that into a positive pixel count - the direction the file pane adds to its
        // downward-growing offset. `Screen::scroll` counts positive as "towards the live
        // bottom", so the pixel sign must survive the conversion unchanged.
        let notch_down = wheel_pixels(&ScrollDelta::Lines(point(0.0, -1.0)), TERMINAL_LINE_HEIGHT);
        let notch_up = wheel_pixels(&ScrollDelta::Lines(point(0.0, 1.0)), TERMINAL_LINE_HEIGHT);
        assert!(notch_down > 0.0, "wheel_pixels: a notch down is positive");
        assert!(notch_up < 0.0, "wheel_pixels: a notch up is negative");

        let down = terminal_scroll_delta(notch_down, TERMINAL_LINE_HEIGHT);
        let up = terminal_scroll_delta(notch_up, TERMINAL_LINE_HEIGHT);
        assert!(down > 0, "wheel down moves towards the live bottom: {down}");
        assert!(up < 0, "wheel up moves back into history: {up}");
        // One notch is exactly one line, so the two agree cell for cell.
        assert_eq!((down, up), (1, -1));
    }

    #[test]
    fn inverse_swaps_foreground_and_background() {
        let palette = TerminalPalette::for_theme(OnyxTheme::new(true));
        let plain = TerminalRunStyle::default();
        let (fg, bg) = run_colors(plain, palette);
        assert_eq!(fg, palette.default_fg);
        assert_eq!(bg, palette.default_bg);

        let inverse = TerminalRunStyle {
            inverse: true,
            ..plain
        };
        let (fg, bg) = run_colors(inverse, palette);
        assert_eq!(fg, palette.default_bg);
        assert_eq!(bg, palette.default_fg);
        assert!(run_paints_background(inverse));
        assert!(!run_paints_background(plain));
    }

    #[test]
    fn bold_brightens_only_base_palette_entries() {
        let palette = TerminalPalette::for_theme(OnyxTheme::new(true));
        let style = TerminalRunStyle {
            fg: Color::Indexed(1),
            bold: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(style, palette);
        assert_eq!(fg, palette.resolve(Color::Indexed(9), palette.default_fg));

        let truecolor = TerminalRunStyle {
            fg: Color::Rgb(10, 20, 30),
            bold: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(truecolor, palette);
        assert_eq!(
            fg,
            palette.resolve(Color::Rgb(10, 20, 30), palette.default_fg)
        );

        let dimmed = TerminalRunStyle {
            dim: true,
            ..TerminalRunStyle::default()
        };
        let (fg, _) = run_colors(dimmed, palette);
        assert!(fg.a < 1.0);
    }

    #[test]
    fn palette_colors_resolve_to_rgb() {
        let palette = TerminalPalette::for_theme(OnyxTheme::new(true));
        let default: Hsla = rgb(0x123456).into();
        assert_eq!(palette.resolve(Color::Default, default), default);
        // Indices above the theme-derived base keep the xterm cube untouched.
        for index in [16u8, 88, 196, 232, 255] {
            let (r, g, b) = palette_color(index);
            let cube: Hsla = rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)).into();
            assert_eq!(palette.resolve(Color::Indexed(index), default), cube);
        }
        let truecolor: Hsla = rgb(0x0a141e).into();
        assert_eq!(palette.resolve(Color::Rgb(10, 20, 30), default), truecolor);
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
            font_size: TERMINAL_FONT_SIZE,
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
    fn the_panel_claims_only_the_chords_that_mean_the_same_with_or_without_a_selection() {
        use TerminalKeyAction::{Copy, Paste, SelectAll, SendToShell, ZoomIn, ZoomOut, ZoomReset};
        // The panel's own chords, the same with and without a selection.
        assert_eq!(classify_terminal_key("c", true, false, true, false), Copy);
        assert_eq!(classify_terminal_key("v", true, false, false, false), Paste);
        assert_eq!(classify_terminal_key("v", true, false, true, false), Paste);
        assert_eq!(
            classify_terminal_key("insert", false, false, true, false),
            Paste
        );
        // Ctrl+Shift+A selects the screen; the plain chord is readline's line start, so it stays
        // the shell's.
        assert_eq!(
            classify_terminal_key("a", true, false, true, false),
            SelectAll
        );
        assert_eq!(
            classify_terminal_key("a", true, false, false, false),
            SendToShell
        );
        // Escape is not in this table at all: the panel drops a selection with it and otherwise
        // lets the shell have it, which is what `vim` and `less` need.
        assert_eq!(
            classify_terminal_key("escape", false, false, false, false),
            SendToShell
        );
        // Ctrl+C and Ctrl+D reach the shell from here; the selection-aware table in front of
        // this one is what turns Ctrl+C into a copy.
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

        // Zoom: every spelling a Windows keyboard reports for the plus and minus keys.
        for plus in ["=", "+", "plus", "add"] {
            assert_eq!(
                classify_terminal_key(plus, true, false, true, false),
                ZoomIn
            );
            assert_eq!(
                classify_terminal_key(plus, true, false, false, false),
                ZoomIn
            );
        }
        for minus in ["-", "minus", "subtract"] {
            assert_eq!(
                classify_terminal_key(minus, true, false, false, false),
                ZoomOut
            );
        }
        assert_eq!(
            classify_terminal_key("0", true, false, false, false),
            ZoomReset
        );
        // Without Ctrl they are just characters for the shell, and AltGr still types text.
        for key in ["=", "+", "-", "0"] {
            assert_eq!(
                classify_terminal_key(key, false, false, false, false),
                SendToShell
            );
            assert_eq!(
                classify_terminal_key(key, true, true, false, true),
                SendToShell
            );
        }
        // A shell `Ctrl+-` (used by some editors to undo) stays the shell's while it is typed
        // without Ctrl; the panel only claims the chord with Ctrl held.
        assert_eq!(
            classify_terminal_key("-", false, false, true, false),
            SendToShell
        );
    }

    #[test]
    fn escape_drops_a_selection_and_reaches_the_shell_without_one() {
        use TerminalKeyAction::{ClearSelection, Copy};
        // With a selection Escape drops it and stops there.
        assert_eq!(
            classify_terminal_selection_key("escape", false, false, false, false, true),
            Some(ClearSelection)
        );
        // Without one it is the shell's, so `vim` can leave insert mode and `less` can close its
        // help - the defect this table exists for.
        assert_eq!(
            classify_terminal_selection_key("escape", false, false, false, false, false),
            None
        );
        // A modified Escape stays the shell's even with a selection: Ctrl+Escape and Alt+Escape
        // are ESC-prefixed input, and Ctrl+Shift+Escape hands the keyboard back instead.
        for (ctrl, alt, shift) in [
            (true, false, false),
            (false, false, true),
            (false, true, false),
        ] {
            assert_eq!(
                classify_terminal_selection_key("escape", ctrl, alt, shift, false, true),
                None,
                "ctrl={ctrl} alt={alt} shift={shift}"
            );
        }
        // AltGr+Escape produces a character, so it is text whatever is selected.
        assert_eq!(
            classify_terminal_selection_key("escape", true, true, false, true, true),
            None
        );

        // The other half of the table: Ctrl+C copies a selection, and only then.
        assert_eq!(
            classify_terminal_selection_key("c", true, false, false, false, true),
            Some(Copy)
        );
        assert_eq!(
            classify_terminal_selection_key("c", true, false, false, false, false),
            None
        );
        // Ctrl+Shift+C copies with or without a selection, so it belongs to the other table.
        assert_eq!(
            classify_terminal_selection_key("c", true, false, true, false, true),
            None
        );
        // AltGr+C and Alt+C are text, not a copy.
        assert_eq!(
            classify_terminal_selection_key("c", true, true, false, true, true),
            None
        );
        assert_eq!(
            classify_terminal_selection_key("c", true, true, false, false, true),
            None
        );
        // Nothing else depends on the selection.
        for key in ["a", "v", "d", "tab", "insert", "enter"] {
            assert_eq!(
                classify_terminal_selection_key(key, true, false, false, false, true),
                None,
                "{key} is not the selection's"
            );
        }
    }

    #[test]
    fn ctrl_shift_escape_is_the_only_chord_that_hands_the_keyboard_back() {
        assert!(is_terminal_release_focus_key(
            "escape", true, false, true, false
        ));
        assert!(is_terminal_release_focus_key(
            "Escape", true, false, true, false
        ));
        // Escape on its own goes to the shell, whatever is selected.
        assert!(!is_terminal_release_focus_key(
            "escape", false, false, false, false
        ));
        // So does a modified Escape that the shell has a use for.
        assert!(!is_terminal_release_focus_key(
            "escape", true, false, false, false
        ));
        assert!(!is_terminal_release_focus_key(
            "escape", false, false, true, false
        ));
        // Alt chords are input, and an AltGr character is text.
        assert!(!is_terminal_release_focus_key(
            "escape", true, true, true, false
        ));
        assert!(!is_terminal_release_focus_key(
            "escape", true, false, true, true
        ));
        // Another key with the same modifiers is not it.
        assert!(!is_terminal_release_focus_key(
            "c", true, false, true, false
        ));
    }

    #[test]
    fn the_toggle_chord_is_spelled_in_exactly_one_place() {
        // The one literal lives in the constant, and the hint is built from it.
        assert_eq!(
            terminal_toggle_shortcut_hint(),
            format!("({TERMINAL_TOGGLE_SHORTCUT})")
        );
        assert!(TERMINAL_TOGGLE_SHORTCUT.starts_with("Ctrl+"));
        assert!(TERMINAL_TOGGLE_SHORTCUT.ends_with('`'));
        // Every mention in this file goes through the constant: no spelling of its own, whichever
        // keyboard the user has, so tooltips, key shortcuts and the footer cannot disagree again.
        let source = include_str!("terminal_panel.rs");
        assert_eq!(
            source.matches(TERMINAL_TOGGLE_SHORTCUT).count(),
            1,
            "the chord is written once, as TERMINAL_TOGGLE_SHORTCUT"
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

    // ---- Theme-derived palette ---------------------------------------------------

    /// WCAG contrast ratio between two colours, `1.0` for a colour against itself.
    fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
        let (first, second) = (relative_luminance(a), relative_luminance(b));
        let (high, low) = if first > second {
            (first, second)
        } else {
            (second, first)
        };
        (high + 0.05) / (low + 0.05)
    }

    #[test]
    fn the_base_palette_comes_from_the_theme_and_stays_readable() {
        for theme in [
            OnyxTheme::new(true),
            OnyxTheme::new(false),
            OnyxTheme::oled(),
            OnyxTheme::from_palette(ThemePalette::Umbra),
        ] {
            let palette = TerminalPalette::for_theme(theme);
            // Unstyled output paints with the theme's own text and code colours.
            assert_eq!(palette.default_fg, theme.text_primary());
            assert_eq!(palette.default_bg, theme.bg_code());

            // The sixteen base entries are distinct, so `ls` never paints two file kinds the
            // same colour.
            let base = palette.base;
            for first in 0..base.len() {
                for second in (first + 1)..base.len() {
                    assert_ne!(
                        base[first], base[second],
                        "entries {first} and {second} collide in {:?}",
                        theme
                    );
                }
            }

            // The colour slots read against the theme's own background, in dark and light.
            let background = rgb8_of(palette.default_bg);
            for index in [1u8, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 14] {
                let color = palette.color(index);
                assert!(
                    contrast(color, background) >= 3.0,
                    "entry {index} ({color:?}) is too close to {background:?} in {theme:?}"
                );
            }

            // The four grey slots are ordered black -> bright black -> white -> bright white
            // in luminance, in both themes, so a script that dims or brightens text keeps the
            // same relative order whichever theme is active.
            let ramp = [base[0], base[8], base[7], base[15]];
            let ordered = ramp
                .windows(2)
                .all(|pair| match (pair.first(), pair.get(1)) {
                    (Some(first), Some(second)) => {
                        relative_luminance(*first) < relative_luminance(*second)
                    }
                    _ => false,
                });
            assert!(ordered, "grey ramp out of order in {theme:?}: {ramp:?}");

            // Every index stays resolvable, and the xterm cube is untouched.
            for index in 0..=255u8 {
                let expected = if index < 16 {
                    base[usize::from(index)]
                } else {
                    palette_color(index)
                };
                assert_eq!(palette.color(index), expected);
            }
        }
    }

    #[test]
    fn the_colour_slots_keep_their_meaning_for_any_accent() {
        // Whatever colour the user picked as an accent, `red` stays red and `blue` stays blue.
        let near = |actual: f32, expected: f32| {
            let delta = (actual - expected).rem_euclid(1.0);
            delta.min(1.0 - delta) < 0.10
        };
        for accent in [0x0060_cdff, 0xff3b30, 0x4ade80, 0xb48eff, 0x808080] {
            let mut theme = OnyxTheme::new(true);
            theme.accent_rgb = accent;
            let palette = TerminalPalette::for_theme(theme);
            for (slot, expected) in [
                (1u8, 0.0f32),
                (2, 0.33),
                (3, 0.16),
                (4, 0.64),
                (5, 0.85),
                (6, 0.50),
            ] {
                let hue = rgb_hue(palette.color(slot));
                assert!(
                    near(hue, expected),
                    "accent {accent:#08x}: slot {slot} has hue {hue}, expected {expected}"
                );
                // The bright half repeats the hue at a higher luminance.
                let bright = slot.saturating_add(8);
                assert!(near(rgb_hue(palette.color(bright)), expected));
                assert!(
                    relative_luminance(palette.color(bright))
                        > relative_luminance(palette.color(slot))
                );
            }
        }
    }

    #[test]
    fn a_monochrome_theme_still_gets_sixteen_distinct_entries() {
        // The accent, `success` and `warning` hues all collapse onto one grey here; the palette
        // has to separate them anyway.
        let mut theme = OnyxTheme::new(true);
        theme.accent_rgb = 0x808080;
        let palette = TerminalPalette::for_theme(theme);
        let base = palette.base;
        for first in 0..base.len() {
            for second in (first + 1)..base.len() {
                assert_ne!(base[first], base[second]);
            }
        }
    }

    #[test]
    fn the_waiting_hint_gives_way_to_the_folder_before_the_folder_gives_way_to_the_buttons() {
        // At the minimum width and up to the hint's own threshold the row keeps the folder (and
        // every button) and drops the hint, which is the order the row has to give things up in.
        for width in [onyx_config::MIN_TERMINAL_WIDTH, 320.0, 480.0, 599.0] {
            let layout = TerminalHeaderLayout::for_width(width);
            assert!(!layout.pending_hint, "{width} px drops the waiting hint");
        }
        // Where the hint appears, the row still has room for the shell's name and both shell
        // commands: the hint never shows by squeezing something else out.
        for width in [TERMINAL_HEADER_HINT_WIDTH, 720.0, 1_600.0] {
            let layout = TerminalHeaderLayout::for_width(width);
            assert!(layout.pending_hint, "{width} px shows the waiting hint");
            assert!(layout.shell_label, "{width} px still spells the shell name");
            assert!(
                !layout.collapsed_actions,
                "{width} px still holds Clear and Restart"
            );
        }
        // Junk widths lose the hint rather than the folder.
        assert!(!TerminalHeaderLayout::for_width(f32::NAN).pending_hint);
        assert!(!TerminalHeaderLayout::for_width(0.0).pending_hint);
        assert!(!TERMINAL_PENDING_HINT_LABEL.is_empty());
    }

    #[test]
    fn the_folder_badge_says_whether_its_path_is_reported_or_only_sent() {
        let path = "C:\\Onyx\\crates";
        // PowerShell reports the folder it runs in, so the badge states it: the tooltip is just
        // the path the row could not show.
        assert_eq!(terminal_folder_tooltip(path, true), path);
        // cmd.exe reports nothing, so the badge shows what Onyx last *sent* it. That is a
        // different claim and the tooltip has to say so instead of presenting it as fact.
        let sending = terminal_folder_tooltip(path, false);
        assert!(
            sending.starts_with("Last folder Onyx sent the shell to:"),
            "{sending}"
        );
        assert!(sending.ends_with(path), "{sending}");
        assert_ne!(sending, path);
    }

    #[test]
    fn the_waiting_hint_names_the_queued_folder_and_what_it_waits_for() {
        let hint = terminal_pending_hint_tooltip("C:\\Onyx\\docs");
        assert!(hint.contains("C:\\Onyx\\docs"), "{hint}");
        // The two conditions `try_apply_terminal_cwd` waits on, spelled out.
        assert!(hint.contains("quiet"), "{hint}");
        assert!(hint.contains("not focused"), "{hint}");
    }

    // ---- Wide cells -------------------------------------------------------------

    /// A row as the model stores `text`: a `Wide` cell plus its `Continuation` for every wide
    /// glyph, one `Narrow` cell for everything else.
    fn stored_row(text: &str) -> Vec<Cell> {
        let mut cells = Vec::new();
        for ch in text.chars() {
            if onyx_terminal::grid::char_width(ch) == CellWidth::Wide {
                cells.push(Cell {
                    width: CellWidth::Wide,
                    ..Cell::blank(ch)
                });
                cells.push(Cell {
                    width: CellWidth::Continuation,
                    ..Cell::blank(' ')
                });
            } else {
                cells.push(Cell::blank(ch));
            }
        }
        cells
    }

    #[test]
    fn wide_glyphs_take_two_columns_and_continuations_take_none() {
        let cells = stored_row("a日b");
        assert_eq!(cells.len(), 4, "the row holds one cell per column");
        let runs = group_row_runs(&cells);
        assert_eq!(runs.len(), 1);
        // The continuation cell contributes no character, but its column belongs to the glyph.
        assert_eq!(runs[0].text.as_ref(), "a日b");
        assert_eq!(runs[0].columns, 4);

        // A style change after the wide glyph splits the run, and the splits add up to the
        // whole row: this is what keeps a coloured `ls` line column-true.
        let mut styled = stored_row("日ab");
        styled[3].fg = Color::Indexed(1);
        let runs = group_row_runs(&styled);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text.as_ref(), "日a");
        assert_eq!(runs[0].columns, 3);
        assert_eq!(runs[1].text.as_ref(), "b");
        assert_eq!(runs[1].columns, 1);
        assert_eq!(
            runs.iter().map(|run| run.columns).sum::<u16>(),
            u16::try_from(styled.len()).unwrap_or(0)
        );

        assert_eq!(cell_columns(&Cell::blank('x')), 1);
        assert_eq!(
            cell_columns(&Cell {
                width: CellWidth::Wide,
                ..Cell::blank('日')
            }),
            2
        );
        assert_eq!(
            cell_columns(&Cell {
                width: CellWidth::Continuation,
                ..Cell::blank(' ')
            }),
            0
        );
    }

    #[test]
    fn copied_text_never_grows_a_space_where_a_wide_glyph_sits() {
        let grid = vec![stored_row("日本 x"), stored_row("ls")];
        let cols = u16::try_from(grid[0].len()).unwrap_or(0);
        let everything = TerminalSelection::new(
            TerminalCellPos::new(0, 0),
            TerminalCellPos::new(1, cols.saturating_sub(1)),
        );
        assert_eq!(
            terminal_selection_text(&grid, everything, cols, 2),
            "日本 x\r\nls"
        );

        // Selecting only the second column of `日` still copies the whole glyph, and a range
        // that stops on it keeps both of its columns.
        let latch_half =
            TerminalSelection::new(TerminalCellPos::new(0, 1), TerminalCellPos::new(0, 1));
        assert_eq!(terminal_selection_text(&grid, latch_half, cols, 2), "日");
        let head = TerminalSelection::new(TerminalCellPos::new(0, 0), TerminalCellPos::new(0, 0));
        assert_eq!(terminal_selection_text(&grid, head, cols, 2), "日");
    }

    // ---- Painting: selection slices, the block cursor, the header --------------------

    fn plain_run(text: &str) -> TerminalRun {
        TerminalRun {
            text: text.into(),
            style: TerminalRunStyle::default(),
            columns: text.chars().map(char_columns).sum(),
        }
    }

    #[test]
    fn a_selections_slice_inside_a_run_is_relative_to_that_run() {
        // Columns 2..8 of the row are selected.
        let selection = Some((2, 8));
        // A run covering 0..5 paints from its column 2 to its end, and one covering 5..10 from
        // its start to its column 3. Together they add up to the selected width.
        assert_eq!(terminal_selection_slice_in(0, 5, selection), Some((2, 5)));
        assert_eq!(terminal_selection_slice_in(5, 5, selection), Some((0, 3)));
        // A run outside the selection paints no slice at all.
        assert_eq!(terminal_selection_slice_in(8, 4, selection), None);
        assert_eq!(terminal_selection_slice_in(0, 2, selection), None);
        // No selection, and a run with no columns, paint nothing.
        assert_eq!(terminal_selection_slice_in(0, 5, None), None);
        assert_eq!(terminal_selection_slice_in(3, 0, selection), None);
        // A selection that starts and ends inside one run keeps its offsets.
        assert_eq!(
            terminal_selection_slice_in(2, 10, Some((4, 6))),
            Some((2, 4))
        );
    }

    #[test]
    fn a_block_cursor_splits_the_run_at_the_cell_it_inverts() {
        // `ls -la` covers the row's columns 2..8, so its `a` is column 7.
        let run = plain_run("ls -la");
        assert_eq!(run.columns, 6);
        // No cursor on this run - none at all, or one outside it - leaves it whole.
        for cursor in [None, Some(0), Some(8), Some(99)] {
            let pieces = split_run_at_column(&run, 2, cursor);
            assert_eq!(pieces.len(), 1, "cursor {cursor:?}");
            assert_eq!(pieces[0].text.as_ref(), "ls -la");
            assert_eq!(pieces[0].columns, 6);
            assert!(!pieces[0].cursor);
        }
        // A cursor in the middle cuts the run in three, and the pieces add up to its columns.
        let pieces = split_run_at_column(&run, 2, Some(4));
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0].text.as_ref(), "ls");
        assert_eq!(pieces[1].text.as_ref(), " ");
        assert!(pieces[1].cursor);
        assert_eq!(pieces[2].text.as_ref(), "-la");
        assert!(!pieces[2].cursor);
        assert_eq!(pieces.iter().map(|p| p.columns).sum::<u16>(), run.columns);
        // The first and the last cell cut it in two.
        let first = split_run_at_column(&run, 2, Some(2));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].text.as_ref(), "l");
        assert!(first[0].cursor);
        let last = split_run_at_column(&run, 2, Some(7));
        assert_eq!(last.len(), 2);
        assert_eq!(last[1].text.as_ref(), "a");
        assert!(last[1].cursor);
    }

    #[test]
    fn a_cursor_on_a_wide_glyph_inverts_the_whole_glyph() {
        let runs = group_row_runs(&stored_row("日本"));
        let run = &runs[0];
        assert_eq!(run.columns, 4);
        // Both columns of a wide glyph belong to it: a cursor on either inverts the glyph, never
        // half a cell, and the following glyph stays its own piece.
        for column in [0u16, 1] {
            let pieces = split_run_at_column(run, 0, Some(column));
            assert_eq!(pieces.len(), 2, "column {column}");
            assert_eq!(pieces[0].text.as_ref(), "日");
            assert_eq!(pieces[0].columns, 2);
            assert!(pieces[0].cursor);
            assert_eq!(pieces[1].text.as_ref(), "本");
            assert_eq!(pieces[1].columns, 2);
            assert!(!pieces[1].cursor);
        }
    }

    #[test]
    fn a_block_cursor_inverts_its_cell_instead_of_dimming_it() {
        let palette = TerminalPalette::for_theme(OnyxTheme::new(true));
        let run = plain_run("x");
        // A plain piece paints the theme's default pair, and paints no background of its own.
        let piece = TerminalRunPiece {
            text: "x".into(),
            style: TerminalRunStyle::default(),
            columns: 1,
            cursor: false,
        };
        assert_eq!(
            piece_colors(&piece, palette),
            (palette.default_fg, palette.default_bg, false)
        );
        // The cursor cell swaps them, so the block is solid text colour with the glyph in the
        // background colour - and it always paints, which is what makes it visible.
        let inverted = TerminalRunPiece {
            cursor: true,
            ..piece.clone()
        };
        assert_eq!(
            piece_colors(&inverted, palette),
            (palette.default_bg, palette.default_fg, true)
        );
        // On a coloured run the block keeps the pair, so `git diff` green stays green.
        let coloured = TerminalRunPiece {
            style: TerminalRunStyle {
                fg: Color::Indexed(2),
                bg: Color::Indexed(4),
                ..TerminalRunStyle::default()
            },
            cursor: false,
            ..piece.clone()
        };
        let (fg, bg, paints) = piece_colors(&coloured, palette);
        assert_eq!(fg, palette.resolve(Color::Indexed(2), palette.default_fg));
        assert_eq!(bg, palette.resolve(Color::Indexed(4), palette.default_bg));
        assert!(paints);
        let (fg, bg, paints) = piece_colors(
            &TerminalRunPiece {
                cursor: true,
                ..coloured
            },
            palette,
        );
        assert_eq!(fg, palette.resolve(Color::Indexed(4), palette.default_bg));
        assert_eq!(bg, palette.resolve(Color::Indexed(2), palette.default_fg));
        assert!(paints);
        // The run's own columns are untouched by the split.
        assert_eq!(run.columns, 1);
    }

    #[test]
    fn the_header_keeps_the_folder_when_the_panel_is_at_its_minimum_width() {
        // From the compact threshold up the row spells the shell's name and holds both shell
        // commands.
        for width in [TERMINAL_HEADER_COMPACT_WIDTH, 480.0, 1_600.0] {
            let layout = TerminalHeaderLayout::for_width(width);
            assert!(layout.shell_label, "{width} px spells the shell name");
            assert!(
                !layout.collapsed_actions,
                "{width} px has room for Clear and Restart"
            );
        }
        // Below it the name is the icon's tooltip and Clear/Restart move into the overflow menu,
        // which is the room the folder badge needs to stay readable.
        for width in [onyx_config::MIN_TERMINAL_WIDTH, 300.0, 319.0] {
            let layout = TerminalHeaderLayout::for_width(width);
            assert!(!layout.shell_label, "{width} px keeps only the icon");
            assert!(
                layout.collapsed_actions,
                "{width} px collapses Clear and Restart"
            );
        }
        // A collapsed panel and junk widths land on the compact layout instead of panicking.
        assert!(TerminalHeaderLayout::for_width(0.0).collapsed_actions);
        assert!(TerminalHeaderLayout::for_width(f32::NAN).collapsed_actions);
    }

    #[test]
    fn a_pointer_on_a_continuation_column_selects_its_wide_glyph() {
        let cells = stored_row("ls 日本");
        // Columns: `l` 0, `s` 1, blank 2, `日` 3-4, `本` 5-6.
        assert_eq!(glyph_start_col(&cells, 0), 0);
        assert_eq!(glyph_start_col(&cells, 4), 3);
        assert_eq!(glyph_end_col(&cells, 3), 4);
        assert_eq!(glyph_end_col(&cells, 9), 9);

        assert_eq!(
            terminal_snap_to_glyph(&cells, TerminalCellPos::new(0, 4)),
            TerminalCellPos::new(0, 3)
        );

        // Double-clicking either half selects both characters in full.
        for column in [3u16, 4] {
            assert_eq!(
                terminal_word_at(&cells, TerminalCellPos::new(0, column)),
                TerminalSelection::new(TerminalCellPos::new(0, 3), TerminalCellPos::new(0, 6))
            );
        }

        // The painted rectangle covers whole glyphs, matching what a copy produces.
        let half = TerminalSelection::new(TerminalCellPos::new(0, 3), TerminalCellPos::new(0, 3));
        assert_eq!(terminal_painted_span(&cells, half, 0, 10), Some((3, 5)));
        let all = TerminalSelection::new(TerminalCellPos::new(0, 0), TerminalCellPos::new(0, 9));
        assert_eq!(terminal_painted_span(&cells, all, 0, 10), Some((0, 10)));
        assert_eq!(terminal_painted_span(&cells, all, 4, 10), None);
    }
}
