//! SPLINE evaluation.
//!
//! The first pipeline drew a spline as its control polygon, which is the
//! polygon the curve is *pulled towards*, not the curve: smooth contours,
//! cable runs and terrain lines came out as angular zigzags. This evaluates
//! the real (rational) B-spline from the file's degree, knot vector and
//! control points, and falls back to a Catmull-Rom curve through the fit
//! points for the splines that only carry those.

use crate::geom::Point;

/// Spacing between sampled points on paper, in millimetres. Chosen so a
/// curve of ordinary curvature has a chord error far below one device pixel
/// at any zoom the viewer offers.
const SAMPLE_SPACING_MM: f64 = 0.35;
const MAX_SAMPLES: usize = 4096;
/// Catmull-Rom subdivisions per fit-point interval.
const FIT_SUBDIVISIONS: usize = 12;

pub struct SplineData {
    pub degree: usize,
    pub knots: Vec<f64>,
    pub control: Vec<Point>,
    pub weights: Vec<f64>,
    pub fit: Vec<Point>,
}

/// Sample the spline into a polyline in drawing units.
///
/// `paper_per_unit` converts drawing units to paper millimetres so the
/// sample count follows the size the curve will actually have on the page.
/// Returns `None` when there is not enough data to draw anything at all.
pub fn sample(data: &SplineData, paper_per_unit: f64) -> Option<Vec<Point>> {
    if data.control.len() >= 2 {
        let degree = data.degree.clamp(1, 11);
        if data.control.len() > degree {
            let poly_len: f64 = data
                .control
                .windows(2)
                .map(|w| ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt())
                .sum();
            let mm = poly_len * paper_per_unit.abs();
            let samples = ((mm / SAMPLE_SPACING_MM).ceil() as usize)
                .clamp(data.control.len() * 4, MAX_SAMPLES);
            if let Some(points) = nurbs(degree, data, samples) {
                return Some(points);
            }
        }
        // Not a valid NURBS description: the control polygon is the least
        // wrong thing to show.
        return Some(data.control.clone());
    }
    if data.fit.len() >= 2 {
        return Some(catmull_rom(&data.fit));
    }
    None
}

fn nurbs(degree: usize, data: &SplineData, samples: usize) -> Option<Vec<Point>> {
    let n = data.control.len();
    let knots = if data.knots.len() == n + degree + 1
        && data.knots.iter().all(|k| k.is_finite())
        && data.knots.windows(2).all(|w| w[0] <= w[1])
    {
        data.knots.clone()
    } else {
        clamped_uniform(n, degree)
    };

    let lo = knots[degree];
    let hi = knots[n];
    if !(hi > lo) {
        return None;
    }
    let weighted = data.weights.len() == n && data.weights.iter().all(|w| w.is_finite() && *w > 0.0);

    let mut out = Vec::with_capacity(samples + 1);
    for i in 0..=samples {
        let u = lo + (hi - lo) * (i as f64) / (samples as f64);
        let span = find_span(n - 1, degree, u, &knots);
        let basis = basis_functions(span, u, degree, &knots);
        let (mut x, mut y, mut sum) = (0.0, 0.0, 0.0);
        for (k, b) in basis.iter().enumerate() {
            let index = span - degree + k;
            let w = if weighted { data.weights[index] } else { 1.0 };
            let f = b * w;
            x += f * data.control[index].x;
            y += f * data.control[index].y;
            sum += f;
        }
        if sum.abs() < 1e-12 {
            continue;
        }
        let p = Point::new(x / sum, y / sum);
        if p.x.is_finite() && p.y.is_finite() {
            out.push(p);
        }
    }
    (out.len() >= 2).then_some(out)
}

/// An open, clamped, uniform knot vector for `n` control points.
fn clamped_uniform(n: usize, degree: usize) -> Vec<f64> {
    let spans = n - degree;
    let mut knots = vec![0.0; degree + 1];
    for i in 1..spans {
        knots.push(i as f64);
    }
    knots.extend(std::iter::repeat_n(spans as f64, degree + 1));
    knots
}

/// Index `k` of the knot span with `knots[k] <= u < knots[k + 1]` (The NURBS
/// Book, A2.1). `n` is the last control-point index.
fn find_span(n: usize, degree: usize, u: f64, knots: &[f64]) -> usize {
    if u >= knots[n + 1] {
        return n;
    }
    if u <= knots[degree] {
        return degree;
    }
    let (mut low, mut high) = (degree, n + 1);
    let mut mid = (low + high) / 2;
    while u < knots[mid] || u >= knots[mid + 1] {
        if u < knots[mid] {
            high = mid;
        } else {
            low = mid;
        }
        mid = (low + high) / 2;
    }
    mid
}

/// The `degree + 1` non-zero basis functions at `u` (The NURBS Book, A2.2).
fn basis_functions(span: usize, u: f64, degree: usize, knots: &[f64]) -> Vec<f64> {
    let mut n = vec![0.0; degree + 1];
    let mut left = vec![0.0; degree + 1];
    let mut right = vec![0.0; degree + 1];
    n[0] = 1.0;
    for j in 1..=degree {
        left[j] = u - knots[span + 1 - j];
        right[j] = knots[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let denominator = right[r + 1] + left[j - r];
            let temp = if denominator == 0.0 { 0.0 } else { n[r] / denominator };
            n[r] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        n[j] = saved;
    }
    n
}

/// A uniform Catmull-Rom curve through the points, ends duplicated.
fn catmull_rom(points: &[Point]) -> Vec<Point> {
    let last = points.len() - 1;
    let at = |i: isize| points[i.clamp(0, last as isize) as usize];
    let mut out = Vec::with_capacity(last * FIT_SUBDIVISIONS + 1);
    for i in 0..last {
        let (p0, p1, p2, p3) = (at(i as isize - 1), at(i as isize), at(i as isize + 1), at(i as isize + 2));
        for step in 0..FIT_SUBDIVISIONS {
            let t = step as f64 / FIT_SUBDIVISIONS as f64;
            let (t2, t3) = (t * t, t * t * t);
            let blend = |a: f64, b: f64, c: f64, d: f64| {
                0.5 * ((2.0 * b) + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            out.push(Point::new(blend(p0.x, p1.x, p2.x, p3.x), blend(p0.y, p1.y, p2.y, p3.y)));
        }
    }
    out.push(points[last]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(control: &[(f64, f64)], degree: usize, knots: Vec<f64>) -> SplineData {
        SplineData {
            degree,
            knots,
            control: control.iter().map(|(x, y)| Point::new(*x, *y)).collect(),
            weights: Vec::new(),
            fit: Vec::new(),
        }
    }

    #[test]
    fn a_clamped_cubic_starts_and_ends_on_its_end_control_points() {
        let d = data(
            &[(0.0, 0.0), (10.0, 30.0), (30.0, -20.0), (50.0, 0.0)],
            3,
            vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
        );
        let pts = sample(&d, 1.0).unwrap();
        let first = pts.first().unwrap();
        let last = pts.last().unwrap();
        assert!(first.x.abs() < 1e-9 && first.y.abs() < 1e-9, "{first:?}");
        assert!((last.x - 50.0).abs() < 1e-9 && last.y.abs() < 1e-9, "{last:?}");
    }

    /// The whole point of the change: the curve must NOT be the control
    /// polygon. A cubic Bezier's midpoint is (P0 + 3P1 + 3P2 + P3) / 8.
    #[test]
    fn the_curve_is_smoother_than_its_control_polygon() {
        let d = data(
            &[(0.0, 0.0), (0.0, 40.0), (40.0, 40.0), (40.0, 0.0)],
            3,
            vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
        );
        let pts = sample(&d, 1.0).unwrap();
        assert!(pts.len() > 8, "expected a sampled curve, got {} points", pts.len());
        let mid = pts[pts.len() / 2];
        assert!((mid.x - 20.0).abs() < 0.5 && (mid.y - 30.0).abs() < 0.5, "{mid:?}");
    }

    #[test]
    fn a_rational_quadratic_is_a_true_circular_arc() {
        // Quarter circle of radius 10: weights 1, sqrt(2)/2, 1.
        let mut d = data(&[(10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], 2, vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
        d.weights = vec![1.0, std::f64::consts::FRAC_1_SQRT_2, 1.0];
        let pts = sample(&d, 1.0).unwrap();
        for p in &pts {
            let r = (p.x * p.x + p.y * p.y).sqrt();
            assert!((r - 10.0).abs() < 1e-6, "left the circle: {p:?} r={r}");
        }
    }

    #[test]
    fn a_bad_knot_vector_still_draws_something() {
        let d = data(&[(0.0, 0.0), (5.0, 9.0), (10.0, 0.0), (15.0, 9.0)], 3, vec![3.0, 1.0]);
        let pts = sample(&d, 1.0).unwrap();
        assert!(pts.len() >= 2);
    }

    #[test]
    fn fit_point_splines_pass_through_their_fit_points() {
        let d = SplineData {
            degree: 3,
            knots: Vec::new(),
            control: Vec::new(),
            weights: Vec::new(),
            fit: vec![Point::new(0.0, 0.0), Point::new(10.0, 10.0), Point::new(20.0, 0.0)],
        };
        let pts = sample(&d, 1.0).unwrap();
        assert!(pts.iter().any(|p| (p.x - 10.0).abs() < 1e-9 && (p.y - 10.0).abs() < 1e-9));
    }

    #[test]
    fn no_data_draws_nothing() {
        let d = data(&[], 3, Vec::new());
        assert!(sample(&d, 1.0).is_none());
    }
}
