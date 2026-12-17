//! Read-only extraction of page metadata and links.

use super::dom::{Dom, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::Url;

/// Metadata extracted from the HTML document itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub robots: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_site_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub og_locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub twitter_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub twitter_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub twitter_image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
}

/// Collapses whitespace runs to single spaces and trims.
pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

fn set_once(slot: &mut Option<String>, value: &str) {
    if slot.is_none() {
        let v = collapse_ws(value);
        if !v.is_empty() {
            *slot = Some(v);
        }
    }
}

fn inside_foreign_content(dom: &Dom, id: NodeId) -> bool {
    dom.ancestor_where(id, |p| matches!(dom.tag(p), Some("svg" | "math")))
        .is_some()
}

/// Effective base URL: `<base href>` resolved against the final URL, or the final URL.
pub fn base_url(dom: &Dom, final_url: &Url) -> Url {
    for b in dom.find_all(dom.root, "base") {
        if let Some(href) = dom.attr(b, "href") {
            let href = href.trim();
            if href.is_empty() {
                continue;
            }
            if let Ok(u) = final_url.join(href)
                && matches!(u.scheme(), "http" | "https")
            {
                return u;
            }
            break;
        }
    }
    final_url.clone()
}

/// Resolves a possibly-relative URL attribute to an absolute http(s) URL.
pub fn resolve_http(base: &Url, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("data:") {
        return None;
    }
    let u = base.join(raw).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.to_string())
}

/// Extracts title, description, OpenGraph/Twitter fields, favicon etc.
pub fn extract_metadata(dom: &Dom, base: &Url) -> PageMetadata {
    let mut m = PageMetadata::default();
    let mut og_image_alt: Option<String> = None;
    let mut twitter_image_alt: Option<String> = None;

    for n in dom.descendants(dom.root) {
        let Some(el) = dom.element(n) else { continue };
        match el.name.as_str() {
            "title" => {
                if m.title.is_none() && !inside_foreign_content(dom, n) {
                    set_once(&mut m.title, &dom.text_content(n));
                }
            }
            "meta" => {
                let key = el
                    .attr("property")
                    .or_else(|| el.attr("name"))
                    .or_else(|| el.attr("itemprop"))
                    .map(|k| k.trim().to_ascii_lowercase());
                let (Some(key), Some(content)) = (key, el.attr("content")) else {
                    continue;
                };
                match key.as_str() {
                    "description" => set_once(&mut m.description, content),
                    "keywords" => set_once(&mut m.keywords, content),
                    "robots" => set_once(&mut m.robots, content),
                    "author" => set_once(&mut m.author, content),
                    "article:published_time" => set_once(&mut m.published_time, content),
                    "article:modified_time" => set_once(&mut m.modified_time, content),
                    "og:title" => set_once(&mut m.og_title, content),
                    "og:description" => set_once(&mut m.og_description, content),
                    "og:image" => set_once(&mut m.og_image, content),
                    "og:image:url" | "og:image:secure_url" => set_once(&mut og_image_alt, content),
                    "og:url" => set_once(&mut m.og_url, content),
                    "og:site_name" => set_once(&mut m.og_site_name, content),
                    "og:type" => set_once(&mut m.og_type, content),
                    "og:locale" => set_once(&mut m.og_locale, content),
                    "twitter:title" => set_once(&mut m.twitter_title, content),
                    "twitter:description" => set_once(&mut m.twitter_description, content),
                    "twitter:image" => set_once(&mut m.twitter_image, content),
                    "twitter:image:src" => set_once(&mut twitter_image_alt, content),
                    _ => {}
                }
            }
            "html" => {
                if m.language.is_none()
                    && let Some(lang) = el.attr("lang").or_else(|| el.attr("xml:lang"))
                {
                    set_once(&mut m.language, lang);
                }
            }
            _ => {}
        }
    }
    if m.og_image.is_none() {
        m.og_image = og_image_alt;
    }
    if m.twitter_image.is_none() {
        m.twitter_image = twitter_image_alt;
    }
    // Make image URLs absolute.
    for slot in [&mut m.og_image, &mut m.twitter_image] {
        if let Some(v) = slot.as_ref()
            && let Some(abs) = resolve_http(base, v)
        {
            *slot = Some(abs);
        }
    }
    if m.title.is_none() {
        m.title = m.og_title.clone().or_else(|| m.twitter_title.clone());
    }
    if m.description.is_none() {
        m.description = m
            .og_description
            .clone()
            .or_else(|| m.twitter_description.clone());
    }
    m.favicon = favicon(dom, base);
    m
}

fn favicon(dom: &Dom, base: &Url) -> Option<String> {
    let mut apple: Option<String> = None;
    for l in dom.find_all(dom.root, "link") {
        let Some(el) = dom.element(l) else { continue };
        let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
        let Some(href) = el.attr("href") else {
            continue;
        };
        let tokens: Vec<&str> = rel.split_ascii_whitespace().collect();
        if tokens.contains(&"icon") {
            if let Some(u) = resolve_http(base, href) {
                return Some(u);
            }
        } else if (tokens.contains(&"apple-touch-icon")
            || tokens.contains(&"apple-touch-icon-precomposed"))
            && apple.is_none()
        {
            apple = resolve_http(base, href);
        }
    }
    apple
}

/// Collects `<a href>` targets: resolved against `base`, restricted to
/// http/https/mailto/tel, deduplicated in document order.
pub fn extract_links(dom: &Dom, base: &Url) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for a in dom.find_all(dom.root, "a") {
        let Some(href) = dom.attr(a, "href") else {
            continue;
        };
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            continue;
        }
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("javascript:") || lower.starts_with("data:") {
            continue;
        }
        let Ok(u) = base.join(href) else { continue };
        if !matches!(u.scheme(), "http" | "https" | "mailto" | "tel") {
            continue;
        }
        let s = u.to_string();
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

/// Text content of the first `<title>` (helper for heuristics).
pub fn title_text(dom: &Dom) -> Option<String> {
    dom.find_first("title")
        .map(|t| collapse_ws(&dom.text_content(t)))
        .and_then(non_empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r##"<!doctype html><html lang="en-GB"><head>
        <title>  Example
           Domain </title>
        <base href="/docs/">
        <meta name="description" content="Desc">
        <meta property="og:title" content="OG Title">
        <meta property="og:image" content="/img/og.png">
        <meta name="twitter:image" content="https://cdn.example.com/t.png">
        <meta property="article:published_time" content="2024-01-02">
        <meta name="keywords" content="a, b">
        <link rel="apple-touch-icon" href="/apple.png">
        <link rel="shortcut icon" href="/favicon.ico">
        </head><body>
        <a href="intro">Intro</a>
        <a href=" https://other.example/x ">Other</a>
        <a href="#top">Top</a>
        <a href="javascript:void(0)">JS</a>
        <a href="data:text/html,hi">Data</a>
        <a href="mailto:me@example.com">Mail</a>
        <a href="ftp://example.com/f">FTP</a>
        <a href="intro">Intro again</a>
        <a href="">Empty</a>
        <svg><title>icon title</title></svg>
        </body></html>"##;

    #[test]
    fn metadata_fields() {
        let dom = Dom::parse(PAGE);
        let page = Url::parse("https://example.com/a/b").unwrap();
        let base = base_url(&dom, &page);
        assert_eq!(base.as_str(), "https://example.com/docs/");
        let m = extract_metadata(&dom, &base);
        assert_eq!(m.title.as_deref(), Some("Example Domain"));
        assert_eq!(m.description.as_deref(), Some("Desc"));
        assert_eq!(m.language.as_deref(), Some("en-GB"));
        assert_eq!(m.og_title.as_deref(), Some("OG Title"));
        assert_eq!(
            m.og_image.as_deref(),
            Some("https://example.com/img/og.png")
        );
        assert_eq!(
            m.twitter_image.as_deref(),
            Some("https://cdn.example.com/t.png")
        );
        assert_eq!(m.published_time.as_deref(), Some("2024-01-02"));
        assert_eq!(m.keywords.as_deref(), Some("a, b"));
        assert_eq!(
            m.favicon.as_deref(),
            Some("https://example.com/favicon.ico")
        );
    }

    #[test]
    fn title_falls_back_to_og() {
        let dom = Dom::parse(
            r#"<html><head><meta property="og:title" content="From OG"><meta property="og:description" content="OG desc"></head></html>"#,
        );
        let base = Url::parse("https://example.com/").unwrap();
        let m = extract_metadata(&dom, &base);
        assert_eq!(m.title.as_deref(), Some("From OG"));
        assert_eq!(m.description.as_deref(), Some("OG desc"));
    }

    #[test]
    fn links_resolved_filtered_deduped() {
        let dom = Dom::parse(PAGE);
        let page = Url::parse("https://example.com/a/b").unwrap();
        let base = base_url(&dom, &page);
        let links = extract_links(&dom, &base);
        assert_eq!(
            links,
            vec![
                "https://example.com/docs/intro".to_string(),
                "https://other.example/x".to_string(),
                "mailto:me@example.com".to_string(),
            ]
        );
    }
}
