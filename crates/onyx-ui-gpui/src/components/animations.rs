//! Time-based easing primitives for tab close/open transitions and modal fades.
//!
//! Frame pumping runs via `window.on_next_frame` only while an animation is
//! active so idle CPU usage stays at zero.

use gpui_kit::SharedString;
use std::path::PathBuf;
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
pub(crate) const DROP_TUCK_DURATION: Duration = Duration::from_millis(190);
/// Duration for a move/drop confirmation pill sweep.
pub(crate) const DROP_FEEDBACK_DURATION: Duration = Duration::from_millis(520);
/// Duration for the Recycle Bin empty confirmation & sidebar sweep.
pub(crate) const RECYCLE_EMPTY_DURATION: Duration = Duration::from_millis(680);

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

/// Active UI transition registry tracked on [`crate::explorer::OnyxExplorer`].
#[derive(Debug, Default)]
pub(crate) struct UiAnimations {
    pub closing_tabs: Vec<ClosingTabAnim>,
    pub opening_tabs: Vec<OpeningTabAnim>,
    pub modal_opened_at: Option<Instant>,
    pub action_feedback: Option<ActionFeedbackAnim>,
    pub drop_tuck: Option<DropTuckAnim>,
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

    pub(crate) fn trigger_drop_tuck(&mut self, source: PathBuf, is_dir: bool, from: (f32, f32)) {
        self.drop_tuck = Some(DropTuckAnim {
            source,
            is_dir,
            from,
            started_at: Instant::now(),
        });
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
        ease_out_cubic(raw)
    }

    #[must_use]
    pub(crate) fn opening_factor(&self, tab_id: u64, now: Instant) -> Option<f32> {
        self.opening_tabs
            .iter()
            .find(|anim| anim.tab_id == tab_id && !anim.is_finished(now))
            .map(|anim| ease_out_cubic(anim.progress(now)))
    }

    #[must_use]
    pub(crate) fn is_active(&self, now: Instant) -> bool {
        self.closing_tabs.iter().any(|t| !t.is_finished(now))
            || self.opening_tabs.iter().any(|t| !t.is_finished(now))
            || self
                .modal_opened_at
                .is_some_and(|start| now.saturating_duration_since(start) < MODAL_FADE_DURATION)
            || self
                .action_feedback
                .as_ref()
                .is_some_and(|anim| !anim.is_finished(now))
            || self
                .drop_tuck
                .as_ref()
                .is_some_and(|anim| !anim.is_finished(now))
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
}
