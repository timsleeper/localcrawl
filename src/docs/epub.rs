//! EPUB: container -> OPF package -> spine-ordered XHTML chapters.

use std::collections::HashMap;

use super::text::{decode_unicode_text, percent_decode};
use super::xml;
use super::zipio::{ZipDoc, resolve_path};
use super::{EpubBook, EpubChapter};

/// Extracts the title and spine chapters of an EPUB.
pub(crate) fn extract(bytes: &[u8]) -> Result<EpubBook, String> {
    let mut zip = ZipDoc::open(bytes)?;
    let container = zip
        .read_text("META-INF/container.xml")?
        .ok_or_else(|| "not an EPUB: META-INF/container.xml is missing".to_string())?;
    let opf_path = rootfile_path(&container)
        .ok_or_else(|| "invalid EPUB: container.xml names no rootfile".to_string())?;
    let opf_text = match zip.read_text(&opf_path)? {
        Some(t) => t,
        None => zip
            .read_text(&percent_decode(&opf_path))?
            .ok_or_else(|| format!("invalid EPUB: package document {opf_path} is missing"))?,
    };

    let opf = xml::parse(&opf_text);
    let package = opf
        .document_element()
        .ok_or_else(|| "invalid EPUB: the package document is empty or malformed".to_string())?;

    let title = package.find_all_local("metadata").first().and_then(|m| {
        m.find_all_local("title")
            .into_iter()
            .map(|t| t.text_content().trim().to_string())
            .find(|t| !t.is_empty())
    });

    // Manifest: id -> (href, media-type).
    let mut manifest: HashMap<&str, (&str, &str)> = HashMap::new();
    for item in package.find_all_local("item") {
        if let (Some(id), Some(href)) = (item.attr("id"), item.attr("href")) {
            manifest.insert(id, (href, item.attr("media-type").unwrap_or("")));
        }
    }

    let mut chapters = Vec::new();
    if let Some(spine) = package.find_all_local("spine").first() {
        for itemref in spine.find_all_local("itemref") {
            let Some(&(href, media_type)) = itemref.attr("idref").and_then(|id| manifest.get(id))
            else {
                continue;
            };
            if !is_html_media_type(media_type) {
                continue;
            }
            let path = resolve_path(&opf_path, href);
            let raw_path = resolve_raw(&opf_path, href);
            let data = match zip.read(&path)? {
                Some(d) => Some(d),
                None if raw_path != path => zip.read(&raw_path)?,
                None => None,
            };
            if let Some(data) = data {
                chapters.push(EpubChapter {
                    path,
                    html: decode_unicode_text(&data),
                });
            }
        }
    }

    Ok(EpubBook { title, chapters })
}

/// The `full-path` of the first OPF rootfile in `container.xml`.
fn rootfile_path(container: &str) -> Option<String> {
    let parsed = xml::parse(container);
    let rootfiles = parsed.root.find_all_local("rootfile");
    let preferred = rootfiles
        .iter()
        .find(|r| r.attr("media-type") == Some("application/oebps-package+xml"))
        .or_else(|| rootfiles.first())?;
    let path = preferred.attr("full-path")?.trim().trim_start_matches('/');
    (!path.is_empty()).then(|| path.to_string())
}

/// True for XHTML/HTML media types.
fn is_html_media_type(media_type: &str) -> bool {
    let mt = media_type.trim().to_ascii_lowercase();
    mt == "application/xhtml+xml" || mt == "text/html"
}

/// Resolves `href` against the OPF without percent-decoding (for archives
/// whose entry names literally contain `%XX`).
fn resolve_raw(opf_path: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or("");
    let mut segments: Vec<&str> = Vec::new();
    if let Some((dir, _)) = opf_path.rsplit_once('/') {
        segments.extend(dir.split('/').filter(|s| !s.is_empty()));
    }
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}
