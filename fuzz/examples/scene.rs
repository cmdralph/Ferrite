//! Debug helper for `compositor_display_list` inputs: prints the generated
//! display list and times each phase of the harness.
//!
//! `cargo run --release --manifest-path fuzz/Cargo.toml --example scene -- <input-file>`

use std::sync::Arc;
use std::time::Instant;

use ferrite_compositor::software::{SoftwareCompositor, SoftwareRasterizer, render};
use ferrite_compositor::{Compositor, Driver, FrameParams};
use ferrite_fuzz::compositor::Limited;
use ferrite_gfx::GlyphRasterizer;
use ferrite_gfx::Rect;
use ferrite_gfx::test_font::AhemFont;

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: scene <input-file>");
        std::process::exit(2);
    };
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let scene = ferrite_fuzz::compositor::generate(&data);
    println!("header {:#04x}  params {:?}", scene.header, scene.params);
    println!("caps {:?}", scene.caps);
    println!("scroll {:?}", scene.scroll);
    for (key, image) in &scene.list.images {
        println!(
            "image {key:?}: {}x{} ({} bytes)",
            image.width,
            image.height,
            image.rgba.len()
        );
    }
    for (i, item) in scene.list.items.iter().enumerate() {
        println!("{i:3} {item:?}");
    }
    let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);

    // Each leaf alone, to find the slow one.
    let mut timings = Vec::new();
    for (i, item) in scene.list.items.iter().enumerate() {
        if item.paint_bounds().is_none() {
            continue;
        }
        let mut single = scene.list.clone();
        single.items = vec![item.clone()];
        let t = Instant::now();
        let _ = render(&single, &scene.params, glyphs.clone());
        timings.push((t.elapsed(), i));
    }
    timings.sort();
    for (elapsed, i) in timings.iter().rev().take(5) {
        println!("leaf {i:3} alone: {elapsed:?}");
    }

    let t = Instant::now();
    let image = render(&scene.list, &scene.params, glyphs.clone());
    println!(
        "software render: {:?} -> {}x{}",
        t.elapsed(),
        image.width,
        image.height
    );

    for (label, viewport, scale) in [
        ("64x64 @1x", Rect::new(0.0, 0.0, 64.0, 64.0), 1.0),
        ("128x128 @2x", Rect::new(0.0, 0.0, 128.0, 128.0), 2.0),
    ] {
        let params = FrameParams {
            viewport,
            scale,
            ..scene.params
        };
        let t = Instant::now();
        let image = render(&scene.list, &params, glyphs.clone());
        println!(
            "software render {label}: {:?} -> {}x{}",
            t.elapsed(),
            image.width,
            image.height
        );
    }

    let mut backend = SoftwareCompositor::new(glyphs.clone());
    let caps = backend.capabilities();
    let mut fallback = SoftwareRasterizer::new(glyphs);
    let mut driver = Driver::new();
    let t = Instant::now();
    let stats = driver.composite(
        &scene.list,
        &scene.params,
        &scene.scroll,
        &mut backend,
        &mut fallback,
    );
    println!("driver (all caps {caps:?}): {:?} {stats:?}", t.elapsed());

    // `--bisect`: which leaf makes the capability-limited path slow?
    if std::env::args().any(|a| a == "--bisect") {
        let time_limited = |list: &ferrite_paint::DisplayList| {
            let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);
            let mut backend = Limited::new(glyphs.clone(), scene.caps);
            let mut fallback = SoftwareRasterizer::new(glyphs);
            let t = Instant::now();
            let _ = Driver::new().composite(
                list,
                &scene.params,
                &scene.scroll,
                &mut backend,
                &mut fallback,
            );
            t.elapsed()
        };
        let time_render = |list: &ferrite_paint::DisplayList| {
            let t = Instant::now();
            let _ = render(list, &scene.params, Arc::new(AhemFont));
            t.elapsed()
        };
        let full = time_render(&scene.list);
        let mut savings = Vec::new();
        for (i, item) in scene.list.items.iter().enumerate() {
            if item.paint_bounds().is_none() {
                continue;
            }
            let mut without = scene.list.clone();
            without.items.remove(i);
            savings.push((full.saturating_sub(time_render(&without)), i));
        }
        savings.sort();
        println!("software render with everything: {full:?}");
        for (saved, i) in savings.iter().rev().take(5) {
            println!("render: removing leaf {i:3} saves {saved:?}");
        }
        let full = time_limited(&scene.list);
        let mut savings = Vec::new();
        for (i, item) in scene.list.items.iter().enumerate() {
            if item.paint_bounds().is_none() {
                continue;
            }
            let mut without = scene.list.clone();
            without.items.remove(i);
            savings.push((full.saturating_sub(time_limited(&without)), i));
        }
        savings.sort();
        println!("limited path with everything: {full:?}");
        for (saved, i) in savings.iter().rev().take(5) {
            println!("removing leaf {i:3} saves {saved:?}");
        }
    }

    // The harness' capability-limited backend (fallback layers), with the
    // scene's viewport and with a sane one for comparison.
    let sane = FrameParams {
        viewport: Rect::new(0.0, 0.0, 64.0, 64.0),
        scale: 1.0,
        ..scene.params
    };
    let scene_vp_1x = FrameParams {
        scale: 1.0,
        ..scene.params
    };
    for (label, params) in [
        ("scene params", scene.params),
        ("scene viewport @1x", scene_vp_1x),
        ("64x64 @1x", sane),
    ] {
        let glyphs: Arc<dyn GlyphRasterizer> = Arc::new(AhemFont);
        let mut backend = Limited::new(glyphs.clone(), scene.caps);
        let mut fallback = SoftwareRasterizer::new(glyphs);
        let mut driver = Driver::new();
        for frame in 0..2 {
            let t = Instant::now();
            let stats = driver.composite(
                &scene.list,
                &params,
                &scene.scroll,
                &mut backend,
                &mut fallback,
            );
            let size = backend.inner.device_size();
            println!(
                "limited driver, {label}, frame {frame}: {:?} {stats:?} surface {size:?} cache {} bytes",
                t.elapsed(),
                driver.cache.bytes()
            );
        }
    }
}
