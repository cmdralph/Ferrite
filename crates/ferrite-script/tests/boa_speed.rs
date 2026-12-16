//! The paths the native stack check of the patched Boa sits on
//! (vendor/README.md): property reads that miss the inline cache, calls and
//! `JSON.stringify`. Run before and after a change to the patch:
//!
//! ```sh
//! cargo test --release -p ferrite-script --test boa_speed -- --ignored --nocapture
//! ```

mod common;

use std::time::{Duration, Instant};

use common::{eval, on_tab_thread, realm};

/// Names and scripts; each takes about 0.1 s in a release build.
const LOOPS: [(&str, &str); 5] = [
    (
        "property read (inline cache)",
        "(function () { var o = { a: 1 }, n = 0; for (var i = 0; i < 2e6; i++) n += o.a; return n; })()",
    ),
    (
        "property read (dispatcher)",
        "(function () { var o = Object.create(Object.create({ k0: 1, k1: 2 })), n = 0;\n\
          for (var i = 0; i < 1e6; i++) n += o['k' + (i & 1)]; return n; })()",
    ),
    (
        "call",
        "(function () { function f(x) { return x + 1; } var n = 0; for (var i = 0; i < 1e6; i++) n = f(n); return n; })()",
    ),
    (
        "native call",
        "(function () { var f = Math.abs, n = 0; for (var i = 0; i < 1e6; i++) n += f(i); return n; })()",
    ),
    ("JSON.stringify", "JSON.stringify(flat).length"),
];

#[test]
#[ignore = "a measurement, not a check"]
fn speed() {
    on_tab_thread(|| {
        let mut realm = realm();
        eval(
            realm.as_mut(),
            "var flat = {}; for (var i = 0; i < 1e5; i++) flat['key' + i] = i;",
        );
        for (name, source) in LOOPS {
            let best = (0..15)
                .map(|_| {
                    let start = Instant::now();
                    eval(realm.as_mut(), source);
                    start.elapsed()
                })
                .min()
                .unwrap_or(Duration::ZERO);
            println!("{name}: {:.2} ms", best.as_secs_f64() * 1e3);
        }
    });
}
