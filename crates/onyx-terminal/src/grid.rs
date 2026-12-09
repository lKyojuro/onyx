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
//! A glyph occupies one column, or two when it is East-Asian wide or fullwidth, or an emoji
//! with a wide presentation. [`char_width`] owns that classification and documents the
//! ranges it covers.
//!
//! Two columns are stored as **two cells**: the glyph itself in a [`CellWidth::Wide`] cell
//! and a [`CellWidth::Continuation`] cell directly to its right that carries no character
//! of its own. Every row therefore holds exactly `cols` cells, one per column, which is what
//! lets the renderer and the selection code multiply by the column count.
//!
//! The invariant every operation in this module keeps is:
//!
//! - a [`CellWidth::Wide`] cell is always followed by a [`CellWidth::Continuation`] cell in
//!   the same row, and is never the last cell of a row;
//! - a [`CellWidth::Continuation`] cell is always preceded by a [`CellWidth::Wide`] cell,
//!   and its `ch` is a space;
//! - every other cell is [`CellWidth::Narrow`] and carries a printable character.
//!
//! Anything that could break a pair — overwriting one half, erasing one half, shifting a row
//! sideways — blanks the other half as well, so no row ever holds half a glyph. See
//! the `sanitize_line` repair pass for the first, the `put_cell` path for the second.
//!
//! # Signals the shell sends about itself
//!
//! Besides cells, the screen carries the four pieces of state a terminal needs to know where
//! the shell is and whether it is busy. They are set by the parser and only read by the UI;
//! writing cells never touches them, and every one of them is cleared by a full reset (RIS):
//!
//! - [`Screen::mouse_protocol`] and [`Screen::mouse_sgr`] say whether the program in the
//!   terminal wants mouse reports and in which encoding, so a click in the grid becomes the
//!   bytes `vim`, `htop` or `less` expect instead of a selection.
//! - [`Screen::reported_cwd`] is the directory the shell reported through OSC 7, in Windows
//!   form (drive letter, backslash separators). It is `None` until the shell says something,
//!   and a reported value survives because it describes the shell, not the grid.
//! - [`Screen::prompt_state`] is what OSC 133 last said about the prompt. A caller that writes
//!   a line must treat it as a hint only: a marker cannot distinguish "at a prompt" from
//!   "running a command" unless the shell sends `133;C`, so the UI combines it with a quiet
//!   output window.
//!
//! ## What is deliberately not modelled
//!
//! - **Combining marks are not attached** to the character before them: that needs grapheme
//!   clustering in the parser, which this crate does not do. Every combining mark is a
//!   [`CellWidth::Narrow`] cell of its own, so `e` followed by U+0301 COMBINING ACUTE takes
//!   two columns where a real terminal shows one `é`. A monospace font often draws the mark
//!   with no advance, so it usually *looks* right; the grid stays column-correct either way,
//!   it just does not fuse them.
//! - **Emoji sequences are not merged**: a family emoji written as several code points with
//!   ZWJ separators becomes several glyphs, each with its own continuation cell.
//! - Zero-width characters (ZWSP and friends) take a cell like any other narrow character.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::iter::repeat_n;
use std::path::{Path, PathBuf};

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

/// How many columns one cell occupies in the grid.
///
/// A wide glyph is stored as a pair of cells: the glyph in a [`CellWidth::Wide`] cell and a
/// [`CellWidth::Continuation`] cell next to it. A renderer must draw `Wide` across two column
/// widths and must not paint the `ch` of a `Continuation` cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellWidth {
    /// One column, the normal case: Latin, Greek, Cyrillic, box drawing, and every character
    /// [`char_width`] does not classify as wide.
    #[default]
    Narrow,
    /// The first of the two columns of a double-width glyph. Carries the glyph in
    /// [`Cell::ch`]; the column to its right is its [`CellWidth::Continuation`].
    Wide,
    /// The second column of a double-width glyph. It carries no character of its own
    /// ([`Cell::ch`] is a space) and exists only so column arithmetic stays exact; the
    /// renderer paints nothing for it.
    Continuation,
}

/// The East-Asian wide and fullwidth ranges plus the emoji ranges that take two columns.
///
/// Inclusive `(start, end)` pairs over Unicode scalar values, sorted and disjoint (asserted by
/// a unit test). The CJK part is `EastAsianWidth.txt` `W`/`F`; the emoji part is the
/// `Emoji_Presentation` ranges, i.e. single code points that render wide by default (`⭐`
/// U+2B50 counts, `☀` U+2600 is text presentation and stays narrow).
///
/// Everything outside the table is one column: Latin, Greek, Cyrillic, Hebrew, Arabic, Thai,
/// all box drawing, the East-Asian "ambiguous width" characters (they are one column in a
/// Western locale, which is what Onyx runs), combining marks, and every unassigned code
/// point.
const WIDE_RANGES: &[(u32, u32)] = &[
    (0x1100, 0x115f),   // Hangul Jamo initial consonants
    (0x231a, 0x231b),   // watch, hourglass done
    (0x2329, 0x232a),   // angle brackets (East-Asian Wide)
    (0x23e9, 0x23ec),   // fast-forward and rewind emoji
    (0x23f0, 0x23f0),   // alarm clock
    (0x23f3, 0x23f3),   // hourglass not done
    (0x25fd, 0x25fe),   // medium small squares
    (0x2614, 0x2615),   // umbrella with rain drops, hot beverage
    (0x2648, 0x2653),   // zodiac signs
    (0x267f, 0x267f),   // wheelchair symbol
    (0x2693, 0x2693),   // anchor
    (0x26a1, 0x26a1),   // high voltage
    (0x26aa, 0x26ab),   // circles
    (0x26bd, 0x26be),   // soccer ball, baseball
    (0x26c4, 0x26c5),   // snowman, sun behind cloud
    (0x26ce, 0x26ce),   // ophiuchus
    (0x26d4, 0x26d4),   // no entry
    (0x26ea, 0x26ea),   // church
    (0x26f2, 0x26f3),   // fountain, flag in hole
    (0x26f5, 0x26f5),   // sailboat
    (0x26fa, 0x26fa),   // tent
    (0x26fd, 0x26fd),   // fuel pump
    (0x2705, 0x2705),   // check mark button
    (0x270a, 0x270b),   // raised fist, raised hand
    (0x2728, 0x2728),   // sparkles
    (0x274c, 0x274c),   // cross mark
    (0x274e, 0x274e),   // negative squared cross mark
    (0x2753, 0x2755),   // question and exclamation marks
    (0x2757, 0x2757),   // heavy exclamation mark
    (0x2795, 0x2797),   // plus, minus, divide
    (0x27b0, 0x27b0),   // curly loop
    (0x27bf, 0x27bf),   // double curly loop
    (0x2b1b, 0x2b1c),   // large squares
    (0x2b50, 0x2b50),   // star
    (0x2b55, 0x2b55),   // large circle
    (0x2e80, 0x303e),   // CJK radicals, Kangxi radicals, CJK symbols and punctuation
    (0x3041, 0x33ff),   // Hiragana, Katakana, Bopomofo, Hangul compat, enclosed CJK
    (0x3400, 0x4dbf),   // CJK unified ideographs extension A
    (0x4e00, 0x9fff),   // CJK unified ideographs
    (0xa000, 0xa4cf),   // Yi syllables and radicals
    (0xa960, 0xa97f),   // Hangul Jamo extended-A
    (0xac00, 0xd7a3),   // Hangul syllables
    (0xf900, 0xfaff),   // CJK compatibility ideographs
    (0xfe10, 0xfe19),   // vertical forms
    (0xfe30, 0xfe6f),   // CJK compatibility forms, small form variants
    (0xff00, 0xff60),   // fullwidth ASCII and punctuation
    (0xffe0, 0xffe6),   // fullwidth signs
    (0x16fe0, 0x16fe4), // ideographic symbols and punctuation
    (0x16ff0, 0x16ff1), // Vietnamese alternate reading marks
    (0x17000, 0x18cd5), // Tangut, Tangut components, Khitan small script
    (0x18d00, 0x18d08), // Tangut supplement
    (0x1b000, 0x1b12f), // Kana supplement and Kana extended-A
    (0x1b170, 0x1b2ff), // Nushu
    (0x1f004, 0x1f004), // mahjong tile red dragon
    (0x1f0cf, 0x1f0cf), // playing card black joker
    (0x1f18e, 0x1f18e), // negative squared AB
    (0x1f191, 0x1f19a), // squared CL to squared VS
    (0x1f1e6, 0x1f1ff), // regional indicators (a flag is a pair of these)
    (0x1f200, 0x1f202), // squared katakana
    (0x1f210, 0x1f23b), // squared CJK ideographs
    (0x1f240, 0x1f248), // tortoise shell bracketed CJK
    (0x1f250, 0x1f251), // circled ideographs
    (0x1f260, 0x1f265), // rounded symbols
    (0x1f300, 0x1f320), // weather, landscape and animal emoji
    (0x1f32d, 0x1f335), // food emoji
    (0x1f337, 0x1f37c), // plants, fruit, drinks
    (0x1f37e, 0x1f393), // celebration and music emoji
    (0x1f3a0, 0x1f3ca), // fairground, sport and building emoji
    (0x1f3cf, 0x1f3d3), // sport emoji
    (0x1f3e0, 0x1f3f0), // buildings
    (0x1f3f4, 0x1f3f4), // black flag
    (0x1f3f8, 0x1f43e), // more sport, animals
    (0x1f440, 0x1f440), // eyes
    (0x1f442, 0x1f4fc), // body parts, people, objects
    (0x1f4ff, 0x1f53d), // more objects and symbols
    (0x1f54b, 0x1f54e), // religious symbols
    (0x1f550, 0x1f567), // clock faces
    (0x1f57a, 0x1f57a), // dancing man
    (0x1f595, 0x1f596), // hand gestures
    (0x1f5a4, 0x1f5a4), // black heart
    (0x1f5fb, 0x1f64f), // landmarks and emoticons
    (0x1f680, 0x1f6c5), // transport and map symbols
    (0x1f6cc, 0x1f6cc), // person in bed
    (0x1f6d0, 0x1f6d2), // more transport
    (0x1f6d5, 0x1f6d7), // more transport
    (0x1f6dc, 0x1f6df), // wireless and transit symbols
    (0x1f6eb, 0x1f6ec), // airplane departure and arrival
    (0x1f6f4, 0x1f6fc), // more transport
    (0x1f7e0, 0x1f7eb), // coloured circles and squares
    (0x1f7f0, 0x1f7f0), // heavy equals sign
    (0x1f90c, 0x1f93a), // supplemental symbols and pictographs
    (0x1f93c, 0x1f945), // more supplemental symbols
    (0x1f947, 0x1f9ff), // medals, food, faces, symbols
    (0x1fa70, 0x1fa7c), // symbols and pictographs extended-A
    (0x1fa80, 0x1fa88), // more extended-A
    (0x1fa90, 0x1fabd), // more extended-A
    (0x1fabf, 0x1fac5), // more extended-A
    (0x1face, 0x1fadb), // more extended-A
    (0x1fae0, 0x1fae8), // more extended-A
    (0x1faf0, 0x1faf8), // more extended-A
];

/// Column width of one `char`: [`CellWidth::Wide`] for the ranges in the table above,
/// [`CellWidth::Narrow`] for everything else.
///
/// This is the single place that decides how many columns a glyph takes, so the cell model,
/// the renderer and the selection code all agree. Characters this function does not know are
/// narrow rather than guessed: a wrong guess shifts every following cell on the line.
///
/// Combining marks are narrow, i.e. they get a cell of their own instead of being attached to
/// the character before them; see the module documentation.
#[must_use]
pub fn char_width(ch: char) -> CellWidth {
    let code = ch as u32;
    // Everything below the first wide range is narrow; this keeps the common case cheap.
    if code < 0x1100 {
        return CellWidth::Narrow;
    }
    let found = WIDE_RANGES.binary_search_by(|&(start, end)| {
        if code < start {
            Ordering::Greater
        } else if code > end {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    });
    match found {
        Ok(_) => CellWidth::Wide,
        Err(_) => CellWidth::Narrow,
    }
}

/// One character cell with its resolved styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// Glyph drawn in this cell; `' '` for an empty cell and for a continuation cell.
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
    /// How many columns this cell occupies; see [`CellWidth`].
    pub width: CellWidth,
}

impl Cell {
    /// Builds a narrow cell that renders `ch` with default styling.
    ///
    /// The width is [`CellWidth::Narrow`] even for a wide glyph: the width is derived from the
    /// character when it is written to a screen, so a wide glyph always gets its continuation
    /// cell and can never be stored as half a pair.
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
            width: CellWidth::Narrow,
        }
    }

    /// Whether this cell is the second column of a wide glyph.
    ///
    /// Such a cell carries no character: a renderer, a selection copy or a search must skip it
    /// or advance over it, never paint or emit its `ch`.
    #[must_use]
    pub fn is_continuation(&self) -> bool {
        self.width == CellWidth::Continuation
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

/// Which mouse reports the program in the terminal asked for.
///
/// Follows DEC private modes `?9`, `?1000`, `?1002` and `?1003` and defaults to
/// [`MouseProtocol::Off`], where the UI must treat a click in the grid as a selection and send
/// nothing. Every other value means the program wants mouse events instead: a click must then
/// be encoded with `crate::mouse::encode_mouse`, in the SGR form when [`Screen::mouse_sgr`] is
/// set and the legacy X10 form otherwise. A program that asked for reporting does not read the
/// keyboard for pointer input, so a click that is not forwarded leaves `vim`, `htop` or `less`
/// looking frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseProtocol {
    /// No reporting: the parser has neither seen an enabling mode nor kept one, or the program
    /// turned reporting off again. Clicks belong to the UI.
    #[default]
    Off,
    /// `?9`: report the press of a button only, with no release and no motion.
    X10,
    /// `?1000`: report button presses and releases.
    Button,
    /// `?1002` (drag) and `?1003` (any motion), reported as the same value: for now every
    /// pointer movement over the grid is reported while this is set, whether or not a button is
    /// held down, because telling drag from hover costs a second flag the UI does not use yet.
    AnyMotion,
}

/// Where the shell says it is: sitting at its prompt, or running a command.
///
/// Set by the OSC 133 markers of the shell integration, defaults to [`PromptState::Unknown`]
/// because most shells never send them. The UI may write a `cd` into the session only in
/// [`PromptState::Ready`]; in [`PromptState::Running`] the bytes would land on the command's
/// stdin, and in [`PromptState::Unknown`] the UI is on its own (it has no marker to trust, so
/// the old output-silence heuristic applies).
///
/// Ordinary output never changes this value: only an explicit marker does, so a program that
/// prints a lot does not look busy and a quiet long-running command does not look idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptState {
    /// The shell sent no marker yet, or a reset wiped the last one.
    #[default]
    Unknown,
    /// The shell is sitting at a prompt: the last marker was `A`, `B` or `D`. Writing a line
    /// here runs it as a command.
    Ready,
    /// A command line was accepted and is executing: the last marker was `C`. Anything written
    /// here goes to that command's stdin.
    Running,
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
///
/// Everything a full-screen program must not take with it when it exits is parked here and put
/// back on leave: the cells, the cursor, the margins, the wrap flag, and the input modes the
/// shell set *before* the program started — bracketed paste and mouse reporting belong to the
/// shell's prompt, not to the program that borrowed the screen.
#[derive(Debug)]
struct PrimaryBuffer {
    cells: Vec<Cell>,
    wraps: Vec<bool>,
    row: u16,
    col: u16,
    scroll_top: u16,
    scroll_bottom: u16,
    pending_wrap: bool,
    bracketed_paste: bool,
    mouse_protocol: MouseProtocol,
    mouse_sgr: bool,
}

impl PrimaryBuffer {
    /// Bottom-anchors the parked buffer at `rows` rows; the column count does not change.
    fn resize_rows(&mut self, cols: u16, rows: u16) {
        let cells = std::mem::take(&mut self.cells);
        let wraps = std::mem::take(&mut self.wraps);
        (self.cells, self.wraps) = anchor_rows(cells, wraps, cols, rows);
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.pending_wrap = false;
    }
}

/// One grid line plus the flag that says whether the next line continues it.
#[derive(Debug, Clone)]
struct Line {
    cells: Vec<Cell>,
    /// `true` when the line was wrapped at the right margin and the next line is the rest of
    /// the same logical line, `false` when a line feed really ended it.
    ///
    /// Reflow needs this: only a soft wrap may be undone again, a hard line break must stay.
    soft_wrap: bool,
}

impl Line {
    /// A line of `cols` blank cells that does not continue onto the next row.
    fn blank(cols: usize) -> Self {
        Self {
            cells: vec![Cell::default(); cols],
            soft_wrap: false,
        }
    }
}

/// Where the cursor sits inside the line list a reflow works on.
#[derive(Debug, Clone, Copy, Default)]
struct CursorSpot {
    /// Index of the line, counted over history and viewport together.
    line: usize,
    /// Column inside that line.
    col: usize,
}

/// Grid of styled cells plus scrollback history.
#[derive(Debug)]
pub struct Screen {
    cols: u16,
    rows: u16,
    cells: Vec<Cell>,
    /// Per-row flag: the row continues onto the row below (see [`Line::soft_wrap`]).
    wraps: Vec<bool>,
    /// Lines that scrolled off the top of the viewport, oldest first.
    scrollback: VecDeque<Line>,
    scrollback_limit: usize,
    /// How many history lines the viewport is scrolled back by; `0` is the live bottom.
    scroll_offset: usize,
    cursor: Cursor,
    title: String,
    /// Whether the shell asked for bracketed paste (private mode 2004).
    bracketed_paste: bool,
    /// Which mouse reports the program asked for (private modes 9, 1000, 1002, 1003).
    mouse_protocol: MouseProtocol,
    /// Whether mouse reports use the SGR encoding (private mode 1006).
    mouse_sgr: bool,
    /// What the shell last said about its prompt (OSC 133).
    prompt_state: PromptState,
    /// Directory the shell reported through OSC 7, already in Windows form.
    reported_cwd: Option<PathBuf>,
    /// Whether autowrap (DECAWM, `?7`) is on; it starts on and only `?7l` turns it off.
    autowrap: bool,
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
            wraps: vec![false; usize::from(rows)],
            scrollback: VecDeque::new(),
            scrollback_limit: DEFAULT_SCROLLBACK_LINES,
            scroll_offset: 0,
            cursor: Cursor {
                visible: true,
                ..Cursor::default()
            },
            title: String::new(),
            bracketed_paste: false,
            mouse_protocol: MouseProtocol::Off,
            mouse_sgr: false,
            prompt_state: PromptState::Unknown,
            reported_cwd: None,
            autowrap: true,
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
    /// The slice always holds exactly [`Screen::cols`] cells, one per column, so a wide glyph
    /// occupies its [`CellWidth::Wide`] cell and the [`CellWidth::Continuation`] cell right
    /// next to it. While the viewport is scrolled back the top rows are history lines, so
    /// `row(0)` is *not* the first line of the live screen until [`Screen::scroll_to_bottom`]
    /// runs.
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
                .map_or(&[], |line| line.cells.as_slice());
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
    /// The flag starts `false` and follows DECSET/DECRST `?2004`. It is cleared by RIS, and it
    /// travels with the primary buffer across a full-screen program: a program that leaves it
    /// alone gives back the value the shell set, and one that changed it inside its own buffer
    /// loses that change when it exits.
    #[must_use]
    pub fn bracketed_paste_enabled(&self) -> bool {
        self.bracketed_paste
    }

    /// Which mouse reports the program in the terminal wants, from DECSET/DECRST `?9`, `?1000`,
    /// `?1002` and `?1003`.
    ///
    /// [`MouseProtocol::Off`] means the program never asked, so a click in the grid is a
    /// selection and no bytes are sent. Otherwise the UI must encode the event with
    /// `crate::mouse::encode_mouse` and write the result to the session, in the SGR encoding
    /// when [`Screen::mouse_sgr`] is set. Whether the protocol reports motion is what tells the
    /// UI to also feed pointer movement; see [`MouseProtocol`].
    ///
    /// The mode is *not* cleared by writing text, by a resize or by scrolling, and it is not
    /// cleared by leaving the alternate screen either: it is parked with the primary buffer, so a
    /// full-screen program that dies without its own DECRST cannot take the shell's reporting
    /// away, and one that turned reporting on invisibly cannot leave it behind. RIS clears it.
    #[must_use]
    pub fn mouse_protocol(&self) -> MouseProtocol {
        self.mouse_protocol
    }

    /// Whether mouse reports use the SGR encoding (`CSI ? 1006 h`) instead of the legacy X10
    /// one.
    ///
    /// SGR is what every current program asks for and the only form that survives a grid wider
    /// than 223 columns or taller than 223 rows, because it carries the coordinates as decimal
    /// text; the legacy form packs them into single bytes. `false` means the program either
    /// asked for nothing or asked for the legacy form, which `crate::mouse::encode_mouse`
    /// emits.
    #[must_use]
    pub fn mouse_sgr(&self) -> bool {
        self.mouse_sgr
    }

    /// Where the shell says it is, from the OSC 133 prompt markers.
    ///
    /// A hint, not a permission: [`PromptState::Ready`] additionally needs quiet output before
    /// a caller may write a line, because a running command also reports `Ready` until the
    /// shell sends `133;C`. [`PromptState::Running`] never authorises a write.
    #[must_use]
    pub fn prompt_state(&self) -> PromptState {
        self.prompt_state
    }

    /// The working directory the shell reported through OSC 7, or `None` while it has not
    /// reported one.
    ///
    /// The path is already in Windows form: a drive letter, backslash separators, and `%XX`
    /// escapes decoded, e.g. `C:\Users\me`. Only a drive-qualified path is ever accepted — a
    /// report on another machine's share (`file://host/share`) or one without a drive letter
    /// (`file:///etc`) is not something this terminal can turn into a local directory, so such a
    /// report leaves the previous value in place. The UI shows this value in the panel header
    /// instead of the folder it remembers, and clears its own guess only when a value arrives.
    #[must_use]
    pub fn reported_cwd(&self) -> Option<&Path> {
        self.reported_cwd.as_deref()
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

    /// Resizes the viewport and reflows the content to the new width.
    ///
    /// # Reflow
    ///
    /// A change of width rewraps instead of truncating or padding: the scrollback and the
    /// viewport are joined into logical lines, split again at the new right margin, and split
    /// back into history and viewport, bottom-anchored. Nothing a program wrote is dropped or
    /// duplicated, so narrowing and widening again gives the original lines back.
    ///
    /// - A logical line ends where the program sent a line break; a wrap at the right margin
    ///   is a *soft* wrap and is undone, which is why the screen keeps a per-row wrap flag.
    /// - A wide glyph that would land on the last column moves whole to the next line,
    ///   leaving that column blank (the same rule the write path uses), so a glyph is never
    ///   split across two lines.
    /// - The cursor stays on the same character: its offset inside its logical line is mapped
    ///   through the new breaks. If that line ended up in history (it is more than a
    ///   viewport-height above the bottom), the cursor is clamped to the top visible row.
    /// - The scrollback limit still applies; the oldest lines are dropped first. Blank lines
    ///   that would end up at the oldest end are dropped instead of kept, so a resize cannot
    ///   fill the history with empty rows.
    ///
    /// What reflow cannot restore is documented and accepted:
    ///
    /// - trailing blank cells are trimmed before a line is split again, because the padding a
    ///   program never wrote is indistinguishable from spaces it did write. A line therefore
    ///   loses trailing spaces, which are invisible anyway;
    /// - a tab is a cursor jump and stays a jump; it is not expanded into spaces, so a line
    ///   wider than the new margin still holds the jump instead of the tab's stops;
    /// - a wide glyph on a one-column grid has to be stored as a narrow cell, which loses its
    ///   width for good;
    /// - an erase that starts at the first column clears that row's soft-wrap flag, because a
    ///   line whose beginning is gone no longer belongs to the line above it.
    ///
    /// While the alternate screen is active the visible buffer is only re-gridded (truncated
    /// or padded), because a full-screen program redraws itself after a resize and inventing
    /// line breaks inside its drawing would show garbage for a frame. The parked primary
    /// buffer and the scrollback it owns are reflowed as usual.
    ///
    /// A change of height alone keeps the previous behaviour: growing pulls recent lines back
    /// out of history and pads with blanks at the top, shrinking hands rows that leave the top
    /// of the viewport to history when they hold content. The history belongs to the primary
    /// screen, so while the alternate screen shows a height change only pads.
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

        if cols == old_cols {
            self.resize_rows(rows);
        } else if self.alternate {
            // A full-screen program repaints itself: re-grid the visible buffer only.
            let cursor_row = self.cursor.row.min(rows - 1);
            let cursor_col = self.cursor.col.min(cols - 1);
            self.cells = regrid_cells(&self.cells, old_cols, old_rows, cols, rows);
            self.wraps = vec![false; usize::from(rows)];
            self.cursor.row = cursor_row;
            self.cursor.col = cursor_col;
            self.reflow_primary(cols, rows);
        } else {
            self.reflow_primary(cols, rows);
        }

        self.cols = cols;
        self.rows = rows;
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
    }

    /// Writes `cell` at the cursor and advances it, wrapping at the right margin.
    ///
    /// The width of the glyph comes from [`char_width`], not from the incoming cell: a wide
    /// glyph is written as a [`CellWidth::Wide`] cell plus a [`CellWidth::Continuation`] cell,
    /// and when only one column is left at the right margin the whole glyph moves to the next
    /// line instead of being split. Nothing is ever written past the right margin, and a cell
    /// that was half of another glyph has its other half blanked.
    ///
    /// Wrapping is deferred: after a glyph fills the last column the cursor stays there and
    /// only the next glyph wraps, so `\x1b[K` or `\r` at the margin still act on the last
    /// column. With autowrap off (DECAWM, `?7l`) nothing wraps: the last column keeps being
    /// overwritten.
    ///
    /// Writing any output pins the viewport back to the live bottom.
    pub(crate) fn put_cell(&mut self, cell: Cell) {
        self.scroll_offset = 0;
        if self.pending_wrap {
            self.wrap_to_next_line();
        }
        let mut cell = cell;
        let wide = char_width(cell.ch) == CellWidth::Wide;
        if wide && self.cursor.col + 1 >= self.cols {
            if self.autowrap && self.cursor.col > 0 {
                // A wide glyph needs two neighbouring columns on one row: move it whole.
                self.wrap_to_next_line();
            } else {
                // Autowrap off, or a grid only one column wide: keep the glyph where it is and
                // let it be stored as a narrow cell rather than wrapping forever.
                self.cursor.col = self.cols.saturating_sub(2);
            }
        }
        let row = self.cursor.row.min(self.rows - 1);
        let col = self.cursor.col.min(self.cols - 1);
        let fits = wide && col + 1 < self.cols;
        cell.width = if fits {
            CellWidth::Wide
        } else {
            CellWidth::Narrow
        };
        // Never leave half a glyph behind: blank whatever shared a pair with this column.
        self.detach(row, col);
        if fits {
            self.detach(row, col + 1);
        }
        self.write_cell(row, col, cell);
        if fits {
            self.write_cell(row, col + 1, continuation_of(cell));
        }
        let next = if fits { col + 2 } else { col + 1 };
        if next >= self.cols {
            self.cursor.col = self.cols - 1;
            self.pending_wrap = self.autowrap;
        } else {
            self.cursor.col = next;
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
    /// CUP/VPA are absolute: they may place the cursor outside the scrolling region because
    /// origin mode (DECOM) is not implemented.
    pub(crate) fn cursor_mut_set_position(&mut self, row: u16, col: u16) {
        self.pending_wrap = false;
        self.cursor.row = row.min(self.rows - 1);
        self.cursor.col = col.min(self.cols - 1);
    }

    /// Moves the cursor relative to its position, clamped to the grid and the margins.
    ///
    /// Vertical movement stops at the scrolling-region margins when the cursor starts inside
    /// the region, and at the screen edges otherwise.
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
    /// A line that leaves the top of the *screen* is handed to scrollback, unless the alternate
    /// screen is active. Only a region that reaches the last row can do that: a program that
    /// boxed itself in with DECSTBM (`ESC[1;3r` on a tall screen) scrolls inside its own region
    /// and nothing has been scrolled past, so its rows must not become history.
    pub(crate) fn cursor_mut_line_feed(&mut self) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        if self.cursor.row == self.scroll_bottom {
            let into_history = self.region_reaches_the_bottom();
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

    /// Whether the scrolling region starts at the top row and ends on the last row.
    ///
    /// That is the only shape in which a row leaving the top of the region also leaves the
    /// screen, i.e. becomes a scrollback line; see [`Screen::scroll_rows_up`]. A partial region
    /// (`ESC[1;3r` on a six-row screen) is a box a program scrolls inside, and a row that leaves
    /// its top is simply overwritten. The alternate screen never feeds history either: a
    /// full-screen program owns its buffer and a line of it is not output the user scrolled
    /// past.
    fn region_reaches_the_bottom(&self) -> bool {
        self.scroll_top == 0 && self.scroll_bottom + 1 >= self.rows && !self.alternate
    }

    /// Scrolls the current region up by `lines`, the way SU does.
    ///
    /// The rule for history is the same as on a line feed: only a region that reaches the last
    /// row pushes its top rows into scrollback, because only then have they left the screen.
    pub(crate) fn scroll_region_up(&mut self, lines: u16) {
        let into_history = self.region_reaches_the_bottom();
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
    /// `mode` follows ED: `0` cursor to end, `1` start to cursor, `2` whole viewport, `3` the
    /// scrollback only.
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
    /// `mode` follows EL: `0` cursor to right margin, `1` left margin to cursor, `2` the whole
    /// line.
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
    ///
    /// Shifting a row sideways can cut a wide glyph in half; the repair pass blanks whichever
    /// half lost its partner.
    pub(crate) fn insert_chars(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let cols = usize::from(self.cols);
        let row = self.cursor.row.min(self.rows - 1);
        let col = usize::from(self.cursor.col.min(self.cols - 1));
        let count = usize::from(count).min(cols - col);
        if count == 0 {
            return;
        }
        let start = usize::from(row) * cols;
        if let Some(line) = self.cells.get_mut(start..start + cols) {
            line.copy_within(col..cols - count, col + count);
            for cell in &mut line[col..col + count] {
                *cell = template;
            }
            sanitize_line(line);
        }
        if col == 0 {
            self.set_wrap_flag(row, false);
        }
    }

    /// Deletes `count` cells at the cursor, pulling the rest of the line left (DCH).
    ///
    /// Shifting a row sideways can cut a wide glyph in half; the repair pass blanks whichever
    /// half lost its partner.
    pub(crate) fn delete_chars(&mut self, count: u16, template: Cell) {
        self.pending_wrap = false;
        self.scroll_offset = 0;
        let cols = usize::from(self.cols);
        let row = self.cursor.row.min(self.rows - 1);
        let col = usize::from(self.cursor.col.min(self.cols - 1));
        let count = usize::from(count).min(cols - col);
        if count == 0 {
            return;
        }
        let start = usize::from(row) * cols;
        if let Some(line) = self.cells.get_mut(start..start + cols) {
            line.copy_within(col + count..cols, col);
            for cell in &mut line[cols - count..] {
                *cell = template;
            }
            sanitize_line(line);
        }
        if col == 0 {
            self.set_wrap_flag(row, false);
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

    /// Turns autowrap on or off (DECAWM, private mode 7).
    ///
    /// With autowrap off a glyph written at the right margin replaces the last column and never
    /// moves the cursor to the next line; a wide glyph is then clamped one column to the left
    /// so it still fits. Reflow is unaffected: it always rewraps.
    pub(crate) fn set_autowrap(&mut self, enabled: bool) {
        self.autowrap = enabled;
        if !enabled {
            self.pending_wrap = false;
        }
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

    /// Sets the mouse protocol reported by DECSET/DECRST (`?9`, `?1000`, `?1002`, `?1003`).
    pub(crate) fn set_mouse_protocol(&mut self, protocol: MouseProtocol) {
        self.mouse_protocol = protocol;
    }

    /// Chooses the SGR mouse encoding (`?1006`).
    pub(crate) fn set_mouse_sgr(&mut self, enabled: bool) {
        self.mouse_sgr = enabled;
    }

    /// Records the prompt state an OSC 133 marker reported.
    pub(crate) fn set_prompt_state(&mut self, state: PromptState) {
        self.prompt_state = state;
    }

    /// Records the working directory an OSC 7 report carried, already decoded.
    pub(crate) fn set_reported_cwd(&mut self, cwd: PathBuf) {
        self.reported_cwd = Some(cwd);
    }

    /// Enters the alternate screen buffer (private modes 47, 1047 and 1049).
    ///
    /// Kept deliberately simple: the primary buffer, its cursor position, its margins, its wrap
    /// flags and the input modes the shell asked for — bracketed paste and mouse reporting — are
    /// parked while a blank alternate buffer is shown, and nothing written to the alternate
    /// buffer reaches scrollback. Leaving restores the primary buffer exactly. The cursor's
    /// visibility and shape are *not* parked, so DECSET/DECRST 25 and DECSCUSR keep working
    /// across the switch. Nested enters are ignored; a leave without a matching enter is a
    /// no-op.
    pub(crate) fn enter_alternate(&mut self) {
        if self.alternate {
            return;
        }
        self.primary = Some(PrimaryBuffer {
            cells: std::mem::take(&mut self.cells),
            wraps: std::mem::take(&mut self.wraps),
            row: self.cursor.row,
            col: self.cursor.col,
            scroll_top: self.scroll_top,
            scroll_bottom: self.scroll_bottom,
            pending_wrap: self.pending_wrap,
            bracketed_paste: self.bracketed_paste,
            mouse_protocol: self.mouse_protocol,
            mouse_sgr: self.mouse_sgr,
        });
        self.alternate = true;
        self.cells = vec![Cell::default(); usize::from(self.cols) * usize::from(self.rows)];
        self.wraps = vec![false; usize::from(self.rows)];
        self.cursor.row = 0;
        self.cursor.col = 0;
        self.pending_wrap = false;
        self.scroll_offset = 0;
        self.reset_scroll_region();
    }

    /// Leaves the alternate screen buffer and restores the primary one.
    ///
    /// Bracketed paste, the mouse protocol and its encoding come back exactly as they were when
    /// the alternate screen was entered. That is what the shell needs: it turns paste mode and
    /// mouse reporting on at its prompt and expects to still have them afterwards, so a paste
    /// after `vim` exits is still one bracketed paste, and a click still becomes a report instead
    /// of a selection. A mode the full-screen program set *inside* its own buffer is dropped with
    /// that buffer, which is the other half of the same rule: the program cannot leave anything
    /// behind for a shell that never asked for it. RIS ([`Screen::full_reset`]) still clears all
    /// three. The prompt state and the reported directory are kept either way — they describe
    /// the shell, which is still the same shell after a full-screen program ran and exited.
    pub(crate) fn leave_alternate(&mut self) {
        if !self.alternate {
            return;
        }
        self.alternate = false;
        self.scroll_offset = 0;
        match self.primary.take() {
            Some(primary) => {
                self.cells = primary.cells;
                self.wraps = primary.wraps;
                self.cursor.row = primary.row.min(self.rows - 1);
                self.cursor.col = primary.col.min(self.cols - 1);
                self.scroll_top = primary.scroll_top.min(self.rows - 1);
                self.scroll_bottom = primary.scroll_bottom.min(self.rows - 1);
                self.pending_wrap = primary.pending_wrap;
                self.bracketed_paste = primary.bracketed_paste;
                self.mouse_protocol = primary.mouse_protocol;
                self.mouse_sgr = primary.mouse_sgr;
            }
            // Unreachable: `enter_alternate` always parks a buffer. Clearing the modes is still
            // the safe guess, because they are the ones that send bytes to the shell.
            None => {
                self.bracketed_paste = false;
                self.mouse_protocol = MouseProtocol::Off;
                self.mouse_sgr = false;
            }
        }
    }

    /// Full reset (RIS): wipes both buffers, the title, the margins and the cursor.
    ///
    /// The four shell signals go back to their defaults as well: no mouse reporting, no SGR
    /// encoding, no prompt state and no reported directory. A reset may have been requested by
    /// a program that is about to exit, so nothing the previous shell said about itself is
    /// carried into the next prompt.
    pub(crate) fn full_reset(&mut self) {
        self.alternate = false;
        self.primary = None;
        self.bracketed_paste = false;
        self.mouse_protocol = MouseProtocol::Off;
        self.mouse_sgr = false;
        self.prompt_state = PromptState::Unknown;
        self.reported_cwd = None;
        self.autowrap = true;
        self.scrollback.clear();
        self.scroll_offset = 0;
        self.cells = vec![Cell::default(); usize::from(self.cols) * usize::from(self.rows)];
        self.wraps = vec![false; usize::from(self.rows)];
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

    /// Resizes the viewport height without touching the column layout.
    fn resize_rows(&mut self, rows: u16) {
        let old_rows = self.rows;
        if rows == old_rows {
            return;
        }
        let cols = usize::from(self.cols);
        let mut lines: Vec<Line> = Vec::with_capacity(usize::from(rows));
        if rows > old_rows {
            // Reclaim the newest history lines first; any shortfall is blank filler. The
            // history belongs to the primary screen, so while the alternate screen shows it is
            // not pulled into a full-screen program's buffer - it stays where leaving the
            // alternate screen will find it.
            let grow = usize::from(rows - old_rows);
            let pull = if self.alternate {
                0
            } else {
                grow.min(self.scrollback.len())
            };
            let start = self.scrollback.len() - pull;
            lines.extend(self.scrollback.drain(start..));
            for _ in pull..grow {
                lines.push(Line::blank(cols));
            }
        }

        let keep_from = old_rows.saturating_sub(rows);
        if rows < old_rows && !self.alternate {
            for row in 0..keep_from {
                let line = self.live_line(row);
                if line_has_content(&line.cells) {
                    self.push_history(line);
                }
            }
        }
        for row in keep_from..old_rows {
            lines.push(self.live_line(row));
        }
        self.set_lines(lines, rows);

        // The content is bottom-anchored, so the cursor travels with its line.
        let shift = i32::from(rows) - i32::from(old_rows);
        let row = i32::from(self.cursor.row).saturating_add(shift);
        self.cursor.row = u16::try_from(row.clamp(0, i32::from(rows - 1))).unwrap_or(0);
        self.cursor.col = self.cursor.col.min(self.cols - 1);

        if let Some(primary) = self.primary.as_mut() {
            primary.resize_rows(self.cols, rows);
        }
    }

    /// Reflows the primary screen — its history line and its viewport — to `cols` × `rows`.
    ///
    /// The visible buffer is the primary one unless the alternate screen is active, in which
    /// case the parked primary buffer (and the history it owns) is reflowed instead.
    fn reflow_primary(&mut self, cols: u16, rows: u16) {
        let mut parked = self.primary.take();
        let history: Vec<Line> = self.scrollback.drain(..).collect();
        let history_len = history.len();
        let (old_cells, old_wraps, spot) = match parked.as_mut() {
            Some(primary) => (
                std::mem::take(&mut primary.cells),
                std::mem::take(&mut primary.wraps),
                CursorSpot {
                    line: history_len + usize::from(primary.row),
                    col: usize::from(primary.col),
                },
            ),
            None => (
                std::mem::take(&mut self.cells),
                std::mem::take(&mut self.wraps),
                CursorSpot {
                    line: history_len + usize::from(self.cursor.row),
                    col: usize::from(self.cursor.col),
                },
            ),
        };
        let view = to_lines(old_cells, old_wraps, self.cols);
        let (new_history, new_view, new_spot) = reflow_set(
            history,
            view,
            usize::from(cols),
            usize::from(rows),
            self.scrollback_limit,
            spot,
        );
        self.scrollback = new_history;
        let (cells, wraps) = flatten(new_view, cols, rows);
        match parked.as_mut() {
            Some(primary) => {
                primary.cells = cells;
                primary.wraps = wraps;
                primary.row = u16::try_from(new_spot.line).unwrap_or(0).min(rows - 1);
                primary.col = u16::try_from(new_spot.col).unwrap_or(0).min(cols - 1);
                primary.scroll_top = 0;
                primary.scroll_bottom = rows - 1;
                primary.pending_wrap = false;
            }
            None => {
                self.cells = cells;
                self.wraps = wraps;
                self.cursor.row = u16::try_from(new_spot.line).unwrap_or(0).min(rows - 1);
                self.cursor.col = u16::try_from(new_spot.col).unwrap_or(0).min(cols - 1);
            }
        }
        self.primary = parked;
    }

    /// Wraps to the next line because the current one is full.
    ///
    /// The row that is being left is marked as a soft wrap so a later resize can undo the
    /// break, and `pending_wrap` is cleared before the line feed.
    fn wrap_to_next_line(&mut self) {
        self.pending_wrap = false;
        let row = self.cursor.row.min(self.rows - 1);
        self.set_wrap_flag(row, true);
        self.cursor.col = 0;
        self.cursor_mut_line_feed();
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

    /// One visible row of the live buffer plus its wrap flag.
    fn live_line(&self, row: u16) -> Line {
        Line {
            cells: self.live_row(row).to_vec(),
            soft_wrap: self.wrap_flag(row),
        }
    }

    /// Mutable access to one live row.
    fn line_mut(&mut self, row: u16) -> Option<&mut [Cell]> {
        if row >= self.rows {
            return None;
        }
        let cols = usize::from(self.cols);
        let start = usize::from(row) * cols;
        self.cells.get_mut(start..start + cols)
    }

    /// Whether the row continues onto the row below.
    fn wrap_flag(&self, row: u16) -> bool {
        self.wraps.get(usize::from(row)).copied().unwrap_or(false)
    }

    /// Sets the wrap flag of one row.
    fn set_wrap_flag(&mut self, row: u16, value: bool) {
        if let Some(slot) = self.wraps.get_mut(usize::from(row)) {
            *slot = value;
        }
    }

    /// Overwrites one cell, ignoring an out-of-range position.
    fn write_cell(&mut self, row: u16, col: u16, cell: Cell) {
        let cols = usize::from(self.cols);
        let index = usize::from(row) * cols + usize::from(col);
        if let Some(slot) = self.cells.get_mut(index) {
            *slot = cell;
        }
    }

    /// Blanks whatever shares a wide glyph with `(row, col)`.
    fn detach(&mut self, row: u16, col: u16) {
        if let Some(line) = self.line_mut(row) {
            detach_pair(line, usize::from(col));
        }
    }

    /// Replaces the whole live buffer with `lines`, padded or truncated to `rows` rows.
    fn set_lines(&mut self, lines: Vec<Line>, rows: u16) {
        (self.cells, self.wraps) = flatten(lines, self.cols, rows);
    }

    /// Copies `line` into scrollback, dropping the oldest lines past the limit.
    fn push_history(&mut self, line: Line) {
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
    /// Lines leaving the top are kept in scrollback only when `into_history` is set, which the
    /// caller decides from the region position and the active buffer. Wrap flags travel with
    /// their lines.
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
        let first = usize::from(top);
        let last = usize::from(bottom);
        for _ in 0..lines {
            let flag = self.wrap_flag(top);
            if into_history {
                let line = self.cells.get(start..start + cols).map(<[Cell]>::to_vec);
                if let Some(cells) = line {
                    self.push_history(Line {
                        cells,
                        soft_wrap: flag,
                    });
                }
            }
            if region_end > start + cols {
                self.cells.copy_within(start + cols..region_end, start);
            }
            self.wraps.copy_within(first + 1..last + 1, first);
            self.wraps[last] = false;
            let blank_start = usize::from(bottom) * cols;
            if let Some(row) = self.cells.get_mut(blank_start..region_end) {
                for cell in row {
                    *cell = template;
                }
            }
        }
    }

    /// Scrolls the row range `top..=bottom` down by `lines`, blanking the rows that enter.
    ///
    /// Wrap flags travel with their lines.
    fn scroll_rows_down(&mut self, top: u16, bottom: u16, lines: u16, template: Cell) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        let cols = usize::from(self.cols);
        let height = usize::from(bottom - top) + 1;
        let lines = usize::from(lines).min(height);
        let start = usize::from(top) * cols;
        let region_end = (usize::from(bottom) + 1) * cols;
        let first = usize::from(top);
        let last = usize::from(bottom);
        for _ in 0..lines {
            if region_end > start + cols {
                self.cells
                    .copy_within(start..region_end - cols, start + cols);
            }
            self.wraps.copy_within(first..last, first + 1);
            self.wraps[first] = false;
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
    ///
    /// The row is repaired afterwards, so erasing half of a wide glyph blanks the other half
    /// instead of leaving a continuation cell without its glyph. Filling from column 0 also
    /// clears the row's soft-wrap flag: a line whose beginning is gone no longer belongs to the
    /// line above it.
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
        if let Some(line) = self.line_mut(row) {
            sanitize_line(line);
        }
        if start == 0 {
            self.set_wrap_flag(row, false);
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
        self.set_wrap_flag(row, false);
    }
}

/// The continuation cell that belongs to `head`, carrying the same colours and attributes.
///
/// It has no character of its own: a renderer paints the glyph from the head across both
/// columns, while the background of the second column comes from here, so a coloured
/// background still covers the whole glyph.
fn continuation_of(head: Cell) -> Cell {
    Cell {
        ch: ' ',
        width: CellWidth::Continuation,
        ..head
    }
}

/// Blanks a cell in place, keeping its colours and attributes.
fn blank_in_place(cell: &mut Cell) {
    cell.ch = ' ';
    cell.width = CellWidth::Narrow;
}

/// Blanks the other half of the wide glyph at `col`, if `(line, col)` is half of a pair.
///
/// Called before a cell is overwritten: the glyph that loses one of its columns must lose its
/// glyph entirely, otherwise a row would keep a lone continuation cell or a glyph that cannot
/// be drawn across two columns.
fn detach_pair(line: &mut [Cell], col: usize) {
    match line.get(col).map(|cell| cell.width) {
        Some(CellWidth::Continuation) => {
            if let Some(head) = col.checked_sub(1).and_then(|head| line.get_mut(head)) {
                blank_in_place(head);
            }
        }
        Some(CellWidth::Wide) => {
            if let Some(next) = line.get_mut(col + 1) {
                blank_in_place(next);
            }
        }
        _ => {}
    }
}

/// Repairs a row so it holds no half glyph: a wide head without its continuation is blanked,
/// and a continuation without its head is blanked.
///
/// Every operation that can move or overwrite one half of a pair ends with this pass, which is
/// what makes the invariants in the module documentation hold for arbitrary escape sequences.
fn sanitize_line(line: &mut [Cell]) {
    let mut col = 0;
    while col < line.len() {
        match line[col].width {
            CellWidth::Wide => {
                let paired = line
                    .get(col + 1)
                    .is_some_and(|next| next.width == CellWidth::Continuation);
                if !paired {
                    blank_in_place(&mut line[col]);
                }
            }
            CellWidth::Continuation => {
                let paired = col
                    .checked_sub(1)
                    .is_some_and(|head| line[head].width == CellWidth::Wide);
                if !paired {
                    blank_in_place(&mut line[col]);
                }
            }
            CellWidth::Narrow => {}
        }
        col += 1;
    }
}

/// Splits a flat buffer into lines of `cols` cells, carrying the wrap flags along.
fn to_lines(cells: Vec<Cell>, wraps: Vec<bool>, cols: u16) -> Vec<Line> {
    let cols = usize::from(cols);
    let mut lines: Vec<Line> = Vec::with_capacity(cells.len() / cols + 1);
    for (row, chunk) in cells.chunks(cols).enumerate() {
        let mut line_cells = chunk.to_vec();
        line_cells.resize(cols, Cell::default());
        sanitize_line(&mut line_cells);
        lines.push(Line {
            cells: line_cells,
            soft_wrap: wraps.get(row).copied().unwrap_or(false),
        });
    }
    lines
}

/// Flattens lines back into a `rows` × `cols` buffer, padding and truncating as needed.
fn flatten(lines: Vec<Line>, cols: u16, rows: u16) -> (Vec<Cell>, Vec<bool>) {
    let cols_usize = usize::from(cols);
    let mut cells: Vec<Cell> = Vec::with_capacity(usize::from(rows) * cols_usize);
    let mut wraps: Vec<bool> = Vec::with_capacity(usize::from(rows));
    for line in lines {
        let mut line_cells = line.cells;
        line_cells.resize(cols_usize, Cell::default());
        sanitize_line(&mut line_cells);
        cells.extend_from_slice(&line_cells);
        wraps.push(line.soft_wrap);
    }
    cells.resize(usize::from(rows) * cols_usize, Cell::default());
    wraps.resize(usize::from(rows), false);
    (cells, wraps)
}

/// Reflows `history` and `view` to `cols` columns and `rows` rows.
///
/// Returns the new history (capped at `limit` lines, the oldest dropped first), the new
/// viewport lines (bottom-anchored, padded with blanks at the top) and the cursor inside the
/// new viewport.
fn reflow_set(
    history: Vec<Line>,
    view: Vec<Line>,
    cols: usize,
    rows: usize,
    limit: usize,
    cursor: CursorSpot,
) -> (VecDeque<Line>, Vec<Line>, CursorSpot) {
    let view_start = history.len();
    let mut all = history;
    all.extend(view);
    let (mut lines, spot) = rewrap(
        &all,
        cols,
        CursorSpot {
            line: view_start + cursor.line,
            col: cursor.col,
        },
    );

    let first_view = lines.len().saturating_sub(rows);
    let view_lines = lines.split_off(first_view);
    // Blank filler that would land at the oldest end is dropped, so a resize cannot fill the
    // scrollback with empty rows.
    let leading_blanks = lines.iter().take_while(|line| line_is_blank(line)).count();
    lines.drain(..leading_blanks);
    let surplus = lines.len().saturating_sub(limit);
    lines.drain(..surplus);

    let pad = rows.saturating_sub(view_lines.len());
    let mut view_out: Vec<Line> = Vec::with_capacity(rows);
    for _ in 0..pad {
        view_out.push(Line::blank(cols));
    }
    view_out.extend(view_lines);

    let row = spot.line.saturating_sub(first_view) + pad;
    (
        VecDeque::from(lines),
        view_out,
        CursorSpot {
            line: row.min(rows.saturating_sub(1)),
            col: spot.col.min(cols.saturating_sub(1)),
        },
    )
}

/// Rewraps `lines` to `cols` columns, undoing soft wraps, and maps the cursor through the new
/// breaks.
fn rewrap(lines: &[Line], cols: usize, cursor: CursorSpot) -> (Vec<Line>, CursorSpot) {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    let mut spot = cursor;
    let mut found = false;
    let mut index = 0;
    while index < lines.len() {
        // Gather one logical line: a run of soft-wrapped rows.
        let mut text: Vec<Cell> = Vec::new();
        let mut offset: Option<usize> = None;
        while let Some(line) = lines.get(index) {
            if cursor.line == index {
                offset = Some(text.len() + cursor.col);
            }
            text.extend_from_slice(&line.cells);
            index += 1;
            if !line.soft_wrap {
                break;
            }
        }

        // Trailing blank padding is not part of the line: reflowing it would turn one empty
        // row into several, and a program's trailing spaces are indistinguishable from the
        // padding the grid itself wrote.
        while text.last() == Some(&Cell::default()) {
            text.pop();
        }

        let base = out.len();
        let chunks = split_chunks(&text, cols);
        let count = chunks.len();
        let starts: Vec<usize> = chunks.iter().map(|(start, _)| *start).collect();
        for (position, (start, cells)) in chunks.into_iter().enumerate() {
            let end = starts.get(position + 1).copied().unwrap_or(usize::MAX);
            out.push(Line {
                cells,
                soft_wrap: position + 1 < count,
            });
            if let Some(offset) = offset
                && offset >= start
                && offset < end
            {
                spot = CursorSpot {
                    line: base + position,
                    col: offset - start,
                };
                found = true;
            }
        }
    }
    if !found {
        spot = CursorSpot {
            line: out.len().saturating_sub(1),
            col: 0,
        };
    }
    (out, spot)
}

/// Splits one logical line into chunks of at most `cols` columns.
///
/// Returns each chunk with the offset it starts at inside `text`, so the caller can map a
/// cursor. A wide glyph that would land on the last column of a chunk moves whole to the next
/// chunk, which leaves that column blank - the same rule the write path uses, and the reason a
/// glyph is never split across two lines. On a grid only one column wide a wide glyph cannot be
/// displayed at all and is stored as a narrow cell.
fn split_chunks(text: &[Cell], cols: usize) -> Vec<(usize, Vec<Cell>)> {
    if cols == 0 {
        return Vec::new();
    }
    if text.is_empty() {
        return vec![(0, vec![Cell::default(); cols])];
    }
    let mut chunks: Vec<(usize, Vec<Cell>)> = Vec::new();
    let mut pos = 0;
    while pos < text.len() {
        let start = pos;
        let mut chunk: Vec<Cell> = Vec::with_capacity(cols);
        while pos < text.len() {
            let mut cell = text[pos];
            if cell.width == CellWidth::Continuation && chunk.is_empty() {
                // A continuation without its glyph cannot be drawn; keep a blank instead.
                cell.width = CellWidth::Narrow;
            }
            let wide = cell.width == CellWidth::Wide;
            let paired = wide
                && text
                    .get(pos + 1)
                    .is_some_and(|next| next.width == CellWidth::Continuation);
            let need = if paired { 2 } else { 1 };
            if chunk.len() + need > cols {
                break;
            }
            if wide && !paired {
                cell.width = CellWidth::Narrow;
            }
            chunk.push(cell);
            pos += 1;
            if cell.width == CellWidth::Wide
                && let Some(&continuation) = text.get(pos)
            {
                chunk.push(continuation);
                pos += 1;
            }
        }
        if chunk.is_empty() {
            // Only reachable on a one-column grid; see the documentation above.
            let mut cell = text[pos];
            let paired = cell.width == CellWidth::Wide
                && text
                    .get(pos + 1)
                    .is_some_and(|next| next.width == CellWidth::Continuation);
            cell.width = CellWidth::Narrow;
            chunk.push(cell);
            pos += 1;
            if paired {
                pos += 1;
            }
        }
        chunk.resize(cols, Cell::default());
        chunks.push((start, chunk));
    }
    chunks
}

/// Whether a line is blank padding: no glyph and no colour of its own.
fn line_is_blank(line: &Line) -> bool {
    line.cells.iter().all(|cell| *cell == Cell::default())
}

/// Bottom-anchors a flat buffer at `rows` rows without touching history.
fn anchor_rows(cells: Vec<Cell>, wraps: Vec<bool>, cols: u16, rows: u16) -> (Vec<Cell>, Vec<bool>) {
    let mut lines = to_lines(cells, wraps, cols);
    let target = usize::from(rows);
    if lines.len() > target {
        lines.drain(..lines.len() - target);
    } else {
        let mut padded: Vec<Line> = Vec::with_capacity(target);
        for _ in lines.len()..target {
            padded.push(Line::blank(usize::from(cols)));
        }
        padded.extend(lines);
        lines = padded;
    }
    flatten(lines, cols, rows)
}

/// Re-grids one line to `cols` cells, truncating or padding with blanks.
fn regrid_line(line: &[Cell], cols: u16) -> Vec<Cell> {
    let cols = usize::from(cols);
    let mut out = vec![Cell::default(); cols];
    let keep = line.len().min(cols);
    if let (Some(target), Some(source)) = (out.get_mut(..keep), line.get(..keep)) {
        target.copy_from_slice(source);
    }
    sanitize_line(&mut out);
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

    /// Text of one row with the continuation cells skipped, the way a renderer walks it.
    fn text(screen: &Screen, row: u16) -> String {
        let mut line: String = screen
            .row(row)
            .iter()
            .filter(|cell| !cell.is_continuation())
            .map(|cell| cell.ch)
            .collect();
        while line.ends_with(' ') {
            line.pop();
        }
        line
    }

    /// Text of one scrollback line, oldest first.
    fn history_text(screen: &Screen, index: usize) -> String {
        let mut line: String = screen
            .scrollback
            .get(index)
            .map(|line| line.cells.as_slice())
            .unwrap_or(&[])
            .iter()
            .filter(|cell| !cell.is_continuation())
            .map(|cell| cell.ch)
            .collect();
        while line.ends_with(' ') {
            line.pop();
        }
        line
    }

    /// Every character of every history line and viewport row, in order.
    fn all_text(screen: &Screen) -> String {
        let mut out = String::new();
        for line in &screen.scrollback {
            out.extend(
                line.cells
                    .iter()
                    .filter(|cell| !cell.is_continuation())
                    .map(|cell| cell.ch),
            );
        }
        for row in 0..screen.rows() {
            out.extend(
                screen
                    .row(row)
                    .iter()
                    .filter(|cell| !cell.is_continuation())
                    .map(|cell| cell.ch),
            );
        }
        out
    }

    /// `text` without the spaces, for comparing content across a reflow.
    fn squeezed(text: &str) -> String {
        text.chars().filter(|ch| *ch != ' ').collect()
    }

    /// Chooses the half-of-a-glyph rules from the module documentation, on everything the
    /// screen holds: viewport rows, history lines and the raw live buffer.
    fn assert_no_half_glyphs(screen: &Screen) {
        for row in 0..screen.rows() {
            check_row(screen.row(row), "viewport row");
        }
        for line in &screen.scrollback {
            check_row(&line.cells, "history row");
        }
        let cols = usize::from(screen.cols());
        for row in 0..usize::from(screen.rows()) {
            let start = row * cols;
            if let Some(cells) = screen.cells.get(start..start + cols) {
                check_row(cells, "live row");
            }
        }
    }

    fn check_row(cells: &[Cell], what: &str) {
        let mut col = 0;
        while col < cells.len() {
            let cell = cells[col];
            match cell.width {
                CellWidth::Wide => {
                    assert!(
                        col + 1 < cells.len(),
                        "{what}: wide glyph at the last column {col} of a {} cell row",
                        cells.len()
                    );
                    assert_eq!(
                        cells[col + 1].width,
                        CellWidth::Continuation,
                        "{what}: wide glyph at {col} without a continuation"
                    );
                }
                CellWidth::Continuation => {
                    assert!(col > 0, "{what}: continuation at column 0");
                    assert_eq!(
                        cells[col - 1].width,
                        CellWidth::Wide,
                        "{what}: orphan continuation at column {col}"
                    );
                    assert_eq!(
                        cell.ch, ' ',
                        "{what}: continuation at column {col} carries a character"
                    );
                }
                CellWidth::Narrow => {}
            }
            col += 1;
        }
    }

    /// Writes one line and moves to the next one, the way a shell ends a line.
    fn write_line(screen: &mut Screen, line: &str) {
        for ch in line.chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.cursor_mut_set_col(0);
        screen.cursor_mut_line_feed();
    }

    /// `count` spaces, for asserting exact column alignment.
    fn spaces(count: usize) -> String {
        " ".repeat(count)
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
    fn width_table_is_sorted_and_disjoint() {
        let mut previous_end = 0;
        for &(start, end) in WIDE_RANGES {
            assert!(start <= end, "range {start:#x}..{end:#x} is backwards");
            assert!(
                start > previous_end,
                "range {start:#x} overlaps its predecessor {previous_end:#x}"
            );
            previous_end = end;
        }
    }

    #[test]
    fn width_table_classifies_cjk_emoji_and_everything_else() {
        for ch in [
            'A', 'z', '0', ' ', 'é', 'ß', 'ä', 'Ω', 'ж', 'א', '€', '…', '─', '│',
        ] {
            assert_eq!(char_width(ch), CellWidth::Narrow, "{ch:?} should be narrow");
        }
        for ch in ['あ', '語', 'ア', '한', 'Ａ', '　', '⭐', '🦀', '📁'] {
            assert_eq!(char_width(ch), CellWidth::Wide, "{ch:?} should be wide");
        }
        // Fullwidth forms and the ideographic space are wide, the ASCII space is not.
        assert_eq!(char_width('　'), CellWidth::Wide);
        assert_eq!(char_width(' '), CellWidth::Narrow);
        // A combining acute is narrow: it takes a cell of its own (documented limitation).
        assert_eq!(char_width('\u{301}'), CellWidth::Narrow);
        // A text-presentation smiley stays narrow, the emoji presentation is wide.
        assert_eq!(char_width('\u{263a}'), CellWidth::Narrow);
        assert_eq!(char_width('\u{1f642}'), CellWidth::Wide);
    }

    #[test]
    fn blank_cells_are_narrow_and_continuations_are_marked() {
        let cell = Cell::blank('あ');
        assert_eq!(cell.width, CellWidth::Narrow);
        assert!(!cell.is_continuation());
        let continuation = continuation_of(cell);
        assert!(continuation.is_continuation());
        assert_eq!(continuation.ch, ' ');
        assert_eq!(continuation.width, CellWidth::Continuation);
    }

    #[test]
    fn combining_marks_take_a_cell_of_their_own() {
        // Documented behaviour, asserted so it cannot change silently: `e` + U+0301 is two
        // columns, not one fused `é`.
        let mut screen = Screen::new(4, 2);
        write_line(&mut screen, "e\u{301}x");
        assert_eq!(screen.row(0)[0].ch, 'e');
        assert_eq!(screen.row(0)[1].ch, '\u{301}');
        assert_eq!(screen.row(0)[2].ch, 'x');
        assert_eq!(screen.row(0)[1].width, CellWidth::Narrow);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn cjk_text_fills_a_row_exactly() {
        // Three wide glyphs are exactly six columns: the row is full, nothing wraps early and
        // no cell is written past the right margin.
        let mut screen = Screen::new(6, 2);
        for ch in "日本語".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 5));
        assert_eq!(text(&screen, 0), "日本語");
        assert_eq!(screen.row(0)[0].width, CellWidth::Wide);
        assert_eq!(screen.row(0)[1].width, CellWidth::Continuation);
        assert_eq!(screen.row(0)[5].width, CellWidth::Continuation);
        assert_no_half_glyphs(&screen);

        // The next glyph has to start on the following line.
        screen.put_cell(Cell::blank('日'));
        assert_eq!(screen.cursor().row, 1);
        assert_eq!(text(&screen, 0), "日本語");
        assert_eq!(text(&screen, 1), "日");
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn a_wide_glyph_at_the_margin_wraps_instead_of_splitting() {
        let mut screen = Screen::new(3, 2);
        // `ab` fills two of three columns, so the wide glyph does not fit any more.
        for ch in "abあ".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!(text(&screen, 0), "ab");
        assert_eq!(text(&screen, 1), "あ");
        // The last column of the first row stays blank, nothing is split.
        assert_eq!(screen.row(0)[2].width, CellWidth::Narrow);
        assert_eq!(screen.row(0)[2].ch, ' ');
        assert_eq!(screen.row(1)[0].width, CellWidth::Wide);
        assert_eq!(screen.row(1)[1].width, CellWidth::Continuation);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn a_wide_glyph_on_a_one_column_grid_is_stored_narrow() {
        let mut screen = Screen::new(1, 2);
        screen.put_cell(Cell::blank('あ'));
        assert_eq!(screen.row(0)[0].ch, 'あ');
        assert_eq!(screen.row(0)[0].width, CellWidth::Narrow);
        assert_eq!(screen.cursor().col, 0);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn overwriting_half_a_wide_glyph_blanks_the_other_half() {
        let mut screen = Screen::new(4, 1);
        for ch in "あい".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // Overwrite the continuation of the first glyph with a narrow character.
        screen.cursor_mut_set_position(0, 1);
        screen.put_cell(Cell::blank('x'));
        assert_eq!(text(&screen, 0), format!("{}xい", spaces(1)));
        assert_no_half_glyphs(&screen);

        // Overwrite its head: the continuation goes with it.
        screen.cursor_mut_set_position(0, 2);
        screen.put_cell(Cell::blank('y'));
        assert_eq!(text(&screen, 0), format!("{}xy", spaces(1)));
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn erasing_half_a_wide_glyph_blanks_the_other_half() {
        let mut screen = Screen::new(6, 1);
        for ch in "あいう".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // ECH 1 on the head of `あ` erases one column, so its continuation must go too.
        screen.cursor_mut_set_position(0, 0);
        screen.erase_chars(1, Cell::default());
        assert_eq!(text(&screen, 0), format!("{}いう", spaces(2)));
        assert_no_half_glyphs(&screen);

        // EL 0 from inside a glyph blanks the whole tail.
        screen.cursor_mut_set_position(0, 1);
        screen.erase_in_line(0, Cell::default());
        assert_eq!(text(&screen, 0), "");
        assert_no_half_glyphs(&screen);

        // EL 1 ending on the continuation of `い` blanks that glyph as well.
        let mut screen = Screen::new(6, 1);
        for ch in "あいう".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.cursor_mut_set_position(0, 3);
        screen.erase_in_line(1, Cell::default());
        assert_eq!(text(&screen, 0), format!("{}う", spaces(4)));
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn insert_and_delete_do_not_leave_orphaned_continuations() {
        let mut screen = Screen::new(6, 1);
        for ch in "あい".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // Deleting one column shifts the row left, which cuts the first pair apart.
        screen.cursor_mut_set_position(0, 0);
        screen.delete_chars(1, Cell::default());
        assert_no_half_glyphs(&screen);
        assert_eq!(screen.row(0)[0].ch, ' ');
        assert_eq!(screen.row(0)[1].ch, 'い');

        let mut screen = Screen::new(6, 1);
        for ch in "あい".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // Inserting one column shifts the row right, which also cuts the pair apart.
        screen.cursor_mut_set_position(0, 1);
        screen.insert_chars(1, Cell::default());
        assert_no_half_glyphs(&screen);
        assert_eq!(screen.row(0)[0].ch, ' ');
        assert_eq!(screen.row(0)[3].ch, 'い');
    }

    #[test]
    fn scrolling_and_erasing_keep_pairs_intact() {
        let mut screen = Screen::new(4, 3);
        screen.put_cell(Cell::blank('あ'));
        screen.put_cell(Cell::blank('い'));
        screen.cursor_mut_set_col(0);
        screen.cursor_mut_line_feed();
        screen.put_cell(Cell::blank('う'));
        assert_no_half_glyphs(&screen);

        screen.cursor_mut_line_feed();
        screen.cursor_mut_line_feed();
        assert_no_half_glyphs(&screen);
        assert!(screen.scrollback_len() >= 1);
        for line in &screen.scrollback {
            check_row(&line.cells, "history row");
        }

        screen.erase_in_display(2, Cell::default());
        assert_no_half_glyphs(&screen);
        assert_eq!(text(&screen, 0), "");
    }

    #[test]
    fn emoji_in_a_filename_like_string_stays_column_aligned() {
        // The acceptance criterion from the plan: `ls` with emoji names keeps the columns.
        let mut screen = Screen::new(24, 3);
        write_line(&mut screen, "📁 test");
        write_line(&mut screen, "🦀 main.rs");
        assert_eq!(text(&screen, 0), "📁 test");
        assert_eq!(text(&screen, 1), "🦀 main.rs");
        // `📁` is two columns and a space is one, so `test` starts at column 3.
        assert_eq!(screen.row(0)[0].width, CellWidth::Wide);
        assert!(screen.row(0)[1].is_continuation());
        assert_eq!(screen.row(0)[2].ch, ' ');
        assert_eq!(screen.row(0)[3].ch, 't');
        assert_eq!(screen.row(0)[6].ch, 't');
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn autowrap_off_overwrites_the_last_column() {
        let mut screen = Screen::new(3, 2);
        screen.set_autowrap(false);
        for ch in "abcde".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!(text(&screen, 0), "abe");
        assert_eq!(text(&screen, 1), "");
        assert_eq!(screen.cursor().row, 0);
        // A wide glyph is clamped so it still fits instead of being split.
        screen.put_cell(Cell::blank('あ'));
        assert_eq!(screen.row(0)[1].width, CellWidth::Wide);
        assert_eq!(screen.row(0)[2].width, CellWidth::Continuation);
        assert_no_half_glyphs(&screen);
        // Autowrap back on: writing at the margin wraps again.
        screen.set_autowrap(true);
        screen.cursor_mut_set_position(0, 2);
        screen.put_cell(Cell::blank('z'));
        screen.put_cell(Cell::blank('w'));
        assert_eq!(screen.cursor().row, 1);
        assert_no_half_glyphs(&screen);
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
        // A resize must not fill the history with the blank padding of an empty screen.
        assert_eq!(screen.scrollback_len(), 0);
        assert_no_half_glyphs(&screen);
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
    fn resize_reflows_columns_instead_of_truncating_them() {
        let mut screen = Screen::new(6, 1);
        for ch in "abcdef".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // Narrowing keeps all six characters: they wrap onto a second line, the newest one
        // stays visible and the older one goes to history.
        screen.resize(3, 1);
        assert_eq!(text(&screen, 0), "def");
        assert_eq!(history_text(&screen, 0), "abc");
        assert_eq!(screen.cursor().col, 2);

        // Widening joins the soft wrap again instead of leaving two lines behind.
        screen.resize(6, 1);
        assert_eq!(text(&screen, 0), "abcdef");
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(screen.row(0).len(), 6);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn reflow_on_narrowing_keeps_every_character() {
        let mut screen = Screen::new(12, 3);
        for line in ["hello world!", "second line!", "third line!!"] {
            write_line(&mut screen, line);
        }
        let before_rows: Vec<String> = (0..screen.rows()).map(|row| text(&screen, row)).collect();
        let before_history: Vec<String> = (0..screen.scrollback_len())
            .map(|index| history_text(&screen, index))
            .collect();
        let before = squeezed(&all_text(&screen));

        screen.resize(5, 3);
        assert_eq!(squeezed(&all_text(&screen)), before);
        assert_no_half_glyphs(&screen);
        for row in 0..screen.rows() {
            assert_eq!(screen.row(row).len(), 5);
        }

        // Widening joins the soft wraps back together: the original lines come back, with no
        // duplicates and no lost characters.
        screen.resize(12, 3);
        assert_eq!(squeezed(&all_text(&screen)), before);
        let after_rows: Vec<String> = (0..screen.rows()).map(|row| text(&screen, row)).collect();
        let after_history: Vec<String> = (0..screen.scrollback_len())
            .map(|index| history_text(&screen, index))
            .collect();
        assert_eq!(after_rows, before_rows);
        assert_eq!(after_history, before_history);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn reflow_shrinks_the_history_back_on_widening() {
        let mut screen = Screen::new(20, 2);
        screen.set_scrollback_limit(50);
        for index in 0..10 {
            write_line(&mut screen, &format!("entry {index:02}"));
        }
        let before = squeezed(&all_text(&screen));
        let wide_history = screen.scrollback_len();

        screen.resize(4, 2);
        let narrow_history = screen.scrollback_len();
        assert!(narrow_history > wide_history);
        assert_eq!(squeezed(&all_text(&screen)), before);
        assert_no_half_glyphs(&screen);

        screen.resize(20, 2);
        assert_eq!(squeezed(&all_text(&screen)), before);
        assert_eq!(screen.scrollback_len(), wide_history);
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn reflow_with_a_wide_glyph_at_the_break() {
        // Five columns hold `abc` plus one wide glyph exactly; narrowing to four has to move the
        // whole glyph to the next line instead of splitting it.
        let mut screen = Screen::new(5, 2);
        for ch in "abcあいう".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        assert_eq!(text(&screen, 0), "abcあ");
        assert_eq!(text(&screen, 1), "いう");
        assert_no_half_glyphs(&screen);

        screen.resize(4, 2);
        assert_no_half_glyphs(&screen);
        assert_eq!(squeezed(&all_text(&screen)), "abcあいう");
        assert_eq!(text(&screen, 0), "あい");
        assert_eq!(text(&screen, 1), "う");

        // Back to five: every glyph is still whole, and no character was lost or duplicated.
        screen.resize(5, 2);
        assert_no_half_glyphs(&screen);
        assert_eq!(squeezed(&all_text(&screen)), "abcあいう");
        assert_eq!(text(&screen, 0), "あい");
        assert_eq!(text(&screen, 1), "う");
    }

    #[test]
    fn reflow_keeps_the_cursor_on_the_same_character() {
        let mut screen = Screen::new(6, 1);
        for ch in "abcdef".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        // The cursor sits after `f`, i.e. after the sixth character.
        screen.resize(3, 1);
        assert_eq!(text(&screen, 0), "def");
        assert_eq!(screen.cursor().col, 2);

        // A cursor in the middle of a line keeps its character, not its column.
        let mut screen = Screen::new(6, 2);
        for ch in "abc".chars() {
            screen.put_cell(Cell::blank(ch));
        }
        screen.resize(2, 2);
        assert_eq!(screen.cursor().col, 1);
        screen.put_cell(Cell::blank('X'));
        assert_eq!(text(&screen, 0), "cX");
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn reflow_respects_the_scrollback_limit() {
        let mut screen = Screen::new(20, 2);
        screen.set_scrollback_limit(4);
        for index in 0..40 {
            write_line(&mut screen, &format!("line {index}"));
        }
        assert_eq!(screen.scrollback_len(), 4);
        assert_eq!(text(&screen, 0), "line 39");

        screen.resize(4, 2);
        assert!(screen.scrollback_len() <= 4);
        assert_no_half_glyphs(&screen);
        assert!(all_text(&screen).contains("39"));

        screen.resize(2, 2);
        assert!(screen.scrollback_len() <= 4);
        assert_no_half_glyphs(&screen);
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
    fn resize_while_the_alternate_screen_shows_keeps_the_primary_intact() {
        let mut screen = Screen::new(8, 2);
        write_line(&mut screen, "primary text");
        screen.enter_alternate();
        write_line(&mut screen, "tui");
        screen.resize(4, 2);
        // The full-screen buffer is re-gridded, not rewrapped.
        assert_eq!(text(&screen, 0), "tui");
        assert_no_half_glyphs(&screen);

        screen.leave_alternate();
        // The parked primary buffer was reflowed to four columns along with its history.
        assert_eq!(text(&screen, 0), "text");
        assert_eq!(history_text(&screen, 0), "prim");
        assert_eq!(history_text(&screen, 1), "ary");
        assert_no_half_glyphs(&screen);
    }

    #[test]
    fn resize_height_while_the_alternate_screen_shows_keeps_the_primary() {
        let mut screen = Screen::new(6, 2);
        write_line(&mut screen, "one");
        write_line(&mut screen, "two");
        assert_eq!(screen.scrollback_len(), 1);
        screen.enter_alternate();
        write_line(&mut screen, "alt");
        // Growing pads with a blank row above: the primary's history is not pulled into the
        // full-screen buffer.
        screen.resize(6, 3);
        assert_eq!(text(&screen, 0), "");
        assert_eq!(text(&screen, 1), "alt");
        assert_eq!(screen.scrollback_len(), 1);

        screen.leave_alternate();
        assert_eq!(text(&screen, 0), "");
        assert_eq!(text(&screen, 1), "two");
        assert_eq!(history_text(&screen, 0), "one");
        assert_no_half_glyphs(&screen);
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

    /// Replaces `bracketed_paste_starts_off_and_survives_a_buffer_switch_until_reset`, which
    /// asserted that leaving the alternate screen wipes paste mode — the F2d defect. The mode is
    /// parked with the primary buffer instead, and RIS is what clears it.
    #[test]
    fn process_modes_are_parked_with_the_primary_buffer_until_reset() {
        let mut screen = Screen::new(4, 1);
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());

        // The shell sets them at its prompt, before any full-screen program runs.
        screen.set_bracketed_paste(true);
        screen.set_mouse_protocol(MouseProtocol::Button);
        screen.set_mouse_sgr(true);
        screen.enter_alternate();

        // A program changes them for its own buffer; leaving restores the shell's values.
        screen.set_bracketed_paste(false);
        screen.set_mouse_protocol(MouseProtocol::AnyMotion);
        screen.set_mouse_sgr(false);
        screen.leave_alternate();
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());

        // A program that leaves them alone gives back exactly what it was handed.
        screen.enter_alternate();
        screen.leave_alternate();
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());

        // RIS wipes all three, and the parked copy with them.
        screen.full_reset();
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
    }

    #[test]
    fn ris_inside_the_alternate_screen_leaves_nothing_to_restore() {
        let mut screen = Screen::new(4, 1);
        screen.set_bracketed_paste(true);
        screen.set_mouse_protocol(MouseProtocol::X10);
        screen.set_mouse_sgr(true);
        screen.enter_alternate();
        screen.full_reset();
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        screen.leave_alternate();
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
    }

    /// F2c: a region that does not reach the last row is a box the program scrolls inside, so a
    /// row leaving its top must not appear in the scrollback. A full-screen region still does.
    #[test]
    fn a_scroll_region_above_the_last_row_keeps_history_clean() {
        let mut screen = Screen::new(3, 6);
        // `ESC[1;3r`: rows 0 to 2 scroll, rows 3 to 5 hold the rest of the program's frame.
        screen.set_scroll_region(0, 2);
        screen.cursor_mut_set_position(2, 0);
        screen.put_cell(Cell::blank('a'));
        screen.cursor_mut_line_feed();
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(text(&screen, 0), "");
        assert_eq!(text(&screen, 1), "a");
        assert_eq!(text(&screen, 2), "");

        // SU inside the same region does not push either.
        screen.put_cell(Cell::blank('b'));
        screen.scroll_region_up(1);
        assert_eq!(screen.scrollback_len(), 0);

        // A region that ends on the last row is the screen itself: its top row has been scrolled
        // past, so it becomes history.
        screen.reset_scroll_region();
        screen.cursor_mut_set_position(5, 0);
        screen.put_cell(Cell::blank('z'));
        screen.cursor_mut_line_feed();
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(history_text(&screen, 0), "a");
    }

    /// The partial-retention rule under pressure: scrolling a sub-region many times keeps the
    /// history at exactly what a full-screen region produced.
    #[test]
    fn sub_region_scrolling_never_grows_the_history() {
        let mut screen = Screen::new(4, 6);
        screen.set_scroll_region(1, 3);
        for index in 0..20 {
            screen.cursor_mut_set_position(3, 0);
            for ch in format!("{index:02}").chars() {
                screen.put_cell(Cell::blank(ch));
            }
            screen.cursor_mut_line_feed();
        }
        assert_eq!(screen.scrollback_len(), 0);
        // The region still scrolled: the newest line sits one row above its bottom margin,
        // because the last line feed pushed it there.
        assert_eq!(text(&screen, 2), "19");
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

    #[test]
    fn a_new_screen_has_no_shell_signals() {
        let screen = Screen::new(4, 2);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        assert!(screen.reported_cwd().is_none());
        // The defaults are the ones the enums document, not just what `new` happens to write.
        assert_eq!(MouseProtocol::default(), MouseProtocol::Off);
        assert_eq!(PromptState::default(), PromptState::Unknown);
    }

    #[test]
    fn writing_cells_never_touches_the_shell_signals() {
        let mut screen = Screen::new(4, 2);
        screen.set_mouse_protocol(MouseProtocol::Button);
        screen.set_mouse_sgr(true);
        screen.set_prompt_state(PromptState::Running);
        screen.set_reported_cwd(PathBuf::from("C:\\Work"));
        write_line(&mut screen, "ab");
        screen.scroll_region_up(1);
        screen.erase_in_display(2, Cell::default());
        screen.resize(6, 3);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());
        assert_eq!(screen.prompt_state(), PromptState::Running);
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Work")));
    }
}
