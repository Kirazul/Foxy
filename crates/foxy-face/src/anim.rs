//! Timing curves and keyframe tracks, ported from the approved preview (`brand/foxy/preview.html`).
//!
//! Everything here is pure math so it can be unit-tested; the overlay samples it once per frame.

/// A CSS `cubic-bezier(x1, y1, x2, y2)` timing function.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bezier {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
}

impl Bezier {
    pub const fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// Plain linear progress.
    #[cfg(test)]
    pub const LINEAR: Bezier = Bezier::new(0.0, 0.0, 1.0, 1.0);

    fn coord(t: f64, a: f64, b: f64) -> f64 {
        // B(t) for control points 0, a, b, 1.
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    }

    fn slope(t: f64, a: f64, b: f64) -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    }

    /// Eased progress for linear progress `x` in 0..=1 (the result may leave 0..=1 for overshooting curves).
    pub fn ease(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        if x <= 0.0 || x >= 1.0 {
            return x;
        }
        // Newton-Raphson on x(t) = x, falling back to bisection when the slope is flat.
        let mut t = x;
        for _ in 0..8 {
            let err = Self::coord(t, self.x1, self.x2) - x;
            if err.abs() < 1e-7 {
                return Self::coord(t, self.y1, self.y2);
            }
            let d = Self::slope(t, self.x1, self.x2);
            if d.abs() < 1e-6 {
                break;
            }
            t = (t - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        t = x;
        for _ in 0..40 {
            let v = Self::coord(t, self.x1, self.x2);
            if (v - x).abs() < 1e-7 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = (lo + hi) / 2.0;
        }
        Self::coord(t, self.y1, self.y2)
    }
}

/// Entrance, first leg: ears out.
pub const EASE_PEEK: Bezier = Bezier::new(0.2, 0.8, 0.3, 1.0);
/// Entrance, second leg: lean in with a small overshoot.
pub const EASE_OVERSHOOT: Bezier = Bezier::new(0.3, 1.2, 0.5, 1.0);
/// Exit: anticipation, then a fast ease-in.
pub const EASE_EXIT: Bezier = Bezier::new(0.55, 0.0, 0.8, 0.25);
/// Gliding along an edge.
pub const EASE_GLIDE: Bezier = Bezier::new(0.45, 0.05, 0.25, 1.0);
/// Gentle ease-out for fades.
pub const EASE_OUT: Bezier = Bezier::new(0.0, 0.0, 0.58, 1.0);

/// A keyframe track like a Web Animation: the easing applies to the whole track, keyframes are joined
/// linearly in eased time, and eased progress outside 0..=1 extrapolates the first/last segment (overshoot).
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// (offset 0..=1, value), sorted by offset, at least two entries.
    pub keys: Vec<(f64, f64)>,
    pub ms: f64,
    pub ease: Bezier,
}

impl Track {
    pub fn new(keys: &[(f64, f64)], ms: f64, ease: Bezier) -> Self {
        debug_assert!(keys.len() >= 2);
        Self { keys: keys.to_vec(), ms: ms.max(1.0), ease }
    }

    /// The value at `elapsed_ms` after the start, and whether the track has finished.
    pub fn sample(&self, elapsed_ms: f64) -> (f64, bool) {
        let x = (elapsed_ms / self.ms).clamp(0.0, 1.0);
        let done = elapsed_ms >= self.ms;
        if done {
            return (self.keys[self.keys.len() - 1].1, true);
        }
        let p = self.ease.ease(x);
        let k = &self.keys;
        let seg = if p <= k[0].0 {
            0
        } else {
            (0..k.len() - 1).find(|&i| p <= k[i + 1].0).unwrap_or(k.len() - 2)
        };
        let (o0, v0) = k[seg];
        let (o1, v1) = k[seg + 1];
        let f = if (o1 - o0).abs() < 1e-9 { 1.0 } else { (p - o0) / (o1 - o0) };
        (v0 + (v1 - v0) * f, false)
    }
}

/// How far Foxy is hidden behind his edge: 1.0 = fully hidden, 0.0 = fully in, negative = leaning inward.
pub mod hidden {
    /// Inward lean used by the overshoot and the exit anticipation (3% of the lane).
    pub const LEAN: f64 = -0.03;
    /// Entrance pause, ears out (36% visible).
    pub const PEEK: f64 = 0.64;
}

/// Entrance leg 1: hidden → 36% visible in 280 ms.
pub fn enter_peek() -> Track {
    Track::new(&[(0.0, 1.0), (1.0, hidden::PEEK)], 280.0, EASE_PEEK)
}

/// Pause between the entrance legs, in ms.
pub const ENTER_PAUSE_MS: f64 = 340.0;

/// Entrance leg 2: 36% → fully in with a ~3% overshoot in 460 ms.
pub fn enter_in() -> Track {
    Track::new(&[(0.0, hidden::PEEK), (0.7, hidden::LEAN), (1.0, 0.0)], 460.0, EASE_OVERSHOOT)
}

/// How long the bye pose is held before the exit starts, in ms.
pub const BYE_HOLD_MS: f64 = 650.0;

/// Exit: a 22% anticipation lean, then a fast ease-in out of sight; 400 ms in all.
pub fn exit() -> Track {
    Track::new(&[(0.0, 0.0), (0.22, hidden::LEAN), (1.0, 1.02)], 400.0, EASE_EXIT)
}

/// Gliding along the edge: 0 → 1 progress in 480 ms.
pub fn glide() -> Track {
    Track::new(&[(0.0, 0.0), (1.0, 1.0)], 480.0, EASE_GLIDE)
}

/// Pose crossfade length in ms (linear).
pub const CROSSFADE_MS: f64 = 140.0;

/// Clicked: he ducks a little behind the edge and pops back with a bounce.
pub fn hop() -> Track {
    Track::new(&[(0.0, 0.0), (0.3, 0.16), (0.75, -0.02), (1.0, 0.0)], 420.0, EASE_OUT)
}

/// Dropped on an edge: he slides in from half-hidden and snaps in place with a small overshoot.
pub fn snap_in() -> Track {
    Track::new(&[(0.0, 0.45), (0.72, hidden::LEAN), (1.0, 0.0)], 340.0, EASE_OVERSHOOT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_endpoints_and_linear() {
        for b in [EASE_PEEK, EASE_OVERSHOOT, EASE_EXIT, EASE_GLIDE, Bezier::LINEAR] {
            assert_eq!(b.ease(0.0), 0.0);
            assert_eq!(b.ease(1.0), 1.0);
        }
        assert!((Bezier::LINEAR.ease(0.3) - 0.3).abs() < 1e-5);
    }

    #[test]
    fn overshoot_curve_goes_past_one() {
        let max = (1..100).map(|i| EASE_OVERSHOOT.ease(i as f64 / 100.0)).fold(0.0, f64::max);
        assert!(max > 1.0, "max {max}");
    }

    #[test]
    fn enter_track_overshoots_inward_and_settles() {
        let t = enter_in();
        assert_eq!(t.sample(0.0).0, hidden::PEEK);
        let min = (0..460).map(|ms| t.sample(ms as f64).0).fold(1.0, f64::min);
        assert!(min < -0.02 && min > -0.06, "min {min}");
        assert_eq!(t.sample(460.0), (0.0, true));
    }

    #[test]
    fn exit_leans_in_then_leaves() {
        let t = exit();
        let lean = (0..100).map(|ms| t.sample(ms as f64).0).fold(1.0, f64::min);
        assert!(lean < 0.0);
        let (end, done) = t.sample(400.0);
        assert!(done && end > 1.0);
    }

    #[test]
    fn peek_reaches_36_percent() {
        let t = enter_peek();
        assert_eq!(t.sample(280.0).0, hidden::PEEK);
        assert!(t.sample(140.0).0 < 0.8, "ease-out: most of the travel happens early");
    }
}
