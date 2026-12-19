use std::collections::HashMap;

use smithay::backend::input::TouchSlot;
use smithay::utils::{Logical, Point};

const DRAG_THRESHOLD: f64 = 8.;
const SWIPE_THRESHOLD: f64 = 80.;

/// A pointer-only client cannot distinguish a finger swipe from a pressed mouse button.
/// Wait for a direction before choosing a drag or a vertical finger scroll.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TouchPointerAction {
    Pending {
        start: Point<f64, Logical>,
        scroll: bool,
    },
    Drag,
    Scroll {
        last: Point<f64, Logical>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TouchPointerMotion {
    Wait,
    StartDrag,
    Drag,
    Scroll(f64),
}

impl TouchPointerAction {
    pub fn motion(&mut self, pos: Point<f64, Logical>) -> TouchPointerMotion {
        match *self {
            Self::Pending { start, scroll } => {
                let delta = pos - start;
                if delta.x.hypot(delta.y) < DRAG_THRESHOLD {
                    return TouchPointerMotion::Wait;
                }
                if scroll && delta.y.abs() > delta.x.abs() {
                    *self = Self::Scroll { last: pos };
                    TouchPointerMotion::Scroll(-delta.y)
                } else {
                    *self = Self::Drag;
                    TouchPointerMotion::StartDrag
                }
            }
            Self::Drag => TouchPointerMotion::Drag,
            Self::Scroll { last } => {
                *self = Self::Scroll { last: pos };
                TouchPointerMotion::Scroll(last.y - pos.y)
            }
        }
    }
}

/// Track three-finger touchscreen navigation independently of native client touch.
/// Single- and two-finger contacts remain available to clients until the compositor
/// claims all three contacts. Commit the swipe only after all of them lift.
#[derive(Debug, Default)]
pub(crate) struct TouchscreenSwipe {
    points: HashMap<TouchSlot, Point<f64, Logical>>,
    blocked: bool,
    claimed: bool,
    origin: Option<Point<f64, Logical>>,
    delta: Option<Point<f64, Logical>>,
}

impl TouchscreenSwipe {
    /// Returns true when the third contact starts a new compositor gesture.
    pub fn down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, eligible: bool) -> bool {
        self.points.insert(slot, pos);
        self.blocked |= !eligible;
        if self.claimed {
            // A fourth contact cancels navigation but must still be consumed.
            self.origin = None;
            self.delta = None;
            return false;
        }
        if self.points.len() == 3 && !self.blocked {
            self.claimed = true;
            self.origin = Some(self.centroid());
            return true;
        }
        false
    }

    pub fn claimed(&self) -> bool {
        self.claimed
    }

    pub fn motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>) {
        if let Some(point) = self.points.get_mut(&slot) {
            *point = pos;
        }
    }

    /// Returns the completed swipe displacement when the final contact lifts.
    pub fn up(&mut self, slot: TouchSlot) -> Option<Point<f64, Logical>> {
        if self.points.contains_key(&slot) {
            if let Some(origin) = self.origin.take() {
                self.delta = Some(self.centroid() - origin);
            }
            self.points.remove(&slot);
        }
        if !self.points.is_empty() {
            return None;
        }
        let delta = self
            .delta
            .take()
            .filter(|d| d.x.hypot(d.y) >= SWIPE_THRESHOLD);
        *self = Self::default();
        delta
    }

    fn centroid(&self) -> Point<f64, Logical> {
        let count = self.points.len() as f64;
        let x = self.points.values().map(|pos| pos.x).sum::<f64>() / count;
        let y = self.points.values().map(|pos| pos.y).sum::<f64>() / count;
        (x, y).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_touch_preserves_taps_and_horizontal_slider_drags() {
        let mut action = TouchPointerAction::Pending {
            start: (100., 100.).into(),
            scroll: true,
        };
        assert_eq!(action.motion((101., 102.).into()), TouchPointerMotion::Wait);
        assert_eq!(
            action.motion((120., 103.).into()),
            TouchPointerMotion::StartDrag
        );
        assert_eq!(action.motion((121., 130.).into()), TouchPointerMotion::Drag);
    }

    #[test]
    fn vertical_layer_swipe_emits_incremental_scroll() {
        let mut action = TouchPointerAction::Pending {
            start: (100., 100.).into(),
            scroll: true,
        };
        assert_eq!(
            action.motion((104., 80.).into()),
            TouchPointerMotion::Scroll(20.)
        );
        assert_eq!(
            action.motion((104., 75.).into()),
            TouchPointerMotion::Scroll(5.)
        );
    }

    #[test]
    fn three_finger_swipe_commits_once_after_all_contacts_lift() {
        let mut swipe = TouchscreenSwipe::default();
        for i in 0..3 {
            assert_eq!(
                swipe.down(TouchSlot::from(Some(i)), (0., f64::from(i)).into(), true),
                i == 2
            );
        }
        assert!(swipe.claimed());
        for i in 0..3 {
            swipe.motion(TouchSlot::from(Some(i)), (150., f64::from(i)).into());
        }
        assert_eq!(swipe.up(TouchSlot::from(Some(0))), None);
        assert!(swipe.claimed());
        assert_eq!(swipe.up(TouchSlot::from(Some(1))), None);
        assert_eq!(swipe.up(TouchSlot::from(Some(2))), Some((150., 0.).into()));
        assert!(!swipe.claimed());
    }

    #[test]
    fn blocked_touch_sequence_remains_native() {
        let mut swipe = TouchscreenSwipe::default();
        for i in 0..3 {
            assert!(!swipe.down(TouchSlot::from(Some(i)), (0., f64::from(i)).into(), i != 0));
        }
        assert!(!swipe.claimed());
    }

    #[test]
    fn fourth_contact_cancels_claimed_navigation() {
        let mut swipe = TouchscreenSwipe::default();
        for i in 0..4 {
            swipe.down(TouchSlot::from(Some(i)), (0., f64::from(i)).into(), true);
        }
        assert!(swipe.claimed());
        for i in 0..4 {
            swipe.motion(TouchSlot::from(Some(i)), (150., f64::from(i)).into());
            assert_eq!(swipe.up(TouchSlot::from(Some(i))), None);
        }
        assert!(!swipe.claimed());
    }

    #[test]
    fn subthreshold_swipe_does_not_navigate() {
        let mut swipe = TouchscreenSwipe::default();
        for i in 0..3 {
            swipe.down(TouchSlot::from(Some(i)), (0., f64::from(i)).into(), true);
        }
        for i in 0..3 {
            swipe.motion(TouchSlot::from(Some(i)), (2., f64::from(i)).into());
            assert_eq!(swipe.up(TouchSlot::from(Some(i))), None);
        }
        assert!(!swipe.claimed());
    }
}
