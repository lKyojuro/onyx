//! Keystroke to VT byte-sequence encoding.
//!
//! [`encode_key`] is the only bridge between the UI and the shell: the panel reports a
//! key name, the character the platform resolved for it, and the modifiers held, and gets
//! back exactly the bytes to write to the pseudo console.
//!
//! # Rules
//!
//! - Named keys (arrows, Home, End, Insert, Delete, PageUp/PageDown, F1–F12) are emitted as
//!   CSI sequences with an xterm modifier parameter (`1;5C` for Ctrl+Right) whenever a
//!   modifier is held, and in their plain form otherwise.
//! - `Ctrl` plus a letter or one of `@ [ \ ] ^ _ / ?` becomes the matching C0 control code;
//!   `Ctrl+Space` is NUL.
//! - `Alt` is an ESC prefix for everything that is not already a CSI sequence, which is what
//!   both xterm and Windows Terminal send for `Alt+letter`.
//! - Any other character (including multi-byte UTF-8) passes through unchanged.
//! - `Shift+Tab` is backtab (`CSI Z`); `Shift` never modifies a plain character, because
//!   the platform already folded it into `key_char`.

/// Modifier state of one keystroke, independent of any UI framework.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyMods {
    /// Control held.
    pub ctrl: bool,
    /// Alt (Option) held.
    pub alt: bool,
    /// Shift held.
    pub shift: bool,
}

impl KeyMods {
    /// No modifiers held.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// xterm modifier parameter, or `None` when no modifier of interest is held.
    ///
    /// The encoding is `1 + 1·shift + 2·alt + 4·ctrl`, and a value of `1` means "no
    /// modifier", so the parameter is omitted entirely in that case.
    #[must_use]
    fn parameter(self) -> Option<u8> {
        let value = 1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl);
        (value > 1).then_some(value)
    }
}

/// Encodes one keystroke as bytes for the shell's stdin, or `None` when the key
/// produces no terminal input.
#[must_use]
pub fn encode_key(key: &str, key_char: Option<char>, mods: KeyMods) -> Option<Vec<u8>> {
    if let Some(bytes) = encode_named(key, mods) {
        return Some(bytes);
    }
    if let Some(bytes) = encode_control_key(key, mods) {
        return Some(bytes);
    }
    let ch = key_char.or_else(|| named_char(key))?;
    encode_char(ch, mods)
}

/// Encodes the keys that map to a fixed escape sequence.
fn encode_named(key: &str, mods: KeyMods) -> Option<Vec<u8>> {
    // Backtab is the one shifted key with its own sequence.
    if key == "tab" && mods.shift {
        return Some(b"\x1b[Z".to_vec());
    }
    let csi = match key {
        "up" => Some(Csi::Letter(b'A')),
        "down" => Some(Csi::Letter(b'B')),
        "right" => Some(Csi::Letter(b'C')),
        "left" => Some(Csi::Letter(b'D')),
        "home" => Some(Csi::Letter(b'H')),
        "end" => Some(Csi::Letter(b'F')),
        "insert" => Some(Csi::Tilde(2)),
        "delete" => Some(Csi::Tilde(3)),
        "pageup" | "pgup" => Some(Csi::Tilde(5)),
        "pagedown" | "pgdn" => Some(Csi::Tilde(6)),
        "f1" => Some(Csi::Ssfn(b'P')),
        "f2" => Some(Csi::Ssfn(b'Q')),
        "f3" => Some(Csi::Ssfn(b'R')),
        "f4" => Some(Csi::Ssfn(b'S')),
        "f5" => Some(Csi::Tilde(15)),
        "f6" => Some(Csi::Tilde(17)),
        "f7" => Some(Csi::Tilde(18)),
        "f8" => Some(Csi::Tilde(19)),
        "f9" => Some(Csi::Tilde(20)),
        "f10" => Some(Csi::Tilde(21)),
        "f11" => Some(Csi::Tilde(23)),
        "f12" => Some(Csi::Tilde(24)),
        _ => None,
    }?;
    Some(csi.encode(mods))
}

/// Encodes the keys that map to one fixed byte (plus an optional ESC prefix).
fn encode_control_key(key: &str, mods: KeyMods) -> Option<Vec<u8>> {
    let byte = match key {
        "enter" => b'\r',
        "tab" => b'\t',
        "backspace" => 0x7f,
        "escape" => 0x1b,
        _ => return None,
    };
    let mut bytes = Vec::with_capacity(2);
    if mods.alt {
        bytes.push(0x1b);
    }
    bytes.push(byte);
    Some(bytes)
}

/// The character a key name stands for when the platform gave us no `key_char`.
fn named_char(key: &str) -> Option<char> {
    match key {
        "space" => Some(' '),
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Some(ch),
                _ => None,
            }
        }
    }
}

/// Encodes a printable character, folding Ctrl and Alt into their control forms.
fn encode_char(ch: char, mods: KeyMods) -> Option<Vec<u8>> {
    if mods.ctrl
        && let Some(code) = control_code(ch)
    {
        let mut bytes = Vec::with_capacity(2);
        if mods.alt {
            bytes.push(0x1b);
        }
        bytes.push(code);
        return Some(bytes);
    }
    let mut bytes = Vec::with_capacity(5);
    if mods.alt {
        bytes.push(0x1b);
    }
    let mut buffer = [0u8; 4];
    bytes.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
    Some(bytes)
}

/// The C0 control code for `Ctrl` plus `ch`, if the combination has one.
fn control_code(ch: char) -> Option<u8> {
    let upper = ch.to_ascii_uppercase();
    if upper.is_ascii_uppercase() {
        return Some(upper as u8 - b'A' + 1);
    }
    match ch {
        ' ' | '@' | '`' => Some(0x00),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '/' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

/// The shape of a CSI sequence, so the modifier parameter can be inserted uniformly.
#[derive(Debug, Clone, Copy)]
enum Csi {
    /// `CSI 1 ; mod letter` — arrows and Home/End.
    Letter(u8),
    /// `CSI code ; mod ~` — Insert, Delete, PageUp/PageDown and F5–F12.
    Tilde(u8),
    /// `CSI 1 ; mod P..S` — F1–F4, which use the SS3 letter when unmodified.
    Ssfn(u8),
}

impl Csi {
    /// Renders the sequence for `mods`.
    fn encode(self, mods: KeyMods) -> Vec<u8> {
        let parameter = mods.parameter();
        let mut bytes = Vec::with_capacity(8);
        if let (Csi::Ssfn(letter), None) = (self, parameter) {
            // F1–F4 are `ESC O P` without modifiers.
            bytes.extend_from_slice(b"\x1bO");
            bytes.push(letter);
            return bytes;
        }
        bytes.extend_from_slice(b"\x1b[");
        match (self, parameter) {
            (Csi::Ssfn(letter), Some(modifier)) | (Csi::Letter(letter), Some(modifier)) => {
                bytes.extend_from_slice(b"1;");
                push_number(&mut bytes, modifier);
                bytes.push(letter);
            }
            (Csi::Letter(letter), None) => bytes.push(letter),
            (Csi::Tilde(code), None) => {
                push_number(&mut bytes, code);
                bytes.push(b'~');
            }
            (Csi::Tilde(code), Some(modifier)) => {
                push_number(&mut bytes, code);
                bytes.push(b';');
                push_number(&mut bytes, modifier);
                bytes.push(b'~');
            }
            // Unmodified F1–F4 returned above.
            (Csi::Ssfn(letter), None) => {
                bytes.push(letter);
            }
        }
        bytes
    }
}

/// Appends the decimal digits of `value` to `bytes`.
fn push_number(bytes: &mut Vec<u8>, value: u8) {
    let mut buffer = [0u8; 3];
    let mut index = buffer.len();
    let mut rest = u16::from(value);
    loop {
        index -= 1;
        buffer[index] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 || index == 0 {
            break;
        }
    }
    bytes.extend_from_slice(&buffer[index..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: KeyMods = KeyMods {
        ctrl: true,
        alt: false,
        shift: false,
    };
    const ALT: KeyMods = KeyMods {
        ctrl: false,
        alt: true,
        shift: false,
    };
    const SHIFT: KeyMods = KeyMods {
        ctrl: false,
        alt: false,
        shift: true,
    };
    const CTRL_SHIFT: KeyMods = KeyMods {
        ctrl: true,
        alt: false,
        shift: true,
    };

    #[test]
    fn ctrl_letters_become_control_codes() {
        assert_eq!(encode_key("c", Some('c'), CTRL), Some(vec![0x03]));
        assert_eq!(encode_key("d", Some('d'), CTRL), Some(vec![0x04]));
        assert_eq!(encode_key("a", Some('a'), CTRL), Some(vec![0x01]));
        assert_eq!(encode_key("z", Some('z'), CTRL), Some(vec![0x1a]));
        // Shift does not change the control code.
        assert_eq!(encode_key("c", Some('C'), CTRL_SHIFT), Some(vec![0x03]));
    }

    #[test]
    fn ctrl_punctuation_and_space_become_control_codes() {
        assert_eq!(encode_key("space", Some(' '), CTRL), Some(vec![0x00]));
        assert_eq!(encode_key("space", None, CTRL), Some(vec![0x00]));
        assert_eq!(encode_key("[", Some('['), CTRL), Some(vec![0x1b]));
        assert_eq!(encode_key("]", Some(']'), CTRL), Some(vec![0x1d]));
        assert_eq!(encode_key("\\", Some('\\'), CTRL), Some(vec![0x1c]));
        assert_eq!(encode_key("?", Some('?'), CTRL), Some(vec![0x7f]));
    }

    #[test]
    fn navigation_keys_use_csi_sequences() {
        assert_eq!(
            encode_key("up", None, KeyMods::none()),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key("down", None, KeyMods::none()),
            Some(b"\x1b[B".to_vec())
        );
        assert_eq!(
            encode_key("right", None, KeyMods::none()),
            Some(b"\x1b[C".to_vec())
        );
        assert_eq!(
            encode_key("left", None, KeyMods::none()),
            Some(b"\x1b[D".to_vec())
        );
        assert_eq!(
            encode_key("home", None, KeyMods::none()),
            Some(b"\x1b[H".to_vec())
        );
        assert_eq!(
            encode_key("end", None, KeyMods::none()),
            Some(b"\x1b[F".to_vec())
        );
        assert_eq!(
            encode_key("delete", None, KeyMods::none()),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            encode_key("insert", None, KeyMods::none()),
            Some(b"\x1b[2~".to_vec())
        );
        assert_eq!(
            encode_key("pageup", None, KeyMods::none()),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            encode_key("pagedown", None, KeyMods::none()),
            Some(b"\x1b[6~".to_vec())
        );
    }

    #[test]
    fn ctrl_navigation_keys_carry_a_1_5_modifier() {
        assert_eq!(encode_key("up", None, CTRL), Some(b"\x1b[1;5A".to_vec()));
        assert_eq!(encode_key("down", None, CTRL), Some(b"\x1b[1;5B".to_vec()));
        assert_eq!(encode_key("right", None, CTRL), Some(b"\x1b[1;5C".to_vec()));
        assert_eq!(encode_key("left", None, CTRL), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(encode_key("home", None, CTRL), Some(b"\x1b[1;5H".to_vec()));
        assert_eq!(encode_key("end", None, CTRL), Some(b"\x1b[1;5F".to_vec()));
        assert_eq!(
            encode_key("delete", None, CTRL),
            Some(b"\x1b[3;5~".to_vec())
        );
        assert_eq!(
            encode_key("insert", None, CTRL),
            Some(b"\x1b[2;5~".to_vec())
        );
        assert_eq!(
            encode_key("pageup", None, CTRL),
            Some(b"\x1b[5;5~".to_vec())
        );
        assert_eq!(
            encode_key("pagedown", None, CTRL),
            Some(b"\x1b[6;5~".to_vec())
        );
        // Alt and Shift fold into the same parameter: 1 + 1 (shift) + 2 (alt) + 4 (ctrl).
        assert_eq!(
            encode_key(
                "right",
                None,
                KeyMods {
                    ctrl: true,
                    alt: true,
                    shift: true
                }
            ),
            Some(b"\x1b[1;8C".to_vec())
        );
    }

    #[test]
    fn shift_tab_is_backtab() {
        assert_eq!(encode_key("tab", None, SHIFT), Some(b"\x1b[Z".to_vec()));
        assert_eq!(
            encode_key("tab", None, KeyMods::none()),
            Some(b"\t".to_vec())
        );
    }

    #[test]
    fn function_keys_use_ss3_and_tilde_forms() {
        assert_eq!(
            encode_key("f1", None, KeyMods::none()),
            Some(b"\x1bOP".to_vec())
        );
        assert_eq!(
            encode_key("f4", None, KeyMods::none()),
            Some(b"\x1bOS".to_vec())
        );
        assert_eq!(
            encode_key("f5", None, KeyMods::none()),
            Some(b"\x1b[15~".to_vec())
        );
        assert_eq!(
            encode_key("f12", None, KeyMods::none()),
            Some(b"\x1b[24~".to_vec())
        );
        assert_eq!(encode_key("f1", None, SHIFT), Some(b"\x1b[1;2P".to_vec()));
        assert_eq!(encode_key("f5", None, CTRL), Some(b"\x1b[15;5~".to_vec()));
    }

    #[test]
    fn alt_prefixes_the_sequence() {
        assert_eq!(encode_key("a", Some('a'), ALT), Some(b"\x1ba".to_vec()));
        assert_eq!(encode_key("enter", None, ALT), Some(b"\x1b\r".to_vec()));
        assert_eq!(
            encode_key("backspace", None, ALT),
            Some(b"\x1b\x7f".to_vec())
        );
        assert_eq!(
            encode_key(
                "c",
                Some('c'),
                KeyMods {
                    ctrl: true,
                    alt: true,
                    shift: false
                }
            ),
            Some(vec![0x1b, 0x03])
        );
        // Special keys use the modifier parameter instead of an ESC prefix.
        assert_eq!(encode_key("left", None, ALT), Some(b"\x1b[1;3D".to_vec()));
    }

    #[test]
    fn printable_characters_pass_through_as_utf8() {
        assert_eq!(
            encode_key("a", Some('a'), KeyMods::none()),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_key("ä", Some('ä'), KeyMods::none()),
            Some("ä".as_bytes().to_vec())
        );
        assert_eq!(
            encode_key("🦀", Some('🦀'), KeyMods::none()),
            Some("🦀".as_bytes().to_vec())
        );
        // Shift is already folded into the character by the platform.
        assert_eq!(encode_key("A", Some('A'), SHIFT), Some(b"A".to_vec()));
    }

    #[test]
    fn keys_without_terminal_input_produce_nothing() {
        assert_eq!(encode_key("mediaplay", None, KeyMods::none()), None);
        assert_eq!(encode_key("", None, KeyMods::none()), None);
    }

    /// Table test: every row is (key, char, mods, expected bytes).
    #[test]
    fn encode_key_table() {
        let none = KeyMods::none();
        let cases: &[(&str, Option<char>, KeyMods, &[u8])] = &[
            ("enter", None, none, b"\r"),
            ("tab", None, none, b"\t"),
            ("tab", None, SHIFT, b"\x1b[Z"),
            ("tab", None, CTRL, b"\t"),
            ("backspace", None, none, b"\x7f"),
            ("escape", None, none, b"\x1b"),
            ("escape", None, ALT, b"\x1b\x1b"),
            ("space", Some(' '), none, b" "),
            ("space", None, CTRL, b"\x00"),
            ("up", None, none, b"\x1b[A"),
            ("up", None, SHIFT, b"\x1b[1;2A"),
            ("up", None, ALT, b"\x1b[1;3A"),
            ("up", None, CTRL, b"\x1b[1;5A"),
            ("down", None, CTRL, b"\x1b[1;5B"),
            ("left", None, CTRL, b"\x1b[1;5D"),
            ("right", None, CTRL, b"\x1b[1;5C"),
            ("home", None, CTRL, b"\x1b[1;5H"),
            ("end", None, CTRL, b"\x1b[1;5F"),
            ("insert", None, none, b"\x1b[2~"),
            ("delete", None, none, b"\x1b[3~"),
            ("delete", None, CTRL, b"\x1b[3;5~"),
            ("pageup", None, none, b"\x1b[5~"),
            ("pgup", None, none, b"\x1b[5~"),
            ("pagedown", None, none, b"\x1b[6~"),
            ("pgdn", None, none, b"\x1b[6~"),
            ("f1", None, none, b"\x1bOP"),
            ("f2", None, none, b"\x1bOQ"),
            ("f3", None, none, b"\x1bOR"),
            ("f4", None, none, b"\x1bOS"),
            ("f5", None, none, b"\x1b[15~"),
            ("f6", None, none, b"\x1b[17~"),
            ("f7", None, none, b"\x1b[18~"),
            ("f8", None, none, b"\x1b[19~"),
            ("f9", None, none, b"\x1b[20~"),
            ("f10", None, none, b"\x1b[21~"),
            ("f11", None, none, b"\x1b[23~"),
            ("f12", None, none, b"\x1b[24~"),
            ("f2", None, CTRL, b"\x1b[1;5Q"),
            ("a", Some('a'), none, b"a"),
            ("A", Some('a'), SHIFT, b"a"),
            ("a", Some('a'), ALT, b"\x1ba"),
            ("a", Some('a'), CTRL, b"\x01"),
            ("h", Some('h'), CTRL, b"\x08"),
            ("m", Some('m'), CTRL, b"\r"),
            ("j", Some('j'), CTRL, b"\n"),
            ("/", Some('/'), CTRL, b"\x1f"),
            ("ä", Some('ä'), none, "ä".as_bytes()),
            ("ü", Some('ü'), ALT, b"\x1b\xc3\xbc"),
        ];
        for (key, ch, mods, expected) in cases {
            assert_eq!(
                encode_key(key, *ch, *mods).as_deref(),
                Some(*expected),
                "key {key:?} char {ch:?} mods {mods:?}"
            );
        }
    }

    #[test]
    fn modifier_parameter_encoding() {
        assert_eq!(KeyMods::none().parameter(), None);
        assert_eq!(SHIFT.parameter(), Some(2));
        assert_eq!(ALT.parameter(), Some(3));
        assert_eq!(CTRL.parameter(), Some(5));
        assert_eq!(
            KeyMods {
                ctrl: true,
                alt: true,
                shift: false
            }
            .parameter(),
            Some(7)
        );
    }

    #[test]
    fn numbers_render_without_leading_zeros() {
        let mut bytes = Vec::new();
        push_number(&mut bytes, 5);
        assert_eq!(bytes, b"5");
        let mut bytes = Vec::new();
        push_number(&mut bytes, 24);
        assert_eq!(bytes, b"24");
        let mut bytes = Vec::new();
        push_number(&mut bytes, 0);
        assert_eq!(bytes, b"0");
        let mut bytes = Vec::new();
        push_number(&mut bytes, 255);
        assert_eq!(bytes, b"255");
    }
}
