//! Customizable keyboard shortcuts and 2-key navigation sequences (`"g h"`, `"ctrl+shift+f"`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Built-in default customizable commands paired with their default key sequence specs.
pub const DEFAULT_KEYBINDINGS: &[(&str, &str)] = &[
    ("toggle-flatten", "ctrl+shift+f"),
    ("batch-rename", "ctrl+shift+r"),
    ("new-tab", "ctrl+t"),
    ("close-tab", "ctrl+w"),
    ("sidebar", "ctrl+b"),
    ("preview", "alt+p"),
    ("terminal", "ctrl+`"),
    ("refresh", "f5"),
    ("dual", "ctrl+shift+d"),
    ("redo", "ctrl+y"),
    ("undo-history", "ctrl+shift+h"),
    ("go-home", "g h"),
    ("go-downloads", "g d"),
    ("go-desktop", "g k"),
    ("go-documents", "g o"),
    ("go-top", "g g"),
    ("go-bottom", "shift+g"),
];

/// A single key press paired with its normalized modifier flags.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

impl KeyChord {
    /// Creates a normalized [`KeyChord`], lowercasing the key name.
    #[must_use]
    pub fn new(ctrl: bool, alt: bool, shift: bool, key: impl Into<String>) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            key: key.into().trim().to_ascii_lowercase(),
        }
    }

    /// Parses a single key chord such as `"ctrl+shift+f"`, `"alt+p"`, `"f5"`, `"g"`, or `"ctrl++"`.
    ///
    /// A *trailing* `+` is the literal `+` key (`"+"` → `+`, `"ctrl++"` → `ctrl` + `+`,
    /// `"shift++"` → `shift` + `+`). Empty tokens anywhere else stay invalid, so `"ctrl+"`,
    /// `"+ctrl"` and `"++"` are rejected.
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut key_part: Option<String> = None;

        let mut tokens: Vec<&str> = trimmed.split('+').collect();
        // `"ctrl++"` splits into `["ctrl", "", ""]`: drop the trailing empty field, then the
        // field that the literal `+` key itself produced. `"ctrl+"` only yields one trailing
        // empty field and keeps no key, so it stays invalid.
        if tokens.len() > 1 && tokens.last().is_some_and(|token| token.trim().is_empty()) {
            tokens.pop();
            if tokens.last().is_some_and(|token| token.trim().is_empty()) {
                tokens.pop();
                key_part = Some("+".to_string());
            }
        }

        for raw in tokens {
            let token = raw.trim().to_ascii_lowercase();
            if token.is_empty() {
                return None;
            }
            match token.as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "option" => alt = true,
                "shift" => shift = true,
                _ => {
                    if key_part.is_some() {
                        return None;
                    }
                    key_part = Some(normalize_key_name(&token));
                }
            }
        }

        let key = key_part?;
        if is_modifier_key_name(&key) {
            return None;
        }

        Some(Self {
            ctrl,
            alt,
            shift,
            key,
        })
    }

    /// Returns true if `key` is a function key (`f1`..`f24`).
    #[must_use]
    pub fn is_function_key(&self) -> bool {
        self.key
            .strip_prefix('f')
            .and_then(|rest| rest.parse::<u8>().ok())
            .is_some_and(|num| (1..=24).contains(&num))
    }

    /// Canonical lowercase specification string for serialization (e.g. `"ctrl+shift+f"`).
    #[must_use]
    pub fn to_spec(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }

    /// Human-readable display label (e.g. `"Ctrl+Shift+F"`, `"F5"`, `"G"`).
    #[must_use]
    pub fn display_label(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        parts.push(display_key_name(&self.key));
        parts.join("+")
    }
}

/// One or two consecutive [`KeyChord`]s bound to a command.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeySequence {
    pub first: KeyChord,
    pub second: Option<KeyChord>,
}

impl KeySequence {
    /// Parses a single chord or space-separated 2-key sequence (`"g h"`).
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        let mut parts = spec.split_whitespace();
        let first_str = parts.next()?;
        let second_str = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let first = KeyChord::parse(first_str)?;
        let second = match second_str {
            Some(tok) => Some(KeyChord::parse(tok)?),
            None => None,
        };
        Some(Self { first, second })
    }

    /// Canonical specification string (`"ctrl+shift+f"` or `"g h"`).
    #[must_use]
    pub fn to_spec(&self) -> String {
        match &self.second {
            Some(second) => format!("{} {}", self.first.to_spec(), second.to_spec()),
            None => self.first.to_spec(),
        }
    }

    /// Human-readable shortcut label (`"Ctrl+Shift+F"` or `"G H"`).
    #[must_use]
    pub fn display_label(&self) -> String {
        match &self.second {
            Some(second) => format!("{} {}", self.first.display_label(), second.display_label()),
            None => self.first.display_label(),
        }
    }
}

/// Result of matching a keystroke (plus optional pending prefix chord) against configured keybindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyMatch {
    Matched(String),
    PrefixPending,
    NoMatch,
}

/// Persisted user keybinding overrides (`command_id -> "ctrl+shift+f"` or `"g h"`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyBindingsConfig {
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
}

impl KeyBindingsConfig {
    /// Resolves the effective [`KeySequence`] for `command_id` (override or default).
    #[must_use]
    pub fn effective_binding(&self, command_id: &str) -> Option<KeySequence> {
        if let Some(raw) = self.overrides.get(command_id) {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                return None;
            }
            if let Some(seq) = KeySequence::parse(trimmed) {
                return Some(seq);
            }
        }
        DEFAULT_KEYBINDINGS
            .iter()
            .find(|(id, _)| *id == command_id)
            .and_then(|(_, spec)| KeySequence::parse(spec))
    }

    /// Returns the human-readable shortcut label for `command_id`, if bound.
    #[must_use]
    pub fn effective_label(&self, command_id: &str) -> Option<String> {
        self.effective_binding(command_id)
            .map(|seq| seq.display_label())
    }

    /// Validates `spec` and stores a normalized binding override for `command_id`.
    ///
    /// Returns `false` if `spec` is invalid, or if the normalized sequence would shadow (or be
    /// shadowed by) a binding owned by a *different* command: a sequence already bound to
    /// another command id, or a chord that is the first half of another command's two-key
    /// sequence (unreachable, because [`resolve`](Self::resolve) reports
    /// [`KeyMatch::PrefixPending`] first). Re-setting a command to its own current or default
    /// sequence is never a conflict and returns `true`.
    pub fn set_override(&mut self, command_id: impl Into<String>, spec: impl AsRef<str>) -> bool {
        let Some(seq) = KeySequence::parse(spec.as_ref()) else {
            return false;
        };
        let command_id = command_id.into();
        if self.conflicting_owner(&command_id, &seq).is_some() {
            return false;
        }
        let normalized = seq.to_spec();
        if DEFAULT_KEYBINDINGS
            .iter()
            .any(|(id, def)| *id == command_id && *def == normalized)
        {
            self.overrides.remove(&command_id);
        } else {
            self.overrides.insert(command_id, normalized);
        }
        true
    }

    /// Removes any user override for `command_id`, restoring its default if any.
    pub fn clear_override(&mut self, command_id: &str) {
        self.overrides.remove(command_id);
    }

    /// Clears all user shortcut overrides.
    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }

    /// Resolves `current` (optionally completing a `pending` prefix chord) into a [`KeyMatch`].
    #[must_use]
    pub fn resolve(&self, pending: Option<&KeyChord>, current: &KeyChord) -> KeyMatch {
        if let Some(first_chord) = pending {
            for (cmd_id, seq) in self.all_effective_bindings() {
                if seq.second.as_ref() == Some(current) && &seq.first == first_chord {
                    return KeyMatch::Matched(cmd_id);
                }
            }
            return KeyMatch::NoMatch;
        }

        let mut single_match: Option<String> = None;
        let mut has_prefix = false;
        for (cmd_id, seq) in self.all_effective_bindings() {
            if &seq.first == current {
                if seq.second.is_some() {
                    has_prefix = true;
                } else if single_match.is_none() {
                    single_match = Some(cmd_id);
                }
            }
        }

        if has_prefix {
            KeyMatch::PrefixPending
        } else if let Some(cmd_id) = single_match {
            KeyMatch::Matched(cmd_id)
        } else {
            KeyMatch::NoMatch
        }
    }

    /// Returns the id of a different command that `seq` would collide with, honouring overrides.
    ///
    /// Two bindings collide when they share the same full sequence, or when one of them is a
    /// single chord that is also the first chord of the other's two-key sequence: both cases
    /// make one of the two commands unreachable (either silently by `BTreeMap` order, or because
    /// [`resolve`](Self::resolve) prefers [`KeyMatch::PrefixPending`]).
    fn conflicting_owner(&self, command_id: &str, seq: &KeySequence) -> Option<String> {
        let normalized = seq.to_spec();
        self.all_effective_bindings()
            .into_iter()
            .find(|(id, existing)| {
                id != command_id
                    && (existing.to_spec() == normalized
                        || (existing.first == seq.first
                            && existing.second.is_none() != seq.second.is_none()))
            })
            .map(|(id, _)| id)
    }

    fn all_effective_bindings(&self) -> Vec<(String, KeySequence)> {
        let mut seen = BTreeMap::<String, Option<KeySequence>>::new();
        for (id, spec) in DEFAULT_KEYBINDINGS {
            seen.insert((*id).to_string(), KeySequence::parse(spec));
        }
        for (id, raw) in &self.overrides {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
                seen.insert(id.clone(), None);
            } else if let Some(seq) = KeySequence::parse(trimmed) {
                seen.insert(id.clone(), Some(seq));
            }
        }
        seen.into_iter()
            .filter_map(|(id, seq)| seq.map(|s| (id, s)))
            .collect()
    }
}

/// Returns true if `key` names a standalone modifier key.
#[must_use]
pub fn is_modifier_key_name(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "control" | "ctrl" | "shift" | "alt" | "option" | "platform" | "super" | "meta" | "win"
    )
}

fn normalize_key_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "return" => "enter".to_string(),
        "esc" => "escape".to_string(),
        "del" => "delete".to_string(),
        "backquote" | "grave" => "`".to_string(),
        other => other.to_string(),
    }
}

fn display_key_name(key: &str) -> String {
    match key {
        "enter" => "Enter".to_string(),
        "escape" => "Esc".to_string(),
        "space" => "Space".to_string(),
        "tab" => "Tab".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Del".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        _ if key.len() == 1 => key.to_ascii_uppercase(),
        _ => key.to_ascii_uppercase(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords_and_two_key_sequences_with_display_labels() {
        let single = KeySequence::parse("CTRL+Shift+f").unwrap();
        assert_eq!(single.to_spec(), "ctrl+shift+f");
        assert_eq!(single.display_label(), "Ctrl+Shift+F");
        assert!(single.second.is_none());

        let seq = KeySequence::parse("g h").unwrap();
        assert_eq!(seq.to_spec(), "g h");
        assert_eq!(seq.display_label(), "G H");
        assert_eq!(seq.first, KeyChord::new(false, false, false, "g"));
        assert_eq!(seq.second, Some(KeyChord::new(false, false, false, "h")));

        assert!(KeySequence::parse("").is_none());
        assert!(KeySequence::parse("a b c").is_none());
        assert!(KeySequence::parse("ctrl+").is_none());
        assert!(KeySequence::parse("shift").is_none());
    }

    #[test]
    fn resolves_two_key_chords_and_custom_overrides() {
        let mut kb = KeyBindingsConfig::default();
        assert_eq!(
            kb.effective_label("toggle-flatten").as_deref(),
            Some("Ctrl+Shift+F")
        );
        assert_eq!(kb.effective_label("go-home").as_deref(), Some("G H"));

        let g_key = KeyChord::new(false, false, false, "g");
        let h_key = KeyChord::new(false, false, false, "h");
        let x_key = KeyChord::new(false, false, false, "x");
        assert_eq!(kb.resolve(None, &g_key), KeyMatch::PrefixPending);
        assert_eq!(
            kb.resolve(Some(&g_key), &h_key),
            KeyMatch::Matched("go-home".to_string())
        );
        assert_eq!(kb.resolve(Some(&g_key), &x_key), KeyMatch::NoMatch);

        assert!(kb.set_override("go-home", "ctrl+alt+h"));
        assert_eq!(kb.effective_label("go-home").as_deref(), Some("Ctrl+Alt+H"));
        assert_eq!(kb.resolve(Some(&g_key), &h_key), KeyMatch::NoMatch);
        assert_eq!(
            kb.resolve(None, &KeyChord::new(true, true, false, "h")),
            KeyMatch::Matched("go-home".to_string())
        );

        kb.reset_all();
        assert_eq!(kb.effective_label("go-home").as_deref(), Some("G H"));
    }

    #[test]
    fn keybindings_roundtrip_through_app_config_toml() {
        let mut cfg = crate::AppConfig::default();
        assert!(cfg.keybindings.set_override("toggle-flatten", "alt+f"));
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed: crate::AppConfig = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.keybindings, cfg.keybindings);
        assert_eq!(
            parsed
                .keybindings
                .effective_label("toggle-flatten")
                .as_deref(),
            Some("Alt+F")
        );
    }

    #[test]
    fn parses_literal_plus_key_only_as_a_trailing_segment() {
        let ctrl_plus = KeyChord::parse("ctrl++").unwrap();
        assert_eq!(ctrl_plus, KeyChord::new(true, false, false, "+"));
        assert_eq!(ctrl_plus.to_spec(), "ctrl++");
        assert_eq!(ctrl_plus.display_label(), "Ctrl++");

        assert_eq!(
            KeyChord::parse("+").unwrap(),
            KeyChord::new(false, false, false, "+")
        );
        assert_eq!(
            KeyChord::parse("shift++").unwrap(),
            KeyChord::new(false, false, true, "+")
        );
        assert_eq!(
            KeyChord::parse("ctrl+shift++").unwrap().to_spec(),
            "ctrl+shift++"
        );
        assert_eq!(KeyChord::parse(" ctrl + + ").unwrap(), ctrl_plus);

        // Empty tokens anywhere else stay invalid.
        assert!(KeyChord::parse("ctrl+").is_none());
        assert!(KeyChord::parse("+ctrl").is_none());
        assert!(KeyChord::parse("++").is_none());
        assert!(KeyChord::parse("ctrl+++").is_none());
        assert!(KeySequence::parse("ctrl+").is_none());
        assert!(KeySequence::parse("ctrl++").is_some());

        // The literal '+' round-trips through a two-key sequence as well.
        let seq = KeySequence::parse("ctrl++ g").unwrap();
        assert_eq!(seq.to_spec(), "ctrl++ g");
        assert_eq!(seq.first.key, "+");
        assert_eq!(seq.display_label(), "Ctrl++ G");
    }

    #[test]
    fn set_override_rejects_sequences_owned_by_another_command() {
        let mut kb = KeyBindingsConfig::default();

        // Exact duplicate of another command's default binding.
        assert!(!kb.set_override("go-home", "ctrl+shift+f")); // owned by toggle-flatten
        assert!(kb.overrides.is_empty());
        assert_eq!(kb.effective_label("go-home").as_deref(), Some("G H"));

        // A single chord that is the first half of another command's two-key sequence.
        assert!(!kb.set_override("preview", "g"));
        // ... and another command's full two-key sequence.
        assert!(!kb.set_override("preview", "g h"));

        // A two-key sequence whose first chord is bound on its own would shadow that command.
        assert!(!kb.set_override("dual", "alt+p t")); // `preview` owns `alt+p`

        // Sibling prefixes and unused chords are still accepted.
        assert!(kb.set_override("go-bottom", "g b"));
        assert!(kb.set_override("preview", "alt+o"));
        assert_eq!(kb.effective_label("go-bottom").as_deref(), Some("G B"));
        assert_eq!(kb.effective_label("preview").as_deref(), Some("Alt+O"));

        // Re-setting a command to its own default still succeeds and drops the override.
        assert!(kb.set_override("go-bottom", "shift+g"));
        assert!(!kb.overrides.contains_key("go-bottom"));
        // Re-setting a command to its own current override keeps it.
        assert!(kb.set_override("preview", "alt+o"));
        assert_eq!(kb.effective_label("preview").as_deref(), Some("Alt+O"));

        // Ownership is checked against overrides, not just defaults.
        assert!(kb.set_override("dual", "alt+p t")); // alt+p was released above
        assert!(!kb.set_override("redo", "alt+p t"));

        kb.reset_all();
        assert!(kb.set_override("toggle-flatten", "alt+f"));
        assert!(kb.set_override("go-home", "ctrl+shift+f"));
        assert_eq!(
            kb.effective_label("go-home").as_deref(),
            Some("Ctrl+Shift+F")
        );
    }
}
