//! Enlarge the displayed pointer after four fast alternating strokes.
//! Track extrema in logical pixels so sensitivity is independent of poll rate.
use std::time::Duration;

#[derive(Default)]
struct Axis {
    extreme: f64,
    direction: f64,
    strokes: [u64; 4],
    count: usize,
}

impl Axis {
    fn sample(&mut self, delta: f64, ms: u64) -> bool {
        self.extreme += delta;
        if self.extreme * self.direction > 0. {
            self.extreme = 0.;
        }
        if self.extreme.abs() < 48. {
            return false;
        }
        self.direction = self.extreme.signum();
        self.extreme = 0.;
        self.strokes.rotate_left(1);
        self.strokes[3] = ms;
        self.count = (self.count + 1).min(4);
        self.count == 4 && ms - self.strokes[0] <= 480
    }
}

#[derive(Default)]
pub(super) struct Shake {
    axes: [Axis; 2],
    last_ms: u64,
    pulse: Option<(u64, u64)>,
}

impl Shake {
    pub(super) fn motion(&mut self, dx: f64, dy: f64, now: Duration) {
        let ms = now.as_millis() as u64;
        if ms - self.last_ms > 200 {
            self.axes = Default::default();
        }
        self.last_ms = ms;
        if self.axes[0].sample(dx, ms) | self.axes[1].sample(dy, ms) {
            let start = match self.pulse {
                Some((start, last)) if ms - last < 400 => start,
                _ => ms,
            };
            self.pulse = Some((start, ms));
        }
    }

    pub(super) fn zoom(&self, now: Duration) -> f64 {
        let Some((start, last)) = self.pulse else {
            return 1.;
        };
        let ms = now.as_millis() as u64;
        let grow = (ms - start) as f64 / 95.;
        let fade = (last + 680).saturating_sub(ms) as f64 / 280.;
        let t = grow.min(fade).min(1.);
        1. + 2. * t * t * (3. - 2. * t)
    }

    pub(super) fn active(&self, now: Duration) -> bool {
        self.pulse
            .is_some_and(|(_, last)| now.as_millis() < u128::from(last + 680))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn fast_reversals_grow_then_settle_on_both_axes() {
        for vertical in [true, false] {
            let mut s = Shake::default();
            for i in 0..40 {
                let d = if (i / 10) % 2 == 0 { 7. } else { -7. };
                let (x, y) = if vertical { (0., d) } else { (d, 0.) };
                s.motion(x, y, ms(i * 8));
            }
            assert!(s.active(ms(320)));
            assert_eq!(s.zoom(ms(420)), 3.);
            assert!(s.zoom(ms(810)) > 1. && s.zoom(ms(810)) < 3.);
            assert_eq!(s.zoom(ms(1000)), 1.);
            assert!(!s.active(ms(1000)));
        }
    }

    #[test]
    fn ignores_jitter_straight_travel_and_slow_reversals() {
        for (amplitude, interval) in [(3., 1), (100., 180)] {
            let mut s = Shake::default();
            for i in 0..50 {
                s.motion(
                    60.,
                    if i % 2 == 0 { amplitude } else { -amplitude },
                    ms(i * interval),
                );
                assert!(!s.active(ms(i * interval)));
            }
        }
    }
}
