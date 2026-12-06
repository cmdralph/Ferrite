//! Parse throughput on a generated ~10 MB XHTML document, next to the HTML
//! parser on the same markup:
//! `cargo run --release -p ferrite-xml --example throughput`.

fn main() {
    let para = "<p class='c' id='x'>Some <em>text</em> with &amp; entities &#x41; and \
                <a href='u'>links</a>.</p>\n";
    let body = para.repeat(100_000);
    let doc = format!(
        "<?xml version='1.0'?><!DOCTYPE html PUBLIC '-//W3C//DTD XHTML 1.0 Strict//EN' 'x'>\
         <html xmlns='http://www.w3.org/1999/xhtml'><body>{body}</body></html>"
    );
    let mut best = std::time::Duration::MAX;
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let r = ferrite_xml::parse_xml_document(doc.as_bytes(), &Default::default());
        best = best.min(t.elapsed());
        assert!(r.error.is_none());
    }
    let html = doc.replace("<?xml version='1.0'?>", "");
    let mut best_html = std::time::Duration::MAX;
    for _ in 0..5 {
        let t = std::time::Instant::now();
        let _ = ferrite_html::parse_document(&html, &Default::default());
        best_html = best_html.min(t.elapsed());
    }
    let mb = doc.len() as f64 / 1e6;
    println!(
        "{mb:.1} MB: xml {best:?} ({:.0} MB/s), html {best_html:?}",
        mb / best.as_secs_f64()
    );
}
