//! Time-based easing primitives for tab close/open transitions and modal fades.
//!
//! Frame pumping runs via `window.on_next_frame` only while an animation is
//! active so idle CPU usage stays at zero.

use gpui_kit::SharedString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Collapse duration for a closing tab slot.
pub(crate) const TAB_CLOSE_DURATION: Duration = Duration::from_millis(160);
/// Expand duration for a newly opened tab slot.
pub(crate) const TAB_OPEN_DURATION: Duration = Duration::from_millis(150);
/// Subtle entrance fade/settle duration for floating overlays and dialogs.
pub(crate) const MODAL_FADE_DURATION: Duration = Duration::from_millis(120);
/// Springy pickup lift duration when a drag operation arms.
pub(crate) const DRAG_PICKUP_DURATION: Duration = Duration::from_millis(150);
/// Shrink-into-target duration when dropping dragged items onto a destination.
pub(crate) const DROP_TUCK_DURATION: Duration = Duration::from_millis(240);
/// Duration for a move/drop confirmation pill sweep.
pub(crate) const DROP_FEEDBACK_DURATION: Duration = Duration::from_millis(520);
/// Duration for the Recycle Bin empty confirmation & sidebar sweep.
pub(crate) const RECYCLE_EMPTY_DURATION: Duration = Duration::from_millis(680);
/// Slide-in entrance duration for newly expanded inline tree children (`treeSlideIn`).
pub(crate) const TREE_SLIDE_DURATION: Duration = Duration::from_millis(160);
/// Pop-in entrance duration for newly landed/created items (`landPop`).
pub(crate) const LAND_POP_DURATION: Duration = Duration::from_millis(280);
/// Drop-target absorption pulse duration (`absorbPulse`).
pub(crate) const DROP_ABSORB_PULSE_DURATION: Duration = Duration::from_millis(380);
/// Entrance slide/fade duration for the floating transfer card (`transferIn`).
pub(crate) const TRANSFER_IN_DURATION: Duration = Duration::from_millis(240);
/// Collapse/expand slide duration for the left sidebar.
pub(crate) const SIDEBAR_SLIDE_DURATION: Duration = Duration::from_millis(200);
/// Rotation duration for tree disclosure chevrons (`0deg -> 90deg`).
pub(crate) const TREE_CHEVRON_DURATION: Duration = Duration::from_millis(180);

/// Exact `cubic-bezier(0.22, 1.0, 0.36, 1.0)` curve used throughout `newUI.html`.
///
/// Solved via 4 Newton-Raphson iterations on `B_x(u) = t`, zero allocations.
#[must_use]
pub(crate) fn ease_plasma(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x <= 0.0 || x >= 1.0 {
        return x;
    }
    // P1 = (0.22, 1.0), P2 = (0.36, 1.0)
    const X1: f32 = 0.22;
    const X2: f32 = 0.36;
    const AX: f32 = 1.0 - 3.0 * X2 + 3.0 * X1;
    const BX: f32 = 3.0 * X2 - 6.0 * X1;
    const CX: f32 = 3.0 * X1;

    let mut u = x;
    for _ in 0..4 {
        let bx = ((AX * u + BX) * u + CX) * u;
        let dx = (3.0 * AX * u + 2.0 * BX) * u + CX;
        if dx.abs() < 1e-5 {
            break;
        }
        u = (u - (bx - x) / dx).clamp(0.0, 1.0);
    }

    // y1 = 1.0, y2 = 1.0 => B_y(u) = 3*u^2*(1-u) + 3*u*(1-u)^2 + u^3 = 1 - (1 - u)^3
    1.0 - (1.0 - u).powi(3)
}

/// Smooth quadratic ease-in-out curve for the Transfer-Dock shimmer sweep.
#[must_use]
pub(crate) fn ease_in_out_quad(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        2.0 * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(2) * 0.5
    }
}

/// Smooth cubic ease-out curve in `0.0..=1.0`.
#[must_use]
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

/// Subtle overshoot ease-out curve for tactile drag pickup lift.
#[must_use]
pub(crate) fn ease_out_back(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    let c1 = 1.70158_f32;
    let c3 = c1 + 1.0;
    1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
}

/// Frame-rate-independent exponential spring follower for cursor-tracked ghosts.
#[must_use]
pub(crate) fn spring_follow(current: f32, target: f32, dt_secs: f32, stiffness: f32) -> f32 {
    let factor = 1.0 - (-stiffness * dt_secs.max(0.0)).exp();
    current + (target - current) * factor
}

/// Visual ghost state for a tab currently collapsing out of the tab strip.
#[derive(Debug, Clone)]
pub(crate) struct ClosingTabAnim {
    pub tab_id: u64,
    pub slot_index: usize,
    pub title: SharedString,
    pub is_active: bool,
    pub started_at: Instant,
}

impl ClosingTabAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / TAB_CLOSE_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= TAB_CLOSE_DURATION
    }
}

/// Visual state for a newly opened tab expanding into the tab strip.
#[derive(Debug, Clone)]
pub(crate) struct OpeningTabAnim {
    pub tab_id: u64,
    pub started_at: Instant,
}

impl OpeningTabAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / TAB_OPEN_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= TAB_OPEN_DURATION
    }
}

/// Category of transient action-feedback pill / sweep animation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionFeedbackKind {
    DropConfirm,
    RecycleAdded,
    RecycleEmptied,
}

/// Visual state for a transient confirmation pill and optional sidebar sweep.
#[derive(Debug, Clone)]
pub(crate) struct ActionFeedbackAnim {
    pub kind: ActionFeedbackKind,
    pub label: SharedString,
    pub started_at: Instant,
    pub duration: Duration,
}

impl ActionFeedbackAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= self.duration
    }
}

/// Visual state for a dropped icon tucking/shrinking into its destination.
#[derive(Debug, Clone)]
pub(crate) struct DropTuckAnim {
    pub source: PathBuf,
    pub is_dir: bool,
    pub from: (f32, f32),
    pub tilt_deg: f32,
    pub started_at: Instant,
}

impl DropTuckAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / DROP_TUCK_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= DROP_TUCK_DURATION
    }
}

/// Smooth collapse/expand slide state for the left sidebar (`200ms`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct SidebarSlideAnim {
    pub opening: bool,
    pub started_at: Instant,
}

impl SidebarSlideAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / SIDEBAR_SLIDE_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= SIDEBAR_SLIDE_DURATION
    }
}

/// Smooth `0deg <-> 90deg` rotation state for an inline tree disclosure chevron (`180ms`).
#[derive(Debug, Clone)]
pub(crate) struct TreeChevronAnim {
    pub path: PathBuf,
    pub expanding: bool,
    pub started_at: Instant,
}

impl TreeChevronAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / TREE_CHEVRON_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= TREE_CHEVRON_DURATION
    }
}

/// Visual state for children sliding into view when expanding an inline tree folder (`treeSlideIn`).
#[derive(Debug, Clone)]
pub(crate) struct TreeExpandAnim {
    pub parent_path: PathBuf,
    pub started_at: Instant,
}

impl TreeExpandAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / TREE_SLIDE_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= TREE_SLIDE_DURATION
    }
}

/// Visual state for newly pasted, moved, or created items popping into view (`landPop`).
#[derive(Debug, Clone)]
pub(crate) struct LandPopAnim {
    pub paths: Vec<PathBuf>,
    pub started_at: Instant,
}

impl LandPopAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / LAND_POP_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= LAND_POP_DURATION
    }
}

/// Visual state for a folder/pane target pulsing when absorbing a drop (`absorbPulse`).
#[derive(Debug, Clone)]
pub(crate) struct AbsorbPulseAnim {
    pub target_path: PathBuf,
    pub started_at: Instant,
}

impl AbsorbPulseAnim {
    #[must_use]
    pub(crate) fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started_at);
        (elapsed.as_secs_f32() / DROP_ABSORB_PULSE_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    #[must_use]
    pub(crate) fn is_finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) >= DROP_ABSORB_PULSE_DURATION
    }
}

/// Active UI transition registry tracked on [`crate::explorer::OnyxExplorer`].
#[derive(Debug, Default)]
pub(crate) struct UiAnimations {
    pub closing_tabs: Vec<ClosingTabAnim>,
    pub opening_tabs: Vec<OpeningTabAnim>,
    pub modal_opened_at: Option<Instant>,
    pub transfer_opened_at: Option<Instant>,
    pub action_feedback: Option<ActionFeedbackAnim>,
    pub drop_tuck: Option<DropTuckAnim>,
    pub sidebar_slide: Option<SidebarSlideAnim>,
    pub tree_chevrons: Vec<TreeChevronAnim>,
    pub tree_expands: Vec<TreeExpandAnim>,
    pub land_pops: Vec<LandPopAnim>,
    pub absorb_pulses: Vec<AbsorbPulseAnim>,
}

impl UiAnimations {
    pub(crate) fn start_tab_close(
        &mut self,
        tab_id: u64,
        slot_index: usize,
        title: impl Into<SharedString>,
        is_active: bool,
    ) {
        self.opening_tabs.retain(|t| t.tab_id != tab_id);
        self.closing_tabs.retain(|t| t.tab_id != tab_id);
        self.closing_tabs.push(ClosingTabAnim {
            tab_id,
            slot_index,
            title: title.into(),
            is_active,
            started_at: Instant::now(),
        });
    }

    pub(crate) fn start_tab_open(&mut self, tab_id: u64) {
        self.opening_tabs.retain(|t| t.tab_id != tab_id);
        self.opening_tabs.push(OpeningTabAnim {
            tab_id,
            started_at: Instant::now(),
        });
    }

    pub(crate) fn trigger_modal_open(&mut self) {
        self.modal_opened_at = Some(Instant::now());
    }

    pub(crate) fn trigger_transfer_open(&mut self) {
        self.transfer_opened_at = Some(Instant::now());
    }

    pub(crate) fn trigger_drop_confirm(&mut self, label: impl Into<SharedString>) {
        self.action_feedback = Some(ActionFeedbackAnim {
            kind: ActionFeedbackKind::DropConfirm,
            label: label.into(),
            started_at: Instant::now(),
            duration: DROP_FEEDBACK_DURATION,
        });
    }

    pub(crate) fn trigger_recycle_added(&mut self, count: usize) {
        let label = if count == 1 {
            "Moved 1 item to Recycle Bin".to_string()
        } else {
            format!("Moved {count} items to Recycle Bin")
        };
        self.action_feedback = Some(ActionFeedbackAnim {
            kind: ActionFeedbackKind::RecycleAdded,
            label: label.into(),
            started_at: Instant::now(),
            duration: DROP_FEEDBACK_DURATION,
        });
    }

    pub(crate) fn trigger_recycle_emptied(&mut self) {
        self.action_feedback = Some(ActionFeedbackAnim {
            kind: ActionFeedbackKind::RecycleEmptied,
            label: "Recycle Bin emptied".into(),
            started_at: Instant::now(),
            duration: RECYCLE_EMPTY_DURATION,
        });
    }

    pub(crate) fn trigger_drop_tuck(
        &mut self,
        source: PathBuf,
        is_dir: bool,
        from: (f32, f32),
        tilt_deg: f32,
    ) {
        self.drop_tuck = Some(DropTuckAnim {
            source,
            is_dir,
            from,
            tilt_deg,
            started_at: Instant::now(),
        });
    }

    pub(crate) fn trigger_sidebar_slide(&mut self, opening: bool) {
        self.sidebar_slide = Some(SidebarSlideAnim {
            opening,
            started_at: Instant::now(),
        });
    }

    #[must_use]
    pub(crate) fn sidebar_width_factor(
        &self,
        visible: bool,
        now: Instant,
        reduced_motion: bool,
    ) -> f32 {
        if reduced_motion {
            return if visible { 1.0 } else { 0.0 };
        }
        if let Some(anim) = &self.sidebar_slide
            && !anim.is_finished(now)
        {
            let eased = ease_plasma(anim.progress(now));
            return if anim.opening { eased } else { 1.0 - eased };
        }
        if visible { 1.0 } else { 0.0 }
    }

    pub(crate) fn trigger_tree_chevron(&mut self, path: PathBuf, expanding: bool) {
        self.tree_chevrons.retain(|a| a.path != path);
        self.tree_chevrons.push(TreeChevronAnim {
            path,
            expanding,
            started_at: Instant::now(),
        });
    }

    #[must_use]
    pub(crate) fn tree_chevron_angle_rad(
        &self,
        path: &Path,
        expanded: bool,
        now: Instant,
        reduced_motion: bool,
    ) -> f32 {
        let target = if expanded {
            std::f32::consts::FRAC_PI_2
        } else {
            0.0
        };
        if reduced_motion {
            return target;
        }
        if let Some(anim) = self
            .tree_chevrons
            .iter()
            .find(|anim| !anim.is_finished(now) && anim.path == path)
        {
            let eased = ease_plasma(anim.progress(now));
            if anim.expanding {
                eased * std::f32::consts::FRAC_PI_2
            } else {
                (1.0 - eased) * std::f32::consts::FRAC_PI_2
            }
        } else {
            target
        }
    }

    pub(crate) fn trigger_tree_expand(&mut self, parent_path: PathBuf) {
        self.tree_expands.retain(|a| a.parent_path != parent_path);
        self.tree_expands.push(TreeExpandAnim {
            parent_path,
            started_at: Instant::now(),
        });
    }

    #[must_use]
    pub(crate) fn tree_child_slide_progress(&self, entry_path: &Path, now: Instant) -> Option<f32> {
        let parent = entry_path.parent()?;
        self.tree_expands
            .iter()
            .find(|anim| !anim.is_finished(now) && anim.parent_path == parent)
            .map(|anim| ease_plasma(anim.progress(now)))
    }

    pub(crate) fn trigger_land_pop(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let paths: Vec<PathBuf> = paths.into_iter().take(64).collect();
        if paths.is_empty() {
            return;
        }
        self.land_pops.push(LandPopAnim {
            paths,
            started_at: Instant::now(),
        });
    }

    #[must_use]
    pub(crate) fn land_pop_progress(&self, entry_path: &Path, now: Instant) -> Option<f32> {
        let parent = entry_path.parent();
        self.land_pops
            .iter()
            .filter(|anim| !anim.is_finished(now))
            .find(|anim| {
                anim.paths
                    .iter()
                    .any(|p| p == entry_path || parent.is_some_and(|par| p == par))
            })
            .map(|anim| ease_plasma(anim.progress(now)))
    }

    pub(crate) fn trigger_absorb_pulse(&mut self, target_path: PathBuf) {
        self.absorb_pulses.retain(|a| a.target_path != target_path);
        self.absorb_pulses.push(AbsorbPulseAnim {
            target_path,
            started_at: Instant::now(),
        });
    }

    #[must_use]
    pub(crate) fn absorb_pulse_intensity(&self, path: &Path, now: Instant) -> Option<f32> {
        self.absorb_pulses
            .iter()
            .find(|anim| !anim.is_finished(now) && anim.target_path == path)
            .map(|anim| {
                let raw = anim.progress(now);
                if raw < 0.40 {
                    ease_plasma(raw / 0.40)
                } else {
                    (1.0 - ease_plasma((raw - 0.40) / 0.60)).clamp(0.0, 1.0)
                }
            })
    }

    #[must_use]
    pub(crate) fn active_drop_tuck(&self, now: Instant) -> Option<(&DropTuckAnim, f32)> {
        self.drop_tuck
            .as_ref()
            .filter(|anim| !anim.is_finished(now))
            .map(|anim| (anim, anim.progress(now)))
    }

    #[must_use]
    pub(crate) fn active_feedback(&self, now: Instant) -> Option<(&ActionFeedbackAnim, f32)> {
        self.action_feedback
            .as_ref()
            .filter(|anim| !anim.is_finished(now))
            .map(|anim| (anim, anim.progress(now)))
    }

    #[must_use]
    pub(crate) fn recycle_empty_progress(&self, now: Instant) -> Option<f32> {
        self.active_feedback(now)
            .filter(|(anim, _)| anim.kind == ActionFeedbackKind::RecycleEmptied)
            .map(|(_, t)| t)
    }

    #[must_use]
    pub(crate) fn modal_progress(&self, now: Instant) -> f32 {
        let Some(started_at) = self.modal_opened_at else {
            return 1.0;
        };
        let elapsed = now.saturating_duration_since(started_at);
        let raw = (elapsed.as_secs_f32() / MODAL_FADE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        ease_plasma(raw)
    }

    #[must_use]
    pub(crate) fn transfer_progress(&self, now: Instant) -> f32 {
        let Some(started_at) = self.transfer_opened_at else {
            return 1.0;
        };
        let elapsed = now.saturating_duration_since(started_at);
        let raw = (elapsed.as_secs_f32() / TRANSFER_IN_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        ease_plasma(raw)
    }

    #[must_use]
    pub(crate) fn opening_factor(&self, tab_id: u64, now: Instant) -> Option<f32> {
        self.opening_tabs
            .iter()
            .find(|anim| anim.tab_id == tab_id && !anim.is_finished(now))
            .map(|anim| ease_plasma(anim.progress(now)))
    }

    #[must_use]
    pub(crate) fn is_active(&self, now: Instant) -> bool {
        self.closing_tabs.iter().any(|t| !t.is_finished(now))
            || self.opening_tabs.iter().any(|t| !t.is_finished(now))
            || self
                .modal_opened_at
                .is_some_and(|start| now.saturating_duration_since(start) < MODAL_FADE_DURATION)
            || self
                .transfer_opened_at
                .is_some_and(|start| now.saturating_duration_since(start) < TRANSFER_IN_DURATION)
            || self
                .action_feedback
                .as_ref()
                .is_some_and(|anim| !anim.is_finished(now))
            || self
                .drop_tuck
                .as_ref()
                .is_some_and(|anim| !anim.is_finished(now))
            || self
                .sidebar_slide
                .as_ref()
                .is_some_and(|anim| !anim.is_finished(now))
            || self.tree_chevrons.iter().any(|t| !t.is_finished(now))
            || self.tree_expands.iter().any(|t| !t.is_finished(now))
            || self.land_pops.iter().any(|t| !t.is_finished(now))
            || self.absorb_pulses.iter().any(|t| !t.is_finished(now))
    }

    pub(crate) fn prune_finished(&mut self, now: Instant) {
        self.closing_tabs.retain(|t| !t.is_finished(now));
        self.opening_tabs.retain(|t| !t.is_finished(now));
        if self
            .modal_opened_at
            .is_some_and(|start| now.saturating_duration_since(start) >= MODAL_FADE_DURATION)
        {
            self.modal_opened_at = None;
        }
        if self
            .transfer_opened_at
            .is_some_and(|start| now.saturating_duration_since(start) >= TRANSFER_IN_DURATION)
        {
            self.transfer_opened_at = None;
        }
        if self
            .action_feedback
            .as_ref()
            .is_some_and(|anim| anim.is_finished(now))
        {
            self.action_feedback = None;
        }
        if self
            .drop_tuck
            .as_ref()
            .is_some_and(|anim| anim.is_finished(now))
        {
            self.drop_tuck = None;
        }
        if self
            .sidebar_slide
            .as_ref()
            .is_some_and(|anim| anim.is_finished(now))
        {
            self.sidebar_slide = None;
        }
        self.tree_chevrons.retain(|t| !t.is_finished(now));
        self.tree_expands.retain(|t| !t.is_finished(now));
        self.land_pops.retain(|t| !t.is_finished(now));
        self.absorb_pulses.retain(|t| !t.is_finished(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_cubic_bounds_and_monotonicity() {
        assert_eq!(ease_out_cubic(-0.5), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(1.5), 1.0);
        assert!(ease_out_cubic(0.5) > 0.5);
        assert!(ease_out_cubic(0.25) < ease_out_cubic(0.75));
    }

    #[test]
    fn closing_and_opening_anims_advance_and_prune() {
        let base = Instant::now();
        let mut anims = UiAnimations {
            closing_tabs: vec![ClosingTabAnim {
                tab_id: 7,
                slot_index: 1,
                title: "Docs".into(),
                is_active: false,
                started_at: base,
            }],
            opening_tabs: vec![OpeningTabAnim {
                tab_id: 9,
                started_at: base,
            }],
            modal_opened_at: Some(base),
            action_feedback: None,
            drop_tuck: None,
            ..UiAnimations::default()
        };

        let mid = base + Duration::from_millis(80);
        assert!(anims.is_active(mid));
        assert!(anims.closing_tabs[0].progress(mid) > 0.0);
        assert!(anims.closing_tabs[0].progress(mid) < 1.0);
        assert!(anims.opening_factor(9, mid).is_some());
        assert!(anims.modal_progress(mid) > 0.5);
        assert!(anims.modal_progress(mid) < 1.0);

        let end = base + Duration::from_millis(200);
        assert!(!anims.is_active(end));
        anims.prune_finished(end);
        assert!(anims.closing_tabs.is_empty());
        assert!(anims.opening_tabs.is_empty());
        assert!(anims.modal_opened_at.is_none());
        assert_eq!(anims.modal_progress(end), 1.0);
    }

    #[test]
    fn ease_out_back_and_spring_follow_behave_smoothly() {
        assert_eq!(ease_out_back(0.0), 0.0);
        assert!((ease_out_back(1.0) - 1.0).abs() < 1e-5);
        assert!(ease_out_back(0.6) > 1.0);

        let next = spring_follow(0.0, 100.0, 0.016, 34.0);
        assert!(next > 35.0 && next < 60.0);
        assert_eq!(spring_follow(100.0, 100.0, 0.016, 34.0), 100.0);
    }

    #[test]
    fn action_feedback_lifecycle_and_recycle_sweep() {
        let mut anims = UiAnimations::default();
        anims.trigger_recycle_emptied();
        let start = anims.action_feedback.as_ref().map(|a| a.started_at);
        assert!(start.is_some());
        if let Some(t0) = start {
            assert!(anims.is_active(t0));
            assert!(
                anims
                    .recycle_empty_progress(t0 + Duration::from_millis(120))
                    .is_some()
            );
            let end = t0 + RECYCLE_EMPTY_DURATION + Duration::from_millis(10);
            assert!(!anims.is_active(end));
            anims.prune_finished(end);
            assert!(anims.action_feedback.is_none());
        }
    }

    #[test]
    fn tree_slide_land_pop_and_absorb_pulse_lifecycle() {
        let mut anims = UiAnimations::default();
        let parent = PathBuf::from(r"C:\Projects");
        let child = parent.join("src");
        let other = PathBuf::from(r"C:\Other\file.txt");

        anims.trigger_tree_expand(parent.clone());
        anims.trigger_land_pop([child.clone()]);
        anims.trigger_absorb_pulse(parent.clone());
        anims.trigger_transfer_open();

        let t0 = anims.tree_expands[0].started_at;
        let mid = t0 + Duration::from_millis(80);
        assert!(anims.is_active(mid));
        assert!(anims.transfer_progress(mid) < 1.0);
        assert!(anims.tree_child_slide_progress(&child, mid).is_some());
        assert!(anims.tree_child_slide_progress(&other, mid).is_none());
        assert!(anims.land_pop_progress(&child, mid).is_some());
        assert!(anims.land_pop_progress(&other, mid).is_none());
        assert!(anims.absorb_pulse_intensity(&parent, mid).is_some());
        assert!(anims.absorb_pulse_intensity(&other, mid).is_none());

        let end = t0 + DROP_ABSORB_PULSE_DURATION + Duration::from_millis(20);
        assert!(!anims.is_active(end));
        anims.prune_finished(end);
        assert!(anims.tree_expands.is_empty());
        assert!(anims.land_pops.is_empty());
        assert!(anims.absorb_pulses.is_empty());
    }

    #[test]
    fn ease_plasma_bounds_and_curve() {
        assert_eq!(ease_plasma(-0.5), 0.0);
        assert_eq!(ease_plasma(0.0), 0.0);
        assert_eq!(ease_plasma(1.0), 1.0);
        assert_eq!(ease_plasma(1.5), 1.0);
        // cubic-bezier(0.22, 1, 0.36, 1) rises fast early and settles softly.
        assert!(ease_plasma(0.25) > 0.7);
        assert!(ease_plasma(0.5) > ease_plasma(0.25));
        assert!(ease_plasma(0.9) > ease_plasma(0.5));
    }

    #[test]
    fn absorb_pulse_peaks_at_40_percent() {
        let mut anims = UiAnimations::default();
        let target = PathBuf::from(r"C:\Target");
        anims.trigger_absorb_pulse(target.clone());
        let t0 = anims.absorb_pulses[0].started_at;
        let peak_t = t0 + Duration::from_millis((380.0 * 0.40) as u64);
        let tail_t = t0 + Duration::from_millis((380.0 * 0.85) as u64);
        let peak = anims.absorb_pulse_intensity(&target, peak_t).unwrap_or(0.0);
        let tail = anims.absorb_pulse_intensity(&target, tail_t).unwrap_or(0.0);
        assert!(peak > 0.9);
        assert!(tail < 0.2);
    }

    #[test]
    fn sidebar_slide_and_chevron_lifecycle() {
        let mut anims = UiAnimations::default();
        let folder = PathBuf::from(r"C:\Folder");
        anims.trigger_sidebar_slide(true);
        anims.trigger_tree_chevron(folder.clone(), true);

        assert!(anims.sidebar_slide.is_some());
        if let Some(slide) = anims.sidebar_slide {
            let t0 = slide.started_at;
            let mid = t0 + Duration::from_millis(100);
            assert!(anims.is_active(mid));
            let factor = anims.sidebar_width_factor(true, mid, false);
            assert!(factor > 0.5 && factor <= 1.0);
            let angle = anims.tree_chevron_angle_rad(&folder, true, mid, false);
            assert!(angle > 0.5 && angle <= std::f32::consts::FRAC_PI_2);

            // Reduced motion returns immediate steady-state target.
            assert_eq!(anims.sidebar_width_factor(false, mid, true), 0.0);
            assert_eq!(anims.tree_chevron_angle_rad(&folder, false, mid, true), 0.0);

            let end = t0 + SIDEBAR_SLIDE_DURATION + Duration::from_millis(10);
            assert!(!anims.is_active(end));
            anims.prune_finished(end);
            assert!(anims.sidebar_slide.is_none());
            assert!(anims.tree_chevrons.is_empty());
        }
    }
}
