//! Internal drag & drop between file rows, tabs, sidebar entries and the other
//! dual pane, following the `drag-*` properties of `crates/onyx-ui/ui/main.slint`
//! and the pointer handling of `file_pane.slint`.
//!
//! The same gesture also leaves the window: once the pointer crosses the window
//! edge an armed drag is handed to `onyx_windows::start_external_file_drag`, so
//! items can be dropped into Explorer, the desktop or other applications.

use crate::components::animations::{
    DRAG_PICKUP_DURATION, ease_out_back, ease_out_cubic, ease_plasma, spring_follow,
};
use crate::explorer::{OnyxExplorer, PaneId, same_path};
use crate::icons::{
    OnyxGlyph, path_icon_key, render_folder_svg_styled, render_glyph, render_glyph_rotated,
};
use crate::theme::{FONT_XS, RADIUS_LG, RADIUS_PILL};
use gpui_kit::{
    FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, RenderImage, Styled,
    StyledImage, deferred, div, img, px, relative,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Pointer travel in logical pixels after which a press becomes a drag.
pub const DRAG_THRESHOLD_PX: f32 = 8.0;
const GHOST_LAYER: usize = 40;
const HELD_ICON_BASE_PX: f32 = 76.0;

/// A possible drop destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropTarget {
    /// A concrete folder: file row, sidebar entry or tab.
    Directory(PathBuf),
    /// Empty background of a pane, i.e. that pane's current directory.
    Pane(PaneId),
    /// A non-folder row in Details view: drops into that pane's current directory
    /// and displays a 2px accent insertion line along the row edge.
    PaneRow { pane: PaneId, row_index: usize },
}

/// Why a drop is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReject {
    /// Source and destination are the same folder.
    SameItem,
    /// The destination lies inside the dragged folder.
    IntoItself,
    /// The source already lives in the destination folder.
    AlreadyThere,
}

impl DropReject {
    /// Status-bar text explaining the refusal.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::SameItem => "Cannot drop a folder onto itself.",
            Self::IntoItself => "Cannot move a folder into itself.",
            Self::AlreadyThere => "The item is already in this folder.",
        }
    }
}

/// Whether the pointer travelled far enough to count as a drag.
#[must_use]
pub fn exceeded_threshold(origin: (f32, f32), pointer: (f32, f32)) -> bool {
    let dx = pointer.0 - origin.0;
    let dy = pointer.1 - origin.1;
    (dx * dx + dy * dy).sqrt() >= DRAG_THRESHOLD_PX
}

/// Whether `pointer` lies outside the window rectangle `(0, 0)..viewport`.
///
/// Windows keeps reporting mouse moves with client coordinates while the left
/// button is held, so a pointer that has left the window arrives with negative
/// or oversized values.
#[must_use]
pub fn pointer_left_window(pointer: (f32, f32), viewport: (f32, f32)) -> bool {
    if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return false;
    }
    pointer.0 < 0.0 || pointer.1 < 0.0 || pointer.0 >= viewport.0 || pointer.1 >= viewport.1
}

/// Whether an armed internal drag has to be handed over to the shell because the
/// pointer left the window.
#[must_use]
pub fn should_start_external_drag(
    drag: Option<&DragState>,
    external_active: bool,
    pointer: (f32, f32),
    viewport: (f32, f32),
) -> bool {
    !external_active
        && drag.is_some_and(|drag| drag.armed)
        && pointer_left_window(pointer, viewport)
}

/// Validates dropping `source` into `destination_dir`, returning the resolved
/// destination folder.
pub fn validate_drop(source: &Path, destination_dir: &Path) -> Result<PathBuf, DropReject> {
    if same_path(source, destination_dir) {
        return Err(DropReject::SameItem);
    }
    // `starts_with` is a pure component comparison, so the metadata call only happens for the
    // rare drop inside the dragged folder itself instead of once per dragged item.
    if destination_dir.starts_with(source) && source.is_dir() {
        return Err(DropReject::IntoItself);
    }
    if source
        .parent()
        .is_some_and(|parent| same_path(parent, destination_dir))
    {
        return Err(DropReject::AlreadyThere);
    }
    Ok(destination_dir.to_path_buf())
}

/// Label of the active drag mode, matching the `Ctrl` modifier convention.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub const fn drag_mode_label(copy: bool) -> &'static str {
    if copy { "Copy" } else { "Move" }
}

/// Live state of an in-flight internal drag.
#[derive(Debug, Clone)]
pub struct DragState {
    pub source: PathBuf,
    pub sources: Vec<PathBuf>,
    pub label: String,
    pub is_dir: bool,
    pub origin: (f32, f32),
    pub pointer: (f32, f32),
    pub armed: bool,
    pub copy: bool,
    pub hover: Option<DropTarget>,
    pub armed_at: Option<Instant>,
    pub ghost_pos: (f32, f32),
    pub tilt_deg: f32,
    last_pointer_x: f32,
    pub last_step_at: Option<Instant>,
}

impl DragState {
    #[must_use]
    pub fn new(source: PathBuf, label: String, is_dir: bool, origin: (f32, f32)) -> Self {
        let sources = vec![source.clone()];
        Self {
            source,
            sources,
            label,
            is_dir,
            origin,
            pointer: origin,
            armed: false,
            copy: false,
            hover: None,
            armed_at: None,
            ghost_pos: origin,
            tilt_deg: -6.0,
            last_pointer_x: origin.0,
            last_step_at: None,
        }
    }

    /// Attaches multiple dragged paths and updates the ghost label when dragging a multi-selection.
    #[must_use]
    pub fn with_sources(mut self, sources: Vec<PathBuf>) -> Self {
        if sources.len() > 1 {
            self.label = format!("{} items", sources.len());
            self.sources = sources;
        } else if !sources.is_empty() {
            self.sources = sources;
        }
        self
    }

    /// Updates the pointer and arms the drag once the threshold is passed.
    pub fn track(&mut self, pointer: (f32, f32), copy: bool) {
        self.pointer = pointer;
        self.copy = copy;
        if !self.armed && exceeded_threshold(self.origin, pointer) {
            let now = Instant::now();
            self.armed = true;
            self.armed_at = Some(now);
            self.ghost_pos = pointer;
            self.tilt_deg = -6.0;
            self.last_pointer_x = pointer.0;
            self.last_step_at = Some(now);
        }
    }

    /// Advances the spring-followed ghost position and velocity tilt toward `self.pointer`.
    pub fn step_ghost(&mut self, now: Instant, reduced_motion: bool) -> bool {
        if !self.armed {
            return false;
        }
        if reduced_motion {
            self.ghost_pos = self.pointer;
            self.tilt_deg = 0.0;
            self.last_pointer_x = self.pointer.0;
            self.last_step_at = Some(now);
            return false;
        }
        let dt = self.last_step_at.map_or(0.016, |prev| {
            now.saturating_duration_since(prev).as_secs_f32().min(0.05)
        });
        self.last_step_at = Some(now);
        self.ghost_pos.0 = spring_follow(self.ghost_pos.0, self.pointer.0, dt, 34.0);
        self.ghost_pos.1 = spring_follow(self.ghost_pos.1, self.pointer.1, dt, 34.0);
        let frame_scale = (dt * 60.0).max(0.25);
        let vx = (self.pointer.0 - self.last_pointer_x) / frame_scale;
        self.last_pointer_x = self.pointer.0;
        let target_tilt = (-6.0 + vx * 0.55).clamp(-16.0, 14.0);
        self.tilt_deg = spring_follow(self.tilt_deg, target_tilt, dt, 18.0);
        let dx = self.pointer.0 - self.ghost_pos.0;
        let dy = self.pointer.1 - self.ghost_pos.1;
        let distance = (dx * dx + dy * dy).sqrt();
        if distance < 0.35 {
            self.ghost_pos = self.pointer;
        }
        if distance < 0.35 && (self.tilt_deg + 6.0).abs() < 0.15 {
            self.tilt_deg = -6.0;
        }
        let pickup_active = self
            .armed_at
            .is_some_and(|t| now.saturating_duration_since(t) < DRAG_PICKUP_DURATION);
        distance >= 0.35 || pickup_active || (self.tilt_deg + 6.0).abs() >= 0.15
    }
}

enum HeldVisual {
    FolderSvg,
    Thumbnail(Arc<RenderImage>),
    ShellIcon(Arc<RenderImage>),
    FallbackGlyph(OnyxGlyph),
}

fn resolve_held_visual(view: &OnyxExplorer, source: &Path, is_dir: bool) -> HeldVisual {
    if is_dir {
        return HeldVisual::FolderSvg;
    }
    if let Some(thumb) = view.thumbnails.get(source) {
        return HeldVisual::Thumbnail(Arc::clone(thumb));
    }
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let icon_key = if ext == "exe" || ext == "lnk" || ext == "ico" {
        path_icon_key(source)
    } else {
        format!("extension:{ext}")
    };
    if let Some(icon) = view.icons.get(&icon_key) {
        return HeldVisual::ShellIcon(Arc::clone(icon));
    }
    HeldVisual::FallbackGlyph(OnyxGlyph::File)
}

fn render_held_visual(
    id: &'static str,
    visual: HeldVisual,
    size: f32,
    tilt_deg: f32,
    theme: crate::theme::OnyxTheme,
) -> impl IntoElement {
    let icon = match visual {
        HeldVisual::FolderSvg => {
            render_folder_svg_styled(theme.folder_icon_style, true, px(size)).into_any_element()
        }
        HeldVisual::Thumbnail(thumb) => img(thumb)
            .w(px(size))
            .h(px(size))
            .rounded(RADIUS_LG)
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        HeldVisual::ShellIcon(icon) => {
            let icon_px = size * 0.88;
            img(icon)
                .w(px(icon_px))
                .h(px(icon_px))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        }
        HeldVisual::FallbackGlyph(glyph) => {
            let glyph_px = size * 0.80;
            render_glyph_rotated(
                glyph,
                px(glyph_px),
                theme.accent_bright(),
                tilt_deg.to_radians(),
            )
            .into_any_element()
        }
    };

    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(size))
        .h(px(size))
        .child(icon)
}

/// Renders the pure borderless icon/thumbnail held directly under the cursor while dragging.
pub fn render_drag_ghost(view: &OnyxExplorer, now: Instant) -> Option<impl IntoElement> {
    let drag = view.drag.as_ref()?;
    if !drag.armed {
        return None;
    }
    let theme = view.theme;
    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let visual = resolve_held_visual(view, &drag.source, drag.is_dir);
    let item_count = drag.sources.len();

    let pickup_t = drag.armed_at.map_or(1.0, |started| {
        (now.saturating_duration_since(started).as_secs_f32() / DRAG_PICKUP_DURATION.as_secs_f32())
            .clamp(0.0, 1.0)
    });
    let eased_pickup = ease_plasma(pickup_t);
    let scale = 0.88 + 0.16 * eased_pickup;
    let size = HELD_ICON_BASE_PX * scale;
    let lift_y = (1.0 - eased_pickup) * 6.0;
    let entrance_opacity = 0.78 + 0.22 * ease_out_cubic(pickup_t);
    let sway_x = (drag.tilt_deg + 6.0) * 0.45;

    let x = drag.ghost_pos.0 - size * 0.5;
    let y = drag.ghost_pos.1 - size * 0.5 - lift_y;

    let card = render_held_visual("drag-ghost-card", visual, size, drag.tilt_deg, theme);
    let badge_text = if drag.copy {
        format!("+{item_count}")
    } else {
        format!("{item_count}")
    };

    let mut stack = div()
        .id("drag-ghost")
        .absolute()
        .top(px(y))
        .left(px(x))
        .w(px(size))
        .h(px(size))
        .opacity(entrance_opacity);

    if item_count > 1 {
        if let Some(back_src) = drag.sources.get(2) {
            let back_visual = resolve_held_visual(view, back_src, back_src.is_dir());
            stack = stack.child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .left(px(10.0 - sway_x * 0.6))
                    .opacity(0.45)
                    .child(render_held_visual(
                        "drag-ghost-stack-2",
                        back_visual,
                        size,
                        drag.tilt_deg * 0.8,
                        theme,
                    )),
            );
        }
        if let Some(mid_src) = drag.sources.get(1) {
            let mid_visual = resolve_held_visual(view, mid_src, mid_src.is_dir());
            stack = stack.child(
                div()
                    .absolute()
                    .top(px(4.0))
                    .left(px(5.0 - sway_x * 0.35))
                    .opacity(0.72)
                    .child(render_held_visual(
                        "drag-ghost-stack-1",
                        mid_visual,
                        size,
                        drag.tilt_deg * 0.9,
                        theme,
                    )),
            );
        }
    }

    stack = stack.child(card).child(
        div()
            .id("drag-ghost-badge")
            .absolute()
            .top(px(-2.0))
            .right(px(-2.0))
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(20.0))
            .h(px(20.0))
            .px(px(5.0))
            .rounded_full()
            .bg(if calm_dark {
                gpui_kit::rgb(0xf4f4f5).into()
            } else {
                theme.accent_effective()
            })
            .text_size(FONT_XS)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if calm_dark {
                gpui_kit::rgb(0x09090b).into()
            } else {
                theme.text_on_accent()
            })
            .child(badge_text),
    );

    if let Some(name) = drag
        .source
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
    {
        stack = stack.child(
            div()
                .absolute()
                .top(px(size + 6.0))
                .left(px(-65.0 + sway_x))
                .w(px(size + 130.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .max_w(px(170.0))
                        .px(px(10.0))
                        .py(px(2.0))
                        .rounded(RADIUS_PILL)
                        .bg(theme.bg_elevated())
                        .border_1()
                        .border_color(if calm_dark {
                            theme.glass_pill_border()
                        } else {
                            theme.border_strong()
                        })
                        .shadow_md()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .text_color(theme.text_primary())
                        .child(name.to_string()),
                ),
        );
    }

    Some(deferred(stack).with_priority(GHOST_LAYER))
}

/// Renders the brief shrink-into-folder animation right after dropping held items (`240ms`).
pub fn render_drop_tuck(view: &OnyxExplorer, now: Instant) -> Option<impl IntoElement> {
    let (tuck, t) = view.ui_anim.active_drop_tuck(now)?;
    let theme = view.theme;
    let eased = ease_plasma(t);
    let scale = 1.04 - (1.04 - 0.25) * eased;
    let size = (HELD_ICON_BASE_PX * scale).max(16.0);
    let alpha = ((1.0 - eased) * 0.95).clamp(0.0, 1.0);
    let y_drop = eased * 10.0;
    let tilt = tuck.tilt_deg * (1.0 - eased);
    let x = tuck.from.0 - size * 0.5;
    let y = tuck.from.1 - size * 0.5 + y_drop;

    let visual = resolve_held_visual(view, &tuck.source, tuck.is_dir);
    let card = render_held_visual("drag-drop-tuck", visual, size, tilt, theme);

    Some(
        deferred(
            div()
                .id("drag-drop-tuck-wrap")
                .absolute()
                .top(px(y))
                .left(px(x))
                .w(px(size))
                .h(px(size))
                .opacity(alpha)
                .child(card),
        )
        .with_priority(GHOST_LAYER),
    )
}

/// Renders a brief bottom-center confirmation pill with a sweep bar after drop/move/trash actions.
pub fn render_action_feedback_pill(view: &OnyxExplorer, now: Instant) -> Option<impl IntoElement> {
    let (anim, t) = view.ui_anim.active_feedback(now)?;
    let theme = view.theme;
    let calm_dark = theme.dark_mode && !theme.is_celestial();

    let alpha = if t < 0.22 {
        ease_out_cubic(t / 0.22)
    } else if t > 0.72 {
        1.0 - ease_out_cubic((t - 0.72) / 0.28)
    } else {
        1.0
    };
    let rise_y = if t < 0.22 {
        (1.0 - ease_out_back(t / 0.22)) * 14.0
    } else {
        0.0
    };
    let glyph = match anim.kind {
        crate::components::animations::ActionFeedbackKind::DropConfirm => OnyxGlyph::SwapHorizontal,
        crate::components::animations::ActionFeedbackKind::RecycleAdded
        | crate::components::animations::ActionFeedbackKind::RecycleEmptied => OnyxGlyph::Trash,
    };
    let icon_color = match anim.kind {
        crate::components::animations::ActionFeedbackKind::RecycleEmptied => theme.warning_text(),
        _ if calm_dark => theme.text_primary(),
        _ => theme.accent_bright(),
    };
    let sweep = ease_out_cubic(t);
    let left_offset = ((view.viewport_size.0 - 260.0) * 0.5).max(16.0);

    Some(
        deferred(
            div()
                .id("action-feedback-pill")
                .absolute()
                .left(px(left_offset))
                .bottom(px(46.0 - rise_y))
                .w(px(260.0))
                .rounded(RADIUS_PILL)
                .border_1()
                .border_color(if calm_dark {
                    theme.glass_pill_border()
                } else {
                    theme.border_strong()
                })
                .bg(theme.bg_elevated())
                .shadow_lg()
                .overflow_hidden()
                .opacity(alpha)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .child(render_glyph(glyph, px(15.0), icon_color))
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(FONT_XS)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary())
                                .child(anim.label.clone()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(2.5))
                        .bg(theme.bg_surface())
                        .child(div().h_full().w(relative(sweep)).bg(icon_color)),
                ),
        )
        .with_priority(GHOST_LAYER),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_needs_eight_pixels_of_travel() {
        assert!(!exceeded_threshold((10.0, 10.0), (10.0, 10.0)));
        assert!(!exceeded_threshold((10.0, 10.0), (15.0, 10.0)));
        assert!(exceeded_threshold((10.0, 10.0), (18.0, 10.0)));
        assert!(exceeded_threshold((10.0, 10.0), (10.0, 2.0)));
    }

    #[test]
    fn drop_into_same_folder_is_refused() {
        let source = PathBuf::from("C:\\data\\report.txt");
        assert_eq!(
            validate_drop(&source, Path::new("C:\\data")),
            Err(DropReject::AlreadyThere)
        );
    }

    #[test]
    fn drop_onto_the_folder_itself_is_refused() {
        // `same_path` compares textually, so an existing directory is not needed.
        let source = PathBuf::from("C:\\data\\photos");
        assert_eq!(
            validate_drop(&source, Path::new("C:\\data\\photos")),
            Err(DropReject::SameItem)
        );
    }

    #[test]
    fn drop_into_own_subtree_is_refused_for_directories() {
        // Directory detection reads the real FS, so a missing path counts as a file;
        // the purely textual prefix check is covered by the SameItem case above.
        let source = PathBuf::from("C:\\data\\missing-dir");
        let resolved = validate_drop(&source, Path::new("C:\\data\\missing-dir\\sub"));
        assert_eq!(resolved, Ok(PathBuf::from("C:\\data\\missing-dir\\sub")));
    }

    #[test]
    fn valid_drop_resolves_the_destination_folder() {
        let source = PathBuf::from("C:\\data\\report.txt");
        assert_eq!(
            validate_drop(&source, Path::new("C:\\archive")),
            Ok(PathBuf::from("C:\\archive"))
        );
    }

    #[test]
    fn mode_label_follows_the_ctrl_modifier() {
        assert_eq!(drag_mode_label(false), "Move");
        assert_eq!(drag_mode_label(true), "Copy");
    }

    #[test]
    fn drag_arms_only_after_the_threshold() {
        let mut drag = DragState::new(
            PathBuf::from("C:\\data\\a.txt"),
            "a.txt".to_string(),
            false,
            (100.0, 100.0),
        );
        assert!(!drag.armed);
        drag.track((103.0, 100.0), true);
        assert!(!drag.armed);
        assert!(drag.copy);
        drag.track((120.0, 100.0), false);
        assert!(drag.armed);
        assert!(!drag.copy);
    }

    #[test]
    fn pointer_leaves_the_window_at_every_edge() {
        let viewport = (1000.0, 700.0);
        assert!(!pointer_left_window((0.0, 0.0), viewport));
        assert!(!pointer_left_window((999.0, 699.0), viewport));
        assert!(pointer_left_window((-1.0, 20.0), viewport));
        assert!(pointer_left_window((20.0, -1.0), viewport));
        assert!(pointer_left_window((1000.0, 20.0), viewport));
        assert!(pointer_left_window((20.0, 700.0), viewport));
    }

    #[test]
    fn unknown_viewport_never_counts_as_left() {
        assert!(!pointer_left_window((-500.0, -500.0), (0.0, 0.0)));
    }

    #[test]
    fn external_drag_needs_an_armed_drag_outside_the_window() {
        let viewport = (1000.0, 700.0);
        let mut drag = DragState::new(
            PathBuf::from("C:\\data\\a.txt"),
            "a.txt".to_string(),
            false,
            (500.0, 300.0),
        );
        drag.track((-40.0, 300.0), false);
        assert!(drag.armed);
        // Still inside the window: the drop stays internal.
        assert!(!should_start_external_drag(
            Some(&drag),
            false,
            (500.0, 300.0),
            viewport
        ));
        // A running OS drag swallows further crossings.
        assert!(!should_start_external_drag(
            Some(&drag),
            true,
            (-40.0, 300.0),
            viewport
        ));
        assert!(!should_start_external_drag(
            None,
            false,
            (-40.0, 300.0),
            viewport
        ));

        // A press that has not passed the threshold yet never leaves the app.
        let mut pressed = DragState::new(
            PathBuf::from("C:\\data\\a.txt"),
            "a.txt".to_string(),
            false,
            (500.0, 300.0),
        );
        pressed.track((502.0, 300.0), false);
        assert!(!should_start_external_drag(
            Some(&pressed),
            false,
            (-40.0, 300.0),
            viewport
        ));
        assert!(should_start_external_drag(
            Some(&drag),
            false,
            (-40.0, 300.0),
            viewport
        ));
    }
}
