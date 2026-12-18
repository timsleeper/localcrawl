//! Scrape request options and response documents (`/v2/scrape`).

use crate::error::{Error, Result};
use crate::html::PageMetadata;
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use url::Url;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const MAX_WAIT_FOR_MS: u64 = 30_000;
/// Upper bound for caller-supplied timeouts (10 minutes).
pub const MAX_TIMEOUT_MS: u64 = 600_000;

/// Which output formats were requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Formats {
    pub markdown: bool,
    pub html: bool,
    pub raw_html: bool,
    pub links: bool,
    pub screenshot: bool,
}

impl Formats {
    pub fn markdown_only() -> Self {
        Formats {
            markdown: true,
            ..Formats::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        !(self.markdown || self.html || self.raw_html || self.links || self.screenshot)
    }

    /// Whether anything besides a screenshot was requested.
    pub fn has_non_screenshot(&self) -> bool {
        self.markdown || self.html || self.raw_html || self.links
    }

    /// Adds one named format; returns false when the name is unknown.
    pub fn add(&mut self, name: &str) -> bool {
        match name.trim() {
            "markdown" => self.markdown = true,
            "html" => self.html = true,
            "rawHtml" | "raw_html" | "rawhtml" => self.raw_html = true,
            "links" => self.links = true,
            "screenshot" | "screenshot@fullPage" => self.screenshot = true,
            _ => return false,
        }
        true
    }

    /// Parses a JSON `formats` array (strings or `{ "type": ... }` objects).
    /// Unknown names are returned for the warning; when no recognized format
    /// remains (missing, empty or only unknown names) markdown is used.
    pub fn from_json(value: Option<&Value>) -> Result<(Formats, Vec<String>)> {
        let mut f = Formats::default();
        let mut unknown = Vec::new();
        match value {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let name = match item {
                        Value::String(s) => s.as_str(),
                        Value::Object(o) => match o.get("type").and_then(Value::as_str) {
                            Some(t) => t,
                            None => {
                                return Err(Error::bad_request(
                                    "each format object needs a string \"type\"",
                                ));
                            }
                        },
                        _ => {
                            return Err(Error::bad_request(
                                "formats must be strings or {\"type\": ...} objects",
                            ));
                        }
                    };
                    if !f.add(name) && !unknown.iter().any(|u| u == name) {
                        unknown.push(name.to_string());
                    }
                }
            }
            Some(_) => return Err(Error::bad_request("formats must be an array")),
        }
        if f.is_empty() {
            f.markdown = true;
        }
        Ok((f, unknown))
    }

    /// Parses a CLI comma-separated list.
    pub fn from_csv(list: &str) -> (Formats, Vec<String>) {
        let mut f = Formats::default();
        let mut unknown = Vec::new();
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if !f.add(name) && !unknown.iter().any(|u| u == name) {
                unknown.push(name.to_string());
            }
        }
        if f.is_empty() {
            f.markdown = true;
        }
        (f, unknown)
    }
}

/// Warning text for ignored format names.
pub fn unknown_formats_warning(unknown: &[String]) -> Option<String> {
    if unknown.is_empty() {
        None
    } else {
        Some(format!(
            "Ignored unsupported formats: {}.",
            unknown.join(", ")
        ))
    }
}

/// Options of a single scrape.
#[derive(Debug, Clone)]
pub struct ScrapeOptions {
    pub formats: Formats,
    pub only_main_content: bool,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    /// Render Markdown links as their text (CLI `--plain-links`).
    pub plain_links: bool,
    /// Redirects followed; 0 returns a redirect as the page.
    pub max_redirects: usize,
    /// When set, redirect targets must be allowed by their robots.txt.
    pub robots: Option<std::sync::Arc<crate::crawl::robots::RobotsGuard>>,
    pub timeout: Duration,
    pub headers: Vec<(String, String)>,
    pub wait_for: Duration,
    /// Warnings produced while parsing the options (e.g. unknown formats).
    pub warnings: Vec<String>,
}

impl Default for ScrapeOptions {
    fn default() -> Self {
        ScrapeOptions {
            formats: Formats::markdown_only(),
            only_main_content: true,
            include_tags: Vec::new(),
            exclude_tags: Vec::new(),
            plain_links: false,
            max_redirects: crate::fetch::MAX_REDIRECTS,
            robots: None,
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
            headers: Vec::new(),
            wait_for: Duration::ZERO,
            warnings: Vec::new(),
        }
    }
}

fn opt_bool(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(Error::bad_request(format!("{key} must be a boolean"))),
    }
}

/// Reads an optional non-negative integer field (floats are truncated).
pub fn opt_u64(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Option<u64>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            if let Some(u) = n.as_u64() {
                Ok(Some(u))
            } else if let Some(f) = n.as_f64().filter(|f| *f >= 0.0 && f.is_finite()) {
                Ok(Some(f as u64))
            } else {
                Err(Error::bad_request(format!(
                    "{key} must be a non-negative number"
                )))
            }
        }
        Some(_) => Err(Error::bad_request(format!("{key} must be a number"))),
    }
}

/// Reads an optional array of strings.
pub fn opt_strings(obj: &serde_json::Map<String, Value>, key: &str) -> Result<Vec<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::bad_request(format!("{key} must be an array of strings")))
            })
            .collect(),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(_) => Err(Error::bad_request(format!(
            "{key} must be an array of strings"
        ))),
    }
}

impl ScrapeOptions {
    /// Parses scrape options from a JSON object (`/v2/scrape`, batch and
    /// crawl `scrapeOptions`, MCP arguments). Unknown fields are ignored.
    pub fn from_json(obj: &serde_json::Map<String, Value>) -> Result<ScrapeOptions> {
        let mut o = ScrapeOptions::default();
        let (formats, unknown) = Formats::from_json(obj.get("formats"))?;
        o.formats = formats;
        o.warnings.extend(unknown_formats_warning(&unknown));
        if let Some(b) = opt_bool(obj, "onlyMainContent")? {
            o.only_main_content = b;
        }
        o.include_tags = opt_strings(obj, "includeTags")?;
        o.exclude_tags = opt_strings(obj, "excludeTags")?;
        if let Some(t) = opt_u64(obj, "timeout")? {
            o.timeout = Duration::from_millis(t.clamp(1, MAX_TIMEOUT_MS));
        }
        if let Some(w) = opt_u64(obj, "waitFor")? {
            o.wait_for = Duration::from_millis(w.min(MAX_WAIT_FOR_MS));
        }
        match obj.get("headers") {
            None | Some(Value::Null) => {}
            Some(Value::Object(h)) => {
                for (k, v) in h {
                    let v = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => {
                            return Err(Error::bad_request("headers must be a map of strings"));
                        }
                    };
                    o.headers.push((k.clone(), v));
                }
            }
            Some(_) => return Err(Error::bad_request("headers must be an object")),
        }
        Ok(o)
    }
}

/// Parses a `Name: Value` header string (CLI `-H`).
pub fn parse_header_arg(raw: &str) -> Option<(String, String)> {
    let (k, v) = raw.split_once(':')?;
    let k = k.trim();
    if k.is_empty() || k.contains(char::is_whitespace) {
        return None;
    }
    Some((k.to_string(), v.trim().to_string()))
}

/// URL normalization: trim, default to `https://`, parse.
pub fn normalize_url(input: &str) -> Result<Url> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Error::bad_request("url must not be empty"));
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    Url::parse(&candidate).map_err(|e| Error::bad_request(format!("invalid URL '{trimmed}': {e}")))
}

/// Which engine produced a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum EngineKind {
    #[serde(rename = "local-fetch")]
    Fetch,
    #[serde(rename = "local-browser")]
    Browser,
    #[serde(rename = "local-pdf")]
    Pdf,
    #[serde(rename = "local-document")]
    Document,
}

/// `data.metadata`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(flatten)]
    pub page: PageMetadata,
    #[serde(rename = "sourceURL")]
    pub source_url: String,
    pub url: String,
    pub status_code: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_pages: Option<usize>,
    /// The `Retry-After` header of the response, as sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<String>,
    /// The `x-amzn-waf-action` header of the response (`challenge` or
    /// `captcha`), as sent: an AWS WAF challenge, not the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waf_action: Option<String>,
    /// For a redirect returned as the page (`--max-redirects 0`): its
    /// `Location`, resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// The `<lastmod>` a sitemap gives for this page (crawls only), as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sitemap_lastmod: Option<String>,
    pub engine: EngineKind,
    pub credits_used: u32,
}

/// One scraped page (`data`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub metadata: Metadata,
}

impl Document {
    /// `{ "success": true, "data": ... }`
    pub fn envelope(&self) -> Value {
        serde_json::json!({ "success": true, "data": self })
    }
}

/// Joins warnings with a space; `None` when there are none.
pub fn join_warnings(warnings: &[String]) -> Option<String> {
    let parts: Vec<&str> = warnings
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_strings_objects_dedupe_and_unknown() {
        let v = json!(["markdown", {"type": "links"}, "raw_html", "rawHtml", "json", "summary", "json", "screenshot@fullPage"]);
        let (f, unknown) = Formats::from_json(Some(&v)).unwrap();
        assert!(f.markdown && f.links && f.raw_html && f.screenshot && !f.html);
        assert_eq!(unknown, vec!["json", "summary"]);
        let (f, unknown) = Formats::from_json(Some(&json!([]))).unwrap();
        assert_eq!(f, Formats::markdown_only());
        assert!(unknown.is_empty());
        let (f, _) = Formats::from_json(None).unwrap();
        assert_eq!(f, Formats::markdown_only());
        // Only unknown formats: they are reported, and markdown is used.
        let (f, unknown) = Formats::from_json(Some(&json!(["json"]))).unwrap();
        assert_eq!(f, Formats::markdown_only());
        assert_eq!(unknown, vec!["json"]);
        assert!(Formats::from_json(Some(&json!("markdown"))).is_err());
        assert!(Formats::from_json(Some(&json!([1]))).is_err());
    }

    #[test]
    fn csv_formats() {
        let (f, u) = Formats::from_csv("markdown, links,html,bogus");
        assert!(f.markdown && f.links && f.html);
        assert_eq!(u, vec!["bogus"]);
        let (f, _) = Formats::from_csv("");
        assert_eq!(f, Formats::markdown_only());
    }

    #[test]
    fn options_from_json() {
        let v = json!({
            "url": "x", "formats": ["markdown", "json"], "onlyMainContent": false,
            "includeTags": ["article"], "excludeTags": [".ads"], "timeout": 5000,
            "headers": {"Accept-Language": "de"}, "waitFor": 99999, "unknownField": 1
        });
        let o = ScrapeOptions::from_json(v.as_object().unwrap()).unwrap();
        assert!(!o.only_main_content);
        assert_eq!(o.include_tags, vec!["article"]);
        assert_eq!(o.exclude_tags, vec![".ads"]);
        assert_eq!(o.timeout, Duration::from_millis(5000));
        assert_eq!(o.wait_for, Duration::from_millis(30_000));
        assert_eq!(o.headers, vec![("Accept-Language".into(), "de".into())]);
        assert_eq!(o.warnings, vec!["Ignored unsupported formats: json."]);
        assert!(ScrapeOptions::from_json(json!({"timeout": "x"}).as_object().unwrap()).is_err());
        assert!(
            ScrapeOptions::from_json(json!({"onlyMainContent": 1}).as_object().unwrap()).is_err()
        );
    }

    #[test]
    fn url_normalization() {
        assert_eq!(
            normalize_url("  example.com/a ").unwrap().as_str(),
            "https://example.com/a"
        );
        assert_eq!(
            normalize_url("http://x.test").unwrap().as_str(),
            "http://x.test/"
        );
        assert!(normalize_url("").is_err());
        assert!(normalize_url("http://exa mple.com").is_err());
    }

    #[test]
    fn header_args() {
        assert_eq!(
            parse_header_arg("Accept-Language: de-DE"),
            Some(("Accept-Language".into(), "de-DE".into()))
        );
        assert_eq!(
            parse_header_arg("X-Empty:"),
            Some(("X-Empty".into(), String::new()))
        );
        assert_eq!(parse_header_arg("nocolon"), None);
        assert_eq!(parse_header_arg(": v"), None);
    }

    #[test]
    fn document_serialization_shape() {
        let doc = Document {
            markdown: Some("# Hi".into()),
            html: None,
            raw_html: None,
            links: Some(vec![]),
            screenshot: None,
            warning: None,
            metadata: Metadata {
                page: PageMetadata {
                    title: Some("Hi".into()),
                    ..PageMetadata::default()
                },
                source_url: "https://a.test".into(),
                url: "https://a.test/".into(),
                status_code: 200,
                content_type: Some("text/html".into()),
                num_pages: None,
                retry_after: None,
                waf_action: None,
                location: None,
                sitemap_lastmod: None,
                engine: EngineKind::Fetch,
                credits_used: 0,
            },
        };
        let v = doc.envelope();
        assert_eq!(v["success"], true);
        let data = &v["data"];
        assert_eq!(data["markdown"], "# Hi");
        assert!(data.get("html").is_none());
        assert!(data.get("warning").is_none());
        assert_eq!(data["links"], json!([]));
        let m = &data["metadata"];
        assert_eq!(m["title"], "Hi");
        assert_eq!(m["sourceURL"], "https://a.test");
        assert_eq!(m["statusCode"], 200);
        assert_eq!(m["engine"], "local-fetch");
        assert_eq!(m["creditsUsed"], 0);
        assert!(m.get("numPages").is_none());
        assert!(m.get("description").is_none());
    }

    #[test]
    fn warnings_join() {
        assert_eq!(join_warnings(&[]), None);
        assert_eq!(
            join_warnings(&["a.".into(), " ".into(), "b.".into()]),
            Some("a. b.".into())
        );
    }
}
