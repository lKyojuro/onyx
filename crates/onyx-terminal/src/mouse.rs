//! Pointer events to VT mouse-report encoding.
//!
//! [`encode_mouse`] is the pointer counterpart of [`crate::input::encode_key`]: the panel
//! reports a cell, an action and the modifiers held, and gets back the bytes to write to the
//! pseudo console — or `None`, which means "this program does not want that event", so the
//! panel keeps it for itself (drag selects text, wheel scrolls the scrollback).
//!
//! Coordinates are **1-based cells**: [`MouseInput::col`] `1` is the leftmost column and
//! [`MouseInput::row`] `1` the top row, which is how both wire formats count. Forgetting that
//! offset is the classic mouse-reporting bug — a click in the top-left corner would arrive as
//! cell `0`, one row and one column off for every program.
//!
//! # Which protocol reports what
//!
//! The VT parser turns the DECSET modes into a [`MouseProtocol`] (see [`crate::grid`]); that
//! value decides *which events* are reported, while the `sgr` flag decides *how* they are
//! spelled. The two are independent: `CSI ? 9 h` followed by `CSI ? 1006 h` reports an X10-style
//! press in SGR spelling.
//!
//! | [`MouseProtocol`] | Requested with | Press | Release | Wheel | Motion |
//! |---|---|---|---|---|---|
//! | `Off` | nothing (default) | — | — | — | — |
//! | `X10` | `CSI ? 9 h` | yes | **no** | yes (`64`/`65`) | **no** |
//! | `Button` | `CSI ? 1000 h` | yes | yes | yes | **no** |
//! | `AnyMotion` | `CSI ? 1002 h` / `CSI ? 1003 h` | yes | yes | yes | yes |
//!
//! Every combination outside that table returns `None` instead of emitting a report the
//! program never asked for. `AnyMotion` is what the parser makes of both `CSI ? 1002 h`
//! (button-event tracking, motion while a button is down) and `CSI ? 1003 h` (every motion), so
//! a `vim` that enables `?1002` does get its drags — at the price of also seeing hover motion,
//! which the programs ignore. With `Button` (`?1000`) drags never leave the panel, so text
//! selection inside a full-screen program keeps working.
//!
//! # Byte forms
//!
//! With SGR (`CSI ? 1006 h`, `sgr = true`) — unambiguous at any screen size, and the only form
//! that can tell a release from a press of the same button:
//!
//! ```text
//! press, wheel, motion   ESC [ < Cb ; col ; row M
//! release                ESC [ < Cb ; col ; row m
//! ```
//!
//! With SGR off (`sgr = false`), the legacy X10 form, one byte per field with every value
//! offset by 32 so no field can be a control character:
//!
//! ```text
//! press, wheel, motion   ESC [ M  Cb+32  col+32  row+32
//! release                ESC [ M  3+32   col+32  row+32
//! ```
//!
//! `Cb` is a bit field: the button code (`0` left, `1` middle, `2` right, `64` wheel up,
//! `65` wheel down) plus `4` for Shift, `8` for Alt and `16` for Ctrl. The legacy form cannot
//! say *which* button was released, so a release there always collapses to button code `3`.
//!
//! # The motion rule
//!
//! [`MouseAction::Move`] carries no button, so a motion report always means *no button held*:
//! the motion bit `32` plus the "no button" code `3` in the low two bits — `Cb = 35` — plus the
//! modifier bits. A program that needs to know which button is dragging tracks it from the
//! `Press` it was sent before, which is why the panel must send the press too, and why a `Move`
//! is only encoded for `AnyMotion` at all. Encoding motion as a bare `32` (motion bit, low bits
//! zero) would claim the left button is down, so a hover would look like a left-button drag in
//! the program; encoding it as a `Press` would drop the motion bit and read as a fresh click on
//! every cell the pointer crosses.
//!
//! # Clamping
//!
//! - The legacy form has room for coordinates `1..=223`, because `223 + 32 == 255` is the last
//!   byte it can write; larger values are clamped down to `223` there, so the report sits on the
//!   bottom or right edge instead of becoming garbage.
//! - SGR writes the numbers in decimal and clamps nothing but `0`: the formats are 1-based, so a
//!   `0` (a rounding slip in the panel) is reported as `1` rather than as an off-by-one cell.
//!
//! # What the panel should do with it
//!
//! 1. `encode_mouse(...)` returning `Some(bytes)` means the program owns that event: write the
//!    bytes, and do not also start a selection or scroll from the same event.
//! 2. `None` means the program does not cover that event (protocol `Off`, or a release/motion
//!    that protocol does not report). The panel handles it itself — drag becomes a text
//!    selection, wheel moves the scrollback.
//! 3. While any protocol is active, Shift should force the panel's own behaviour, as xterm and
//!    Windows Terminal do: Shift+drag selects text even though the program asked for mouse
//!    reports. Decide that *before* encoding — never forward a Shift-modified report for a
//!    gesture the panel already consumed, or the program sees a bogus Shift+click at the drag
//!    start.

use crate::grid::MouseProtocol;

/// Which physical button an event refers to.
///
/// The protocols have no variant for "no button": a release says so through its action, and a
/// motion report says so by being [`MouseAction::Move`] — see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButtonKind {
    /// Left button.
    Left,
    /// Middle button.
    Middle,
    /// Right button.
    Right,
}

impl MouseButtonKind {
    /// The wire code of this button, before the modifier and motion bits are added.
    const fn code(self) -> u8 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
        }
    }
}

/// The low two bits of the button field, which the protocols reserve for "no button".
const NO_BUTTON: u8 = 3;
/// Bit set in the button field when the pointer moved rather than a button changing.
const MOTION_BIT: u8 = 32;
/// Button code of one wheel notch away from the user.
const WHEEL_UP: u8 = 64;
/// Button code of one wheel notch towards the user.
const WHEEL_DOWN: u8 = 65;
/// Bit added to the button field while Shift is held.
const SHIFT_BIT: u8 = 4;
/// Bit added to the button field while Alt is held.
const ALT_BIT: u8 = 8;
/// Bit added to the button field while Ctrl is held.
const CTRL_BIT: u8 = 16;
/// Offset every field of the legacy form carries.
const LEGACY_OFFSET: u8 = 32;
/// Largest coordinate the legacy form can express, since `223 + 32 == u8::MAX`.
const LEGACY_MAX_COORD: u16 = 223;
/// Escape, the first byte of every report.
const ESC: u8 = 0x1b;

/// What happened to the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseAction {
    /// A button went down.
    Press(MouseButtonKind),
    /// A button came up. [`MouseProtocol::X10`] never reports this.
    Release(MouseButtonKind),
    /// The pointer moved with no button held; only [`MouseProtocol::AnyMotion`] reports it.
    Move,
    /// One wheel notch away from the user (scroll up).
    WheelUp,
    /// One wheel notch towards the user (scroll down).
    WheelDown,
}

/// One pointer event in screen cells, plus the modifiers held at that moment.
///
/// `col` and `row` are 1-based, as the protocols count: build them from the cell the pointer is
/// over plus one, never from a 0-based index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MouseInput {
    /// Column of the cell, 1-based.
    pub col: u16,
    /// Row of the cell, 1-based.
    pub row: u16,
    /// What happened.
    pub action: MouseAction,
    /// Shift held.
    pub shift: bool,
    /// Alt held.
    pub alt: bool,
    /// Ctrl held.
    pub ctrl: bool,
}

/// Encodes one pointer event as the bytes a VT program expects on stdin.
///
/// `protocol` decides whether the event is reported at all (see the table in the module
/// documentation), `sgr` whether it is spelled `ESC [ < Cb ; col ; row M` (`true`, mode `?1006`)
/// or as the legacy `ESC [ M Cb+32 col+32 row+32` (`false`). Returns `None` when the program
/// asked for no reports, or for none of this kind, leaving the event to the panel.
///
/// ```
/// use onyx_terminal::grid::MouseProtocol;
/// use onyx_terminal::mouse::{MouseAction, MouseButtonKind, MouseInput, encode_mouse};
///
/// let click = MouseInput {
///     col: 1,
///     row: 1,
///     action: MouseAction::Press(MouseButtonKind::Left),
///     shift: false,
///     alt: false,
///     ctrl: false,
/// };
///
/// // SGR: the button code, then the 1-based cell, `M` for a press.
/// assert_eq!(
///     encode_mouse(&click, MouseProtocol::Button, true).as_deref(),
///     Some(&b"\x1b[<0;1;1M"[..])
/// );
/// // Legacy, SGR off: the same press with every field offset by 32.
/// assert_eq!(
///     encode_mouse(&click, MouseProtocol::Button, false).as_deref(),
///     Some(&b"\x1b[M\x20\x21\x21"[..])
/// );
/// // X10 reports presses but never releases.
/// let release = MouseInput {
///     action: MouseAction::Release(MouseButtonKind::Left),
///     ..click
/// };
/// assert_eq!(encode_mouse(&release, MouseProtocol::X10, true), None);
/// ```
#[must_use]
pub fn encode_mouse(input: &MouseInput, protocol: MouseProtocol, sgr: bool) -> Option<Vec<u8>> {
    let (code, is_release) = button_field(input.action, protocol)?;
    let code = code | modifier_bits(input);

    Some(if sgr {
        sgr_report(code, input, is_release)
    } else {
        legacy_report(code, input, is_release)
    })
}

/// Returns the button field and whether the report is a release, or `None` when `protocol`
/// does not cover `action`.
fn button_field(action: MouseAction, protocol: MouseProtocol) -> Option<(u8, bool)> {
    // No mode at all: the panel owns the pointer, so nothing is reported.
    if matches!(protocol, MouseProtocol::Off) {
        return None;
    }

    // X10 is the historical press-and-wheel mode; the others add events in this order.
    let reports_release = matches!(protocol, MouseProtocol::Button | MouseProtocol::AnyMotion);
    let reports_motion = matches!(protocol, MouseProtocol::AnyMotion);

    match action {
        MouseAction::Press(kind) => Some((kind.code(), false)),
        MouseAction::WheelUp => Some((WHEEL_UP, false)),
        MouseAction::WheelDown => Some((WHEEL_DOWN, false)),
        MouseAction::Release(kind) if reports_release => Some((kind.code(), true)),
        MouseAction::Move if reports_motion => Some((MOTION_BIT | NO_BUTTON, false)),
        // `Off`, and every event a narrower protocol does not know: no bytes rather than a
        // report the program would misread.
        _ => None,
    }
}

/// The modifier bits of the button field: `4` Shift, `8` Alt, `16` Ctrl.
const fn modifier_bits(input: &MouseInput) -> u8 {
    (if input.shift { SHIFT_BIT } else { 0 })
        | (if input.alt { ALT_BIT } else { 0 })
        | (if input.ctrl { CTRL_BIT } else { 0 })
}

/// `ESC [ < Cb ; col ; row M` for a press, wheel or motion, and `... m` for a release.
fn sgr_report(code: u8, input: &MouseInput, is_release: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(16);
    bytes.extend_from_slice(b"\x1b[<");
    push_decimal(&mut bytes, u16::from(code));
    bytes.push(b';');
    push_decimal(&mut bytes, input.col.max(1));
    bytes.push(b';');
    push_decimal(&mut bytes, input.row.max(1));
    bytes.push(if is_release { b'm' } else { b'M' });
    bytes
}

/// `ESC [ M Cb+32 Cx+32 Cy+32`, with a release flattened to button code `3` and coordinates
/// clamped into the single-byte range.
fn legacy_report(code: u8, input: &MouseInput, is_release: bool) -> Vec<u8> {
    let button = if is_release { code | NO_BUTTON } else { code };
    vec![
        ESC,
        b'[',
        b'M',
        button + LEGACY_OFFSET,
        legacy_coordinate(input.col),
        legacy_coordinate(input.row),
    ]
}

/// Clamps a 1-based coordinate into the legacy range and offsets it by 32, so the smallest byte
/// written is 33 and a click on cell 1 can never be reported as cell 0.
fn legacy_coordinate(value: u16) -> u8 {
    let clamped = value.clamp(1, LEGACY_MAX_COORD);
    u8::try_from(clamped).unwrap_or(LEGACY_MAX_COORD as u8) + LEGACY_OFFSET
}

/// Appends `value` in decimal, without allocating a `String`.
fn push_decimal(bytes: &mut Vec<u8>, value: u16) {
    let mut digits = [0u8; 5];
    let mut index = digits.len();
    let mut rest = value;
    loop {
        index -= 1;
        digits[index] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    bytes.extend_from_slice(&digits[index..]);
}

#[cfg(test)]
mod tests {
    use super::{
        MouseAction, MouseButtonKind, MouseInput, MouseProtocol, encode_mouse, modifier_bits,
    };

    /// One row of the encoding table: everything the panel passes in, and the bytes it must get
    /// back. `None` means the event stays with the panel.
    struct Case {
        protocol: MouseProtocol,
        sgr: bool,
        /// 1-based cell, as the panel passes it.
        cell: (u16, u16),
        action: MouseAction,
        /// Shift, Alt, Ctrl.
        mods: (bool, bool, bool),
        expected: Option<&'static [u8]>,
    }

    /// Builds a [`Case`] tersely.
    const fn case(
        protocol: MouseProtocol,
        sgr: bool,
        cell: (u16, u16),
        action: MouseAction,
        mods: (bool, bool, bool),
        expected: Option<&'static [u8]>,
    ) -> Case {
        Case {
            protocol,
            sgr,
            cell,
            action,
            mods,
            expected,
        }
    }

    const LEFT_PRESS: MouseAction = MouseAction::Press(MouseButtonKind::Left);
    const LEFT_RELEASE: MouseAction = MouseAction::Release(MouseButtonKind::Left);
    const MIDDLE_PRESS: MouseAction = MouseAction::Press(MouseButtonKind::Middle);
    const RIGHT_PRESS: MouseAction = MouseAction::Press(MouseButtonKind::Right);

    const NO_MODS: (bool, bool, bool) = (false, false, false);
    const SHIFT: (bool, bool, bool) = (true, false, false);
    const ALT: (bool, bool, bool) = (false, true, false);
    const CTRL: (bool, bool, bool) = (false, false, true);
    const ALL_MODS: (bool, bool, bool) = (true, true, true);

    /// The deliverable: every protocol, both spellings, every action, the modifier arithmetic,
    /// and the events each protocol refuses. All cells are `(1, 1)` except where the coordinate
    /// bytes are the point of the row.
    #[rustfmt::skip]
    const TABLE: &[Case] = &[
        // --- Off reports nothing, whatever the spelling or the action. -------------------
        case(MouseProtocol::Off, true,  (1, 1), LEFT_PRESS,   NO_MODS, None),
        case(MouseProtocol::Off, false, (1, 1), LEFT_PRESS,   NO_MODS, None),
        case(MouseProtocol::Off, true,  (1, 1), LEFT_RELEASE, NO_MODS, None),
        case(MouseProtocol::Off, true,  (1, 1), MouseAction::Move,      NO_MODS, None),
        case(MouseProtocol::Off, true,  (1, 1), MouseAction::WheelUp,   NO_MODS, None),
        case(MouseProtocol::Off, false, (1, 1), MouseAction::WheelDown, NO_MODS, None),

        // --- X10: presses and wheel only, in either spelling. ---------------------------
        case(MouseProtocol::X10, true,  (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[<0;1;1M")),
        case(MouseProtocol::X10, false, (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[M\x20\x21\x21")),
        case(MouseProtocol::X10, true,  (1, 1), LEFT_RELEASE, NO_MODS, None),
        case(MouseProtocol::X10, false, (1, 1), LEFT_RELEASE, NO_MODS, None),
        case(MouseProtocol::X10, true,  (1, 1), MouseAction::Move, NO_MODS, None),
        case(MouseProtocol::X10, false, (1, 1), MouseAction::Move, NO_MODS, None),
        case(MouseProtocol::X10, true,  (1, 1), MouseAction::WheelUp, NO_MODS, Some(b"\x1b[<64;1;1M")),
        case(MouseProtocol::X10, false, (1, 1), MouseAction::WheelUp, NO_MODS, Some(b"\x1b[M\x60\x21\x21")),
        case(MouseProtocol::X10, false, (1, 1), MouseAction::WheelDown, NO_MODS, Some(b"\x1b[M\x61\x21\x21")),

        // --- Button (?1000): press, release and wheel; motion is refused. ---------------
        case(MouseProtocol::Button, true,  (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[<0;1;1M")),
        case(MouseProtocol::Button, false, (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[M\x20\x21\x21")),
        case(MouseProtocol::Button, true,  (1, 1), LEFT_RELEASE, NO_MODS, Some(b"\x1b[<0;1;1m")),
        case(MouseProtocol::Button, false, (1, 1), LEFT_RELEASE, NO_MODS, Some(b"\x1b[M\x23\x21\x21")),
        case(MouseProtocol::Button, true,  (1, 1), MouseAction::Move, NO_MODS, None),
        case(MouseProtocol::Button, false, (1, 1), MouseAction::Move, NO_MODS, None),
        case(MouseProtocol::Button, true,  (1, 1), MouseAction::WheelUp, NO_MODS, Some(b"\x1b[<64;1;1M")),
        case(MouseProtocol::Button, false, (1, 1), MouseAction::WheelUp, NO_MODS, Some(b"\x1b[M\x60\x21\x21")),
        case(MouseProtocol::Button, true,  (1, 1), MouseAction::WheelDown, NO_MODS, Some(b"\x1b[<65;1;1M")),
        case(MouseProtocol::Button, false, (1, 1), MouseAction::WheelDown, NO_MODS, Some(b"\x1b[M\x61\x21\x21")),

        // --- AnyMotion (?1003): everything, motion included. ----------------------------
        case(MouseProtocol::AnyMotion, true,  (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[<0;1;1M")),
        case(MouseProtocol::AnyMotion, false, (1, 1), LEFT_PRESS, NO_MODS, Some(b"\x1b[M\x20\x21\x21")),
        case(MouseProtocol::AnyMotion, true,  (1, 1), LEFT_RELEASE, NO_MODS, Some(b"\x1b[<0;1;1m")),
        case(MouseProtocol::AnyMotion, false, (1, 1), LEFT_RELEASE, NO_MODS, Some(b"\x1b[M\x23\x21\x21")),
        case(MouseProtocol::AnyMotion, true,  (1, 1), MouseAction::Move, NO_MODS, Some(b"\x1b[<35;1;1M")),
        case(MouseProtocol::AnyMotion, false, (1, 1), MouseAction::Move, NO_MODS, Some(b"\x1b[M\x43\x21\x21")),
        case(MouseProtocol::AnyMotion, true,  (1, 1), MouseAction::WheelDown, NO_MODS, Some(b"\x1b[<65;1;1M")),

        // --- Button codes 0/1/2 and coordinate bytes, at a non-origin cell. -------------
        case(MouseProtocol::Button, true,  (10, 5), MIDDLE_PRESS, NO_MODS, Some(b"\x1b[<1;10;5M")),
        case(MouseProtocol::Button, false, (10, 5), MIDDLE_PRESS, NO_MODS, Some(b"\x1b[M\x21\x2a\x25")),
        case(MouseProtocol::Button, true,  (12, 7), RIGHT_PRESS, NO_MODS, Some(b"\x1b[<2;12;7M")),
        case(MouseProtocol::Button, false, (12, 7), RIGHT_PRESS, NO_MODS, Some(b"\x1b[M\x22\x2c\x27")),

        // --- Modifier arithmetic: 4 shift, 8 alt, 16 ctrl, added to the button code. ---
        case(MouseProtocol::Button, true,  (1, 1), LEFT_PRESS, SHIFT, Some(b"\x1b[<4;1;1M")),
        case(MouseProtocol::Button, true,  (1, 1), LEFT_PRESS, ALT, Some(b"\x1b[<8;1;1M")),
        case(MouseProtocol::Button, true,  (1, 1), LEFT_PRESS, CTRL, Some(b"\x1b[<16;1;1M")),
        case(MouseProtocol::Button, true,  (1, 1), LEFT_PRESS, ALL_MODS, Some(b"\x1b[<28;1;1M")),
        case(MouseProtocol::Button, false, (1, 1), LEFT_PRESS, ALL_MODS, Some(b"\x1b[M\x3c\x21\x21")),
        case(MouseProtocol::Button, true,  (1, 1), MouseAction::WheelUp, CTRL, Some(b"\x1b[<80;1;1M")),
        case(MouseProtocol::Button, true,  (1, 1), MouseAction::WheelDown, SHIFT, Some(b"\x1b[<69;1;1M")),
        case(MouseProtocol::Button, true,  (1, 1), LEFT_RELEASE, CTRL, Some(b"\x1b[<16;1;1m")),
        // A legacy release keeps the modifier bits and flattens the button code to 3.
        case(MouseProtocol::Button, false, (1, 1), LEFT_RELEASE, ALL_MODS, Some(b"\x1b[M\x3f\x21\x21")),
        case(MouseProtocol::AnyMotion, true, (2, 3), MouseAction::Move, ALL_MODS, Some(b"\x1b[<63;2;3M")),
        case(MouseProtocol::AnyMotion, false, (2, 3), MouseAction::Move, ALL_MODS, Some(b"\x1b[M\x5f\x22\x23")),
    ];

    /// Encodes one table row with its own cell and modifiers.
    fn encode_row(row: &Case) -> Option<Vec<u8>> {
        let input = MouseInput {
            col: row.cell.0,
            row: row.cell.1,
            action: row.action,
            shift: row.mods.0,
            alt: row.mods.1,
            ctrl: row.mods.2,
        };
        encode_mouse(&input, row.protocol, row.sgr)
    }

    #[test]
    fn encoding_table_matches_the_bytes_a_vt_expects() {
        for (index, row) in TABLE.iter().enumerate() {
            assert_eq!(
                encode_row(row).as_deref(),
                row.expected,
                "table row {index}"
            );
        }
    }

    #[test]
    fn every_off_row_reports_nothing_for_any_action() {
        let actions = [
            MouseAction::Press(MouseButtonKind::Left),
            MouseAction::Press(MouseButtonKind::Middle),
            MouseAction::Press(MouseButtonKind::Right),
            MouseAction::Release(MouseButtonKind::Left),
            MouseAction::Release(MouseButtonKind::Middle),
            MouseAction::Release(MouseButtonKind::Right),
            MouseAction::Move,
            MouseAction::WheelUp,
            MouseAction::WheelDown,
        ];
        for action in actions {
            for sgr in [false, true] {
                let input = MouseInput {
                    col: 5,
                    row: 7,
                    action,
                    shift: false,
                    alt: false,
                    ctrl: false,
                };
                assert_eq!(encode_mouse(&input, MouseProtocol::Off, sgr), None);
            }
        }
    }

    /// X10 is press-and-wheel only: a release or a motion must not turn into a report the
    /// program would read as a click.
    #[test]
    fn x10_refuses_release_and_motion() {
        for sgr in [false, true] {
            for action in [LEFT_RELEASE, MouseAction::Move] {
                let input = MouseInput {
                    col: 1,
                    row: 1,
                    action,
                    shift: false,
                    alt: false,
                    ctrl: false,
                };
                assert_eq!(encode_mouse(&input, MouseProtocol::X10, sgr), None);
            }
        }
    }

    /// Button (`?1000`) tracks buttons, not the pointer.
    #[test]
    fn button_protocol_refuses_motion_but_reports_releases() {
        let input = MouseInput {
            col: 1,
            row: 1,
            action: MouseAction::Move,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(encode_mouse(&input, MouseProtocol::Button, true), None);
        assert_eq!(encode_mouse(&input, MouseProtocol::Button, false), None);

        let release = MouseInput {
            action: LEFT_RELEASE,
            ..input
        };
        assert_eq!(
            encode_mouse(&release, MouseProtocol::Button, true).as_deref(),
            Some(&b"\x1b[<0;1;1m"[..])
        );
    }

    /// A click on cell `1,1` must not be reported as `0,0`: in the legacy form the coordinate
    /// byte is `1 + 32`, not `0 + 32`, and no field of a report is ever a control character.
    #[test]
    fn top_left_cell_is_one_not_zero() {
        let click = MouseInput {
            col: 1,
            row: 1,
            action: LEFT_PRESS,
            shift: false,
            alt: false,
            ctrl: false,
        };

        let sgr = encode_mouse(&click, MouseProtocol::Button, true).unwrap_or_default();
        assert_eq!(sgr, b"\x1b[<0;1;1M".to_vec());

        let legacy = encode_mouse(&click, MouseProtocol::Button, false).unwrap_or_default();
        assert_eq!(legacy.len(), 6);
        assert_eq!(&legacy[..3], b"\x1b[M");
        assert_eq!(legacy[3], 32, "left button is code 0, offset by 32");
        assert_eq!(legacy[4], 33, "column 1 must be 33, not 32");
        assert_eq!(legacy[5], 33, "row 1 must be 33, not 32");
        assert!(legacy[3..].iter().all(|byte| *byte >= 32));
    }

    /// A `0` from a rounding slip in the panel is clamped up, so the report stays 1-based.
    #[test]
    fn zero_coordinates_are_clamped_to_one() {
        let origin = MouseInput {
            col: 0,
            row: 0,
            action: LEFT_PRESS,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(
            encode_mouse(&origin, MouseProtocol::Button, true).as_deref(),
            Some(&b"\x1b[<0;1;1M"[..])
        );
        assert_eq!(
            encode_mouse(&origin, MouseProtocol::Button, false).as_deref(),
            Some(&b"\x1b[M\x20\x21\x21"[..])
        );
    }

    /// The legacy form holds one byte per coordinate and clamps above 223, where `223 + 32` is
    /// the last byte it can write.
    #[test]
    fn legacy_coordinates_clamp_at_223() {
        let far = MouseInput {
            col: 500,
            row: 400,
            action: LEFT_PRESS,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(
            encode_mouse(&far, MouseProtocol::AnyMotion, false).as_deref(),
            Some(&b"\x1b[M\x20\xff\xff"[..])
        );

        // 223 itself still fits, 224 is already one past it.
        let edge = MouseInput {
            col: 223,
            row: 224,
            ..far
        };
        assert_eq!(
            encode_mouse(&edge, MouseProtocol::AnyMotion, false).as_deref(),
            Some(&b"\x1b[M\x20\xff\xff"[..])
        );

        // SGR spells the numbers out, so nothing is clamped away.
        assert_eq!(
            encode_mouse(&far, MouseProtocol::AnyMotion, true).as_deref(),
            Some(&b"\x1b[<0;500;400M"[..])
        );
    }

    /// The motion report sets the motion bit and the "no button" code, so it cannot be mistaken
    /// for a press or for a left-button drag.
    #[test]
    fn motion_reports_no_button_held() {
        let moved = MouseInput {
            col: 4,
            row: 9,
            action: MouseAction::Move,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(
            encode_mouse(&moved, MouseProtocol::AnyMotion, true).as_deref(),
            Some(&b"\x1b[<35;4;9M"[..])
        );
        // 35 = 32 (motion) | 3 (no button), distinct from every press code 0/1/2.
        assert_ne!(
            encode_mouse(&moved, MouseProtocol::AnyMotion, true),
            encode_mouse(
                &MouseInput {
                    action: LEFT_PRESS,
                    ..moved
                },
                MouseProtocol::AnyMotion,
                true
            )
        );
        // A legacy motion keeps every field out of the control range.
        assert_eq!(
            encode_mouse(&moved, MouseProtocol::AnyMotion, false).as_deref(),
            Some(&b"\x1b[M\x43\x24\x29"[..])
        );
    }

    /// Release and press of the same button share a button code and differ only in the
    /// terminator, which is what lets a program pair them.
    #[test]
    fn press_and_release_differ_only_in_the_terminator() {
        let base = MouseInput {
            col: 3,
            row: 2,
            action: RIGHT_PRESS,
            shift: false,
            alt: false,
            ctrl: false,
        };
        let press = encode_mouse(&base, MouseProtocol::Button, true).unwrap_or_default();
        let release = encode_mouse(
            &MouseInput {
                action: MouseAction::Release(MouseButtonKind::Right),
                ..base
            },
            MouseProtocol::Button,
            true,
        )
        .unwrap_or_default();
        assert_eq!(press, b"\x1b[<2;3;2M".to_vec());
        assert_eq!(release, b"\x1b[<2;3;2m".to_vec());
        assert_eq!(press[..press.len() - 1], release[..release.len() - 1]);
    }

    /// The legacy form cannot name the released button, so every release is button code 3 while
    /// the modifier bits survive.
    #[test]
    fn legacy_release_flattens_every_button_to_code_three() {
        for kind in [
            MouseButtonKind::Left,
            MouseButtonKind::Middle,
            MouseButtonKind::Right,
        ] {
            let input = MouseInput {
                col: 1,
                row: 1,
                action: MouseAction::Release(kind),
                shift: false,
                alt: false,
                ctrl: false,
            };
            assert_eq!(
                encode_mouse(&input, MouseProtocol::Button, false).as_deref(),
                Some(&b"\x1b[M\x23\x21\x21"[..])
            );
        }
    }

    /// The modifier bits are exactly 4/8/16 and combine additively.
    #[test]
    fn modifier_bits_are_four_eight_and_sixteen() {
        let plain = MouseInput {
            col: 1,
            row: 1,
            action: LEFT_PRESS,
            shift: false,
            alt: false,
            ctrl: false,
        };
        assert_eq!(modifier_bits(&plain), 0);
        let bits = [
            (true, false, false, 4u8),
            (false, true, false, 8),
            (false, false, true, 16),
            (true, true, false, 12),
            (true, false, true, 20),
            (false, true, true, 24),
            (true, true, true, 28),
        ];
        for (shift, alt, ctrl, expected) in bits {
            let input = MouseInput {
                shift,
                alt,
                ctrl,
                ..plain
            };
            assert_eq!(modifier_bits(&input), expected);
        }
    }

    /// Every report a protocol produces is complete: the CSI introducer or the legacy form with
    /// six bytes, and nothing left unqualified.
    #[test]
    fn every_report_is_well_formed() {
        let actions = [
            MouseAction::Press(MouseButtonKind::Left),
            MouseAction::Press(MouseButtonKind::Middle),
            MouseAction::Press(MouseButtonKind::Right),
            MouseAction::Release(MouseButtonKind::Left),
            MouseAction::Release(MouseButtonKind::Middle),
            MouseAction::Release(MouseButtonKind::Right),
            MouseAction::Move,
            MouseAction::WheelUp,
            MouseAction::WheelDown,
        ];
        let protocols = [
            MouseProtocol::Off,
            MouseProtocol::X10,
            MouseProtocol::Button,
            MouseProtocol::AnyMotion,
        ];
        for protocol in protocols {
            for sgr in [false, true] {
                for action in actions {
                    let input = MouseInput {
                        col: 80,
                        row: 24,
                        action,
                        shift: true,
                        alt: false,
                        ctrl: true,
                    };
                    let Some(bytes) = encode_mouse(&input, protocol, sgr) else {
                        continue;
                    };
                    assert_eq!(&bytes[..2], b"\x1b[");
                    if sgr {
                        assert_eq!(&bytes[..3], b"\x1b[<");
                        let last = bytes.last().copied().unwrap_or(0);
                        assert!(last == b'M' || last == b'm');
                    } else {
                        assert_eq!(bytes.len(), 6);
                        assert_eq!(bytes[2], b'M');
                        assert!(bytes[3..].iter().all(|byte| *byte >= 32));
                    }
                }
            }
        }
    }
}
