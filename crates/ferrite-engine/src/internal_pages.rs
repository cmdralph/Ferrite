//! Internal pages: `ferrite:` URLs and the generated documents for errors
//! and crashes. Every page is plain HTML with an inline style sheet and no
//! subresources; every dynamic string is escaped.

use ferrite_gfx::CompatEntry;
use ferrite_net::NetError;

/// Escape text for HTML element content and attribute values (HTML §13.3
/// "escaping a string", plus `'` for single-quoted attributes).
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\u{0}' => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

/// Shorten long strings (data: URLs) for display.
pub(crate) fn ellipsize(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", s.get(..end).unwrap_or(""))
}

const STYLE: &str = "\
html { background: #f6f6f4; color: #1d1d1f; }
body { font-family: system-ui, sans-serif; font-size: 15px; line-height: 1.5;
       max-width: 52em; margin: 48px auto; padding: 0 24px; }
h1 { font-size: 24px; font-weight: 600; margin: 0 0 16px; }
p { margin: 0 0 12px; }
code, .url { font-family: ui-monospace, monospace; font-size: 13px; overflow-wrap: anywhere; }
.detail { color: #6e6e73; }
table { border-collapse: collapse; width: 100%; font-size: 13px; }
th, td { text-align: left; vertical-align: top; padding: 4px 8px; border-bottom: 1px solid #d8d8d6; }
th { font-weight: 600; background: #ecece9; }
td.n { text-align: right; }
";

/// The common page shell.
fn shell(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{}</title><style>{STYLE}</style></head><body>{body}</body></html>",
        escape(title)
    )
}

/// The known internal pages, for `ferrite://about`.
pub(crate) const INTERNAL_PAGES: &[(&str, &str)] = &[
    (
        "ferrite://about",
        "Version and engine information, and this list",
    ),
    (
        "ferrite://compat",
        "Web platform features this browser met but does not support yet",
    ),
];

/// The page for a `ferrite:` URL, by name (`compat`, `about`), or `None`.
pub(crate) fn page_for(name: &str, compat: &[CompatEntry], dropped: u64) -> Option<String> {
    match name {
        "compat" => Some(compat_page(compat, dropped)),
        "about" | "" => Some(about_page()),
        _ => None,
    }
}

/// `ferrite://compat`: the compatibility log as a table.
pub(crate) fn compat_page(entries: &[CompatEntry], dropped: u64) -> String {
    let mut body = String::from("<h1>Compatibility log</h1>");
    if entries.is_empty() {
        body.push_str("<p>Nothing unsupported has been reported yet.</p>");
    } else {
        body.push_str(&format!(
            "<p class=\"detail\">{} distinct features, in the order they were first met. \
             Unsupported features degrade gracefully and are listed here instead of being faked.</p>",
            entries.len()
        ));
        body.push_str(
            "<table><thead><tr><th>Area</th><th>Feature</th><th>Detail</th><th>First seen on</th><th>Count</th></tr></thead><tbody>",
        );
        for e in entries {
            body.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td class=\"detail\">{}</td><td class=\"url\">{}</td><td class=\"n\">{}</td></tr>",
                escape(e.area.as_str()),
                escape(&e.feature),
                escape(&e.detail),
                escape(&ellipsize(e.document.as_deref().unwrap_or(""), 200)),
                e.count
            ));
        }
        body.push_str("</tbody></table>");
    }
    if dropped > 0 {
        body.push_str(&format!(
            "<p class=\"detail\">{dropped} further reports were dropped because the log is full.</p>"
        ));
    }
    shell("Compatibility log", &body)
}

/// `ferrite://about`.
pub(crate) fn about_page() -> String {
    let mut body = format!(
        "<h1>Ferrite</h1><p>Version {}. A web browser with its own engine, written in Rust.</p>\
         <p class=\"detail\">HTML parser, DOM, CSS, layout, painting and networking are Ferrite's own; \
         the user interface uses GPUI.</p><table><thead><tr><th>Page</th><th>Contents</th></tr></thead><tbody>",
        escape(env!("CARGO_PKG_VERSION"))
    );
    for (url, what) in INTERNAL_PAGES {
        body.push_str(&format!(
            "<tr><td class=\"url\"><a href=\"{0}\">{0}</a></td><td>{1}</td></tr>",
            escape(url),
            escape(what)
        ));
    }
    body.push_str("</tbody></table>");
    shell("About Ferrite", &body)
}

/// A generic error page.
pub(crate) fn error_page(title: &str, url: &str, message: &str, detail: Option<&str>) -> String {
    let mut body = format!(
        "<h1>{}</h1><p class=\"url\">{}</p><p>{}</p>",
        escape(title),
        escape(&ellipsize(url, 2000)),
        escape(message)
    );
    if let Some(detail) = detail {
        body.push_str(&format!("<p class=\"detail\">{}</p>", escape(detail)));
    }
    shell(title, &body)
}

/// The page shown for a network error.
pub(crate) fn net_error_page(url: &str, error: &NetError) -> String {
    let (title, message) = match error {
        NetError::Dns { host, .. } => (
            "Server not found",
            format!(
                "Ferrite could not find the server {host}. Check the address for typing errors."
            ),
        ),
        NetError::Connect { host, .. } => (
            "Unable to connect",
            format!("The server {host} refused the connection or could not be reached."),
        ),
        NetError::Tls { host, .. } => (
            "Secure connection failed",
            format!(
                "The secure connection to {host} could not be established, so the page was not loaded."
            ),
        ),
        NetError::Timeout { .. } => (
            "The connection timed out",
            "The server took too long to respond.".to_string(),
        ),
        NetError::TooManyRedirects { .. } => (
            "The page isn't redirecting properly",
            "The server redirected the request too many times.".to_string(),
        ),
        NetError::NotFound(_) => ("File not found", "The file could not be found.".to_string()),
        NetError::Blocked { .. } => (
            "Blocked",
            "The request for this page was blocked.".to_string(),
        ),
        NetError::BodyTooLarge { .. } => (
            "The page is too large",
            "The response is larger than Ferrite's limit.".to_string(),
        ),
        NetError::UnsupportedScheme(scheme) => (
            "Unsupported address",
            format!("Ferrite does not support \"{scheme}:\" addresses."),
        ),
        NetError::InvalidUrl(_) => ("Invalid address", "The address is not valid.".to_string()),
        _ => (
            "The page could not be loaded",
            "A network error occurred.".to_string(),
        ),
    };
    error_page(title, url, &message, Some(&error.to_string()))
}

/// The page shown for an HTTP error status with an empty body.
pub(crate) fn http_status_page(url: &str, status: u16, reason: &str) -> String {
    error_page(
        &format!("HTTP {status} {reason}"),
        url,
        "The server returned an error and no page to show.",
        None,
    )
}

/// The page shown for a response that cannot be displayed (a download).
pub(crate) fn unsupported_type_page(url: &str, mime: &str) -> String {
    error_page(
        "This file cannot be displayed",
        url,
        "Ferrite cannot show this type of file, and downloads arrive in Milestone 6.",
        Some(&format!("Content type: {mime}")),
    )
}

/// The page shown after the engine recovered from a crash.
pub(crate) fn crash_page(url: Option<&str>, reason: &str) -> String {
    error_page(
        "This page crashed",
        url.unwrap_or(""),
        "Something went wrong while displaying this page. Reload to try again.",
        Some(reason),
    )
}

/// The page for an unknown `ferrite:` or `about:` URL.
pub(crate) fn not_found_page(url: &str) -> String {
    error_page(
        "Page not found",
        url,
        "There is no internal page at this address. See ferrite://about for the list.",
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::CompatArea;
    use std::sync::Arc;

    #[test]
    fn escapes_everything() {
        assert_eq!(
            escape("<a href='x'>&\"</a>"),
            "&lt;a href=&#39;x&#39;&gt;&amp;&quot;&lt;/a&gt;"
        );
        let page = error_page("<t>", "<u>", "<m>", Some("<d>"));
        assert!(!page.contains("<t>") && !page.contains("<u>") && !page.contains("<d>"));
    }

    #[test]
    fn compat_table() {
        let entries = vec![CompatEntry {
            area: CompatArea::Css,
            feature: Arc::from("@container"),
            detail: Arc::from("<script>"),
            document: Some(Arc::from("https://a.test/")),
            count: 3,
        }];
        let page = compat_page(&entries, 2);
        assert!(page.contains("@container"));
        assert!(page.contains("&lt;script&gt;"));
        assert!(page.contains(">3<"));
        assert!(page.contains("2 further reports"));
        assert!(compat_page(&[], 0).contains("Nothing unsupported"));
    }

    #[test]
    fn ellipsis_respects_char_boundaries() {
        assert_eq!(ellipsize("ééé", 3), "é…");
        assert_eq!(ellipsize("abc", 3), "abc");
    }
}
