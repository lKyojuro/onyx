//! Time-based easing primitives for tab close/open transitions and modal fades.
//!
//! Frame pumping runs via `window.on_next_frame` only while an animation is
//! active so idle CPU usage stays at zero.

use gpui_kit::SharedString;
use std::time::{Duration, Instant};

/// Collapse duration for a closing tab slot.
pub(crate) const TAB_CLOSE_DURATION: Duration = Duration::from_millis(160);
/// Expand duration for a newly opened tab slot.
pub(crate) const TAB_OPEN_DURATION: Duration = Duration::from_millis(150);
/// Subtle entrance fade/settle duration for floating overlays and dialogs.
pub(crate) const MODAL_FADE_DURATION: Duration = Duration::from_millis(120);

/// Smooth cubic ease-out curve in `0.0..=1.0`.
#[must_use]
pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let clamped = t.clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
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

/// Active UI transition registry tracked on [`crate::explorer::OnyxExplorer`].
#[derive(Debug, Default)]
pub(crate) struct UiAnimations {
    pub closing_tabs: Vec<ClosingTabAnim>,
    pub opening_tabs: Vec<OpeningTabAnim>,
    pub modal_opened_at: Option<Instant>,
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
}
