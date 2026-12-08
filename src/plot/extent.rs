//! Bounding boxes of entities and blocks, computed once per document.
//!
//! Plotting a page used to expand every INSERT in the drawing and test the
//! resulting geometry against the page afterwards. On a 26-sheet drawing each
//! page therefore paid for about 3.8 million block entities of which almost
//! all lay on other pages (a full export took nine minutes). With a bounding
//! box per block and per root entity, an INSERT whose box misses the page is
//! dropped before any of its contents are touched.
//!
//! Two boxes are kept for everything:
//!
//! * `tight` is the extent of the drawn geometry. Fitting a window to the
//!   model uses it, so text estimates never inflate the page.
//! * `loose` additionally covers what a cheap estimate cannot bound exactly:
//!   text (a circle around its insertion point generous enough for any
//!   justification, rotation and wrapping) and the width of wide polylines.
//!   Culling uses it, so a drop is only ever made when the page is certainly
//!   clear of ink.

use std::collections::HashMap;

use crate::doc::Document;
use crate::dxf::entities::RawEntity;
use crate::encoding::Codepage;
use crate::geom::{Affine, Bounds, Point};
use crate::plot::flatten::{flatten_coarse, ocs};

/// A box that nothing can miss, for entities whose reach cannot be bounded.
const UNBOUNDED: f64 = 1.0e18;

/// Highest column/row count an INSERT array may claim (see `build`).
pub const MAX_ARRAY_COUNT: i32 = 1_000;

#[derive(Clone, Copy, Debug)]
pub struct Ext {
    pub tight: Bounds,
    pub loose: Bounds,
}

impl Ext {
    pub fn empty() -> Self {
        Self { tight: Bounds::empty(), loose: Bounds::empty() }
    }

    pub fn unbounded() -> Self {
        let mut b = Bounds::empty();
        b.add(Point::new(-UNBOUNDED, -UNBOUNDED));
        b.add(Point::new(UNBOUNDED, UNBOUNDED));
        Self { tight: Bounds::empty(), loose: b }
    }

    fn of_geometry(b: Bounds, margin: f64) -> Self {
        Self { tight: b, loose: b.expanded(margin) }
    }

    fn merge(&mut self, other: Ext) {
        self.tight.merge(other.tight);
        self.loose.merge(other.loose);
    }

    pub fn transformed(self, a: Affine) -> Ext {
        Ext { tight: a.apply_bounds(self.tight), loose: a.apply_bounds(self.loose) }
    }
}

#[derive(Debug, Default)]
pub struct ExtentIndex {
    blocks: HashMap<String, Ext>,
    roots: Vec<Ext>,
}

impl ExtentIndex {
    pub fn build(doc: &Document) -> Self {
        let blocks = block_extents(doc);
        let roots = root_extents(doc, &blocks);
        Self { blocks, roots }
    }

    /// Extent of a block's body, in the block's own coordinates (before its
    /// base point is subtracted). `None` for a block that does not exist.
    pub fn block(&self, name: &str) -> Option<Ext> {
        self.blocks.get(name).copied()
    }

    /// Extent of the `index`th root entity, in drawing units.
    pub fn root(&self, index: usize) -> Ext {
        self.roots.get(index).copied().unwrap_or_else(Ext::unbounded)
    }

    /// Union of every model-space root entity's geometry.
    pub fn model_tight(&self, doc: &Document) -> Bounds {
        let mut b = Bounds::empty();
        for (i, ent) in doc.entities.iter().enumerate() {
            if !ent.paper_space() {
                b.merge(self.root(i).tight);
            }
        }
        b
    }
}

/// Number of columns and rows an INSERT array claims.
pub fn array_dims(ent: &RawEntity) -> (i32, i32) {
    (ent.int(70, 1).clamp(1, MAX_ARRAY_COUNT), ent.int(71, 1).clamp(1, MAX_ARRAY_COUNT))
}

/// The transform one INSERT cell applies to its block's coordinates:
/// base point, scale, array offset, rotation, insertion point, then the
/// INSERT's own OCS (a mirrored insert has extrusion z = -1).
pub fn insert_cell(ent: &RawEntity, base: Affine, column: i32, row: i32) -> Affine {
    let scale = Affine::scale(ent.f64(41, 1.0), ent.f64(42, 1.0));
    let rotate = Affine::rotation(ent.f64(50, 0.0));
    let place = Affine::translation(ent.f64(10, 0.0), ent.f64(20, 0.0));
    let mut t = base.then(scale);
    if column != 0 || row != 0 {
        t = t.then(Affine::translation(
            column as f64 * ent.f64(44, 0.0),
            row as f64 * ent.f64(45, 0.0),
        ));
    }
    t = t.then(rotate).then(place);
    match ocs(ent) {
        Some(o) => t.then(o),
        None => t,
    }
}

fn names_in(block: &crate::dxf::entities::BlockRecord, cp: Codepage) -> Vec<String> {
    block
        .entities
        .iter()
        .filter(|e| e.kind == "INSERT" || e.kind == "DIMENSION")
        .filter_map(|e| e.text(2, cp))
        .collect()
}

/// Extents of every block, children before parents.
fn block_extents(doc: &Document) -> HashMap<String, Ext> {
    let cp = doc.header.codepage;
    // Post-order walk of the block graph with an explicit stack, so a long
    // chain cannot overflow the call stack and a cycle is simply not
    // followed back into.
    let mut order: Vec<&str> = Vec::with_capacity(doc.blocks.len());
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(doc.blocks.len());
    for start in doc.blocks.keys() {
        if state.contains_key(start.as_str()) {
            continue;
        }
        let mut stack: Vec<(&str, Vec<String>, usize)> =
            vec![(start.as_str(), names_in(&doc.blocks[start], cp), 0)];
        state.insert(start.as_str(), 1);
        loop {
            let Some(top) = stack.last_mut() else { break };
            if top.2 < top.1.len() {
                let child = top.1[top.2].clone();
                top.2 += 1;
                if let Some((key, _)) = doc.blocks.get_key_value(&child)
                    && !state.contains_key(key.as_str())
                {
                    state.insert(key.as_str(), 1);
                    let kids = names_in(&doc.blocks[key], cp);
                    stack.push((key.as_str(), kids, 0));
                }
            } else if let Some((name, _, _)) = stack.pop() {
                state.insert(name, 2);
                order.push(name);
            }
        }
    }

    let mut memo: HashMap<String, Ext> = HashMap::with_capacity(doc.blocks.len());
    for name in order {
        let block = &doc.blocks[name];
        let mut ext = Ext::empty();
        for ent in &block.entities {
            ext.merge(entity_ext(doc, ent, &|n| lookup(&memo, doc, n)));
        }
        memo.insert(name.to_owned(), ext);
    }
    memo
}

/// A block's extent for use inside another block or entity: a missing block
/// draws nothing; one not yet computed (a cycle) is unbounded.
fn lookup(memo: &HashMap<String, Ext>, doc: &Document, name: &str) -> Ext {
    match memo.get(name) {
        Some(e) => *e,
        None if doc.blocks.contains_key(name) => Ext::unbounded(),
        None => Ext::empty(),
    }
}

fn root_extents(doc: &Document, blocks: &HashMap<String, Ext>) -> Vec<Ext> {
    let n = doc.entities.len();
    let compute = |ent: &RawEntity| entity_ext(doc, ent, &|name| lookup(blocks, doc, name));
    let threads = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1).min(8);
    if n < 20_000 || threads < 2 {
        return doc.entities.iter().map(compute).collect();
    }
    let chunk = n.div_ceil(threads);
    let mut out: Vec<Ext> = Vec::with_capacity(n);
    std::thread::scope(|scope| {
        let handles: Vec<_> = doc
            .entities
            .chunks(chunk)
            .map(|part| scope.spawn(|| part.iter().map(&compute).collect::<Vec<Ext>>()))
            .collect();
        for h in handles {
            out.extend(h.join().unwrap_or_default());
        }
    });
    if out.len() != n {
        // A worker panicked on a malformed entity: never cull on a partial
        // index. Unbounded means "always draw", which is merely slower.
        return vec![Ext::unbounded(); n];
    }
    out
}

/// Extent of one entity in the coordinate system it is defined in.
fn entity_ext(doc: &Document, ent: &RawEntity, block: &dyn Fn(&str) -> Ext) -> Ext {
    let cp = doc.header.codepage;
    // An entity on a layer that is not plotted draws nothing, so it must not
    // stretch the extents either: one hidden far-away construction line
    // would otherwise shrink the whole drawing to a speck.
    if doc.layer(&ent.layer(cp)).is_some_and(|layer| !layer.plotted()) {
        return Ext::empty();
    }
    match ent.kind.as_str() {
        "INSERT" => {
            let Some(name) = ent.text(2, cp) else { return Ext::empty() };
            let Some(record) = doc.blocks.get(&name) else { return Ext::empty() };
            let inner = block(&name);
            let base = Affine::translation(-record.base.x, -record.base.y);
            let (cols, rows) = array_dims(ent);
            let mut out = Ext::empty();
            // An affine map takes a grid's extremes at its four corner
            // cells, so four placements bound the whole array.
            for (c, r) in [(0, 0), (cols - 1, 0), (0, rows - 1), (cols - 1, rows - 1)] {
                out.merge(inner.transformed(insert_cell(ent, base, c, r)));
            }
            out
        }
        "DIMENSION" => {
            let Some(name) = ent.text(2, cp) else { return Ext::empty() };
            let Some(record) = doc.blocks.get(&name) else { return Ext::empty() };
            block(&name).transformed(Affine::translation(-record.base.x, -record.base.y))
        }
        "ATTDEF" => Ext::empty(),
        // A POINT is drawn as a zero-length stroke, which leaves no ink, so
        // it does not count towards the extents. Counting it lets a few
        // stray survey points (common inside imported blocks) stretch the
        // view until the real drawing is a speck.
        "POINT" => Ext::empty(),
        "TEXT" | "MTEXT" | "ATTRIB" => text_ext(ent, cp),
        "HATCH" => match crate::plot::hatch::extent(ent) {
            Some(b) => Ext::of_geometry(b, 0.0),
            None => Ext::unbounded(),
        },
        "LWPOLYLINE" | "POLYLINE" => match flatten_coarse(ent, Affine::identity()) {
            Some(f) => {
                let widest = crate::plot::flatten::polyline_max_width(ent);
                // A mitre can reach several half-widths past a vertex.
                let b = f.geom.bounds();
                if b.valid() { Ext::of_geometry(b, widest * 3.0) } else { Ext::empty() }
            }
            None => Ext::empty(),
        },
        _ => match flatten_coarse(ent, Affine::identity()) {
            Some(f) => {
                let b = f.geom.bounds();
                if b.valid() { Ext::of_geometry(b, 0.0) } else { Ext::empty() }
            }
            // An entity kind that is not drawn contributes no ink.
            None => Ext::empty(),
        },
    }
}

/// A circle around a text entity's anchor that contains the text however it
/// is justified, rotated, stretched or wrapped. Deliberately generous: the
/// only requirement is that culling never drops visible text.
fn text_ext(ent: &RawEntity, cp: Codepage) -> Ext {
    let height = ent.f64(40, 0.0);
    if !(height > 0.0) || !height.is_finite() {
        // A style-defined height: the size is not in the entity.
        return Ext::unbounded();
    }
    let mut chars = 0usize;
    for (code, value) in &ent.codes {
        if (*code == 1 || *code == 3)
            && let Some(bytes) = value.as_bytes()
        {
            chars += crate::encoding::decode(bytes, cp).chars().count();
        }
    }
    let stretch = if ent.kind == "MTEXT" { 1.0 } else { ent.f64(41, 1.0).abs().max(1.0) };
    let mut reach = height * (chars as f64 + 2.0) * 1.3 * stretch;
    if ent.kind == "MTEXT" {
        // Group 41 is the reference rectangle width.
        reach = reach.max(ent.f64(41, 0.0).abs() * 1.2 + height * 2.0);
    }
    let mut b = Bounds::empty();
    let anchors = [(10, 20), (11, 21)];
    for (xc, yc) in anchors {
        let has = ent.codes.iter().any(|(c, _)| *c == xc);
        if xc == 10 || has {
            let p = Point::new(ent.f64(xc, 0.0), ent.f64(yc, 0.0));
            b.add(Point::new(p.x - reach, p.y - reach));
            b.add(Point::new(p.x + reach, p.y + reach));
        }
    }
    Ext { tight: Bounds::empty(), loose: b }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(src: &str) -> Document {
        Document::parse(src.as_bytes()).unwrap()
    }

    const NESTED: &str = "  0\nSECTION\n  2\nBLOCKS\n  0\nBLOCK\n  2\nLEAF\n 10\n0.0\n 20\n0.0\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n10.0\n 21\n5.0\n  0\nENDBLK\n  0\nBLOCK\n  2\nPARENT\n 10\n0.0\n 20\n0.0\n  0\nINSERT\n  8\n0\n  2\nLEAF\n 10\n100.0\n 20\n100.0\n 41\n2.0\n 42\n2.0\n  0\nENDBLK\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nINSERT\n  8\n0\n  2\nPARENT\n 10\n1000.0\n 20\n0.0\n  0\nENDSEC\n  0\nEOF\n";

    #[test]
    fn a_nested_insert_has_the_extent_of_its_placed_contents() {
        let d = doc(NESTED);
        let ix = ExtentIndex::build(&d);
        let b = ix.root(0).tight;
        // LEAF spans (0,0)-(10,5); scaled x2 and placed at (100,100) it spans
        // (100,100)-(120,110); PARENT sits at x = 1000.
        assert!((b.min_x - 1100.0).abs() < 1e-9 && (b.max_x - 1120.0).abs() < 1e-9, "{b:?}");
        assert!((b.min_y - 100.0).abs() < 1e-9 && (b.max_y - 110.0).abs() < 1e-9, "{b:?}");
    }

    #[test]
    fn model_extents_includes_geometry_reached_through_inserts() {
        let d = doc(NESTED);
        let b = ExtentIndex::build(&d).model_tight(&d);
        assert!(b.valid() && b.min_x > 1000.0, "{b:?}");
    }

    #[test]
    fn a_stray_point_does_not_stretch_the_extents() {
        let src = "  0\nSECTION\n  2\nENTITIES\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n10.0\n 21\n10.0\n  0\nPOINT\n  8\n0\n 10\n900000.0\n 20\n900000.0\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let b = ExtentIndex::build(&d).model_tight(&d);
        assert!(b.max_x < 100.0, "a POINT leaves no ink, so it must not count: {b:?}");
    }

    #[test]
    fn an_entity_on_a_frozen_layer_does_not_stretch_the_extents() {
        let src = "  0\nSECTION\n  2\nTABLES\n  0\nTABLE\n  2\nLAYER\n  0\nLAYER\n  2\nHIDDEN\n 70\n1\n 62\n7\n  6\nCONTINUOUS\n  0\nENDTAB\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n10.0\n 21\n10.0\n  0\nLINE\n  8\nHIDDEN\n 10\n0.0\n 20\n0.0\n 11\n900000.0\n 21\n900000.0\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let b = ExtentIndex::build(&d).model_tight(&d);
        assert!(b.max_x < 100.0, "a frozen layer draws nothing: {b:?}");
    }

    #[test]
    fn a_self_referencing_block_does_not_hang_the_index() {
        let src = "  0\nSECTION\n  2\nBLOCKS\n  0\nBLOCK\n  2\nA\n 10\n0.0\n 20\n0.0\n  0\nINSERT\n  8\n0\n  2\nB\n  0\nENDBLK\n  0\nBLOCK\n  2\nB\n 10\n0.0\n 20\n0.0\n  0\nINSERT\n  8\n0\n  2\nA\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n1.0\n 21\n1.0\n  0\nENDBLK\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nINSERT\n  8\n0\n  2\nA\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let ix = ExtentIndex::build(&d);
        assert!(ix.root(0).loose.valid(), "a cycle must degrade to 'always draw'");
    }

    #[test]
    fn a_missing_block_is_empty_not_unbounded() {
        let src = "  0\nSECTION\n  2\nENTITIES\n  0\nINSERT\n  8\n0\n  2\nNOPE\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        assert!(!ExtentIndex::build(&d).root(0).loose.valid());
    }

    #[test]
    fn text_reach_covers_a_long_string() {
        let src = "  0\nSECTION\n  2\nENTITIES\n  0\nTEXT\n  8\n0\n  1\nHELLO WORLD\n 40\n10.0\n 10\n0.0\n 20\n0.0\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let e = ExtentIndex::build(&d).root(0);
        assert!(e.loose.max_x >= 11.0 * 10.0, "11 chars of height 10 span at least 110: {:?}", e.loose);
        assert!(!e.tight.valid(), "text must not inflate the tight extent");
    }

    #[test]
    fn an_array_is_bounded_by_its_corner_cells() {
        let src = "  0\nSECTION\n  2\nBLOCKS\n  0\nBLOCK\n  2\nB\n 10\n0.0\n 20\n0.0\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n5.0\n 21\n0.0\n  0\nENDBLK\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nINSERT\n  8\n0\n  2\nB\n 10\n10.0\n 20\n10.0\n 70\n3\n 71\n2\n 44\n20.0\n 45\n20.0\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let b = ExtentIndex::build(&d).root(0).tight;
        assert!((b.min_x - 10.0).abs() < 1e-9 && (b.max_x - 55.0).abs() < 1e-9, "{b:?}");
        assert!((b.max_y - 30.0).abs() < 1e-9, "{b:?}");
    }

    #[test]
    fn a_mirrored_insert_lands_on_the_mirrored_side() {
        let src = "  0\nSECTION\n  2\nBLOCKS\n  0\nBLOCK\n  2\nB\n 10\n0.0\n 20\n0.0\n  0\nLINE\n  8\n0\n 10\n0.0\n 20\n0.0\n 11\n10.0\n 21\n0.0\n  0\nENDBLK\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  0\nINSERT\n  8\n0\n  2\nB\n 10\n100.0\n 20\n0.0\n210\n0.0\n220\n0.0\n230\n-1.0\n  0\nENDSEC\n  0\nEOF\n";
        let d = doc(src);
        let b = ExtentIndex::build(&d).root(0).tight;
        // OCS x is world -x, so the insertion point (100) maps to -100 and
        // the block extends to -110.
        assert!((b.max_x + 100.0).abs() < 1e-9 && (b.min_x + 110.0).abs() < 1e-9, "{b:?}");
    }
}
