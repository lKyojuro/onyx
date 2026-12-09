//! VT escape-sequence parser.
//!
//! [`Parser::advance`] is a byte-at-a-time state machine, so it is safe to call it with
//! arbitrary chunks from a pipe: a UTF-8 sequence, a CSI sequence or an OSC payload cut in
//! half at the chunk boundary is buffered and completed by the next call.
//!
//! # What is understood
//!
//! - Printable UTF-8. A character fills one cell, or two when it is wide or an emoji with a
//!   wide presentation, in which case it occupies its cell plus a continuation cell; see
//!   [`crate::grid::char_width`] and [`crate::grid::CellWidth`].
//! - C0 controls: BEL (ignored), BS, HT (8-column tab stops), LF, VT, FF, CR, ESC, and
//!   CAN/SUB which abort a sequence in progress.
//! - CSI with parameters, sub-parameters and intermediates: CUU, CUD, CUF, CUB, CNL, CPL,
//!   CHA, VPA, CUP, HVP, ED, EL, ECH, ICH, DCH, IL, DL, SU, SD, DECSTBM, SGR, DECSCUSR,
//!   SCOSC/SCORC (`CSI s` / `CSI u`) and DECSET/DECRST for the private modes `?7`
//!   (autowrap), `?25` (cursor visible), `?47`/`?1047`/`?1049` (alternate screen) plus
//!   `?1048`, and `?2004` (bracketed paste, read back through
//!   [`Screen::bracketed_paste_enabled`]).
//! - OSC for the window title (codes 0 and 2), terminated by BEL or ST.
//! - ESC sequences DECSC, DECRC, IND, NEL, RI and RIS.
//!
//! # What is deliberately not implemented
//!
//! - Any DCS, SOS, PM or APC string payload is skipped up to ST, so binaries cannot leak
//!   into the grid.
//! - Device queries are never answered (`DSR`, `DA`, `DECRQM`, window ops): the parser has
//!   no write path to the shell, and answering from here would need a channel the session
//!   owns. The shells Onyx runs (cmd, PowerShell) do not need them to start.
//! - No origin mode (`?6`), so CUP is always absolute; no insert mode, no mouse reporting,
//!   no sixel, no double-width/height lines. Autowrap (`?7`) *is* honoured: `?7l` makes the
//!   last column the end of the line, so further glyphs overwrite it instead of wrapping.
//!   Reflow on resize is not a parser concern; the grid owns it. Bracketed paste (`?2004`)
//!   is *reported* but never sent: the marker bytes come from
//!   [`crate::input::encode_paste`] when the UI pastes.
//! - No charset designators (ESC `(B` and friends are consumed and ignored), no keypad
//!   modes, no tab-stop setting.
//! - Unknown or malformed sequences are consumed up to and including their final byte and
//!   then dropped, so the text after them still lands on the grid.

use crate::grid::{Cell, CellWidth, Color, CursorShape, Screen};

/// Maximum number of CSI parameters kept; the rest of a longer sequence is dropped.
const MAX_PARAMS: usize = 32;

/// Maximum OSC payload retained; longer payloads are truncated, never extended.
const MAX_OSC_BYTES: usize = 4096;

/// Distance between the implicit horizontal tab stops.
const TAB_WIDTH: u16 = 8;

/// Where the state machine currently sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    /// Between sequences: printable text and C0 controls.
    #[default]
    Ground,
    /// After ESC, before the sequence introducer.
    Escape,
    /// Inside `CSI ...`.
    Csi,
    /// Inside `OSC ...` up to BEL or ST.
    Osc,
    /// Saw ESC inside an OSC payload; the next byte decides ST or abort.
    OscEscape,
    /// Inside a DCS/SOS/PM/APC payload that is skipped up to ST.
    Ignore,
    /// Saw ESC inside a skipped payload.
    IgnoreEscape,
    /// Consuming one charset designator byte after ESC `(` `)` `*` `+` `-` `.` `/`.
    Charset,
    /// Consuming one byte after ESC `#`.
    Hash,
}

/// Cursor state saved by DECSC (`ESC 7`, `CSI s`) and restored by DECRC (`ESC 8`, `CSI u`).
#[derive(Debug, Clone, Copy)]
struct SavedCursor {
    row: u16,
    col: u16,
    pen: Cell,
}

/// One decoded step of the incremental UTF-8 buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Utf8Step {
    /// A complete character.
    Char(char),
    /// A prefix; the remaining bytes arrive in a later chunk.
    Pending,
    /// Malformed input that cannot become a character.
    Discard,
}

/// Buffers a UTF-8 sequence split across `advance` calls.
#[derive(Debug, Default)]
struct Utf8Buffer {
    bytes: [u8; 4],
    len: u8,
}

impl Utf8Buffer {
    /// Drops any partial sequence, e.g. because a control byte interrupted it.
    fn reset(&mut self) {
        self.len = 0;
    }

    /// Feeds one non-ASCII byte and reports what came out.
    fn push(&mut self, byte: u8) -> Utf8Step {
        if self.len == 0 {
            if byte < 0x80 {
                return Utf8Step::Char(char::from(byte));
            }
            if utf8_len(byte) == 0 {
                return Utf8Step::Discard;
            }
            self.bytes[0] = byte;
            self.len = 1;
            return Utf8Step::Pending;
        }
        if byte & 0xc0 != 0x80 {
            // Not a continuation byte: drop the prefix and retry with this byte.
            self.len = 0;
            return self.push(byte);
        }
        let Some(slot) = self.bytes.get_mut(usize::from(self.len)) else {
            self.len = 0;
            return Utf8Step::Discard;
        };
        *slot = byte;
        self.len += 1;
        if usize::from(self.len) < utf8_len(self.bytes[0]) {
            return Utf8Step::Pending;
        }
        let text = std::str::from_utf8(&self.bytes[..usize::from(self.len)]);
        self.len = 0;
        match text {
            Ok(text) => match text.chars().next() {
                Some(ch) => Utf8Step::Char(ch),
                None => Utf8Step::Discard,
            },
            Err(_) => Utf8Step::Discard,
        }
    }
}

/// Length in bytes of the UTF-8 sequence led by `byte`, or `0` when it cannot start one.
fn utf8_len(byte: u8) -> usize {
    match byte {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 0,
    }
}

/// Incremental parser fed with raw PTY bytes.
#[derive(Debug)]
pub struct Parser {
    state: State,
    utf8: Utf8Buffer,
    params: Vec<Option<u16>>,
    /// Whether the parameter at the same index followed a `:` (a sub-parameter).
    colon: Vec<bool>,
    /// Digits of the parameter currently being read; `None` before the first digit.
    accum: Option<u16>,
    /// `true` when the *next* parameter pushed follows a `:` separator.
    next_colon: bool,
    /// Private marker of the current CSI sequence, e.g. `?`.
    private: Option<u8>,
    intermediates: Vec<u8>,
    osc: Vec<u8>,
    /// Current graphic rendition applied to every written cell.
    pen: Cell,
    saved: Option<SavedCursor>,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    /// Creates a parser sitting in the ground state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            utf8: Utf8Buffer::default(),
            params: Vec::new(),
            colon: Vec::new(),
            accum: None,
            next_colon: false,
            private: None,
            intermediates: Vec::new(),
            osc: Vec::new(),
            pen: Cell::default(),
            saved: None,
        }
    }

    /// Feeds `bytes` into the parser, mutating `screen`.
    pub fn advance(&mut self, screen: &mut Screen, bytes: &[u8]) {
        for &byte in bytes {
            self.feed(screen, byte);
        }
    }

    /// Routes one byte according to the current state.
    fn feed(&mut self, screen: &mut Screen, byte: u8) {
        match self.state {
            State::Ground => {
                if byte < 0x80 {
                    // A control byte cannot appear inside a UTF-8 sequence.
                    self.utf8.reset();
                    self.ground_byte(screen, byte);
                } else {
                    match self.utf8.push(byte) {
                        Utf8Step::Char(ch) => self.write_char(screen, ch),
                        Utf8Step::Pending | Utf8Step::Discard => {}
                    }
                }
            }
            State::Escape => self.escape_byte(screen, byte),
            State::Csi => self.csi_byte(screen, byte),
            State::Osc => self.osc_byte(screen, byte),
            State::OscEscape => match byte {
                b'\\' | 0x07 => {
                    self.finish_osc(screen);
                    self.state = State::Ground;
                }
                0x18 | 0x1a => {
                    self.osc.clear();
                    self.state = State::Ground;
                }
                _ => {
                    self.osc.clear();
                    self.state = State::Escape;
                    self.escape_byte(screen, byte);
                }
            },
            State::Ignore => match byte {
                0x1b => self.state = State::IgnoreEscape,
                0x18 | 0x1a => self.state = State::Ground,
                _ => {}
            },
            State::IgnoreEscape => match byte {
                b'\\' | 0x18 | 0x1a => self.state = State::Ground,
                0x1b => self.state = State::IgnoreEscape,
                _ => {
                    self.state = State::Escape;
                    self.escape_byte(screen, byte);
                }
            },
            State::Charset | State::Hash => self.state = State::Ground,
        }
    }

    /// Handles one ASCII byte in the ground state.
    fn ground_byte(&mut self, screen: &mut Screen, byte: u8) {
        match byte {
            0x08 => screen.cursor_mut_backspace(),
            0x09 => {
                let col = screen.cursor().col;
                let next = (col / TAB_WIDTH + 1).saturating_mul(TAB_WIDTH);
                screen.cursor_mut_set_col(next);
            }
            0x0a..=0x0c => screen.cursor_mut_line_feed(),
            0x0d => screen.cursor_mut_set_col(0),
            0x1b => {
                self.reset_sequence();
                self.state = State::Escape;
            }
            0x20..=0x7e => self.write_char(screen, char::from(byte)),
            // NUL, BEL, SO, SI, CAN, SUB and DEL have nothing to do here.
            _ => {}
        }
    }

    /// Writes one glyph with the current pen.
    fn write_char(&mut self, screen: &mut Screen, ch: char) {
        let mut cell = self.pen;
        cell.ch = ch;
        screen.put_cell(cell);
    }

    /// Handles the byte after an ESC.
    fn escape_byte(&mut self, screen: &mut Screen, byte: u8) {
        self.state = State::Ground;
        match byte {
            b'[' => {
                self.reset_sequence();
                self.state = State::Csi;
            }
            b']' => {
                self.osc.clear();
                self.state = State::Osc;
            }
            // DCS, SOS, PM, APC: skip the payload up to ST.
            b'P' | b'X' | b'^' | b'_' => self.state = State::Ignore,
            b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/' => self.state = State::Charset,
            b'#' => self.state = State::Hash,
            b'7' => self.save_cursor(screen),
            b'8' => self.restore_cursor(screen),
            b'D' => screen.cursor_mut_line_feed(),
            b'E' => {
                screen.cursor_mut_set_col(0);
                screen.cursor_mut_line_feed();
            }
            b'M' => screen.cursor_mut_reverse_index(),
            b'c' => {
                screen.full_reset();
                self.pen = Cell::default();
                self.saved = None;
            }
            // A repeated ESC restarts the escape sequence.
            0x1b => self.state = State::Escape,
            // `ESC \` (ST), `ESC =`/`ESC >` (keypad) and anything unknown: drop it.
            _ => {}
        }
    }

    /// Handles one byte inside a CSI sequence.
    fn csi_byte(&mut self, screen: &mut Screen, byte: u8) {
        match byte {
            0x30..=0x39 => {
                let digit = u16::from(byte - b'0');
                let value = self
                    .accum
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit);
                self.accum = Some(value);
            }
            b';' | b':' => {
                let colon = byte == b':';
                self.push_param();
                self.next_colon = colon;
            }
            0x3c..=0x3f => {
                if self.params.is_empty()
                    && self.accum.is_none()
                    && self.private.is_none()
                    && self.intermediates.is_empty()
                {
                    self.private = Some(byte);
                }
            }
            0x20..=0x2f => {
                if self.intermediates.len() < 2 {
                    self.intermediates.push(byte);
                }
            }
            0x40..=0x7e => {
                self.push_param();
                self.dispatch(screen, byte);
                self.reset_sequence();
                self.state = State::Ground;
            }
            0x18 | 0x1a => {
                self.reset_sequence();
                self.state = State::Ground;
            }
            0x1b => {
                self.reset_sequence();
                self.state = State::Escape;
            }
            // C0 controls inside a CSI are dropped; only CAN/SUB/ESC can abort it.
            _ => {}
        }
    }

    /// Handles one byte inside an OSC payload.
    fn osc_byte(&mut self, screen: &mut Screen, byte: u8) {
        match byte {
            0x07 => {
                self.finish_osc(screen);
                self.state = State::Ground;
            }
            0x1b => self.state = State::OscEscape,
            0x18 | 0x1a => {
                self.osc.clear();
                self.state = State::Ground;
            }
            _ => {
                if self.osc.len() < MAX_OSC_BYTES {
                    self.osc.push(byte);
                }
            }
        }
    }

    /// Applies a finished OSC payload, then clears it.
    fn finish_osc(&mut self, screen: &mut Screen) {
        if let Some((code, title)) = split_osc(&self.osc)
            && (code == 0 || code == 2)
        {
            screen.set_title(&title);
        }
        self.osc.clear();
    }

    /// Clears the parameter state of the sequence that just ended.
    fn reset_sequence(&mut self) {
        self.params.clear();
        self.colon.clear();
        self.accum = None;
        self.next_colon = false;
        self.private = None;
        self.intermediates.clear();
    }

    /// Closes the parameter currently being read.
    fn push_param(&mut self) {
        if self.params.len() < MAX_PARAMS {
            self.params.push(self.accum.take());
            self.colon.push(self.next_colon);
        } else {
            self.accum = None;
        }
        self.next_colon = false;
    }

    /// Parameter `index`, or `default` when it was omitted or never given.
    fn param(&self, index: usize, default: u16) -> u16 {
        match self.params.get(index) {
            Some(Some(value)) => *value,
            _ => default,
        }
    }

    /// Parameter `index` used as a repeat count: an omitted or `0` count means one.
    fn count(&self, index: usize) -> u16 {
        let value = self.param(index, 1);
        if value == 0 { 1 } else { value }
    }

    /// The pen with its glyph cleared, used as the fill for erase and scroll operations.
    ///
    /// The width is [`CellWidth::Narrow`]: a fill cell paints no glyph, so it must not claim
    /// two columns.
    fn blank_pen(&self) -> Cell {
        let mut cell = self.pen;
        cell.ch = ' ';
        cell.width = CellWidth::Narrow;
        cell
    }

    /// Executes a complete CSI sequence.
    fn dispatch(&mut self, screen: &mut Screen, final_byte: u8) {
        if let Some(private) = self.private {
            if private == b'?' {
                match final_byte {
                    b'h' => self.set_modes(screen, true),
                    b'l' => self.set_modes(screen, false),
                    // Any other private sequence (`>c`, `?n`, ...) is a query: never answered.
                    _ => {}
                }
            }
            return;
        }
        if !self.intermediates.is_empty() {
            // The only intermediate sequence we honour is DECSCUSR: `CSI Ps SP q`.
            if self.intermediates.as_slice() == b" " && final_byte == b'q' {
                let shape = match self.param(0, 0) {
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                screen.set_cursor_shape(shape);
            }
            return;
        }
        match final_byte {
            b'A' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(-count, 0);
            }
            b'B' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(count, 0);
            }
            b'C' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(0, count);
            }
            b'D' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(0, -count);
            }
            b'E' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(count, 0);
                screen.cursor_mut_set_col(0);
            }
            b'F' => {
                let count = i32::from(self.count(0));
                screen.cursor_mut_move(-count, 0);
                screen.cursor_mut_set_col(0);
            }
            b'G' => {
                let col = self.count(0).saturating_sub(1);
                screen.cursor_mut_set_col(col);
            }
            b'd' => {
                let row = self.count(0).saturating_sub(1);
                screen.cursor_mut_set_row(row);
            }
            b'H' | b'f' => {
                let row = self.count(0).saturating_sub(1);
                let col = self.count(1).saturating_sub(1);
                screen.cursor_mut_set_position(row, col);
            }
            b'J' => {
                let mode = self.param(0, 0);
                screen.erase_in_display(mode, self.blank_pen());
            }
            b'K' => {
                let mode = self.param(0, 0);
                screen.erase_in_line(mode, self.blank_pen());
            }
            b'L' => {
                let count = self.count(0);
                screen.insert_lines(count, self.blank_pen());
            }
            b'M' => {
                let count = self.count(0);
                screen.delete_lines(count, self.blank_pen());
            }
            b'@' => {
                let count = self.count(0);
                screen.insert_chars(count, self.blank_pen());
            }
            b'P' => {
                let count = self.count(0);
                screen.delete_chars(count, self.blank_pen());
            }
            b'X' => {
                let count = self.count(0);
                screen.erase_chars(count, self.blank_pen());
            }
            b'S' => {
                let count = self.count(0);
                screen.scroll_region_up(count);
            }
            b'T' => {
                let count = self.count(0);
                screen.scroll_region_down(count);
            }
            b'r' => {
                let top = self.count(0).saturating_sub(1);
                let bottom = self.param(1, screen.rows()).max(1).saturating_sub(1);
                screen.set_scroll_region(top, bottom);
            }
            b'm' => self.apply_sgr(),
            b's' => self.save_cursor(screen),
            b'u' => self.restore_cursor(screen),
            _ => {}
        }
    }

    /// Applies a DECSET (`enabled`) or DECRST (`!enabled`) private mode list.
    fn set_modes(&mut self, screen: &mut Screen, enabled: bool) {
        let modes: Vec<u16> = self.params.iter().flatten().copied().collect();
        for mode in modes {
            match mode {
                7 => screen.set_autowrap(enabled),
                25 => screen.set_cursor_visible(enabled),
                2004 => screen.set_bracketed_paste(enabled),
                47 | 1047 | 1049 => {
                    if enabled {
                        screen.enter_alternate();
                    } else {
                        screen.leave_alternate();
                    }
                }
                1048 => {
                    if enabled {
                        self.save_cursor(screen);
                    } else {
                        self.restore_cursor(screen);
                    }
                }
                // Cursor keys, insert and mouse modes are not honoured.
                _ => {}
            }
        }
    }

    /// Saves the cursor position and pen for DECRC.
    fn save_cursor(&mut self, screen: &Screen) {
        let cursor = screen.cursor();
        self.saved = Some(SavedCursor {
            row: cursor.row,
            col: cursor.col,
            pen: self.pen,
        });
    }

    /// Restores the position and pen saved by DECSC, if any.
    fn restore_cursor(&mut self, screen: &mut Screen) {
        if let Some(saved) = self.saved {
            self.pen = saved.pen;
            screen.cursor_mut_set_position(saved.row, saved.col);
        }
    }

    /// Applies an SGR parameter list to the pen.
    fn apply_sgr(&mut self) {
        if self.params.is_empty() {
            self.pen = Cell::default();
            return;
        }
        let mut index = 0;
        while index < self.params.len() {
            if self.colon.get(index).copied().unwrap_or(false) {
                // A sub-parameter of the code before it, already handled (or not ours).
                index += 1;
                continue;
            }
            let code = self.params.get(index).copied().flatten();
            match code {
                None | Some(0) => self.pen = Cell::default(),
                Some(1) => self.pen.bold = true,
                Some(2) => self.pen.dim = true,
                Some(3) => self.pen.italic = true,
                Some(4) => self.pen.underline = true,
                Some(7) => self.pen.inverse = true,
                Some(9) => self.pen.strikethrough = true,
                Some(22) => {
                    self.pen.bold = false;
                    self.pen.dim = false;
                }
                Some(23) => self.pen.italic = false,
                Some(24) => self.pen.underline = false,
                Some(27) => self.pen.inverse = false,
                Some(29) => self.pen.strikethrough = false,
                Some(value @ 30..=37) => self.pen.fg = Color::Indexed(narrow(value - 30)),
                Some(39) => self.pen.fg = Color::Default,
                Some(value @ 40..=47) => self.pen.bg = Color::Indexed(narrow(value - 40)),
                Some(49) => self.pen.bg = Color::Default,
                Some(value @ 90..=97) => self.pen.fg = Color::Indexed(narrow(value - 90 + 8)),
                Some(value @ 100..=107) => self.pen.bg = Color::Indexed(narrow(value - 100 + 8)),
                Some(38) | Some(48) => {
                    let consumed = self.apply_sgr_colour(index);
                    index += consumed;
                    continue;
                }
                // Blink, overline, fonts and anything unknown leave the pen untouched.
                Some(_) => {}
            }
            index += 1;
        }
    }

    /// Applies the extended colour of `38` (foreground) or `48` (background).
    ///
    /// `index` points at the `38`/`48`; the return value is how many parameters were
    /// consumed, always at least one so the caller cannot loop forever.
    fn apply_sgr_colour(&mut self, index: usize) -> usize {
        let foreground = matches!(self.params.get(index).copied().flatten(), Some(38));
        let kind = self.params.get(index + 1).copied().flatten();
        let mut consumed = 1;
        let colour = match kind {
            Some(5) => {
                let value = self.params.get(index + 2).copied().flatten().unwrap_or(0);
                consumed = 3;
                Some(Color::Indexed(narrow(value)))
            }
            Some(2) => {
                // `38;2;r;g;b` is the semicolon form; the ISO 8613-6 colon form
                // `38:2:r:g:b` flattens to the same list, and may carry an empty
                // colour-space slot (`38:2::r:g:b`) which is skipped here.
                let mut base = index + 2;
                if matches!(self.params.get(base), Some(None)) {
                    base += 1;
                }
                let channel = |offset: usize| -> u8 {
                    let value = self
                        .params
                        .get(base + offset)
                        .copied()
                        .flatten()
                        .unwrap_or(0);
                    narrow(value)
                };
                let colour = Color::Rgb(channel(0), channel(1), channel(2));
                consumed = (base + 3).saturating_sub(index);
                Some(colour)
            }
            // Truncated or unknown colour form: drop it without touching the pen.
            _ => None,
        };
        if let Some(colour) = colour {
            if foreground {
                self.pen.fg = colour;
            } else {
                self.pen.bg = colour;
            }
        }
        let available = self.params.len().saturating_sub(index).max(1);
        consumed.clamp(1, available)
    }
}

/// Narrows a parameter to a colour channel, saturating at 255.
fn narrow(value: u16) -> u8 {
    u8::try_from(value.min(255)).unwrap_or(255)
}

/// Splits an OSC payload into its numeric code and its text.
fn split_osc(payload: &[u8]) -> Option<(u16, String)> {
    let semicolon = payload.iter().position(|&byte| byte == b';')?;
    let digits = payload.get(..semicolon)?;
    let code: u16 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let text = payload.get(semicolon + 1..)?;
    Some((code, String::from_utf8_lossy(text).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Screen;

    /// Runs `input` through a fresh parser.
    fn run(screen: &mut Screen, input: &[u8]) {
        Parser::new().advance(screen, input);
    }

    /// Text of one visible row, right-trimmed, with continuation cells skipped the way a
    /// renderer walks a row.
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

    #[test]
    fn printable_text_fills_rows_and_wraps() {
        let mut screen = Screen::new(4, 3);
        run(&mut screen, b"abcdefghij");
        assert_eq!(text(&screen, 0), "abcd");
        assert_eq!(text(&screen, 1), "efgh");
        assert_eq!(text(&screen, 2), "ij");
        assert_eq!(screen.cursor().row, 2);
        assert_eq!(screen.cursor().col, 2);
    }

    #[test]
    fn c0_controls_move_the_cursor() {
        let mut screen = Screen::new(10, 3);
        run(&mut screen, b"abc\rX\r\nYZ\x08W\x1b[1;1Hw");
        assert_eq!(text(&screen, 0), "wbc");
        // CR is column 0, BS steps back one column, so "W" overwrote "Z".
        assert_eq!(text(&screen, 1), "YW");
    }

    #[test]
    fn line_feed_keeps_the_column() {
        // VT semantics: LF only moves down, a shell ends lines with CRLF.
        let mut screen = Screen::new(10, 2);
        run(&mut screen, b"ab\nc");
        assert_eq!(text(&screen, 0), "ab");
        assert_eq!(text(&screen, 1), "  c");
    }

    #[test]
    fn tab_stops_advance_to_the_next_multiple_of_eight() {
        let mut screen = Screen::new(20, 2);
        run(&mut screen, b"a\tb\tc");
        assert_eq!(screen.row(0)[0].ch, 'a');
        assert_eq!(screen.row(0)[8].ch, 'b');
        assert_eq!(screen.row(0)[16].ch, 'c');
    }

    #[test]
    fn utf8_split_across_advances() {
        let mut parser = Parser::new();
        let mut screen = Screen::new(20, 2);
        let bytes = "héllo wörld".as_bytes();
        // Feed one byte at a time: every multi-byte character is split.
        for chunk in bytes.chunks(1) {
            parser.advance(&mut screen, chunk);
        }
        assert_eq!(text(&screen, 0), "héllo wörld");

        let mut screen = Screen::new(10, 2);
        let mut parser = Parser::new();
        let emoji = "🦀ok".as_bytes();
        parser.advance(&mut screen, emoji.get(..2).unwrap_or_default());
        assert_eq!(text(&screen, 0), "");
        parser.advance(&mut screen, emoji.get(2..).unwrap_or_default());
        assert_eq!(text(&screen, 0), "🦀ok");
    }

    #[test]
    fn invalid_utf8_recovers_without_losing_following_text() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, &[0xff, 0xfe, b'o', b'k']);
        assert_eq!(text(&screen, 0), "ok");
        let mut screen = Screen::new(10, 2);
        // A lead byte followed by an ASCII break must not swallow the ASCII.
        run(&mut screen, &[0xc3, b'a', b'b']);
        assert_eq!(text(&screen, 0), "ab");
    }

    #[test]
    fn sgr_sets_and_resets_attributes() {
        let mut screen = Screen::new(6, 1);
        run(&mut screen, b"a\x1b[1;3;4;7;9;31;42mb\x1b[2mc\x1b[0md");
        let a = screen.row(0)[0];
        let b = screen.row(0)[1];
        let c = screen.row(0)[2];
        let d = screen.row(0)[3];
        assert_eq!(a, Cell::blank('a'));
        assert!(b.bold && b.italic && b.underline && b.inverse && b.strikethrough);
        assert!(!b.dim);
        assert_eq!(b.fg, Color::Indexed(1));
        assert_eq!(b.bg, Color::Indexed(2));
        assert_eq!(b.ch, 'b');
        // Only `dim` is added on top of the existing attributes.
        assert!(c.bold && c.dim && c.italic && c.underline);
        assert_eq!(c.fg, Color::Indexed(1));
        assert_eq!(d, Cell::blank('d'));
    }

    #[test]
    fn sgr_clears_individual_attributes() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"\x1b[1;2;3;4;7;9ma\x1b[22;23;24;27;29mb");
        let b = screen.row(0)[1];
        assert!(!b.bold && !b.dim && !b.italic && !b.underline && !b.inverse && !b.strikethrough);
    }

    #[test]
    fn sgr_bright_and_default_colours() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"\x1b[91;104ma\x1b[39;49mb");
        assert_eq!(screen.row(0)[0].fg, Color::Indexed(9));
        assert_eq!(screen.row(0)[0].bg, Color::Indexed(12));
        assert_eq!(screen.row(0)[1].fg, Color::Default);
        assert_eq!(screen.row(0)[1].bg, Color::Default);
    }

    #[test]
    fn sgr_extended_colours() {
        let mut screen = Screen::new(6, 1);
        run(
            &mut screen,
            b"\x1b[38;5;196;48;5;22ma\x1b[0m\x1b[38;2;10;20;30mb",
        );
        assert_eq!(screen.row(0)[0].fg, Color::Indexed(196));
        assert_eq!(screen.row(0)[0].bg, Color::Indexed(22));
        assert_eq!(screen.row(0)[1].fg, Color::Rgb(10, 20, 30));
    }

    #[test]
    fn sgr_colon_sub_parameters_do_not_leak_into_the_next_code() {
        let mut screen = Screen::new(4, 1);
        // `4:3` is a curly underline, not underline + italic.
        run(&mut screen, b"\x1b[4:3ma");
        let a = screen.row(0)[0];
        assert!(a.underline);
        assert!(!a.italic);
        // The colon colour form still resolves to the right RGB value.
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"\x1b[38:2::1:2:3ma");
        assert_eq!(screen.row(0)[0].fg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn sgr_uses_the_background_for_erase() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"abcd\r\x1b[44m\x1b[K");
        assert_eq!(screen.row(0)[0].bg, Color::Indexed(4));
        assert_eq!(screen.row(0)[3].bg, Color::Indexed(4));
        assert_eq!(screen.row(0)[0].ch, ' ');
    }

    #[test]
    fn cursor_movement_sequences() {
        let mut screen = Screen::new(10, 5);
        // CUP is 1-based.
        run(&mut screen, b"\x1b[3;4HX");
        assert_eq!(screen.row(2)[3].ch, 'X');
        assert_eq!((screen.cursor().row, screen.cursor().col), (2, 4));

        // CUB and CUF only move along the row.
        run(&mut screen, b"\x1b[2D\x1b[1CY");
        assert_eq!(screen.row(2)[3].ch, 'Y');
        assert_eq!((screen.cursor().row, screen.cursor().col), (2, 4));

        // CUU and CUD move by whole rows, keeping the column.
        run(&mut screen, b"\x1b[2A\x1b[1BU");
        assert_eq!(screen.row(1)[4].ch, 'U');

        // CHA and VPA are absolute and keep the other axis.
        run(&mut screen, b"\x1b[9Gv");
        assert_eq!(screen.row(1)[8].ch, 'v');
        run(&mut screen, b"\x1b[5dw");
        assert_eq!(screen.row(4)[9].ch, 'w');

        // CNL and CPL land on the left margin.
        run(&mut screen, b"\x1b[1Eq");
        assert_eq!(screen.row(4)[0].ch, 'q');
        run(&mut screen, b"\x1b[1Fp");
        assert_eq!(screen.row(3)[0].ch, 'p');
    }

    #[test]
    fn cursor_movement_clamps_at_the_edges() {
        let mut screen = Screen::new(5, 3);
        run(&mut screen, b"\x1b[99;99Ho");
        assert_eq!(screen.row(2)[4].ch, 'o');
        run(&mut screen, b"\x1b[99Ao");
        assert_eq!(screen.row(0)[4].ch, 'o');
        run(&mut screen, b"\x1b[99Do");
        assert_eq!(text(&screen, 0), "o   o");
        assert_eq!(screen.cursor().col, 1);
    }

    #[test]
    fn erase_in_line_modes() {
        let mut screen = Screen::new(6, 1);
        run(&mut screen, b"abcdef\x1b[1;3H\x1b[0K");
        assert_eq!(text(&screen, 0), "ab");
        run(&mut screen, b"\x1b[1;1H\x1b[0mabcdef\x1b[1;3H\x1b[1K");
        assert_eq!(text(&screen, 0), "   def");
        run(&mut screen, b"\x1b[1;3H\x1b[2K");
        assert_eq!(text(&screen, 0), "");
    }

    #[test]
    fn erase_in_display_modes() {
        let mut screen = Screen::new(3, 3);
        run(&mut screen, b"aaa\r\nbbb\r\nccc");
        run(&mut screen, b"\x1b[2;2H\x1b[0J");
        assert_eq!(text(&screen, 0), "aaa");
        assert_eq!(text(&screen, 1), "b");
        assert_eq!(text(&screen, 2), "");

        let mut screen = Screen::new(3, 3);
        run(&mut screen, b"aaa\r\nbbb\r\nccc");
        run(&mut screen, b"\x1b[2;2H\x1b[1J");
        assert_eq!(text(&screen, 0), "");
        assert_eq!(text(&screen, 1), "  b");
        assert_eq!(text(&screen, 2), "ccc");

        let mut screen = Screen::new(3, 3);
        run(&mut screen, b"aaa\r\nbbb\r\nccc");
        run(&mut screen, b"\x1b[2;2H\x1b[2J");
        assert_eq!(text(&screen, 0), "");
        assert_eq!(text(&screen, 1), "");
        assert_eq!(text(&screen, 2), "");
        // ED never moves the cursor.
        assert_eq!((screen.cursor().row, screen.cursor().col), (1, 1));
    }

    #[test]
    fn scrolling_into_history_shows_up_in_the_viewport() {
        let mut screen = Screen::new(6, 3);
        run(&mut screen, b"one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(screen.scrollback_len(), 1);
        assert_eq!(text(&screen, 0), "two");
        assert_eq!(text(&screen, 1), "three");
        assert_eq!(text(&screen, 2), "four");

        assert!(screen.scroll(-1));
        assert_eq!(screen.scroll_offset(), 1);
        assert_eq!(text(&screen, 0), "one");
        assert_eq!(text(&screen, 1), "two");
        assert_eq!(text(&screen, 2), "three");
        assert!(!screen.cursor().visible);

        // New output pulls the viewport back to the live bottom.
        run(&mut screen, b"!");
        assert_eq!(screen.scroll_offset(), 0);
        assert!(screen.cursor().visible);
        assert_eq!(text(&screen, 2), "four!");
    }

    #[test]
    fn insert_and_delete_lines_and_characters() {
        let mut screen = Screen::new(4, 3);
        run(&mut screen, b"aaaa\r\nbbbb\r\ncccc");
        run(&mut screen, b"\x1b[2;1H\x1b[1L");
        assert_eq!(text(&screen, 0), "aaaa");
        assert_eq!(text(&screen, 1), "");
        assert_eq!(text(&screen, 2), "bbbb");
        run(&mut screen, b"\x1b[2;1H\x1b[1M");
        assert_eq!(text(&screen, 0), "aaaa");
        assert_eq!(text(&screen, 1), "bbbb");
        assert_eq!(text(&screen, 2), "");

        let mut screen = Screen::new(6, 1);
        run(&mut screen, b"abcd\x1b[1;2H\x1b[2@");
        assert_eq!(text(&screen, 0), "a  bcd");
        run(&mut screen, b"\x1b[1;2H\x1b[2P");
        assert_eq!(text(&screen, 0), "abcd");
        run(&mut screen, b"\x1b[1;2H\x1b[2X");
        assert_eq!(text(&screen, 0), "a  d");
    }

    #[test]
    fn scroll_up_and_down_sequences_use_the_region() {
        let mut screen = Screen::new(3, 4);
        run(&mut screen, b"111\r\n222\r\n333\r\n444");
        run(&mut screen, b"\x1b[2;3r\x1b[S");
        assert_eq!(text(&screen, 0), "111");
        assert_eq!(text(&screen, 1), "333");
        assert_eq!(text(&screen, 2), "");
        assert_eq!(text(&screen, 3), "444");
        run(&mut screen, b"\x1b[T");
        assert_eq!(text(&screen, 1), "");
        assert_eq!(text(&screen, 2), "333");
    }

    #[test]
    fn region_line_feed_scrolls_only_the_region() {
        let mut screen = Screen::new(3, 4);
        run(&mut screen, b"\x1b[2;3r");
        run(&mut screen, b"\x1b[3;1Habc\r\nxyz");
        assert_eq!(text(&screen, 2), "xyz");
        assert_eq!(screen.scrollback_len(), 0);
    }

    #[test]
    fn reverse_index_and_nel() {
        let mut screen = Screen::new(3, 3);
        run(&mut screen, b"a\x1b[1;1H\x1bMX");
        assert_eq!(text(&screen, 0), "X");
        assert_eq!(text(&screen, 1), "a");
        run(&mut screen, b"\x1bEY");
        assert_eq!(text(&screen, 1), "Y");
    }

    #[test]
    fn osc_title_with_bel_and_st() {
        let mut screen = Screen::new(10, 1);
        run(&mut screen, b"\x1b]0;onyx shell\x07");
        assert_eq!(screen.title(), "onyx shell");
        run(&mut screen, b"\x1b]2;second\x1b\\");
        assert_eq!(screen.title(), "second");
        run(&mut screen, b"\x1b]7;/tmp\x07");
        assert_eq!(screen.title(), "second");
        assert_eq!(text(&screen, 0), "");
    }

    #[test]
    fn osc_title_split_across_advances() {
        let mut screen = Screen::new(10, 1);
        let mut parser = Parser::new();
        parser.advance(&mut screen, b"\x1b]0;split ti");
        assert_eq!(screen.title(), "");
        parser.advance(&mut screen, b"tle\x07");
        assert_eq!(screen.title(), "split title");
    }

    #[test]
    fn cursor_visibility_modes() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"\x1b[?25l");
        assert!(!screen.cursor().visible);
        run(&mut screen, b"\x1b[?25h");
        assert!(screen.cursor().visible);
        assert_eq!(text(&screen, 0), "");
    }

    #[test]
    fn bracketed_paste_mode_follows_decset_and_decrst() {
        let mut screen = Screen::new(10, 2);
        // Off until the shell asks for it.
        assert!(!screen.bracketed_paste_enabled());
        run(&mut screen, b"\x1b[?2004h");
        assert!(screen.bracketed_paste_enabled());
        run(&mut screen, b"\x1b[?2004l");
        assert!(!screen.bracketed_paste_enabled());
        // The parameter list form works too, and neighbouring modes stay independent.
        run(&mut screen, b"\x1b[?25;2004h");
        assert!(screen.cursor().visible);
        assert!(screen.bracketed_paste_enabled());
        // Reset without a parameter runs the same code path.
        run(&mut screen, b"\x1b[?2004;25l");
        assert!(!screen.bracketed_paste_enabled());
        assert!(!screen.cursor().visible);
        run(&mut screen, b"\x1b[?25h");
        assert!(screen.cursor().visible);
        // A neighbouring private mode must not enable paste.
        run(&mut screen, b"\x1b[?2005h\x1b[?1000h");
        assert!(!screen.bracketed_paste_enabled());
    }

    #[test]
    fn bracketed_paste_mode_does_not_leak_into_other_state() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, b"\x1b[?2004hX");
        // The sequence is consumed whole: no stray digits or `~`, pen untouched.
        assert_eq!(text(&screen, 0), "X");
        assert_eq!(screen.row(0)[0], Cell::blank('X'));
        assert_eq!(screen.cursor().col, 1);
        assert_eq!(screen.title(), "");
        run(&mut screen, b"\x1b[?2004lY");
        assert_eq!(text(&screen, 0), "XY");
        // `CSI ? 2004` without a final byte is still pending, not a mode change; the next
        // byte terminates the sequence as an unknown final byte and is dropped with it.
        run(&mut screen, b"\x1b[?2004Z!");
        assert_eq!(text(&screen, 0), "XY!");
        assert!(!screen.bracketed_paste_enabled());
    }

    #[test]
    fn bracketed_paste_mode_split_across_advances() {
        let mut parser = Parser::new();
        let mut screen = Screen::new(10, 1);
        // Byte by byte: the mode flips on the final byte only.
        for byte in b"\x1b[?2004h" {
            assert!(!screen.bracketed_paste_enabled());
            parser.advance(&mut screen, &[*byte]);
        }
        assert!(screen.bracketed_paste_enabled());
        for byte in b"\x1b[?2004l" {
            assert!(screen.bracketed_paste_enabled());
            parser.advance(&mut screen, &[*byte]);
        }
        assert!(!screen.bracketed_paste_enabled());
        // The split sequence left nothing on the grid and moved no cursor.
        assert_eq!(text(&screen, 0), "");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
        // A CRLF-separated pair of calls behaves like one, and text still lands.
        parser.advance(&mut screen, b"\x1b[?2004");
        parser.advance(&mut screen, b"hok");
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(text(&screen, 0), "ok");
    }

    #[test]
    fn bracketed_paste_is_cleared_by_ris_and_leaving_the_alternate_screen() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, b"\x1b[?2004h\x1bc");
        assert!(!screen.bracketed_paste_enabled());
        // A full-screen program that exits without its own DECRST cannot leave paste on.
        run(&mut screen, b"\x1b[?2004h\x1b[?1049h");
        assert!(screen.bracketed_paste_enabled());
        run(&mut screen, b"\x1b[?1049l");
        assert!(!screen.bracketed_paste_enabled());
    }

    #[test]
    fn alternate_screen_modes_restore_the_primary_buffer() {
        let mut screen = Screen::new(4, 2);
        run(&mut screen, b"main");
        run(&mut screen, b"\x1b[?1049h");
        assert_eq!(text(&screen, 0), "");
        run(&mut screen, b"alt");
        run(&mut screen, b"\x1b[?1049l");
        assert_eq!(text(&screen, 0), "main");
        // The alternate buffer never reached scrollback.
        assert_eq!(screen.scrollback_len(), 0);
    }

    #[test]
    fn decsc_and_decrc_restore_position_and_pen() {
        let mut screen = Screen::new(6, 2);
        run(
            &mut screen,
            b"\x1b[1;3H\x1b[31m\x1b7\x1b[2;1H\x1b[0mxx\x1b8m",
        );
        assert_eq!(screen.row(0)[2].ch, 'm');
        assert_eq!(screen.row(0)[2].fg, Color::Indexed(1));
        assert_eq!(text(&screen, 0), "  m");
    }

    #[test]
    fn cursor_shape_follows_decscusr() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, b"\x1b[2 q");
        assert_eq!(screen.cursor().shape, CursorShape::Block);
        run(&mut screen, b"\x1b[4 q");
        assert_eq!(screen.cursor().shape, CursorShape::Underline);
        run(&mut screen, b"\x1b[6 q");
        assert_eq!(screen.cursor().shape, CursorShape::Bar);
        run(&mut screen, b"\x1b[1 q");
        assert_eq!(screen.cursor().shape, CursorShape::Block);
    }

    #[test]
    fn unknown_sequences_do_not_corrupt_following_text() {
        let mut screen = Screen::new(12, 2);
        run(&mut screen, b"\x1b[99;99;99za");
        assert_eq!(text(&screen, 0), "a");
        run(&mut screen, b"\x1b[>4;2mb");
        assert_eq!(text(&screen, 0), "ab");
        run(&mut screen, b"\x1b[?2004hc");
        assert_eq!(text(&screen, 0), "abc");
        run(&mut screen, b"\x1b_apc payload\x1b\\d");
        assert_eq!(text(&screen, 0), "abcd");
        run(&mut screen, b"\x1bPdcs payload\x1b\\e");
        assert_eq!(text(&screen, 0), "abcde");
        run(&mut screen, b"\x1b(Bf");
        assert_eq!(text(&screen, 0), "abcdef");
        run(&mut screen, b"\x1b#8g");
        assert_eq!(text(&screen, 0), "abcdefg");
        run(&mut screen, b"\x1b[?5Wh");
        assert_eq!(text(&screen, 0), "abcdefgh");
    }

    #[test]
    fn aborted_sequences_are_dropped() {
        let mut screen = Screen::new(8, 1);
        run(&mut screen, b"\x1b[31\x18a");
        assert_eq!(text(&screen, 0), "a");
        assert_eq!(screen.row(0)[0].fg, Color::Default);
        run(&mut screen, b"\x1b]0;title\x18b");
        assert_eq!(text(&screen, 0), "ab");
        assert_eq!(screen.title(), "");
    }

    #[test]
    fn full_reset_clears_the_screen() {
        let mut screen = Screen::new(4, 2);
        run(&mut screen, b"\x1b[31mabc\x1b]0;t\x07\x1bc");
        assert_eq!(text(&screen, 0), "");
        assert_eq!(screen.title(), "");
        run(&mut screen, b"d");
        assert_eq!(screen.row(0)[0].fg, Color::Default);
    }

    #[test]
    fn escape_split_across_advances() {
        let mut screen = Screen::new(6, 1);
        let mut parser = Parser::new();
        for byte in b"\x1b[1;3H\x1b[38;2;1;2;3mX" {
            parser.advance(&mut screen, &[*byte]);
        }
        assert_eq!(screen.row(0)[2].ch, 'X');
        assert_eq!(screen.row(0)[2].fg, Color::Rgb(1, 2, 3));
    }

    #[test]
    fn wide_characters_take_two_columns() {
        let mut screen = Screen::new(4, 1);
        run(&mut screen, "あい".as_bytes());
        assert_eq!(screen.row(0)[0].ch, 'あ');
        assert_eq!(screen.row(0)[0].width, CellWidth::Wide);
        assert_eq!(screen.row(0)[1].width, CellWidth::Continuation);
        assert!(screen.row(0)[1].is_continuation());
        assert_eq!(screen.row(0)[2].ch, 'い');
        assert_eq!(screen.row(0)[2].width, CellWidth::Wide);
        assert_eq!(screen.row(0)[3].width, CellWidth::Continuation);
        // Two glyphs of two columns each fill the four-column row exactly.
        assert_eq!(screen.cursor().col, 3);
        assert_eq!(text(&screen, 0), "あい");
    }

    #[test]
    fn a_wide_glyph_wraps_whole_at_the_margin() {
        let mut screen = Screen::new(3, 2);
        // Two columns of ASCII are left, so the wide glyph moves to the next line.
        run(&mut screen, "abあx".as_bytes());
        assert_eq!(text(&screen, 0), "ab");
        assert_eq!(text(&screen, 1), "あx");
        assert_eq!(screen.row(0)[2].ch, ' ');
        assert_eq!(screen.row(1)[0].width, CellWidth::Wide);
        assert_eq!(screen.row(1)[1].width, CellWidth::Continuation);
        assert_eq!(screen.row(1)[2].ch, 'x');
    }

    #[test]
    fn emoji_output_keeps_the_columns_of_the_next_glyph() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, "🦀ok\r\n📁test".as_bytes());
        assert_eq!(text(&screen, 0), "🦀ok");
        assert_eq!(text(&screen, 1), "📁test");
        // `ok` starts at column 2, `test` after a two-column folder glyph at column 2.
        assert_eq!(screen.row(0)[2].ch, 'o');
        assert_eq!(screen.row(1)[2].ch, 't');
    }

    #[test]
    fn decawm_off_keeps_writing_on_the_last_column() {
        let mut screen = Screen::new(4, 2);
        run(&mut screen, b"\x1b[?7labcdef");
        // The last column is overwritten instead of wrapping to the next line.
        assert_eq!(text(&screen, 0), "abcf");
        assert_eq!(text(&screen, 1), "");
        // `?7h` turns wrapping back on.
        run(&mut screen, b"\x1b[?7h");
        run(&mut screen, b"\x1b[1;4H");
        run(&mut screen, b"xy");
        assert_eq!(text(&screen, 1), "y");
        // Unknown private modes around it stay inert.
        run(&mut screen, b"\x1b[?7;9999l\x1b[2;1Hzz");
        assert_eq!(text(&screen, 1), "zz");
    }

    /// Cheap local check of the half-glyph rules from the grid documentation.
    fn assert_rows_are_whole(screen: &Screen) {
        for row in 0..screen.rows() {
            let cells = screen.row(row);
            for (col, cell) in cells.iter().enumerate() {
                match cell.width {
                    CellWidth::Wide => {
                        assert!(
                            col + 1 < cells.len(),
                            "wide at the last column of row {row}"
                        );
                        assert_eq!(cells[col + 1].width, CellWidth::Continuation);
                    }
                    CellWidth::Continuation => {
                        assert!(col > 0, "continuation at column 0 of row {row}");
                        assert_eq!(cells[col - 1].width, CellWidth::Wide);
                        assert_eq!(cell.ch, ' ');
                    }
                    CellWidth::Narrow => {}
                }
            }
        }
    }

    #[test]
    fn escape_sequences_never_leave_half_a_glyph() {
        // A grab bag of the operations that move or overwrite single columns.
        let mut screen = Screen::new(8, 3);
        run(&mut screen, "日本語abc\r\nあ".as_bytes());
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[1;2H\x1b[2P");
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[1;1H\x1b[1@");
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[1;3H\x1b[2X");
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[1;1H\x1b[1K");
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[2;1H\x1b[0K");
        assert_rows_are_whole(&screen);
        run(&mut screen, "\x1b[1;1Hい\x1b[S".as_bytes());
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[L\x1b[M");
        assert_rows_are_whole(&screen);
        run(&mut screen, b"\x1b[2J");
        assert_rows_are_whole(&screen);
        assert_eq!(text(&screen, 0), "");
    }
}
