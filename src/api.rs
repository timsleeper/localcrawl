//! JSON request parsing shared by the HTTP server and the MCP server.
//! Unknown fields are ignored for forward compatibility.

use crate::crawl::scope::ScopeOptions;
use crate::crawl::{
    CrawlOptions, DEFAULT_CRAWL_CONCURRENCY, DEFAULT_CRAWL_LIMIT, DEFAULT_MAP_LIMIT, MAX_MAP_LIMIT,
    MapOptions, SitemapMode,
};
use crate::error::{Error, Result};
use crate::jobs::DEFAULT_BATCH_CONCURRENCY;
use crate::model::{MAX_TIMEOUT_MS, ScrapeOptions, opt_strings, opt_u64};
use serde_json::{Map, Value};
use std::time::Duration;

pub type Object = Map<String, Value>;

/// The request body as a JSON object.
pub fn as_object(v: &Value) -> Result<&Object> {
    v.as_object()
        .ok_or_else(|| Error::bad_request("request body must be a JSON object"))
}

/// A required, non-empty string field.
pub fn required_string(obj: &Object, key: &str) -> Result<String> {
    match obj.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        Some(Value::String(_)) | None | Some(Value::Null) => Err(Error::bad_request(format!(
            "missing required field '{key}'"
        ))),
        Some(_) => Err(Error::bad_request(format!("'{key}' must be a string"))),
    }
}

fn opt_bool(obj: &Object, key: &str) -> Result<Option<bool>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(Error::bad_request(format!("'{key}' must be a boolean"))),
    }
}

fn opt_string(obj: &Object, key: &str) -> Result<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Error::bad_request(format!("'{key}' must be a string"))),
    }
}

fn sitemap_mode(obj: &Object) -> Result<SitemapMode> {
    match opt_string(obj, "sitemap")? {
        Some(s) => s.parse(),
        None => Ok(SitemapMode::Include),
    }
}

/// `/v2/crawl` / `localcrawl_crawl`. Scrape options come from
/// `scrapeOptions` when present, otherwise from top-level fields.
pub fn parse_crawl_request(obj: &Object) -> Result<(String, CrawlOptions)> {
    let url = required_string(obj, "url")?;
    let scrape = match obj.get("scrapeOptions") {
        Some(Value::Object(so)) => ScrapeOptions::from_json(so)?,
        None | Some(Value::Null) => ScrapeOptions::from_json(obj)?,
        Some(_) => return Err(Error::bad_request("'scrapeOptions' must be an object")),
    };
    let max_depth = match opt_u64(obj, "maxDiscoveryDepth")? {
        Some(d) => Some(d),
        None => opt_u64(obj, "maxDepth")?,
    };
    let opts = CrawlOptions {
        limit: opt_u64(obj, "limit")?
            .map(|l| l as usize)
            .unwrap_or(DEFAULT_CRAWL_LIMIT)
            .max(1),
        max_depth: max_depth.map(|d| d.min(u32::MAX as u64) as u32),
        scope: ScopeOptions {
            entire_domain: opt_bool(obj, "crawlEntireDomain")?.unwrap_or(false),
            allow_subdomains: opt_bool(obj, "allowSubdomains")?.unwrap_or(false),
            allow_external: opt_bool(obj, "allowExternalLinks")?.unwrap_or(false),
            include_paths: opt_strings(obj, "includePaths")?,
            exclude_paths: opt_strings(obj, "excludePaths")?,
        },
        sitemap: sitemap_mode(obj)?,
        ignore_robots: opt_bool(obj, "ignoreRobotsTxt")?.unwrap_or(false),
        concurrency: opt_u64(obj, "maxConcurrency")?
            .map(|c| c as usize)
            .unwrap_or(DEFAULT_CRAWL_CONCURRENCY),
        // Milliseconds, like the CLI `--delay` flag.
        delay: opt_u64(obj, "delay")?
            .filter(|d| *d > 0)
            .map(|d| Duration::from_millis(d.min(MAX_TIMEOUT_MS))),
        scrape,
    };
    Ok((url, opts))
}

/// `/v2/map` / `localcrawl_map`.
pub fn parse_map_request(obj: &Object) -> Result<(String, MapOptions)> {
    let url = required_string(obj, "url")?;
    let mut opts = MapOptions {
        search: opt_string(obj, "search")?,
        limit: opt_u64(obj, "limit")?
            .map(|l| (l as usize).clamp(1, MAX_MAP_LIMIT))
            .unwrap_or(DEFAULT_MAP_LIMIT),
        include_subdomains: opt_bool(obj, "includeSubdomains")?.unwrap_or(true),
        sitemap: sitemap_mode(obj)?,
        ..MapOptions::default()
    };
    if let Some(t) = opt_u64(obj, "timeout")? {
        opts.timeout = Duration::from_millis(t.clamp(1, MAX_TIMEOUT_MS));
    }
    Ok((url, opts))
}

/// `/v2/batch/scrape` / `localcrawl_batch_scrape`.
pub fn parse_batch_request(obj: &Object) -> Result<(Vec<String>, ScrapeOptions, usize)> {
    let urls = match obj.get("urls") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::bad_request("'urls' must be an array of strings"))
            })
            .collect::<Result<Vec<String>>>()?,
        None | Some(Value::Null) => {
            return Err(Error::bad_request("missing required field 'urls'"));
        }
        Some(_) => return Err(Error::bad_request("'urls' must be an array of strings")),
    };
    if urls.is_empty() {
        return Err(Error::bad_request("'urls' must contain at least one URL"));
    }
    let opts = ScrapeOptions::from_json(obj)?;
    let concurrency = opt_u64(obj, "maxConcurrency")?
        .map(|c| c as usize)
        .unwrap_or(DEFAULT_BATCH_CONCURRENCY);
    Ok((urls, opts, concurrency))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Object {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn crawl_request() {
        let (url, o) = parse_crawl_request(&obj(json!({
            "url": "https://docs.example.com", "limit": 0, "maxDepth": 2,
            "includePaths": ["^/docs/"], "crawlEntireDomain": true, "sitemap": "skip",
            "maxConcurrency": 3, "delay": 0,
            "scrapeOptions": {"formats": ["markdown", "links"], "onlyMainContent": false},
            "future": {"x": 1}
        })))
        .unwrap();
        assert_eq!(url, "https://docs.example.com");
        assert_eq!(o.limit, 1);
        assert_eq!(o.max_depth, Some(2));
        assert!(o.scope.entire_domain);
        assert_eq!(o.sitemap, SitemapMode::Skip);
        assert_eq!(o.concurrency, 3);
        assert_eq!(o.delay, None);
        assert!(o.scrape.formats.links && !o.scrape.only_main_content);
        let (_, o) = parse_crawl_request(&obj(json!({
            "url": "x", "maxDiscoveryDepth": 1, "maxDepth": 5, "onlyMainContent": false
        })))
        .unwrap();
        assert_eq!(o.max_depth, Some(1));
        assert!(!o.scrape.only_main_content);
        assert!(parse_crawl_request(&obj(json!({"limit": 1}))).is_err());
        assert!(parse_crawl_request(&obj(json!({"url": "x", "sitemap": "bogus"}))).is_err());
    }

    #[test]
    fn map_and_batch_requests() {
        let (_, m) = parse_map_request(&obj(json!({"url": "x", "limit": 999999}))).unwrap();
        assert_eq!(m.limit, MAX_MAP_LIMIT);
        assert!(m.include_subdomains);
        let (urls, o, c) = parse_batch_request(&obj(json!({
            "urls": ["a", "b"], "formats": ["html"], "maxConcurrency": 500
        })))
        .unwrap();
        assert_eq!(urls.len(), 2);
        assert!(o.formats.html && !o.formats.markdown);
        assert_eq!(c, 500);
        assert!(parse_batch_request(&obj(json!({"urls": []}))).is_err());
        assert!(parse_batch_request(&obj(json!({}))).is_err());
        assert!(parse_batch_request(&obj(json!({"urls": [1]}))).is_err());
    }
}
