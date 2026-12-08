//! Wide polylines.
//!
//! An LWPOLYLINE or POLYLINE with a width is plotted as a filled band, not as
//! a line of some lineweight: the width is geometry, in drawing units, and
//! grows and shrinks with the drawing scale. Walls, bus bars and borders drawn
//! this way lost all their thickness when only the centre line was stroked.
//!
//! The band is built as one quad per sampled segment plus a mitre wedge at
//! each bend, every piece wound the same way so that the non-zero fill rule
//! takes the union of them and overlapping pieces cannot cancel.

use crate::geom::{PathGeom, Point, SubPath};
use crate::plot::flatten::{Detail, bulge_arc_detail};

#[derive(Clone, Copy, Debug)]
pub struct WideVertex {
    pub p: Point,
    pub bulge: f64,
    /// Width at this vertex, in drawing units.
    pub w0: f64,
    /// Width at the end of the segment that starts here.
    pub w1: f64,
}

/// Narrower than this on paper a band is indistinguishable from a hairline,
/// and stroking it is cheaper and crisper than filling it.
const MIN_BAND_MM: f64 = 0.04;

/// Beyond this many bend wedges per polyline the joins are skipped: a
/// damaged file with a million-vertex wide polyline must not stall a page.
const MAX_VERTICES: usize = 200_000;

pub fn is_visibly_wide(vertices: &[WideVertex], paper_per_unit: f64) -> bool {
    let widest = vertices.iter().fold(0.0_f64, |m, v| m.max(v.w0).max(v.w1));
    widest.is_finite() && widest * paper_per_unit.abs() >= MIN_BAND_MM
}

fn ccw(points: &mut Vec<Point>) {
    let mut area = 0.0;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        area += a.x * b.y - b.x * a.y;
    }
    if area < 0.0 {
        points.reverse();
    }
}

fn push_piece(out: &mut Vec<SubPath>, mut points: Vec<Point>) {
    if points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return;
    }
    ccw(&mut points);
    out.push(SubPath { points, closed: true });
}

fn unit(a: Point, b: Point) -> Option<(f64, f64)> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt();
    (len > 1e-12).then(|| (dx / len, dy / len))
}

/// Build the filled band, in drawing units. `None` when nothing could be
/// built (no segment of non-zero length).
pub fn band(vertices: &[WideVertex], closed: bool, detail: Detail) -> Option<PathGeom> {
    if vertices.len() < 2 || vertices.len() > MAX_VERTICES {
        return None;
    }
    let n = vertices.len();
    let segment_count = if closed { n } else { n - 1 };

    // One entry per sampled point: position and half width.
    struct Run {
        points: Vec<(Point, f64)>,
    }
    let mut runs: Vec<Run> = Vec::with_capacity(segment_count);
    for i in 0..segment_count {
        let a = vertices[i];
        let b = vertices[(i + 1) % n];
        let pts = bulge_arc_detail(a.p, b.p, a.bulge, detail);
        if pts.len() < 2 {
            continue;
        }
        // Width varies linearly with distance along the segment.
        let mut cumulative = Vec::with_capacity(pts.len());
        let mut total = 0.0;
        cumulative.push(0.0);
        for pair in pts.windows(2) {
            total += ((pair[1].x - pair[0].x).powi(2) + (pair[1].y - pair[0].y).powi(2)).sqrt();
            cumulative.push(total);
        }
        let points = pts
            .iter()
            .zip(&cumulative)
            .map(|(p, s)| {
                let f = if total > 0.0 { s / total } else { 0.0 };
                (*p, (a.w0 + (a.w1 - a.w0) * f) * 0.5)
            })
            .collect();
        runs.push(Run { points });
    }
    if runs.is_empty() {
        return None;
    }

    let mut pieces: Vec<SubPath> = Vec::new();
    // End direction and half width of the previous piece, for the wedge.
    let mut previous: Option<((f64, f64), f64, Point)> = None;
    let first_start = runs.first().and_then(|r| r.points.first()).map(|(p, _)| *p);

    let mut first_dir: Option<((f64, f64), f64)> = None;
    for run in &runs {
        for pair in run.points.windows(2) {
            let (p0, h0) = pair[0];
            let (p1, h1) = pair[1];
            let Some(d) = unit(p0, p1) else { continue };
            let n = (-d.1, d.0);
            push_piece(
                &mut pieces,
                vec![
                    Point::new(p0.x + n.0 * h0, p0.y + n.1 * h0),
                    Point::new(p1.x + n.0 * h1, p1.y + n.1 * h1),
                    Point::new(p1.x - n.0 * h1, p1.y - n.1 * h1),
                    Point::new(p0.x - n.0 * h0, p0.y - n.1 * h0),
                ],
            );
            if first_dir.is_none() {
                first_dir = Some((d, h0));
            }
            if let Some((pd, ph, at)) = previous {
                wedge(&mut pieces, at, pd, ph, d, h0);
            }
            previous = Some((d, h1, p1));
        }
    }
    // A closed polyline also bends where it comes back to its start.
    if closed
        && let (Some((pd, ph, at)), Some((fd, fh)), Some(start)) = (previous, first_dir, first_start)
        && (at.x - start.x).abs() < 1e-9 * (1.0 + at.x.abs())
        && (at.y - start.y).abs() < 1e-9 * (1.0 + at.y.abs())
    {
        wedge(&mut pieces, at, pd, ph, fd, fh);
    }

    (!pieces.is_empty()).then_some(PathGeom { subpaths: pieces })
}

/// Fill the gap on the outside of a bend between two bands that meet at `at`.
fn wedge(out: &mut Vec<SubPath>, at: Point, d1: (f64, f64), h1: f64, d2: (f64, f64), h2: f64) {
    let cross = d1.0 * d2.1 - d1.1 * d2.0;
    let dot = d1.0 * d2.0 + d1.1 * d2.1;
    // A bend of under about a degree leaves a gap thinner than anything
    // visible; skipping it keeps arcs, which are many tiny bends, cheap.
    if cross.abs() < 0.017 && dot > 0.0 {
        return;
    }
    // The outside of a left turn is the right-hand side.
    let side = if cross > 0.0 { -1.0 } else { 1.0 };
    let n1 = (-d1.1 * side, d1.0 * side);
    let n2 = (-d2.1 * side, d2.0 * side);
    let a = Point::new(at.x + n1.0 * h1, at.y + n1.1 * h1);
    let b = Point::new(at.x + n2.0 * h2, at.y + n2.1 * h2);
    let denominator = 1.0 + (n1.0 * n2.0 + n1.1 * n2.1);
    if denominator > 0.1 && (h1 - h2).abs() < 1e-9 * (1.0 + h1.abs()) {
        // Mitre: the two outer edges meet at a single point.
        let m = Point::new(
            at.x + (n1.0 * h1 + n2.0 * h2) / denominator,
            at.y + (n1.1 * h1 + n2.1 * h2) / denominator,
        );
        push_piece(out, vec![at, a, m, b]);
    } else {
        // A very sharp reversal would spike; bevel it instead.
        push_piece(out, vec![at, a, b]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f64, y: f64, w: f64) -> WideVertex {
        WideVertex { p: Point::new(x, y), bulge: 0.0, w0: w, w1: w }
    }

    fn bounds(g: &PathGeom) -> crate::geom::Bounds {
        g.bounds()
    }

    #[test]
    fn a_straight_wide_segment_is_a_band_of_that_width() {
        let g = band(&[v(0.0, 0.0, 10.0), v(100.0, 0.0, 10.0)], false, Detail::Coarse).unwrap();
        let b = bounds(&g);
        assert!((b.height() - 10.0).abs() < 1e-9, "height {}", b.height());
        assert!((b.width() - 100.0).abs() < 1e-9, "width {}", b.width());
    }

    #[test]
    fn a_right_angle_corner_is_mitred_not_notched() {
        // An L whose outer corner must reach (105, -5): a bevel would stop
        // short of it.
        let g = band(
            &[v(0.0, 0.0, 10.0), v(100.0, 0.0, 10.0), v(100.0, 100.0, 10.0)],
            false,
            Detail::Coarse,
        )
        .unwrap();
        let reaches_corner = g
            .subpaths
            .iter()
            .flat_map(|s| &s.points)
            .any(|p| (p.x - 105.0).abs() < 1e-6 && (p.y + 5.0).abs() < 1e-6);
        assert!(reaches_corner, "outer corner is missing its mitre point");
    }

    #[test]
    fn every_piece_winds_the_same_way() {
        let g = band(
            &[v(0.0, 0.0, 6.0), v(50.0, 0.0, 6.0), v(50.0, 50.0, 6.0), v(0.0, 50.0, 6.0)],
            true,
            Detail::Coarse,
        )
        .unwrap();
        for piece in &g.subpaths {
            let mut area = 0.0;
            for i in 0..piece.points.len() {
                let a = piece.points[i];
                let b = piece.points[(i + 1) % piece.points.len()];
                area += a.x * b.y - b.x * a.y;
            }
            assert!(area >= 0.0, "a clockwise piece would cancel its neighbour");
        }
    }

    #[test]
    fn a_tapered_segment_narrows() {
        let g = band(
            &[WideVertex { p: Point::new(0.0, 0.0), bulge: 0.0, w0: 20.0, w1: 0.0 }, v(100.0, 0.0, 0.0)],
            false,
            Detail::Coarse,
        )
        .unwrap();
        let b = bounds(&g);
        assert!((b.height() - 20.0).abs() < 1e-9, "starts 20 wide: {}", b.height());
    }

    #[test]
    fn hairline_widths_are_not_worth_a_band() {
        let verts = [v(0.0, 0.0, 0.001), v(10.0, 0.0, 0.001)];
        assert!(!is_visibly_wide(&verts, 1.0));
        assert!(is_visibly_wide(&[v(0.0, 0.0, 1.0), v(10.0, 0.0, 1.0)], 1.0));
    }

    #[test]
    fn a_degenerate_polyline_builds_nothing() {
        assert!(band(&[v(1.0, 1.0, 5.0), v(1.0, 1.0, 5.0)], false, Detail::Coarse).is_none());
    }
}
