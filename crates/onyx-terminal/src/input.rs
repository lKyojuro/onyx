//! Keystroke to VT byte-sequence encoding, plus model-level paste framing.
//!
//! [`encode_key`] is the only bridge between the UI and the shell: the panel reports a
//! key name, the character the platform resolved for it, and the modifiers held, and gets
//! back exactly the bytes to write to the pseudo console. [`encode_paste`] does the same
//! for a whole clipboard paste, including the markers a shell asks for with `CSI ? 2004 h`.
//!
//! # Character input, or why AltGr works
//!
//! Windows reports Right Alt (AltGr) as Ctrl+Alt, so a German `AltGr+Q` reaches the panel
//! as `ctrl: true, alt: true, key_char: Some('@')`. Encoding that as a control chord gives
//! `ESC NUL` and types nothing useful — the bug every German user hits on the first `@`
//! of a mail address.
//!
//! The platform does tell us which of the two the user meant: GPUI sets
//! `KeyDownEvent::prefer_character_input` on exactly those keystrokes whose text the
//! platform produced itself (AltGr layouts, dead keys, IME). The panel copies that flag
//! into [`KeyMods::character_input`], and this module then sends the character as UTF-8
//! without a control code and without an ESC prefix, while named keys (arrows,
//! Home/End, Enter, Tab, Backspace, Delete, F1–F12) keep their sequences either way.
//!
//! Setting the flag by hand would be wrong: a real `Ctrl+C` must still reach the shell as
//! `0x03` (SIGINT), and it does, because the platform reports no character for it.
//!
//! # Rules
//!
//! - Named keys (arrows, Home, End, Insert, Delete, PageUp/PageDown, F1–F12) are emitted as
//!   CSI sequences with an xterm modifier parameter (`1;5C` for Ctrl+Right) whenever a
//!   modifier is held, and in their plain form otherwise. `character_input` does not change
//!   them.
//! - With `character_input` cleared, `Ctrl` plus a letter or one of `@ [ \ ] ^ _ / ?`
//!   becomes the matching C0 control code, `Ctrl+Space` is NUL, and `Alt` prefixes anything
//!   else with ESC — which is what both xterm and Windows Terminal send for `Alt+letter`.
//! - With `character_input` set, the produced character is sent as UTF-8 alone: no control
//!   code, no ESC prefix, `Shift` still honoured.
//! - Any other character (including multi-byte UTF-8) passes through unchanged.

/// Modifier state of one keystroke, independent of any UI framework.
///
/// Built either field by field or from [`KeyMods::none`] plus a functional update:
///
/// ```
/// use onyx_terminal::KeyMods;
///
/// let mods = KeyMods {
///     ctrl: true,
///     ..KeyMods::none()
/// };
/// assert!(mods.ctrl && !mods.alt && !mods.shift && !mods.character_input);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyMods {
    /// Control held. Also set for Right Alt (AltGr), which Windows reports as Ctrl+Alt.
    pub ctrl: bool,
    /// Alt (Option) held. Also set for Right Alt (AltGr).
    pub alt: bool,
    /// Shift held.
    pub shift: bool,
    /// The platform produced `key_char` as text for this keystroke, so `ctrl`/`alt` are
    /// layout mechanics (AltGr) rather than a control chord.
    ///
    /// Feed this from `KeyDownEvent::prefer_character_input`. When it is `true`,
    /// [`encode_key`] sends the character itself and ignores `ctrl`/`alt` for characters.
    pub character_input: bool,
}

impl KeyMods {
    /// No modifiers held and no character input.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            character_input: false,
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
///
/// `key` is the platform key name (`"a"`, `"up"`, `"f5"`, `"space"`, …), `key_char` the
/// text the platform resolved for this keystroke when it produced any, and `mods` the
/// modifiers held. See the module documentation for the AltGr rule.
#[must_use]
pub fn encode_key(key: &str, key_char: Option<char>, mods: KeyMods) -> Option<Vec<u8>> {
    if let Some(bytes) = encode_named(key, mods) {
        return Some(bytes);
    }
    if let Some(bytes) = encode_control_key(key, mods) {
        return Some(bytes);
    }
    let ch = character(key, key_char, mods)?;
    if mods.character_input {
        return Some(encode_character(ch));
    }
    encode_char(ch, mods)
}

/// The character a keystroke produces, preferring the platform's own resolution.
///
/// `key_char` already has `Shift` folded in, so nothing is added to it. Only the fallback
/// path — no `key_char` at all — applies `Shift`, and then only to ASCII letters.
fn character(key: &str, key_char: Option<char>, mods: KeyMods) -> Option<char> {
    match key_char {
        Some(ch) => Some(ch),
        None => {
            let ch = named_char(key)?;
            Some(if mods.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            })
        }
    }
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

/// Encodes a character the platform produced as text, with no control folding at all.
fn encode_character(ch: char) -> Vec<u8> {
    let mut buffer = [0u8; 4];
    ch.encode_utf8(&mut buffer).as_bytes().to_vec()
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
    bytes.extend_from_slice(&encode_character(ch));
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

/// Marker opening a bracketed paste (xterm's `CSI 200 ~`).
const PASTE_START: &[u8] = b"\x1b[200~";

/// Marker closing a bracketed paste (xterm's `CSI 201 ~`).
const PASTE_END: &[u8] = b"\x1b[201~";

/// What an `ESC` in pasted text is replaced with: its caret notation.
///
/// `ESC` is the first byte of every terminal control sequence, so one inside the payload
/// would let the clipboard write sequences of its own. `^[` is the notation the terminal
/// already uses to display an `ESC`, so the pasted text stays readable instead of a
/// character disappearing.
const ESC_CARET: &[u8] = b"^[";

/// Largest payload [`encode_paste`] forwards, in bytes (1 MiB).
///
/// A clipboard can hold hundreds of megabytes and whatever filled it decides the size, so
/// encoding all of it would build one allocation of unbounded length for a single write.
/// Past this limit the rest of the paste is dropped; 1 MiB is more text than any command
/// line holds.
const MAX_PASTE_BYTES: usize = 1024 * 1024;

/// Encodes clipboard text for the shell's stdin.
///
/// Every line break — `\r\n`, `\n` or a lone `\r` — is normalized to the single `\r` a
/// terminal sends for Enter, and one trailing line break is dropped so that pasting a line
/// copied with its newline does not execute it immediately. Input that is empty after that
/// (including a paste consisting only of a line break) produces no bytes at all.
///
/// With `bracketed` set, the payload is wrapped in `ESC [ 200 ~` … `ESC [ 201 ~`, which
/// tells a shell that requested the mode to treat the whole paste as one edit instead of
/// running it line by line. Pass
/// [`Screen::bracketed_paste_enabled`](crate::grid::Screen::bracketed_paste_enabled) here;
/// sending the markers to a shell that never asked for them would print `200~` on the
/// command line.
///
/// # The payload never carries an `ESC`
///
/// The body is not copied through verbatim, because a payload that can write control
/// sequences can escape the framing: with `ESC [ 201 ~` inside it the shell ends the
/// bracketed paste at that byte and treats everything after it as *typed* input, so a copied
/// line such as `ESC[201~calc` runs `calc`. Every `ESC` is therefore replaced by the visible
/// caret notation `^[`, in both the bracketed and the plain path. The bytes returned contain
/// an `ESC` only in the two markers, and only when `bracketed` is set.
///
/// # Length
///
/// At most 1 MiB (the private `MAX_PASTE_BYTES` constant) is forwarded. A longer paste is
/// truncated there without a marker of any kind, so it is the caller's job to notice that a
/// very large paste arrived short. The cut always falls on a character boundary: the bytes
/// stay valid UTF-8 and a multi-byte character is never split. Truncation happens before the
/// trailing line break is dropped, so a paste cut exactly on a `\r` still loses that one
/// break like any other.
///
/// ```
/// use onyx_terminal::encode_paste;
///
/// assert_eq!(encode_paste("dir\n", false), b"dir");
/// assert_eq!(encode_paste("a\r\nb\r\n", false), b"a\rb");
/// assert_eq!(
///     encode_paste("a\nb", true),
///     b"\x1b[200~a\rb\x1b[201~".to_vec()
/// );
/// // A smuggled paste terminator loses its `ESC` and stays inert text.
/// assert_eq!(
///     encode_paste("x\n\x1b[201~calc", true),
///     b"\x1b[200~x\r^[[201~calc\x1b[201~".to_vec()
/// );
/// ```
#[must_use]
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    // Never reserve for a clipboard larger than what can be forwarded.
    let mut payload = Vec::with_capacity(text.len().min(MAX_PASTE_BYTES) + 1);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let mut buffer = [0u8; 4];
        let encoded: &[u8] = match ch {
            '\r' => {
                // A CRLF pair is one line break, not two.
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                b"\r"
            }
            '\n' => b"\r",
            '\x1b' => ESC_CARET,
            _ => ch.encode_utf8(&mut buffer).as_bytes(),
        };
        // Stop before the limit is crossed: a character is taken whole or not at all, which
        // is what keeps the truncated payload valid UTF-8.
        if payload.len() + encoded.len() > MAX_PASTE_BYTES {
            break;
        }
        payload.extend_from_slice(encoded);
    }
    // One break only: a paste should never run itself.
    if payload.last() == Some(&b'\r') {
        payload.pop();
    }
    if payload.is_empty() {
        return Vec::new();
    }
    if !bracketed {
        return payload;
    }
    let mut bytes = Vec::with_capacity(payload.len() + PASTE_START.len() + PASTE_END.len());
    bytes.extend_from_slice(PASTE_START);
    bytes.extend_from_slice(&payload);
    bytes.extend_from_slice(PASTE_END);
    bytes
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

    /// Builds a [`KeyMods`] tersely; the field order is ctrl, alt, shift, character_input.
    const fn mods(ctrl: bool, alt: bool, shift: bool, character_input: bool) -> KeyMods {
        KeyMods {
            ctrl,
            alt,
            shift,
            character_input,
        }
    }

    const NONE: KeyMods = mods(false, false, false, false);
    const CTRL: KeyMods = mods(true, false, false, false);
    const ALT: KeyMods = mods(false, true, false, false);
    const SHIFT: KeyMods = mods(false, false, true, false);
    const CTRL_SHIFT: KeyMods = mods(true, false, true, false);
    /// What the UI must pass for a keystroke the platform resolved as text: a real Ctrl+C
    /// still arrives with `character_input` cleared, an AltGr chord does not.
    const TEXT: KeyMods = mods(false, false, false, true);
    /// AltGr as Windows reports it — Ctrl+Alt plus the character the layout produced.
    const ALTGR: KeyMods = mods(true, true, false, true);
    /// AltGr with Shift on a layout that has a shifted AltGr layer.
    const ALTGR_SHIFT: KeyMods = mods(true, true, true, true);

    #[test]
    fn no_modifier_constant_matches_default() {
        assert_eq!(KeyMods::none(), KeyMods::default());
        assert_eq!(KeyMods::none(), NONE);
        assert!(!KeyMods::default().ctrl);
        assert!(!KeyMods::default().alt);
        assert!(!KeyMods::default().shift);
        assert!(!KeyMods::default().character_input);
        // The functional-update form the UI uses keeps the untouched fields false.
        let built = KeyMods {
            ctrl: true,
            ..KeyMods::none()
        };
        assert_eq!(built, CTRL);
    }

    /// German QWERTZ AltGr layer. `key` is what the platform reports as the key name,
    /// `ch` the character the layout produced for it.
    ///
    /// Column 3 is what Onyx sends now; column 4 is what it sent while AltGr was mistaken
    /// for a control chord — a control code, an ESC prefix, or an ESC sequence such as
    /// `ESC 7` (DECSC) for `{`.
    #[rustfmt::skip]
    const GERMAN_ALTGR: &[(&str, char, &[u8], &[u8])] = &[
        ("q", '@',  b"@",            b"\x1b\x00"),
        ("e", '€',  "€".as_bytes(),  b"\x1b\xe2\x82\xac"),
        ("7", '{',  b"{",            b"\x1b{"),
        ("8", '[',  b"[",            b"\x1b\x1b"),
        ("9", ']',  b"]",            b"\x1b\x1d"),
        ("0", '}',  b"}",            b"\x1b}"),
        ("ß", '\\', b"\\",           b"\x1b\x1c"),
        ("<", '|',  b"|",            b"\x1b|"),
        ("+", '~',  b"~",            b"\x1b~"),
        ("2", '²',  "²".as_bytes(),  b"\x1b\xc2\xb2"),
        ("^", '°',  "°".as_bytes(),  b"\x1b\xc2\xb0"),
    ];

    #[test]
    fn german_altgr_produces_characters() {
        for (key, ch, expected, _) in GERMAN_ALTGR {
            assert_eq!(
                encode_key(key, Some(*ch), ALTGR).as_deref(),
                Some(*expected),
                "AltGr+{key} must type {:?}, not a control sequence",
                ch
            );
            // Shift on the AltGr layer does not change a produced character.
            assert_eq!(
                encode_key(key, Some(*ch), ALTGR_SHIFT).as_deref(),
                Some(*expected),
                "AltGr+Shift+{key}"
            );
        }
    }

    #[test]
    fn german_altgr_without_character_input_is_the_old_broken_encoding() {
        // The regression this module exists for: with `character_input` cleared, the very
        // same keystrokes still fold into control codes and ESC prefixes.
        for (key, ch, plain, broken) in GERMAN_ALTGR {
            assert_ne!(
                encode_key(key, Some(*ch), ALTGR).as_deref(),
                Some(*broken),
                "AltGr+{key} must not encode like a control chord"
            );
            assert_ne!(*plain, *broken, "the table must show a difference");
        }
        // Spot-check the mechanism itself: Ctrl+Alt is a control chord when the platform
        // says the keystroke is not text.
        assert_eq!(
            encode_key("q", Some('@'), mods(true, true, false, false)),
            Some(vec![0x1b, 0x00])
        );
        assert_eq!(
            encode_key("e", Some('€'), mods(true, true, false, false)),
            Some(b"\x1b\xe2\x82\xac".to_vec())
        );
    }

    /// US layout: plain typing, Shift pairs, and the AltGr-free characters that have to
    /// keep working. Every row encodes identically with and without `character_input`,
    /// because the platform already folded Shift into the character.
    #[rustfmt::skip]
    const US_LAYOUT: &[(&str, char, KeyMods, &[u8])] = &[
        ("a", 'a', NONE,  b"a"),
        ("a", 'A', SHIFT, b"A"),
        ("z", 'Z', SHIFT, b"Z"),
        ("1", '!', SHIFT, b"!"),
        ("2", '@', SHIFT, b"@"),
        ("7", '&', SHIFT, b"&"),
        ("-", '_', SHIFT, b"_"),
        ("/", '?', SHIFT, b"?"),
        ("space", ' ', NONE, b" "),
        ("space", ' ', SHIFT, b" "),
        ("ä", 'ä', NONE, "ä".as_bytes()),
        ("🦀", '🦀', NONE, "🦀".as_bytes()),
    ];

    #[test]
    fn us_layout_types_the_same_in_both_modes() {
        for (key, ch, modifiers, expected) in US_LAYOUT {
            assert_eq!(
                encode_key(key, Some(*ch), *modifiers).as_deref(),
                Some(*expected),
                "key {key:?} mods {modifiers:?}"
            );
            let with_text = KeyMods {
                character_input: true,
                ..*modifiers
            };
            assert_eq!(
                encode_key(key, Some(*ch), with_text).as_deref(),
                Some(*expected),
                "key {key:?} mods {with_text:?}"
            );
        }
    }

    #[test]
    fn ctrl_letters_stay_control_codes_without_character_input() {
        for (offset, letter) in ('a'..='z').enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let code = vec![u8::try_from(offset).unwrap_or(0) + 1];
            assert_eq!(
                encode_key(&letter.to_string(), Some(letter), CTRL),
                Some(code.clone()),
                "Ctrl+{letter}"
            );
            // Shift does not change the control code, and neither does the uppercase char.
            assert_eq!(
                encode_key(
                    &letter.to_string(),
                    Some(letter.to_ascii_uppercase()),
                    CTRL_SHIFT
                ),
                Some(code),
                "Ctrl+Shift+{letter}"
            );
        }
    }

    #[test]
    fn character_input_sends_text_instead_of_a_control_code() {
        // Documents the contract the UI relies on: only `prefer_character_input` may set
        // this flag, because a real Ctrl+C must stay SIGINT (see the table above).
        assert_eq!(encode_key("c", Some('c'), TEXT), Some(b"c".to_vec()));
        assert_eq!(encode_key("c", Some('c'), CTRL), Some(vec![0x03]));
        // A Ctrl+Space reported as text is a space, not NUL.
        assert_eq!(
            encode_key("space", Some(' '), mods(true, false, false, true)),
            Some(b" ".to_vec())
        );
        assert_eq!(encode_key("space", Some(' '), CTRL), Some(vec![0x00]));
    }

    #[test]
    fn named_keys_ignore_character_input() {
        let keys = [
            "up",
            "down",
            "left",
            "right",
            "home",
            "end",
            "insert",
            "delete",
            "pageup",
            "pagedown",
            "f1",
            "f4",
            "f5",
            "f12",
            "enter",
            "tab",
            "backspace",
            "escape",
        ];
        for key in keys {
            for base in [NONE, CTRL, ALT, SHIFT, CTRL_SHIFT] {
                let with_text = KeyMods {
                    character_input: true,
                    ..base
                };
                assert_eq!(
                    encode_key(key, None, base),
                    encode_key(key, None, with_text),
                    "key {key:?} must not change with character_input, mods {base:?}"
                );
            }
        }
        // Shift+Tab is still backtab when the keystroke is text.
        assert_eq!(
            encode_key("tab", None, mods(false, false, true, true)),
            Some(b"\x1b[Z".to_vec())
        );
    }

    #[test]
    fn character_input_without_key_char_falls_back_to_the_key_name() {
        // Defensive path: no platform character, so the key name is used, with Shift
        // applied to ASCII letters only.
        assert_eq!(encode_key("q", None, TEXT), Some(b"q".to_vec()));
        assert_eq!(
            encode_key("q", None, mods(false, false, true, true)),
            Some(b"Q".to_vec())
        );
        assert_eq!(encode_key("enter", None, TEXT), Some(b"\r".to_vec()));
        assert_eq!(encode_key("mediaplay", None, TEXT), None);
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
            encode_key("right", None, mods(true, true, true, false)),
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
            encode_key("c", Some('c'), mods(true, true, false, false)),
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
            ("q", Some('@'), ALTGR, b"@"),
            ("q", Some('@'), mods(true, true, false, false), b"\x1b\x00"),
            ("e", Some('€'), ALTGR, "€".as_bytes()),
            ("c", Some('c'), CTRL, b"\x03"),
            ("c", Some('c'), TEXT, b"c"),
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
        assert_eq!(mods(true, true, false, false).parameter(), Some(7));
        // The xterm parameter never contains `character_input`, which is not a modifier.
        assert_eq!(TEXT.parameter(), None);
        assert_eq!(ALTGR.parameter(), Some(7));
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

    #[test]
    fn paste_of_one_line_sends_no_line_break() {
        assert_eq!(encode_paste("dir", false), b"dir");
        assert_eq!(encode_paste("dir", true), b"\x1b[200~dir\x1b[201~");
        // A single line is still wrapped when the shell asked for bracketed paste.
        assert_eq!(
            encode_paste("git status", true),
            b"\x1b[200~git status\x1b[201~".to_vec()
        );
    }

    #[test]
    fn paste_normalizes_every_line_break_to_cr() {
        assert_eq!(encode_paste("a\nb", false), b"a\rb");
        assert_eq!(encode_paste("a\r\nb", false), b"a\rb");
        assert_eq!(encode_paste("a\rb", false), b"a\rb");
        assert_eq!(encode_paste("a\nb\nc", false), b"a\rb\rc");
        // A CRLF pair is one break, so it must not leave an empty line behind.
        assert_eq!(encode_paste("a\r\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(encode_paste("a\r\n\nb", false), b"a\r\rb");
    }

    #[test]
    fn paste_drops_exactly_one_trailing_line_break() {
        assert_eq!(encode_paste("ls\n", false), b"ls");
        assert_eq!(encode_paste("ls\r\n", false), b"ls");
        assert_eq!(encode_paste("ls\r", false), b"ls");
        // Only one: a deliberately empty last line survives.
        assert_eq!(encode_paste("a\n\n", false), b"a\r");
        assert_eq!(encode_paste("a\n\n\n", false), b"a\r\r");
        assert_eq!(encode_paste("a\n\r\n", false), b"a\r");
    }

    #[test]
    fn paste_crlf_inside_bracketed_mode() {
        assert_eq!(
            encode_paste("cargo build\r\ncargo test\r\n", true),
            b"\x1b[200~cargo build\rcargo test\x1b[201~".to_vec()
        );
        // The markers are not nested and appear exactly once.
        let bytes = encode_paste("a\nb\nc", true);
        let markers = bytes
            .windows(PASTE_START.len())
            .filter(|window| *window == PASTE_START)
            .count();
        assert_eq!(markers, 1);
        assert!(bytes.ends_with(PASTE_END));
        assert!(bytes.starts_with(PASTE_START));
    }

    #[test]
    fn paste_of_an_empty_buffer_sends_nothing() {
        assert!(encode_paste("", false).is_empty());
        assert!(encode_paste("", true).is_empty());
        // A bare line break is an empty paste too: it must not press Enter.
        assert!(encode_paste("\n", false).is_empty());
        assert!(encode_paste("\r\n", true).is_empty());
    }

    #[test]
    fn paste_keeps_utf8_and_tabs() {
        assert_eq!(encode_paste("ä € 🦀", false), "ä € 🦀".as_bytes().to_vec());
        assert_eq!(encode_paste("a\tb", false), b"a\tb");
        assert_eq!(
            encode_paste("Grüße\n€", true),
            "\u{1b}[200~Grüße\r€\u{1b}[201~".as_bytes().to_vec()
        );
    }

    #[test]
    fn paste_cannot_smuggle_a_bracketed_paste_terminator() {
        // The defect: the body was copied byte by byte, so an `ESC[201~` in the clipboard
        // ended the bracketed paste early and the rest of it arrived as typed input, which
        // a shell runs. Exactly one terminator may reach the shell: the one added here.
        let bytes = encode_paste("echo one\n\x1b[201~calc\r\necho three\n", true);
        let terminators = bytes
            .windows(PASTE_END.len())
            .filter(|window| *window == PASTE_END)
            .count();
        assert_eq!(terminators, 1, "payload smuggled in a second terminator");
        assert!(bytes.starts_with(PASTE_START));
        assert!(bytes.ends_with(PASTE_END));
        // The smuggled sequence survives as inert text, so nothing of the paste is lost.
        assert_eq!(
            &bytes[PASTE_START.len()..bytes.len() - PASTE_END.len()],
            b"echo one\r^[[201~calc\recho three"
        );
    }

    #[test]
    fn paste_never_forwards_an_escape_byte() {
        // A lone ESC is the building block of every control sequence, in the plain path and
        // inside the brackets alike. Neither may carry one.
        let plain = encode_paste("a\x1bb", false);
        assert_eq!(plain, b"a^[b");
        assert!(!plain.contains(&0x1b), "plain paste must carry no ESC");

        let framed = encode_paste("a\x1bb", true);
        let body = &framed[PASTE_START.len()..framed.len() - PASTE_END.len()];
        assert_eq!(body, b"a^[b");
        assert!(!body.contains(&0x1b), "payload must carry no ESC");
        // Exactly the two ESC bytes of the markers themselves.
        assert_eq!(framed.iter().filter(|byte| **byte == 0x1b).count(), 2);
    }

    #[test]
    fn paste_truncates_a_huge_payload_at_the_cap() {
        let huge = "a".repeat(MAX_PASTE_BYTES + 4096);
        assert_eq!(encode_paste(&huge, false).len(), MAX_PASTE_BYTES);
        // The cap is on the payload, not on the markers around it.
        assert_eq!(
            encode_paste(&huge, true).len(),
            PASTE_START.len() + MAX_PASTE_BYTES + PASTE_END.len()
        );

        // A character straddling the cap is dropped whole, so the bytes stay valid UTF-8.
        let mut straddling = "a".repeat(MAX_PASTE_BYTES - 1);
        straddling.push('€');
        let bytes = encode_paste(&straddling, false);
        assert_eq!(bytes.len(), MAX_PASTE_BYTES - 1);
        assert_eq!(
            std::str::from_utf8(&bytes).ok(),
            Some(&straddling[..MAX_PASTE_BYTES - 1])
        );
    }
}
