use std::f64::consts::TAU;

use crate::dxf::entities::RawEntity;
use crate::geom::{Affine, PathGeom, Point, SubPath};
use crate::plot::spline::{self, SplineData};
use crate::plot::wide::{self, WideVertex};

/// Points used to approximate a full circle when only bounds are wanted
/// (sheet detection, extents). The error is about 0.1% of the radius.
const CIRCLE_SEGMENTS: usize = 72;

/// Largest distance, on paper, between a true curve and its chord
/// approximation. 4 microns is far below one device pixel at any zoom the
/// viewer offers short of the extreme, and the fixed 72 segments it replaces
/// were visibly faceted on any circle larger than a few millimetres.
const CHORD_TOLERANCE_MM: f64 = 0.004;

/// Upper bound on the segments one full turn may use, so an absurd radius in
/// a damaged file cannot allocate without limit.
const MAX_SEGMENTS_PER_TURN: f64 = 2048.0;

/// How finely curves are cut into segments.
#[derive(Clone, Copy, Debug)]
pub enum Detail {
    /// 72 segments per turn, whatever the size. Right when only the extent
    /// of the geometry matters.
    Coarse,
    /// Fine enough for the page: `paper_per_unit` converts the entity's own
    /// units to paper millimetres, so a big circle gets more segments and a
    /// tiny one fewer.
    Paper { paper_per_unit: f64 },
}

impl Detail {
    /// Segments needed for an arc of `sweep` radians and the given radius in
    /// the entity's own units.
    pub fn segments(self, radius: f64, sweep: f64) -> usize {
        let sweep = sweep.abs();
        match self {
            Detail::Coarse => ((sweep / TAU) * CIRCLE_SEGMENTS as f64).ceil().max(2.0) as usize,
            Detail::Paper { paper_per_unit } => {
                let r = radius.abs() * paper_per_unit.abs();
                if !r.is_finite() || r <= 0.0 {
                    return 2;
                }
                // Chord error of a segment spanning angle `a` is
                // r * (1 - cos(a / 2)), so the widest allowed step is
                // 2 * acos(1 - tol / r).
                let step = if r <= CHORD_TOLERANCE_MM {
                    std::f64::consts::PI
                } else {
                    2.0 * (1.0 - CHORD_TOLERANCE_MM / r).acos()
                };
                let by_error = (sweep / step).ceil();
                // Never fewer than 16 per full turn, so tiny circles still
                // read as round rather than as hexagons.
                let floor = ((sweep / TAU) * 16.0).ceil();
                by_error
                    .max(floor)
                    .min((sweep / TAU * MAX_SEGMENTS_PER_TURN).ceil().max(2.0))
                    .max(2.0) as usize
            }
        }
    }
}

pub struct FlatGeom {
    pub geom: PathGeom,
    /// True for area entities (SOLID, TRACE, wide polylines) that AutoCAD
    /// fills rather than strokes. 3DFACE is outlined, not filled.
    pub filled: bool,
}

/// Angles closer together than this are treated as a full turn rather than
/// a degenerate arc: `360deg.to_radians()` need not land exactly on `TAU`,
/// so a full circle can normalise to either side of zero.
const SWEEP_EPSILON: f64 = 1e-9;

/// Normalise a start/end angle pair into a strictly positive CCW sweep.
///
/// DXF arcs always run counter-clockwise, so an end angle numerically below
/// the start angle means the arc crosses zero. This is done arithmetically
/// rather than by adding turns in a loop: this code parses untrusted files,
/// and an absurd (but finite) angle such as `1e300` needs ~1.6e298
/// iterations to come into range, which is a hang with no error message.
/// Non-finite input never terminates at all — the lexer clamps those, and
/// the callers here reject them again so the property holds for any caller.
fn normalised_sweep(start: f64, end: f64) -> f64 {
    let sweep = (end - start).rem_euclid(TAU);
    if sweep <= SWEEP_EPSILON { TAU } else { sweep }
}

/// Sample a circular arc counter-clockwise from `start_deg` to `end_deg`.
///
/// Returns no points at all when any input is non-finite, so a corrupt file
/// drops one entity instead of hanging the whole export.
pub fn arc_points(
    center: Point,
    radius: f64,
    start_deg: f64,
    end_deg: f64,
    segments: usize,
) -> Vec<Point> {
    if !center.x.is_finite()
        || !center.y.is_finite()
        || !radius.is_finite()
        || !start_deg.is_finite()
        || !end_deg.is_finite()
    {
        return Vec::new();
    }
    let start = start_deg.to_radians();
    let sweep = normalised_sweep(start, end_deg.to_radians());
    let steps = segments.max(2);
    (0..=steps)
        .map(|i| {
            let a = start + sweep * (i as f64) / (steps as f64);
            Point::new(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect()
}

/// Expand a polyline bulge into sampled arc points.
///
/// `bulge` is tan(theta/4) where theta is the included angle; 1.0 is a
/// semicircle and 0.0 is a straight segment. Per the DXF convention, the
/// arc's sagitta (the offset of the arc's midpoint from the chord) is
/// `bulge * chord/2` along the perpendicular obtained by rotating the
/// a->b direction 90 degrees counter-clockwise, i.e. `(-dy, dx)/chord`.
/// The circle's center then sits on the *opposite* side of the chord from
/// that sagitta point, at signed distance `radius * cos(theta/2)` (the
/// apothem) along the same perpendicular -- and the arc is walked from
/// `a` by *subtracting* `theta` (not adding it), which is what actually
/// carries the sampled points through the sagitta point on the way to
/// `b`. Verified by hand against a quarter-circle (bulge = tan(22.5 deg))
/// and the semicircle test below before coding this.
pub fn bulge_arc(a: Point, b: Point, bulge: f64) -> Vec<Point> {
    bulge_arc_detail(a, b, bulge, Detail::Coarse)
}

/// [`bulge_arc`] with the segment count chosen by `detail`.
pub fn bulge_arc_detail(a: Point, b: Point, bulge: f64, detail: Detail) -> Vec<Point> {
    if !bulge.is_finite() || bulge.abs() < 1e-12 {
        return vec![a, b];
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let chord = (dx * dx + dy * dy).sqrt();
    if chord < 1e-12 {
        return vec![a, b];
    }
    let theta = 4.0 * bulge.atan();
    let radius = (chord / 2.0) / (theta / 2.0).sin();
    let apothem = radius * (theta / 2.0).cos();
    let mid = Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
    let nx = -dy / chord;
    let ny = dx / chord;
    let center = Point::new(mid.x - nx * apothem, mid.y - ny * apothem);

    let start = (a.y - center.y).atan2(a.x - center.x);
    let sweep = -theta;
    let radius_mag = radius.abs();
    let steps = detail.segments(radius_mag, theta);
    (0..=steps)
        .map(|i| {
            let ang = start + sweep * (i as f64) / (steps as f64);
            Point::new(center.x + radius_mag * ang.cos(), center.y + radius_mag * ang.sin())
        })
        .collect()
}

fn transformed(points: Vec<Point>, t: Affine, closed: bool) -> FlatGeom {
    FlatGeom {
        geom: PathGeom {
            subpaths: vec![SubPath {
                points: points.into_iter().map(|p| t.apply(p)).collect(),
                closed,
            }],
        },
        filled: false,
    }
}

/// Flatten one entity's geometry into transformed polylines.
///
/// Returns `None` for entity kinds this stage does not draw, so the caller
/// can count and report them rather than silently dropping them.
pub fn flatten(entity: &RawEntity, t: Affine) -> Option<FlatGeom> {
    flatten_detail(entity, t, Detail::Paper { paper_per_unit: t.max_scale() })
}

/// [`flatten`] at the coarse 72-segments-per-turn detail, for callers that
/// only want the geometry's extent. Skips the work of fine tessellation and
/// of building wide-polyline bands.
pub fn flatten_coarse(entity: &RawEntity, t: Affine) -> Option<FlatGeom> {
    flatten_detail(entity, t, Detail::Coarse)
}

/// The affine map from an entity's OCS (object coordinate system) to world
/// coordinates, projected to 2D, or `None` when the extrusion direction is
/// the default (0, 0, 1) and OCS equals WCS.
///
/// Group codes 210/220/230 carry the extrusion vector. A mirrored block
/// (extrusion z = -1) is how CAD files flip symbols and arcs, and ignoring it
/// draws every such entity reflected about the Y axis. This is the DXF
/// reference's "arbitrary axis algorithm".
pub fn ocs(entity: &RawEntity) -> Option<Affine> {
    let nx = entity.f64(210, 0.0);
    let ny = entity.f64(220, 0.0);
    let nz = entity.f64(230, 1.0);
    ocs_from_normal(nx, ny, nz)
}

pub fn ocs_from_normal(nx: f64, ny: f64, nz: f64) -> Option<Affine> {
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if !len.is_finite() || len < 1e-12 {
        return None;
    }
    let (nx, ny, nz) = (nx / len, ny / len, nz / len);
    if nx.abs() < 1e-12 && ny.abs() < 1e-12 && nz > 0.0 {
        return None;
    }
    // World Y x N for a normal close to the Z axis, else World Z x N.
    let (ax, ay, az) = if nx.abs() < 1.0 / 64.0 && ny.abs() < 1.0 / 64.0 {
        (nz, 0.0, -nx)
    } else {
        (-ny, nx, 0.0)
    };
    let alen = (ax * ax + ay * ay + az * az).sqrt();
    let (ax, ay, az) = (ax / alen, ay / alen, az / alen);
    // Ay = N x Ax.
    let (bx, by) = (ny * az - nz * ay, nz * ax - nx * az);
    Some(Affine { a: ax, b: ay, c: bx, d: by, e: 0.0, f: 0.0 })
}

/// Placement through an entity's OCS, when it has a non-default one.
fn through_ocs(entity: &RawEntity, t: Affine) -> Affine {
    match ocs(entity) {
        Some(o) => o.then(t),
        None => t,
    }
}

pub fn flatten_detail(entity: &RawEntity, t: Affine, detail: Detail) -> Option<FlatGeom> {
    match entity.kind.as_str() {
        "LINE" => {
            let a = Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0));
            let b = Point::new(entity.f64(11, 0.0), entity.f64(21, 0.0));
            Some(transformed(vec![a, b], t, false))
        }
        "CIRCLE" => {
            let t = through_ocs(entity, t);
            let c = Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0));
            let r = entity.f64(40, 0.0);
            if r <= 0.0 {
                return None;
            }
            let pts = arc_points(c, r, 0.0, 360.0, detail.segments(r, TAU));
            if pts.len() < 2 {
                return None;
            }
            Some(transformed(pts, t, true))
        }
        "ARC" => {
            let t = through_ocs(entity, t);
            let c = Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0));
            let r = entity.f64(40, 0.0);
            if r <= 0.0 {
                return None;
            }
            let start = entity.f64(50, 0.0);
            let end = entity.f64(51, 360.0);
            let sweep = normalised_sweep(start.to_radians(), end.to_radians());
            let pts = if start.is_finite() && end.is_finite() {
                arc_points(c, r, start, end, detail.segments(r, sweep))
            } else {
                Vec::new()
            };
            if pts.len() < 2 {
                return None;
            }
            Some(transformed(pts, t, false))
        }
        "ELLIPSE" => {
            let (pts, closed) = ellipse_points(entity, detail)?;
            Some(transformed(pts, t, closed))
        }
        "LEADER" => {
            // A leader is a polyline through its vertices. The arrowhead is
            // a block reference the entity does not name, so it is omitted;
            // the leader line itself is the ink that matters.
            let pts = entity.points(10, 20);
            if pts.len() < 2 {
                return None;
            }
            Some(transformed(pts, t, false))
        }
        "LWPOLYLINE" | "POLYLINE" => {
            let t = through_ocs(entity, t);
            let closed = entity.int(70, 0) & 1 != 0;
            let vertices = polyline_vertices(entity);
            if vertices.len() < 2 {
                return None;
            }
            // A polyline with a width is a filled band on paper, not a line
            // of a given lineweight: walls, bus bars and borders drawn this
            // way would otherwise lose all their thickness. Bounds-only
            // callers skip the band; the centre line has the same extent
            // to within half a width.
            if let Detail::Paper { paper_per_unit } = detail
                && wide::is_visibly_wide(&vertices, paper_per_unit)
                && let Some(geom) = wide::band(&vertices, closed, detail)
            {
                return Some(FlatGeom {
                    geom: PathGeom {
                        subpaths: geom
                            .subpaths
                            .into_iter()
                            .map(|sp| SubPath {
                                points: sp.points.into_iter().map(|p| t.apply(p)).collect(),
                                closed: true,
                            })
                            .collect(),
                    },
                    filled: true,
                });
            }
            let pts = polyline_points(&vertices, closed, detail);
            if pts.len() < 2 {
                return None;
            }
            Some(transformed(pts, t, closed))
        }
        "POINT" => {
            let p = Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0));
            Some(transformed(vec![p, p], t, false))
        }
        "SOLID" | "TRACE" | "3DFACE" => {
            // 3DFACE vertices are world coordinates; SOLID and TRACE are
            // in the entity's OCS.
            let t = if entity.kind == "3DFACE" { t } else { through_ocs(entity, t) };
            // Vertex order in these entities is 1,2,4,3 -- not 1,2,3,4.
            let pts = vec![
                Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0)),
                Point::new(entity.f64(11, 0.0), entity.f64(21, 0.0)),
                Point::new(entity.f64(13, 0.0), entity.f64(23, 0.0)),
                Point::new(entity.f64(12, 0.0), entity.f64(22, 0.0)),
            ];
            let mut f = transformed(pts, t, true);
            f.filled = entity.kind != "3DFACE";
            Some(f)
        }
        "SPLINE" => {
            let data = SplineData {
                degree: entity.int(71, 3).max(1) as usize,
                knots: entity.all_f64(40),
                control: entity.points(10, 20),
                weights: entity.all_f64(41),
                fit: entity.points(11, 21),
            };
            let paper_per_unit = match detail {
                Detail::Paper { paper_per_unit } => paper_per_unit,
                Detail::Coarse => 0.0,
            };
            let pts = if matches!(detail, Detail::Coarse) {
                // Extents only: the control hull bounds the curve.
                let hull = if data.control.len() >= 2 { data.control.clone() } else { data.fit.clone() };
                (hull.len() >= 2).then_some(hull)?
            } else {
                spline::sample(&data, paper_per_unit)?
            };
            let closed = entity.int(70, 0) & 1 != 0;
            Some(transformed(pts, t, closed))
        }
        _ => None,
    }
}

/// Sample an ellipse, returning its points and whether it closes.
///
/// `None` for a degenerate ellipse (no major axis) or non-finite input,
/// matching CIRCLE and ARC, which reject a non-positive radius rather than
/// emitting collapsed geometry.
fn ellipse_points(entity: &RawEntity, detail: Detail) -> Option<(Vec<Point>, bool)> {
    let c = Point::new(entity.f64(10, 0.0), entity.f64(20, 0.0));
    let major = Point::new(entity.f64(11, 0.0), entity.f64(21, 0.0));
    let ratio = entity.f64(40, 1.0);
    let start = entity.f64(41, 0.0);
    let end = entity.f64(42, TAU);
    if ![c.x, c.y, major.x, major.y, ratio, start, end]
        .iter()
        .all(|v| v.is_finite())
    {
        return None;
    }
    let a = (major.x * major.x + major.y * major.y).sqrt();
    if a <= 0.0 {
        return None;
    }
    let b = a * ratio;
    let rot = major.y.atan2(major.x);
    let sweep = normalised_sweep(start, end);
    let closed = (sweep - TAU).abs() <= SWEEP_EPSILON;
    // Equal steps in the ellipse's parameter are unequal arcs: the tightest
    // bend, at the ends of the major axis, has radius b^2 / a. Sizing from
    // the major radius alone under-samples a slender ellipse exactly where
    // it curves hardest, so scale up by the square root of the aspect.
    let steps = match detail {
        Detail::Coarse => CIRCLE_SEGMENTS,
        Detail::Paper { .. } => {
            let aspect = (a / b.abs().max(a * 0.01)).sqrt();
            ((detail.segments(a, sweep) as f64 * aspect).ceil() as usize).clamp(24, 4096)
        }
    };
    let pts = (0..=steps)
        .map(|i| {
            let param = start + sweep * (i as f64) / (steps as f64);
            let (x, y) = (a * param.cos(), b * param.sin());
            Point::new(
                c.x + x * rot.cos() - y * rot.sin(),
                c.y + x * rot.sin() + y * rot.cos(),
            )
        })
        .collect();
    Some((pts, closed))
}

/// Read polyline vertices, bulges and widths in one ordered pass.
///
/// Two independent `all_f64` filters cannot be used here: DXF writers emit
/// group 42 only for the vertices that actually carry a bulge, so indexing
/// a filtered bulge list by segment number puts the arc on the wrong
/// segment. Walking the codes in file order pairs each 42 with the vertex
/// it follows, which is what the format actually means. Widths (40 start,
/// 41 end) follow the same rule; before the first vertex they are the
/// heavy POLYLINE's default widths, and 43 is an LWPOLYLINE's constant
/// width, which overrides the per-vertex ones.
fn polyline_vertices(entity: &RawEntity) -> Vec<WideVertex> {
    let mut vertices: Vec<WideVertex> = Vec::new();
    let (mut default_start, mut default_end) = (0.0_f64, 0.0_f64);
    let mut constant = 0.0_f64;
    // Per-vertex widths actually written, so a heavy POLYLINE's default can
    // fill the vertices that wrote none.
    let mut written: Vec<(bool, bool)> = Vec::new();
    for (code, value) in &entity.codes {
        let v = value.as_f64().unwrap_or(0.0);
        match code {
            10 => {
                vertices.push(WideVertex { p: Point::new(v, 0.0), bulge: 0.0, w0: 0.0, w1: 0.0 });
                written.push((false, false));
            }
            20 => {
                if let Some(vertex) = vertices.last_mut() {
                    vertex.p.y = v;
                }
            }
            42 => {
                if let Some(vertex) = vertices.last_mut() {
                    vertex.bulge = v;
                }
            }
            40 => match (vertices.last_mut(), written.last_mut()) {
                (Some(vertex), Some(flag)) => {
                    vertex.w0 = v;
                    flag.0 = true;
                }
                _ => default_start = v,
            },
            41 => match (vertices.last_mut(), written.last_mut()) {
                (Some(vertex), Some(flag)) => {
                    vertex.w1 = v;
                    flag.1 = true;
                }
                _ => default_end = v,
            },
            43 => constant = v,
            _ => {}
        }
    }
    let heavy = entity.kind == "POLYLINE";
    for (vertex, (has_start, has_end)) in vertices.iter_mut().zip(written) {
        if constant > 0.0 {
            vertex.w0 = constant;
            vertex.w1 = constant;
        } else if heavy {
            // A written zero is "use the default" in the heavy form.
            if !has_start || vertex.w0 == 0.0 {
                vertex.w0 = default_start;
            }
            if !has_end || vertex.w1 == 0.0 {
                vertex.w1 = default_end;
            }
        }
    }
    vertices
}

/// The widest vertex width of a polyline, in drawing units (0 for a thin one).
pub fn polyline_max_width(entity: &RawEntity) -> f64 {
    polyline_vertices(entity)
        .iter()
        .fold(0.0_f64, |m, v| m.max(v.w0.abs()).max(v.w1.abs()))
}

fn polyline_points(verts: &[WideVertex], closed: bool, detail: Detail) -> Vec<Point> {
    if verts.len() < 2 {
        return verts.iter().map(|v| v.p).collect();
    }
    let mut out = Vec::with_capacity(verts.len());
    let last = if closed { verts.len() } else { verts.len() - 1 };
    for i in 0..last {
        let a = verts[i].p;
        let b = verts[(i + 1) % verts.len()].p;
        let seg = bulge_arc_detail(a, b, verts[i].bulge, detail);
        if out.is_empty() {
            out.extend(seg);
        } else {
            out.extend(seg.into_iter().skip(1));
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf::lexer::Value;

    fn ent(kind: &str, codes: &[(i32, f64)]) -> RawEntity {
        RawEntity {
            kind: kind.to_owned(),
            codes: codes.iter().map(|(c, v)| (*c, Value::F64(*v))).collect(),
        }
    }

    #[test]
    fn line_becomes_a_two_point_open_subpath() {
        let e = ent("LINE", &[(10, 0.0), (20, 0.0), (11, 10.0), (21, 5.0)]);
        let f = flatten(&e, Affine::identity()).expect("LINE should flatten");
        assert_eq!(f.geom.subpaths.len(), 1);
        assert_eq!(f.geom.subpaths[0].points.len(), 2);
        assert!(!f.geom.subpaths[0].closed);
        assert_eq!(f.geom.subpaths[0].points[1], Point::new(10.0, 5.0));
        assert!(!f.filled);
    }

    #[test]
    fn circle_is_closed_and_spans_the_diameter() {
        let e = ent("CIRCLE", &[(10, 0.0), (20, 0.0), (40, 5.0)]);
        let f = flatten(&e, Affine::identity()).unwrap();
        assert!(f.geom.subpaths[0].closed);
        let b = f.geom.bounds();
        assert!((b.width() - 10.0).abs() < 0.1, "width {}", b.width());
        assert!((b.height() - 10.0).abs() < 0.1, "height {}", b.height());
    }

    #[test]
    fn arc_respects_start_and_end_angles() {
        // Quarter arc from 0 to 90 degrees, radius 10, centred at origin.
        let e = ent("ARC", &[(10, 0.0), (20, 0.0), (40, 10.0), (50, 0.0), (51, 90.0)]);
        let f = flatten(&e, Affine::identity()).unwrap();
        let pts = &f.geom.subpaths[0].points;
        assert!(!f.geom.subpaths[0].closed);
        assert!((pts[0].x - 10.0).abs() < 1e-6 && pts[0].y.abs() < 1e-6, "start {:?}", pts[0]);
        let last = pts.last().unwrap();
        assert!(last.x.abs() < 1e-6 && (last.y - 10.0).abs() < 1e-6, "end {last:?}");
    }

    #[test]
    fn arc_crossing_zero_degrees_goes_counterclockwise() {
        // 350 to 10 degrees is a 20-degree arc, not a 340-degree one.
        let e = ent("ARC", &[(10, 0.0), (20, 0.0), (40, 10.0), (50, 350.0), (51, 10.0)]);
        let f = flatten(&e, Affine::identity()).unwrap();
        let b = f.geom.bounds();
        assert!(b.height() < 4.0, "arc swept the long way; height {}", b.height());
    }

    #[test]
    fn semicircular_bulge_produces_a_curve_not_a_chord() {
        let pts = bulge_arc(Point::new(0.0, 0.0), Point::new(10.0, 0.0), 1.0);
        assert!(pts.len() > 4, "expected a sampled arc, got {} points", pts.len());
        let peak = pts.iter().map(|p| p.y).fold(f64::MIN, f64::max);
        assert!((peak - 5.0).abs() < 0.2, "semicircle should bulge to 5.0, got {peak}");
    }

    #[test]
    fn zero_bulge_is_a_straight_segment() {
        let pts = bulge_arc(Point::new(0.0, 0.0), Point::new(10.0, 0.0), 0.0);
        assert_eq!(pts.len(), 2);
    }

    #[test]
    fn solid_is_marked_filled() {
        let e = ent(
            "SOLID",
            &[(10, 0.0), (20, 0.0), (11, 1.0), (21, 0.0), (12, 1.0), (22, 1.0), (13, 0.0), (23, 1.0)],
        );
        let f = flatten(&e, Affine::identity()).unwrap();
        assert!(f.filled, "SOLID must fill, not stroke");
    }

    #[test]
    fn the_transform_is_applied() {
        let e = ent("LINE", &[(10, 1.0), (20, 1.0), (11, 2.0), (21, 2.0)]);
        let t = Affine::scale(10.0, 10.0).then(Affine::translation(5.0, 5.0));
        let f = flatten(&e, t).unwrap();
        assert_eq!(f.geom.subpaths[0].points[0], Point::new(15.0, 15.0));
    }

    /// C1: a corrupt or hostile file can carry an angle the old
    /// accumulate-a-turn-at-a-time normalisation could never bring into
    /// range. `1e400` parses to `inf` (not an error), and `1e300` needs
    /// ~1.6e298 iterations — both are an unkillable hang in a converter
    /// that runs before anything is drawn. These must return promptly;
    /// the test hanging *is* the failure.
    #[test]
    fn absurd_arc_angles_terminate_instead_of_looping_forever() {
        for (start, end) in [
            (f64::INFINITY, 0.0),
            (0.0, f64::INFINITY),
            (f64::NAN, 90.0),
            (0.0, f64::NEG_INFINITY),
        ] {
            let pts = arc_points(Point::new(0.0, 0.0), 10.0, start, end, CIRCLE_SEGMENTS);
            assert!(pts.is_empty(), "non-finite angles must draw nothing at all");
        }
        // A finite but absurd angle still produces a real arc on the real
        // circle rather than spinning: 1e300 normalises arithmetically.
        let pts = arc_points(Point::new(0.0, 0.0), 10.0, 1e300, 0.0, CIRCLE_SEGMENTS);
        assert!(pts.len() > 2, "expected a sampled arc, got {}", pts.len());
        assert!(
            pts.iter()
                .all(|p| ((p.x * p.x + p.y * p.y).sqrt() - 10.0).abs() < 1e-6),
            "points left the circle"
        );
    }

    /// The same guard reached through the real entity path, spelled the way
    /// a hostile DXF would spell it.
    #[test]
    fn an_arc_with_an_overflowing_angle_is_dropped_not_hung() {
        let src = b"  0\nSECTION\n  2\nENTITIES\n  0\nARC\n  8\n0\n 10\n0.0\n 20\n0.0\n 40\n10.0\n 50\n1e400\n 51\n90.0\n  0\nENDSEC\n  0\nEOF\n";
        let doc = crate::doc::Document::parse(src).expect("parse");
        let arc = &doc.entities[0];
        let f = flatten(arc, Affine::identity()).expect("clamped angle still draws");
        assert!(f.geom.bounds().valid());
    }

    #[test]
    fn a_full_ellipse_is_closed_and_a_degenerate_one_is_rejected() {
        let full = ent("ELLIPSE", &[(10, 0.0), (20, 0.0), (11, 10.0), (21, 0.0), (40, 0.5)]);
        let f = flatten(&full, Affine::identity()).expect("ELLIPSE should flatten");
        assert!(f.geom.subpaths[0].closed, "a full ellipse must close");

        let degenerate = ent("ELLIPSE", &[(10, 0.0), (20, 0.0), (11, 0.0), (21, 0.0)]);
        assert!(
            flatten(&degenerate, Affine::identity()).is_none(),
            "a zero-length major axis is not drawable geometry"
        );
    }

    #[test]
    fn an_ellipse_with_absurd_parameters_terminates() {
        let e = ent(
            "ELLIPSE",
            &[(10, 0.0), (20, 0.0), (11, 10.0), (21, 0.0), (40, 0.5), (41, 1e300), (42, 0.0)],
        );
        let f = flatten(&e, Affine::identity()).expect("should still produce points");
        assert!(f.geom.subpaths[0].points.iter().all(|p| p.x.is_finite()));
    }

    /// Minor 1: DXF writers emit group 42 only for vertices that carry a
    /// bulge, so pairing two independent filtered lists puts the arc on the
    /// wrong segment. Here only the last of three segments bulges.
    #[test]
    fn a_bulge_lands_on_the_vertex_that_declares_it() {
        use crate::dxf::lexer::Value;
        let e = RawEntity {
            kind: "LWPOLYLINE".to_owned(),
            codes: vec![
                (70, Value::I32(0)),
                (10, Value::F64(0.0)),
                (20, Value::F64(0.0)),
                (10, Value::F64(10.0)),
                (20, Value::F64(0.0)),
                (10, Value::F64(20.0)),
                (20, Value::F64(0.0)),
                // The bulge belongs to the vertex the segment starts at.
                (42, Value::F64(1.0)),
                (10, Value::F64(30.0)),
                (20, Value::F64(0.0)),
            ],
        };
        let f = flatten(&e, Affine::identity()).expect("LWPOLYLINE should flatten");
        let apex = f.geom.subpaths[0]
            .points
            .iter()
            .max_by(|a, b| a.y.partial_cmp(&b.y).unwrap())
            .unwrap();
        // The bulge belongs to the 20->30 segment, so the arc's apex sits at
        // x = 25. Mis-paired, it would appear on the 0->10 segment (x = 5).
        assert!((apex.x - 25.0).abs() < 0.5, "arc apex landed at {apex:?}");
    }

    #[test]
    fn a_leader_is_drawn_as_a_polyline() {
        let e = ent("LEADER", &[(10, 0.0), (20, 0.0), (10, 5.0), (20, 5.0), (10, 12.0), (20, 5.0)]);
        let f = flatten(&e, Affine::identity()).expect("LEADER should flatten");
        assert_eq!(f.geom.subpaths[0].points.len(), 3);
    }

    #[test]
    fn unsupported_entities_return_none_rather_than_empty_geometry() {
        let e = ent("3DSOLID", &[]);
        assert!(flatten(&e, Affine::identity()).is_none());
    }
}
