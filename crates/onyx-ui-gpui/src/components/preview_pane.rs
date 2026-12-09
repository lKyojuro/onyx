//! Docked Preview Pane and Quick Look Modal matching `preview_pane.slint`.
//!
//! Renders Text/Code previews, BGRA `RenderImage` image previews, Directory summaries,
//! Binary/Document metadata with hex headers, Loading/Error states, and key-value details.

use crate::components::a11y;
use crate::components::markdown::{self, SourceIdentity};
use crate::components::syntax::{SyntaxKind, token_color, tokenize_line};
use crate::components::tooltip::with_tooltip;
use crate::components::{FluentButtonProps, fluent_button, fluent_chip};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph, rgba_pixels_to_render_image};
use crate::theme::{
    FONT_MD, FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM, RADIUS_XL,
};
use gpui_kit::{
    AnyElement, Context, FocusHandle, FontWeight, ImageSource, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, RenderImage, Role, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, deferred, div, img, prelude::FluentBuilder,
    px, relative, rgb, rgba,
};
use onyx_core::{FileEntry, format_bytes, format_timestamp, normalize_display_path};
use onyx_preview::PreviewContent;
use onyx_windows::format_media_time;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const MAX_HIGHLIGHTED_LINES: usize = 400;
const CODE_CACHE_CAPACITY: usize = 8;

struct CachedCodePreview {
    path: Option<PathBuf>,
    language: String,
    modified_secs: Option<i64>,
    text_hash: u64,
    text_len: usize,
    text: Arc<str>,
    total_lines: usize,
    lines: Arc<Vec<Vec<(SyntaxKind, SharedString)>>>,
}

/// Counts the full text comparisons made by the content fallback of
/// [`cached_code_preview`].
///
/// A [`SourceIdentity`] hit must never touch it; the tests assert exactly that,
/// which is how "a cache hit no longer compares the whole preview text" is
/// proven.
static CONTENT_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

/// Returns how many full text comparisons the code preview cache has made.
#[cfg(test)]
fn content_comparisons() -> usize {
    CONTENT_COMPARISONS.load(Ordering::Relaxed)
}

impl CachedCodePreview {
    /// Returns `true` when `origin` still describes this entry's source: same
    /// path, same byte length, same modification second.
    ///
    /// Decided without hashing or comparing the text, which is what makes a
    /// per-frame render cheap. The resolution is therefore that of the
    /// modification time: a rewrite that keeps both the byte length and the
    /// modification second looks unchanged here.
    fn matches_identity(&self, language: &str, text: &str, origin: SourceIdentity<'_>) -> bool {
        let (Some(modified_secs), Some(cached_modified_secs)) =
            (origin.modified_secs, self.modified_secs)
        else {
            return false;
        };
        self.text_len == text.len()
            && self.language == language
            && self.path.as_deref() == origin.path
            && cached_modified_secs == modified_secs
    }

    /// Returns `true` when this entry holds exactly `text`; the previous hash
    /// plus byte-length plus full-text comparison.
    fn matches_content(
        &self,
        language: &str,
        text: &str,
        hash: u64,
        origin: SourceIdentity<'_>,
    ) -> bool {
        CONTENT_COMPARISONS.fetch_add(1, Ordering::Relaxed);
        self.text_hash == hash
            && self.text_len == text.len()
            && self.language == language
            && self.path.as_deref() == origin.path
            && self.text.as_ref() == text
    }
}

/// Returns the cached entry accepted by `predicate`, moved to the most recently
/// used slot of the bounded cache.
fn take_cached(
    cache_lock: &Mutex<Vec<Arc<CachedCodePreview>>>,
    predicate: impl Fn(&CachedCodePreview) -> bool,
) -> Option<Arc<CachedCodePreview>> {
    let mut cache = cache_lock.lock().unwrap_or_else(|e| e.into_inner());
    let idx = cache.iter().position(|entry| predicate(entry))?;
    if idx + 1 < cache.len() {
        let entry = cache.remove(idx);
        cache.push(Arc::clone(&entry));
        return Some(entry);
    }
    Some(Arc::clone(&cache[idx]))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Returns the highlighted code preview for `text`, reusing a bounded cache.
///
/// The lookup is keyed on the cheap [`SourceIdentity`] of the file first (path,
/// byte length, modification second), so a per-frame render of an unchanged file
/// neither hashes nor compares the previewed text. When the identity does not
/// match - no modification time, a different file, or a file that was written
/// again - the previous hash plus length plus full-text comparison still applies,
/// so equal content is never tokenised twice.
///
/// The identity is only as fine as the modification seconds the pane holds, so a
/// rewrite that keeps both the byte length and that second is treated as
/// unchanged. Every other change, including an equal-length rewrite, misses the
/// identity and is validated by the comparison.
fn cached_code_preview(
    language: &str,
    text: &str,
    origin: SourceIdentity<'_>,
) -> Arc<CachedCodePreview> {
    static CACHE: OnceLock<Mutex<Vec<Arc<CachedCodePreview>>>> = OnceLock::new();
    let cache_lock = CACHE.get_or_init(|| Mutex::new(Vec::new()));

    // Common case: the pane re-renders the file it already shows.
    if let Some(entry) = take_cached(cache_lock, |entry| {
        entry.matches_identity(language, text, origin)
    }) {
        return entry;
    }

    // Otherwise fall back to the previous hash + length + full-text comparison,
    // which still reuses an entry when the same content arrives by another route.
    let text_hash = fnv1a_64(text.as_bytes());
    if let Some(entry) = take_cached(cache_lock, |entry| {
        entry.matches_content(language, text, text_hash, origin)
    }) {
        return entry;
    }

    let mut total_lines = 0usize;
    let mut lines = Vec::new();
    for line in text.lines() {
        total_lines += 1;
        if lines.len() < MAX_HIGHLIGHTED_LINES {
            let tokens = tokenize_line(line, language)
                .into_iter()
                .map(|(kind, seg)| (kind, SharedString::from(seg.to_string())))
                .collect();
            lines.push(tokens);
        }
    }

    let entry = Arc::new(CachedCodePreview {
        path: origin.path.map(Path::to_path_buf),
        language: language.to_string(),
        modified_secs: origin.modified_secs,
        text_hash,
        text_len: text.len(),
        text: Arc::from(text),
        total_lines,
        lines: Arc::new(lines),
    });

    let mut cache = cache_lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.iter().find(|item| {
        item.matches_identity(language, text, origin)
            || item.matches_content(language, text, text_hash, origin)
    }) {
        return Arc::clone(existing);
    }
    if cache.len() >= CODE_CACHE_CAPACITY {
        cache.remove(0);
    }
    cache.push(Arc::clone(&entry));
    entry
}

/// Active visual state of the Preview Pane / Quick Look modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewKind {
    #[default]
    None,
    Loading,
    Image,
    Document,
    Video,
    Audio,
    Text,
    Directory,
    Binary,
    Error,
}

/// Preview payload prepared on a background worker so BGRA image conversion
/// never blocks the GPUI UI thread.
pub enum DecodedPreview {
    /// Text, Directory, Document, Binary, or Unavailable content.
    Content(PreviewContent),
    /// Image content already converted to BGRA `RenderImage` on a worker thread.
    Image {
        original_width: u32,
        original_height: u32,
        render_image: Option<Arc<RenderImage>>,
        format: String,
    },
    /// Video or audio preview with optional poster/album art and native Shell metadata.
    Media {
        is_video: bool,
        kind_label: String,
        render_image: Option<Arc<RenderImage>>,
        duration: Option<String>,
        media_title: Option<String>,
        summary: String,
        metadata_fields: Vec<(String, String)>,
    },
    /// Document, PDF, Office, SVG, or RAW preview rendered via native Windows Shell handler.
    Document {
        kind_label: String,
        render_image: Option<Arc<RenderImage>>,
        summary_fields: Vec<(String, String)>,
    },
}

impl std::fmt::Debug for DecodedPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Content(content) => f.debug_tuple("Content").field(content).finish(),
            Self::Image {
                original_width,
                original_height,
                render_image,
                format,
            } => f
                .debug_struct("Image")
                .field("original_width", original_width)
                .field("original_height", original_height)
                .field("has_render_image", &render_image.is_some())
                .field("format", format)
                .finish(),
            Self::Media {
                is_video,
                kind_label,
                render_image,
                duration,
                media_title,
                summary,
                metadata_fields,
            } => f
                .debug_struct("Media")
                .field("is_video", is_video)
                .field("kind_label", kind_label)
                .field("has_render_image", &render_image.is_some())
                .field("duration", duration)
                .field("media_title", media_title)
                .field("summary", summary)
                .field("metadata_len", &metadata_fields.len())
                .finish(),
            Self::Document {
                kind_label,
                render_image,
                summary_fields,
            } => f
                .debug_struct("Document")
                .field("kind_label", kind_label)
                .field("has_render_image", &render_image.is_some())
                .field("summary_fields_len", &summary_fields.len())
                .finish(),
        }
    }
}

impl DecodedPreview {
    /// Converts a [`PreviewContent`] into a [`DecodedPreview`], performing RGBA->BGRA
    /// conversion eagerly on the calling (background) thread.
    #[must_use]
    pub fn from_content(content: PreviewContent) -> Self {
        match content {
            PreviewContent::Image {
                width,
                height,
                original_width,
                original_height,
                rgba,
                format,
            } => Self::Image {
                original_width,
                original_height,
                render_image: rgba_pixels_to_render_image(width, height, &rgba),
                format,
            },
            other => Self::Content(other),
        }
    }
}

/// Current preview state displayed by both the docked Preview Pane and Quick Look modal.
#[derive(Default)]
pub struct PreviewState {
    pub path: Option<PathBuf>,
    /// Modification time in Unix seconds of the file `text` was read from.
    ///
    /// Taken from the selected [`FileEntry`] when the preview is reset, so the
    /// per-frame preview caches can recognise an unchanged file without a file
    /// system call and without comparing the previewed text.
    pub content_modified: Option<i64>,
    pub title: String,
    pub subtitle: String,
    pub kind: PreviewKind,
    pub language: String,
    pub truncated: bool,
    pub text: String,
    pub summary: String,
    pub error: String,
    pub image: Option<Arc<RenderImage>>,
    pub media_duration: Option<String>,
    pub media_title: Option<String>,
    pub media_active: bool,
    pub media_playing: bool,
    pub media_position_secs: f64,
    pub media_duration_secs: f64,
    pub media_muted: bool,
    pub media_error: Option<String>,
    pub video_frame: Option<Arc<RenderImage>>,
    pub metadata: Vec<(String, String)>,
}

impl std::fmt::Debug for PreviewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewState")
            .field("path", &self.path)
            .field("title", &self.title)
            .field("kind", &self.kind)
            .field("has_image", &self.image.is_some())
            .field("metadata_len", &self.metadata.len())
            .finish()
    }
}

impl PreviewState {
    /// Cheap identity of the file `text` was read from, for the preview caches.
    ///
    /// Both values are already in memory - the path was set when the entry was
    /// selected and the modification second comes from that selection's
    /// [`FileEntry`] - so this performs no file system call and is safe to call
    /// on every render.
    #[must_use]
    pub fn source_identity(&self) -> SourceIdentity<'_> {
        SourceIdentity {
            path: self.path.as_deref(),
            modified_secs: self.content_modified,
        }
    }

    /// Clears active inline media playback fields without disturbing metadata.
    pub fn reset_playback(&mut self) {
        self.media_active = false;
        self.media_playing = false;
        self.media_position_secs = 0.0;
        self.media_duration_secs = 0.0;
        self.media_muted = false;
        self.media_error = None;
        self.video_frame = None;
    }

    /// Resets the preview state for a newly selected entry (or clears it when `None`).
    pub fn reset_for_entry(&mut self, entry: Option<&FileEntry>) {
        self.language.clear();
        self.truncated = false;
        self.text.clear();
        self.summary.clear();
        self.error.clear();
        self.image = None;
        self.media_duration = None;
        self.media_title = None;
        self.reset_playback();
        self.metadata.clear();

        let Some(entry) = entry else {
            self.path = None;
            self.content_modified = None;
            self.title.clear();
            self.subtitle.clear();
            self.kind = PreviewKind::None;
            return;
        };

        self.path = Some(entry.path.clone());
        self.content_modified = entry.modified;
        self.title = entry.name.clone();
        self.subtitle = if entry.is_dir() {
            "Folder".to_string()
        } else {
            format_bytes(entry.size)
        };
        self.kind = PreviewKind::Loading;

        self.metadata.push(("Name".to_string(), entry.name.clone()));
        if !entry.type_label.is_empty() {
            self.metadata
                .push(("Type".to_string(), entry.type_label.clone()));
        }
        if !entry.is_dir() {
            self.metadata
                .push(("Size".to_string(), format_bytes(entry.size)));
        }
        let modified = format_timestamp(entry.modified);
        if !modified.is_empty() {
            self.metadata.push(("Modified".to_string(), modified));
        }
        self.metadata
            .push(("Path".to_string(), normalize_display_path(&entry.path)));
    }

    /// Applies decoded preview output from `PreviewEngine`.
    pub fn apply_decoded(&mut self, decoded: DecodedPreview) {
        match decoded {
            DecodedPreview::Image {
                original_width,
                original_height,
                render_image,
                format,
            } => {
                self.kind = PreviewKind::Image;
                self.image = render_image;
                self.language = format.clone();
                self.metadata.push(("Format".to_string(), format));
                self.metadata.push((
                    "Dimensions".to_string(),
                    format!("{original_width} × {original_height}"),
                ));
            }
            DecodedPreview::Media {
                is_video,
                kind_label,
                render_image,
                duration,
                media_title,
                summary,
                metadata_fields,
            } => {
                self.kind = if is_video {
                    PreviewKind::Video
                } else {
                    PreviewKind::Audio
                };
                self.image = render_image;
                self.language = kind_label;
                self.media_duration = duration;
                self.media_title = media_title;
                self.summary = summary;
                for (k, v) in metadata_fields {
                    if !self.metadata.iter().any(|(ek, _)| ek == &k) {
                        self.metadata.push((k, v));
                    }
                }
            }
            DecodedPreview::Document {
                kind_label,
                render_image,
                summary_fields,
            } => {
                self.kind = PreviewKind::Document;
                self.image = render_image;
                self.language = kind_label.clone();
                self.summary = kind_label.clone();
                if !kind_label.is_empty() && !self.metadata.iter().any(|(k, _)| k == "Kind") {
                    self.metadata.push(("Kind".to_string(), kind_label));
                }
                for (k, v) in summary_fields {
                    if !self.metadata.iter().any(|(ek, _)| ek == &k) {
                        self.metadata.push((k, v));
                    }
                }
            }
            DecodedPreview::Content(content) => match content {
                PreviewContent::Text {
                    text,
                    language,
                    line_count,
                    truncated,
                } => {
                    self.kind = PreviewKind::Text;
                    self.text = text;
                    self.language = language.clone();
                    self.truncated = truncated;
                    self.metadata.push(("Language".to_string(), language));
                    self.metadata
                        .push(("Lines".to_string(), line_count.to_string()));
                }
                PreviewContent::Image {
                    width,
                    height,
                    original_width,
                    original_height,
                    rgba,
                    format,
                } => {
                    self.kind = PreviewKind::Image;
                    self.image = rgba_pixels_to_render_image(width, height, &rgba);
                    self.language = format.clone();
                    self.metadata.push(("Format".to_string(), format));
                    self.metadata.push((
                        "Dimensions".to_string(),
                        format!("{original_width} × {original_height}"),
                    ));
                }
                PreviewContent::DocumentMetadata {
                    kind,
                    summary_fields,
                } => {
                    self.kind = PreviewKind::Binary;
                    self.summary = kind.clone();
                    self.metadata.push(("Kind".to_string(), kind));
                    for (k, v) in summary_fields {
                        self.metadata.push((k, v));
                    }
                }
                PreviewContent::DirectorySummary {
                    item_count,
                    dir_count,
                    file_count,
                    immediate_size_bytes,
                    truncated,
                } => {
                    let suffix = if truncated { "+" } else { "" };
                    self.kind = PreviewKind::Directory;
                    self.summary = format!(
                        "{item_count}{suffix} items ({dir_count} folders, {file_count} files)"
                    );
                    self.metadata
                        .push(("Items".to_string(), format!("{item_count}{suffix}")));
                    self.metadata
                        .push(("Folders".to_string(), dir_count.to_string()));
                    self.metadata
                        .push(("Files".to_string(), file_count.to_string()));
                    self.metadata.push((
                        "Immediate Size".to_string(),
                        format_bytes(immediate_size_bytes),
                    ));
                }
                PreviewContent::BinaryMetadata {
                    mime_guess,
                    size_bytes,
                    hex_header,
                } => {
                    self.kind = PreviewKind::Binary;
                    self.summary = format!("{mime_guess} ({})", format_bytes(size_bytes));
                    self.text = hex_header;
                    self.metadata.push(("MIME".to_string(), mime_guess));
                    self.metadata
                        .push(("Size".to_string(), format_bytes(size_bytes)));
                }
                PreviewContent::Unavailable { reason } => {
                    self.kind = PreviewKind::Error;
                    self.error = reason;
                }
            },
        }
    }

    /// Transitions the preview into the Error state.
    pub fn apply_error(&mut self, error: String) {
        self.kind = PreviewKind::Error;
        self.error = error;
        self.image = None;
    }
}

/// Renders the docked Preview Pane when enabled at the given logical width.
pub fn render_preview_pane(
    view: &OnyxExplorer,
    width: f32,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    if !view.preview_visible {
        return None;
    }
    let theme = view.theme;

    let mut outer = div()
        .id("onyx-preview-pane")
        .role(Role::Complementary)
        .aria_label("Preview pane")
        .flex()
        .flex_col()
        .w(px(width))
        .flex_shrink_0()
        .h_full()
        .bg(theme.bg_sidebar_fill())
        .overflow_hidden();

    if theme.is_celestial() {
        outer = outer
            .rounded(px(10.0))
            .border_1()
            .border_color(theme.border_subtle());
    }

    Some(outer.child(render_preview_surface(
        &view.preview,
        false,
        view.markdown_raw,
        theme,
        None,
        None,
        cx,
    )))
}

/// Renders the centered Quick Look modal overlay (`Space` shortcut) when open.
pub fn render_quick_look_modal(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    if !view.quick_look_open {
        return None;
    }
    let theme = view.theme;
    let anim_p = view.ui_anim.modal_progress(std::time::Instant::now());
    let settle_mt = px((1.0 - anim_p) * 10.0);
    // Tab order inside Quick Look: open the entry (only present when there is
    // something to open), then close the overlay.
    let ring = &view.modals.quick_look;
    ring.begin();
    let open_focus = (view.preview.kind != PreviewKind::None).then(|| ring.slot());
    let close_focus = ring.slot();
    let card_label = if view.preview.title.is_empty() {
        "Quick Look".to_string()
    } else {
        format!("Quick Look, {}", view.preview.title)
    };

    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let modal_card = div()
        .id("quick-look-card")
        .role(Role::Dialog)
        .aria_label(card_label)
        .aria_description("Arrows navigate, Enter opens, Space or Escape closes")
        .relative()
        .flex()
        .flex_col()
        .w(px(760.0))
        .max_w(relative(0.88))
        .h(px(580.0))
        .max_h(relative(0.84))
        .mt(settle_mt)
        .opacity(0.18 + 0.82 * anim_p)
        .rounded(RADIUS_XL)
        .border_1()
        .border_color(if calm_dark {
            theme.glass_pill_border()
        } else {
            theme.border_strong()
        })
        .bg(theme.bg_elevated())
        .shadow_lg()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        // Subtle specular top edge (signature luminous gradient on Celestial themes)
        .child(if theme.is_celestial() {
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(2.0))
                .bg(theme.accent_bar_horizontal())
        } else {
            div()
                .absolute()
                .top(px(1.0))
                .left(px(10.0))
                .right(px(10.0))
                .h(px(1.0))
                .bg(theme.border_specular())
        })
        .child(render_preview_surface(
            &view.preview,
            true,
            view.markdown_raw,
            theme,
            open_focus.as_ref(),
            Some(&close_focus),
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(26.0))
                .flex_shrink_0()
                .px(px(12.0))
                .bg(theme.bg_chrome())
                .border_t_1()
                .border_color(theme.border_subtle())
                .text_size(px(11.0))
                .text_color(theme.text_muted())
                .child("Arrows: Navigate   •   Enter: Open   •   Space / Esc: Close"),
        );

    Some(
        deferred(
            div()
                .id("quick-look-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.bg_backdrop())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.close_quick_look(window, cx);
                    }),
                )
                .child(modal_card),
        )
        .with_priority(30),
    )
}

fn render_preview_surface(
    preview: &PreviewState,
    is_quick_look: bool,
    markdown_raw: bool,
    theme: OnyxTheme,
    open_focus: Option<&FocusHandle>,
    close_focus: Option<&FocusHandle>,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let title = if !preview.title.is_empty() {
        preview.title.clone()
    } else if is_quick_look {
        "Quick Look".to_string()
    } else {
        "Preview".to_string()
    };

    let mut header_left = div()
        .flex()
        .flex_col()
        .justify_center()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(2.0))
        .child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_MD)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(title),
        );

    if !preview.subtitle.is_empty() {
        header_left = header_left.child(
            div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(preview.subtitle.clone()),
        );
    }

    let mut header = div()
        .id(if is_quick_look {
            "ql-preview-header"
        } else {
            "preview-header"
        })
        .role(Role::Group)
        .aria_label(preview.title.clone())
        .aria_description(preview.subtitle.clone())
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(44.0))
        .flex_shrink_0()
        .pl(px(14.0))
        .pr(px(10.0))
        .gap(px(8.0))
        .bg(theme.bg_surface_alt())
        .border_b_1()
        .border_color(theme.border_subtle())
        .child(header_left);

    let is_markdown =
        preview.kind == PreviewKind::Text && preview.language.eq_ignore_ascii_case("markdown");

    if is_markdown {
        header = header.child(with_tooltip(
            fluent_chip(
                if is_quick_look {
                    "ql-md-toggle".into()
                } else {
                    "preview-md-toggle".into()
                },
                if markdown_raw { "Raw" } else { "Rendered" },
                !markdown_raw,
                true,
                theme,
                Some(Box::new(cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_markdown_raw(cx);
                }))),
            )
            .aria_label(if markdown_raw {
                "Show rendered Markdown preview"
            } else {
                "Show raw Markdown source"
            }),
            if markdown_raw {
                "Switch to formatted Markdown view"
            } else {
                "Switch to raw Markdown source"
            },
            None,
            theme,
        ));
    }

    if !preview.language.is_empty() {
        header = header.child(fluent_chip(
            if is_quick_look {
                "ql-lang-chip".into()
            } else {
                "preview-lang-chip".into()
            },
            &preview.language,
            true,
            false,
            theme,
            None,
        ));
    }

    if is_quick_look && preview.kind != PreviewKind::None {
        header = header.child(with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "ql-open-btn".into(),
                    glyph: None,
                    label: Some("Open"),
                    active: true,
                    enabled: true,
                    compact: true,
                    min_width: px(52.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.open_selected_from_quick_look(window, cx);
                }),
            )
            .aria_label("Open the selected item")
            .aria_keyshortcuts("Enter")
            .when_some(open_focus, |button, focus| {
                button
                    .track_focus(focus)
                    .focus_visible(|style| a11y::focus_ring_style(theme, style))
            }),
            "Open in default app",
            Some("Enter"),
            theme,
        ));
    }

    header = header.child(with_tooltip(
        fluent_button(
            FluentButtonProps {
                id: if is_quick_look {
                    "ql-close-btn".into()
                } else {
                    "preview-close-btn".into()
                },
                glyph: Some(OnyxGlyph::Close),
                label: None,
                active: false,
                enabled: true,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(move |explorer, _, window, cx| {
                if is_quick_look {
                    explorer.close_quick_look(window, cx);
                } else {
                    explorer.close_preview_pane(cx);
                }
            }),
        )
        .aria_label(if is_quick_look {
            "Close Quick Look"
        } else {
            "Close the preview pane"
        })
        .when_some(close_focus, |button, focus| {
            button
                .track_focus(focus)
                .focus_visible(|style| a11y::focus_ring_style(theme, style))
        }),
        if is_quick_look {
            "Close Quick Look"
        } else {
            "Close preview pane"
        },
        if is_quick_look { Some("Esc") } else { None },
        theme,
    ));

    let body: AnyElement = match preview.kind {
        PreviewKind::None => div()
            .id("preview-empty")
            .role(Role::Status)
            .aria_label("No preview available")
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .gap(px(8.0))
            .child(render_glyph(
                OnyxGlyph::PanelRight,
                px(30.0),
                theme.text_muted(),
            ))
            .child(
                div()
                    .text_size(FONT_MD)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary())
                    .text_center()
                    .child("No preview available"),
            )
            .child(
                div()
                    .text_size(FONT_XS)
                    .text_color(theme.text_muted())
                    .text_center()
                    .child("Select a file or press Space for Quick Look."),
            )
            .into_any_element(),

        PreviewKind::Loading => div()
            .id("preview-loading")
            .role(Role::Status)
            .aria_label("Loading preview")
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(render_glyph(
                OnyxGlyph::Refresh,
                px(24.0),
                theme.accent_bright(),
            ))
            .child(
                div()
                    .text_size(FONT_SM)
                    .text_color(theme.text_secondary())
                    .child("Loading preview..."),
            )
            .into_any_element(),

        PreviewKind::Error => div()
            .id("preview-error")
            .role(Role::Alert)
            .aria_label("Preview failed")
            .aria_description(preview.error.clone())
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(420.0))
                    .p(px(12.0))
                    .gap(px(4.0))
                    .rounded(RADIUS_MD)
                    .border_1()
                    .border_color(theme.danger())
                    .bg(theme.danger_bg())
                    .child(
                        div()
                            .text_size(FONT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.danger())
                            .child("Preview failed"),
                    )
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(theme.text_primary())
                            .child(preview.error.clone()),
                    ),
            )
            .into_any_element(),

        PreviewKind::Document => {
            let preview_surface = if let Some(render_img) = preview.image.clone() {
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .items_center()
                    .justify_center()
                    .p(px(8.0))
                    .rounded(RADIUS_MD)
                    .border_1()
                    .border_color(theme.border_subtle())
                    .bg(theme.bg_code())
                    .overflow_hidden()
                    .child(
                        img(ImageSource::Render(render_img))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .p(px(16.0))
                    .rounded(RADIUS_MD)
                    .border_1()
                    .border_color(theme.border_subtle())
                    .bg(theme.bg_code())
                    .child(render_glyph(OnyxGlyph::File, px(44.0), theme.file_tint()))
                    .child(
                        div()
                            .text_size(FONT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary())
                            .child(preview.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(theme.text_muted())
                            .child("Visual preview unavailable — open in default app"),
                    )
                    .into_any_element()
            };

            let open_btn_id = if is_quick_look {
                "ql-open-doc"
            } else {
                "preview-open-doc"
            };
            let caption_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child(if preview.summary.is_empty() {
                            "Document Preview".to_string()
                        } else {
                            preview.summary.clone()
                        }),
                )
                .child(fluent_button(
                    FluentButtonProps {
                        id: open_btn_id.into(),
                        glyph: None,
                        label: Some("Open"),
                        active: false,
                        enabled: true,
                        compact: true,
                        min_width: px(54.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.open_preview_in_default_app(cx)),
                ));

            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .p(px(12.0))
                .gap(px(8.0))
                .child(preview_surface)
                .child(caption_row)
                .into_any_element()
        }

        PreviewKind::Image => {
            let content = if let Some(render_img) = preview.image.clone() {
                img(ImageSource::Render(render_img))
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size_full()
                    .text_size(FONT_SM)
                    .text_color(theme.text_muted())
                    .child("Unable to render image")
                    .into_any_element()
            };

            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .p(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h(px(0.0))
                        .items_center()
                        .justify_center()
                        .p(px(8.0))
                        .rounded(RADIUS_MD)
                        .border_1()
                        .border_color(theme.border_subtle())
                        .bg(theme.bg_code())
                        .overflow_hidden()
                        .child(content),
                )
                .into_any_element()
        }

        PreviewKind::Text => {
            let mut container = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .p(px(12.0))
                .gap(px(8.0));

            if preview.truncated {
                container = container.child(
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .h(px(28.0))
                        .flex_shrink_0()
                        .px(px(10.0))
                        .rounded(RADIUS_SM)
                        .bg(theme.warning_bg())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.warning_text())
                        .child(
                            "Preview truncated for performance — open file to view full contents.",
                        ),
                );
            }

            let scroll_id = if is_quick_look {
                "ql-text-scroll"
            } else {
                "preview-text-scroll"
            };

            if is_markdown && !markdown_raw {
                container
                    .child(
                        div()
                            .id(scroll_id)
                            .role(Role::Document)
                            .aria_label("Rendered Markdown preview")
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .p(px(14.0))
                            .rounded(RADIUS_MD)
                            .border_1()
                            .border_color(theme.border_subtle())
                            .bg(theme.bg_surface())
                            .overflow_y_scroll()
                            .child(markdown::render_markdown_document(
                                &preview.text,
                                preview.source_identity(),
                                theme,
                            )),
                    )
                    .into_any_element()
            } else {
                let mut code_lines = div().flex().flex_col().w_full().gap(px(1.0));

                if preview.text.is_empty() {
                    code_lines = code_lines.child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(theme.text_muted())
                            .child("(Empty file)"),
                    );
                } else {
                    let cached = cached_code_preview(
                        &preview.language,
                        &preview.text,
                        preview.source_identity(),
                    );
                    for (idx, tokens) in cached.lines.iter().enumerate() {
                        let mut spans = div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap();
                        if tokens.is_empty() {
                            spans = spans.child(" ");
                        } else {
                            for (kind, text) in tokens {
                                spans = spans.child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_color(token_color(*kind, theme))
                                        .child(text.clone()),
                                );
                            }
                        }

                        code_lines = code_lines.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .flex_shrink_0()
                                .w_full()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .w(px(32.0))
                                        .flex_shrink_0()
                                        .text_right()
                                        .text_color(theme.text_muted())
                                        .opacity(0.55)
                                        .child(format!("{}", idx + 1)),
                                )
                                .child(spans),
                        );
                    }

                    if cached.total_lines > MAX_HIGHLIGHTED_LINES {
                        code_lines = code_lines.child(
                            div()
                                .pt(px(6.0))
                                .text_size(FONT_XS)
                                .text_color(theme.text_muted())
                                .child(format!(
                                    "… {} more lines omitted from preview.",
                                    cached.total_lines - MAX_HIGHLIGHTED_LINES
                                )),
                        );
                    }
                }

                container
                    .child(
                        div()
                            .id(scroll_id)
                            .role(Role::Document)
                            .aria_label("File contents")
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .p(px(12.0))
                            .rounded(RADIUS_MD)
                            .border_1()
                            .border_color(theme.border_subtle())
                            .bg(theme.bg_code())
                            .overflow_y_scroll()
                            .font_family("Consolas")
                            .text_size(FONT_XS)
                            .text_color(theme.text_primary())
                            .child(code_lines),
                    )
                    .into_any_element()
            }
        }

        PreviewKind::Video => {
            let play_id = if is_quick_look {
                "ql-video-play-btn"
            } else {
                "preview-video-play-btn"
            };
            let surface_id = if is_quick_look {
                "ql-video-surface"
            } else {
                "preview-video-surface"
            };
            let poster_height = if is_quick_look { px(290.0) } else { px(196.0) };
            let mut poster_box = div()
                .id(surface_id)
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(poster_height)
                .rounded(RADIUS_MD)
                .border_1()
                .border_color(theme.border_subtle())
                .bg(theme.preview_hero_fill())
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_inline_media_playback(cx);
                }));

            if let Some(frame) = preview.video_frame.as_ref().or(preview.image.as_ref()) {
                poster_box = poster_box.child(
                    img(ImageSource::Render(frame.clone()))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain),
                );
            } else {
                poster_box = poster_box.child(render_glyph(
                    OnyxGlyph::Video,
                    px(52.0),
                    theme.accent_color(),
                ));
            }

            if !preview.media_playing {
                let play_btn = with_tooltip(
                    div()
                        .id(play_id)
                        .role(Role::Button)
                        .aria_label("Play video inline")
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(50.0))
                        .h(px(50.0))
                        .rounded(px(25.0))
                        .bg(rgba(0x000000aa))
                        .border_1()
                        .border_color(rgba(0xffffff55))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(theme.accent_color())
                                .border_color(theme.accent_bright())
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|explorer, _, _, cx| {
                            explorer.toggle_inline_media_playback(cx);
                        }))
                        .child(div().pl(px(2.0)).child(render_glyph(
                            OnyxGlyph::Play,
                            px(20.0),
                            rgb(0xffffff).into(),
                        ))),
                    "Play video inline",
                    None,
                    theme,
                );

                poster_box = poster_box.child(div().absolute().child(play_btn));
            }

            if let Some(dur) = &preview.media_duration {
                poster_box = poster_box.child(
                    div()
                        .absolute()
                        .right(px(8.0))
                        .bottom(px(8.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(rgba(0x000000cc))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(dur.clone()),
                );
            }

            let display_title = preview
                .media_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&preview.title)
                .to_string();

            let mut container = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .items_center()
                .justify_center()
                .p(px(14.0))
                .gap(px(10.0))
                .child(poster_box)
                .child(render_media_transport_bar(
                    preview,
                    if is_quick_look { "ql-vid" } else { "pv-vid" },
                    theme,
                    cx,
                ))
                .child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(display_title),
                );

            if !preview.summary.is_empty() {
                container = container.child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(preview.summary.clone()),
                );
            }

            container.into_any_element()
        }

        PreviewKind::Audio => {
            let art_size = if is_quick_look { px(164.0) } else { px(136.0) };
            let mut art_box = div()
                .flex()
                .items_center()
                .justify_center()
                .w(art_size)
                .h(art_size)
                .rounded(RADIUS_LG)
                .border_1()
                .border_color(theme.border_subtle())
                .bg(theme.preview_hero_fill())
                .shadow_md()
                .overflow_hidden();

            if let Some(art) = &preview.image {
                art_box = art_box.child(
                    img(ImageSource::Render(art.clone()))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Cover),
                );
            } else {
                art_box = art_box.child(render_glyph(
                    OnyxGlyph::Music,
                    px(54.0),
                    theme.accent_color(),
                ));
            }

            let display_title = preview
                .media_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&preview.title)
                .to_string();

            let mut container = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .items_center()
                .justify_center()
                .p(px(18.0))
                .gap(px(10.0))
                .child(art_box)
                .child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(display_title),
                );

            if !preview.summary.is_empty() {
                container = container.child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(preview.summary.clone()),
                );
            }

            container
                .child(render_media_transport_bar(
                    preview,
                    if is_quick_look { "ql-aud" } else { "pv-aud" },
                    theme,
                    cx,
                ))
                .into_any_element()
        }

        PreviewKind::Directory | PreviewKind::Binary => {
            let is_dir = preview.kind == PreviewKind::Directory;
            let mut box_el = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .items_center()
                .justify_center()
                .p(px(18.0))
                .gap(px(10.0))
                .child(render_glyph(
                    if is_dir {
                        OnyxGlyph::Folder
                    } else {
                        OnyxGlyph::File
                    },
                    px(48.0),
                    if is_dir {
                        theme.folder_tint()
                    } else {
                        theme.file_tint()
                    },
                ))
                .child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(preview.title.clone()),
                );

            if !preview.summary.is_empty() {
                box_el = box_el.child(
                    div()
                        .max_w_full()
                        .text_size(FONT_SM)
                        .text_color(theme.text_secondary())
                        .text_center()
                        .child(preview.summary.clone()),
                );
            }

            if !is_dir && !preview.text.is_empty() {
                let hex_scroll_id = if is_quick_look {
                    "ql-hex-scroll"
                } else {
                    "preview-hex-scroll"
                };
                box_el = box_el.child(
                    div()
                        .id(hex_scroll_id)
                        .w_full()
                        .max_h(px(160.0))
                        .p(px(10.0))
                        .rounded(RADIUS_MD)
                        .border_1()
                        .border_color(theme.border_subtle())
                        .bg(theme.bg_code())
                        .overflow_y_scroll()
                        .font_family("Consolas")
                        .text_size(px(11.0))
                        .text_color(theme.text_secondary())
                        .child(preview.text.clone()),
                );
            }

            box_el.into_any_element()
        }
    };

    let mut root = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .child(header)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_hidden()
                .child(body),
        );

    if !preview.metadata.is_empty() {
        let meta_scroll_id = if is_quick_look {
            "ql-meta-scroll"
        } else {
            "preview-meta-scroll"
        };
        let mut meta_list = div()
            .id(meta_scroll_id)
            .flex()
            .flex_col()
            .w_full()
            .max_h(if is_quick_look { px(180.0) } else { px(220.0) })
            .flex_shrink_0()
            .p(px(12.0))
            .gap(px(6.0))
            .bg(theme.bg_surface_alt())
            .border_t_1()
            .border_color(theme.border_subtle())
            .overflow_y_scroll()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.text_muted())
                    .child("DETAILS"),
            );

        for (key, value) in &preview.metadata {
            meta_list = meta_list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .w_full()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(92.0))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(FONT_XS)
                            .text_color(theme.text_muted())
                            .child(key.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(FONT_XS)
                            .text_color(theme.text_primary())
                            .child(value.clone()),
                    ),
            );
        }

        root = root.child(meta_list);
    }

    root
}

fn render_media_transport_bar(
    preview: &PreviewState,
    id_prefix: &'static str,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> AnyElement {
    let fraction = if preview.media_duration_secs > 0.0 {
        (preview.media_position_secs / preview.media_duration_secs).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let pos_text = format_media_time(preview.media_position_secs);
    let dur_text = if preview.media_duration_secs > 0.0 {
        format_media_time(preview.media_duration_secs)
    } else {
        preview
            .media_duration
            .clone()
            .unwrap_or_else(|| "0:00".to_string())
    };

    let mut segments = div().absolute().inset_0().flex().flex_row().items_stretch();
    for seg in 0..10 {
        let target_frac = (f64::from(seg) + 0.5) / 10.0;
        segments = segments.child(
            div()
                .id(format!("{id_prefix}-seek-{seg}"))
                .flex_1()
                .h_full()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |explorer, _, _, cx| {
                    explorer.seek_inline_media_fraction(target_frac, cx);
                })),
        );
    }

    let track = div()
        .relative()
        .w_full()
        .h(px(6.0))
        .rounded(px(3.0))
        .bg(theme.bg_input())
        .border_1()
        .border_color(theme.border_subtle())
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(3.0))
                .bg(theme.accent_effective()),
        )
        .child(segments);

    let controls_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(fluent_button(
                    FluentButtonProps {
                        id: format!("{id_prefix}-play").into(),
                        glyph: Some(if preview.media_playing {
                            OnyxGlyph::Pause
                        } else {
                            OnyxGlyph::Play
                        }),
                        label: Some(if preview.media_playing {
                            "Pause"
                        } else {
                            "Play"
                        }),
                        active: preview.media_playing,
                        enabled: true,
                        compact: true,
                        min_width: px(66.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.toggle_inline_media_playback(cx)),
                ))
                .when(preview.media_active, |row| {
                    row.child(fluent_button(
                        FluentButtonProps {
                            id: format!("{id_prefix}-back10").into(),
                            glyph: None,
                            label: Some("-10s"),
                            active: false,
                            enabled: true,
                            compact: true,
                            min_width: px(38.0),
                        },
                        theme,
                        cx.listener(|explorer, _, _, cx| {
                            explorer.seek_inline_media_delta(-10.0, cx);
                        }),
                    ))
                    .child(fluent_button(
                        FluentButtonProps {
                            id: format!("{id_prefix}-fwd10").into(),
                            glyph: None,
                            label: Some("+10s"),
                            active: false,
                            enabled: true,
                            compact: true,
                            min_width: px(38.0),
                        },
                        theme,
                        cx.listener(|explorer, _, _, cx| {
                            explorer.seek_inline_media_delta(10.0, cx);
                        }),
                    ))
                    .child(fluent_button(
                        FluentButtonProps {
                            id: format!("{id_prefix}-mute").into(),
                            glyph: Some(if preview.media_muted {
                                OnyxGlyph::VolumeMuted
                            } else {
                                OnyxGlyph::Volume
                            }),
                            label: None,
                            active: preview.media_muted,
                            enabled: true,
                            compact: true,
                            min_width: px(28.0),
                        },
                        theme,
                        cx.listener(|explorer, _, _, cx| explorer.toggle_inline_media_mute(cx)),
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child(format!("{pos_text} / {dur_text}")),
                )
                .child(fluent_button(
                    FluentButtonProps {
                        id: format!("{id_prefix}-open-ext").into(),
                        glyph: None,
                        label: Some("Open"),
                        active: false,
                        enabled: true,
                        compact: true,
                        min_width: px(46.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.open_preview_in_default_app(cx)),
                )),
        );

    let mut box_el = div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(8.0))
        .rounded(RADIUS_MD)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_surface())
        .gap(px(8.0))
        .child(track)
        .child(controls_row);

    if let Some(err) = &preview.media_error {
        box_el = box_el.child(
            div()
                .w_full()
                .text_size(FONT_XS)
                .text_color(theme.warning_text())
                .child(err.clone()),
        );
    }

    box_el.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyx_core::{FileAttributes, FileKind};
    use std::sync::MutexGuard;
    use std::time::{Duration, UNIX_EPOCH};

    /// Serialises the tests that share the process-wide code preview cache.
    ///
    /// Cargo runs tests of one binary concurrently, so a test that counts full
    /// text comparisons has to exclude the cache traffic of the others.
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

    fn sample_file_entry(name: &str, kind: FileKind, size: u64) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(format!("C:\\temp\\{name}")),
            kind,
            size,
            modified: Some(1_700_000_000),
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            extension: None,
            type_label: if matches!(kind, FileKind::Directory) {
                "Folder".to_string()
            } else {
                "File".to_string()
            },
        }
    }

    #[test]
    fn preview_state_transitions_cover_all_variants() {
        let mut state = PreviewState::default();
        assert_eq!(state.kind, PreviewKind::None);

        let entry = sample_file_entry("main.rs", FileKind::File, 128);
        state.reset_for_entry(Some(&entry));
        assert_eq!(state.kind, PreviewKind::Loading);
        assert_eq!(state.title, "main.rs");

        state.apply_decoded(DecodedPreview::from_content(PreviewContent::Text {
            text: "fn main() {}".to_string(),
            language: "Rust".to_string(),
            line_count: 1,
            truncated: true,
        }));
        assert_eq!(state.kind, PreviewKind::Text);
        assert_eq!(state.language, "Rust");
        assert!(state.truncated);

        state.reset_for_entry(Some(&sample_file_entry("docs", FileKind::Directory, 0)));
        state.apply_decoded(DecodedPreview::from_content(
            PreviewContent::DirectorySummary {
                item_count: 10,
                dir_count: 2,
                file_count: 8,
                immediate_size_bytes: 4096,
                truncated: false,
            },
        ));
        assert_eq!(state.kind, PreviewKind::Directory);
        assert!(state.summary.contains("10 items"));

        state.reset_for_entry(Some(&sample_file_entry("img.png", FileKind::File, 16)));
        state.apply_decoded(DecodedPreview::from_content(PreviewContent::Image {
            width: 2,
            height: 2,
            original_width: 200,
            original_height: 100,
            rgba: vec![255; 16],
            format: "PNG".to_string(),
        }));
        assert_eq!(state.kind, PreviewKind::Image);
        assert!(state.image.is_some());

        state.apply_error("Access denied".to_string());
        assert_eq!(state.kind, PreviewKind::Error);
        assert_eq!(state.error, "Access denied");
        assert!(state.image.is_none());

        state.apply_decoded(DecodedPreview::Media {
            is_video: true,
            kind_label: "Video (MP4)".to_string(),
            render_image: None,
            duration: Some("2:15".to_string()),
            media_title: Some("Clip Title".to_string()),
            summary: "1920 × 1080 • Video (MP4)".to_string(),
            metadata_fields: vec![
                ("Name".to_string(), "ignored-duplicate".to_string()),
                ("Resolution".to_string(), "1920 × 1080".to_string()),
            ],
        });
        assert_eq!(state.kind, PreviewKind::Video);
        assert_eq!(state.media_duration.as_deref(), Some("2:15"));
        assert_eq!(state.media_title.as_deref(), Some("Clip Title"));
        assert_eq!(
            state.metadata.iter().filter(|(k, _)| k == "Name").count(),
            1
        );

        state.apply_decoded(DecodedPreview::Document {
            kind_label: "PDF Document".to_string(),
            render_image: None,
            summary_fields: vec![("Pages".to_string(), "12".to_string())],
        });
        assert_eq!(state.kind, PreviewKind::Document);
        assert_eq!(state.summary, "PDF Document");
        assert!(
            state
                .metadata
                .iter()
                .any(|(k, v)| k == "Pages" && v == "12")
        );

        state.reset_for_entry(None);
        assert_eq!(state.kind, PreviewKind::None);
        assert!(state.path.is_none());
        assert!(state.media_duration.is_none());

        state.media_active = true;
        state.media_playing = true;
        state.media_position_secs = 42.5;
        state.media_duration_secs = 120.0;
        state.media_muted = true;
        state.media_error = Some("codec error".to_string());
        state.reset_playback();
        assert!(!state.media_active);
        assert!(!state.media_playing);
        assert_eq!(state.media_position_secs, 0.0);
        assert_eq!(state.media_duration_secs, 0.0);
        assert!(!state.media_muted);
        assert!(state.media_error.is_none());
        assert!(state.video_frame.is_none());
    }

    #[test]
    fn code_preview_cache_hits_and_keys_by_path_language_and_content() {
        let _guard = cache_test_guard();
        let path = Path::new("C:\\temp\\sample.rs");
        let src = "pub fn hello() -> u32 {\n    42\n}\n";
        let origin = SourceIdentity {
            path: Some(path),
            modified_secs: Some(1_700_000_000),
        };

        let first = cached_code_preview("Rust", src, origin);
        let second = cached_code_preview("Rust", src, origin);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.total_lines, 3);
        assert_eq!(first.lines.len(), 3);

        let diff_lang = cached_code_preview("Python", src, origin);
        assert!(!Arc::ptr_eq(&first, &diff_lang));

        let diff_path = cached_code_preview(
            "Rust",
            src,
            SourceIdentity {
                path: Some(Path::new("C:\\temp\\other.rs")),
                modified_secs: Some(1_700_000_000),
            },
        );
        assert!(!Arc::ptr_eq(&first, &diff_path));

        let diff_text = cached_code_preview("Rust", "pub fn hello() -> u32 { 7 }\n", origin);
        assert!(!Arc::ptr_eq(&first, &diff_text));
        assert_eq!(diff_text.total_lines, 1);
    }

    #[test]
    fn code_preview_cache_identity_hit_skips_the_full_text_comparison() {
        let _guard = cache_test_guard();
        let path = Path::new("C:\\temp\\identity.rs");
        let src = "fn alpha() {}\nfn beta() {}\n";
        let origin = SourceIdentity {
            path: Some(path),
            modified_secs: Some(1_700_000_000),
        };

        let first = cached_code_preview("Rust", src, origin);
        let comparisons_before = content_comparisons();
        let second = cached_code_preview("Rust", src, origin);

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            content_comparisons(),
            comparisons_before,
            "an unchanged file must hit on its identity, without comparing the preview text"
        );

        // A touched file loses that identity, so the hash + length + text
        // fallback compares the text again - and still reuses the entry, because
        // the content is equal.
        let touched = SourceIdentity {
            path: Some(path),
            modified_secs: Some(1_700_000_042),
        };
        let retouched = cached_code_preview("Rust", src, touched);
        assert!(Arc::ptr_eq(&first, &retouched));
        assert!(
            content_comparisons() > comparisons_before,
            "a new modification second must go through the fallback comparison"
        );

        // A rewrite that keeps the byte length but changes the content has to be
        // invalidated, not served from the stale entry.
        let changed = "fn alpha() {}\nfn zeta() {}\n";
        assert_eq!(changed.len(), src.len());
        let rewritten = cached_code_preview("Rust", changed, touched);
        assert!(!Arc::ptr_eq(&first, &rewritten));
        assert_eq!(rewritten.text.as_ref(), changed);
    }

    #[test]
    fn code_preview_cache_invalidates_a_length_preserving_rewrite_by_modification_time() {
        let _guard = cache_test_guard();
        let Ok(dir) = tempfile::tempdir() else {
            panic!("temporary directory for the code preview cache test");
        };
        let path = dir.path().join("sample.rs");
        let original = "let value = 1;\n";
        let rewritten = "let value = 2;\n";
        assert_eq!(rewritten.len(), original.len());

        write_with_mtime(&path, original, 1_700_000_000);
        let first_stamp = modified_secs(&path);
        assert_eq!(first_stamp, Some(1_700_000_000));
        let first = cached_code_preview(
            "Rust",
            original,
            SourceIdentity {
                path: Some(&path),
                modified_secs: first_stamp,
            },
        );

        write_with_mtime(&path, rewritten, 1_700_000_042);
        let second_stamp = modified_secs(&path);
        assert_ne!(second_stamp, first_stamp);
        let second = cached_code_preview(
            "Rust",
            rewritten,
            SourceIdentity {
                path: Some(&path),
                modified_secs: second_stamp,
            },
        );

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(second.text.as_ref(), rewritten);
        assert_eq!(second.total_lines, 1);
    }
}
