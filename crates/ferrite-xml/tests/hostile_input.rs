//! Hostile inputs: every pathological family parses in time linear in its
//! size (measured at two sizes ×4 apart; quadratic growth would be 16×),
//! within the documented bounds (expansion budget, DOM depth), and never
//! panics. Sizes are small enough for debug builds.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use ferrite_xml::{XmlParseOptions, parse_xml_document};

struct Case {
    name: &'static str,
    generate: fn(usize) -> String,
}

fn rep(s: &str, n: usize) -> String {
    s.repeat(n)
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "deep nesting",
            generate: |n| format!("{}{}", rep("<a>", n), rep("</a>", n)),
        },
        Case {
            name: "unclosed nesting",
            generate: |n| rep("<a>", n),
        },
        Case {
            name: "nested prefixed elements",
            generate: |n| format!("{}{}", rep("<p:a xmlns:p='u'>", n), rep("</p:a>", n)),
        },
        Case {
            name: "attributes",
            generate: |n| {
                format!(
                    "<a{}/>",
                    (0..n).map(|i| format!(" a{i}='v'")).collect::<String>()
                )
            },
        },
        Case {
            name: "namespace declarations",
            generate: |n| {
                format!(
                    "<a{}{}/>",
                    (0..n)
                        .map(|i| format!(" xmlns:p{i}='u{i}'"))
                        .collect::<String>(),
                    (0..n).map(|i| format!(" p{i}:x='1'")).collect::<String>()
                )
            },
        },
        Case {
            name: "duplicate attribute at the end",
            generate: |n| {
                format!(
                    "<a{} a0='x'/>",
                    (0..n).map(|i| format!(" a{i}='v'")).collect::<String>()
                )
            },
        },
        Case {
            name: "siblings",
            generate: |n| format!("<r>{}</r>", rep("<a b='c'>t</a>", n)),
        },
        Case {
            name: "distinct names",
            generate: |n| {
                format!(
                    "<r>{}</r>",
                    (0..n).map(|i| format!("<e{i}/>")).collect::<String>()
                )
            },
        },
        Case {
            name: "character references",
            generate: |n| format!("<r>{}</r>", rep("&#x41;&#66;", n)),
        },
        Case {
            name: "references in attributes",
            generate: |n| format!("<r a='{}'/>", rep("&amp;&#x20;\t", n)),
        },
        Case {
            name: "entity references",
            generate: |n| format!("<!DOCTYPE r [<!ENTITY e 'x'>]><r>{}</r>", rep("&e;", n)),
        },
        Case {
            name: "empty entity references",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ENTITY e ''>]><r a='{}'>{}</r>",
                    rep("&e;", n),
                    rep("&e;", n)
                )
            },
        },
        Case {
            name: "markup entity references",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ENTITY e '<b>x</b>'>]><r>{}</r>",
                    rep("&e;", n)
                )
            },
        },
        Case {
            name: "entity declarations",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [{}]><r/>",
                    (0..n)
                        .map(|i| format!("<!ENTITY e{i} 'v'>"))
                        .collect::<String>()
                )
            },
        },
        Case {
            name: "attribute declarations for one element",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ATTLIST r{}>]><r/>",
                    (0..n)
                        .map(|i| format!(" a{i} CDATA #IMPLIED"))
                        .collect::<String>()
                )
            },
        },
        Case {
            name: "elements with many declared attributes",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ATTLIST e{}>]><r>{}</r>",
                    (0..200)
                        .map(|i| format!(" a{i} NMTOKEN #IMPLIED"))
                        .collect::<String>(),
                    rep("<e a7=' x '/>", n)
                )
            },
        },
        Case {
            name: "parameter entity references",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ENTITY % p '<!--c-->'>{}]><r/>",
                    rep("%p;", n)
                )
            },
        },
        Case {
            name: "nested IGNORE sections",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ENTITY % p '<![IGNORE[{}{}]]>'>%p;]><r/>",
                    rep("<![", n),
                    rep("]]>", n)
                )
            },
        },
        Case {
            name: "comments",
            generate: |n| format!("<r>{}</r>", rep("<!-- c - c -->", n)),
        },
        Case {
            name: "processing instructions",
            generate: |n| format!("<r>{}</r>", rep("<?p d?>", n)),
        },
        Case {
            name: "CDATA sections",
            generate: |n| format!("<r>{}</r>", rep("<![CDATA[<&]]>", n)),
        },
        Case {
            name: "brackets",
            generate: |n| format!("<r>{}</r>", rep("]]]]> ", n)),
        },
        Case {
            name: "long name",
            generate: |n| format!("<{0}></{0}>", rep("a", n * 8)),
        },
        Case {
            name: "long text",
            generate: |n| format!("<r>{}</r>", rep("text ", n)),
        },
        Case {
            name: "unterminated comment",
            generate: |n| format!("<r><!--{}", rep("- ", n)),
        },
        Case {
            name: "unterminated attribute",
            generate: |n| format!("<r a='{}", rep("x", n * 4)),
        },
        Case {
            name: "prolog comments",
            generate: |n| format!("{}<r/>", rep("<!--c-->", n)),
        },
        Case {
            name: "unterminated PIs",
            generate: |n| rep("<?a ", n),
        },
        Case {
            name: "content model",
            generate: |n| {
                format!(
                    "<!DOCTYPE r [<!ELEMENT r ({})>]><r/>",
                    (0..n)
                        .map(|i| format!("e{i}"))
                        .collect::<Vec<_>>()
                        .join("|")
                )
            },
        },
    ]
}

fn parse_time(input: &str) -> Duration {
    let start = Instant::now();
    let r = parse_xml_document(input.as_bytes(), &XmlParseOptions::default());
    let t = start.elapsed();
    drop(r);
    t
}

fn looks_linear(t1: Duration, t4: Duration) -> bool {
    t4 < Duration::from_millis(5) || t4.as_secs_f64() < 10.0 * t1.as_secs_f64().max(1e-4)
}

#[test]
fn hostile_inputs_scale_linearly() {
    let n = 5_000;
    let mut failures = Vec::new();
    for case in cases() {
        let small = (case.generate)(n);
        let large = (case.generate)(4 * n);
        let mut last = (Duration::ZERO, Duration::ZERO);
        // The best of several runs per size, retried with more runs: the
        // machine may be busy (allocation-heavy families are noisy).
        let linear = [3, 5, 7, 9].into_iter().any(|runs| {
            let mut best = (Duration::MAX, Duration::MAX);
            for _ in 0..runs {
                best.0 = best.0.min(parse_time(&small));
                best.1 = best.1.min(parse_time(&large));
            }
            last = best;
            looks_linear(last.0, last.1)
        });
        if !linear {
            failures.push(format!("{}: {:?} then {:?}", case.name, last.0, last.1));
        }
    }
    assert!(failures.is_empty(), "super-linear: {}", failures.join("; "));
}

#[test]
fn hostile_inputs_never_panic() {
    let fragments = [
        "<",
        "</",
        "<!",
        "<!-",
        "<!--",
        "<?",
        "<?x",
        "<![",
        "<![CDATA[",
        "<!DOCTYPE",
        "<!DOCTYPE a [",
        "<!ENTITY",
        "<!ENTITY % p '",
        "%p;",
        "&",
        "&#",
        "&#x",
        "&#x110000;",
        "&a",
        "]]>",
        "'",
        "\"",
        "=",
        "/>",
        ">",
        "xmlns:a='u'",
        "a:b",
        "\u{FFFE}",
        "\u{0}",
        "\r",
        "\r\n",
    ];
    for a in fragments {
        for b in fragments {
            let doc = format!("<r>{a}{b}</r>");
            let _ = parse_xml_document(doc.as_bytes(), &XmlParseOptions::default());
            let doc = format!("<!DOCTYPE r [{a}{b}]><r/>");
            let _ = parse_xml_document(doc.as_bytes(), &XmlParseOptions::default());
            let doc = format!("{a}{b}");
            let _ = parse_xml_document(doc.as_bytes(), &XmlParseOptions::default());
        }
    }
    // Invalid UTF-8 and UTF-16 fragments.
    for bytes in [
        &b"\xFF\xFE<\0"[..],
        b"\xFE\xFF\0",
        b"<r>\xC3",
        b"\xEF\xBB",
        b"<\0?\0x\0",
    ] {
        let _ = parse_xml_document(bytes, &XmlParseOptions::default());
    }
}
