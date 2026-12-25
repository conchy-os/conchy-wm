use std::collections::HashMap;

use smithay::backend::input::TouchSlot;
use smithay::utils::{Logical, Point};

const DRAG_THRESHOLD: f64 = 8.;
const SWIPE_THRESHOLD: f64 = 80.;
const MIN_PINCH_DISTANCE: f64 = 20.;

/// A pointer-only client cannot distinguish a finger swipe from a pressed mouse button.
/// Wait for a direction before choosing a drag or a vertical finger scroll.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TouchPointerAction {
    Pending {
        start: Point<f64, Logical>,
        last: Point<f64, Logical>,
        scroll: bool,
    },
    Drag {
        last: Point<f64, Logical>,
    },
    Scroll {
        last: Point<f64, Logical>,
    },
    Pinch {
        slot1: TouchSlot,
        pos1: Point<f64, Logical>,
        slot2: TouchSlot,
        pos2: Point<f64, Logical>,
        initial_distance: f64,
        last_midpoint: Point<f64, Logical>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TouchPointerMotion {
    Wait,
    StartDrag,
    Drag,
    Scroll(f64),
}

type PinchMotion = (Point<f64, Logical>, Point<f64, Logical>, f64);

impl TouchPointerAction {
    pub fn motion(&mut self, pos: Point<f64, Logical>) -> TouchPointerMotion {
        match *self {
            Self::Pending {
                start,
                last: _,
                scroll,
            } => {
                let delta = pos - start;
                if delta.x.hypot(delta.y) < DRAG_THRESHOLD {
                    *self = Self::Pending {
                        start,
                        last: pos,
                        scroll,
                    };
                    return TouchPointerMotion::Wait;
                }
                if scroll && delta.y.abs() > delta.x.abs() {
                    *self = Self::Scroll { last: pos };
                    TouchPointerMotion::Scroll(-delta.y)
                } else {
                    *self = Self::Drag { last: pos };
                    TouchPointerMotion::StartDrag
                }
            }
            Self::Drag { last: _ } => {
                *self = Self::Drag { last: pos };
                TouchPointerMotion::Drag
            }
            Self::Scroll { last } => {
                *self = Self::Scroll { last: pos };
                TouchPointerMotion::Scroll(last.y - pos.y)
            }
            Self::Pinch { .. } => TouchPointerMotion::Wait,
        }
    }

    /// Transitions a primary `Pending` or `Drag` contact into a two-finger pinch gesture.
    /// Returns `(midpoint, was_dragging)`.
    pub fn start_pinch(
        &mut self,
        slot1: TouchSlot,
        slot2: TouchSlot,
        pos2: Point<f64, Logical>,
    ) -> Option<(Point<f64, Logical>, bool)> {
        let (pos1, was_dragging) = match *self {
            Self::Pending { last, .. } => (last, false),
            Self::Drag { last } => (last, true),
            Self::Scroll { .. } | Self::Pinch { .. } => return None,
        };
        let midpoint = ((pos1.x + pos2.x) * 0.5, (pos1.y + pos2.y) * 0.5).into();
        let delta = pos2 - pos1;
        let initial_distance = delta.x.hypot(delta.y).max(MIN_PINCH_DISTANCE);
        *self = Self::Pinch {
            slot1,
            pos1,
            slot2,
            pos2,
            initial_distance,
            last_midpoint: midpoint,
        };
        Some((midpoint, was_dragging))
    }

    /// Updates an active two-finger pinch gesture and returns `(midpoint, delta, scale)`.
    pub fn pinch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<PinchMotion> {
        let Self::Pinch {
            slot1,
            pos1,
            slot2,
            pos2,
            initial_distance,
            last_midpoint,
        } = self
        else {
            return None;
        };
        if slot == *slot1 {
            *pos1 = pos;
        } else if slot == *slot2 {
            *pos2 = pos;
        } else {
            return None;
        }
        let midpoint: Point<f64, Logical> =
            ((pos1.x + pos2.x) * 0.5, (pos1.y + pos2.y) * 0.5).into();
        let delta = midpoint - *last_midpoint;
        *last_midpoint = midpoint;
        let dist = (*pos2 - *pos1).x.hypot((*pos2 - *pos1).y);
        let scale = (dist / *initial_distance).clamp(0.05, 20.0);
        Some((midpoint, delta, scale))
    }

    /// Returns the other finger's slot when one of the active pinch fingers lifts.
    pub fn pinch_other_slot(&self, slot: TouchSlot) -> Option<TouchSlot> {
        let Self::Pinch { slot1, slot2, .. } = *self else {
            return None;
        };
        if slot == slot1 {
            Some(slot2)
        } else if slot == slot2 {
            Some(slot1)
        } else {
            None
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
            last: (100., 100.).into(),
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
            last: (100., 100.).into(),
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
    fn pending_touch_transitions_to_pinch_and_tracks_scale_and_midpoint() {
        let slot1 = TouchSlot::from(Some(0));
        let slot2 = TouchSlot::from(Some(1));
        let mut action = TouchPointerAction::Pending {
            start: (100., 100.).into(),
            last: (100., 100.).into(),
            scroll: false,
        };
        assert_eq!(
            action.start_pinch(slot1, slot2, (200., 100.).into()),
            Some(((150., 100.).into(), false))
        );
        let (mid, delta, scale) = action.pinch_motion(slot2, (300., 100.).into()).unwrap();
        assert_eq!(mid, (200., 100.).into());
        assert_eq!(delta, (50., 0.).into());
        assert!((scale - 2.0).abs() < 1e-6);
        assert_eq!(action.pinch_other_slot(slot1), Some(slot2));
        assert_eq!(action.pinch_other_slot(slot2), Some(slot1));
        assert_eq!(action.pinch_other_slot(TouchSlot::from(Some(2))), None);
    }

    #[test]
    fn drag_touch_transitions_to_pinch_reporting_drag_release() {
        let slot1 = TouchSlot::from(Some(0));
        let slot2 = TouchSlot::from(Some(1));
        let mut action = TouchPointerAction::Drag {
            last: (50., 50.).into(),
        };
        assert_eq!(
            action.start_pinch(slot1, slot2, (150., 50.).into()),
            Some(((100., 50.).into(), true))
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
