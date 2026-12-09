//! Easing (DESIGN.md §8): the motion tokens' cubic Bézier curves
//! `[x1, y1, x2, y2]` (from (0, 0) to (1, 1), as in CSS).

/// The curve's progress at time fraction `t` (0 to 1).
pub fn ease(curve: [f32; 4], t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let [x1, y1, x2, y2] = curve;
    // One coordinate of the curve at parameter s.
    let at = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // x(s) rises monotonically for x1, x2 in 0..1: find s with x(s) = t
    // by bisection (24 halvings: well under a pixel on any output).
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if at(x1, x2, mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(y1, y2, 0.5 * (lo + hi))
}
