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
//! helpers below ([`group_row_runs`], [`terminal_size_for_panel`], [`run_colors`]) so it is
//! unit tested instead of clicked through.
//!
//! [`Screen`]: onyx_terminal::Screen

use crate::components::tooltip::with_tooltip;
use crate::components::{FluentButtonProps, fluent_button, fluent_chip};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_SM};
use gpui_kit::{
    AnyElement, Context, Font, FontFallbacks, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Role, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use onyx_config::TerminalDock;
use onyx_terminal::{Cell, Color, Cursor, CursorShape, TerminalSize, palette_color};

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
        _ => render_terminal_grid(explorer, focused, theme),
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

fn render_terminal_grid(explorer: &OnyxExplorer, focused: bool, theme: OnyxTheme) -> AnyElement {
    let metrics = explorer.terminal_cell_metrics;
    let cache = &explorer.terminal_rows_cache;
    let grid_size = explorer.terminal_grid_size();
    // Built once per frame: a run only clones the (Arc-backed) font, it never rebuilds the
    // fallback list.
    let font = terminal_font();

    let mut grid = div()
        .id("onyx-terminal-grid")
        .role(Role::Log)
        .aria_label("Terminal output")
        .aria_description(format!(
            "{} columns by {} rows",
            grid_size.cols, grid_size.rows
        ))
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .overflow_hidden()
        .pl(px(TERMINAL_GRID_PAD_X))
        .pr(px(TERMINAL_GRID_PAD_X))
        .pt(px(TERMINAL_GRID_PAD_Y));

    if cache.lines.is_empty() {
        grid = grid.child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child("Starting shell…"),
        );
    }

    for runs in &cache.lines {
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(px(metrics.cell_h));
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
}
