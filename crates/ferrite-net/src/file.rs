//! `file:` URLs: local files with a `Content-Type` guessed from the
//! extension, and directories rendered as an HTML listing.
//!
//! Fetch leaves `file:` to implementations (§4.3 "scheme fetch"). Paths
//! come from `Url::to_file_path`, which percent-decodes and rejects URLs
//! that do not denote a local path (e.g. a non-local host on Unix).
//!
//! Only regular files and directories are served (symlinks are followed).
//! Devices (`/dev/zero`, `/dev/tty`), FIFOs and sockets are refused: they
//! never end, block on open, or have side effects. Who may load `file:`
//! URLs at all is decided by the fetch layer (`Request::local_access`).

use std::path::{Path, PathBuf};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use url::Url;

use crate::date::format_http_date;
use crate::error::NetError;
use crate::util::escape_html;

/// At most this many directory entries are listed.
const MAX_LISTING_ENTRIES: usize = 10_000;

/// The body of a local response.
pub(crate) enum LocalBody {
    /// Fully materialized.
    Bytes(Bytes),
    /// A file to stream.
    File(tokio::fs::File),
}

/// A response produced without the network.
pub(crate) struct LocalResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: LocalBody,
}

/// The MIME type for a file extension (ASCII case-insensitive). Unknown
/// extensions get `application/octet-stream`; the engine sniffs further.
pub(crate) fn content_type_for_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" | "shtml" => "text/html",
        "xhtml" | "xht" => "application/xhtml+xml",
        "xml" | "xsl" => "application/xml",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" | "text" | "log" | "md" | "markdown" | "rs" | "toml" | "c" | "h" | "py" | "sh" => {
            "text/plain"
        }
        "csv" => "text/csv",
        "svg" | "svgz" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" | "cur" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

fn io_error(error: std::io::Error, path: &Path) -> NetError {
    match error.kind() {
        std::io::ErrorKind::NotFound => NetError::NotFound(path.display().to_string()),
        _ => NetError::Io(format!("{}: {error}", path.display())),
    }
}

fn not_regular(path: &Path) -> NetError {
    NetError::Io(format!("{}: not a regular file", path.display()))
}

/// `O_NONBLOCK`, so that a FIFO swapped in between the type check and the
/// open cannot block the opening thread (it is then refused by the check on
/// the opened handle). Regular-file reads are unaffected by the flag.
#[cfg(any(target_os = "linux", target_os = "android"))]
const OPEN_NONBLOCK: Option<i32> = Some(0o4000);
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const OPEN_NONBLOCK: Option<i32> = Some(0x0004);
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const OPEN_NONBLOCK: Option<i32> = None;

async fn open_regular(path: &Path) -> Result<(tokio::fs::File, u64), NetError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    if let Some(flag) = OPEN_NONBLOCK {
        options.custom_flags(flag);
    }
    #[cfg(not(unix))]
    let _ = OPEN_NONBLOCK;
    let file = options.open(path).await.map_err(|e| io_error(e, path))?;
    // Check the handle itself: the path may have changed since it was
    // inspected.
    let metadata = file.metadata().await.map_err(|e| io_error(e, path))?;
    if !metadata.is_file() {
        return Err(not_regular(path));
    }
    Ok((file, metadata.len()))
}

fn header_value(value: &str) -> HeaderValue {
    HeaderValue::from_str(value).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Windows reserved device names (any extension, trailing dots/spaces
/// ignored): opening `C:/x/NUL.txt` opens the device.
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "conin$", "conout$", "clock$", "com0", "com1", "com2", "com3",
    "com4", "com5", "com6", "com7", "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5",
    "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Whether a decoded path segment is unsafe on Windows: a device name, an
/// NTFS alternate data stream (`a:stream`), or a name Win32 silently
/// rewrites (trailing dots or spaces), which would confuse MIME detection.
fn windows_segment_is_unsafe(segment: &str) -> bool {
    if segment.contains(':') {
        return true;
    }
    if segment != "." && segment != ".." && (segment.ends_with('.') || segment.ends_with(' ')) {
        return true;
    }
    let stem = segment
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.']);
    WINDOWS_DEVICE_NAMES
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name))
}

/// The local path a `file:` URL denotes, or an error for URLs that do not
/// name a plain local path.
///
/// - Any host is refused on every platform. On Windows `Url::to_file_path`
///   turns `file://server/share` into a UNC path, which would make the OS
///   connect over SMB and offer the user's NTLM credentials, and
///   `file://./` would reach the `\\.\` device namespace.
/// - Percent-encoded `/` or `\` inside a segment is refused, so encoded
///   separators cannot smuggle `..` past URL path normalization.
/// - A lone drive letter (`file:///C:`) means the drive root, never the
///   drive-relative current directory.
/// - On Windows, device names, alternate data streams and names Win32
///   rewrites are refused.
fn local_file_path(url: &Url) -> Result<PathBuf, NetError> {
    let invalid = || NetError::InvalidUrl(format!("{url} does not denote a local file"));
    if url.host_str().is_some_and(|h| !h.is_empty()) {
        return Err(invalid());
    }
    let segments: Vec<String> = url
        .path_segments()
        .map(|segments| segments.map(percent_decode_lossy).collect::<Vec<_>>())
        .unwrap_or_default();
    if segments.iter().any(|seg| seg.contains(['/', '\\'])) {
        return Err(invalid());
    }
    if cfg!(windows)
        && segments
            .iter()
            .enumerate()
            // The first segment may be a drive letter (`C:`).
            .any(|(i, seg)| !(i == 0 && is_drive_letter(seg)) && windows_segment_is_unsafe(seg))
    {
        return Err(invalid());
    }
    let mut url = url.clone();
    if segments.len() == 1 && segments.first().is_some_and(|seg| is_drive_letter(seg)) {
        let root = format!("{}/", url.path());
        url.set_path(&root);
    }
    let path = url.to_file_path().map_err(|()| invalid())?;
    if !path.is_absolute() {
        return Err(invalid());
    }
    Ok(path)
}

/// `C:` or `c|` (the URL Standard's Windows drive letter forms).
fn is_drive_letter(segment: &str) -> bool {
    matches!(segment.as_bytes(), [letter, b':' | b'|'] if letter.is_ascii_alphabetic())
}

/// Percent-decode a URL path segment (invalid UTF-8 becomes U+FFFD).
fn percent_decode_lossy(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        if byte == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|b| (*b as char).to_digit(16)),
                bytes.get(i + 2).and_then(|b| (*b as char).to_digit(16)),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
            continue;
        }
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Fetches a `file:` URL.
pub(crate) async fn fetch_file(url: &Url, max_body_size: u64) -> Result<LocalResponse, NetError> {
    let path = local_file_path(url)?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|e| io_error(e, &path))?;
    let mut headers = HeaderMap::new();
    if let Ok(modified) = metadata.modified() {
        headers.insert(
            header::LAST_MODIFIED,
            header_value(&format_http_date(modified)),
        );
    }
    if metadata.is_dir() {
        let html = directory_listing(url, &path).await?;
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html;charset=utf-8"),
        );
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(html.len()));
        return Ok(LocalResponse {
            status: StatusCode::OK,
            headers,
            body: LocalBody::Bytes(Bytes::from(html)),
        });
    }
    if !metadata.is_file() {
        return Err(not_regular(&path));
    }
    if metadata.len() > max_body_size {
        return Err(NetError::BodyTooLarge {
            limit: max_body_size,
        });
    }
    let (file, length) = open_regular(&path).await?;
    if length > max_body_size {
        return Err(NetError::BodyTooLarge {
            limit: max_body_size,
        });
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for_path(&path)),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    Ok(LocalResponse {
        status: StatusCode::OK,
        headers,
        body: LocalBody::File(file),
    })
}

struct Entry {
    name: String,
    href: String,
    is_dir: bool,
    size: u64,
}

/// Renders a directory as HTML: parent link, then subdirectories and files
/// sorted by name.
async fn directory_listing(url: &Url, path: &Path) -> Result<String, NetError> {
    let mut reader = tokio::fs::read_dir(path)
        .await
        .map_err(|e| io_error(e, path))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    while let Some(entry) = reader.next_entry().await.map_err(|e| io_error(e, path))? {
        if entries.len() >= MAX_LISTING_ENTRIES {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let entry_path: PathBuf = entry.path();
        // Follow symlinks for the kind; broken links list as files.
        let metadata = tokio::fs::metadata(&entry_path).await.ok();
        let is_dir = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
        let size = metadata.as_ref().map_or(0, std::fs::Metadata::len);
        let href = if is_dir {
            Url::from_directory_path(&entry_path)
        } else {
            Url::from_file_path(&entry_path)
        };
        let Ok(href) = href else {
            continue;
        };
        entries.push(Entry {
            name,
            href: href.into(),
            is_dir,
            size,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let title = escape_html(&path.display().to_string());
    let mut html = String::with_capacity(256 + entries.len() * 96);
    html.push_str("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Index of ");
    html.push_str(&title);
    html.push_str("</title></head>\n<body>\n<h1>Index of ");
    html.push_str(&title);
    html.push_str("</h1>\n<ul>\n");
    if let Some(parent) = path.parent()
        && let Ok(parent_url) = Url::from_directory_path(parent)
        && parent_url != *url
    {
        html.push_str("<li><a href=\"");
        html.push_str(&escape_html(parent_url.as_str()));
        html.push_str("\">../</a></li>\n");
    }
    for entry in &entries {
        html.push_str("<li><a href=\"");
        html.push_str(&escape_html(&entry.href));
        html.push_str("\">");
        html.push_str(&escape_html(&entry.name));
        if entry.is_dir {
            html.push('/');
        }
        html.push_str("</a>");
        if !entry.is_dir {
            html.push_str(&format!(" <small>({} bytes)</small>", entry.size));
        }
        html.push_str("</li>\n");
    }
    html.push_str("</ul>\n");
    if truncated {
        html.push_str(&format!(
            "<p>Listing truncated to {MAX_LISTING_ENTRIES} entries.</p>\n"
        ));
    }
    html.push_str("</body></html>\n");
    Ok(html)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn hosts_are_refused_everywhere() {
        // UNC (SMB credential leak on Windows) and device namespaces.
        for u in [
            "file://server/share/x",
            "file://127.0.0.1/C$/x",
            "file://./pipe/x",
        ] {
            assert!(local_file_path(&url(u)).is_err(), "{u}");
        }
        // `file://?/…` is not a host at all (`?` starts the query), and
        // `localhost` is normalized away by the URL parser.
        assert!(
            url("file://localhost/tmp")
                .host_str()
                .is_none_or(str::is_empty)
        );
    }

    #[test]
    fn encoded_separators_are_refused() {
        for u in [
            "file:///a%2F..%2Fb",
            "file:///C:/a%5C..%5Cb",
            "file:///a%5cb",
        ] {
            assert!(local_file_path(&url(u)).is_err(), "{u}");
        }
    }

    #[test]
    fn lone_drive_letter_means_root() {
        let u = url("file:///C:");
        // On Unix `/C:/` is an ordinary absolute path; on Windows it is the
        // drive root. Either way it must be absolute and must not panic.
        if let Ok(path) = local_file_path(&u) {
            assert!(path.is_absolute());
        }
    }

    #[test]
    fn windows_segments() {
        for bad in [
            "NUL",
            "nul.txt",
            "Com1.html",
            "CONOUT$",
            "a:stream",
            "x.",
            "x ",
            "lpt9 .log",
        ] {
            assert!(windows_segment_is_unsafe(bad), "{bad}");
        }
        for ok in ["page.html", "console.txt", "nullable", "..", ".", "com10"] {
            assert!(!windows_segment_is_unsafe(ok), "{ok}");
        }
        assert!(is_drive_letter("C:") && is_drive_letter("z|") && !is_drive_letter("CC:"));
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode_lossy("a%20b%2f%zz%"), "a b/%zz%");
        assert_eq!(percent_decode_lossy("%FF"), "\u{FFFD}");
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type_for_path(Path::new("/a/b.HTML")), "text/html");
        assert_eq!(content_type_for_path(Path::new("x.woff2")), "font/woff2");
        assert_eq!(
            content_type_for_path(Path::new("noext")),
            "application/octet-stream"
        );
        assert_eq!(
            content_type_for_path(Path::new("archive.tar.gz")),
            "application/gzip"
        );
    }
}
