//! Render one sheet of a drawing to a PNG, for eyeballing fidelity changes.
//!
//! `cargo run --release --example snap -- drawing.dxf out.png [sheet] [pixels-per-mm] [x y w h]`
//!
//! With the optional `x y w h` (pixels) only that window of the sheet is
//! drawn, which is how fine detail is inspected at zoom.

use std::path::Path;

use cadviewer::converter;
use cadviewer::plot::PaperSize;
use cadviewer::plot::build::{PlotRequest, build_with_text};
use cadviewer::plot::style::ColorMode;
use cadviewer::render::skia;
use cadviewer::sheets;
use cadviewer::text::TextEngine;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: snap <drawing> <out.png> [sheet] [ppm] [x y w h]");
        std::process::exit(2);
    }
    let path = Path::new(&args[0]);
    let sheet_index: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(1);
    let ppm: f32 = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(4.0);

    let loaded = converter::load(path).expect("load");
    let doc = loaded.doc;
    let found = sheets::detect(&doc);
    let sheet = found
        .iter()
        .find(|s| s.index == sheet_index)
        .or_else(|| found.first());
    // No title-block frames: draw the whole model, as the viewer does.
    let window = sheet
        .map(|s| s.bounds)
        .unwrap_or_else(|| cadviewer::plot::build::model_extents(&doc));
    let ratio = window.width() / window.height().max(f64::EPSILON);
    let paper = if sheet.is_none() {
        PaperSize::fit(window.width(), window.height())
    } else if ratio >= 1.0 {
        PaperSize::fit(297.0 * ratio, 297.0)
    } else {
        PaperSize::fit(297.0, 297.0 / ratio)
    };
    let req = PlotRequest {
        window,
        paper,
        margin_mm: converter::DEFAULT_MARGIN_MM,
        mode: ColorMode::Color,
    };
    let mut text = TextEngine::new(&doc, Some(path), &[]);
    let (scene, report) = build_with_text(&doc, &req, Some(&mut text));
    println!("items {} skipped {:?}", scene.items.len(), report.skipped);

    let full_w = (paper.width_mm as f32 * ppm).ceil() as u32;
    let full_h = (paper.height_mm as f32 * ppm).ceil() as u32;
    let nums: Vec<f32> = args.iter().skip(4).filter_map(|v| v.parse().ok()).collect();
    let prepared = skia::PreparedScene::new(&scene);
    let mut ppm = ppm;
    let (x, y, w, h) = if nums.len() == 4 {
        (nums[0], nums[1], nums[2] as u32, nums[3] as u32)
    } else if let (None, Some([x0, y0, x1, y1])) = (sheet, prepared.focus()) {
        // The viewer's initial view of a frameless drawing.
        let (fw, fh) = (x1 - x0, y1 - y0);
        ppm = (1800.0 / fw).min(1100.0 / fh);
        println!("focus {x0:.0},{y0:.0}..{x1:.0},{y1:.0} mm -> ppm {ppm:.3}");
        let top = paper.height_mm as f32 - y1;
        (x0 * ppm, top * ppm, (fw * ppm) as u32, (fh * ppm) as u32)
    } else {
        (0.0, 0.0, full_w.min(3000), full_h.min(2200))
    };
    let pixmap = skia::render_window_prepared(&prepared, ppm, x, y, w, h).expect("render");
    pixmap.save_png(&args[1]).expect("save");
    println!("wrote {} ({}x{})", args[1], w, h);
}
