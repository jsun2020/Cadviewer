//! HATCH entities.
//!
//! Until now a HATCH was reported as "not drawn", so every solid fill, wall
//! poche and material pattern in a drawing was simply missing from both the
//! preview and the PDF. This reads the boundary loops (polyline loops with
//! bulges, and edge loops made of lines, arcs, ellipses and splines) and
//! produces
//!
//! * a solid fill, filled even-odd so islands inside the boundary stay open,
//!   or
//! * the pattern's line families swept across the boundary and clipped to it,
//!   with each family's dash pattern laid out along the lines.
//!
//! A pattern whose lines are closer together than a plotter can draw them
//! apart reads as a solid area on paper, so it is filled instead. That keeps
//! a dense AR-CONC from becoming a million hairlines.
//!
//! The pattern line data in a file is already scaled and rotated by the
//! hatch's own scale and angle; only a hatch that lists no lines (a named
//! pattern left to the application) is built from the small table below.

use std::f64::consts::TAU;

use crate::dxf::entities::RawEntity;
use crate::dxf::lexer::Value;
use crate::geom::{Affine, Bounds, PathGeom, Point, SubPath};
use crate::plot::flatten::{Detail, arc_points, bulge_arc_detail, ocs};
use crate::plot::spline::{self, SplineData};

/// Pattern lines closer together than this on paper are drawn as a fill.
const MIN_SPACING_MM: f64 = 0.2;
/// Most hatch lines one family may produce before the hatch is filled.
const MAX_LINES_PER_FAMILY: f64 = 20_000.0;
/// Most segments (dashes) one hatch may emit before it is filled instead.
const MAX_SEGMENTS: usize = 300_000;
/// Most pattern line families a file may declare.
const MAX_FAMILIES: usize = 64;

#[derive(Default)]
pub struct HatchGeom {
    /// Even-odd fill, in paper millimetres.
    pub fill: Option<PathGeom>,
    /// Open strokes for the pattern lines, in paper millimetres.
    pub lines: Option<PathGeom>,
}

struct Loop {
    points: Vec<Point>,
    external: bool,
}

/// One pattern line family in the hatch's own (OCS) coordinates.
#[derive(Clone, Debug)]
struct Family {
    angle: f64,
    base: Point,
    /// Step between successive lines, world axes.
    offset: Point,
    /// Dash lengths: positive dash, negative gap, zero dot.
    dashes: Vec<f64>,
}

struct Cursor<'a> {
    codes: &'a [(i32, Value)],
    at: usize,
}

impl<'a> Cursor<'a> {
    /// Advance to the next group with this code and step past it.
    fn seek(&mut self, code: i32) -> Option<&'a Value> {
        while let Some((c, v)) = self.codes.get(self.at) {
            self.at += 1;
            if *c == code {
                return Some(v);
            }
        }
        None
    }

    /// Take the next group only if it has this code.
    fn take(&mut self, code: i32) -> Option<&'a Value> {
        match self.codes.get(self.at) {
            Some((c, v)) if *c == code => {
                self.at += 1;
                Some(v)
            }
            _ => None,
        }
    }

    fn f(&mut self, code: i32) -> Option<f64> {
        self.take(code).and_then(|v| v.as_f64())
    }

    fn seek_f(&mut self, code: i32) -> Option<f64> {
        self.seek(code).and_then(|v| v.as_f64())
    }

    fn seek_i(&mut self, code: i32) -> Option<i32> {
        self.seek(code).and_then(|v| v.as_i32())
    }
}

fn parse_loops(entity: &RawEntity, detail: Detail) -> (Vec<Loop>, Cursor<'_>) {
    let mut cursor = Cursor { codes: &entity.codes, at: 0 };
    let mut loops = Vec::new();
    let count = cursor.seek_i(91).unwrap_or(0).clamp(0, 100_000);
    for _ in 0..count {
        let Some(flags) = cursor.seek_i(92) else { break };
        let points = if flags & 2 != 0 {
            polyline_loop(&mut cursor, detail)
        } else {
            edge_loop(&mut cursor, detail)
        };
        match points {
            Some(mut points) if points.len() >= 3 => {
                if points.first().zip(points.last()).is_some_and(|(a, b)| a == b) {
                    points.pop();
                }
                loops.push(Loop { points, external: flags & 1 != 0 });
            }
            Some(_) => {}
            // A loop that cannot be read leaves the cursor somewhere
            // unknown; stop rather than misread what follows.
            None => break,
        }
    }
    (loops, cursor)
}

fn polyline_loop(cursor: &mut Cursor, detail: Detail) -> Option<Vec<Point>> {
    let has_bulge = cursor.seek_i(72)? != 0;
    let closed = cursor.seek_i(73).unwrap_or(1) != 0;
    let count = cursor.seek_i(93)?.clamp(0, 1_000_000) as usize;
    let mut vertices: Vec<(Point, f64)> = Vec::with_capacity(count);
    for _ in 0..count {
        let x = cursor.f(10)?;
        let y = cursor.f(20)?;
        let bulge = if has_bulge { cursor.f(42).unwrap_or(0.0) } else { 0.0 };
        vertices.push((Point::new(x, y), bulge));
    }
    let _ = closed; // a hatch boundary is always closed for filling
    let n = vertices.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (a, bulge) = vertices[i];
        let b = vertices[(i + 1) % n].0;
        let seg = bulge_arc_detail(a, b, bulge, detail);
        // Each segment contributes all but its last point: that one is the
        // next segment's first.
        let keep = seg.len().saturating_sub(1);
        out.extend(seg.into_iter().take(keep));
    }
    Some(out)
}

fn edge_loop(cursor: &mut Cursor, detail: Detail) -> Option<Vec<Point>> {
    let edges = cursor.seek_i(93)?.clamp(0, 1_000_000);
    let mut out: Vec<Point> = Vec::new();
    for _ in 0..edges {
        let kind = cursor.seek_i(72)?;
        let pts: Vec<Point> = match kind {
            1 => {
                let (x0, y0, x1, y1) = (cursor.f(10)?, cursor.f(20)?, cursor.f(11)?, cursor.f(21)?);
                vec![Point::new(x0, y0), Point::new(x1, y1)]
            }
            2 => {
                let (cx, cy, r) = (cursor.f(10)?, cursor.f(20)?, cursor.f(40)?);
                let (a0, a1) = (cursor.f(50)?, cursor.f(51)?);
                let ccw = cursor.f(73).unwrap_or(1.0) != 0.0;
                arc_edge(Point::new(cx, cy), r, a0, a1, ccw, detail)
            }
            3 => {
                let (cx, cy, mx, my) = (cursor.f(10)?, cursor.f(20)?, cursor.f(11)?, cursor.f(21)?);
                let ratio = cursor.f(40)?;
                let (a0, a1) = (cursor.f(50)?, cursor.f(51)?);
                let ccw = cursor.f(73).unwrap_or(1.0) != 0.0;
                ellipse_edge(Point::new(cx, cy), Point::new(mx, my), ratio, a0, a1, ccw, detail)
            }
            4 => spline_edge(cursor, detail)?,
            _ => return None,
        };
        for p in pts {
            if out.last() != Some(&p) {
                out.push(p);
            }
        }
    }
    Some(out)
}

fn arc_edge(c: Point, r: f64, a0: f64, a1: f64, ccw: bool, detail: Detail) -> Vec<Point> {
    if r <= 0.0 || !a0.is_finite() || !a1.is_finite() {
        return Vec::new();
    }
    // arc_points always runs counter-clockwise from start to end, so a
    // clockwise edge is the same arc walked backwards.
    let (s, e) = if ccw { (a0, a1) } else { (a1, a0) };
    let sweep = (e - s).to_radians().rem_euclid(TAU);
    let sweep = if sweep < 1e-9 { TAU } else { sweep };
    let mut pts = arc_points(c, r, s, e, detail.segments(r, sweep));
    if !ccw {
        pts.reverse();
    }
    pts
}

fn ellipse_edge(
    c: Point,
    major: Point,
    ratio: f64,
    a0: f64,
    a1: f64,
    ccw: bool,
    detail: Detail,
) -> Vec<Point> {
    let a = (major.x * major.x + major.y * major.y).sqrt();
    if a <= 0.0 || !ratio.is_finite() || !a0.is_finite() || !a1.is_finite() {
        return Vec::new();
    }
    let b = a * ratio;
    let rot = major.y.atan2(major.x);
    let (s, e) = if ccw { (a0, a1) } else { (a1, a0) };
    let sweep = (e - s).to_radians().rem_euclid(TAU);
    let sweep = if sweep < 1e-9 { TAU } else { sweep };
    let aspect = (a / b.abs().max(a * 0.01)).sqrt();
    let steps = ((detail.segments(a, sweep) as f64 * aspect).ceil() as usize).clamp(16, 4096);
    let mut pts: Vec<Point> = (0..=steps)
        .map(|i| {
            let t = s.to_radians() + sweep * i as f64 / steps as f64;
            let (x, y) = (a * t.cos(), b * t.sin());
            Point::new(c.x + x * rot.cos() - y * rot.sin(), c.y + x * rot.sin() + y * rot.cos())
        })
        .collect();
    if !ccw {
        pts.reverse();
    }
    pts
}

fn spline_edge(cursor: &mut Cursor, detail: Detail) -> Option<Vec<Point>> {
    let degree = cursor.seek_i(94)?.max(1) as usize;
    let rational = cursor.seek_i(73).unwrap_or(0) != 0;
    let _periodic = cursor.seek_i(74);
    let knot_count = cursor.seek_i(95)?.clamp(0, 100_000) as usize;
    let control_count = cursor.seek_i(96)?.clamp(0, 100_000) as usize;
    let mut knots = Vec::with_capacity(knot_count);
    for _ in 0..knot_count {
        knots.push(cursor.f(40)?);
    }
    let mut control = Vec::with_capacity(control_count);
    let mut weights = Vec::new();
    for _ in 0..control_count {
        let x = cursor.f(10)?;
        let y = cursor.f(20)?;
        control.push(Point::new(x, y));
        if rational {
            weights.push(cursor.f(42).unwrap_or(1.0));
        }
    }
    // Optional fit data (R2010+) follows; step past it so the next edge's
    // 72 is what the cursor finds.
    let mut fit = Vec::new();
    if let Some(n) = cursor.take(97).and_then(|v| v.as_i32()) {
        for _ in 0..n.clamp(0, 100_000) {
            let x = cursor.f(11)?;
            let y = cursor.f(21)?;
            fit.push(Point::new(x, y));
        }
        let _ = (cursor.f(12), cursor.f(22), cursor.f(13), cursor.f(23));
    }
    let paper_per_unit = match detail {
        Detail::Paper { paper_per_unit } => paper_per_unit,
        Detail::Coarse => 0.0,
    };
    let data = SplineData { degree, knots, control, weights, fit };
    spline::sample(&data, paper_per_unit)
}

/// The pattern line families the hatch declares (already scaled and rotated
/// by the file), or, when it declares none, those built from its name,
/// angle and scale.
fn families(entity: &RawEntity, cursor: &mut Cursor) -> Vec<Family> {
    let _style = cursor.seek_i(75);
    let _pattern_type = cursor.seek_i(76);
    let angle = cursor.seek_f(52).unwrap_or(0.0);
    let scale = cursor.seek_f(41).filter(|s| *s > 0.0).unwrap_or(1.0);
    let _double = cursor.seek_i(77);
    let count = cursor.seek_i(78).unwrap_or(0).clamp(0, MAX_FAMILIES as i32);

    let mut out = Vec::new();
    for _ in 0..count {
        let Some(a) = cursor.seek_f(53) else { break };
        let (bx, by) = (cursor.f(43).unwrap_or(0.0), cursor.f(44).unwrap_or(0.0));
        let (ox, oy) = (cursor.f(45).unwrap_or(0.0), cursor.f(46).unwrap_or(0.0));
        let n = cursor.take(79).and_then(|v| v.as_i32()).unwrap_or(0).clamp(0, 64);
        let mut dashes = Vec::new();
        for _ in 0..n {
            if let Some(d) = cursor.f(49) {
                dashes.push(d);
            }
        }
        if [a, bx, by, ox, oy].iter().all(|v| v.is_finite()) {
            out.push(Family {
                angle: a.to_radians(),
                base: Point::new(bx, by),
                offset: Point::new(ox, oy),
                dashes,
            });
        }
    }
    if !out.is_empty() {
        return out;
    }
    let name = entity.text(2, crate::encoding::Codepage::Latin1).unwrap_or_default();
    builtin(&name, angle.to_radians(), scale)
}

/// (angle deg, base x, base y, delta-x, delta-y, dashes) in .pat form, where
/// the delta is in the line's own frame.
type PatLine = (f64, f64, f64, f64, f64, &'static [f64]);

fn builtin_table(name: &str) -> &'static [PatLine] {
    match name.to_ascii_uppercase().as_str() {
        "ANSI32" => &[(45.0, 0.0, 0.0, 0.0, 9.525, &[]), (45.0, 4.490, 0.0, 0.0, 9.525, &[])],
        "ANSI33" => &[
            (45.0, 0.0, 0.0, 0.0, 6.35, &[]),
            (45.0, 4.490, 0.0, 0.0, 6.35, &[3.175, -1.5875]),
        ],
        "ANSI37" => &[(45.0, 0.0, 0.0, 0.0, 3.175, &[]), (135.0, 0.0, 0.0, 0.0, 3.175, &[])],
        "ANSI38" => &[
            (45.0, 0.0, 0.0, 0.0, 3.175, &[]),
            (135.0, 0.0, 0.0, 6.35, 3.175, &[7.9375, -4.7625]),
        ],
        "LINE" => &[(0.0, 0.0, 0.0, 0.0, 3.175, &[])],
        "NET" => &[(0.0, 0.0, 0.0, 0.0, 3.175, &[]), (90.0, 0.0, 0.0, 0.0, 3.175, &[])],
        // ANSI31 (iron / general) is also the sensible stand-in for a name
        // this table does not know: some diagonal hatching beats none.
        _ => &[(45.0, 0.0, 0.0, 0.0, 3.175, &[])],
    }
}

fn builtin(name: &str, angle: f64, scale: f64) -> Vec<Family> {
    builtin_table(name)
        .iter()
        .map(|(a, bx, by, dx, dy, dashes)| {
            let line_angle = a.to_radians() + angle;
            let (s, c) = angle.sin_cos();
            let base = Point::new((bx * c - by * s) * scale, (bx * s + by * c) * scale);
            // Delta is in the line's own frame; rotate it to world axes.
            let (ls, lc) = line_angle.sin_cos();
            let offset = Point::new((dx * lc - dy * ls) * scale, (dx * ls + dy * lc) * scale);
            Family {
                angle: line_angle,
                base,
                offset,
                dashes: dashes.iter().map(|d| d * scale).collect(),
            }
        })
        .collect()
}

/// Extent of the hatch boundary in drawing units, or `None` when it cannot be
/// read. Used for culling and for the model extents.
pub fn extent(entity: &RawEntity) -> Option<Bounds> {
    let (loops, _) = parse_loops(entity, Detail::Coarse);
    let o = ocs(entity);
    let mut b = Bounds::empty();
    for l in &loops {
        for p in &l.points {
            b.add(match o {
                Some(o) => o.apply(*p),
                None => *p,
            });
        }
    }
    b.valid().then_some(b)
}

/// Build the geometry for one HATCH, placed on the page by `t`.
///
/// `clip` is the visible paper rectangle in millimetres. A hatch wholly
/// outside it costs one bounds comparison and yields nothing. `None` means
/// the hatch could not be read at all.
pub fn plot(entity: &RawEntity, t: Affine, clip: Bounds) -> Option<HatchGeom> {
    let detail = Detail::Paper { paper_per_unit: t.max_scale() };
    let (mut loops, mut cursor) = parse_loops(entity, detail);
    if loops.is_empty() {
        return None;
    }
    // Style 2 ("ignore") fills everything inside the outermost loops.
    let style = {
        let mut probe = Cursor { codes: &entity.codes, at: cursor.at };
        probe.seek_i(75).unwrap_or(0)
    };
    if style == 2 && loops.iter().any(|l| l.external) {
        loops.retain(|l| l.external);
    }

    let t = match ocs(entity) {
        Some(o) => o.then(t),
        None => t,
    };

    let mut bounds = Bounds::empty();
    for l in &loops {
        for p in &l.points {
            bounds.add(t.apply(*p));
        }
    }
    if !bounds.valid() {
        return None;
    }
    if !bounds.intersects(clip) {
        return Some(HatchGeom::default());
    }

    let to_paper = |loops: &[Loop]| PathGeom {
        subpaths: loops
            .iter()
            .map(|l| SubPath { points: l.points.iter().map(|p| t.apply(*p)).collect(), closed: true })
            .collect(),
    };

    let solid = entity.int(70, 0) == 1 || entity.text(2, crate::encoding::Codepage::Latin1).is_some_and(|n| n.eq_ignore_ascii_case("SOLID"));
    if solid {
        return Some(HatchGeom { fill: Some(to_paper(&loops)), lines: None });
    }

    let families = families(entity, &mut cursor);
    let scale = t.max_scale();
    match sweep_families(&loops, &families, scale, t) {
        Some(lines) if !lines.subpaths.is_empty() => Some(HatchGeom { fill: None, lines: Some(lines) }),
        Some(_) => Some(HatchGeom::default()),
        // Too dense to draw as lines: it reads as a solid area.
        None => Some(HatchGeom { fill: Some(to_paper(&loops)), lines: None }),
    }
}

/// Sweep every family across the loops. `None` when the pattern is too fine
/// or too heavy to draw as separate lines.
fn sweep_families(loops: &[Loop], families: &[Family], scale: f64, t: Affine) -> Option<PathGeom> {
    let mut out: Vec<SubPath> = Vec::new();
    let mut segments = 0usize;
    for family in families {
        let (sn, cs) = family.angle.sin_cos();
        let u = (cs, sn);
        let v = (-sn, cs);
        let dy = family.offset.x * v.0 + family.offset.y * v.1;
        let dx = family.offset.x * u.0 + family.offset.y * u.1;
        if dy.abs() * scale < MIN_SPACING_MM {
            if dy.abs() < 1e-12 {
                // No spacing means no repeat: a single line, or garbage.
                continue;
            }
            return None;
        }
        let local: Vec<Vec<(f64, f64)>> = loops
            .iter()
            .map(|l| l.points.iter().map(|p| (p.x * u.0 + p.y * u.1, p.x * v.0 + p.y * v.1)).collect())
            .collect();
        let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
        for lp in &local {
            for (_, y) in lp {
                y_min = y_min.min(*y);
                y_max = y_max.max(*y);
            }
        }
        let by = family.base.x * v.0 + family.base.y * v.1;
        let bx = family.base.x * u.0 + family.base.y * u.1;
        let k1 = (y_min - by) / dy;
        let k2 = (y_max - by) / dy;
        let (lo, hi) = (k1.min(k2).ceil(), k1.max(k2).floor());
        if !lo.is_finite() || !hi.is_finite() || hi < lo {
            continue;
        }
        if hi - lo + 1.0 > MAX_LINES_PER_FAMILY {
            return None;
        }
        let pattern_len: f64 = family.dashes.iter().map(|d| d.abs()).sum();
        let to_world = |x: f64, y: f64| Point::new(x * u.0 + y * v.0, x * u.1 + y * v.1);

        let mut k = lo as i64;
        let last = hi as i64;
        let mut crossings: Vec<f64> = Vec::new();
        while k <= last {
            let y = by + k as f64 * dy;
            let anchor = bx + k as f64 * dx;
            crossings.clear();
            for lp in &local {
                let n = lp.len();
                for i in 0..n {
                    let (x0, y0) = lp[i];
                    let (x1, y1) = lp[(i + 1) % n];
                    if (y0 <= y) != (y1 <= y) {
                        crossings.push(x0 + (y - y0) * (x1 - x0) / (y1 - y0));
                    }
                }
            }
            crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for pair in crossings.chunks_exact(2) {
                let (x0, x1) = (pair[0], pair[1]);
                if x1 - x0 <= 1e-12 {
                    continue;
                }
                if family.dashes.is_empty() || pattern_len <= 1e-12 {
                    out.push(stroke(to_world(x0, y), to_world(x1, y), t));
                    segments += 1;
                } else {
                    dash_interval(x0, x1, anchor, &family.dashes, pattern_len, scale, |a, b| {
                        out.push(stroke(to_world(a, y), to_world(b, y), t));
                        segments += 1;
                    });
                }
                if segments > MAX_SEGMENTS {
                    return None;
                }
            }
            k += 1;
        }
    }
    Some(PathGeom { subpaths: out })
}

fn stroke(a: Point, b: Point, t: Affine) -> SubPath {
    SubPath { points: vec![t.apply(a), t.apply(b)], closed: false }
}

/// Lay a dash pattern along `[x0, x1]`, with the pattern starting at `anchor`.
fn dash_interval(
    x0: f64,
    x1: f64,
    anchor: f64,
    dashes: &[f64],
    pattern_len: f64,
    scale: f64,
    mut emit: impl FnMut(f64, f64),
) {
    // Where in the pattern x0 falls.
    let mut s = (x0 - anchor).rem_euclid(pattern_len);
    let mut index = 0usize;
    while index < dashes.len() && s >= dashes[index].abs() {
        s -= dashes[index].abs();
        index += 1;
    }
    if index >= dashes.len() {
        index = 0;
        s = 0.0;
    }
    // A dot is a zero-length dash; give it a visible 0.15 mm on paper.
    let dot = 0.15 / scale.abs().max(1e-12);
    let mut x = x0;
    let mut guard = 0usize;
    while x < x1 && guard < MAX_SEGMENTS {
        let d = dashes[index];
        let remaining = (d.abs() - s).max(0.0);
        if d == 0.0 {
            emit(x, (x + dot).min(x1));
            // A dot occupies no pattern length; move on without stalling.
            index = (index + 1) % dashes.len();
            s = 0.0;
            guard += 1;
            if dashes.iter().all(|v| *v == 0.0) {
                break;
            }
            continue;
        }
        let end = (x + remaining).min(x1);
        if d > 0.0 {
            emit(x, end);
        }
        x = end;
        index = (index + 1) % dashes.len();
        s = 0.0;
        guard += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf::lexer::Value;

    fn entity(codes: Vec<(i32, Value)>) -> RawEntity {
        RawEntity { kind: "HATCH".to_owned(), codes }
    }

    fn f(code: i32, v: f64) -> (i32, Value) {
        (code, Value::F64(v))
    }

    fn i(code: i32, v: i32) -> (i32, Value) {
        (code, Value::I32(v))
    }

    fn s(code: i32, v: &str) -> (i32, Value) {
        (code, Value::Str(v.as_bytes().to_vec()))
    }

    /// A square polyline-loop hatch with `size` sides.
    fn square(size: f64, solid: bool, tail: Vec<(i32, Value)>) -> RawEntity {
        let mut codes = vec![
            s(2, if solid { "SOLID" } else { "ANSI31" }),
            i(70, solid as i32),
            i(71, 0),
            i(91, 1),
            i(92, 3),
            i(72, 0),
            i(73, 1),
            i(93, 4),
            f(10, 0.0),
            f(20, 0.0),
            f(10, size),
            f(20, 0.0),
            f(10, size),
            f(20, size),
            f(10, 0.0),
            f(20, size),
            i(97, 0),
            i(75, 0),
            i(76, 1),
        ];
        codes.extend(tail);
        entity(codes)
    }

    fn page() -> Bounds {
        let mut b = Bounds::empty();
        b.add(Point::new(-1000.0, -1000.0));
        b.add(Point::new(1000.0, 1000.0));
        b
    }

    #[test]
    fn a_solid_hatch_becomes_an_even_odd_fill() {
        let h = square(50.0, true, vec![]);
        let g = plot(&h, Affine::identity(), page()).expect("hatch should be read");
        let fill = g.fill.expect("solid hatch must fill");
        assert_eq!(fill.subpaths.len(), 1);
        assert!((fill.bounds().width() - 50.0).abs() < 1e-9);
        assert!(g.lines.is_none());
    }

    #[test]
    fn a_pattern_hatch_draws_clipped_lines_not_a_fill() {
        // One 45 degree family, 5 units apart perpendicular to the lines.
        let tail = vec![
            f(52, 0.0),
            f(41, 1.0),
            i(77, 0),
            i(78, 1),
            f(53, 45.0),
            f(43, 0.0),
            f(44, 0.0),
            f(45, -3.5355339),
            f(46, 3.5355339),
            i(79, 0),
        ];
        let h = square(50.0, false, tail);
        let g = plot(&h, Affine::identity(), page()).unwrap();
        assert!(g.fill.is_none());
        let lines = g.lines.expect("pattern lines");
        assert!(lines.subpaths.len() >= 15, "got {}", lines.subpaths.len());
        // Every line end must lie on or inside the boundary square.
        for sp in &lines.subpaths {
            for p in &sp.points {
                assert!(p.x > -1e-6 && p.x < 50.0 + 1e-6 && p.y > -1e-6 && p.y < 50.0 + 1e-6, "{p:?}");
            }
        }
    }

    #[test]
    fn a_pattern_denser_than_a_plotter_can_draw_reads_as_solid() {
        // 0.05 mm spacing on paper.
        let tail = vec![
            f(52, 0.0),
            f(41, 1.0),
            i(77, 0),
            i(78, 1),
            f(53, 0.0),
            f(43, 0.0),
            f(44, 0.0),
            f(45, 0.0),
            f(46, 0.05),
            i(79, 0),
        ];
        let g = plot(&square(50.0, false, tail), Affine::identity(), page()).unwrap();
        assert!(g.fill.is_some() && g.lines.is_none());
    }

    #[test]
    fn a_hatch_off_the_page_costs_nothing() {
        let mut far = Bounds::empty();
        far.add(Point::new(5000.0, 5000.0));
        far.add(Point::new(6000.0, 6000.0));
        let g = plot(&square(50.0, true, vec![]), Affine::identity(), far).unwrap();
        assert!(g.fill.is_none() && g.lines.is_none());
    }

    #[test]
    fn a_hatch_with_no_boundary_is_unreadable() {
        let h = entity(vec![s(2, "SOLID"), i(70, 1), i(91, 0)]);
        assert!(plot(&h, Affine::identity(), page()).is_none());
    }

    #[test]
    fn a_named_pattern_without_lines_still_hatches() {
        let tail = vec![f(52, 0.0), f(41, 10.0), i(77, 0), i(78, 0)];
        let g = plot(&square(100.0, false, tail), Affine::identity(), page()).unwrap();
        assert!(g.lines.is_some_and(|l| l.subpaths.len() >= 3), "ANSI31 at scale 10 must draw lines");
    }

    #[test]
    fn an_edge_loop_of_four_lines_is_read() {
        let mut codes = vec![s(2, "SOLID"), i(70, 1), i(91, 1), i(92, 1), i(93, 4)];
        for (x0, y0, x1, y1) in [(0.0, 0.0, 10.0, 0.0), (10.0, 0.0, 10.0, 10.0), (10.0, 10.0, 0.0, 10.0), (0.0, 10.0, 0.0, 0.0)] {
            codes.extend([i(72, 1), f(10, x0), f(20, y0), f(11, x1), f(21, y1)]);
        }
        codes.push(i(97, 0));
        let g = plot(&entity(codes), Affine::identity(), page()).unwrap();
        assert!((g.fill.unwrap().bounds().width() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn an_island_stays_open_under_even_odd() {
        // Two loops: the outer 100 square and an inner 20 square.
        let mut codes = vec![s(2, "SOLID"), i(70, 1), i(91, 2)];
        for (lo, hi, flag) in [(0.0, 100.0, 1), (40.0, 60.0, 0)] {
            codes.extend([i(92, 2 | flag), i(72, 0), i(73, 1), i(93, 4)]);
            for (x, y) in [(lo, lo), (hi, lo), (hi, hi), (lo, hi)] {
                codes.extend([f(10, x), f(20, y)]);
            }
            codes.push(i(97, 0));
        }
        let g = plot(&entity(codes), Affine::identity(), page()).unwrap();
        assert_eq!(g.fill.unwrap().subpaths.len(), 2, "both loops go into one even-odd fill");
    }

    #[test]
    fn dashes_are_laid_along_the_line() {
        let mut got = Vec::new();
        dash_interval(0.0, 10.0, 0.0, &[2.0, -2.0], 4.0, 1.0, |a, b| got.push((a, b)));
        assert_eq!(got, vec![(0.0, 2.0), (4.0, 6.0), (8.0, 10.0)]);
    }

    #[test]
    fn the_dash_pattern_is_anchored_not_restarted_at_the_boundary() {
        let mut got = Vec::new();
        // The interval starts 1 unit into a dash that began at the anchor.
        dash_interval(1.0, 6.0, 0.0, &[2.0, -2.0], 4.0, 1.0, |a, b| got.push((a, b)));
        assert_eq!(got, vec![(1.0, 2.0), (4.0, 6.0)]);
    }
}
