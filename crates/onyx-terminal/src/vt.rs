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
//!   `?1048`, `?2004` (bracketed paste, read back through
//!   [`Screen::bracketed_paste_enabled`]), and `?9`/`?1000`/`?1002`/`?1003` with `?1006`
//!   (mouse reporting, read back through [`Screen::mouse_protocol`] and
//!   [`Screen::mouse_sgr`]).
//! - OSC for the window title (codes 0 and 2), the shell's working directory (code 7, a
//!   `file://` URL naming this machine and a drive-qualified path, read back through
//!   [`Screen::reported_cwd`]) and the prompt markers (code 133, read back through
//!   [`Screen::prompt_state`]), each terminated by BEL or ST. A payload longer than
//!   [`MAX_OSC_BYTES`] is discarded instead of being cut short, so a report too long to keep
//!   leaves the previous state alone.
//! - ESC sequences DECSC, DECRC, IND, NEL, RI and RIS.
//!
//! # What is deliberately not implemented
//!
//! - Any DCS, SOS, PM or APC string payload is skipped up to ST, so binaries cannot leak
//!   into the grid.
//! - Device queries are never answered (`DSR`, `DA`, `DECRQM`, window ops): the parser has
//!   no write path to the shell, and answering from here would need a channel the session
//!   owns. The shells Onyx runs (cmd, PowerShell) do not need them to start.
//! - No origin mode (`?6`), so CUP is always absolute; no insert mode, no sixel, no
//!   double-width/height lines. Autowrap (`?7`) *is* honoured: `?7l` makes the
//!   last column the end of the line, so further glyphs overwrite it instead of wrapping.
//!   Reflow on resize is not a parser concern; the grid owns it. Bracketed paste (`?2004`)
//!   is *reported* but never sent: the marker bytes come from
//!   [`crate::input::encode_paste`] when the UI pastes.
//! - Mouse modes are *reported* but never acted on: this crate has no pointer, so it only
//!   remembers what the program asked for and the UI encodes the bytes. The URXVT/`?1015` and
//!   UTF-8/`?1005` coordinate encodings are not understood (`?1006` SGR is), so a program that
//!   asks for one of those falls back to the legacy form.
//! - The OSC 133 markers are taken at face value and never inferred: a quiet command is not
//!   "running" and loud output is not "busy", so a shell without the integration simply leaves
//!   [`Screen::prompt_state`] at its default.
//! - No charset designators (ESC `(B` and friends are consumed and ignored), no keypad
//!   modes, no tab-stop setting.
//! - Unknown or malformed sequences are consumed up to and including their final byte and
//!   then dropped, so the text after them still lands on the grid.

use std::path::PathBuf;

use crate::grid::{Cell, CellWidth, Color, CursorShape, MouseProtocol, PromptState, Screen};

/// Maximum number of CSI parameters kept; the rest of a longer sequence is dropped.
const MAX_PARAMS: usize = 32;

/// Maximum OSC payload retained; a longer payload is discarded whole, never cut short.
///
/// Truncating would hand the state machine half a payload, and half a URL can still decode into
/// a plausible directory (`file:///C:/a/very/long...` cut in the middle still names a path), so
/// the shell's report would silently disagree with where the shell really is. A dropped report
/// only means the previous directory stays; see [`decode_file_url`].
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
    /// The OSC payload grew past [`MAX_OSC_BYTES`], so it is being discarded until it ends.
    osc_overflowed: bool,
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
            osc_overflowed: false,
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
                    self.reset_osc();
                    self.state = State::Ground;
                }
                _ => {
                    self.reset_osc();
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
                self.reset_osc();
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
                self.reset_osc();
                self.state = State::Ground;
            }
            _ => self.push_osc_byte(byte),
        }
    }

    /// Adds one byte to the OSC payload, discarding the whole payload once it is too long.
    ///
    /// The buffer is emptied at the moment it would overflow and every following byte is
    /// ignored until the terminator: a report too long to keep is not a report to shorten.
    fn push_osc_byte(&mut self, byte: u8) {
        if self.osc_overflowed {
            return;
        }
        if self.osc.len() < MAX_OSC_BYTES {
            self.osc.push(byte);
        } else {
            self.osc.clear();
            self.osc_overflowed = true;
        }
    }

    /// Drops the OSC payload being collected, oversized or not.
    fn reset_osc(&mut self) {
        self.osc.clear();
        self.osc_overflowed = false;
    }

    /// Applies a finished OSC payload, then clears it.
    ///
    /// Only the codes that carry state are read: the window title (0 and 2), the shell's
    /// working directory (7) and its prompt markers (133). Every other code — including a
    /// colour palette or a hyperlink — is dropped without touching anything, and a payload this
    /// module cannot decode leaves the previous value in place rather than clearing it. A
    /// payload that grew past [`MAX_OSC_BYTES`] is one of those: it was discarded as it arrived
    /// instead of being cut short, so nothing of it is applied.
    fn finish_osc(&mut self, screen: &mut Screen) {
        let overflowed = std::mem::take(&mut self.osc_overflowed);
        if !overflowed && let Some((code, text)) = split_osc(&self.osc) {
            match code {
                0 | 2 => screen.set_title(&text),
                7 => {
                    if let Some(cwd) = decode_file_url(&text) {
                        screen.set_reported_cwd(cwd);
                    }
                }
                133 => {
                    if let Some(state) = prompt_state_of(&text) {
                        screen.set_prompt_state(state);
                    }
                }
                _ => {}
            }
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
    ///
    /// Modes are applied in the order they were written, so `?1000;1006h` sets both the
    /// protocol and the encoding, and `?1000l;1002h` ends up in `AnyMotion`.
    ///
    /// Mouse reporting is one protocol at a time, not four switches: xterm lets the modes
    /// overlap, but every program asks for exactly one of them and turns it off again with
    /// `?1000l`, `?1002l` or `?1003l`. Disabling any of them therefore stops reporting, which
    /// is what those programs mean. `?1002` (report while a button is held) and `?1003` (report
    /// every motion) both map to [`MouseProtocol::AnyMotion`] for now: the UI reports motion
    /// either way, so telling them apart buys nothing yet.
    fn set_modes(&mut self, screen: &mut Screen, enabled: bool) {
        let modes: Vec<u16> = self.params.iter().flatten().copied().collect();
        for mode in modes {
            match mode {
                7 => screen.set_autowrap(enabled),
                25 => screen.set_cursor_visible(enabled),
                2004 => screen.set_bracketed_paste(enabled),
                9 | 1000 | 1002 | 1003 => {
                    let protocol = if enabled {
                        match mode {
                            9 => MouseProtocol::X10,
                            1000 => MouseProtocol::Button,
                            // Drag and any-motion are treated alike; see above.
                            _ => MouseProtocol::AnyMotion,
                        }
                    } else {
                        MouseProtocol::Off
                    };
                    screen.set_mouse_protocol(protocol);
                }
                1006 => screen.set_mouse_sgr(enabled),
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
                // Cursor keys, insert mode, the URXVT/UTF-8 mouse encodings and anything else
                // are not honoured: unknown private modes must not change any state.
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

/// Maps the text of an OSC 133 payload (the part after `133;`) to a prompt state.
///
/// The markers understood are the four of the prompt-marking protocol:
///
/// - `A` — the prompt starts; the shell is waiting for input;
/// - `B` — the prompt ends and the command line begins; still waiting for input;
/// - `C` — the command line was accepted; a command is running;
/// - `D` — the command finished; the shell is at a prompt again. The exit code some shells
///   append (`133;D;1`) and every other sub-parameter are ignored.
///
/// Anything else — an empty payload, a `133;L` line marker, a private extension — returns
/// `None`, which leaves the previous state alone. That matters: a partial or unknown marker
/// must never look like "bursting" or "idle", because the UI acts on the difference.
fn prompt_state_of(text: &str) -> Option<PromptState> {
    let marker = text.split(';').next()?;
    match marker {
        "A" | "B" | "D" => Some(PromptState::Ready),
        "C" => Some(PromptState::Running),
        _ => None,
    }
}

/// Decodes an OSC 7 payload (the part after `7;`) into the Windows path the shell reported.
///
/// Accepted form: `file://<host>/<path>`, where the host is empty or `localhost` and the path is
/// drive-qualified — `file:///C:/Users/me`, `file://localhost/C:/Users/me`, and the
/// `file://C:/Users/me` form some shells send, with no slash in front of the drive. A drive
/// letter is accepted in either case.
///
/// The path is percent-decoded (`%20` is a space) and may carry an escaped separator; see
/// [`to_windows_path`].
///
/// A report from another host is *not* reinterpreted locally: `file://build-pc/share` names a
/// directory on that machine, and dropping the authority would turn it into `\share`, a place on
/// whatever drive happens to be current here. Such a report is ignored like every other one this
/// module cannot decode — the previous directory stays, because the shell is still the same
/// shell and a value another mechanism found must not be erased by a report that means something
/// else. The same goes for a path without a drive letter (`file:///etc/hosts`) and for a
/// non-`file` scheme, a payload that is not a URL at all (a bare `/tmp`, the `OSC 7` some tools
/// send as a plain path) and a `file://` URL without any path.
fn decode_file_url(text: &str) -> Option<PathBuf> {
    let (scheme, rest) = text.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    // A query or fragment never belongs to the path, and neither character can appear in a
    // Windows file name, so cutting them here cannot lose a directory.
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    // The authority runs up to the first separator; an empty one is `file:///C:/x`.
    let (authority, path) = match rest.find('/') {
        Some(slash) => rest.split_at(slash),
        None => (rest, ""),
    };
    // Some shells omit the slash in front of the drive (`file://C:/Users`), which parses as a
    // one-letter host followed by a colon. Take that letter as the drive it obviously is. Every
    // other authority has to name this machine, or the report is about another one.
    let path = if is_drive(authority) {
        format!("{authority}{path}")
    } else if is_local_authority(authority) {
        path.to_owned()
    } else {
        return None;
    };
    if path.is_empty() {
        return None;
    }
    to_windows_path(&path).map(PathBuf::from)
}

/// Whether `text` is a bare Windows drive spec: one ASCII letter followed by a colon.
fn is_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether the authority of a `file://` URL names this machine: the empty authority of
/// `file:///C:/x`, or `localhost` in either case.
///
/// Anything else is another machine. This is a single-machine terminal, so a report from another
/// host cannot describe a directory here, and treating its share name as a local path would
/// silently switch the explorer to an unrelated folder (usually on the current drive).
fn is_local_authority(authority: &str) -> bool {
    authority.is_empty() || authority.eq_ignore_ascii_case("localhost")
}

/// Turns a URL path into a Windows path: percent-decoded, backslash-separated, and without the
/// separator that stands in front of a drive letter.
///
/// `%XX` escapes are decoded *before* the separators are converted, so an escaped `/` becomes a
/// real separator and a directory that contains a space or a `%` arrives intact. The drive
/// letter is normalised to upper case so a comparison against an explorer path does not depend
/// on how the shell spelled it; the rest of the path keeps its case, which Windows tolerates
/// either way.
///
/// Returns `None` for a path that is not drive-qualified and absolute (`C:\Users\me`), which
/// includes every path without a drive letter: a URL path starts with a separator, but on
/// Windows that separator alone is relative to whatever drive is current, so `file:///etc` is
/// not an absolute directory that can be adopted.
fn to_windows_path(url_path: &str) -> Option<String> {
    let separated = percent_decode(url_path).replace('/', "\\");
    let without_root = separated.strip_prefix('\\').unwrap_or(&separated);
    let bytes = without_root.as_bytes();
    let drive_qualified =
        bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !drive_qualified {
        return None;
    }
    let letter = char::from(bytes[0].to_ascii_uppercase());
    let rest = without_root.get(1..).unwrap_or_default();
    Some(format!("{letter}{rest}"))
}

/// Decodes the `%XX` escapes of a URL path, keeping a malformed escape as it was written.
///
/// Only `%` is special: a `+` in a *path* is a plus sign, not a space (that rule belongs to
/// query strings), and a Windows directory may really be called `C++ notes`. Invalid UTF-8 after
/// decoding becomes a replacement character rather than an error, because a lost directory is
/// still better than a lost path.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != b'%' {
            out.push(byte);
            index += 1;
            continue;
        }
        let escape = bytes
            .get(index + 1)
            .copied()
            .and_then(hex_value)
            .zip(bytes.get(index + 2).copied().and_then(hex_value));
        match escape {
            Some((high, low)) => {
                out.push((high << 4) | low);
                index += 3;
            }
            None => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Numeric value of one hexadecimal digit, `None` for anything else.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Screen;
    use std::path::Path;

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

    /// Replaces the former `bracketed_paste_is_cleared_by_ris_and_leaving_the_alternate_screen`,
    /// which asserted that leaving the alternate screen wiped bracketed paste. That was F2d: the
    /// shell had set the mode before the program started, so losing it made the next paste go out
    /// unbracketed and every line of it execute. RIS still clears it, and a mode set *inside* the
    /// program's buffer still goes away with that buffer.
    #[test]
    fn leaving_the_alternate_screen_restores_the_process_modes_the_shell_set() {
        let mut screen = Screen::new(10, 2);
        // The shell turned bracketed paste and mouse reporting on at its prompt.
        run(&mut screen, b"\x1b[?2004h\x1b[?1000;1006h");
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());

        // A full-screen program enters, changes the modes for its own use and exits.
        run(&mut screen, b"\x1b[?1049h");
        run(&mut screen, b"\x1b[?2004l\x1b[?1000;1006l\x1b[?1003h");
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        assert!(!screen.mouse_sgr());
        run(&mut screen, b"\x1b[?1049l");

        // The prompt's modes are back: a paste after `vim` exits is bracketed again, and a click
        // is reported again instead of becoming a selection.
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());
        // Leaving without having entered changes nothing.
        run(&mut screen, b"\x1b[?1049l");
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
    }

    #[test]
    fn ris_clears_the_process_modes_even_inside_the_alternate_screen() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, b"\x1b[?2004h\x1b[?1002;1006h");
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        assert!(screen.mouse_sgr());
        // RIS inside the full-screen buffer still means "forget everything the shell said".
        run(&mut screen, b"\x1b[?1049h\x1bc");
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        // The parked primary modes were wiped with the buffer, so nothing comes back.
        run(&mut screen, b"\x1b[?1049l");
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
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

    /// Replaces the former `osc_seven_decodes_hosts_and_drives`, which asserted that a report
    /// from a foreign host was accepted and that a drive-less path stayed root-relative. Both
    /// are the defect fixed here, so the accepted cases are asserted on their own and the
    /// rejected ones in `osc_seven_rejects_foreign_hosts_and_drive_less_paths`.
    #[test]
    fn osc_seven_accepts_local_drive_qualified_paths() {
        let mut screen = Screen::new(10, 2);
        assert_eq!(screen.reported_cwd(), None);
        // The documented form: `localhost`, then a drive path.
        run(&mut screen, b"\x1b]7;file://localhost/C:/Users/me\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Users\\me")));
        // An empty host is the same thing.
        run(&mut screen, b"\x1b]7;file:///D:/work\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("D:\\work")));
        // `localhost` is the local machine in either case.
        run(&mut screen, b"\x1b]7;file://LocalHost/C:/src\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\src")));
        // A drive letter is case-insensitive and comes out upper case, so comparing it with an
        // explorer path does not depend on how the shell spelled it.
        run(&mut screen, b"\x1b]7;file:///c:/Users/me\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Users\\me")));
        // A shell that dropped the slash in front of the drive is understood too.
        run(&mut screen, b"\x1b]7;file://C:/Users/me\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Users\\me")));
        // The drive letter itself is the only thing upper-cased.
        run(&mut screen, b"\x1b]7;file:///e:/Mixed/Case\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("E:\\Mixed\\Case")));
        // A drive root is a directory like any other.
        run(&mut screen, b"\x1b]7;file:///D:/\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("D:\\")));
        // OSC 7 never touches the title, and the title's own code still works.
        assert_eq!(screen.title(), "");
        run(&mut screen, b"\x1b]0;onyx\x07");
        assert_eq!(screen.title(), "onyx");
    }

    /// The second half of F2b: a report this terminal cannot place locally is ignored rather
    /// than reinterpreted, and never erases a directory that is already known.
    #[test]
    fn osc_seven_rejects_foreign_hosts_and_drive_less_paths() {
        let mut screen = Screen::new(10, 2);
        // Nothing known yet: an unusable report leaves the value unset.
        run(&mut screen, b"\x1b]7;file://evil.example/C:/x\x07");
        assert_eq!(screen.reported_cwd(), None);
        run(&mut screen, b"\x1b]7;file:///etc/hosts\x07");
        assert_eq!(screen.reported_cwd(), None);

        let keep = Path::new("C:\\Keep");
        run(&mut screen, b"\x1b]7;file:///C:/Keep\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        // A foreign host names a directory on another machine. Dropping the authority would
        // turn `file://host/share` into `\share`, a folder on whatever drive happens to be
        // current here, so the whole report is dropped instead.
        for report in [
            &b"\x1b]7;file://evil.example/C:/x\x07"[..],
            &b"\x1b]7;file://evil.example/share\x07"[..],
            &b"\x1b]7;file://build-pc/C:/src\x07"[..],
            // A drive-less URL path is relative to the current drive, not absolute.
            &b"\x1b]7;file:///etc/hosts\x07"[..],
            &b"\x1b]7;file://localhost/etc/hosts\x07"[..],
            // `C:` alone means "the current directory of drive C:", not a folder to adopt.
            &b"\x1b]7;file:///C:\x07"[..],
            &b"\x1b]7;file://C:\x07"[..],
            // A bare share name on a drive-less path is the same defect in one segment.
            &b"\x1b]7;file:///share\x07"[..],
        ] {
            run(&mut screen, report);
            assert_eq!(
                screen.reported_cwd(),
                Some(keep),
                "{} should not have been adopted",
                String::from_utf8_lossy(report)
            );
        }
        // None of it reached the grid or moved the cursor.
        assert_eq!(text(&screen, 0), "");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
    }

    /// F2a: an OSC payload past the cap is dropped whole. The truncated leftovers of a long
    /// `OSC 7` used to decode into a directory the shell was never in.
    #[test]
    fn over_long_osc_is_discarded_instead_of_truncated() {
        let mut screen = Screen::new(10, 2);
        let keep = Path::new("C:\\Keep");
        run(&mut screen, b"\x1b]7;file:///C:/Keep\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        run(&mut screen, b"\x1b]0;short title\x07");
        assert_eq!(screen.title(), "short title");

        // A 5000-byte OSC 7: a real URL, then padding, then the terminator. It used to keep the
        // first 4096 bytes, so the trimmed path was adopted as the shell's directory.
        let mut payload = Vec::from(&b"\x1b]7;file:///C:/Other/"[..]);
        payload.resize(5000 - 1, b'a');
        payload.push(0x07);
        assert!(payload.len() > MAX_OSC_BYTES);
        run(&mut screen, &payload);
        assert_eq!(screen.reported_cwd(), Some(keep));
        assert_eq!(screen.title(), "short title");

        // The same for a title: nothing of an oversized payload is applied.
        let mut payload = Vec::from(&b"\x1b]2;"[..]);
        payload.resize(5000 - 1, b'b');
        payload.push(0x07);
        run(&mut screen, &payload);
        assert_eq!(screen.title(), "short title");

        // A payload exactly at the cap still fits, so the rule is "too long", not "long".
        let prefix = b"\x1b]7;file:///C:/Pad/";
        let mut payload = Vec::from(&prefix[..]);
        payload.resize(MAX_OSC_BYTES - 1, b'c');
        payload.push(0x07);
        run(&mut screen, &payload);
        let mut expected = String::from("C:\\Pad\\");
        expected.extend(std::iter::repeat_n('c', MAX_OSC_BYTES - 1 - prefix.len()));
        assert_eq!(screen.reported_cwd(), Some(Path::new(&expected)));

        // Whatever the padded report did, none of these payloads reached the grid.
        assert_eq!(text(&screen, 0), "");
    }

    #[test]
    fn osc_seven_decodes_percent_escapes() {
        let mut screen = Screen::new(10, 2);
        run(
            &mut screen,
            b"\x1b]7;file://localhost/C:/Users/me/My%20Docs\x07",
        );
        assert_eq!(
            screen.reported_cwd(),
            Some(Path::new("C:\\Users\\me\\My Docs"))
        );
        // Lower-case hex digits, an escaped separator and an escaped per-cent sign.
        run(&mut screen, b"\x1b]7;file:///C:/a%2fb%20c%25\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\a\\b c%")));
        // A `+` is a plus sign in a path, and a malformed escape is kept as written.
        run(&mut screen, b"\x1b]7;file:///C:/C++%20notes/100%zz\x07");
        assert_eq!(
            screen.reported_cwd(),
            Some(Path::new("C:\\C++ notes\\100%zz"))
        );
    }

    #[test]
    fn osc_seven_ignores_what_it_cannot_decode() {
        let mut screen = Screen::new(10, 2);
        // Nothing known yet: a report it cannot read leaves the value unset.
        run(&mut screen, b"\x1b]7;https://example.com/C:/Other\x07");
        assert_eq!(screen.reported_cwd(), None);
        run(&mut screen, b"\x1b]7;file://\x07");
        assert_eq!(screen.reported_cwd(), None);
        let keep = Path::new("C:\\Keep");
        run(&mut screen, b"\x1b]7;file:///C:/Keep\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        // A non-file scheme, a bare path and an unrelated OSC must not clear a known
        // directory: another mechanism may have found it and the shell is only being noisy.
        run(&mut screen, b"\x1b]7;https://example.com/C:/Other\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        run(&mut screen, b"\x1b]7;ssh://host/C:/Other\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        run(&mut screen, b"\x1b]7;/tmp\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        run(&mut screen, b"\x1b]7;file://\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        run(&mut screen, b"\x1b]0;title\x07\x1b]4;0;rgb:00/00/00\x07");
        assert_eq!(screen.reported_cwd(), Some(keep));
        // None of it reached the grid or moved the cursor.
        assert_eq!(text(&screen, 0), "");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
    }

    #[test]
    fn osc_seven_and_133_survive_being_split() {
        let mut screen = Screen::new(10, 2);
        let mut parser = Parser::new();
        // OSC 7, one byte per call, BEL-terminated.
        for byte in b"\x1b]7;file:///C:/Pro" {
            parser.advance(&mut screen, &[*byte]);
            assert_eq!(screen.reported_cwd(), None);
        }
        parser.advance(&mut screen, b"gram Files\x07");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Program Files")));

        // OSC 133, split inside the payload and inside the ST terminator.
        parser.advance(&mut screen, b"\x1b]133;");
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        parser.advance(&mut screen, b"C");
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        parser.advance(&mut screen, b"\x1b");
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        parser.advance(&mut screen, b"\\");
        assert_eq!(screen.prompt_state(), PromptState::Running);
        // A continuation after the split must behave like the rest of the payload.
        parser.advance(&mut screen, b"\x1b]13");
        parser.advance(&mut screen, b"3;D;0\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // Nothing of either OSC reached the grid, and the cursor never moved.
        assert_eq!(text(&screen, 0), "");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
    }

    #[test]
    fn osc_133_marks_the_prompt_and_the_command() {
        let mut screen = Screen::new(20, 4);
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        run(&mut screen, b"PS C:\\> \x1b]133;A\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // Ordinary output is not a signal: only a marker changes the state.
        run(&mut screen, b"echo hi\r\nhi\r\n");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        run(&mut screen, b"\x1b]133;B\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        run(&mut screen, b"\x1b]133;C\x07");
        assert_eq!(screen.prompt_state(), PromptState::Running);
        // A silent command stays Running: nothing but a marker may end it.
        assert_eq!(screen.prompt_state(), PromptState::Running);
        run(&mut screen, b"\x1b]133;D\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // The exit-code form and an unused sub-parameter behave like the bare marker.
        run(&mut screen, b"\x1b]133;C\x07\x1b]133;D;7\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        run(&mut screen, b"\x1b]133;A;cl=line\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // Unknown markers leave the last real one alone, in both directions.
        run(&mut screen, b"\x1b]133;C\x07\x1b]133;L\x07");
        assert_eq!(screen.prompt_state(), PromptState::Running);
        run(&mut screen, b"\x1b]133;A\x07\x1b]133;X;1;2\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // A payload without a marker at all is not a state change either.
        run(&mut screen, b"\x1b]133\x07\x1b]133;\x07");
        assert_eq!(screen.prompt_state(), PromptState::Ready);
    }

    #[test]
    fn prompt_markers_never_touch_the_grid() {
        let mut screen = Screen::new(12, 2);
        run(
            &mut screen,
            b"ab\x1b]133;A\x07cd\x1b]133;D;0\x07ef\x1b]133\x07",
        );
        assert_eq!(text(&screen, 0), "abcdef");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 6));
        assert_eq!(screen.row(0)[0], Cell::blank('a'));
        // A payload full of digits and semicolons is still only a payload.
        run(&mut screen, b"\x1b]133;D;99;7;5\x07g");
        assert_eq!(text(&screen, 0), "abcdefg");
        assert_eq!(screen.row(0)[6], Cell::blank('g'));
        assert_eq!(screen.prompt_state(), PromptState::Ready);
        // An unknown code next to it changes nothing either.
        run(&mut screen, b"\x1b]1337;nothing\x07h");
        assert_eq!(text(&screen, 0), "abcdefgh");
    }

    #[test]
    fn mouse_modes_follow_decset_and_decrst() {
        let mut screen = Screen::new(10, 2);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        run(&mut screen, b"\x1b[?1000h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        run(&mut screen, b"\x1b[?1000l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        run(&mut screen, b"\x1b[?9h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::X10);
        run(&mut screen, b"\x1b[?9l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        // Drag and any-motion are one value for now.
        run(&mut screen, b"\x1b[?1002h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        run(&mut screen, b"\x1b[?1003h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        run(&mut screen, b"\x1b[?1003l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        // The encoding is its own flag: `?1006` alone changes no protocol.
        run(&mut screen, b"\x1b[?1006h");
        assert!(screen.mouse_sgr());
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        run(&mut screen, b"\x1b[?1006l");
        assert!(!screen.mouse_sgr());
        // A combined parameter list applies every mode it names.
        run(&mut screen, b"\x1b[?1000;1006h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());
        run(&mut screen, b"\x1b[?1000;1006l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        // Disabling the mode that is on stops reporting, which is what a program means.
        run(&mut screen, b"\x1b[?1002h\x1b[?1002l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        // The other mouse encodings and neighbouring private modes stay ignored.
        run(&mut screen, b"\x1b[?1005h\x1b[?1015h\x1b[?1016h\x1b[?2005h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        // None of it reached the grid.
        assert_eq!(text(&screen, 0), "");
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
    }

    #[test]
    fn mouse_modes_are_independent_of_the_other_modes() {
        let mut screen = Screen::new(10, 2);
        run(&mut screen, b"\x1b[?1000;1006;25;2004h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Button);
        assert!(screen.mouse_sgr());
        assert!(screen.cursor().visible);
        assert!(screen.bracketed_paste_enabled());
        // Turning reporting off leaves the encoding and everything else alone.
        run(&mut screen, b"\x1b[?1000l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(screen.mouse_sgr());
        assert!(screen.bracketed_paste_enabled());
        assert!(screen.cursor().visible);
    }

    #[test]
    fn ris_clears_the_shell_signals() {
        let mut screen = Screen::new(12, 3);
        run(&mut screen, b"\x1b[?2004h");
        run(
            &mut screen,
            b"\x1b]7;file:///C:/Work\x07\x1b]133;C\x07\x1b[?1002;1006h",
        );
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Work")));
        assert_eq!(screen.prompt_state(), PromptState::Running);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        assert!(screen.mouse_sgr());
        run(&mut screen, b"\x1b[31mabc\x1bc");
        assert_eq!(screen.reported_cwd(), None);
        assert_eq!(screen.prompt_state(), PromptState::Unknown);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::Off);
        assert!(!screen.mouse_sgr());
        // RIS still does the rest of its job, and the size stayed the same.
        assert!(!screen.bracketed_paste_enabled());
        assert_eq!(text(&screen, 0), "");
        assert_eq!(screen.cols(), 12);
        assert_eq!(screen.rows(), 3);
        assert_eq!((screen.cursor().row, screen.cursor().col), (0, 0));
        run(&mut screen, b"d");
        assert_eq!(screen.row(0)[0], Cell::blank('d'));
    }

    #[test]
    fn the_shell_signals_survive_ordinary_activity() {
        let mut screen = Screen::new(8, 3);
        run(
            &mut screen,
            b"\x1b]7;file:///C:/Work\x07\x1b]133;C\x07\x1b[?1002;1006h",
        );
        // Output, scrolling, erasing, a resize, the cursor and the title all leave them alone.
        run(&mut screen, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        screen.resize(10, 4);
        run(&mut screen, b"\x1b[2J\x1b[?25l\x1b]0;title\x07\x1b[?2004h");
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Work")));
        assert_eq!(screen.prompt_state(), PromptState::Running);
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        assert!(screen.mouse_sgr());
        // A full-screen program's buffers do not carry them off either, and neither do the mode
        // changes it makes for itself: what the shell parked comes back when it exits.
        run(&mut screen, b"\x1b[?1049h");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        run(&mut screen, b"\x1b[?1000l\x1b[?1049l");
        assert_eq!(screen.mouse_protocol(), MouseProtocol::AnyMotion);
        assert!(screen.mouse_sgr());
        assert!(screen.bracketed_paste_enabled());
        assert_eq!(screen.reported_cwd(), Some(Path::new("C:\\Work")));
        assert_eq!(screen.prompt_state(), PromptState::Running);
    }
}
