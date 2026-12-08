use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

use crate::geom::PathGeom;
use crate::plot::{PlotItem, PlotScene, Rgb};

fn paint_for(color: Rgb) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, 255));
    paint.anti_alias = true;
    paint
}

/// Colour of the area around the sheet in the viewer, matching the app's
/// central panel so the sheet reads as paper on a desk.
pub const DESK_RGB: (u8, u8, u8) = (29, 33, 40);

/// Most strokes merged into one draw call. Large enough to cut the per-call
/// overhead by an order of magnitude, small enough that a merged group still
/// has a tight bounding box and can be culled when panned off-screen.
const MAX_MERGE: usize = 64;

/// Points after which a merged group is closed early.
const MAX_MERGE_POINTS: usize = 20_000;

/// Scenes with fewer items than this are drawn on one thread: spawning
/// workers costs more than the drawing.
const PARALLEL_MIN_ITEMS: usize = 1_500;

/// Narrowest horizontal band worth handing to a worker, in pixels.
const MIN_BAND_HEIGHT: u32 = 96;

#[derive(Clone)]
enum Kind {
    Stroke {
        color: Rgb,
        width_mm: f32,
        dash_mm: Option<Vec<f32>>,
        /// Round caps and joins, for stroke fonts; mitre otherwise.
        round: bool,
    },
    Fill {
        color: Rgb,
        even_odd: bool,
    },
}

impl Kind {
    /// Whether two strokes can share one draw call. Dashed strokes can too:
    /// each subpath restarts its own pattern, exactly as it would alone.
    fn merges_with(&self, other: &Kind) -> bool {
        match (self, other) {
            (
                Kind::Stroke { color: c1, width_mm: w1, dash_mm: d1, round: r1 },
                Kind::Stroke { color: c2, width_mm: w2, dash_mm: d2, round: r2 },
            ) => c1 == c2 && w1 == w2 && d1 == d2 && r1 == r2,
            _ => false,
        }
    }

    fn half_width_mm(&self) -> f32 {
        match self {
            Kind::Stroke { width_mm, .. } => width_mm / 2.0,
            Kind::Fill { .. } => 0.0,
        }
    }
}

/// One draw call: a path (possibly many merged items) and how to paint it.
struct Prepared {
    path: tiny_skia::Path,
    kind: Kind,
    /// Scene-space bounds: min_x, min_y, max_x, max_y in millimetres.
    bounds: [f32; 4],
}

/// A scene converted once into ready-to-draw paths.
///
/// Building a `tiny_skia::Path` from the plot IR, and the per-item decisions
/// around it, used to be repeated for every item on every frame. A pan or
/// zoom redraws the same scene dozens of times a second, so that work is done
/// here, once, on the load thread.
pub struct PreparedScene {
    paper_w_mm: f32,
    paper_h_mm: f32,
    clip: Option<[f32; 4]>,
    focus: Option<[f32; 4]>,
    items: Vec<Prepared>,
}

/// Fewer items than this and a percentile trim means nothing.
const FOCUS_MIN_ITEMS: usize = 200;

/// The central 99.8% of item centres, padded, if that is much smaller than
/// the page (see [`PreparedScene::focus`]).
fn focus_of(scene: &PlotScene) -> Option<[f32; 4]> {
    if scene.items.len() < FOCUS_MIN_ITEMS {
        return None;
    }
    let mut xs = Vec::with_capacity(scene.items.len());
    let mut ys = Vec::with_capacity(scene.items.len());
    for item in &scene.items {
        let geom = match item {
            PlotItem::Path { geom, .. } | PlotItem::Fill { geom, .. } => geom,
            PlotItem::Glyphs(run) => &run.geom,
        };
        let b = geom.bounds();
        if !b.valid() {
            continue;
        }
        let (cx, cy) = ((b.min_x + b.max_x) / 2.0, (b.min_y + b.max_y) / 2.0);
        if cx.is_finite() && cy.is_finite() {
            xs.push(cx as f32);
            ys.push(cy as f32);
        }
    }
    if xs.len() < FOCUS_MIN_ITEMS {
        return None;
    }
    let trim = |v: &mut Vec<f32>| -> (f32, f32) {
        let n = v.len();
        let lo = n / 1000;
        let hi = n - 1 - n / 1000;
        v.select_nth_unstable_by(lo, f32::total_cmp);
        let low = v[lo];
        v.select_nth_unstable_by(hi, f32::total_cmp);
        (low, v[hi])
    };
    let (x0, x1) = trim(&mut xs);
    let (y0, y1) = trim(&mut ys);
    let (w, h) = ((x1 - x0).max(1.0), (y1 - y0).max(1.0));
    let (pad_x, pad_y) = (w * 0.08, h * 0.08);
    let rect = [x0 - pad_x, y0 - pad_y, x1 + pad_x, y1 + pad_y];
    let page_area = scene.paper.width_mm as f32 * scene.paper.height_mm as f32;
    let area = (rect[2] - rect[0]) * (rect[3] - rect[1]);
    (area < page_area * 0.4).then_some(rect)
}

impl PreparedScene {
    pub fn new(scene: &PlotScene) -> Self {
        let clip = scene.clip.and_then(|c| {
            (c.valid() && c.width() > 0.0 && c.height() > 0.0).then_some([
                c.min_x as f32,
                c.min_y as f32,
                c.max_x as f32,
                c.max_y as f32,
            ])
        });
        let mut out = Self {
            paper_w_mm: scene.paper.width_mm as f32,
            paper_h_mm: scene.paper.height_mm as f32,
            clip,
            focus: focus_of(scene),
            items: Vec::new(),
        };
        let mut group = Group::default();
        for item in &scene.items {
            match item {
                PlotItem::Path { geom, style } => group.add_stroke(
                    &mut out.items,
                    geom,
                    Kind::Stroke {
                        color: style.color,
                        width_mm: style.width_mm,
                        dash_mm: style.dash_mm.clone(),
                        round: false,
                    },
                ),
                PlotItem::Glyphs(run) if !run.fill => group.add_stroke(
                    &mut out.items,
                    &run.geom,
                    Kind::Stroke {
                        color: run.style.color,
                        width_mm: run.style.width_mm,
                        dash_mm: None,
                        round: true,
                    },
                ),
                PlotItem::Fill { geom, color, even_odd } => {
                    group.flush(&mut out.items);
                    push_single(
                        &mut out.items,
                        geom,
                        Kind::Fill { color: *color, even_odd: *even_odd },
                    );
                }
                // TrueType contours are closed areas. Non-zero winding is
                // what leaves the counters inside 'o' and 'B' open.
                PlotItem::Glyphs(run) => {
                    group.flush(&mut out.items);
                    push_single(
                        &mut out.items,
                        &run.geom,
                        Kind::Fill { color: run.style.color, even_odd: false },
                    );
                }
            }
        }
        group.flush(&mut out.items);
        out
    }

    /// Where the drawing's bulk is, as `[min_x, min_y, max_x, max_y]` in
    /// scene millimetres (y up), when stray far-away entities have stretched
    /// the page well beyond it; `None` when the content already fills it.
    ///
    /// A drawing with one stray point a kilometre off makes "zoom extents"
    /// show a speck. The scene itself must still cover everything (the PDF
    /// is cut from it), so this only tells the viewer where to point its
    /// initial view.
    pub fn focus(&self) -> Option<[f32; 4]> {
        self.focus
    }

    pub fn paper(&self) -> crate::plot::PaperSize {
        crate::plot::PaperSize {
            width_mm: f64::from(self.paper_w_mm),
            height_mm: f64::from(self.paper_h_mm),
        }
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }
}

#[derive(Default)]
struct Group {
    builder: Option<PathBuilder>,
    kind: Option<Kind>,
    bounds: Option<[f32; 4]>,
    count: usize,
    points: usize,
}

impl Group {
    fn add_stroke(&mut self, out: &mut Vec<Prepared>, geom: &PathGeom, kind: Kind) {
        let compatible = self.kind.as_ref().is_some_and(|k| k.merges_with(&kind));
        if !compatible || self.count >= MAX_MERGE || self.points >= MAX_MERGE_POINTS {
            self.flush(out);
        }
        let pb = self.builder.get_or_insert_with(PathBuilder::new);
        let Some(b) = push_geom(pb, geom) else { return };
        self.kind.get_or_insert(kind);
        self.bounds = Some(match self.bounds {
            Some(old) => union(old, b),
            None => b,
        });
        self.count += 1;
        self.points += geom.subpaths.iter().map(|s| s.points.len()).sum::<usize>();
    }

    fn flush(&mut self, out: &mut Vec<Prepared>) {
        let group = std::mem::take(self);
        let (Some(pb), Some(kind), Some(bounds)) = (group.builder, group.kind, group.bounds) else {
            return;
        };
        if let Some(path) = pb.finish() {
            out.push(Prepared { path, kind, bounds });
        }
    }
}

fn push_single(out: &mut Vec<Prepared>, geom: &PathGeom, kind: Kind) {
    let mut pb = PathBuilder::new();
    let Some(bounds) = push_geom(&mut pb, geom) else { return };
    if let Some(path) = pb.finish() {
        out.push(Prepared { path, kind, bounds });
    }
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Append `geom` to `pb`; returns its bounds, or `None` if it is empty or
/// not finite (which tiny-skia would reject anyway).
fn push_geom(pb: &mut PathBuilder, geom: &PathGeom) -> Option<[f32; 4]> {
    let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let mut any = false;
    for sp in &geom.subpaths {
        let mut iter = sp.points.iter();
        let Some(first) = iter.next() else { continue };
        let (fx, fy) = (first.x as f32, first.y as f32);
        if !fx.is_finite() || !fy.is_finite() {
            continue;
        }
        pb.move_to(fx, fy);
        b = union(b, [fx, fy, fx, fy]);
        any = true;
        for p in iter {
            let (x, y) = (p.x as f32, p.y as f32);
            if !x.is_finite() || !y.is_finite() {
                continue;
            }
            pb.line_to(x, y);
            b = union(b, [x, y, x, y]);
        }
        if sp.closed {
            pb.close();
        }
    }
    any.then_some(b)
}

/// Rasterise a scene at the given zoom. `pixels_per_mm` is the only view
/// parameter: panning is done by the caller cropping or offsetting the
/// resulting pixmap.
pub fn render(scene: &PlotScene, pixels_per_mm: f32) -> Pixmap {
    let w = (scene.paper.width_mm as f32 * pixels_per_mm).ceil().max(1.0) as u32;
    let h = (scene.paper.height_mm as f32 * pixels_per_mm).ceil().max(1.0) as u32;
    let mut pixmap = Pixmap::new(w, h).unwrap_or_else(|| Pixmap::new(1, 1).unwrap());
    pixmap.fill(Color::WHITE);
    draw_into(&mut pixmap, &PreparedScene::new(scene), pixels_per_mm, 0.0, 0.0);
    pixmap
}

/// Rasterise only the `width` x `height` pixel window whose top-left corner
/// sits at `(origin_x, origin_y)` in the pixel space a full-page [`render`]
/// at the same zoom would produce (so y grows downwards).
///
/// The viewer needs this because a full-page raster is not an option at
/// interactive zoom: an A0 sheet at 200x fit would be a quarter of a million
/// pixels wide. Rendering only the visible window keeps the cost tied to the
/// window size, exactly as the previous resvg-based viewport did.
pub fn render_window(
    scene: &PlotScene,
    pixels_per_mm: f32,
    origin_x: f32,
    origin_y: f32,
    width: u32,
    height: u32,
) -> Option<Pixmap> {
    render_window_prepared(
        &PreparedScene::new(scene),
        pixels_per_mm,
        origin_x,
        origin_y,
        width,
        height,
    )
}

/// [`render_window`] for a scene that was prepared once up front.
///
/// Tall windows over a busy scene are split into horizontal bands drawn on
/// separate threads; every band sees the same geometry and the same
/// transform, so the stitched result is pixel-identical to a single pass.
pub fn render_window_prepared(
    scene: &PreparedScene,
    pixels_per_mm: f32,
    origin_x: f32,
    origin_y: f32,
    width: u32,
    height: u32,
) -> Option<Pixmap> {
    let (width, height) = (width.max(1), height.max(1));
    let bands = band_count(scene.items.len(), height);
    if bands <= 1 {
        let mut pixmap = Pixmap::new(width, height)?;
        paint_window(&mut pixmap, scene, pixels_per_mm, origin_x, origin_y);
        return Some(pixmap);
    }

    let mut out = Pixmap::new(width, height)?;
    let band_h = height.div_ceil(bands);
    let row_bytes = width as usize * 4;
    let results: Vec<Option<(u32, Pixmap)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..bands)
            .map(|i| {
                let top = i * band_h;
                let h = band_h.min(height.saturating_sub(top));
                s.spawn(move || {
                    if h == 0 {
                        return None;
                    }
                    let mut part = Pixmap::new(width, h)?;
                    paint_window(&mut part, scene, pixels_per_mm, origin_x, origin_y + top as f32);
                    Some((top, part))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
    });
    for result in results {
        // A failed band means a worker panicked or could not allocate; fall
        // back to a single pass rather than showing a torn picture.
        let Some((top, part)) = result else {
            let mut pixmap = Pixmap::new(width, height)?;
            paint_window(&mut pixmap, scene, pixels_per_mm, origin_x, origin_y);
            return Some(pixmap);
        };
        let start = top as usize * row_bytes;
        out.data_mut()[start..start + part.data().len()].copy_from_slice(part.data());
    }
    Some(out)
}

fn band_count(items: usize, height: u32) -> u32 {
    if items < PARALLEL_MIN_ITEMS {
        return 1;
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
    cores.min(8).min(height / MIN_BAND_HEIGHT).max(1)
}

/// Desk, sheet, then the scene, into a window-sized pixmap.
fn paint_window(
    pixmap: &mut Pixmap,
    scene: &PreparedScene,
    pixels_per_mm: f32,
    origin_x: f32,
    origin_y: f32,
) {
    pixmap.fill(Color::from_rgba8(DESK_RGB.0, DESK_RGB.1, DESK_RGB.2, 255));
    let sheet_w = scene.paper_w_mm * pixels_per_mm;
    let sheet_h = scene.paper_h_mm * pixels_per_mm;
    if let Some(sheet) = tiny_skia::Rect::from_xywh(-origin_x, -origin_y, sheet_w, sheet_h) {
        let mut paint = Paint::default();
        paint.set_color(Color::WHITE);
        pixmap.fill_rect(sheet, &paint, Transform::identity(), None);
    }
    draw_into(pixmap, scene, pixels_per_mm, origin_x, origin_y);
}

fn draw_into(
    pixmap: &mut Pixmap,
    scene: &PreparedScene,
    pixels_per_mm: f32,
    origin_x: f32,
    origin_y: f32,
) {
    // Scene Y runs up from the bottom-left (PDF convention); pixmaps run
    // down from the top-left, so flip here rather than in plot::build.
    let transform = Transform::from_row(
        pixels_per_mm,
        0.0,
        0.0,
        -pixels_per_mm,
        -origin_x,
        scene.paper_h_mm * pixels_per_mm - origin_y,
    );

    // The visible window in scene millimetres (y flipped back up).
    let (w, h) = (pixmap.width() as f32, pixmap.height() as f32);
    let view = [
        origin_x / pixels_per_mm,
        (scene.paper_h_mm * pixels_per_mm - origin_y - h) / pixels_per_mm,
        (origin_x + w) / pixels_per_mm,
        (scene.paper_h_mm * pixels_per_mm - origin_y) / pixels_per_mm,
    ];
    // One pixel of slack covers antialiasing and the minimum stroke width.
    let slack = 1.0 / pixels_per_mm;

    // Mirror the PDF backend's clip to the printable area, or the preview
    // shows ink in the margin that the exported page does not have. The
    // mask is only applied to items that actually cross the clip edge.
    let mask = scene.clip.and_then(|c| clip_mask(pixmap.width(), pixmap.height(), c, transform));

    for item in &scene.items {
        let margin = item.kind.half_width_mm().max(slack) + slack;
        let b = item.bounds;
        if b[2] + margin < view[0]
            || b[0] - margin > view[2]
            || b[3] + margin < view[1]
            || b[1] - margin > view[3]
        {
            continue;
        }
        let item_mask = match (&mask, scene.clip) {
            (Some(m), Some(c)) => {
                let inside = b[0] - margin >= c[0]
                    && b[1] - margin >= c[1]
                    && b[2] + margin <= c[2]
                    && b[3] + margin <= c[3];
                if inside { None } else { Some(m) }
            }
            _ => None,
        };
        match &item.kind {
            Kind::Stroke { color, width_mm, dash_mm, round } => {
                let mut stroke = Stroke {
                    width: (width_mm * pixels_per_mm).max(1.0) / pixels_per_mm,
                    line_cap: if *round { LineCap::Round } else { LineCap::Butt },
                    line_join: if *round { LineJoin::Round } else { LineJoin::Miter },
                    miter_limit: 4.0,
                    ..Stroke::default()
                };
                if let Some(dash) = dash_mm {
                    let usable: Vec<f32> = dash.iter().map(|v| v.max(0.01)).collect();
                    if usable.len() >= 2 {
                        stroke.dash = StrokeDash::new(usable, 0.0);
                    }
                }
                pixmap.stroke_path(
                    &item.path,
                    &paint_for(*color),
                    &stroke,
                    transform,
                    item_mask,
                );
            }
            Kind::Fill { color, even_odd } => {
                let rule = if *even_odd { FillRule::EvenOdd } else { FillRule::Winding };
                pixmap.fill_path(&item.path, &paint_for(*color), rule, transform, item_mask);
            }
        }
    }
}

/// A mask covering the scene's printable area, in the pixmap's pixel space.
fn clip_mask(
    width: u32,
    height: u32,
    area: [f32; 4],
    transform: Transform,
) -> Option<tiny_skia::Mask> {
    let rect = tiny_skia::Rect::from_ltrb(area[0], area[1], area[2], area[3])?;
    let path = PathBuilder::from_rect(rect);
    let mut mask = tiny_skia::Mask::new(width, height)?;
    mask.fill_path(&path, FillRule::Winding, true, transform);
    Some(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{PathGeom, Point, SubPath};
    use crate::plot::{PaperSize, PlotItem, PlotScene, Rgb, StrokeStyle};

    fn scene_with(width_mm: f32) -> PlotScene {
        let mut s = PlotScene::new(PaperSize { width_mm: 100.0, height_mm: 100.0 });
        s.items.push(PlotItem::Path {
            geom: PathGeom {
                subpaths: vec![SubPath {
                    points: vec![Point::new(10.0, 50.0), Point::new(90.0, 50.0)],
                    closed: false,
                }],
            },
            style: StrokeStyle { color: Rgb::BLACK, width_mm, dash_mm: None },
        });
        s
    }

    fn non_white_pixels(pm: &tiny_skia::Pixmap) -> usize {
        pm.pixels().iter().filter(|p| p.red() < 250 || p.green() < 250).count()
    }

    #[test]
    fn pixmap_size_follows_paper_and_zoom() {
        let pm = render(&scene_with(0.5), 2.0);
        assert_eq!(pm.width(), 200);
        assert_eq!(pm.height(), 200);
    }

    #[test]
    fn draws_the_geometry() {
        let pm = render(&scene_with(0.5), 4.0);
        assert!(non_white_pixels(&pm) > 100, "expected a visible line");
    }

    #[test]
    fn hairlines_stay_visible_at_low_zoom() {
        // A 0.0 mm width would round to nothing without the clamp.
        let pm = render(&scene_with(0.0), 1.0);
        assert!(non_white_pixels(&pm) > 10, "hairline disappeared entirely");
    }

    #[test]
    fn heavier_lineweights_cover_more_pixels() {
        let thin = non_white_pixels(&render(&scene_with(0.15), 8.0));
        let thick = non_white_pixels(&render(&scene_with(1.00), 8.0));
        assert!(thick > thin * 2, "thin {thin}, thick {thick}");
    }

    #[test]
    fn y_is_flipped_so_the_scene_origin_is_at_the_bottom() {
        let mut s = PlotScene::new(PaperSize { width_mm: 100.0, height_mm: 100.0 });
        s.items.push(PlotItem::Path {
            geom: PathGeom {
                subpaths: vec![SubPath {
                    points: vec![Point::new(10.0, 5.0), Point::new(90.0, 5.0)],
                    closed: false,
                }],
            },
            style: StrokeStyle { color: Rgb::BLACK, width_mm: 1.0, dash_mm: None },
        });
        let pm = render(&s, 2.0);
        let h = pm.height();

        let dark_rows: Vec<u32> = (0..h)
            .filter(|y| {
                (0..pm.width())
                    .any(|x| pm.pixel(x, *y).map(|p| p.red() < 250).unwrap_or(false))
            })
            .collect();

        assert!(!dark_rows.is_empty(), "nothing was drawn at all");

        // A scene Y of 5mm on a 100mm sheet is 5% up from the bottom, so every
        // marked row must sit in the bottom tenth of the image. Without the
        // flip they would land in the TOP tenth instead.
        let topmost = *dark_rows.iter().min().unwrap();
        assert!(
            topmost >= h * 9 / 10,
            "expected all marks in the bottom tenth (row >= {}), topmost was {topmost}; \
             rows: {dark_rows:?}",
            h * 9 / 10
        );
    }

    /// First non-white row down the middle column. Scanning one column rather
    /// than the whole width keeps the desk border out of the answer.
    fn marked_row(pm: &tiny_skia::Pixmap) -> Option<u32> {
        let x = pm.width() / 2;
        (0..pm.height()).find(|y| pm.pixel(x, *y).map(|p| p.red() < 250).unwrap_or(false))
    }

    fn assert_near(actual: Option<u32>, expected: u32) {
        let actual = actual.expect("nothing was drawn in the middle column");
        // A one-pixel stroke centred on a pixel boundary marks the row above
        // it too, so allow a pixel of slack.
        assert!(
            actual.abs_diff(expected) <= 1,
            "expected the mark near row {expected}, found it at {actual}"
        );
    }

    /// I8, screen side: the preview must clip where the PDF clips, or the
    /// two disagree about what is on the page.
    #[test]
    fn the_clip_keeps_ink_out_of_the_margin() {
        let mut s = scene_with(1.0);
        let unclipped = non_white_pixels(&render(&s, 4.0));

        let mut area = crate::geom::Bounds::empty();
        area.add(crate::geom::Point::new(0.0, 0.0));
        area.add(crate::geom::Point::new(50.0, 100.0));
        s.clip = Some(area);
        let clipped = non_white_pixels(&render(&s, 4.0));

        assert!(clipped > 0, "the clip erased everything");
        assert!(
            (clipped as f64) < (unclipped as f64) * 0.6,
            "half the line lies outside the clip: {clipped} vs {unclipped}"
        );
    }

    #[test]
    fn a_window_has_exactly_the_requested_pixel_size() {
        let pm = render_window(&scene_with(0.5), 4.0, 120.0, 60.0, 300, 180).unwrap();
        assert_eq!((pm.width(), pm.height()), (300, 180));
    }

    #[test]
    fn an_unshifted_window_matches_the_full_page_render() {
        // The line sits 50 mm up a 100 mm sheet, so at 2 px/mm it lands on
        // pixel row 100 in both.
        let scene = scene_with(0.5);
        assert_near(marked_row(&render(&scene, 2.0)), 100);
        assert_near(
            marked_row(&render_window(&scene, 2.0, 0.0, 0.0, 200, 200).unwrap()),
            100,
        );
    }

    #[test]
    fn shifting_the_origin_pans_the_content() {
        // Moving the window 40 px down the sheet moves the mark 40 px up in
        // the window. Without the origin offset it would stay at row 100.
        let pm = render_window(&scene_with(0.5), 2.0, 0.0, 40.0, 200, 200).unwrap();
        assert_near(marked_row(&pm), 60);
    }

    #[test]
    fn shifting_the_origin_pans_horizontally_too() {
        // The line spans x = 10..90 mm, so a window starting 30 px in sees it
        // begin at column 20 - 30 = -10, i.e. from the very first column.
        let marked_col = |pm: &tiny_skia::Pixmap, y: u32| -> Option<u32> {
            (0..pm.width()).find(|x| pm.pixel(*x, y).map(|p| p.red() < 250).unwrap_or(false))
        };
        let scene = scene_with(0.5);
        let unshifted = render_window(&scene, 2.0, 0.0, 0.0, 200, 200).unwrap();
        let shifted = render_window(&scene, 2.0, 30.0, 0.0, 200, 200).unwrap();
        assert_eq!(marked_col(&unshifted, 100), Some(20));
        assert_eq!(marked_col(&shifted, 100), Some(0));
    }

    fn glyph_scene(fill: bool) -> PlotScene {
        let mut s = PlotScene::new(PaperSize { width_mm: 100.0, height_mm: 100.0 });
        s.items.push(PlotItem::Glyphs(crate::plot::GlyphRun {
            geom: PathGeom {
                subpaths: vec![SubPath {
                    points: vec![
                        Point::new(20.0, 20.0),
                        Point::new(80.0, 20.0),
                        Point::new(80.0, 80.0),
                        Point::new(20.0, 80.0),
                    ],
                    closed: fill,
                }],
            },
            style: StrokeStyle { color: Rgb::BLACK, width_mm: 0.5, dash_mm: None },
            fill,
            text: Vec::new(),
        }));
        s
    }

    #[test]
    fn stroked_glyph_runs_are_drawn() {
        let pm = render(&glyph_scene(false), 4.0);
        assert!(non_white_pixels(&pm) > 100, "SHX text was not drawn");
    }

    /// A filled run covers its interior; a stroked one only its outline.
    #[test]
    fn filled_glyph_runs_cover_more_than_stroked_ones() {
        let stroked = non_white_pixels(&render(&glyph_scene(false), 4.0));
        let filled = non_white_pixels(&render(&glyph_scene(true), 4.0));
        assert!(filled > stroked * 4, "stroked {stroked}, filled {filled}");
    }

    #[test]
    fn the_area_outside_the_sheet_is_desk_not_paper() {
        // A 100 mm sheet at 2 px/mm covers 200 px; ask for 260 and the last
        // 60 columns must be desk-coloured.
        let pm = render_window(&scene_with(0.5), 2.0, 0.0, 0.0, 260, 200).unwrap();
        let inside = pm.pixel(10, 10).unwrap();
        let outside = pm.pixel(250, 10).unwrap();
        assert_eq!((inside.red(), inside.green(), inside.blue()), (255, 255, 255));
        assert_eq!((outside.red(), outside.green(), outside.blue()), (29, 33, 40));
    }
}
