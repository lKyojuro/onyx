//! Lightweight single-pass syntax tokenizer for the GPUI Preview Pane and Quick Look.

use crate::theme::OnyxTheme;
use gpui_kit::{Hsla, rgb};

/// Semantic token category for syntax highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxKind {
    Plain,
    Keyword,
    TypeName,
    StringLit,
    Number,
    Comment,
    Macro,
    Key,
    Heading,
}

/// Maps a [`SyntaxKind`] to an accessible foreground color for the active theme.
#[must_use]
pub fn token_color(kind: SyntaxKind, theme: OnyxTheme) -> Hsla {
    if theme.dark_mode {
        match kind {
            SyntaxKind::Plain => theme.text_primary(),
            SyntaxKind::Keyword => rgb(0xc586c0).into(),
            SyntaxKind::TypeName => rgb(0x4ec9b0).into(),
            SyntaxKind::StringLit => rgb(0xce9178).into(),
            SyntaxKind::Number => rgb(0xb5cea8).into(),
            SyntaxKind::Comment => rgb(0x6a9955).into(),
            SyntaxKind::Macro => rgb(0xdcdcaa).into(),
            SyntaxKind::Key => rgb(0x9cdcfe).into(),
            SyntaxKind::Heading => theme.accent_color(),
        }
    } else {
        match kind {
            SyntaxKind::Plain => theme.text_primary(),
            SyntaxKind::Keyword => rgb(0xaf00db).into(),
            SyntaxKind::TypeName => rgb(0x267f99).into(),
            SyntaxKind::StringLit => rgb(0xa31515).into(),
            SyntaxKind::Number => rgb(0x098658).into(),
            SyntaxKind::Comment => rgb(0x008000).into(),
            SyntaxKind::Macro => rgb(0x795e26).into(),
            SyntaxKind::Key => rgb(0x0451a5).into(),
            SyntaxKind::Heading => theme.accent_effective(),
        }
    }
}

fn line_comment_prefix(language: &str) -> Option<&'static str> {
    match language {
        "Rust" | "TypeScript" | "JavaScript" | "C" | "C++" | "Slint" | "CSS" => Some("//"),
        "Python" | "TOML" | "YAML" | "PowerShell" | "INI" => Some("#"),
        "SQL" => Some("--"),
        _ => None,
    }
}

fn is_keyword(word: &str, language: &str) -> bool {
    match language {
        "Rust" => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        "TypeScript" | "JavaScript" => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "yield"
        ),
        "Python" => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "False"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "None"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "True"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        "C" | "C++" => matches!(
            word,
            "auto"
                | "bool"
                | "break"
                | "case"
                | "char"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "float"
                | "for"
                | "if"
                | "inline"
                | "int"
                | "long"
                | "namespace"
                | "new"
                | "nullptr"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "short"
                | "signed"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "true"
                | "typedef"
                | "typename"
                | "unsigned"
                | "using"
                | "virtual"
                | "void"
                | "volatile"
                | "while"
        ),
        "PowerShell" => matches!(
            word.to_ascii_lowercase().as_str(),
            "begin"
                | "break"
                | "catch"
                | "class"
                | "continue"
                | "do"
                | "else"
                | "elseif"
                | "end"
                | "exit"
                | "filter"
                | "finally"
                | "for"
                | "foreach"
                | "function"
                | "if"
                | "in"
                | "param"
                | "process"
                | "return"
                | "switch"
                | "throw"
                | "trap"
                | "try"
                | "until"
                | "while"
                | "$true"
                | "$false"
                | "$null"
        ),
        "SQL" => matches!(
            word.to_ascii_uppercase().as_str(),
            "ALL"
                | "AND"
                | "AS"
                | "ASC"
                | "BY"
                | "CREATE"
                | "DELETE"
                | "DESC"
                | "DISTINCT"
                | "DROP"
                | "EXISTS"
                | "FROM"
                | "GROUP"
                | "HAVING"
                | "IN"
                | "INDEX"
                | "INNER"
                | "INSERT"
                | "INTO"
                | "IS"
                | "JOIN"
                | "LEFT"
                | "LIMIT"
                | "NOT"
                | "NULL"
                | "ON"
                | "OR"
                | "ORDER"
                | "PRIMARY"
                | "SELECT"
                | "SET"
                | "TABLE"
                | "UNION"
                | "UPDATE"
                | "VALUES"
                | "WHERE"
        ),
        "JSON" | "TOML" | "YAML" => matches!(word, "true" | "false" | "null"),
        _ => false,
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Tokenizes a single source line into contiguous `(SyntaxKind, &str)` slices whose
/// concatenation exactly equals `line`.
#[must_use]
pub fn tokenize_line<'a>(line: &'a str, language: &str) -> Vec<(SyntaxKind, &'a str)> {
    if line.is_empty() || language == "Plain Text" {
        return if line.is_empty() {
            Vec::new()
        } else {
            vec![(SyntaxKind::Plain, line)]
        };
    }

    if language == "Markdown" {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return vec![(SyntaxKind::Heading, line)];
        }
        return tokenize_markdown_line(line);
    }

    let bytes = line.as_bytes();
    let len = bytes.len();
    let comment_prefix = line_comment_prefix(language);
    let key_value_lang = matches!(language, "JSON" | "TOML" | "YAML" | "INI");
    let mut tokens: Vec<(SyntaxKind, &'a str)> = Vec::new();
    let mut i = 0usize;
    let mut plain_start = 0usize;

    let flush_plain = |tokens: &mut Vec<(SyntaxKind, &'a str)>, start: usize, end: usize| {
        if end > start {
            tokens.push((SyntaxKind::Plain, &line[start..end]));
        }
    };

    while i < len {
        if let Some(prefix) = comment_prefix
            && line[i..].starts_with(prefix)
        {
            flush_plain(&mut tokens, plain_start, i);
            tokens.push((SyntaxKind::Comment, &line[i..]));
            return tokens;
        }

        let b = bytes[i];

        if language == "Rust" && b == b'\'' {
            if let Some(lit_len) = match_rust_char_literal(&line[i..]) {
                flush_plain(&mut tokens, plain_start, i);
                let end = i + lit_len;
                tokens.push((SyntaxKind::StringLit, &line[i..end]));
                i = end;
                plain_start = i;
                continue;
            }
            if i + 1 < len && is_ident_start(bytes[i + 1]) {
                flush_plain(&mut tokens, plain_start, i);
                let start = i;
                i += 2;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push((SyntaxKind::TypeName, &line[start..i]));
                plain_start = i;
                continue;
            }
        }

        if b == b'"' || b == b'\'' || b == b'`' {
            flush_plain(&mut tokens, plain_start, i);
            let quote = b;
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < len {
                let cur = bytes[i];
                if escaped {
                    escaped = false;
                } else if cur == b'\\' && quote != b'`' {
                    escaped = true;
                } else if cur == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let kind = if language == "JSON" && quote == b'"' {
                let rest = line[i..].trim_start();
                if rest.starts_with(':') {
                    SyntaxKind::Key
                } else {
                    SyntaxKind::StringLit
                }
            } else {
                SyntaxKind::StringLit
            };
            tokens.push((kind, &line[start..i]));
            plain_start = i;
            continue;
        }

        if b.is_ascii_digit() && (i == 0 || !is_ident_continue(bytes[i - 1])) {
            flush_plain(&mut tokens, plain_start, i);
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            tokens.push((SyntaxKind::Number, &line[start..i]));
            plain_start = i;
            continue;
        }

        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let mut kind = SyntaxKind::Plain;

            if language == "Rust" && i < len && bytes[i] == b'!' {
                i += 1;
                kind = SyntaxKind::Macro;
            } else if key_value_lang {
                let rest = line[i..].trim_start();
                if rest.starts_with(':') || rest.starts_with('=') {
                    kind = SyntaxKind::Key;
                } else if is_keyword(word, language) {
                    kind = SyntaxKind::Keyword;
                }
            } else if is_keyword(word, language) {
                kind = SyntaxKind::Keyword;
            } else if word
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_uppercase())
                && word.chars().any(|ch| ch.is_ascii_lowercase())
            {
                kind = SyntaxKind::TypeName;
            }

            if kind != SyntaxKind::Plain {
                flush_plain(&mut tokens, plain_start, start);
                tokens.push((kind, &line[start..i]));
                plain_start = i;
            }
            continue;
        }

        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    flush_plain(&mut tokens, plain_start, len);
    tokens
}

fn match_rust_char_literal(slice: &str) -> Option<usize> {
    let rest = slice.strip_prefix('\'')?;
    if let Some(after_slash) = rest.strip_prefix('\\') {
        let mut iter = after_slash.char_indices().peekable();
        let (first_idx, first_ch) = iter.next()?;
        if first_ch == 'x' || first_ch == 'u' {
            for (idx, ch) in iter {
                if idx > 10 || ch.is_ascii_whitespace() {
                    return None;
                }
                if ch == '\'' {
                    return Some(2 + idx + 1);
                }
            }
            return None;
        }
        let _ = first_idx;
        if let Some((close_idx, '\'')) = iter.next() {
            return Some(2 + close_idx + 1);
        }
        return None;
    }

    let mut chars = rest.chars();
    let ch = chars.next()?;
    if ch != '\'' && ch != '\n' && ch != '\r' && chars.next() == Some('\'') {
        return Some(1 + ch.len_utf8() + 1);
    }
    None
}

fn tokenize_markdown_line(line: &str) -> Vec<(SyntaxKind, &str)> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut plain_start = 0usize;

    while i < len {
        if bytes[i] == b'`' {
            if i > plain_start {
                tokens.push((SyntaxKind::Plain, &line[plain_start..i]));
            }
            let start = i;
            i += 1;
            while i < len && bytes[i] != b'`' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            tokens.push((SyntaxKind::StringLit, &line[start..i]));
            plain_start = i;
            continue;
        }
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    if plain_start < len {
        tokens.push((SyntaxKind::Plain, &line[plain_start..len]));
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join_tokens(tokens: &[(SyntaxKind, &str)]) -> String {
        tokens.iter().map(|(_, s)| *s).collect()
    }

    #[test]
    fn tokenizes_rust_keywords_types_macros_strings_and_comments() {
        let line = r#"pub fn demo(x: String) -> u32 { println!("hi"); // note 42 }"#;
        let tokens = tokenize_line(line, "Rust");
        assert_eq!(join_tokens(&tokens), line);
        assert!(tokens.contains(&(SyntaxKind::Keyword, "pub")));
        assert!(tokens.contains(&(SyntaxKind::Keyword, "fn")));
        assert!(tokens.contains(&(SyntaxKind::TypeName, "String")));
        assert!(tokens.contains(&(SyntaxKind::Macro, "println!")));
        assert!(tokens.contains(&(SyntaxKind::StringLit, "\"hi\"")));
        assert!(tokens.contains(&(SyntaxKind::Comment, "// note 42 }")));
    }

    #[test]
    fn tokenizes_rust_lifetimes_char_literals_and_utf8() {
        let line = r#"fn parse<'a>(src: &'a str, sep: char) -> char { if sep == '\n' { 'ä' } else { sep } }"#;
        let tokens = tokenize_line(line, "Rust");
        assert_eq!(join_tokens(&tokens), line);
        assert!(tokens.contains(&(SyntaxKind::TypeName, "'a")));
        assert!(tokens.contains(&(SyntaxKind::StringLit, r"'\n'")));
        assert!(tokens.contains(&(SyntaxKind::StringLit, "'ä'")));
        assert!(tokens.contains(&(SyntaxKind::Keyword, "else")));
    }

    #[test]
    fn tokenizes_json_keys_strings_numbers_and_booleans() {
        let line = r#"  "count": 12, "ok": true, "name": "onyx""#;
        let tokens = tokenize_line(line, "JSON");
        assert_eq!(join_tokens(&tokens), line);
        assert!(tokens.contains(&(SyntaxKind::Key, "\"count\"")));
        assert!(tokens.contains(&(SyntaxKind::Number, "12")));
        assert!(tokens.contains(&(SyntaxKind::Keyword, "true")));
        assert!(tokens.contains(&(SyntaxKind::StringLit, "\"onyx\"")));
    }

    #[test]
    fn tokenizes_markdown_toml_python_and_sql() {
        let md = "## Heading";
        assert_eq!(
            tokenize_line(md, "Markdown"),
            vec![(SyntaxKind::Heading, md)]
        );

        let toml = "theme = \"dark\" # comment";
        let toml_tokens = tokenize_line(toml, "TOML");
        assert_eq!(join_tokens(&toml_tokens), toml);
        assert!(toml_tokens.contains(&(SyntaxKind::Key, "theme")));
        assert!(toml_tokens.contains(&(SyntaxKind::StringLit, "\"dark\"")));
        assert!(toml_tokens.contains(&(SyntaxKind::Comment, "# comment")));

        let sql = "SELECT id FROM items WHERE id = 7 -- tail";
        let sql_tokens = tokenize_line(sql, "SQL");
        assert_eq!(join_tokens(&sql_tokens), sql);
        assert!(sql_tokens.contains(&(SyntaxKind::Keyword, "SELECT")));
        assert!(sql_tokens.contains(&(SyntaxKind::Number, "7")));
        assert!(sql_tokens.contains(&(SyntaxKind::Comment, "-- tail")));
    }
}
