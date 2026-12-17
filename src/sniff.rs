//! Magic-byte & MIME content dispatcher.

use crate::docs::{DocKind, zip_kind};
use crate::fetch::mime_essence;
use url::Url;

/// How a fetched body should be processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    /// PDF or Office/eBook document.
    Document(DocKind),
    Html,
    /// Plain text / JSON / XML passthrough.
    Text,
    Unsupported,
}

const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const OLE_MAGIC: &[u8] = &[0xD0, 0xCF, 0x11, 0xE0];
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Office/eBook extensions eligible for magic-byte + extension detection.
pub const OFFICE_EXTENSIONS: &[&str] = &[
    "docx", "docm", "doc", "xlsx", "xlsm", "xls", "pptx", "pptm", "ppt", "odt", "ods", "odp",
    "rtf", "epub",
];

fn skip_ws_and_bom(mut b: &[u8]) -> &[u8] {
    loop {
        let before = b.len();
        while let Some((first, rest)) = b.split_first() {
            if first.is_ascii_whitespace() {
                b = rest;
            } else {
                break;
            }
        }
        if let Some(rest) = b.strip_prefix(UTF8_BOM) {
            b = rest;
        }
        if b.len() == before {
            return b;
        }
    }
}

/// `%PDF-` magic (after whitespace / BOM) or `application/pdf`.
pub fn is_pdf(body: &[u8], mime: Option<&str>) -> bool {
    skip_ws_and_bom(body).starts_with(b"%PDF-") || mime == Some("application/pdf")
}

/// Lowercased extension of the URL's last path segment.
pub fn url_extension(url: &Url) -> Option<String> {
    let seg = url.path_segments()?.next_back()?;
    let (_, ext) = seg.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn kind_from_extension(ext: &str) -> Option<DocKind> {
    Some(match ext {
        "docx" | "docm" => DocKind::Docx,
        "doc" => DocKind::Doc,
        "xlsx" | "xlsm" => DocKind::Xlsx,
        "xls" => DocKind::Xls,
        "pptx" | "pptm" => DocKind::Pptx,
        "ppt" => DocKind::Ppt,
        "odt" => DocKind::Odt,
        "ods" => DocKind::Ods,
        "odp" => DocKind::Odp,
        "rtf" => DocKind::Rtf,
        "epub" => DocKind::Epub,
        _ => return None,
    })
}

fn kind_from_mime(mime: &str) -> Option<DocKind> {
    let m = mime;
    Some(if m.contains("wordprocessingml") {
        DocKind::Docx
    } else if m.contains("spreadsheetml") {
        DocKind::Xlsx
    } else if m.contains("presentationml") {
        DocKind::Pptx
    } else if m.contains("msword") {
        DocKind::Doc
    } else if m.contains("ms-excel") {
        DocKind::Xls
    } else if m.contains("ms-powerpoint") {
        DocKind::Ppt
    } else if m.contains("opendocument.text") {
        DocKind::Odt
    } else if m.contains("opendocument.spreadsheet") {
        DocKind::Ods
    } else if m.contains("opendocument.presentation") {
        DocKind::Odp
    } else if m == "application/rtf" || m == "text/rtf" {
        DocKind::Rtf
    } else if m == "application/epub+zip" {
        DocKind::Epub
    } else {
        return None;
    })
}

/// Legacy (OLE2) counterpart of an OOXML kind.
fn ole_kind(kind: DocKind) -> DocKind {
    match kind {
        DocKind::Docx => DocKind::Doc,
        DocKind::Xlsx => DocKind::Xls,
        DocKind::Pptx => DocKind::Ppt,
        k => k,
    }
}

/// Detects Office / OpenDocument / RTF / EPUB documents. Plain `.zip`
/// archives are never classified as documents.
pub fn detect_office(body: &[u8], mime: Option<&str>, url: &Url) -> Option<DocKind> {
    let is_zip = body.starts_with(ZIP_MAGIC);
    let is_ole = body.starts_with(OLE_MAGIC);
    let ext_kind = url_extension(url).as_deref().and_then(kind_from_extension);

    if let Some(k) = mime.and_then(kind_from_mime) {
        if is_zip {
            return zip_kind(body).or(Some(k));
        }
        if is_ole {
            return Some(ole_kind(k));
        }
        return Some(k);
    }
    if skip_ws_and_bom(body).starts_with(b"{\\rtf") {
        return Some(DocKind::Rtf);
    }
    if let Some(k) = ext_kind {
        if is_zip {
            return zip_kind(body).or(Some(k));
        }
        if is_ole {
            return Some(ole_kind(k));
        }
    }
    // Generic binary MIME without a telling extension: trust only the
    // container's internal structure (a plain archive yields None).
    if is_zip && matches!(mime, None | Some("application/octet-stream")) {
        return zip_kind(body);
    }
    None
}

/// Whether the body should go through the HTML pipeline.
pub fn is_html(body: &[u8], mime: Option<&str>) -> bool {
    match mime {
        Some("text/html") | Some("application/xhtml+xml") => true,
        Some(m) if m.contains("json") => false,
        Some(m) if !(m.starts_with("text/") || m.contains("xml")) => false,
        _ => {
            let head = skip_ws_and_bom(body);
            let head = &head[..head.len().min(1024)];
            let s = String::from_utf8_lossy(head).to_ascii_lowercase();
            let s = s.trim_start();
            s.starts_with("<!doctype html") || s.starts_with("<html") || s.contains("<head")
        }
    }
}

/// Valid UTF-8 without NUL bytes in the first 4 KiB (a multi-byte character
/// cut off at the window edge is tolerated).
fn looks_textual(body: &[u8]) -> bool {
    let head = &body[..body.len().min(4096)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// Classifies a fetched body: magic bytes first, then MIME and extension.
pub fn classify(body: &[u8], content_type: Option<&str>, url: &Url) -> ContentKind {
    let mime = content_type.map(mime_essence);
    let mime = mime.as_deref().filter(|m| !m.is_empty());
    if is_pdf(body, mime) {
        return ContentKind::Document(DocKind::Pdf);
    }
    if let Some(k) = detect_office(body, mime, url) {
        return ContentKind::Document(k);
    }
    if is_html(body, mime) {
        return ContentKind::Html;
    }
    match mime {
        Some(m) if m.starts_with("text/") || m.contains("json") || m.contains("xml") => {
            ContentKind::Text
        }
        None if looks_textual(body) => ContentKind::Text,
        _ => ContentKind::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn pdf_magic_overrides_html_mime() {
        let url = u("https://example.com/file");
        assert_eq!(
            classify(b"%PDF-1.7\n...", Some("text/html"), &url),
            ContentKind::Document(DocKind::Pdf)
        );
        assert_eq!(
            classify(b" \r\n\t%PDF-1.4", Some("text/html; charset=utf-8"), &url),
            ContentKind::Document(DocKind::Pdf)
        );
        assert_eq!(
            classify(b"\xEF\xBB\xBF%PDF-1.4", None, &url),
            ContentKind::Document(DocKind::Pdf)
        );
        assert_eq!(
            classify(b"garbage", Some("application/pdf"), &url),
            ContentKind::Document(DocKind::Pdf)
        );
    }

    #[test]
    fn office_detection_by_magic_and_extension_or_mime() {
        let ole = [0xD0u8, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        assert_eq!(
            detect_office(&ole, None, &u("https://x.test/a.doc")),
            Some(DocKind::Doc)
        );
        assert_eq!(
            detect_office(
                &ole,
                Some("application/octet-stream"),
                &u("https://x.test/a.xls")
            ),
            Some(DocKind::Xls)
        );
        assert_eq!(
            detect_office(b"PK\x03\x04rest", None, &u("https://x.test/report.docx")),
            Some(DocKind::Docx)
        );
        assert_eq!(
            detect_office(b"PK\x03\x04rest", None, &u("https://x.test/book.epub")),
            Some(DocKind::Epub)
        );
        assert_eq!(
            detect_office(
                b"anything",
                Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
                &u("https://x.test/dl")
            ),
            Some(DocKind::Pptx)
        );
        assert_eq!(
            detect_office(
                b"{\\rtf1\\ansi hi}",
                Some("text/plain"),
                &u("https://x.test/x")
            ),
            Some(DocKind::Rtf)
        );
        assert_eq!(
            detect_office(b"x", Some("application/msword"), &u("https://x.test/x")),
            Some(DocKind::Doc)
        );
    }

    #[test]
    fn plain_zip_is_not_office() {
        let url = u("https://x.test/archive.zip");
        assert_eq!(
            detect_office(b"PK\x03\x04data", Some("application/zip"), &url),
            None
        );
        assert_eq!(
            classify(b"PK\x03\x04data", Some("application/zip"), &url),
            ContentKind::Unsupported
        );
        // ZIP magic with an unrelated extension is not a document either.
        assert_eq!(
            detect_office(b"PK\x03\x04data", None, &u("https://x.test/a.jar")),
            None
        );
    }

    #[test]
    fn html_and_text_detection() {
        let url = u("https://x.test/");
        assert_eq!(
            classify(b"<p>x</p>", Some("text/html"), &url),
            ContentKind::Html
        );
        assert_eq!(
            classify(b"  <!DOCTYPE html><html>", Some("text/plain"), &url),
            ContentKind::Html
        );
        assert_eq!(
            classify(
                b"<?xml version='1.0'?><html><head>",
                Some("application/xml"),
                &url
            ),
            ContentKind::Html
        );
        assert_eq!(classify(b"<html>", None, &url), ContentKind::Html);
        assert_eq!(
            classify(b"{\"a\":\"<html>\"}", Some("application/json"), &url),
            ContentKind::Text
        );
        assert_eq!(
            classify(b"# Title", Some("text/markdown"), &url),
            ContentKind::Text
        );
        assert_eq!(
            classify(b"<rss/>", Some("application/rss+xml"), &url),
            ContentKind::Text
        );
        assert_eq!(
            classify(b"\x89PNG\r\n\x1a\n\0\0", Some("image/png"), &url),
            ContentKind::Unsupported
        );
        assert_eq!(
            classify(b"\0\x01\x02binary", None, &url),
            ContentKind::Unsupported
        );
        assert_eq!(
            classify(b"MZ\x90\0", Some("application/octet-stream"), &url),
            ContentKind::Unsupported
        );
    }
}
