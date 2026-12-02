//! Integration test for `GpuiTextSystem` against the real platform text
//! system (CoreText / DirectWrite / cosmic-text).
//!
//! The macOS platform must be created on the main thread, which libtest's
//! worker threads are not, so this test has its own `main` (`harness =
//! false`) and runs each check in sequence, reporting failures by name.

use std::process::ExitCode;

use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_gfx::{
    FamilyName, FontDescriptor, FontId, FontStretch, FontStyle, FontWeight, GenericFamily,
    GlyphRasterRequest, GlyphRasterizer, TextMeasurer,
};

type Check = fn(&GpuiTextSystem) -> Result<(), String>;

fn desc(families: Vec<FamilyName>, weight: FontWeight, style: FontStyle) -> FontDescriptor {
    FontDescriptor {
        families,
        weight,
        style,
        stretch: FontStretch::NORMAL,
    }
}

fn generic(g: GenericFamily) -> FontDescriptor {
    desc(
        vec![FamilyName::Generic(g)],
        FontWeight::NORMAL,
        FontStyle::Normal,
    )
}

fn ensure(cond: bool, msg: impl FnOnce() -> String) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg()) }
}

fn generic_families_resolve_to_distinct_known_faces(t: &GpuiTextSystem) -> Result<(), String> {
    let serif = t.resolve_font(&generic(GenericFamily::Serif));
    let sans = t.resolve_font(&generic(GenericFamily::SansSerif));
    let mono = t.resolve_font(&generic(GenericFamily::Monospace));
    let ui = t.resolve_font(&generic(GenericFamily::SystemUi));
    for (name, id) in [
        ("serif", serif),
        ("sans", sans),
        ("mono", mono),
        ("system-ui", ui),
    ] {
        ensure(t.is_known_font(id), || {
            format!("{name} resolved to unknown {id:?}")
        })?;
    }
    ensure(serif != sans && sans != mono && serif != mono, || {
        format!("generic families collapsed: serif {serif:?} sans {sans:?} mono {mono:?}")
    })
}

fn family_list_falls_back_in_order(t: &GpuiTextSystem) -> Result<(), String> {
    let mono = t.resolve_font(&generic(GenericFamily::Monospace));
    let listed = t.resolve_font(&desc(
        vec![
            FamilyName::Named("Ferrite Definitely Missing Font".into()),
            FamilyName::Named("Bad\0Name".into()),
            FamilyName::Generic(GenericFamily::Monospace),
        ],
        FontWeight::NORMAL,
        FontStyle::Normal,
    ));
    ensure(listed == mono, || {
        format!("expected monospace {mono:?}, got {listed:?}")
    })?;
    let nothing = t.resolve_font(&desc(
        vec![FamilyName::Named("Ferrite Missing Font 2".into())],
        FontWeight::NORMAL,
        FontStyle::Normal,
    ));
    ensure(t.is_known_font(nothing), || {
        format!("last resort gave {nothing:?}")
    })?;
    let empty = t.resolve_font(&desc(Vec::new(), FontWeight::NORMAL, FontStyle::Normal));
    ensure(t.is_known_font(empty), || {
        format!("empty family list gave {empty:?}")
    })
}

fn weight_and_style_select_faces(t: &GpuiTextSystem) -> Result<(), String> {
    let families = vec![FamilyName::Generic(GenericFamily::SansSerif)];
    let regular = t.resolve_font(&desc(
        families.clone(),
        FontWeight::NORMAL,
        FontStyle::Normal,
    ));
    let bold = t.resolve_font(&desc(families.clone(), FontWeight::BOLD, FontStyle::Normal));
    let italic = t.resolve_font(&desc(families, FontWeight::NORMAL, FontStyle::Italic));
    ensure(regular != bold, || {
        "bold resolved to the regular face".into()
    })?;
    ensure(regular != italic, || {
        "italic resolved to the regular face".into()
    })
}

fn metrics_are_plausible_and_scale(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::SansSerif));
    let m16 = t.metrics(font, 16.0);
    let m32 = t.metrics(font, 32.0);
    ensure(m16.units_per_em > 0, || format!("units_per_em {m16:?}"))?;
    ensure(m16.ascent > 8.0 && m16.ascent < 24.0, || {
        format!("ascent {m16:?}")
    })?;
    ensure(m16.descent > 1.0 && m16.descent < 10.0, || {
        format!("descent {m16:?}")
    })?;
    ensure(m16.x_height > 0.0 && m16.x_height < m16.cap_height, || {
        format!("x/cap height {m16:?}")
    })?;
    ensure(m16.zero_advance > 4.0 && m16.zero_advance < 16.0, || {
        format!("zero advance {m16:?}")
    })?;
    ensure((m32.ascent - 2.0 * m16.ascent).abs() < 1e-3, || {
        format!("ascent does not scale: {} vs {}", m16.ascent, m32.ascent)
    })?;
    let hostile = t.metrics(font, f32::NAN);
    ensure(hostile.ascent == 0.0, || {
        format!("NaN size metrics {hostile:?}")
    })?;
    let unknown = t.metrics(FontId(u32::MAX - 7), 16.0);
    ensure(unknown.ascent > 0.0, || {
        "unknown font id must use the default face".into()
    })
}

fn shaping_produces_consistent_glyphs(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::SansSerif));
    let text = "Hello, Ferrite!";
    let shaped = t.shape(text, font, 16.0);
    ensure(!shaped.glyphs.is_empty(), || "no glyphs".into())?;
    ensure(shaped.width > 50.0 && shaped.width < 200.0, || {
        format!("width {}", shaped.width)
    })?;
    let sum: f32 = shaped.glyphs.iter().map(|g| g.advance).sum();
    let first_x = shaped.glyphs.first().map_or(0.0, |g| g.x);
    ensure((first_x + sum - shaped.width).abs() < 0.01, || {
        format!("advances sum to {sum} (+{first_x}), width {}", shaped.width)
    })?;
    let mut last_cluster = 0;
    let mut last_x = f32::NEG_INFINITY;
    for g in &shaped.glyphs {
        ensure(t.is_known_font(g.font), || {
            format!("glyph font {:?} unknown", g.font)
        })?;
        ensure((g.cluster as usize) < text.len(), || {
            format!("cluster {}", g.cluster)
        })?;
        ensure(g.cluster >= last_cluster, || "clusters out of order".into())?;
        ensure(g.x >= last_x, || "positions out of order".into())?;
        last_cluster = g.cluster;
        last_x = g.x;
    }
    let doubled = t.shape(text, font, 32.0);
    ensure((doubled.width - 2.0 * shaped.width).abs() < 1.0, || {
        format!(
            "width does not scale: {} vs {}",
            shaped.width, doubled.width
        )
    })
}

fn monospace_advances_are_uniform(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::Monospace));
    let narrow = t.shape("iiii", font, 14.0).width;
    let wide = t.shape("WWWW", font, 14.0).width;
    ensure((narrow - wide).abs() < 0.01, || {
        format!("iiii {narrow} vs WWWW {wide}")
    })
}

fn degenerate_inputs_do_not_break_shaping(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::Serif));
    ensure(t.shape("", font, 16.0).glyphs.is_empty(), || {
        "empty text".into()
    })?;
    let zero = t.shape("abc", font, 0.0);
    ensure(
        zero.width == 0.0 && zero.glyphs.iter().all(|g| g.advance == 0.0),
        || format!("size 0 should collapse: {zero:?}"),
    )?;
    let nan = t.shape("abc", font, f32::NAN);
    ensure(nan.width == 0.0, || "NaN size should collapse".into())?;
    let unknown = t.shape("abc", FontId(u32::MAX - 3), 16.0);
    ensure(!unknown.glyphs.is_empty(), || {
        "unknown font should shape with the default".into()
    })?;
    let huge = t.shape("ab", font, 1e30);
    ensure(huge.width.is_finite(), || "huge sizes are clamped".into())?;
    let control = t.shape("a\u{0}b\u{feff}\u{202e}c\n", font, 16.0);
    ensure(control.width.is_finite(), || "control characters".into())?;
    let long: String = "Ferrite ".repeat(2000);
    ensure(t.shape(&long, font, 12.0).width > 1000.0, || {
        "long text".into()
    })
}

fn fallback_faces_are_tracked(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::SansSerif));
    let shaped = t.shape("Latin 漢字 Ελληνικά", font, 16.0);
    ensure(!shaped.glyphs.is_empty(), || "no glyphs".into())?;
    for g in &shaped.glyphs {
        ensure(t.is_known_font(g.font), || {
            format!("fallback face {:?} not registered", g.font)
        })?;
    }
    Ok(())
}

fn glyphs_rasterize(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::SansSerif));
    let shaped = t.shape("H", font, 32.0);
    let glyph = shaped.glyphs.first().ok_or("no glyph for H")?;
    let req = GlyphRasterRequest {
        font: glyph.font,
        glyph: glyph.id,
        size: 32.0,
        scale: 2.0,
        subpixel_x: 0.3,
        is_color: false,
        dilation: 0,
    };
    let bitmap = t.rasterize(&req).ok_or("no bitmap for H")?;
    ensure(!bitmap.is_color, || "H rasterized as color".into())?;
    ensure(
        bitmap.data.len() == (bitmap.width * bitmap.height) as usize,
        || {
            format!(
                "{}x{} with {} bytes",
                bitmap.width,
                bitmap.height,
                bitmap.data.len()
            )
        },
    )?;
    ensure(bitmap.top < -30 && bitmap.height > 30, || {
        format!(
            "H at 64 device px: top {} height {}",
            bitmap.top, bitmap.height
        )
    })?;
    let ink = bitmap.data.iter().filter(|&&a| a > 128).count();
    ensure(ink > 100, || format!("only {ink} inked pixels"))?;

    let unknown = GlyphRasterRequest {
        font: FontId(u32::MAX - 1),
        ..req
    };
    ensure(t.rasterize(&unknown).is_none(), || {
        "unknown font rasterized".into()
    })?;
    let huge = GlyphRasterRequest {
        size: 5000.0,
        ..req
    };
    ensure(t.rasterize(&huge).is_none(), || {
        "oversized glyph rasterized".into()
    })?;
    let nan = GlyphRasterRequest {
        size: f32::NAN,
        ..req
    };
    ensure(t.rasterize(&nan).is_none(), || "NaN size rasterized".into())?;
    let space = t.shape(" ", font, 32.0);
    if let Some(g) = space.glyphs.first() {
        // Blank glyphs have no bitmap (or an empty one); either way no panic.
        let _ = t.rasterize(&GlyphRasterRequest {
            glyph: g.id,
            font: g.font,
            ..req
        });
    }
    Ok(())
}

fn color_glyphs_rasterize_premultiplied(t: &GpuiTextSystem) -> Result<(), String> {
    let font = t.resolve_font(&generic(GenericFamily::SansSerif));
    let shaped = t.shape("😀", font, 24.0);
    let Some(glyph) = shaped.glyphs.iter().find(|g| g.is_color) else {
        // Systems without a color emoji font cannot run this check.
        println!("    (no color emoji face on this system; skipped)");
        return Ok(());
    };
    let bitmap = t
        .rasterize(&GlyphRasterRequest {
            font: glyph.font,
            glyph: glyph.id,
            size: 24.0,
            scale: 2.0,
            subpixel_x: 0.0,
            is_color: true,
            dilation: 0,
        })
        .ok_or("no bitmap for emoji")?;
    ensure(bitmap.is_color, || "emoji not color".into())?;
    ensure(
        bitmap.data.len() == (bitmap.width * bitmap.height * 4) as usize,
        || "emoji bitmap size".into(),
    )?;
    let premultiplied = bitmap
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
    ensure(premultiplied, || {
        "emoji pixels are not premultiplied".into()
    })?;
    let opaque = bitmap
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] == 255)
        .count();
    ensure(opaque > 50, || format!("only {opaque} opaque emoji pixels"))
}

fn invalid_font_data_is_rejected(t: &GpuiTextSystem) -> Result<(), String> {
    ensure(t.register_font_data(Vec::new()).is_err(), || {
        "empty data accepted".into()
    })?;
    ensure(
        t.register_font_data(b"definitely not a font file".to_vec())
            .is_err(),
        || "garbage accepted".into(),
    )
}

fn main() -> ExitCode {
    let platform = gpui_platform::current_platform(true);
    let text = GpuiTextSystem::new(platform.text_system());
    let checks: &[(&str, Check)] = &[
        (
            "generic families resolve to distinct known faces",
            generic_families_resolve_to_distinct_known_faces,
        ),
        (
            "family lists fall back in order",
            family_list_falls_back_in_order,
        ),
        (
            "weight and style select faces",
            weight_and_style_select_faces,
        ),
        (
            "metrics are plausible and scale",
            metrics_are_plausible_and_scale,
        ),
        (
            "shaping produces consistent glyphs",
            shaping_produces_consistent_glyphs,
        ),
        (
            "monospace advances are uniform",
            monospace_advances_are_uniform,
        ),
        (
            "degenerate inputs do not break shaping",
            degenerate_inputs_do_not_break_shaping,
        ),
        ("fallback faces are tracked", fallback_faces_are_tracked),
        ("glyphs rasterize", glyphs_rasterize),
        (
            "color glyphs rasterize premultiplied",
            color_glyphs_rasterize_premultiplied,
        ),
        (
            "invalid font data is rejected",
            invalid_font_data_is_rejected,
        ),
    ];
    let mut failed = 0;
    for (name, check) in checks {
        match check(&text) {
            Ok(()) => println!("test {name} ... ok"),
            Err(msg) => {
                failed += 1;
                println!("test {name} ... FAILED: {msg}");
            }
        }
    }
    println!(
        "\ntest result: {}. {} passed; {failed} failed",
        if failed == 0 { "ok" } else { "FAILED" },
        checks.len() - failed
    );
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
