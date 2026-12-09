//! Screen grid, cell attributes, palette, scrollback.
//!
//! [`Screen`] owns two stacked buffers: the live viewport (`cols` × `rows` cells) and a
//! scrollback history of the lines that left the viewport through a scroll. The renderer
//! reads everything through [`Screen::row`] and [`Screen::cursor`]; `row(0)` is always
//! the top line of what is currently *visible*, which is a scrollback line while
//! [`Screen::scroll_offset`] is non-zero (see [`Screen::scroll`]).
//!
//! # Cell width
//!
//! Every `char` occupies exactly one cell. Wide (East-Asian) characters and emoji should
//! occupy two cells in a `wcwidth`-aware terminal, so with this model they advance one
//! cell too few: a line that mixes wide glyphs with monospaced ones will not line up, and
//! a wide glyph followed by a character still takes two render columns while the grid
//! only reserved one. Nothing overflows — no cell is ever written past the right margin —
//! but the renderer may see a `char` it cannot fit and must decide whether to clip it.
//! Moving to a real wide-character model later only requires a width function here plus a
//! continuation cell in [`Cell`]; the parser would not change shape.

use std::collections::VecDeque;
use std::iter::repeat_n;

/// Default number of scrollback lines kept behind the viewport.
pub const DEFAULT_SCROLLBACK_LINES: usize = 2_000;

/// A terminal colour as reported by SGR sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
    /// The terminal default foreground or background.
    #[default]
    Default,
    /// Index into the 256-colour xterm palette.
    Indexed(u8),
    /// Direct 24-bit colour.
    Rgb(u8, u8, u8),
}

/// One character cell with its resolved styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// Glyph drawn in this cell; `' '` for an empty cell.
    pub ch: char,
    /// Foreground colour, or [`Color::Default`] for the theme's text colour.
    pub fg: Color,
    /// Background colour, or [`Color::Default`] for the theme's background.
    pub bg: Color,
    /// Bold / increased intensity.
    pub bold: bool,
    /// Faint / decreased intensity.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
    /// Foreground and background swapped at render time.
    pub inverse: bool,
    /// Struck through.
    pub strikethrough: bool,
}

impl Cell {
    /// Builds a cell that renders `ch` with default styling.
    #[must_use]
    pub fn blank(ch: char) -> Self {
        Self {
            ch,
            fg: Color::Default,
            bg: Color::Default,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            inverse: false,
            strikethrough: false,
        }
    }
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank(' ')
    }
}

/// Shape the terminal asked for when rendering the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    /// Full cell block.
    #[default]
    Block,
    /// Vertical bar.
    Bar,
    /// Horizontal underline.
    Underline,
}

/// Cursor position inside the viewport, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// Row inside the viewport, `0` being the top visible line.
    pub row: u16,
    /// Column inside the viewport, `0` being the left margin.
    pub col: u16,
    /// Whether the cursor should be drawn; always `false` while scrolled back.
    pub visible: bool,
    /// Shape the shell requested with DECSCUSR.
    pub shape: CursorShape,
}

/// Primary buffer saved while the alternate screen is active.
#[derive(Debug)]
struct PrimaryBuffer {
    cells: Vec<Cell>,
    row: u16,
    col: u16,
    scroll_top: u16,
    scroll_bottom: u16,
    pending_wrap: bool,
}

/// Grid of styled cells plus scrollback history.
#[derive(Debug)]
pub struct Screen {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
    /// Lines that scrolled off the top of the viewport, oldest first.
    scrollback: VecDeque<Vec<Cell>>,
    scrollback_limit: usize,
    /// How many history lines the viewport is scrolled back by; `0` is the live bottom.
    scroll_offset: usize,
    cursor: Cursor,
    title: String,
    /// Whether the shell asked for bracketed paste (private mode 2004).
    bracketed_paste: bool,
    /// Whether the alternate screen buffer is showing.
    alternate: bool,
    /// Primary buffer parked while `alternate` is set.
    primary: Option<PrimaryBuffer>,
    /// A glyph filled the right margin; the *next* glyph wraps to the following line.
    pending_wrap: bool,
    /// Top margin of the scrolling region, inclusive and 0-based.
    scroll_top: u16,
    /// Bottom margin of the scrolling region, inclusive and 0-based.
    scroll_bottom: u16,
}

impl Screen {
    /// Creates a blank screen of `cols` × `rows` cells.
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            cells: vec![Cell::default(); usize::from(cols) * usize::from(rows)],
            scrollback: VecDeque::new(),
            scrollback_limit: DEFAULT_SCROLLBACK_LINES,
            scroll_offset: 0,
            cursor: Cursor {
                visible: true,
                ..Cursor::default()
            },
            title: String::new(),
            bracketed_paste: false,
            alternate: false,
            primary: None,
            pending_wrap: false,
            scroll_top: 0,
            scroll_bottom: rows - 1,
        }
    }

    /// Width of the grid in cells.
    #[must_use]
    pub fn cols(&self) -> u16 {
        self.cols
    }

    /// Height of the grid in cells.
    #[must_use]
    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// Returns one visible row, or an empty slice for a row outside the viewport.
    ///
    /// While the viewport is scrolled back the top rows are history lines, so `row(0)` is
    /// *not* the first line of the live screen until [`Screen::scroll_to_bottom`] runs.
    #[must_use]
    pub fn row(&self, row: u16) -> &[Cell] {
        if row >= self.rows {
            return &[];
        }
        if self.scroll_offset == 0 {
            return self.live_row(row);
        }
        let row = usize::from(row);
        if row < self.scroll_offset {
            let history = self.scrollback.len().saturating_sub(self.scroll_offset);
            return self
                .scrollback
                .get(history + row)
                .map_or(&[], Vec::as_slice);
        }
        let live = u16::try_from(row - self.scroll_offset).unwrap_or(0);
        self.live_row(live)
    }

    /// Cursor position, hidden while the viewport is scrolled back into history.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        let mut cursor = self.cursor;
        if self.scroll_offset > 0 {
            cursor.visible = false;
        }
        cursor
    }

    /// Window title set by the shell through OSC 0/2.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether the shell asked for bracketed paste (`CSI ? 2004 h`) and has not turned it
    /// off again.
    ///
    /// When this is `true`, the UI must wrap pasted text with
    /// [`encode_paste`](crate::input::encode_paste) so the shell receives one paste event
    /// instead of one line feed per line, which would run a multi-line paste command by
    /// command. When it is `false` the marker bytes must not be sent: a shell that never
    /// asked for them would print `200~` on its command line.
    ///
    /// The flag starts `false`, follows DECSET/DECRST `?2004`, and is cleared by RIS and by
    /// leaving the alternate screen, so a full-screen program that dies without resetting
    /// the mode cannot leave paste in a state the primary shell never asked for.
    #[must_use]
    pub fn bracketed_paste_enabled(&self) -> bool {
        self.bracketed_paste
    }

    /// Number of lines held in scrollback, capped by the scrollback limit.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// How many history lines the viewport is scrolled back by; `0` means the live bottom.
    #[must_use]
    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    /// Scrolls the viewport by `delta` lines and returns whether it moved.
    ///
    /// Negative `delta` scrolls back into history (older lines, like a wheel-up), positive
    /// scrolls towards the live bottom. The offset is clamped to
    /// `0..=scrollback_len()`, so scrolling past either end reports `false`.
    pub fn scroll(&mut self, delta: i32) -> bool {
        let limit = self.scrollback.len();
        let target = if delta < 0 {
            self.scroll_offset
                .saturating_add(delta.unsigned_abs() as usize)
        } else {
            self.scroll_offset.saturating_sub(delta as usize)
        }
        .min(limit);
        if target == self.scroll_offset {
            return false;
        }
        self.scroll_offset = target;
        true
    }

    /// Pins the viewport back to the live bottom.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    /// Limits how many history lines are kept; the oldest lines are dropped immediately.
    pub fn set_scrollback_limit(&mut self, lines: usize) {
        self.scrollback_limit = lines;
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
        }
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    /// Resizes the viewport, keeping as much content as fits.
    ///
    /// Growing pulls recent lines back out of history and pads with blanks at the top, so
    /// the live line stays at the bottom. Shrinking hands the rows that leave the top of
    /// the viewport to history when they hold content. There is no reflow: narrowing
    /// truncates the right side of every line and widening pads it, and no line is rewrapped.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        let old_cols = self.cols;
        let old_rows = self.rows;
        self.scroll_offset = 0;
        self.pending_wrap = false;

        let mut lines: Vec<Vec<Cell>> = Vec::with_capacity(usize::from(rows));
        if rows > old_rows {
            // Reclaim the newest history lines first; any shortfall is blank filler.
            let grow = usize::from(rows - old_rows);
            let pull = grow.min(self.scrollback.len());
            let start = self.scrollback.len() - pull;
            let pulled: Vec<Vec<Cell>> = self.scrollback.iter().skip(start).cloned().collect();
            for line in &pulled {
                lines.push(regrid_line(line, cols));
            }
            for _ in pull..grow {
                lines.push(vec![Cell::default(); usize::from(cols)]);
            }
            for _ in 0..pull {
                self.scrollback.pop_back();
            }
        }

        let keep_from = old_rows.saturating_sub(rows);
        if rows < old_rows && !self.alternate {
            for row in 0..keep_from {
                let line = self.live_row(row).to_vec();
                if line_has_content(&line) {
                    self.push_history(line);
                }
            }
        }
        for row in keep_from..old_rows {
            lines.push(regrid_line(self.live_row(row), cols));
        }

        let target = usize::from(cols) * usize::from(rows);
        let mut cells: Vec<Cell> = Vec::with_capacity(target);
        for line in lines {
            cells.extend(line);
        }
        cells.resize(target, Cell::default());
        self.cells = cells;

        // The content is bottom-anchored, so the cursor travels with its line.
        let shift = i32::from(rows) - i32::from(old_rows);
        let row = i32::from(self.cursor.row).saturating_add(shift);
        self.cursor.row = u16::try_from(row.clamp(0, i32::from(rows - 1))).unwrap_or(0);
        self.cursor.col = self.cursor.col.min(cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;

        if let Some(primary) = self.primary.as_mut() {
            primary.cells = regrid_cells(&primary.cells, old_cols, old_rows, cols, rows);
            primary.row = primary.row.min(rows - 1);
            primary.col = primary.col.min(cols - 1);
            primary.scroll_top = 0;
            primary.scroll_bottom = rows - 1;
            primary.pending_wrap = false;
        }

        self.cols = cols;
        self.rows = rows;
    }

    /// Writes `cell` at the cursor and advances it, wrapping at the right margin.
    ///
    /// See the module documentation about cell width: one write always consumes exactly
    /// one cell, so a wide glyph never spills past the right margin. Wrapping is deferred:
    /// after a glyph fills the last column the cursor stays there and only the next glyph
    /// wraps, so `\x1b[K` or `\r` at the margin still act on the last column.
    ///
    /// Writing any output pins the viewport back to the live bottom.
    pub(crate) fn put_cell(&mut self, cell: Cell) {
        self.scroll_offset = 0;
        if self.pending_wrap {
            self.pending_wrap = false;
            self.cursor.col = 0;
            self.cursor_mut_line_feed();
        }
        let row = self.cursor.row.min(self.rows - 1);
        let col = self.cursor.col.min(self.cols - 1);
        let index = usize::from(row) * usize::from(self.cols) + usize::from(col);
        if let Some(slot) = self.cells.get_mut(index) {
            *slot = cell;
        }
        if col + 1 >= self.cols {
            self.cursor.col = self.cols - 1;
            self.pending_wrap = true;
        } else {
            self.cursor.col = col + 1;
        }
    }

    /// Moves the cursor to `col`, clamped to the right margin.
    pub(crate) fn cursor_mut_set_col(&mut self, col: u16) {
        self.pending_wrap = false;
        self.cursor.col = col.min(self.cols - 1);
    }

    /// Moves the cursor to `row`, clamped to the last line.
    pub(crate) fn cursor_mut_set_row(&mut self, row: u16) {
        self.pending_wrap = false;
        self.cursor.row = row.min(self.rows - 1);
    }

    /// Moves the cursor to an absolute `(row, col)`, clamped to the grid.
    ///
    /// CUP/VPA are absolute: they may place the cursor outside the scrolling region
    /// because origin mode (DECOM) is not implemented.
    pub(crate) fn cursor_mut_set_position(&mut self, row: u16, col: u16) {
        self.pending_wrap = false;
        self.cursor.row = row.min(self.rows - 1);
        self.cursor.col = col.min(self.cols - 1);
    }

    /// Moves the cursor relative to its position, clamped to the grid and the margins.
    ///
    /// Vertical movement stops at the scrolling-region margins when the cursor starts
    /// inside the region, and at the screen edges otherwise.
    pub(crate) fn cursor_mut_move(&mut self, rows: i32, cols: i32) {
        self.pending_wrap = false;
        if cols != 0 {
            let col = i32::from(self.cursor.col).saturating_add(cols);
            self.cursor.col = u16::try_from(col.clamp(0, i32::from(self.cols - 1))).unwrap_or(0);
        }
        if rows != 0 {
            let low = if self.cursor.row >= self.scroll_top {
                self.scroll_top
            } else {
                0
            };
            let high = if self.cursor.row <= self.scroll_bottom {
                self.scroll_bottom
            } else {
                self.rows - 1
            };
            let row = i32::from(self.cursor.row).saturating_add(rows);
            self.cursor.row =
                u16::try_from(row.clamp(i32::from(low), i32::from(high))).unwrap_or(0);
        }
    }

    /// Moves the cursor back one column, stopping at the left margin.
    pub(crate) fn cursor_mut_backspace(&mut self) {
        self.pending_wrap = false;
        self.cursor.col = self.cursor.col.saturating_sub(1);
    }

    /// Moves the cursor down one row, scrolling the region when it leaves the bottom margin.
    ///
    /// A line that leaves the top of the viewport (not just of a sub-region) is handed to
    /// scrollback, unless the alternate screen is active.
    pub(crate) fn cursor_mut_line_feed(&mut self) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        if self.cursor.row == self.scroll_bottom {
            let into_history = self.scroll_top == 0 && !self.alternate;
            self.scroll_rows_up(
                self.scroll_top,
                self.scroll_bottom,
                1,
                into_history,
                Cell::default(),
            );
        } else if self.cursor.row + 1 < self.rows {
            self.cursor.row += 1;
        }
    }

    /// Moves the cursor up one row, scrolling the region down at the top margin (RI).
    pub(crate) fn cursor_mut_reverse_index(&mut self) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        if self.cursor.row == self.scroll_top {
            self.scroll_rows_down(self.scroll_top, self.scroll_bottom, 1, Cell::default());
        } else if self.cursor.row > 0 {
            self.cursor.row -= 1;
        }
    }

    /// Sets the scrolling region from the 0-based inclusive margins.
    ///
    /// An out-of-range region is ignored, keeping the previous one.
    pub(crate) fn set_scroll_region(&mut self, top: u16, bottom: u16) {
        if top >= bottom || bottom >= self.rows {
            return;
        }
        self.scroll_top = top;
        self.scroll_bottom = bottom;
        self.cursor_mut_set_position(0, 0);
    }

    /// Resets the margins to the whole screen.
    pub(crate) fn reset_scroll_region(&mut self) {
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    /// Scrolls the current region up by `lines`, the way SU does.
    pub(crate) fn scroll_region_up(&mut self, lines: u16) {
        let into_history = self.scroll_top == 0 && !self.alternate;
        self.scroll_rows_up(
            self.scroll_top,
            self.scroll_bottom,
            lines,
            into_history,
            Cell::default(),
        );
        self.scroll_offset = 0;
    }

    /// Scrolls the current region down by `lines`, the way SD does.
    pub(crate) fn scroll_region_down(&mut self, lines: u16) {
        self.scroll_rows_down(self.scroll_top, self.scroll_bottom, lines, Cell::default());
        self.scroll_offset = 0;
    }

    /// Erases part of the display, filling the cells with `template`.
    ///
    /// `mode` follows ED: `0` cursor to end, `1` start to cursor, `2` whole viewport,
    /// `3` the scrollback only.
    pub(crate) fn erase_in_display(&mut self, mode: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let row = self.cursor.row.min(self.rows - 1);
        let col = self.cursor.col.min(self.cols - 1);
        match mode {
            0 => {
                self.fill_row(row, col, template);
                for line in row + 1..self.rows {
                    self.clear_row(line, template);
                }
            }
            1 => {
                for line in 0..row {
                    self.clear_row(line, template);
                }
                self.fill_row_range(row, 0, col, template);
            }
            2 => {
                for line in 0..self.rows {
                    self.clear_row(line, template);
                }
            }
            3 => {
                self.scrollback.clear();
            }
            _ => {}
        }
    }

    /// Erases part of one line, filling the cells with `template`.
    ///
    /// `mode` follows EL: `0` cursor to right margin, `1` left margin to cursor,
    /// `2` the whole line.
    pub(crate) fn erase_in_line(&mut self, mode: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let row = self.cursor.row.min(self.rows - 1);
        let col = self.cursor.col.min(self.cols - 1);
        match mode {
            0 => self.fill_row(row, col, template),
            1 => self.fill_row_range(row, 0, col, template),
            2 => self.clear_row(row, template),
            _ => {}
        }
    }

    /// Erases `count` cells from the cursor without moving it (ECH).
    pub(crate) fn erase_chars(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let row = self.cursor.row.min(self.rows - 1);
        let col = self.cursor.col.min(self.cols - 1);
        let end = col.saturating_add(count).min(self.cols);
        self.fill_row_range(row, col, end.saturating_sub(1), template);
    }

    /// Inserts `count` blank cells at the cursor, pushing the rest of the line right (ICH).
    pub(crate) fn insert_chars(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let cols = usize::from(self.cols);
        let row = usize::from(self.cursor.row.min(self.rows - 1));
        let col = usize::from(self.cursor.col.min(self.cols - 1));
        let count = usize::from(count).min(cols - col);
        if count == 0 {
            return;
        }
        let start = row * cols;
        if let Some(line) = self.cells.get_mut(start..start + cols) {
            line.copy_within(col..cols - count, col + count);
            for cell in &mut line[col..col + count] {
                *cell = template;
            }
        }
    }

    /// Deletes `count` cells at the cursor, pulling the rest of the line left (DCH).
    pub(crate) fn delete_chars(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let cols = usize::from(self.cols);
        let row = usize::from(self.cursor.row.min(self.rows - 1));
        let col = usize::from(self.cursor.col.min(self.cols - 1));
        let count = usize::from(count).min(cols - col);
        if count == 0 {
            return;
        }
        let start = row * cols;
        if let Some(line) = self.cells.get_mut(start..start + cols) {
            line.copy_within(col + count..cols, col);
            for cell in &mut line[cols - count..] {
                *cell = template;
            }
        }
    }

    /// Inserts `count` blank lines at the cursor row, inside the region (IL).
    pub(crate) fn insert_lines(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        self.scroll_rows_down(self.cursor.row, self.scroll_bottom, count, template);
    }

    /// Deletes `count` lines at the cursor row, inside the region (DL).
    pub(crate) fn delete_lines(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        // Deleting a line never moves anything into history: the line is gone for good.
        self.scroll_rows_up(self.cursor.row, self.scroll_bottom, count, false, template);
    }

    /// Shows or hides the cursor (private mode 25).
    pub(crate) fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor.visible = visible;
    }

    /// Sets the cursor shape requested through DECSCUSR.
    pub(crate) fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.cursor.shape = shape;
    }

    /// Replaces the window title reported by OSC 0/2.
    pub(crate) fn set_title(&mut self, title: &str) {
        self.title.clear();
        self.title.push_str(title);
    }

    /// Enables or disables bracketed paste (private mode 2004).
    pub(crate) fn set_bracketed_paste(&mut self, enabled: bool) {
        self.bracketed_paste = enabled;
    }

    /// Enters the alternate screen buffer (private modes 47, 1047 and 1049).
    ///
    /// Kept deliberately simple: the primary buffer, its cursor position and its margins
    /// are parked while a blank alternate buffer is shown, and nothing written to the
    /// alternate buffer reaches scrollback. Leaving restores the primary buffer exactly.
    /// The cursor's visibility and shape are *not* parked, so DECSET/DECRST 25 and DECSCUSR
    /// keep working across the switch. Nested enters are ignored; a leave without a
    /// matching enter is a no-op.
    pub(crate) fn enter_alternate(&mut self) {
        if self.alternate {
            return;
        }
        self.primary = Some(PrimaryBuffer {
            cells: std::mem::take(&mut self.cells),
            row: self.cursor.row,
            col: self.cursor.col,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            pending_wrap: self.pending_wrap,
        });
        self.alternate = true;
        self.cells = vec![Cell::default(); usize::from(self.cols) * usize::from(self.rows)];
        self.cursor.row = 0;
        self.cursor.col = 0;
        self.pending_wrap = false;
        self.scroll_offset = 0;
        self.reset_scroll_region();
    }

    /// Leaves the alternate screen buffer and restores the primary one.
    ///
    /// Bracketed paste goes back to `false`: full-screen programs are the ones that switch
    /// buffers, and one that exits without sending `CSI ? 2004 l` would otherwise leave the
    /// primary shell with a paste mode it never requested.
    pub(crate) fn leave_alternate(&mut self) {
        if !self.alternate {
            return;
        }
        self.alternate = false;
        self.bracketed_paste = false;
        self.scroll_offset = 0;
        if let Some(primary) = self.primary.take() {
            self.cells = primary.cells;
            self.cursor.row = primary.row.min(self.rows - 1);
            self.cursor.col = primary.col.min(self.cols - 1);
            self.scroll_top = primary.scroll_top.min(self.rows - 1);
            self.scroll_bottom = primary.scroll_bottom.min(self.rows - 1);
            self.pending_wrap = primary.pending_wrap;
        }
    }

    /// Full reset (RIS): wipes both buffers, the title, the margins and the cursor.
    pub(crate) fn full_reset(&mut self) {
        self.alternate = false;
        self.primary = None;
        self.bracketed_paste = false;
        self.scrollback.clear();
        self.scroll_offset = 0;
        self.cells = vec![Cell::default(); usize::from(self.cols) * usize::from(self.rows)];
        self.cursor = Cursor {
            row: 0,
            col: 0,
            visible: true,
            shape: CursorShape::Block,
        };
        self.title.clear();
        self.pending_wrap = false;
        self.reset_scroll_region();
    }

    /// One visible row of the live buffer, without scrollback offset.
    fn live_row(&self, row: u16) -> &[Cell] {
        if row >= self.rows {
            return &[];
        }
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        self.cells.get(start..start + cols).unwrap_or(&[])
    }

    /// Copies `line` into scrollback, dropping the oldest lines past the limit.
    fn push_history(&mut self, line: Vec<Cell>) {
        if self.scrollback_limit == 0 {
            return;
        }
        self.scrollback.push_back(line);
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
        }
        let len = self.scrollback.len();
        if self.scroll_offset > len {
            self.scroll_offset = len;
        }
    }

    /// Scrolls the row range `top..=bottom` up by `lines`, blanking the rows that enter.
    ///
    /// Lines leaving the top are kept in scrollback only when `into_history` is set, which
    /// the caller decides from the region position and the active buffer.
    fn scroll_rows_up(
        &mut self,
        top: u16,
        bottom: u16,
        lines: u16,
        into_history: bool,
        template: Cell,
    ) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let height = usize::from(bottom - top) + 1;
        let lines = usize::from(lines).min(height);
        let start = usize::from(top) * cols;
        let region_end = (usize::from(bottom) + 1) * cols;
        for _ in 0..lines {
            if into_history {
                let line = self.cells.get(start..start + cols).map(<[Cell]>::to_vec);
                if let Some(line) = line {
                    self.push_history(line);
                }
            }
            if region_end > start + cols {
                self.cells.copy_within(start + cols..region_end, start);
            }
            let blank_start = usize::from(bottom) * cols;
            if let Some(row) = self.cells.get_mut(blank_start..region_end) {
                for cell in row {
                    *cell = template;
                }
            }
        }
    }

    /// Scrolls the row range `top..=bottom` down by `lines`, blanking the rows that enter.
    fn scroll_rows_down(&mut self, top: u16, bottom: u16, lines: u16, template: Cell) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let height = usize::from(bottom - top) + 1;
        let lines = usize::from(lines).min(height);
        let start = usize::from(top) * cols;
        let region_end = (usize::from(bottom) + 1) * cols;
        for _ in 0..lines {
            if region_end > start + cols {
                self.cells
                    .copy_within(start..region_end - cols, start + cols);
            }
            if let Some(row) = self.cells.get_mut(start..start + cols) {
                for cell in row {
                    *cell = template;
                }
            }
        }
    }

    /// Fills one row from `col` to the right margin.
    fn fill_row(&mut self, row: u16, col: u16, template: Cell) {
        self.fill_row_range(row, col, self.cols - 1, template);
    }

    /// Fills one row from `start` to `end`, both inclusive and clamped to the row.
    fn fill_row_range(&mut self, row: u16, start: u16, end: u16, template: Cell) {
        if row >= self.rows || start > end {
            return;
        }
        let cols = usize::from(self.cols);
        let base = usize::from(row) * cols;
        let start = usize::from(start).min(cols - 1);
        let end = usize::from(end).min(cols - 1);
        if let Some(cells) = self.cells.get_mut(base + start..base + end + 1) {
            for cell in cells {
                *cell = template;
            }
        }
    }

    /// Fills a whole row.
    fn clear_row(&mut self, row: u16, template: Cell) {
        if row >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let base = usize::from(row) * cols;
        if let Some(cells) = self.cells.get_mut(base..base + cols) {
            for cell in cells {
                *cell = template;
            }
        }
    }
}

/// Re-grids one line to `cols` cells, truncating or padding with blanks.
fn regrid_line(line: &[Cell], cols: u16) -> Vec<Cell> {
    let cols = usize::from(cols);
    let mut out = vec![Cell::default(); cols];
    let keep = line.len().min(cols);
    if let (Some(target), Some(source)) = (out.get_mut(..keep), line.get(..keep)) {
        target.copy_from_slice(source);
    }
    out
}

/// Re-grids a whole buffer, padding any rows beyond the source height with blanks.
fn regrid_cells(cells: &[Cell], old_cols: u16, old_rows: u16, cols: u16, rows: u16) -> Vec<Cell> {
    let old_cols = usize::from(old_cols);
    let mut out = Vec::with_capacity(usize::from(cols) * usize::from(rows));
    for row in 0..usize::from(rows) {
        if row < usize::from(old_rows) {
            let start = row * old_cols;
            let line = cells.get(start..start + old_cols).unwrap_or(&[]);
            out.extend(regrid_line(line, cols));
        } else {
            out.extend(repeat_n(Cell::default(), usize::from(cols)));
        }
    }
    let target = usize::from(cols) * usize::from(rows);
    out.resize(target, Cell::default());
    out
}

/// Whether a line holds anything worth keeping in scrollback.
fn line_has_content(line: &[Cell]) -> bool {
    line.iter()
        .any(|cell| cell.ch != ' ' || cell.fg != Color::Default || cell.bg != Color::Default)
}

/// Resolves an xterm-256 palette index to RGB.
#[must_use]
pub fn palette_color(index: u8) -> (u8, u8, u8) {
    const BASE: [(u8, u8, u8); 16] = [
        (0x0c, 0x0c, 0x0c),
        (0xc5, 0x0c, 0x1f),
        (0x14, 0xa3, 0x27),
        (0xa3, 0x7a, 0x0c),
        (0x1c, 0x5f, 0xd7),
        (0xa3, 0x1c, 0xa3),
        (0x14, 0xa3, 0xa3),
        (0xc5, 0xc5, 0xc5),
        (0x66, 0x66, 0x66),
        (0xe0, 0x3a, 0x4a),
        (0x2e, 0xc4, 0x5c),
        (0xe0, 0xc0, 0x4a),
        (0x4a, 0x8f, 0xe8),
        (0xd0, 0x5a, 0xd0),
        (0x3a, 0xd0, 0xd0),
        (0xf0, 0xf0, 0xf0),
    ];
    match index {
        0..=15 => BASE[usize::from(index)],
        16..=231 => {
            let i = u16::from(index) - 16;
            let steps = [(i / 36) % 6, (i / 6) % 6, i % 6];
            let channel = |step: u16| -> u8 {
                if step == 0 {
                    0
                } else {
                    u8::try_from(55 + step * 40).unwrap_or(255)
                }
            };
            (channel(steps[0]), channel(steps[1]), channel(steps[2]))
        }
        _ => {
            let level = 8 + (index - 232) * 10;
            (level, level, level)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(screen: &Screen, row: u16) -> String {
        let mut line: String = screen.row(row).iter().map(|cell| cell.ch).collect();
        while line.ends_with(' ') {
            line.pop();
        }
        line
    }

    /// Writes one line and moves to the next one, the way a shell ends a line.
    fn write_line(screen: &mut Screen, line: &str) {
        for ch in line.chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.cursor_mut_set_col(0);
        screen.cursor_mut_line_feed();
    }

    #[test]
    fn palette_covers_cube_and_greyscale() {
        assert_eq!(palette_color(0), (0x0c, 0x0c, 0x0c));
        assert_eq!(palette_color(16), (0, 0, 0));
        assert_eq!(palette_color(231), (255, 255, 255));
        assert_eq!(palette_color(232), (8, 8, 8));
        assert_eq!(palette_color(255), (238, 238, 238));
    }

    #[test]
    fn resize_keeps_cursor_inside_the_grid() {
        let mut screen = Screen::new(80, 24);
        screen.cursor.col = 79;
        screen.cursor.row = 23;
        screen.resize(20, 10);
        assert_eq!(screen.cols(), 20);
        assert_eq!(screen.cursor.col, 19);
        assert_eq!(screen.cursor.row, 9);
        assert_eq!(screen.row(9).len(), 20);
    }

    #[test]
    fn put_cell_writes_and_wraps_at_the_right_margin() {
        let mut screen = Screen::new(4, 2);
        for ch in "abcdef".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!(text(&screen, 0), "abcd");
        assert_eq!(text(&screen, 1), "ef");
        assert_eq!(screen.cursor().row, 1);
        assert_eq!(screen.cursor().col, 2);
    }

    #[test]
    fn wrap_is_deferred_until_the_next_glyph() {
        let mut screen = Screen::new(4, 2);
        for ch in "abcd".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // The cursor stays on the last column, so an erase still targets that cell.
        assert_eq!(screen.cursor().col, 3);
        screen.put_cell(Cell::blank('X'));
        assert_eq!(text(&screen, 0), "abcd");
        assert_eq!(text(&screen, 1), "X");
    }

    #[test]
    fn line_feed_at_the_bottom_scrolls_into_history() {
        let mut screen = Screen::new(3, 2);
        screen.put_cell(Cell::blank('a'));
        // A line feed keeps the column, exactly like a real VT; CRLF moves to column 0.
        screen.cursor_mut_set_col(0);
        screen.cursor_mut_line_feed();
        screen.put_cell(Cell::blank('b'));
        assert_eq!(text(&screen, 0), "a");
        assert_eq!(text(&screen, 1), "b");
        screen.cursor_mut_line_feed();
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(text(&screen, 0), "b");
        assert_eq!(text(&screen, 1), "");
    }

    #[test]
    fn scroll_offset_shows_history_and_hides_the_cursor() {
        let mut screen = Screen::new(3, 2);
        for line in ["one", "two", "thr", "fou"] {
            write_line(&mut screen, line);
        }
        // Every line feed after the first two scrolled, so all but the last went to history.
        assert_eq!(screen.scrollback_len(), 3);
        assert_eq!(screen.scroll_offset(), 0);
        assert_eq!(text(&screen, 0), "fou");
        assert_eq!(text(&screen, 1), "");

        assert!(screen.scroll(-1));
        assert_eq!(screen.scroll_offset(), 1);
        assert_eq!(text(&screen, 0), "thr");
        assert_eq!(text(&screen, 1), "fou");
        assert!(!screen.cursor().visible);

        assert!(screen.scroll(-10));
        assert_eq!(screen.scroll_offset(), 3);
        assert_eq!(text(&screen, 0), "one");
        assert_eq!(text(&screen, 1), "two");
        assert!(!screen.scroll(-1));

        assert!(screen.scroll(1));
        assert_eq!(screen.scroll_offset(), 2);
        screen.scroll_to_bottom();
        assert_eq!(screen.scroll_offset(), 0);
        assert!(screen.cursor().visible);
        assert_eq!(text(&screen, 0), "fou");
        assert!(!screen.scroll(1));
    }

    #[test]
    fn output_pins_the_viewport_back_to_the_bottom() {
        let mut screen = Screen::new(3, 2);
        for line in ["one", "two", "thr"] {
            write_line(&mut screen, line);
        }
        assert!(screen.scroll(-1));
        screen.put_cell(Cell::blank('x'));
        assert_eq!(screen.scroll_offset(), 0);
    }

    #[test]
    fn scrollback_respects_its_limit() {
        let mut screen = Screen::new(2, 1);
        screen.set_scrollback_limit(2);
        for _ in 0..5 {
            screen.put_cell(Cell::blank('x'));
            screen.cursor_mut_line_feed();
        }
        assert_eq!(screen.scrollback_len(), 2);
    }

    #[test]
    fn resize_pulls_history_back_and_pushes_rows_out() {
        let mut screen = Screen::new(3, 2);
        for line in ["aa", "bb", "cc"] {
            write_line(&mut screen, line);
        }
        for ch in "dd".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!(screen.scrollback_len(), 2);
        assert_eq!(text(&screen, 0), "cc");
        assert_eq!(text(&screen, 1), "dd");

        screen.resize(3, 1);
        assert_eq!(screen.rows(), 1);
        assert_eq!(text(&screen, 0), "dd");
        assert_eq!(screen.scrollback_len(), 3);

        screen.resize(3, 3);
        assert_eq!(screen.rows(), 3);
        assert_eq!(text(&screen, 0), "bb");
        assert_eq!(text(&screen, 1), "cc");
        assert_eq!(text(&screen, 2), "dd");
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(screen.cursor().row, 2);
    }

    #[test]
    fn resize_truncates_and_pads_columns() {
        let mut screen = Screen::new(6, 1);
        for ch in "abcdef".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.resize(3, 1);
        assert_eq!(text(&screen, 0), "abc");
        assert_eq!(screen.cursor().col, 2);
        screen.resize(5, 1);
        assert_eq!(text(&screen, 0), "abc");
        assert_eq!(screen.row(0).len(), 5);
    }

    #[test]
    fn alternate_screen_restores_the_primary_buffer() {
        let mut screen = Screen::new(4, 2);
        for ch in "main".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.enter_alternate();
        assert_eq!(text(&screen, 0), "");
        for ch in "alt".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.cursor_mut_line_feed();
        // The alternate buffer never feeds history.
        assert_eq!(screen.scrollback_len(), 0);
        screen.leave_alternate();
        assert_eq!(text(&screen, 0), "main");
        // "main" filled the 4-column line, so the primary cursor sits on the last column.
        assert_eq!(screen.cursor().col, 3);
    }

    #[test]
    fn scrolling_region_keeps_lines_outside_the_margins() {
        let mut screen = Screen::new(3, 4);
        screen.cursor_mut_set_position(3, 0);
        for ch in "bot".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.set_scroll_region(1, 2);
        screen.cursor_mut_set_position(2, 0);
        screen.put_cell(Cell::blank('z'));
        screen.cursor_mut_line_feed();
        assert_eq!(text(&screen, 3), "bot");
        assert_eq!(text(&screen, 2), "");
        assert_eq!(screen.scrollback_len(), 0);
    }

    #[test]
    fn bracketed_paste_starts_off_and_survives_a_buffer_switch_until_reset() {
        let mut screen = Screen::new(4, 1);
        assert!(!screen.bracketed_paste_enabled());
        screen.set_bracketed_paste(true);
        assert!(screen.bracketed_paste_enabled());
        // A plain RIS wipes the mode along with everything else.
        screen.full_reset();
        assert!(!screen.bracketed_paste_enabled());
        // Leaving the alternate screen drops it, so a crashed TUI cannot keep it on.
        screen.set_bracketed_paste(true);
        screen.enter_alternate();
        assert!(screen.bracketed_paste_enabled());
        screen.leave_alternate();
        assert!(!screen.bracketed_paste_enabled());
    }

    #[test]
    fn reset_clears_everything() {
        let mut screen = Screen::new(3, 2);
        for ch in "abc".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.cursor_mut_line_feed();
        screen.cursor_mut_line_feed();
        screen.set_title("shell");
        screen.full_reset();
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(text(&screen, 0), "");
        assert_eq!(screen.title(), "");
        assert_eq!(
            screen.cursor(),
            Cursor {
                row: 0,
                col: 0,
                visible: true,
                shape: CursorShape::Block,
            }
        );
    }

    #[test]
    fn out_of_range_rows_are_reported_as_empty() {
        let screen = Screen::new(3, 2);
        assert!(screen.row(5).is_empty());
    }
}
