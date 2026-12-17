//! Honest pages written as HTML, painted by the engine, composited by the
//! driver with the capabilities of the GPUI backend and the budget of a
//! window, against the uncapped software backend: at four window sizes at
//! scale 2, cold and cached, over several frames with an animated
//! neighbour (a spinner painted before the page). Nothing may be
//! simplified (`degraded == 0`), the pixels are those of the reference
//! within the tolerance of the layers' rounding, and a layer that did not
//! change is not rasterized again.

#[path = "common/html.rs"]
mod html;
#[path = "common/pages.rs"]
mod pages;

use html::*;
use pages::PAGES;

/// Per-channel tolerance of the comparison with the reference: fills
/// drawn through a layer round differently from fills drawn directly, and
/// the corners of rounded clips are anti-aliased in two steps.
const TOLERANCE: u8 = 6;
/// Pixels beyond the tolerance a page may have: the anti-aliased corners of
/// rounded clips (the most any page has is 37, avatars at 1280x800).
const MAX_DIFFERING: u64 = 100;

fn survey() -> bool {
    std::env::var_os("FERRITE_SURVEY").is_some()
}

fn run_window(width: f32, height: f32) {
    let p = params(width, height);
    let mut failures = Vec::new();
    for page in PAGES {
        let list = paint(&(page.html)(width, height), width, height);
        list.validate_untrusted()
            .unwrap_or_else(|e| panic!("{}: {e}", page.name));
        let mut window = Window::new();
        let frames = 3;
        for k in 0..frames {
            let angle = 0.2 + k as f32 * 0.4;
            let animated = with_spinner(&list, angle);
            let started = std::time::Instant::now();
            let (img, stats) = window.frame(&animated, &p);
            let took = started.elapsed();
            let check = k == 0 || k == frames - 1;
            let (bad, worst) = if check {
                compare(&reference(&animated, &p), &img, TOLERANCE)
            } else {
                (0, 0)
            };
            if survey() {
                eprintln!(
                    "{width}x{height} {:<22} frame {k} items {:>6} drawn {:>5} layers +{} ={} work {:>4} ms-eq px {:>9} degraded {} off {} (max {}) took {:.1?}",
                    page.name,
                    animated.items.len(),
                    stats.items_drawn,
                    stats.layers_rasterized,
                    stats.layers_reused,
                    stats.fallback_work / ferrite_compositor::software::UNITS_PER_MS,
                    stats.fallback_pixels,
                    stats.degraded,
                    bad,
                    worst,
                    took
                );
            }
            let allowed = MAX_DIFFERING;
            if stats.degraded != 0 {
                failures.push(format!(
                    "{} frame {k}: degraded {}",
                    page.name, stats.degraded
                ));
            }
            if bad > allowed {
                failures.push(format!(
                    "{} frame {k}: {bad} pixels differ (worst channel {worst})",
                    page.name
                ));
            }
            // Cached: only the spinner's own layer is made again.
            if k > 0 && stats.layers_rasterized > 1 {
                failures.push(format!(
                    "{} frame {k}: {} layers rasterized again",
                    page.name, stats.layers_rasterized
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{width}x{height}:\n{}",
        failures.join("\n")
    );
}

#[test]
fn honest_pages_at_1280x800() {
    run_window(1280.0, 800.0);
}

#[test]
fn honest_pages_at_1512x860() {
    run_window(1512.0, 860.0);
}

#[test]
fn honest_pages_at_1920x1080() {
    run_window(1920.0, 1080.0);
}

#[test]
fn honest_pages_at_2560x1440() {
    run_window(2560.0, 1440.0);
}
