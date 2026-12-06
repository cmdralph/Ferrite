//! `ferrite_css::eval_length`: `<length>`s evaluated for a device, as
//! media queries and `<img sizes>` evaluate them.

use ferrite_css::{Device, eval_length, parse_component_values};
use ferrite_gfx::Size;

fn eval(css: &str) -> Option<f32> {
    let device = Device {
        viewport: Size::new(1000.0, 600.0),
        ..Device::default()
    };
    eval_length(&parse_component_values(css), &device)
}

#[test]
fn lengths_and_math_functions() {
    assert_eq!(eval("100px"), Some(100.0));
    assert_eq!(eval(" 0 "), Some(0.0));
    assert_eq!(eval("1in"), Some(96.0));
    assert_eq!(eval("50vw"), Some(500.0));
    assert_eq!(eval("10vmin"), Some(60.0));
    // Font-relative units use the initial font size (Media Queries 4 §1.3).
    assert_eq!(eval("2em"), Some(32.0));
    assert_eq!(eval("2rem"), Some(32.0));
    assert_eq!(eval("calc(100vw - 2em)"), Some(968.0));
    assert_eq!(eval("min(50vw, 300px)"), Some(300.0));
    assert_eq!(eval("max(50vw, 300px)"), Some(500.0));
    assert_eq!(eval("clamp(100px, 20vw, 150px)"), Some(150.0));
    assert_eq!(
        eval("calc(-10px)"),
        Some(-10.0),
        "the caller checks the range"
    );
}

#[test]
fn non_lengths() {
    for css in ["50%", "auto", "10", "10px 20px", "calc(50% - 10px)", ""] {
        assert_eq!(eval(css), None, "{css}");
    }
    assert!(eval("1e40px").is_some_and(f32::is_finite));
}
