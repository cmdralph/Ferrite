//! `file:` URLs: local files with a `Content-Type` guessed from the
//! extension, and directories rendered as an HTML listing.
//!
//! Fetch leaves `file:` to implementations (§4.3 "scheme fetch"). Paths
//! come from `Url::to_file_path`, which percent-decodes and rejects URLs
//! that do not denote a local path (e.g. a non-local host on Unix).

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

fn header_value(value: &str) -> HeaderValue {
    HeaderValue::from_str(value).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Fetches a `file:` URL.
pub(crate) async fn fetch_file(url: &Url, max_body_size: u64) -> Result<LocalResponse, NetError> {
    let path = url
        .to_file_path()
        .map_err(|()| NetError::InvalidUrl(format!("{url} does not denote a local file")))?;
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
    if metadata.len() > max_body_size {
        return Err(NetError::BodyTooLarge {
            limit: max_body_size,
        });
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| io_error(e, &path))?;
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for_path(&path)),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(metadata.len()));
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
