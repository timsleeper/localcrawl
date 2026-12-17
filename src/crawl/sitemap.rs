//! Sitemap discovery and parsing: sitemap indexes, URL sets and
//! gzip-compressed sitemaps, fetched through the guarded fetcher.

use super::scope::canonical_key;
use crate::fetch::{FetchOptions, Fetcher};
use flate2::read::GzDecoder;
use regex::Regex;
use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::sync::LazyLock;
use std::time::Duration;
use url::Url;

pub const MAX_SITEMAP_FILES: usize = 50;
pub const SITEMAP_TIMEOUT: Duration = Duration::from_secs(15);
/// The sitemap protocol caps uncompressed files at 50 MB.
pub const MAX_SITEMAP_BYTES: usize = 50 * 1024 * 1024;

static LOC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:([a-z0-9_.-]+):)?loc\b[^>]*>(.*?)</(?:[a-z0-9_.-]+:)?loc\s*>")
        .expect("valid loc regex")
});
static XMLNS_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)xmlns:([a-z0-9_.-]+)\s*=\s*["']([^"']*)["']"#).expect("valid xmlns regex")
});
/// The sitemap protocol namespace (and Google's pre-standard one). Extension
/// namespaces such as `sitemap-image/1.1` deliberately do not match.
static SITEMAP_NS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://www\.(?:sitemaps\.org|google\.com)/schemas/sitemap/[0-9.]+/?$")
        .expect("valid namespace regex")
});
static LASTMOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<(?:([a-z0-9_.-]+):)?lastmod\b[^>]*>(.*?)</(?:[a-z0-9_.-]+:)?lastmod\s*>")
        .expect("valid lastmod regex")
});
static URL_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</(?:[a-z0-9_.-]+:)?url\s*>").expect("valid url end regex"));
static INDEX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:[a-z0-9_-]+:)?sitemapindex\b").expect("valid sitemapindex regex")
});

/// One page entry of a `<urlset>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapEntry {
    pub loc: String,
    /// The entry's `<lastmod>`, as written.
    pub lastmod: Option<String>,
}

/// Kind of a parsed sitemap file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SitemapContent {
    /// `<sitemapindex>`: child sitemap URLs.
    Index(Vec<String>),
    /// `<urlset>` (or anything else with `<loc>` entries): page entries.
    UrlSet(Vec<SitemapEntry>),
}

fn unescape_xml(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix("<![CDATA[")
        .and_then(|r| r.strip_suffix("]]>"))
        .map(str::to_string)
        .unwrap_or_else(|| decode_entities(s));
    s.trim().to_string()
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 1..];
        let Some(end) = after.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parses sitemap XML.
///
/// Only `<loc>` elements of the sitemap namespace are page URLs: unprefixed
/// ones, or ones whose prefix is bound to the sitemap namespace. Extension
/// elements such as `<image:loc>` (image sitemaps) are ignored. A page's
/// `<lastmod>` is the first one after its `<loc>`, within its `<url>`.
pub fn parse_sitemap(xml: &str) -> SitemapContent {
    let sitemap_prefixes: HashSet<String> = XMLNS_PREFIX_RE
        .captures_iter(xml)
        .filter(|c| SITEMAP_NS_RE.is_match(c[2].trim()))
        .map(|c| c[1].to_ascii_lowercase())
        .collect();
    let in_sitemap_ns = |prefix: Option<regex::Match<'_>>| {
        prefix.is_none_or(|p| sitemap_prefixes.contains(&p.as_str().to_ascii_lowercase()))
    };
    // (loc, start of the element, end of the element)
    let locs: Vec<(String, usize, usize)> = LOC_RE
        .captures_iter(xml)
        .filter(|c| in_sitemap_ns(c.get(1)))
        .map(|c| {
            let m = c.get(0).expect("whole match");
            (unescape_xml(&c[2]), m.start(), m.end())
        })
        .collect();
    if INDEX_RE.is_match(xml) {
        return SitemapContent::Index(
            locs.into_iter()
                .map(|(loc, _, _)| loc)
                .filter(|s| !s.is_empty())
                .collect(),
        );
    }
    let entries = locs
        .iter()
        .enumerate()
        .filter(|(_, (loc, _, _))| !loc.is_empty())
        .map(|(i, (loc, _, end))| {
            let next = locs.get(i + 1).map_or(xml.len(), |(_, start, _)| *start);
            let mut rest = &xml[*end..next];
            if let Some(m) = URL_END_RE.find(rest) {
                rest = &rest[..m.start()];
            }
            let lastmod = LASTMOD_RE
                .captures_iter(rest)
                .find(|c| in_sitemap_ns(c.get(1)))
                .map(|c| unescape_xml(&c[2]))
                .filter(|s| !s.is_empty());
            SitemapEntry {
                loc: loc.clone(),
                lastmod,
            }
        })
        .collect();
    SitemapContent::UrlSet(entries)
}

/// Gunzips when the payload has the gzip magic; caps the output size.
pub fn maybe_gunzip(body: &[u8]) -> Option<Vec<u8>> {
    if body.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        let mut decoder = GzDecoder::new(body).take(MAX_SITEMAP_BYTES as u64 + 1);
        decoder.read_to_end(&mut out).ok()?;
        if out.len() > MAX_SITEMAP_BYTES {
            return None;
        }
        Some(out)
    } else {
        Some(body.to_vec())
    }
}

/// Breadth-first sitemap discovery starting from `seeds`. Returns up to
/// `cap` deduplicated page URLs for which `keep` returns true, each with its
/// `<lastmod>`.
pub async fn discover(
    fetcher: &Fetcher,
    seeds: Vec<Url>,
    cap: usize,
    keep: impl Fn(&Url) -> bool,
) -> Vec<(Url, Option<String>)> {
    let mut queue: VecDeque<Url> = VecDeque::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    for s in seeds {
        if seen_files.insert(canonical_key(&s)) {
            queue.push_back(s);
        }
    }
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut urls = Vec::new();
    let mut fetched = 0usize;
    let opts = FetchOptions {
        timeout: SITEMAP_TIMEOUT,
        max_bytes: MAX_SITEMAP_BYTES,
        ..FetchOptions::default()
    };
    while let Some(file) = queue.pop_front() {
        if fetched >= MAX_SITEMAP_FILES || urls.len() >= cap {
            break;
        }
        fetched += 1;
        let Ok(resp) = fetcher.fetch(&file, &opts).await else {
            continue;
        };
        if !(200..300).contains(&resp.status) {
            continue;
        }
        let Some(bytes) = maybe_gunzip(&resp.body) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        match parse_sitemap(&text) {
            SitemapContent::Index(children) => {
                for child in children {
                    if let Ok(u) = resp.url.join(&child)
                        && matches!(u.scheme(), "http" | "https")
                        && seen_files.insert(canonical_key(&u))
                    {
                        queue.push_back(u);
                    }
                }
            }
            SitemapContent::UrlSet(entries) => {
                for entry in entries {
                    if urls.len() >= cap {
                        break;
                    }
                    if let Ok(u) = resp.url.join(&entry.loc)
                        && matches!(u.scheme(), "http" | "https")
                        && keep(&u)
                        && seen_urls.insert(canonical_key(&u))
                    {
                        urls.push((u, entry.lastmod));
                    }
                }
            }
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    /// The page URLs of a `<urlset>`.
    fn urlset_locs(content: SitemapContent) -> Vec<String> {
        match content {
            SitemapContent::UrlSet(entries) => entries.into_iter().map(|e| e.loc).collect(),
            SitemapContent::Index(_) => panic!("expected a URL set"),
        }
    }

    #[test]
    fn parses_urlset_and_index() {
        let urlset = r#"<?xml version="1.0"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc> https://example.com/a?x=1&amp;y=2 </loc><lastmod>2024-01-01</lastmod></url>
  <url><loc><![CDATA[https://example.com/b]]></loc></url>
  <url><LOC>https://example.com/c</LOC></url>
</urlset>"#;
        assert_eq!(
            urlset_locs(parse_sitemap(urlset)),
            [
                "https://example.com/a?x=1&y=2",
                "https://example.com/b",
                "https://example.com/c"
            ]
        );
        let index = r#"<sm:sitemapindex xmlns:sm="http://www.sitemaps.org/schemas/sitemap/0.9">
<sm:sitemap><sm:loc>https://example.com/s1.xml</sm:loc></sm:sitemap>
<sm:sitemap><sm:loc>https://example.com/s2.xml.gz</sm:loc></sm:sitemap>
</sm:sitemapindex>"#;
        assert_eq!(
            parse_sitemap(index),
            SitemapContent::Index(vec![
                "https://example.com/s1.xml".into(),
                "https://example.com/s2.xml.gz".into()
            ])
        );
    }

    #[test]
    fn extension_locs_are_not_page_urls() {
        let images = r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"
        xmlns:image="http://www.google.com/schemas/sitemap-image/1.1"
        xmlns:video="http://www.google.com/schemas/sitemap-video/1.1">
  <url><loc>https://example.com/post</loc>
    <image:image><image:loc>https://example.com/uploads/a.jpg</image:loc></image:image>
    <video:video><video:content_loc>https://example.com/v.mp4</video:content_loc></video:video>
  </url>
</urlset>"#;
        assert_eq!(
            urlset_locs(parse_sitemap(images)),
            ["https://example.com/post"]
        );
        // A prefix only counts when it is bound to the sitemap namespace.
        let unbound = r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:x="urn:other">
<url><x:loc>https://example.com/no</x:loc><loc>https://example.com/yes</loc></url></urlset>"#;
        assert_eq!(
            urlset_locs(parse_sitemap(unbound)),
            ["https://example.com/yes"]
        );
    }

    #[test]
    fn lastmod_belongs_to_its_url() {
        let xml = r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:sm="http://www.sitemaps.org/schemas/sitemap/0.9">
  <url><loc>https://example.com/a</loc><lastmod> 2026-01-02T03:04:05+00:00 </lastmod></url>
  <url><loc>https://example.com/b</loc></url>
  <url><loc>https://example.com/c</loc><changefreq>daily</changefreq><LastMod>2025-12-31</LastMod></url>
  <sm:url><sm:loc>https://example.com/d</sm:loc><sm:lastmod><![CDATA[2024-05-06]]></sm:lastmod></sm:url>
  <url><loc>https://example.com/e</loc><lastmod></lastmod></url>
</urlset>"#;
        let SitemapContent::UrlSet(entries) = parse_sitemap(xml) else {
            panic!("expected a URL set");
        };
        let got: Vec<(&str, Option<&str>)> = entries
            .iter()
            .map(|e| (e.loc.as_str(), e.lastmod.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("https://example.com/a", Some("2026-01-02T03:04:05+00:00")),
                ("https://example.com/b", None),
                ("https://example.com/c", Some("2025-12-31")),
                ("https://example.com/d", Some("2024-05-06")),
                ("https://example.com/e", None),
            ]
        );
    }

    #[test]
    fn entities() {
        assert_eq!(
            decode_entities("a&amp;b&#38;c&#x26;d&bogus;e & f"),
            "a&b&c&d&bogus;e & f"
        );
    }

    #[test]
    fn gzip_roundtrip_and_plain_passthrough() {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(b"<urlset></urlset>").unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(maybe_gunzip(&gz).unwrap(), b"<urlset></urlset>");
        assert_eq!(maybe_gunzip(b"<urlset/>").unwrap(), b"<urlset/>");
        assert!(maybe_gunzip(&[0x1f, 0x8b, 0, 1, 2]).is_none());
    }
}
