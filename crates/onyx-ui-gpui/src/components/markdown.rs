//! Rich formatted Markdown preview renderer with headings, blockquotes,
//! task/bullet/numbered lists, inline formatting, and syntax-highlighted code blocks.

use crate::components::syntax::{token_color, tokenize_line};
use crate::theme::{FONT_LG, FONT_MD, FONT_SM, FONT_XL, FONT_XS, OnyxTheme, RADIUS_MD, RADIUS_SM};
use gpui_kit::{FontWeight, IntoElement, ParentElement, Styled, div, px};

/// Structural block parsed from Markdown source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
    },
    CodeBlock {
        lang: String,
        lines: Vec<String>,
    },
    Quote(String),
    ListItem {
        marker: String,
        text: String,
        checked: Option<bool>,
    },
    Rule,
    Paragraph(String),
}

/// Inline formatting span parsed inside a paragraph, heading, quote, or list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
}

const MAX_RENDERED_BLOCKS: usize = 250;

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let ch = bytes[0];
    matches!(ch, b'-' | b'*' | b'_') && trimmed.bytes().all(|b| b == ch || b == b' ')
}

fn parse_list_prefix(trimmed: &str) -> Option<(String, &str, Option<bool>)> {
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        if let Some(task) = rest
            .strip_prefix("[x] ")
            .or_else(|| rest.strip_prefix("[X] "))
        {
            return Some(("\u{2611}".to_string(), task, Some(true)));
        }
        if let Some(task) = rest.strip_prefix("[ ] ") {
            return Some(("\u{2610}".to_string(), task, Some(false)));
        }
        return Some(("\u{2022}".to_string(), rest, None));
    }

    let digit_end = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end > 0 {
        let after_digits = &trimmed[digit_end..];
        if let Some(rest) = after_digits.strip_prefix(". ") {
            return Some((format!("{}.", &trimmed[..digit_end]), rest, None));
        }
    }
    None
}

/// Parses Markdown text into structured blocks for rich preview rendering.
#[must_use]
pub fn parse_markdown(source: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut para_buf = String::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();

    let flush_para = |buf: &mut String, out: &mut Vec<MarkdownBlock>| {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            out.push(MarkdownBlock::Paragraph(trimmed.to_string()));
        }
        buf.clear();
    };

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if in_code {
            if trimmed.starts_with("```") {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: std::mem::take(&mut code_lang),
                    lines: std::mem::take(&mut code_lines),
                });
                in_code = false;
            } else {
                code_lines.push(raw_line.to_string());
            }
            continue;
        }

        if let Some(lang_raw) = trimmed.strip_prefix("```") {
            flush_para(&mut para_buf, &mut blocks);
            in_code = true;
            code_lang = lang_raw.trim().to_string();
            code_lines.clear();
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut blocks);
            continue;
        }

        if is_horizontal_rule(trimmed) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Rule);
            continue;
        }

        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level: hashes as u8,
                text: trimmed[hashes + 1..].trim().to_string(),
            });
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix('>') {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::Quote(quote.trim().to_string()));
            continue;
        }

        if let Some((marker, text, checked)) = parse_list_prefix(trimmed) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MarkdownBlock::ListItem {
                marker,
                text: text.trim().to_string(),
                checked,
            });
            continue;
        }

        if !para_buf.is_empty() {
            para_buf.push(' ');
        }
        para_buf.push_str(trimmed);
    }

    if in_code {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            lines: code_lines,
        });
    }
    flush_para(&mut para_buf, &mut blocks);
    blocks
}

/// Splits a Markdown line into plain, bold (`**...**`), italic (`*...*`), and inline `` `...` `` spans.
#[must_use]
pub fn parse_inline_spans(text: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut plain_start = 0usize;

    let push_plain = |start: usize, end: usize, spans: &mut Vec<InlineSpan>| {
        if end > start {
            spans.push(InlineSpan::Text(text[start..end].to_string()));
        }
    };

    while pos < text.len() {
        let rest = &text[pos..];
        if rest.starts_with('`')
            && let Some(end_rel) = rest[1..].find('`')
            && end_rel > 0
        {
            push_plain(plain_start, pos, &mut spans);
            spans.push(InlineSpan::Code(rest[1..1 + end_rel].to_string()));
            pos += 2 + end_rel;
            plain_start = pos;
            continue;
        }
        if rest.starts_with("**")
            && let Some(end_rel) = rest[2..].find("**")
            && end_rel > 0
        {
            push_plain(plain_start, pos, &mut spans);
            spans.push(InlineSpan::Bold(rest[2..2 + end_rel].to_string()));
            pos += 4 + end_rel;
            plain_start = pos;
            continue;
        }
        if rest.starts_with('*')
            && !rest.starts_with("**")
            && let Some(end_rel) = rest[1..].find('*')
            && end_rel > 0
        {
            push_plain(plain_start, pos, &mut spans);
            spans.push(InlineSpan::Italic(rest[1..1 + end_rel].to_string()));
            pos += 2 + end_rel;
            plain_start = pos;
            continue;
        }
        let step = rest.chars().next().map_or(1, char::len_utf8);
        pos += step;
    }

    push_plain(plain_start, text.len(), &mut spans);
    spans
}

fn render_inline_row(
    text: &str,
    size: gpui_kit::Pixels,
    base_weight: FontWeight,
    base_color: gpui_kit::Hsla,
    theme: OnyxTheme,
) -> impl IntoElement {
    let spans = parse_inline_spans(text);
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .gap(px(0.0));
    for span in spans {
        match span {
            InlineSpan::Text(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(base_weight)
                        .text_color(base_color)
                        .child(s),
                );
            }
            InlineSpan::Bold(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary())
                        .child(s),
                );
            }
            InlineSpan::Italic(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(base_weight)
                        .italic()
                        .text_color(base_color)
                        .child(s),
                );
            }
            InlineSpan::Code(s) => {
                row = row.child(
                    div()
                        .px(px(4.0))
                        .mx(px(1.5))
                        .rounded(px(3.0))
                        .bg(theme.bg_badge())
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .text_color(theme.accent_bright())
                        .child(s),
                );
            }
        }
    }
    row
}

/// Renders formatted Markdown blocks with headings, syntax-highlighted code fences,
/// blockquotes, task/bullet lists, and inline code spans.
pub fn render_markdown_document(source: &str, theme: OnyxTheme) -> impl IntoElement {
    let blocks = parse_markdown(source);
    let mut doc = div().flex().flex_col().w_full().gap(px(8.0));

    if blocks.is_empty() {
        return doc.child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child("(Empty Markdown document)"),
        );
    }

    for block in blocks.into_iter().take(MAX_RENDERED_BLOCKS) {
        match block {
            MarkdownBlock::Heading { level, text } => {
                let size = match level {
                    1 => FONT_XL,
                    2 => FONT_LG,
                    3 => FONT_MD,
                    _ => FONT_SM,
                };
                let mut heading = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(px(4.0))
                    .gap(px(4.0))
                    .child(render_inline_row(
                        &text,
                        size,
                        FontWeight::BOLD,
                        theme.text_primary(),
                        theme,
                    ));
                if level <= 2 {
                    heading = heading.child(div().w_full().h(px(1.0)).bg(theme.border_subtle()));
                }
                doc = doc.child(heading);
            }
            MarkdownBlock::CodeBlock { lang, lines } => {
                let syntax_lang = if lang.is_empty() {
                    "txt"
                } else {
                    lang.as_str()
                };
                let mut code_box = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .p(px(10.0))
                    .gap(px(2.0))
                    .rounded(RADIUS_SM)
                    .border_1()
                    .border_color(theme.border_subtle())
                    .bg(theme.bg_surface_alt())
                    .overflow_hidden();

                if !lang.is_empty() {
                    code_box = code_box.child(
                        div()
                            .pb(px(2.0))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_muted())
                            .child(lang.clone()),
                    );
                }

                for line in lines.into_iter().take(120) {
                    let tokens = tokenize_line(&line, syntax_lang);
                    let mut line_row = div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .overflow_hidden()
                        .whitespace_nowrap();
                    if tokens.is_empty() {
                        line_row = line_row.child(" ");
                    } else {
                        for (kind, seg) in tokens {
                            line_row = line_row.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(token_color(kind, theme))
                                    .child(seg.to_string()),
                            );
                        }
                    }
                    code_box = code_box.child(line_row);
                }
                doc = doc.child(code_box);
            }
            MarkdownBlock::Quote(text) => {
                doc =
                    doc.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_stretch()
                            .w_full()
                            .rounded(RADIUS_SM)
                            .bg(theme.accent_subtle())
                            .overflow_hidden()
                            .child(div().w(px(3.0)).flex_shrink_0().bg(theme.accent_bright()))
                            .child(div().flex_1().px(px(10.0)).py(px(6.0)).child(
                                render_inline_row(
                                    &text,
                                    FONT_SM,
                                    FontWeight::NORMAL,
                                    theme.text_secondary(),
                                    theme,
                                ),
                            )),
                    );
            }
            MarkdownBlock::ListItem {
                marker,
                text,
                checked,
            } => {
                let marker_color = match checked {
                    Some(true) => theme.accent_bright(),
                    Some(false) => theme.text_muted(),
                    None => theme.accent_color(),
                };
                doc = doc.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .w_full()
                        .pl(px(6.0))
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(FONT_SM)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(marker_color)
                                .child(marker),
                        )
                        .child(div().flex_1().min_w(px(0.0)).child(render_inline_row(
                            &text,
                            FONT_SM,
                            FontWeight::NORMAL,
                            theme.text_primary(),
                            theme,
                        ))),
                );
            }
            MarkdownBlock::Rule => {
                doc = doc.child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(4.0))
                        .rounded(RADIUS_MD)
                        .bg(theme.border_subtle()),
                );
            }
            MarkdownBlock::Paragraph(text) => {
                doc = doc.child(render_inline_row(
                    &text,
                    FONT_SM,
                    FontWeight::NORMAL,
                    theme.text_primary(),
                    theme,
                ));
            }
        }
    }

    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_markdown_extracts_headings_lists_quotes_rules_and_code() {
        let src = "# Title\n\nIntro paragraph.\n\n- [x] Done task\n- [ ] Todo task\n1. First item\n\n> Quoted line\n\n---\n\n```rust\nlet x = 1;\n```\n";
        let blocks = parse_markdown(src);
        assert_eq!(blocks.len(), 8);
        assert_eq!(
            blocks[0],
            MarkdownBlock::Heading {
                level: 1,
                text: "Title".to_string()
            }
        );
        assert_eq!(
            blocks[1],
            MarkdownBlock::Paragraph("Intro paragraph.".to_string())
        );
        assert_eq!(
            blocks[2],
            MarkdownBlock::ListItem {
                marker: "\u{2611}".to_string(),
                text: "Done task".to_string(),
                checked: Some(true)
            }
        );
        assert_eq!(
            blocks[3],
            MarkdownBlock::ListItem {
                marker: "\u{2610}".to_string(),
                text: "Todo task".to_string(),
                checked: Some(false)
            }
        );
        assert_eq!(
            blocks[4],
            MarkdownBlock::ListItem {
                marker: "1.".to_string(),
                text: "First item".to_string(),
                checked: None
            }
        );
        assert_eq!(blocks[5], MarkdownBlock::Quote("Quoted line".to_string()));
        assert_eq!(blocks[6], MarkdownBlock::Rule);
        assert_eq!(
            blocks[7],
            MarkdownBlock::CodeBlock {
                lang: "rust".to_string(),
                lines: vec!["let x = 1;".to_string()]
            }
        );
    }

    #[test]
    fn parse_inline_spans_handles_bold_italic_and_code() {
        let spans = parse_inline_spans("Use **Onyx** with *fast* `cargo test` runs.");
        assert_eq!(
            spans,
            vec![
                InlineSpan::Text("Use ".to_string()),
                InlineSpan::Bold("Onyx".to_string()),
                InlineSpan::Text(" with ".to_string()),
                InlineSpan::Italic("fast".to_string()),
                InlineSpan::Text(" ".to_string()),
                InlineSpan::Code("cargo test".to_string()),
                InlineSpan::Text(" runs.".to_string()),
            ]
        );
    }
}
