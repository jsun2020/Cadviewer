//! Load / plot / raster timing for one drawing.
//!
//! `cargo run --release --example bench -- drawing.dxf [sheet-limit]`
//!
//! Prints one line per stage so a regression in any of them is visible on its
//! own instead of being averaged into "opening is slow".

use std::path::Path;
use std::time::Instant;

use cadviewer::converter;
use cadviewer::plot::PaperSize;
use cadviewer::plot::build::{PlotRequest, build_with_text, model_extents};
use cadviewer::plot::style::ColorMode;
use cadviewer::render::skia;
use cadviewer::sheets;
use cadviewer::text::TextEngine;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: bench <drawing.dwg|dxf> [sheet-limit]");
        std::process::exit(2);
    };
    let limit: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
    let path = Path::new(path);

    let t = Instant::now();
    let loaded = converter::load(path).expect("load");
    println!("load+parse      {:>9.1} ms", ms(t));
    let doc = loaded.doc;
    println!(
        "  entities {}  blocks {}  layers {}",
        doc.entities.len(),
        doc.blocks.len(),
        doc.layers.len()
    );

    let t = Instant::now();
    let found = sheets::detect(&doc);
    println!("detect sheets   {:>9.1} ms  ({} sheets)", ms(t), found.len());

    let t = Instant::now();
    let extents = model_extents(&doc);
    println!("model extents   {:>9.1} ms  ({:.0} x {:.0})", ms(t), extents.width(), extents.height());

    let mut text = TextEngine::new(&doc, Some(path), &[]);
    let mut total_items = 0usize;
    let mut total_ms = 0.0;
    let mut first_scene = None;
    // No title-block frames: fall back to the whole model, as the viewer does.
    let windows: Vec<(usize, cadviewer::geom::Bounds, bool)> = if found.is_empty() {
        vec![(1, extents, false)]
    } else {
        found.iter().map(|s| (s.index, s.bounds, true)).collect()
    };
    for (index, bounds, framed) in windows.iter().take(limit) {
        let ratio = bounds.width() / bounds.height().max(f64::EPSILON);
        let paper = if !*framed {
            PaperSize::fit(bounds.width(), bounds.height())
        } else if ratio >= 1.0 {
            PaperSize::fit(297.0 * ratio, 297.0)
        } else {
            PaperSize::fit(297.0, 297.0 / ratio)
        };
        let req = PlotRequest {
            window: *bounds,
            paper,
            margin_mm: converter::DEFAULT_MARGIN_MM,
            mode: ColorMode::Color,
        };
        let t = Instant::now();
        let (scene, report) = build_with_text(&doc, &req, Some(&mut text));
        let took = ms(t);
        total_ms += took;
        total_items += scene.items.len();
        println!(
            "  sheet {:>2}  build {:>9.1} ms  items {:>8}  expanded {:>9}{}",
            index,
            took,
            scene.items.len(),
            report.expanded,
            if report.truncated { "  TRUNCATED" } else { "" }
        );
        if first_scene.is_none() {
            first_scene = Some(scene);
        }
    }
    println!("build total     {:>9.1} ms  ({} items)", total_ms, total_items);

    if let Some(scene) = first_scene {
        let ppm = 3.0;
        let w = (scene.paper.width_mm as f32 * ppm) as u32;
        let h = (scene.paper.height_mm as f32 * ppm) as u32;
        // Warm, then time three full-window frames (what a pan costs).
        let _ = skia::render_window(&scene, ppm, 0.0, 0.0, w.min(1600), h.min(1000));
        let t = Instant::now();
        for _ in 0..3 {
            let _ = skia::render_window(&scene, ppm, 0.0, 0.0, w.min(1600), h.min(1000));
        }
        println!("frame (fit)     {:>9.1} ms", ms(t) / 3.0);
        let t = Instant::now();
        for _ in 0..3 {
            let _ = skia::render_window(&scene, ppm * 20.0, 5000.0, 3000.0, 1600, 1000);
        }
        println!("frame (zoom 20) {:>9.1} ms", ms(t) / 3.0);

        // The viewer prepares the scene once per sheet and then redraws it
        // for every pan/zoom step.
        let t = Instant::now();
        let prepared = skia::PreparedScene::new(&scene);
        println!(
            "prepare once    {:>9.1} ms  ({} draw calls from {} items)",
            ms(t),
            prepared.item_count(),
            scene.items.len()
        );
        let _ = skia::render_window_prepared(&prepared, ppm, 0.0, 0.0, w.min(1600), h.min(1000));
        let t = Instant::now();
        for _ in 0..3 {
            let _ =
                skia::render_window_prepared(&prepared, ppm, 0.0, 0.0, w.min(1600), h.min(1000));
        }
        println!("frame prepared (fit)     {:>9.1} ms", ms(t) / 3.0);
        let t = Instant::now();
        for _ in 0..3 {
            let _ = skia::render_window_prepared(&prepared, ppm * 20.0, 5000.0, 3000.0, 1600, 1000);
        }
        println!("frame prepared (zoom 20) {:>9.1} ms", ms(t) / 3.0);
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}
