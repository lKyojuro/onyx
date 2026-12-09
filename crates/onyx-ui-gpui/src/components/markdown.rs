//! Rich formatted Markdown preview renderer with headings, blockquotes,
//! task/bullet/numbered lists, inline formatting, and syntax-highlighted code blocks.

use crate::components::syntax::{SyntaxKind, token_color, tokenize_line};
use crate::theme::{FONT_LG, FONT_MD, FONT_SM, FONT_XL, FONT_XS, OnyxTheme, RADIUS_MD, RADIUS_SM};
use gpui_kit::{FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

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
const MARKDOWN_CACHE_CAPACITY: usize = 8;

/// Cheap, syscall-free identity of the file a preview text was read from.
///
/// The preview pane renders once per frame and cannot afford to hash or compare
/// the whole text (or to call [`std::fs::metadata`]) on every render, so it
/// captures this identity once, when it loads a preview payload, and hands it to
/// the renderers. The caches below use it to recognise the file they already
/// hold and to skip the full-text comparison that dominated the old lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SourceIdentity<'a> {
    /// Path of the file the text was read from, when the preview knows one.
    pub path: Option<&'a Path>,
    /// Modification time of that file in Unix seconds (`FileEntry::modified`).
    ///
    /// `None` disables the identity fast path, so the caches fall back to
    /// comparing hash, byte length, and content.
    pub modified_secs: Option<i64>,
}

/// Counts the full source comparisons made by the content fallback of
/// [`get_or_parse_markdown`].
///
/// A [`SourceIdentity`] hit must never touch it; the tests assert exactly that,
/// which is how "a cache hit no longer compares the whole text" is proven.
static CONTENT_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

/// Returns how many full source comparisons the cache has made so far.
#[cfg(test)]
fn content_comparisons() -> usize {
    CONTENT_COMPARISONS.load(Ordering::Relaxed)
}

#[derive(Debug, Clone)]
enum CachedInlineSpan {
    Text(SharedString),
    Bold(SharedString),
    Italic(SharedString),
    Code(SharedString),
}

#[derive(Debug, Clone)]
enum CachedMarkdownBlock {
    Heading {
        level: u8,
        spans: Arc<Vec<CachedInlineSpan>>,
    },
    CodeBlock {
        lang: SharedString,
        lines: Arc<Vec<Vec<(SyntaxKind, SharedString)>>>,
    },
    Quote(Arc<Vec<CachedInlineSpan>>),
    ListItem {
        marker: SharedString,
        spans: Arc<Vec<CachedInlineSpan>>,
        checked: Option<bool>,
    },
    Rule,
    Paragraph(Arc<Vec<CachedInlineSpan>>),
}

struct CachedMarkdownDoc {
    path: Option<PathBuf>,
    modified_secs: Option<i64>,
    hash: u64,
    len: usize,
    source: Arc<str>,
    blocks: Arc<Vec<MarkdownBlock>>,
    rendered: Arc<Vec<CachedMarkdownBlock>>,
}

impl CachedMarkdownDoc {
    /// Returns `true` when `origin` still describes this document's source: same
    /// path, same byte length, same modification second.
    ///
    /// Decided without hashing or comparing the text, which is what makes a
    /// per-frame render cheap. The resolution is therefore that of the
    /// modification time: a rewrite that keeps both the byte length and the
    /// modification second looks unchanged here.
    fn matches_identity(&self, source: &str, origin: SourceIdentity<'_>) -> bool {
        let (Some(modified_secs), Some(cached_modified_secs)) =
            (origin.modified_secs, self.modified_secs)
        else {
            return false;
        };
        self.len == source.len()
            && self.path.as_deref() == origin.path
            && cached_modified_secs == modified_secs
    }

    /// Returns `true` when this document holds exactly `source`; the previous
    /// hash plus byte-length plus full-text comparison.
    fn matches_content(&self, source: &str, hash: u64) -> bool {
        CONTENT_COMPARISONS.fetch_add(1, Ordering::Relaxed);
        self.hash == hash && self.len == source.len() && self.source.as_ref() == source
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn cache_inline_spans(text: &str) -> Arc<Vec<CachedInlineSpan>> {
    let spans = parse_inline_spans(text)
        .into_iter()
        .map(|span| match span {
            InlineSpan::Text(s) => CachedInlineSpan::Text(SharedString::from(s)),
            InlineSpan::Bold(s) => CachedInlineSpan::Bold(SharedString::from(s)),
            InlineSpan::Italic(s) => CachedInlineSpan::Italic(SharedString::from(s)),
            InlineSpan::Code(s) => CachedInlineSpan::Code(SharedString::from(s)),
        })
        .collect();
    Arc::new(spans)
}

fn build_cached_blocks(blocks: &[MarkdownBlock]) -> Arc<Vec<CachedMarkdownBlock>> {
    let rendered = blocks
        .iter()
        .take(MAX_RENDERED_BLOCKS)
        .map(|block| match block {
            MarkdownBlock::Heading { level, text } => CachedMarkdownBlock::Heading {
                level: *level,
                spans: cache_inline_spans(text),
            },
            MarkdownBlock::CodeBlock { lang, lines } => {
                let syntax_lang = if lang.is_empty() {
                    "txt"
                } else {
                    lang.as_str()
                };
                let tokenized_lines = lines
                    .iter()
                    .take(120)
                    .map(|line| {
                        tokenize_line(line, syntax_lang)
                            .into_iter()
                            .map(|(kind, seg)| (kind, SharedString::from(seg.to_string())))
                            .collect()
                    })
                    .collect();
                CachedMarkdownBlock::CodeBlock {
                    lang: SharedString::from(lang.clone()),
                    lines: Arc::new(tokenized_lines),
                }
            }
            MarkdownBlock::Quote(text) => CachedMarkdownBlock::Quote(cache_inline_spans(text)),
            MarkdownBlock::ListItem {
                marker,
                text,
                checked,
            } => CachedMarkdownBlock::ListItem {
                marker: SharedString::from(marker.clone()),
                spans: cache_inline_spans(text),
                checked: *checked,
            },
            MarkdownBlock::Rule => CachedMarkdownBlock::Rule,
            MarkdownBlock::Paragraph(text) => {
                CachedMarkdownBlock::Paragraph(cache_inline_spans(text))
            }
        })
        .collect();
    Arc::new(rendered)
}

/// Returns the cached document accepted by `predicate`, moved to the most
/// recently used slot of the bounded cache.
fn take_cached(
    cache_lock: &Mutex<Vec<Arc<CachedMarkdownDoc>>>,
    predicate: impl Fn(&CachedMarkdownDoc) -> bool,
) -> Option<Arc<CachedMarkdownDoc>> {
    let mut cache = cache_lock.lock().unwrap_or_else(|e| e.into_inner());
    let idx = cache.iter().position(|entry| predicate(entry))?;
    if idx + 1 < cache.len() {
        let entry = cache.remove(idx);
        cache.push(Arc::clone(&entry));
        return Some(entry);
    }
    Some(Arc::clone(&cache[idx]))
}

fn get_or_parse_markdown(source: &str, origin: SourceIdentity<'_>) -> Arc<CachedMarkdownDoc> {
    static CACHE: OnceLock<Mutex<Vec<Arc<CachedMarkdownDoc>>>> = OnceLock::new();
    let cache_lock = CACHE.get_or_init(|| Mutex::new(Vec::new()));

    // Common case: the pane re-renders the file it already shows. Path, byte
    // length, and modification second identify it without hashing the text.
    if let Some(entry) = take_cached(cache_lock, |entry| entry.matches_identity(source, origin)) {
        return entry;
    }

    // Otherwise fall back to the previous hash + length + full-text comparison,
    // which still reuses a document when the same content arrives by another
    // route - see `CachedMarkdownDoc::matches_identity` for what the fast path
    // deliberately does not distinguish.
    let hash = fnv1a_64(source.as_bytes());
    if let Some(entry) = take_cached(cache_lock, |entry| entry.matches_content(source, hash)) {
        return entry;
    }

    let blocks = Arc::new(parse_markdown(source));
    let rendered = build_cached_blocks(&blocks);
    let doc = Arc::new(CachedMarkdownDoc {
        path: origin.path.map(Path::to_path_buf),
        modified_secs: origin.modified_secs,
        hash,
        len: source.len(),
        source: Arc::from(source),
        blocks,
        rendered,
    });

    let mut cache = cache_lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache
        .iter()
        .find(|entry| entry.matches_identity(source, origin) || entry.matches_content(source, hash))
    {
        return Arc::clone(existing);
    }
    if cache.len() >= MARKDOWN_CACHE_CAPACITY {
        cache.remove(0);
    }
    cache.push(Arc::clone(&doc));
    doc
}

/// Parses Markdown text into structured blocks, reusing a bounded thread-safe
/// cache that is keyed on [`SourceIdentity`] first and on content hash and byte
/// length second across repeated calls.
#[cfg(test)]
#[must_use]
fn parse_markdown_cached(source: &str) -> Arc<Vec<MarkdownBlock>> {
    Arc::clone(&get_or_parse_markdown(source, SourceIdentity::default()).blocks)
}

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

fn render_cached_inline_row(
    spans: &[CachedInlineSpan],
    size: gpui_kit::Pixels,
    base_weight: FontWeight,
    base_color: gpui_kit::Hsla,
    theme: OnyxTheme,
) -> impl IntoElement {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .gap(px(0.0));
    for span in spans {
        match span {
            CachedInlineSpan::Text(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(base_weight)
                        .text_color(base_color)
                        .child(s.clone()),
                );
            }
            CachedInlineSpan::Bold(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.text_primary())
                        .child(s.clone()),
                );
            }
            CachedInlineSpan::Italic(s) => {
                row = row.child(
                    div()
                        .text_size(size)
                        .font_weight(base_weight)
                        .italic()
                        .text_color(base_color)
                        .child(s.clone()),
                );
            }
            CachedInlineSpan::Code(s) => {
                row = row.child(
                    div()
                        .px(px(4.0))
                        .mx(px(1.5))
                        .rounded(px(3.0))
                        .bg(theme.bg_badge())
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .text_color(theme.accent_bright())
                        .child(s.clone()),
                );
            }
        }
    }
    row
}

/// Renders formatted Markdown blocks with headings, syntax-highlighted code fences,
/// blockquotes, task/bullet lists, and inline code spans.
///
/// `origin` identifies the file `source` was read from; it is captured once by
/// the caller so a re-render can reuse the parsed document without comparing
/// the full Markdown text.
pub fn render_markdown_document(
    source: &str,
    origin: SourceIdentity<'_>,
    theme: OnyxTheme,
) -> impl IntoElement {
    let cached = get_or_parse_markdown(source, origin);
    let mut doc = div().flex().flex_col().w_full().gap(px(8.0));

    if cached.blocks.is_empty() {
        return doc.child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child("(Empty Markdown document)"),
        );
    }

    for block in cached.rendered.iter() {
        match block {
            CachedMarkdownBlock::Heading { level, spans } => {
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
                    .child(render_cached_inline_row(
                        spans,
                        size,
                        FontWeight::BOLD,
                        theme.text_primary(),
                        theme,
                    ));
                if *level <= 2 {
                    heading = heading.child(div().w_full().h(px(1.0)).bg(theme.border_subtle()));
                }
                doc = doc.child(heading);
            }
            CachedMarkdownBlock::CodeBlock { lang, lines } => {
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

                for tokens in lines.iter() {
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
                                    .text_color(token_color(*kind, theme))
                                    .child(seg.clone()),
                            );
                        }
                    }
                    code_box = code_box.child(line_row);
                }
                doc = doc.child(code_box);
            }
            CachedMarkdownBlock::Quote(spans) => {
                doc = doc.child(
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
                            render_cached_inline_row(
                                spans,
                                FONT_SM,
                                FontWeight::NORMAL,
                                theme.text_secondary(),
                                theme,
                            ),
                        )),
                );
            }
            CachedMarkdownBlock::ListItem {
                marker,
                spans,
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
                                .child(marker.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(render_cached_inline_row(
                                    spans,
                                    FONT_SM,
                                    FontWeight::NORMAL,
                                    theme.text_primary(),
                                    theme,
                                )),
                        ),
                );
            }
            CachedMarkdownBlock::Rule => {
                doc = doc.child(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .my(px(4.0))
                        .rounded(RADIUS_MD)
                        .bg(theme.border_subtle()),
                );
            }
            CachedMarkdownBlock::Paragraph(spans) => {
                doc = doc.child(render_cached_inline_row(
                    spans,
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
    use std::sync::MutexGuard;
    use std::time::{Duration, UNIX_EPOCH};

    /// Serialises the tests that share the process-wide document cache.
    ///
    /// Cargo runs tests of one binary concurrently, so a test that counts full
    /// source comparisons has to exclude the cache traffic of the others.
    fn cache_test_guard() -> MutexGuard<'static, ()> {
        static GUARD: Mutex<()> = Mutex::new(());
        GUARD.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Modification second of `path`, read the way the preview pane's
    /// `FileEntry` reports it.
    fn modified_secs(path: &Path) -> Option<i64> {
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
    }

    /// Rewrites `path` with `content` and pins its modification time to `secs`
    /// seconds after the Unix epoch, so a length-preserving rewrite still shows
    /// up as a different file version.
    fn write_with_mtime(path: &Path, content: &str, secs: u64) {
        if std::fs::write(path, content).is_err() {
            panic!("write {}", path.display());
        }
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
            panic!("reopen {} to stamp its modification time", path.display());
        };
        if file
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .is_err()
        {
            panic!("set modification time of {}", path.display());
        }
    }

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

    #[test]
    fn parse_markdown_cached_hits_cache_and_matches_parse_markdown() {
        let _guard = cache_test_guard();
        let src = "# Cached Heading\n\nParagraph with **bold** and `inline`.\n\n```rust\nlet v = 42;\n```\n";
        let expected = parse_markdown(src);
        let first = parse_markdown_cached(src);
        let second = parse_markdown_cached(src);

        assert_eq!(*first, expected);
        assert!(Arc::ptr_eq(&first, &second));

        let other = parse_markdown_cached("# Different Heading\n\nNew content.\n");
        assert!(!Arc::ptr_eq(&first, &other));
        assert_ne!(*first, *other);
    }

    #[test]
    fn parse_markdown_cached_evicts_cleanly_above_capacity() {
        let _guard = cache_test_guard();
        let docs: Vec<String> = (0..(MARKDOWN_CACHE_CAPACITY + 4))
            .map(|i| format!("# Doc {i}\n\nBody line {i}.\n"))
            .collect();

        for doc in &docs {
            let parsed = parse_markdown_cached(doc);
            assert_eq!(*parsed, parse_markdown(doc));
        }

        let latest = &docs[docs.len() - 1];
        let a = parse_markdown_cached(latest);
        let b = parse_markdown_cached(latest);
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn markdown_cache_identity_hit_skips_the_full_source_comparison() {
        let _guard = cache_test_guard();
        let src = "# Note\n\nBody tezt.\n";
        let origin = SourceIdentity {
            path: Some(Path::new("C:\\docs\\note.md")),
            modified_secs: Some(1_700_000_000),
        };

        let first = get_or_parse_markdown(src, origin);
        let comparisons_before = content_comparisons();
        let second = get_or_parse_markdown(src, origin);

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            content_comparisons(),
            comparisons_before,
            "an unchanged file must hit on its identity, without comparing the Markdown source"
        );

        // A touched file loses that identity, so the hash + length + text
        // fallback compares the source again - and still reuses the document,
        // because the content is equal.
        let touched = SourceIdentity {
            path: Some(Path::new("C:\\docs\\note.md")),
            modified_secs: Some(1_700_000_042),
        };
        let retouched = get_or_parse_markdown(src, touched);
        assert!(Arc::ptr_eq(&first, &retouched));
        assert!(
            content_comparisons() > comparisons_before,
            "a new modification second must go through the fallback comparison"
        );

        // A rewrite that keeps the byte length but changes the content has to be
        // invalidated, not served from the stale document.
        let changed = "# Note\n\nBody text.\n";
        assert_eq!(changed.len(), src.len());
        let rewritten = get_or_parse_markdown(changed, touched);
        assert!(!Arc::ptr_eq(&first, &rewritten));
        assert_eq!(*rewritten.blocks, parse_markdown(changed));
    }

    #[test]
    fn markdown_cache_invalidates_a_length_preserving_rewrite_by_modification_time() {
        let _guard = cache_test_guard();
        let Ok(dir) = tempfile::tempdir() else {
            panic!("temporary directory for the Markdown cache test");
        };
        let path = dir.path().join("note.md");
        let original = "# Note\n\nBody text.\n";
        let rewritten = "# Note\n\nBody tezt.\n";
        assert_eq!(rewritten.len(), original.len());

        write_with_mtime(&path, original, 1_700_000_000);
        let first_stamp = modified_secs(&path);
        assert_eq!(first_stamp, Some(1_700_000_000));
        let first = get_or_parse_markdown(
            original,
            SourceIdentity {
                path: Some(&path),
                modified_secs: first_stamp,
            },
        );

        write_with_mtime(&path, rewritten, 1_700_000_042);
        let second_stamp = modified_secs(&path);
        assert_ne!(second_stamp, first_stamp);
        let second = get_or_parse_markdown(
            rewritten,
            SourceIdentity {
                path: Some(&path),
                modified_secs: second_stamp,
            },
        );

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(*second.blocks, parse_markdown(rewritten));
    }
}
