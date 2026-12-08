//! Modal overlays and floating toasts matching `crates/onyx-ui/ui/components/overlays.slint`:
//! - `PromptDialogModal` (New Folder, Rename, Permanent Delete confirmation)
//! - `ConflictDialogModal` (Copy/Move destination filename collision resolver)
//! - `OperationProgressCard` (bottom-right floating progress card with loading bar and Cancel)

use crate::components::a11y;
use crate::components::{ActionButtonProps, fluent_action_button};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{
    FONT_LG, FONT_MD, FONT_SM, FONT_XS, RADIUS_LG, RADIUS_MD, RADIUS_PILL, RADIUS_SM, RADIUS_XL,
};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    Role, StatefulInteractiveElement, Styled, Toggled, component::input::Input, deferred, div,
    linear_color_stop, linear_gradient, px, solid_background,
};
use onyx_core::{format_bytes, normalize_display_path};
use onyx_operations::{ConflictPolicy, ConflictResolution, OperationKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const PROGRESS_CARD_WIDTH: f32 = 368.0;
const PROGRESS_CARD_PADDING: f32 = 16.0;
const PROGRESS_TRACK_WIDTH: f32 = PROGRESS_CARD_WIDTH - PROGRESS_CARD_PADDING * 2.0;

// ---- Operation Progress helpers ----

/// Determinate or indeterminate visual state for the operation loading bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ProgressMode {
    Determinate { fraction: f32, percent: u32 },
    Indeterminate,
}

/// Computes the loading bar mode from byte counts (preferred) or item counts,
/// falling back to indeterminate when both totals are 0.
#[must_use]
pub(crate) fn compute_progress_mode(
    bytes_done: u64,
    bytes_total: u64,
    items_done: usize,
    items_total: usize,
) -> ProgressMode {
    let fraction = if bytes_total > 0 {
        (bytes_done as f64 / bytes_total as f64).clamp(0.0, 1.0) as f32
    } else if items_total > 0 {
        (items_done as f64 / items_total as f64).clamp(0.0, 1.0) as f32
    } else {
        return ProgressMode::Indeterminate;
    };
    let percent = (fraction * 100.0).round() as u32;
    ProgressMode::Determinate { fraction, percent }
}

/// Formats the item and byte counter shown beneath the loading bar.
#[must_use]
pub(crate) fn format_operation_counter(
    bytes_done: u64,
    bytes_total: u64,
    items_done: usize,
    items_total: usize,
    error: Option<&str>,
) -> String {
    if let Some(msg) = error
        && !msg.is_empty()
    {
        return msg.to_string();
    }
    let item_word = if items_total == 1 { "item" } else { "items" };
    match (bytes_total > 0, items_total > 0) {
        (true, true) => format!(
            "{items_done} / {items_total} {item_word} · {} / {}",
            format_bytes(bytes_done),
            format_bytes(bytes_total)
        ),
        (true, false) => format!(
            "{} / {}",
            format_bytes(bytes_done),
            format_bytes(bytes_total)
        ),
        (false, true) => format!("{items_done} of {items_total} {item_word}"),
        (false, false) => "Preparing…".to_string(),
    }
}

/// Computes `(left_offset_px, width_px)` for a smooth sliding indeterminate loading bar
/// given a normalized `0.0..=1.0` wall-clock phase.
#[must_use]
pub(crate) fn indeterminate_bar_geometry_phase(phase: f32, track_width: f32) -> (f32, f32) {
    let safe_track = track_width.max(1.0);
    let bar_width = (safe_track * 0.34).clamp(24.0, safe_track);
    let clamped = phase.clamp(0.0, 1.0);
    let eased = 0.5 - 0.5 * (clamped * std::f32::consts::PI).cos();
    let offset = -bar_width + eased * (safe_track + bar_width);
    (offset, bar_width)
}

/// Computes `(left_offset_px, width_px)` for a smooth sliding indeterminate loading bar.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn indeterminate_bar_geometry(anim_frame: usize, track_width: f32) -> (f32, f32) {
    const CYCLE_FRAMES: usize = 36;
    let phase = (anim_frame % CYCLE_FRAMES) as f32 / CYCLE_FRAMES as f32;
    indeterminate_bar_geometry_phase(phase, track_width)
}

/// Maps an [`OperationKind`] to a concise title for the progress card header.
#[must_use]
pub(crate) const fn operation_kind_title(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Copy => "Copying",
        OperationKind::Move => "Moving",
        OperationKind::Rename => "Renaming",
        OperationKind::CreateDir => "Creating folder",
        OperationKind::Duplicate => "Duplicating",
        OperationKind::Recycle => "Recycling",
        OperationKind::PermanentDelete => "Deleting",
        OperationKind::CreateArchive => "Compressing",
        OperationKind::ExtractArchive => "Extracting",
    }
}

/// Maps an optional [`OperationKind`] to a representative glyph for the progress card.
#[must_use]
const fn operation_glyph(kind: Option<OperationKind>) -> OnyxGlyph {
    match kind {
        Some(OperationKind::Copy | OperationKind::Duplicate) => OnyxGlyph::Copy,
        Some(OperationKind::Move) => OnyxGlyph::SwapHorizontal,
        Some(OperationKind::Recycle | OperationKind::PermanentDelete) => OnyxGlyph::Trash,
        Some(OperationKind::CreateArchive | OperationKind::ExtractArchive) => OnyxGlyph::Archive,
        Some(OperationKind::Rename) => OnyxGlyph::Rename,
        Some(OperationKind::CreateDir) => OnyxGlyph::FolderPlus,
        None => OnyxGlyph::Refresh,
    }
}

// ---- Copy/Move Conflict Dialog state machine & collision detection ----

/// Kind of file transfer guarded by the conflict dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferKind {
    Copy,
    Move,
}

impl TransferKind {
    #[must_use]
    pub(crate) const fn verb(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::Move => "Move",
        }
    }

    #[must_use]
    pub(crate) const fn dialog_title(self) -> &'static str {
        match self {
            Self::Copy => "Copy conflict",
            Self::Move => "Move conflict",
        }
    }
}

/// A single destination filename collision detected before starting a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConflictItem {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub file_name: String,
    pub is_dir: bool,
}

/// Fully resolved transfer ready to be dispatched to `onyx-operations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedTransfer {
    pub kind: TransferKind,
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
    pub default_policy: ConflictPolicy,
    /// Per-destination decisions when the user resolves multiple conflicts individually.
    pub per_destination: HashMap<PathBuf, ConflictResolution>,
    pub from_cut_clipboard: bool,
}

/// Result of a user action in the conflict dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConflictOutcome {
    /// More conflicts remain; keep the modal open on the next item.
    NextConflict,
    /// All conflicts are resolved; dispatch the transfer to `onyx-operations`.
    Dispatch(ResolvedTransfer),
    /// User cancelled the transfer.
    Cancelled,
}

/// Maps a [`ConflictPolicy`] to the corresponding [`ConflictResolution`].
#[must_use]
pub(crate) const fn conflict_resolution_from_policy(policy: ConflictPolicy) -> ConflictResolution {
    match policy {
        ConflictPolicy::Overwrite => ConflictResolution::Overwrite,
        ConflictPolicy::Skip => ConflictResolution::Skip,
        ConflictPolicy::AutoRename => ConflictResolution::KeepBoth,
        ConflictPolicy::Cancel | ConflictPolicy::Fail => ConflictResolution::Cancel,
    }
}

/// Detects destination filename collisions for `sources` copied/moved into `destination`.
///
/// Must be called off the UI thread (e.g. inside `tokio::task::spawn_blocking`).
#[must_use]
pub(crate) fn detect_conflicts(sources: &[PathBuf], destination: &Path) -> Vec<ConflictItem> {
    detect_conflicts_with(sources, destination, |target| {
        std::fs::symlink_metadata(target)
            .ok()
            .map(|meta| meta.is_dir())
    })
}

/// Pure testable collision detector parameterized by an existence/is-dir probe.
#[must_use]
pub(crate) fn detect_conflicts_with<F>(
    sources: &[PathBuf],
    destination: &Path,
    mut probe_target: F,
) -> Vec<ConflictItem>
where
    F: FnMut(&Path) -> Option<bool>,
{
    let mut conflicts = Vec::new();
    for source in sources {
        let Some(file_name) = source.file_name() else {
            continue;
        };
        let target = destination.join(file_name);
        if let Some(is_dir) = probe_target(&target) {
            conflicts.push(ConflictItem {
                source: source.clone(),
                destination: target,
                file_name: file_name.to_string_lossy().into_owned(),
                is_dir,
            });
        }
    }
    conflicts
}

/// Active modal state for resolving Copy/Move destination collisions.
#[derive(Debug, Clone)]
pub(crate) struct ConflictDialogState {
    pub kind: TransferKind,
    pub sources: Vec<PathBuf>,
    pub destination: PathBuf,
    pub from_cut_clipboard: bool,
    pub conflicts: Vec<ConflictItem>,
    pub current_index: usize,
    pub apply_to_all: bool,
    pub decisions: HashMap<PathBuf, ConflictResolution>,
    /// Set on creation so the next `render` pass moves keyboard focus into the modal.
    pub needs_focus: bool,
}

impl ConflictDialogState {
    #[must_use]
    pub(crate) fn new(
        kind: TransferKind,
        sources: Vec<PathBuf>,
        destination: PathBuf,
        conflicts: Vec<ConflictItem>,
        from_cut_clipboard: bool,
    ) -> Self {
        Self {
            kind,
            sources,
            destination,
            from_cut_clipboard,
            conflicts,
            current_index: 0,
            apply_to_all: false,
            decisions: HashMap::new(),
            needs_focus: true,
        }
    }

    #[must_use]
    pub(crate) fn current_conflict(&self) -> Option<&ConflictItem> {
        self.conflicts.get(self.current_index)
    }

    #[must_use]
    pub(crate) fn has_multiple_conflicts(&self) -> bool {
        self.conflicts.len() > 1
    }

    #[must_use]
    pub(crate) fn remaining_conflicts(&self) -> usize {
        self.conflicts.len().saturating_sub(self.current_index)
    }

    pub(crate) fn toggle_apply_to_all(&mut self) {
        if self.has_multiple_conflicts() {
            self.apply_to_all = !self.apply_to_all;
        }
    }

    /// Applies the user's chosen policy to the current conflict (or all remaining conflicts
    /// when `apply_to_all` is checked) and advances the modal state machine.
    pub(crate) fn choose(&mut self, policy: ConflictPolicy) -> ConflictOutcome {
        if matches!(policy, ConflictPolicy::Cancel) {
            return ConflictOutcome::Cancelled;
        }
        let resolution = conflict_resolution_from_policy(policy);

        if self.apply_to_all || self.remaining_conflicts() <= 1 {
            // If earlier items were resolved individually, record the final decision for the
            // remaining items too so the resolver has an exact decision for every collision.
            if !self.decisions.is_empty() {
                for item in self.conflicts.iter().skip(self.current_index) {
                    self.decisions.insert(item.destination.clone(), resolution);
                }
            }
            return ConflictOutcome::Dispatch(ResolvedTransfer {
                kind: self.kind,
                sources: self.sources.clone(),
                destination: self.destination.clone(),
                default_policy: policy,
                per_destination: self.decisions.clone(),
                from_cut_clipboard: self.from_cut_clipboard,
            });
        }

        if let Some(current) = self.conflicts.get(self.current_index) {
            self.decisions
                .insert(current.destination.clone(), resolution);
        }
        self.current_index += 1;

        if self.current_index >= self.conflicts.len() {
            ConflictOutcome::Dispatch(ResolvedTransfer {
                kind: self.kind,
                sources: self.sources.clone(),
                destination: self.destination.clone(),
                default_policy: policy,
                per_destination: self.decisions.clone(),
                from_cut_clipboard: self.from_cut_clipboard,
            })
        } else {
            ConflictOutcome::NextConflict
        }
    }
}

// ---- Rendered overlays ----

/// Renders the centered Prompt Dialog modal (New Folder, Rename, Permanent Delete confirmation).
pub fn render_prompt_dialog(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let prompt = view.prompt_state.as_ref()?;
    let theme = view.theme;
    let is_danger = prompt.is_danger;
    let show_input = prompt.show_input;
    let title = prompt.title.clone();
    let message = prompt.message.clone();
    // Name + explanation for the dialog and its input, kept before the visible
    // text nodes take ownership of the strings.
    let a11y_title = title.clone();
    let description = if message.is_empty() {
        title.clone()
    } else {
        format!("{title}. {message}")
    };
    let confirm_label = if prompt.confirm_label.is_empty() {
        "Confirm".to_string()
    } else {
        prompt.confirm_label.clone()
    };

    // Tab order inside the dialog: Cancel, then Confirm.
    let ring = &view.modals.prompt;
    ring.begin();
    let cancel_focus = ring.slot();
    let confirm_focus = ring.slot();

    let mut header = div().flex().flex_row().items_center().gap(px(8.0));
    if is_danger {
        header = header.child(render_glyph(OnyxGlyph::Warning, px(18.0), theme.danger()));
    }
    header = header.child(
        div()
            .flex_1()
            .text_size(FONT_LG)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if is_danger {
                theme.danger()
            } else {
                theme.text_primary()
            })
            .child(title),
    );

    let mut body = div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(20.0))
        .gap(px(14.0))
        .child(header);

    if !message.is_empty() {
        body = body.child(
            div()
                .text_size(FONT_SM)
                .text_color(theme.text_secondary())
                .child(message),
        );
    }

    if show_input && let Some(prompt_input) = view.prompt_input.as_ref() {
        body = body.child(
            div()
                .id("prompt-dialog-input-box")
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(32.0))
                .px(px(8.0))
                .rounded(RADIUS_MD)
                .border_1()
                .border_color(theme.border_focus())
                .bg(theme.bg_input())
                .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        explorer.cancel_prompt(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(FONT_MD)
                        .text_color(theme.text_primary())
                        .child(
                            Input::new(prompt_input)
                                .appearance(false)
                                .aria_label(a11y_title.clone())
                                .accessibility_id("prompt-name-input"),
                        ),
                ),
        );
    }

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "prompt-cancel-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Cancel"),
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: false,
                    min_width: px(72.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.cancel_prompt(window, cx)),
            )
            .track_focus(&cancel_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style))
            .aria_keyshortcuts("Escape"),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "prompt-confirm-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some(&confirm_label),
                    active: false,
                    primary: true,
                    danger: is_danger,
                    enabled: true,
                    compact: false,
                    min_width: px(84.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.confirm_prompt(window, cx)),
            )
            .track_focus(&confirm_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style))
            .aria_keyshortcuts("Enter"),
        );

    body = body.child(footer);

    let card = div()
        .id("prompt-dialog-card")
        .role(if is_danger {
            Role::AlertDialog
        } else {
            Role::Dialog
        })
        .aria_label(a11y_title)
        .aria_description(description)
        .relative()
        .flex()
        .flex_col()
        .w(px(440.0))
        .max_w(px(440.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(if is_danger {
            theme.danger()
        } else {
            theme.border_strong()
        })
        .bg(theme.bg_elevated())
        .track_focus(&view.prompt_focus_handle)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_key_down(cx.listener(move |explorer, ev: &KeyDownEvent, window, cx| {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    explorer.cancel_prompt(window, cx);
                    cx.stop_propagation();
                }
                "enter" if !show_input => {
                    explorer.confirm_prompt(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }))
        .child(
            div()
                .absolute()
                .top(px(1.0))
                .left(px(12.0))
                .right(px(12.0))
                .h(px(1.0))
                .bg(theme.border_specular()),
        )
        .child(body);

    Some(
        deferred(
            div()
                .id("prompt-dialog-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.bg_backdrop())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.cancel_prompt(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(card),
        )
        .with_priority(30),
    )
}

/// Renders the keyboard-accessible Copy/Move Conflict Dialog modal.
pub fn render_conflict_dialog(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let dialog = view.conflict_dialog.as_ref()?;
    let conflict = dialog.current_conflict()?;
    let theme = view.theme;

    let title = dialog.kind.dialog_title();
    let multi = dialog.has_multiple_conflicts();
    let total_conflicts = dialog.conflicts.len();
    let current_number = dialog.current_index + 1;
    let remaining = dialog.remaining_conflicts();
    let apply_to_all = dialog.apply_to_all;
    let file_name = conflict.file_name.clone();
    let is_dir = conflict.is_dir;
    let dest_display = normalize_display_path(&dialog.destination);
    let item_kind_word = if is_dir { "folder" } else { "file" };

    let description = format!(
        "The destination already contains a {item_kind_word} named {file_name}. Choose whether to replace it, skip it, keep both, or cancel."
    );

    // Tab order inside the dialog:
    // [Apply to all (when multiple)], Cancel, Keep Both, Skip, Replace.
    let ring = &view.modals.conflict;
    ring.begin();
    let apply_all_focus = multi.then(|| ring.slot());
    let cancel_focus = ring.slot();
    let keep_both_focus = ring.slot();
    let skip_focus = ring.slot();
    let replace_focus = ring.slot();

    let mut header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(render_glyph(
                    OnyxGlyph::Warning,
                    px(18.0),
                    theme.accent_bright(),
                ))
                .child(
                    div()
                        .text_size(FONT_LG)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(title),
                ),
        );

    if multi {
        header = header.child(
            div()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(RADIUS_SM)
                .bg(theme.bg_badge())
                .border_1()
                .border_color(theme.border_subtle())
                .text_size(FONT_XS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_secondary())
                .child(format!("Conflict {current_number} of {total_conflicts}")),
        );
    }

    let message = div()
        .text_size(FONT_SM)
        .text_color(theme.text_secondary())
        .child(format!(
            "A {item_kind_word} with the same name already exists in {dest_display}."
        ));

    let item_card = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(RADIUS_MD)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_surface())
        .child(render_glyph(
            if is_dir {
                OnyxGlyph::Folder
            } else {
                OnyxGlyph::File
            },
            px(18.0),
            theme.accent_bright(),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_MD)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(file_name),
        );

    let mut body = div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(20.0))
        .gap(px(14.0))
        .child(header)
        .child(message)
        .child(item_card);

    if let Some(checkbox_focus) = apply_all_focus {
        let checkbox_label = format!("Apply to all ({remaining} remaining)");
        let checkbox_row = div()
            .id("conflict-apply-all-checkbox")
            .role(Role::CheckBox)
            .aria_label(checkbox_label.clone())
            .aria_toggled(if apply_to_all {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(6.0))
            .py(px(5.0))
            .rounded(RADIUS_SM)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .cursor_pointer()
            .hover(move |s| s.bg(theme.bg_hover()))
            .track_focus(&checkbox_focus)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|explorer, _, _, cx| {
                explorer.toggle_conflict_apply_to_all(cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(if apply_to_all {
                        theme.accent_border()
                    } else {
                        theme.border_strong()
                    })
                    .bg(if apply_to_all {
                        theme.accent_effective()
                    } else {
                        theme.bg_input()
                    })
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.text_on_accent())
                    .child(if apply_to_all { "✓" } else { "" }),
            )
            .child(
                div()
                    .text_size(FONT_SM)
                    .text_color(theme.text_primary())
                    .child(checkbox_label),
            );
        body = body.child(checkbox_row);
    }

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "conflict-cancel-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Cancel"),
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: false,
                    min_width: px(72.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.cancel_conflict_dialog(window, cx)),
            )
            .track_focus(&cancel_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style))
            .aria_keyshortcuts("Escape"),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "conflict-keep-both-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Keep Both"),
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: false,
                    min_width: px(88.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.resolve_conflict(ConflictPolicy::AutoRename, window, cx);
                }),
            )
            .track_focus(&keep_both_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style)),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "conflict-skip-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Skip"),
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: false,
                    min_width: px(68.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.resolve_conflict(ConflictPolicy::Skip, window, cx);
                }),
            )
            .track_focus(&skip_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style)),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "conflict-replace-btn".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Replace"),
                    active: false,
                    primary: true,
                    danger: false,
                    enabled: true,
                    compact: false,
                    min_width: px(84.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.resolve_conflict(ConflictPolicy::Overwrite, window, cx);
                }),
            )
            .track_focus(&replace_focus)
            .focus_visible(|style| a11y::focus_ring_style(theme, style)),
        );

    body = body.child(footer);

    let card = div()
        .id("conflict-dialog-card")
        .role(Role::AlertDialog)
        .aria_label(title)
        .aria_description(description)
        .relative()
        .flex()
        .flex_col()
        .w(px(480.0))
        .max_w(px(480.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(theme.border_strong())
        .bg(theme.bg_elevated())
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                explorer.cancel_conflict_dialog(window, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .absolute()
                .top(px(1.0))
                .left(px(12.0))
                .right(px(12.0))
                .h(px(1.0))
                .bg(theme.border_specular()),
        )
        .child(body);

    Some(
        deferred(
            div()
                .id("conflict-dialog-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.bg_backdrop())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.cancel_conflict_dialog(window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(card),
        )
        .with_priority(31),
    )
}

/// Renders the bottom-right floating Operation Progress card with a visible loading bar and Cancel.
pub fn render_operation_progress_toast(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let op = view.active_operation.as_ref()?;
    let theme = view.theme;
    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let enter_p = if cx.reduce_motion() {
        1.0
    } else {
        view.ui_anim.transfer_progress(std::time::Instant::now())
    };

    let title = if op.cancelling {
        "Cancelling…"
    } else if op.paused {
        "Paused"
    } else if op.title.is_empty() {
        "Running operation"
    } else {
        op.title
    };

    let mode = compute_progress_mode(
        op.bytes_done,
        op.bytes_total,
        op.completed_items,
        op.total_items,
    );
    let badge_text = if op.paused {
        "Paused".to_string()
    } else {
        match mode {
            ProgressMode::Determinate { percent, .. } => format!("{percent}%"),
            ProgressMode::Indeterminate => "Working".to_string(),
        }
    };
    let queued_count = view.queued_operation_count();
    let counter_text = format_operation_counter(
        op.bytes_done,
        op.bytes_total,
        op.completed_items,
        op.total_items,
        op.error.as_deref(),
    );
    let status_aria = match mode {
        ProgressMode::Determinate { percent, .. } => format!("{title}, {percent} percent"),
        ProgressMode::Indeterminate => format!("{title}, in progress"),
    };

    let mut header_badges = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(5.0));
    if op.verify_after_copy {
        header_badges = header_badges.child(
            div()
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(RADIUS_SM)
                .bg(theme.bg_surface())
                .border_1()
                .border_color(theme.border_subtle())
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child("Verify"),
        );
    }
    if queued_count > 0 {
        header_badges = header_badges.child(
            div()
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(RADIUS_SM)
                .bg(theme.bg_surface())
                .border_1()
                .border_color(theme.border_subtle())
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(format!("+{queued_count} queued")),
        );
    }
    header_badges = header_badges.child(
        div()
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(1.5))
            .rounded(RADIUS_PILL)
            .bg(if calm_dark {
                theme.bg_badge()
            } else {
                theme.accent_subtle()
            })
            .text_size(FONT_XS)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if calm_dark {
                theme.text_primary()
            } else {
                theme.accent_bright()
            })
            .child(badge_text),
    );

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(26.0))
                        .h(px(26.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(theme.glass_surface_bg())
                        .border_1()
                        .border_color(theme.border_subtle())
                        .child(render_glyph(
                            operation_glyph(op.kind),
                            px(14.0),
                            if calm_dark {
                                theme.text_primary()
                            } else {
                                theme.accent_bright()
                            },
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(title.to_string()),
                ),
        )
        .child(header_badges);

    let mut content = div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(PROGRESS_CARD_PADDING))
        .gap(px(9.0))
        .child(header);

    if !op.source_summary.is_empty() && !op.destination_summary.is_empty() {
        content = content.child(
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(format!(
                    "{} → {}",
                    op.source_summary, op.destination_summary
                )),
        );
    }

    if !op.current_item.is_empty() {
        content = content.child(
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(op.current_item.clone()),
        );
    }

    let queued = view.queued_operation_summaries();
    if !queued.is_empty() {
        let mut queue_list = div()
            .flex()
            .flex_col()
            .w_full()
            .p(px(7.0))
            .rounded(RADIUS_MD)
            .border_1()
            .border_color(theme.border_subtle())
            .bg(theme.bg_surface())
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_secondary())
                            .child(format!("Queued transfers ({})", queued.len())),
                    )
                    .child(
                        fluent_action_button(
                            ActionButtonProps {
                                id: "op-toast-clear-queue".into(),
                                glyph: None,
                                trailing_glyph: None,
                                label: Some("Clear queue"),
                                active: false,
                                primary: false,
                                danger: false,
                                enabled: true,
                                compact: true,
                                min_width: px(68.0),
                            },
                            theme,
                            cx.listener(|explorer, _, _, cx| explorer.clear_operation_queue(cx)),
                        )
                        .aria_label("Clear queued operations"),
                    ),
            );

        for (q_title, q_src, q_dst) in queued.iter().take(4) {
            let route_line = if !q_src.is_empty() && !q_dst.is_empty() {
                format!("{q_title}: {q_src} → {q_dst}")
            } else {
                (*q_title).to_string()
            };
            queue_list = queue_list.child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted())
                    .child(route_line),
            );
        }
        if queued.len() > 4 {
            queue_list = queue_list.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted())
                    .child(format!("… and {} more queued", queued.len() - 4)),
            );
        }
        content = content.child(queue_list);
    }

    let track_bg: gpui_kit::Hsla = if theme.dark_mode {
        gpui_kit::rgba(0xffffff14).into()
    } else {
        theme.border_subtle()
    };
    let fill_bg = if calm_dark {
        linear_gradient(
            90.0,
            linear_color_stop(gpui_kit::rgba(0xe4e4e7b8), 0.0),
            linear_color_stop(gpui_kit::rgba(0xffffffff), 1.0),
        )
    } else {
        solid_background(theme.accent_effective())
    };
    let progress_track = match mode {
        ProgressMode::Determinate { fraction, .. } => {
            let fill_px = PROGRESS_TRACK_WIDTH * fraction;
            let mut fill_bar = div()
                .relative()
                .h_full()
                .w(px(fill_px))
                .rounded_full()
                .overflow_hidden()
                .bg(fill_bg);
            if !op.paused && !cx.reduce_motion() && fill_px > 24.0 {
                static SHIMMER_EPOCH: std::sync::OnceLock<std::time::Instant> =
                    std::sync::OnceLock::new();
                let epoch = *SHIMMER_EPOCH.get_or_init(std::time::Instant::now);
                let raw_phase = (epoch.elapsed().as_secs_f32() % 1.15) / 1.15;
                let phase = crate::components::animations::ease_in_out_quad(raw_phase);
                let shimmer_left = -64.0 + phase * (fill_px + 64.0);
                fill_bar = fill_bar.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(px(shimmer_left))
                        .w(px(64.0))
                        .bg(gpui_kit::rgba(0xffffff44)),
                );
            }
            div()
                .id("op-progress-bar")
                .role(Role::ProgressIndicator)
                .aria_label(title.to_string())
                .aria_numeric_value(f64::from(fraction) * 100.0)
                .aria_min_numeric_value(0.0)
                .aria_max_numeric_value(100.0)
                .relative()
                .w_full()
                .h(px(3.5))
                .rounded_full()
                .bg(track_bg)
                .overflow_hidden()
                .child(fill_bar)
        }
        ProgressMode::Indeterminate => {
            let phase = if !op.paused && !cx.reduce_motion() {
                static INDETERMINATE_EPOCH: std::sync::OnceLock<std::time::Instant> =
                    std::sync::OnceLock::new();
                let epoch = *INDETERMINATE_EPOCH.get_or_init(std::time::Instant::now);
                (epoch.elapsed().as_secs_f32() % 1.4) / 1.4
            } else {
                0.5
            };
            let (offset, bar_width) = indeterminate_bar_geometry_phase(phase, PROGRESS_TRACK_WIDTH);
            div()
                .id("op-progress-bar")
                .role(Role::ProgressIndicator)
                .aria_label(title.to_string())
                .relative()
                .w_full()
                .h(px(3.5))
                .rounded_full()
                .bg(track_bg)
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(px(offset))
                        .w(px(bar_width))
                        .rounded_full()
                        .bg(fill_bg),
                )
        }
    };

    let mut actions = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.0));
    if op.pause_gate.is_some() {
        actions = actions.child(
            fluent_action_button(
                ActionButtonProps {
                    id: "op-toast-pause".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some(if op.paused { "Resume" } else { "Pause" }),
                    active: op.paused,
                    primary: false,
                    danger: false,
                    enabled: !op.cancelling,
                    compact: true,
                    min_width: px(56.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_pause_operation(cx)),
            )
            .aria_label(if op.paused {
                "Resume file operation"
            } else {
                "Pause file operation"
            }),
        );
    }
    actions = actions.child(
        fluent_action_button(
            ActionButtonProps {
                id: "op-toast-cancel".into(),
                glyph: None,
                trailing_glyph: None,
                label: Some(if op.cancelling {
                    "Cancelling"
                } else {
                    "Cancel"
                }),
                active: false,
                primary: false,
                danger: true,
                enabled: !op.cancelling,
                compact: true,
                min_width: px(60.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.cancel_operation(cx)),
        )
        .aria_label("Cancel file operation"),
    );

    let footer = div()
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
                .text_color(theme.text_muted())
                .child(counter_text),
        )
        .child(actions);

    content = content.child(progress_track).child(footer);

    Some(
        deferred(
            div()
                .id("op-progress-toast")
                .role(Role::Status)
                .aria_label(status_aria)
                .absolute()
                .right(px(16.0))
                .bottom(px(42.0 - (1.0 - enter_p) * 10.0))
                .w(px(PROGRESS_CARD_WIDTH))
                .rounded(RADIUS_XL)
                .border_1()
                .border_color(if calm_dark {
                    theme.glass_pill_border()
                } else {
                    theme.border_strong()
                })
                .bg(theme.bg_elevated())
                .opacity(0.15 + 0.85 * enter_p)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .absolute()
                        .top(px(1.0))
                        .left(px(12.0))
                        .right(px(12.0))
                        .h(px(1.0))
                        .bg(theme.border_specular()),
                )
                .child(content),
        )
        .with_priority(25),
    )
}

/// Renders a per-file failure summary card when an operation completes with errors,
/// allowing the user to inspect affected files and retry failed items with 1 click.
pub fn render_operation_report_toast(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let report = view.last_operation_report.as_ref()?;
    let theme = view.theme;
    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let err_count = report.failures.len();
    let header_title = if report.cancelled {
        format!("{} cancelled", report.title)
    } else {
        format!(
            "{} failed ({err_count} item{})",
            report.title,
            if err_count == 1 { "" } else { "s" }
        )
    };
    let badge_label = if report.cancelled {
        "Cancelled".to_string()
    } else {
        format!("{err_count} error{}", if err_count == 1 { "" } else { "s" })
    };

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(7.0))
                .child(render_glyph(
                    OnyxGlyph::Warning,
                    px(15.0),
                    theme.warning_text(),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(header_title),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(RADIUS_SM)
                .bg(theme.warning_bg())
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.warning_text())
                .child(badge_label),
        );

    let mut content = div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(PROGRESS_CARD_PADDING))
        .gap(px(9.0))
        .child(header);

    if !report.source_summary.is_empty() && !report.destination_summary.is_empty() {
        content = content.child(
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(format!(
                    "{} → {}",
                    report.source_summary, report.destination_summary
                )),
        );
    }

    if !report.failures.is_empty() {
        let mut list = div()
            .id("op-failure-list")
            .flex()
            .flex_col()
            .w_full()
            .max_h(px(156.0))
            .p(px(8.0))
            .rounded(RADIUS_MD)
            .border_1()
            .border_color(theme.border_subtle())
            .bg(theme.bg_surface())
            .overflow_y_scroll()
            .gap(px(5.0));

        for (path, reason) in report.failures.iter().take(8) {
            let label = if let Some(vp) = onyx_core::RemoteVirtualPath::parse(path) {
                format!("{}://{}{}", vp.protocol.scheme(), vp.host, vp.remote_path)
            } else {
                onyx_core::normalize_display_path(path)
            };
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(1.0))
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary())
                            .child(label),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted())
                            .child(reason.clone()),
                    ),
            );
        }
        if err_count > 8 {
            list = list.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted())
                    .child(format!("… and {} more failed items", err_count - 8)),
            );
        }
        content = content.child(list);
    }

    let summary_text = if report.cancelled {
        "Transfer stopped before completion".to_string()
    } else {
        format!(
            "{} succeeded · {} skipped",
            report.succeeded, report.skipped
        )
    };

    let mut actions = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.0));
    if report.can_retry {
        let retry_label = if report.cancelled {
            "Restart Transfer"
        } else {
            "Retry Failed"
        };
        let retry_aria = if report.cancelled {
            "Restart cancelled transfer"
        } else {
            "Retry failed items"
        };
        actions = actions.child(
            fluent_action_button(
                ActionButtonProps {
                    id: "op-report-retry".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some(retry_label),
                    active: false,
                    primary: true,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(if report.cancelled { 104.0 } else { 84.0 }),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.retry_failed_operation(cx)),
            )
            .aria_label(retry_aria),
        );
    }
    actions = actions.child(
        fluent_action_button(
            ActionButtonProps {
                id: "op-report-dismiss".into(),
                glyph: None,
                trailing_glyph: None,
                label: Some("Dismiss"),
                active: false,
                primary: false,
                danger: false,
                enabled: true,
                compact: true,
                min_width: px(60.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.dismiss_operation_report(cx)),
        )
        .aria_label("Dismiss operation failure report"),
    );

    let footer = div()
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
                .text_color(theme.text_muted())
                .child(summary_text),
        )
        .child(actions);

    content = content.child(footer);

    Some(
        deferred(
            div()
                .id("op-report-toast")
                .role(Role::Status)
                .aria_label("Operation failure report")
                .absolute()
                .right(px(16.0))
                .bottom(px(42.0))
                .w(px(PROGRESS_CARD_WIDTH + 32.0))
                .rounded(RADIUS_XL)
                .border_1()
                .border_color(if calm_dark {
                    theme.glass_pill_border()
                } else {
                    theme.border_strong()
                })
                .bg(theme.bg_elevated())
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    div()
                        .absolute()
                        .top(px(1.0))
                        .left(px(12.0))
                        .right(px(12.0))
                        .h(px(1.0))
                        .bg(theme.border_specular()),
                )
                .child(content),
        )
        .with_priority(25),
    )
}

/// Modal showing multi-step Undo & Redo stacks with 1-click Undo Top and Redo Top actions.
pub fn render_undo_history_overlay(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    if !view.undo_history_open {
        return None;
    }

    let theme = view.theme;
    let modal_bg = theme.bg_elevated();
    let ring = &view.modals.undo_history;
    ring.begin();
    let close_focus = ring.slot();
    let undo_focus = ring.slot();
    let redo_focus = ring.slot();

    let undo_count = view.undo_history.undo_items.len();
    let redo_count = view.undo_history.redo_items.len();
    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .w_full()
        .px(px(18.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme.border_subtle())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(render_glyph(
                    OnyxGlyph::Undo,
                    px(16.0),
                    theme.accent_bright(),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(FONT_LG)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary())
                                .child("Undo & Redo History"),
                        )
                        .child(
                            div()
                                .text_size(FONT_XS)
                                .text_color(theme.text_muted())
                                .child(format!(
                                    "{undo_count} undoable · {redo_count} redoable (Ctrl+Z / Ctrl+Y)"
                                )),
                        ),
                ),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "undo-history-close".into(),
                    glyph: Some(OnyxGlyph::Close),
                    trailing_glyph: None,
                    label: None,
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.close_undo_history(window, cx)),
            )
            .aria_label("Close Undo & Redo History")
            .track_focus(&close_focus)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
        );

    let action_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .w_full()
        .px(px(18.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(theme.border_subtle())
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "undo-history-undo-top".into(),
                    glyph: Some(OnyxGlyph::Undo),
                    trailing_glyph: None,
                    label: Some("Undo Top (Ctrl+Z)"),
                    active: false,
                    primary: view.can_undo,
                    danger: false,
                    enabled: view.can_undo,
                    compact: true,
                    min_width: px(140.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.undo(cx)),
            )
            .track_focus(&undo_focus)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "undo-history-redo-top".into(),
                    glyph: Some(OnyxGlyph::Redo),
                    trailing_glyph: None,
                    label: Some("Redo Top (Ctrl+Y)"),
                    active: false,
                    primary: view.can_redo,
                    danger: false,
                    enabled: view.can_redo,
                    compact: true,
                    min_width: px(140.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.redo(cx)),
            )
            .track_focus(&redo_focus)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
        );

    let render_stack =
        |title: &str, items: &[onyx_operations::UndoHistoryItem], empty_text: &str| {
            let mut section = div().flex().flex_col().gap(px(6.0)).w_full().child(
                div()
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted())
                    .child(title.to_string()),
            );

            if items.is_empty() {
                section = section.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(RADIUS_SM)
                        .border_1()
                        .border_color(theme.border_subtle())
                        .bg(theme.bg_surface())
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(empty_text.to_string()),
                );
            } else {
                for (idx, item) in items.iter().take(12).enumerate() {
                    let ts = item.timestamp_utc.format("%H:%M:%S UTC").to_string();
                    let is_next = idx == 0;
                    section = section.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(RADIUS_SM)
                            .border_1()
                            .border_color(if is_next {
                                theme.accent_effective()
                            } else {
                                theme.border_subtle()
                            })
                            .bg(if is_next {
                                theme.accent_subtle()
                            } else {
                                theme.bg_surface()
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_size(FONT_XS)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if is_next {
                                                theme.accent_bright()
                                            } else {
                                                theme.text_muted()
                                            })
                                            .child(format!("#{}", idx + 1)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(FONT_SM)
                                            .text_color(theme.text_primary())
                                            .child(item.label.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(FONT_XS)
                                    .text_color(theme.text_muted())
                                    .child(ts),
                            ),
                    );
                }
            }
            section
        };

    let body = div()
        .id("undo-history-body")
        .flex()
        .flex_col()
        .gap(px(12.0))
        .w_full()
        .max_h(px(380.0))
        .overflow_y_scroll()
        .p(px(18.0))
        .child(render_stack(
            "UNDO STACK (NEWEST FIRST)",
            &view.undo_history.undo_items,
            "No undoable operations recorded in this session.",
        ))
        .child(render_stack(
            "REDO STACK (NEXT TO REDO FIRST)",
            &view.undo_history.redo_items,
            "No undone actions ready to redo.",
        ));

    Some(
        deferred(
            div()
                .id("undo-history-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.bg_backdrop())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|explorer, _, window, cx| explorer.close_undo_history(window, cx)),
                )
                .child(
                    div()
                        .id("undo-history-card")
                        .role(Role::Dialog)
                        .aria_label("Undo & Redo History")
                        .flex()
                        .flex_col()
                        .w(px(520.0))
                        .max_w(px(620.0))
                        .rounded(RADIUS_LG)
                        .border_1()
                        .border_color(theme.border_strong())
                        .bg(modal_bg)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(header)
                        .child(action_bar)
                        .child(body),
                ),
        )
        .with_priority(35),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn progress_mode_prefers_bytes_falls_back_to_items_and_handles_zero_totals() {
        // Determinate by bytes.
        assert_eq!(
            compute_progress_mode(512, 1024, 0, 4),
            ProgressMode::Determinate {
                fraction: 0.5,
                percent: 50,
            }
        );
        // Clamps above 100%.
        assert_eq!(
            compute_progress_mode(2048, 1024, 1, 1),
            ProgressMode::Determinate {
                fraction: 1.0,
                percent: 100,
            }
        );
        // Falls back to items when byte total is 0.
        assert_eq!(
            compute_progress_mode(0, 0, 3, 4),
            ProgressMode::Determinate {
                fraction: 0.75,
                percent: 75,
            }
        );
        // Indeterminate when both totals are 0.
        assert_eq!(
            compute_progress_mode(0, 0, 0, 0),
            ProgressMode::Indeterminate
        );
    }

    #[test]
    fn operation_counter_formats_bytes_items_error_and_preparing() {
        assert_eq!(format_operation_counter(0, 0, 0, 0, None), "Preparing…");
        assert_eq!(format_operation_counter(0, 0, 1, 1, None), "1 of 1 item");
        assert_eq!(format_operation_counter(0, 0, 2, 5, None), "2 of 5 items");
        assert_eq!(
            format_operation_counter(1024, 2048, 1, 3, None),
            format!(
                "1 / 3 items · {} / {}",
                format_bytes(1024),
                format_bytes(2048)
            )
        );
        assert_eq!(
            format_operation_counter(512, 1024, 0, 0, None),
            format!("{} / {}", format_bytes(512), format_bytes(1024))
        );
        assert_eq!(
            format_operation_counter(512, 1024, 1, 2, Some("Permission denied")),
            "Permission denied"
        );
    }

    #[test]
    fn indeterminate_bar_sweeps_across_track() {
        let (start_x, width) = indeterminate_bar_geometry(0, 300.0);
        let (mid_x, mid_w) = indeterminate_bar_geometry(18, 300.0);
        let (end_x, _) = indeterminate_bar_geometry(35, 300.0);
        assert!((width - mid_w).abs() < f32::EPSILON);
        assert!(start_x < 0.0);
        assert!(mid_x > start_x);
        assert!(end_x > mid_x);
    }

    #[test]
    fn detect_conflicts_finds_existing_files_and_folders_in_temp_dir() -> std::io::Result<()> {
        let src_dir = TempDir::new()?;
        let dst_dir = TempDir::new()?;

        let src_file = src_dir.path().join("report.txt");
        let src_unique = src_dir.path().join("unique.txt");
        let src_folder = src_dir.path().join("docs");
        fs::write(&src_file, b"hello")?;
        fs::write(&src_unique, b"world")?;
        fs::create_dir(&src_folder)?;

        // Pre-create colliding file and folder in destination.
        fs::write(dst_dir.path().join("report.txt"), b"old")?;
        fs::create_dir(dst_dir.path().join("docs"))?;

        let conflicts = detect_conflicts(
            &[src_file.clone(), src_unique, src_folder.clone()],
            dst_dir.path(),
        );
        assert_eq!(conflicts.len(), 2);
        assert_eq!(conflicts[0].file_name, "report.txt");
        assert!(!conflicts[0].is_dir);
        assert_eq!(conflicts[0].source, src_file);
        assert_eq!(conflicts[0].destination, dst_dir.path().join("report.txt"));
        assert_eq!(conflicts[1].file_name, "docs");
        assert!(conflicts[1].is_dir);
        Ok(())
    }

    #[test]
    fn conflict_dialog_single_conflict_dispatches_selected_policy() {
        let dest = PathBuf::from(r"C:\Dest");
        let conflict = ConflictItem {
            source: PathBuf::from(r"C:\Src\a.txt"),
            destination: dest.join("a.txt"),
            file_name: "a.txt".to_string(),
            is_dir: false,
        };
        let mut dialog = ConflictDialogState::new(
            TransferKind::Copy,
            vec![conflict.source.clone()],
            dest.clone(),
            vec![conflict],
            false,
        );
        assert!(!dialog.has_multiple_conflicts());
        dialog.toggle_apply_to_all();
        assert!(!dialog.apply_to_all);

        let outcome = dialog.choose(ConflictPolicy::Overwrite);
        assert_eq!(
            outcome,
            ConflictOutcome::Dispatch(ResolvedTransfer {
                kind: TransferKind::Copy,
                sources: vec![PathBuf::from(r"C:\Src\a.txt")],
                destination: dest,
                default_policy: ConflictPolicy::Overwrite,
                per_destination: HashMap::new(),
                from_cut_clipboard: false,
            })
        );
    }

    #[test]
    fn conflict_dialog_multi_conflict_steps_individually_and_supports_apply_to_all() {
        let dest = PathBuf::from(r"C:\Dest");
        let conflicts = vec![
            ConflictItem {
                source: PathBuf::from(r"C:\Src\a.txt"),
                destination: dest.join("a.txt"),
                file_name: "a.txt".to_string(),
                is_dir: false,
            },
            ConflictItem {
                source: PathBuf::from(r"C:\Src\b.txt"),
                destination: dest.join("b.txt"),
                file_name: "b.txt".to_string(),
                is_dir: false,
            },
            ConflictItem {
                source: PathBuf::from(r"C:\Src\c.txt"),
                destination: dest.join("c.txt"),
                file_name: "c.txt".to_string(),
                is_dir: false,
            },
        ];
        let sources: Vec<PathBuf> = conflicts.iter().map(|c| c.source.clone()).collect();

        // Step 1 individually (Skip), then check Apply to all and choose Keep Both for remaining 2.
        let mut dialog = ConflictDialogState::new(
            TransferKind::Move,
            sources.clone(),
            dest.clone(),
            conflicts,
            true,
        );
        assert!(dialog.has_multiple_conflicts());
        assert_eq!(dialog.remaining_conflicts(), 3);

        assert_eq!(
            dialog.choose(ConflictPolicy::Skip),
            ConflictOutcome::NextConflict
        );
        assert_eq!(dialog.current_index, 1);
        assert_eq!(dialog.remaining_conflicts(), 2);

        dialog.toggle_apply_to_all();
        assert!(dialog.apply_to_all);

        let outcome = dialog.choose(ConflictPolicy::AutoRename);
        match outcome {
            ConflictOutcome::Dispatch(resolved) => {
                assert_eq!(resolved.kind, TransferKind::Move);
                assert!(resolved.from_cut_clipboard);
                assert_eq!(resolved.default_policy, ConflictPolicy::AutoRename);
                assert_eq!(
                    resolved.per_destination.get(&dest.join("a.txt")),
                    Some(&ConflictResolution::Skip)
                );
                assert_eq!(
                    resolved.per_destination.get(&dest.join("b.txt")),
                    Some(&ConflictResolution::KeepBoth)
                );
                assert_eq!(
                    resolved.per_destination.get(&dest.join("c.txt")),
                    Some(&ConflictResolution::KeepBoth)
                );
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }
    }

    #[test]
    fn conflict_dialog_cancel_returns_cancelled() {
        let dest = PathBuf::from(r"C:\Dest");
        let conflict = ConflictItem {
            source: PathBuf::from(r"C:\Src\a.txt"),
            destination: dest.join("a.txt"),
            file_name: "a.txt".to_string(),
            is_dir: false,
        };
        let mut dialog = ConflictDialogState::new(
            TransferKind::Copy,
            vec![conflict.source.clone()],
            dest,
            vec![conflict],
            false,
        );
        assert_eq!(
            dialog.choose(ConflictPolicy::Cancel),
            ConflictOutcome::Cancelled
        );
    }
}
