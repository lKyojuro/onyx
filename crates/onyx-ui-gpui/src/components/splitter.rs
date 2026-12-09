//! Resizable workspace splitters with window-relative drag tracking and responsive clamping
//! backed by `onyx-config` bounds (`sidebar`: 180–400px, `dual_pane`: 0.15–0.85, `preview`: 220–480px,
//! `terminal` height: 96–800px and side width: 240–720px).

use crate::explorer::OnyxExplorer;
use crate::theme::OnyxTheme;
use gpui_kit::{
    Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, Orientation,
    ParentElement, Role, StatefulInteractiveElement, Styled, div, px,
};
use onyx_config::{
    DEFAULT_PREVIEW_WIDTH_DUAL, DEFAULT_PREVIEW_WIDTH_SINGLE, DEFAULT_TERMINAL_HEIGHT,
    DEFAULT_TERMINAL_WIDTH, MIN_PREVIEW_WIDTH, MIN_SIDEBAR_WIDTH, MIN_TERMINAL_HEIGHT,
    MIN_TERMINAL_WIDTH, clamp_pane_split_ratio, clamp_preview_width, clamp_sidebar_width,
    clamp_terminal_height, clamp_terminal_width,
};

/// Logical width of a vertical resize splitter in pixels (matches `splitter.slint`).
pub const SPLITTER_WIDTH: f32 = 6.0;

/// Minimum logical width of a single file pane in pixels (matches `main.slint`).
pub const FILE_PANE_MIN_WIDTH: f32 = 240.0;

/// Largest share of the available workspace the docked terminal panel may occupy — of the height
/// when it is docked at the bottom, of the width when it is docked to a side — so the file panes
/// above or beside it keep a workable size.
const TERMINAL_MAX_SHARE: f32 = 0.55;

/// Identifies which workspace boundary a resize splitter controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitterKind {
    Sidebar,
    DualPane,
    Preview,
    /// Bottom dock: the horizontal splitter above the panel row.
    Terminal,
    /// Left or right dock: the vertical splitter between the panel column and the file panes.
    TerminalSide,
}

impl SplitterKind {
    #[must_use]
    const fn element_id(self) -> &'static str {
        match self {
            Self::Sidebar => "splitter-sidebar",
            Self::DualPane => "splitter-dual-pane",
            Self::Preview => "splitter-preview",
            Self::Terminal => "splitter-terminal",
            Self::TerminalSide => "splitter-terminal-side",
        }
    }

    /// Spoken name of the boundary this splitter resizes.
    #[must_use]
    const fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Resize the sidebar",
            Self::DualPane => "Resize the file panes",
            Self::Preview => "Resize the preview pane",
            Self::Terminal => "Resize the terminal panel",
            Self::TerminalSide => "Resize the terminal panel",
        }
    }
}

/// Snapshot captured on splitter mouse-down for jitter-free window-relative dragging
/// and Escape-key cancellation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveSplitterDrag {
    pub kind: SplitterKind,
    pub start_x: f32,
    pub start_y: f32,
    pub start_sidebar_w: f32,
    pub start_split_ratio: f32,
    pub start_preview_w: f32,
    pub start_preview_pref: Option<f32>,
    pub start_terminal_h: f32,
    pub start_terminal_w: f32,
    pub files_area_w: f32,
    pub files_area_h: f32,
}

/// Computed logical widths of workspace regions for the current viewport width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspaceLayout {
    pub sidebar_w: f32,
    pub primary_w: f32,
    pub secondary_w: f32,
    pub preview_w: f32,
    pub files_area_w: f32,
}

/// Computes responsive workspace column widths matching `main.slint` (lines 348–406)
/// using the clamping bounds from `onyx-config`.
#[must_use]
pub fn compute_workspace_layout(
    workspace_w: f32,
    sidebar_visible: bool,
    sidebar_pref_w: f32,
    dual_pane: bool,
    split_ratio: f32,
    preview_visible: bool,
    preview_pref_w: Option<f32>,
) -> WorkspaceLayout {
    compute_workspace_layout_with_orientation(
        workspace_w,
        sidebar_visible,
        sidebar_pref_w,
        dual_pane,
        false,
        split_ratio,
        preview_visible,
        preview_pref_w,
    )
}

/// Computes responsive workspace column widths supporting both side-by-side vertical
/// splits and stacked top/bottom horizontal splits.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_workspace_layout_with_orientation(
    workspace_w: f32,
    sidebar_visible: bool,
    sidebar_pref_w: f32,
    dual_pane: bool,
    horizontal_split: bool,
    split_ratio: f32,
    preview_visible: bool,
    preview_pref_w: Option<f32>,
) -> WorkspaceLayout {
    let workspace_w = if workspace_w.is_finite() {
        workspace_w.max(0.0)
    } else {
        0.0
    };

    let splitters_total_w = (if sidebar_visible { SPLITTER_WIDTH } else { 0.0 })
        + (if dual_pane && !horizontal_split {
            SPLITTER_WIDTH
        } else {
            0.0
        })
        + (if preview_visible { SPLITTER_WIDTH } else { 0.0 });

    let min_files_total_w = if dual_pane && !horizontal_split {
        FILE_PANE_MIN_WIDTH * 2.0
    } else {
        FILE_PANE_MIN_WIDTH
    };
    let side_budget_w = (workspace_w - splitters_total_w - min_files_total_w).max(0.0);

    let pref_sidebar_w = if sidebar_visible {
        clamp_sidebar_width(sidebar_pref_w)
    } else {
        0.0
    };

    let raw_pref_preview_w = clamp_preview_width(preview_pref_w).unwrap_or(if dual_pane {
        DEFAULT_PREVIEW_WIDTH_DUAL
    } else {
        DEFAULT_PREVIEW_WIDTH_SINGLE
    });
    let pref_preview_w = if preview_visible {
        raw_pref_preview_w
    } else {
        0.0
    };

    let pref_sides_sum = pref_sidebar_w + pref_preview_w;
    let min_sides_sum = (if sidebar_visible {
        MIN_SIDEBAR_WIDTH
    } else {
        0.0
    }) + (if preview_visible {
        MIN_PREVIEW_WIDTH
    } else {
        0.0
    });
    let sidebar_pref_excess = (pref_sidebar_w - MIN_SIDEBAR_WIDTH).max(0.0);
    let preview_pref_excess = (pref_preview_w - MIN_PREVIEW_WIDTH).max(0.0);
    let total_pref_excess = sidebar_pref_excess + preview_pref_excess;

    let sidebar_w = if !sidebar_visible {
        0.0
    } else if pref_sides_sum <= side_budget_w {
        pref_sidebar_w
    } else if !preview_visible {
        pref_sidebar_w.min(side_budget_w).max(0.0)
    } else if side_budget_w >= min_sides_sum && total_pref_excess > 0.0 {
        MIN_SIDEBAR_WIDTH
            + (side_budget_w - min_sides_sum) * (sidebar_pref_excess / total_pref_excess)
    } else if min_sides_sum > 0.0 {
        side_budget_w * (MIN_SIDEBAR_WIDTH / min_sides_sum)
    } else {
        0.0
    };

    let preview_w = if !preview_visible {
        0.0
    } else if pref_sides_sum <= side_budget_w {
        pref_preview_w
    } else if !sidebar_visible {
        pref_preview_w.min(side_budget_w).max(0.0)
    } else {
        (side_budget_w - sidebar_w).max(0.0)
    };

    let files_area_w = (workspace_w - splitters_total_w - sidebar_w - preview_w).max(0.0);
    let effective_min_pane_w = FILE_PANE_MIN_WIDTH.min(files_area_w / 2.0);
    let clamped_ratio = clamp_pane_split_ratio(split_ratio);

    let primary_w = if dual_pane && !horizontal_split {
        let max_primary = (files_area_w - effective_min_pane_w).max(effective_min_pane_w);
        (files_area_w * clamped_ratio).clamp(effective_min_pane_w, max_primary)
    } else {
        files_area_w
    };
    let secondary_w = if dual_pane && horizontal_split {
        files_area_w
    } else if dual_pane {
        (files_area_w - primary_w).max(0.0)
    } else {
        0.0
    };

    WorkspaceLayout {
        sidebar_w,
        primary_w,
        secondary_w,
        preview_w,
        files_area_w,
    }
}

/// Applies a horizontal drag delta to the sidebar width, clamped to `180..=400px`.
#[must_use]
pub fn apply_sidebar_drag(start_w: f32, delta_x: f32) -> f32 {
    clamp_sidebar_width(start_w + delta_x)
}

/// Applies a horizontal drag delta to the dual-pane split ratio, clamped to `0.15..=0.85`.
#[must_use]
pub fn apply_dual_pane_drag(start_ratio: f32, files_area_w: f32, delta_x: f32) -> f32 {
    if !files_area_w.is_finite() || files_area_w <= 1.0 {
        return clamp_pane_split_ratio(start_ratio);
    }
    clamp_pane_split_ratio(start_ratio + delta_x / files_area_w)
}

/// Applies a horizontal drag delta to the preview pane width, clamped to `220..=480px`.
#[must_use]
pub fn apply_preview_drag(start_w: f32, delta_x: f32, preview_on_left: bool) -> f32 {
    let candidate = if preview_on_left {
        start_w + delta_x
    } else {
        start_w - delta_x
    };
    clamp_preview_width(Some(candidate)).unwrap_or(MIN_PREVIEW_WIDTH)
}

/// Applies a vertical drag delta to the docked terminal panel height, clamped to `96..=800px`.
///
/// The splitter sits above the panel, so dragging it up (a negative `delta_y`) grows the panel.
/// Growth is additionally bounded by `files_area_h` so the panel can never take the whole file
/// workspace.
#[must_use]
pub fn apply_terminal_drag(start_h: f32, files_area_h: f32, delta_y: f32) -> f32 {
    let start_h = clamp_terminal_height(Some(start_h)).unwrap_or(DEFAULT_TERMINAL_HEIGHT);
    if !files_area_h.is_finite() || files_area_h <= 1.0 {
        return start_h;
    }
    let max_h = (files_area_h * TERMINAL_MAX_SHARE).max(MIN_TERMINAL_HEIGHT);
    clamp_terminal_height(Some(start_h - delta_y)).map_or(start_h, |height| height.min(max_h))
}

/// Computes the rendered height of the docked terminal panel.
///
/// Returns `0.0` when the panel is hidden or the window is too short to give it its minimum
/// height; otherwise the clamped preferred (or default) height, never more than 55% of the height
/// left over after `chrome_h` (title bar, tab strip, toolbar, status bar, …) so the file panes stay
/// usable.
#[must_use]
pub fn compute_terminal_panel_height(
    visible: bool,
    preferred: Option<f32>,
    viewport_h: f32,
    chrome_h: f32,
) -> f32 {
    let available_h = if viewport_h.is_finite() && chrome_h.is_finite() {
        (viewport_h - chrome_h).max(0.0)
    } else {
        0.0
    };
    let max_h = available_h * TERMINAL_MAX_SHARE;
    if !visible || max_h < MIN_TERMINAL_HEIGHT {
        return 0.0;
    }
    clamp_terminal_height(preferred)
        .unwrap_or(DEFAULT_TERMINAL_HEIGHT)
        .min(max_h)
}

/// Applies a horizontal drag delta to a side-docked terminal panel width, clamped to
/// `240..=720px`.
///
/// The splitter sits between the panel and the file panes, so dragging it away from the dock
/// edge grows the panel: to the right for a left dock, to the left for a right dock. Growth is
/// additionally bounded by [`TERMINAL_MAX_SHARE`] of `shared_w`, the width the panel and the
/// file panes together have to split, so the panes never disappear.
#[must_use]
pub fn apply_terminal_side_drag(
    start_w: f32,
    shared_w: f32,
    delta_x: f32,
    docked_left: bool,
) -> f32 {
    let start_w = clamp_terminal_width(Some(start_w)).unwrap_or(DEFAULT_TERMINAL_WIDTH);
    if !shared_w.is_finite() || shared_w <= 1.0 {
        return start_w;
    }
    let candidate = if docked_left {
        start_w + delta_x
    } else {
        start_w - delta_x
    };
    let max_w = (shared_w * TERMINAL_MAX_SHARE).max(MIN_TERMINAL_WIDTH);
    clamp_terminal_width(Some(candidate)).map_or(start_w, |width| width.min(max_w))
}

/// Computes the rendered width of a side-docked terminal panel.
///
/// Returns `0.0` when the panel is hidden, or when the window cannot host it: the panel needs
/// at least [`MIN_TERMINAL_WIDTH`], and the file panes keep at least [`FILE_PANE_MIN_WIDTH`]
/// after the panel and its splitter. Otherwise it returns the clamped preferred (or default)
/// width, never more than [`TERMINAL_MAX_SHARE`] of the width left over.
///
/// `sidebar_w` and `preview_w` are the widths the sidebar and the preview pane already occupy,
/// splitters included, so they are simply taken off `viewport_w`.
#[must_use]
pub fn compute_terminal_side_width(
    visible: bool,
    preferred: Option<f32>,
    viewport_w: f32,
    sidebar_w: f32,
    preview_w: f32,
) -> f32 {
    if !viewport_w.is_finite() || !sidebar_w.is_finite() || !preview_w.is_finite() {
        return 0.0;
    }
    let sides_w = sidebar_w.max(0.0) + preview_w.max(0.0);
    let available_w = (viewport_w - sides_w).max(0.0);
    let max_w = available_w * TERMINAL_MAX_SHARE;
    if !visible || max_w < MIN_TERMINAL_WIDTH {
        return 0.0;
    }
    let width = clamp_terminal_width(preferred)
        .unwrap_or(DEFAULT_TERMINAL_WIDTH)
        .min(max_w);
    if available_w - SPLITTER_WIDTH - width < FILE_PANE_MIN_WIDTH {
        // The window is too narrow for both the panel and a usable file pane: collapse the
        // dock instead of squeezing the panes to a sliver.
        return 0.0;
    }
    width
}

/// Renders a 6px vertical drag splitter matching `ResizeSplitter` in `splitter.slint`.
pub fn render_splitter(
    kind: SplitterKind,
    is_dragging: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let hairline_w = if is_dragging { px(2.0) } else { px(1.0) };
    let hairline_bg = if is_dragging {
        theme.accent_bright()
    } else if theme.is_celestial() {
        gpui_kit::transparent_black()
    } else {
        theme.border_subtle()
    };

    div()
        .id(kind.element_id())
        .role(Role::Splitter)
        .aria_label(kind.label())
        .aria_orientation(Orientation::Vertical)
        .flex()
        .items_center()
        .justify_center()
        .w(px(SPLITTER_WIDTH))
        .h_full()
        .flex_shrink_0()
        .cursor_col_resize()
        .bg(if is_dragging {
            theme.accent_subtle()
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(theme.accent_subtle()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                explorer.begin_splitter_drag(
                    kind,
                    ev.position.x.into(),
                    ev.position.y.into(),
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(div().w(hairline_w).h_full().bg(hairline_bg))
}

/// Renders a 6px horizontal drag splitter between top and bottom stacked panes.
pub fn render_horizontal_splitter(
    is_dragging: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let hairline_h = if is_dragging { px(2.0) } else { px(1.0) };
    let hairline_bg = if is_dragging {
        theme.accent_bright()
    } else if theme.is_celestial() {
        gpui_kit::transparent_black()
    } else {
        theme.border_subtle()
    };

    div()
        .id("splitter-dual-pane-horizontal")
        .role(Role::Splitter)
        .aria_label("Resize top and bottom file panes")
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .h(px(SPLITTER_WIDTH))
        .flex_shrink_0()
        .cursor_row_resize()
        .bg(if is_dragging {
            theme.accent_subtle()
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(theme.accent_subtle()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                explorer.begin_splitter_drag(
                    SplitterKind::DualPane,
                    ev.position.x.into(),
                    ev.position.y.into(),
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(div().h(hairline_h).w_full().bg(hairline_bg))
}

/// Renders the 6px horizontal drag splitter sitting above the docked terminal panel.
pub fn render_terminal_splitter(
    is_dragging: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let hairline_h = if is_dragging { px(2.0) } else { px(1.0) };
    let hairline_bg = if is_dragging {
        theme.accent_bright()
    } else if theme.is_celestial() {
        gpui_kit::transparent_black()
    } else {
        theme.border_subtle()
    };

    div()
        .id(SplitterKind::Terminal.element_id())
        .role(Role::Splitter)
        .aria_label(SplitterKind::Terminal.label())
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .h(px(SPLITTER_WIDTH))
        .flex_shrink_0()
        .cursor_row_resize()
        .bg(if is_dragging {
            theme.accent_subtle()
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(theme.accent_subtle()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                explorer.begin_splitter_drag(
                    SplitterKind::Terminal,
                    ev.position.x.into(),
                    ev.position.y.into(),
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(div().h(hairline_h).w_full().bg(hairline_bg))
}

/// Renders the 6px vertical drag splitter between a side-docked terminal panel and the file
/// panes.
///
/// Same affordances as [`render_splitter`] — column resize cursor, hover accent, hairline and a
/// `Role::Splitter` with an orientation — but it starts a [`SplitterKind::TerminalSide`] drag so
/// the panel width, not a pane width, follows the pointer.
pub fn render_terminal_side_splitter(
    is_dragging: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let hairline_w = if is_dragging { px(2.0) } else { px(1.0) };
    let hairline_bg = if is_dragging {
        theme.accent_bright()
    } else if theme.is_celestial() {
        gpui_kit::transparent_black()
    } else {
        theme.border_subtle()
    };

    div()
        .id(SplitterKind::TerminalSide.element_id())
        .role(Role::Splitter)
        .aria_label(SplitterKind::TerminalSide.label())
        .aria_orientation(Orientation::Vertical)
        .flex()
        .items_center()
        .justify_center()
        .w(px(SPLITTER_WIDTH))
        .h_full()
        .flex_shrink_0()
        .cursor_col_resize()
        .bg(if is_dragging {
            theme.accent_subtle()
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(theme.accent_subtle()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                explorer.begin_splitter_drag(
                    SplitterKind::TerminalSide,
                    ev.position.x.into(),
                    ev.position.y.into(),
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(div().w(hairline_w).h_full().bg(hairline_bg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyx_config::{
        DEFAULT_TERMINAL_HEIGHT, DEFAULT_TERMINAL_WIDTH, MAX_PANE_SPLIT_RATIO, MAX_PREVIEW_WIDTH,
        MAX_SIDEBAR_WIDTH, MAX_TERMINAL_HEIGHT, MAX_TERMINAL_WIDTH, MIN_PANE_SPLIT_RATIO,
        MIN_PREVIEW_WIDTH, MIN_SIDEBAR_WIDTH, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH, PreviewSide,
    };

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct WorkspaceSlots {
        after_sidebar_x: f32,
        files_x: f32,
        preview_x: f32,
        preview_splitter_x: f32,
    }

    fn compute_workspace_slots(
        layout: WorkspaceLayout,
        sidebar_visible: bool,
        dual_pane: bool,
        preview_visible: bool,
        preview_side: PreviewSide,
    ) -> WorkspaceSlots {
        let after_sidebar_x = if sidebar_visible {
            layout.sidebar_w + SPLITTER_WIDTH
        } else {
            0.0
        };
        let files_total_w = layout.files_area_w + if dual_pane { SPLITTER_WIDTH } else { 0.0 };
        let preview_on_left = preview_side == PreviewSide::Left;
        let files_x = if preview_visible && preview_on_left {
            after_sidebar_x + layout.preview_w + SPLITTER_WIDTH
        } else {
            after_sidebar_x
        };
        let preview_x = if preview_on_left {
            after_sidebar_x
        } else {
            files_x + files_total_w + SPLITTER_WIDTH
        };
        let preview_splitter_x = if preview_on_left {
            after_sidebar_x + layout.preview_w
        } else {
            files_x + files_total_w
        };
        WorkspaceSlots {
            after_sidebar_x,
            files_x,
            preview_x,
            preview_splitter_x,
        }
    }

    #[test]
    fn drag_helpers_clamp_to_onyx_config_bounds() {
        assert!((apply_sidebar_drag(226.0, -500.0) - MIN_SIDEBAR_WIDTH).abs() < 1e-4);
        assert!((apply_sidebar_drag(226.0, 500.0) - MAX_SIDEBAR_WIDTH).abs() < 1e-4);
        assert!((apply_sidebar_drag(226.0, 24.0) - 250.0).abs() < 1e-4);

        assert!((apply_dual_pane_drag(0.5, 1000.0, -900.0) - MIN_PANE_SPLIT_RATIO).abs() < 1e-4);
        assert!((apply_dual_pane_drag(0.5, 1000.0, 900.0) - MAX_PANE_SPLIT_RATIO).abs() < 1e-4);
        assert!((apply_dual_pane_drag(0.5, 1000.0, 100.0) - 0.6).abs() < 1e-4);

        assert!((apply_preview_drag(310.0, 500.0, false) - MIN_PREVIEW_WIDTH).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, -500.0, false) - MAX_PREVIEW_WIDTH).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, 50.0, true) - 360.0).abs() < 1e-4);
    }

    #[test]
    fn workspace_layout_distributes_dual_pane_and_sidebar() {
        let layout = compute_workspace_layout(1200.0, true, 240.0, true, 0.5, false, None);
        assert!((layout.sidebar_w - 240.0).abs() < 1e-4);
        assert!((layout.preview_w - 0.0).abs() < 1e-4);
        let expected_files = 1200.0 - 240.0 - SPLITTER_WIDTH * 2.0;
        assert!((layout.files_area_w - expected_files).abs() < 1e-4);
        assert!((layout.primary_w - expected_files * 0.5).abs() < 1e-4);
        assert!((layout.secondary_w - expected_files * 0.5).abs() < 1e-4);
    }

    #[test]
    fn workspace_layout_respects_min_pane_width_under_extreme_ratio() {
        let layout = compute_workspace_layout(800.0, false, 226.0, true, 0.15, false, None);
        assert!(layout.primary_w >= FILE_PANE_MIN_WIDTH);
        assert!(layout.secondary_w >= FILE_PANE_MIN_WIDTH);
    }

    #[test]
    fn preview_drag_direction_and_clamping_for_both_dock_sides() {
        // Docked Right: dragging left (negative delta) widens preview, dragging right narrows it.
        assert!((apply_preview_drag(310.0, -50.0, false) - 360.0).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, 50.0, false) - 260.0).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, -500.0, false) - MAX_PREVIEW_WIDTH).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, 500.0, false) - MIN_PREVIEW_WIDTH).abs() < 1e-4);

        // Docked Left: dragging right (positive delta) widens preview, dragging left narrows it.
        assert!((apply_preview_drag(310.0, 50.0, true) - 360.0).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, -50.0, true) - 260.0).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, 500.0, true) - MAX_PREVIEW_WIDTH).abs() < 1e-4);
        assert!((apply_preview_drag(310.0, -500.0, true) - MIN_PREVIEW_WIDTH).abs() < 1e-4);
    }

    #[test]
    fn workspace_slots_place_preview_left_and_right_contiguously() {
        let workspace_w = 1400.0;
        let layout =
            compute_workspace_layout(workspace_w, true, 240.0, true, 0.5, true, Some(300.0));
        assert!((layout.sidebar_w - 240.0).abs() < 1e-4);
        assert!((layout.preview_w - 300.0).abs() < 1e-4);

        let files_total_w = layout.files_area_w + SPLITTER_WIDTH;
        let right = compute_workspace_slots(layout, true, true, true, PreviewSide::Right);
        assert!((right.after_sidebar_x - (240.0 + SPLITTER_WIDTH)).abs() < 1e-4);
        assert!((right.files_x - right.after_sidebar_x).abs() < 1e-4);
        assert!((right.preview_splitter_x - (right.files_x + files_total_w)).abs() < 1e-4);
        assert!((right.preview_x - (right.preview_splitter_x + SPLITTER_WIDTH)).abs() < 1e-4);
        assert!((right.preview_x + layout.preview_w - workspace_w).abs() < 1e-4);

        let left = compute_workspace_slots(layout, true, true, true, PreviewSide::Left);
        assert!((left.after_sidebar_x - (240.0 + SPLITTER_WIDTH)).abs() < 1e-4);
        assert!((left.preview_x - left.after_sidebar_x).abs() < 1e-4);
        assert!((left.preview_splitter_x - (left.preview_x + layout.preview_w)).abs() < 1e-4);
        assert!((left.files_x - (left.preview_splitter_x + SPLITTER_WIDTH)).abs() < 1e-4);
        assert!((left.files_x + files_total_w - workspace_w).abs() < 1e-4);

        // Without sidebar, left-docked preview starts at x = 0.
        let no_sidebar_layout =
            compute_workspace_layout(1000.0, false, 240.0, false, 0.5, true, Some(280.0));
        let left_no_sidebar =
            compute_workspace_slots(no_sidebar_layout, false, false, true, PreviewSide::Left);
        assert!((left_no_sidebar.preview_x - 0.0).abs() < 1e-4);
        assert!((left_no_sidebar.preview_splitter_x - 280.0).abs() < 1e-4);
        assert!((left_no_sidebar.files_x - (280.0 + SPLITTER_WIDTH)).abs() < 1e-4);
        assert!((left_no_sidebar.files_x + no_sidebar_layout.files_area_w - 1000.0).abs() < 1e-4);
    }

    #[test]
    fn horizontal_split_gives_both_panes_full_files_area_width() {
        let layout = compute_workspace_layout_with_orientation(
            1200.0, true, 240.0, true, true, 0.4, false, None,
        );
        let expected_files = 1200.0 - 240.0 - SPLITTER_WIDTH;
        assert!((layout.files_area_w - expected_files).abs() < 1e-4);
        assert!((layout.primary_w - expected_files).abs() < 1e-4);
        assert!((layout.secondary_w - expected_files).abs() < 1e-4);
    }

    #[test]
    fn terminal_drag_clamps_to_onyx_config_bounds() {
        assert!(
            (apply_terminal_drag(240.0, 2000.0, -10_000.0) - MAX_TERMINAL_HEIGHT).abs() < 1e-4,
            "dragging far up stops at the configured maximum height"
        );
        assert!(
            (apply_terminal_drag(240.0, 2000.0, 10_000.0) - MIN_TERMINAL_HEIGHT).abs() < 1e-4,
            "dragging far down stops at the configured minimum height"
        );
        // Growth never exceeds the file-pane budget even when the config bound would allow more.
        assert!((apply_terminal_drag(240.0, 400.0, -10_000.0) - 220.0).abs() < 1e-4);
        // A degenerate workspace keeps the captured height instead of collapsing it.
        assert!((apply_terminal_drag(240.0, 0.0, -60.0) - 240.0).abs() < 1e-4);
    }

    #[test]
    fn terminal_drag_direction_grows_when_the_splitter_moves_up() {
        // Moving the splitter up (negative delta) reveals more terminal.
        assert!((apply_terminal_drag(240.0, 900.0, -40.0) - 280.0).abs() < 1e-4);
        // Moving it down shrinks the panel again.
        assert!((apply_terminal_drag(240.0, 900.0, 60.0) - 180.0).abs() < 1e-4);
    }

    #[test]
    fn terminal_side_drag_clamps_and_follows_the_dock_side() {
        // Left dock: dragging right grows the panel, dragging left shrinks it.
        assert!((apply_terminal_side_drag(380.0, 1200.0, 40.0, true) - 420.0).abs() < 1e-4);
        assert!((apply_terminal_side_drag(380.0, 1200.0, -40.0, true) - 340.0).abs() < 1e-4);
        // Right dock: the splitter sits on the panel's left, so the signs flip.
        assert!((apply_terminal_side_drag(380.0, 1200.0, -40.0, false) - 420.0).abs() < 1e-4);
        assert!((apply_terminal_side_drag(380.0, 1200.0, 40.0, false) - 340.0).abs() < 1e-4);

        // Config bounds win over a runaway drag in both directions.
        assert!(
            (apply_terminal_side_drag(380.0, 2000.0, 10_000.0, true) - MAX_TERMINAL_WIDTH).abs()
                < 1e-4
        );
        assert!(
            (apply_terminal_side_drag(380.0, 2000.0, -10_000.0, true) - MIN_TERMINAL_WIDTH).abs()
                < 1e-4
        );
        // The 55% cap of the shared width applies even when the config bound would allow more.
        assert!((apply_terminal_side_drag(380.0, 600.0, 10_000.0, true) - 330.0).abs() < 1e-4);
        // A degenerate workspace keeps the captured width instead of collapsing it.
        assert!((apply_terminal_side_drag(380.0, 0.0, -60.0, true) - 380.0).abs() < 1e-4);
    }

    #[test]
    fn terminal_side_width_hides_narrow_windows_and_caps_wide_ones() {
        // Hidden panel, or one the window cannot host, takes no width.
        assert!(compute_terminal_side_width(false, Some(380.0), 1400.0, 0.0, 0.0).abs() < 1e-4);

        // A roomy window gives the panel its preference.
        assert!(
            (compute_terminal_side_width(true, Some(380.0), 1400.0, 226.0 + SPLITTER_WIDTH, 0.0)
                - 380.0)
                .abs()
                < 1e-4
        );
        // A missing preference falls back to the config default.
        assert!(
            (compute_terminal_side_width(true, None, 1400.0, 0.0, 0.0) - DEFAULT_TERMINAL_WIDTH)
                .abs()
                < 1e-4
        );

        // 55% of the space left after the sidebar caps a very wide preference.
        let sidebar_w = 226.0 + SPLITTER_WIDTH;
        let capped =
            compute_terminal_side_width(true, Some(MAX_TERMINAL_WIDTH), 1000.0, sidebar_w, 0.0);
        assert!((capped - (1000.0 - sidebar_w) * 0.55).abs() < 1e-4);

        // Too narrow for a panel plus a usable file pane: the dock collapses instead of
        // squeezing the panes (sidebar + preview eat most of a 900px window).
        assert!(
            compute_terminal_side_width(
                true,
                None,
                900.0,
                226.0 + SPLITTER_WIDTH,
                310.0 + SPLITTER_WIDTH
            )
            .abs()
                < 1e-4
        );
        // Non-finite geometry never yields a NaN width.
        assert!(compute_terminal_side_width(true, None, f32::NAN, 0.0, 0.0).abs() < 1e-4);
        assert!(compute_terminal_side_width(true, None, 1400.0, f32::NAN, 0.0).abs() < 1e-4);
    }

    #[test]
    fn terminal_panel_height_hides_when_short_and_caps_on_tall_windows() {
        assert!(
            compute_terminal_panel_height(false, Some(300.0), 1200.0, 178.0).abs() < 1e-4,
            "a hidden panel takes no height"
        );
        assert!(
            (compute_terminal_panel_height(true, Some(300.0), 1200.0, 178.0) - 300.0).abs() < 1e-4
        );
        assert!(
            (compute_terminal_panel_height(true, None, 1200.0, 178.0) - DEFAULT_TERMINAL_HEIGHT)
                .abs()
                < 1e-4,
            "a missing preference falls back to the config default"
        );
        assert!(
            (compute_terminal_panel_height(true, Some(10.0), 1200.0, 178.0) - MIN_TERMINAL_HEIGHT)
                .abs()
                < 1e-4,
            "a tiny preference is raised to the minimum height"
        );

        // 55% of the available height on a tall window keeps the file panes workable.
        let tall = compute_terminal_panel_height(true, Some(MAX_TERMINAL_HEIGHT), 1200.0, 178.0);
        assert!((tall - (1200.0 - 178.0) * 0.55).abs() < 1e-4);

        // Too short for even the minimum height: the panel hides instead of squeezing the panes.
        assert!(compute_terminal_panel_height(true, None, 300.0, 178.0).abs() < 1e-4);
        // A non-finite viewport degrades to hidden rather than a NaN height.
        assert!(compute_terminal_panel_height(true, None, f32::NAN, 178.0).abs() < 1e-4);
    }
}
