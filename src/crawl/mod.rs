//! Crawl & map engine.

pub mod export;
pub mod robots;
pub mod scope;
pub mod sitemap;

use crate::engine::Engine;
use crate::error::{Error, ErrorCode, Result};
use crate::model::{Document, ScrapeOptions, normalize_url};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use robots::{RobotsGuard, RobotsInfo, RobotsRules, load_robots};
use scope::{Scope, ScopeOptions, SiteMatcher, canonical_key};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

pub const DEFAULT_CRAWL_LIMIT: usize = 100;
pub const DEFAULT_CRAWL_CONCURRENCY: usize = 8;
pub const MAX_CRAWL_CONCURRENCY: usize = 64;
pub const DEFAULT_MAP_LIMIT: usize = 5_000;
pub const MAX_MAP_LIMIT: usize = 100_000;

/// How sitemaps are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SitemapMode {
    #[default]
    Include,
    Skip,
    Only,
}

impl FromStr for SitemapMode {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "include" => Ok(SitemapMode::Include),
            "skip" => Ok(SitemapMode::Skip),
            "only" => Ok(SitemapMode::Only),
            other => Err(Error::bad_request(format!(
                "invalid sitemap mode '{other}' (expected include, skip or only)"
            ))),
        }
    }
}

/// Crawl options.
#[derive(Debug, Clone)]
pub struct CrawlOptions {
    pub limit: usize,
    pub max_depth: Option<u32>,
    pub scope: ScopeOptions,
    pub sitemap: SitemapMode,
    pub ignore_robots: bool,
    pub concurrency: usize,
    pub delay: Option<Duration>,
    pub scrape: ScrapeOptions,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        CrawlOptions {
            limit: DEFAULT_CRAWL_LIMIT,
            max_depth: None,
            scope: ScopeOptions::default(),
            sitemap: SitemapMode::Include,
            ignore_robots: false,
            concurrency: DEFAULT_CRAWL_CONCURRENCY,
            delay: None,
            scrape: ScrapeOptions::default(),
        }
    }
}

/// One failed page.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CrawlError {
    pub url: String,
    pub code: String,
    pub error: String,
}

impl CrawlError {
    pub fn new(url: &str, e: &Error) -> Self {
        CrawlError {
            url: url.to_string(),
            code: e.code.as_str().to_string(),
            error: e.message.clone(),
        }
    }
}

/// Why a crawl stopped before its queue ran out.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    /// The site answered `429 Too Many Requests`.
    RateLimited,
    /// AWS WAF answered with a challenge or a CAPTCHA (`x-amzn-waf-action`).
    WafChallenge,
    /// [`FORBIDDEN_IN_A_ROW`] responses in a row answered `403 Forbidden`.
    Forbidden,
}

/// This many `403 Forbidden` responses in a row, counted in the order they
/// complete, stop a crawl.
pub const FORBIDDEN_IN_A_ROW: usize = 3;

/// The response that stopped a crawl. It is not returned as a page or an
/// error.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CrawlStop {
    /// The URL that answered (after redirects).
    pub url: String,
    pub status_code: u16,
    pub reason: StopReason,
    /// The response's `Retry-After` header, as sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<String>,
}

/// Streaming crawl progress.
#[derive(Debug)]
pub enum CrawlEvent<'a> {
    Page(&'a Document),
    Error(&'a CrawlError),
    RobotsBlocked(&'a str),
    /// The site blocked the crawler; no new request will be made.
    Stopped(&'a CrawlStop),
    /// Pages scraped + in flight + queued (capped at the limit).
    Total(usize),
}

/// Final crawl result.
#[derive(Debug, Clone, Default)]
pub struct CrawlResult {
    pub pages: Vec<Document>,
    pub errors: Vec<CrawlError>,
    pub robots_blocked: Vec<String>,
    /// The limit was reached while URLs were still queued.
    pub truncated: bool,
    /// URLs queued but never fetched. Links on those pages were never
    /// seen, so the site may have more.
    pub not_fetched: usize,
    /// Set when the crawl stopped early because the site blocked it.
    pub stopped: Option<CrawlStop>,
    pub elapsed: Duration,
}

/// Seed checks shared by crawl and map: normalization and policy pre-flight.
pub fn prepare_seed(engine: &Engine, input: &str) -> Result<Url> {
    let url = normalize_url(input)?;
    engine.policy().check_url(&url)?;
    Ok(url)
}

fn origin_of(url: &Url) -> Url {
    let mut o = url.clone();
    o.set_path("/");
    o.set_query(None);
    o.set_fragment(None);
    o
}

/// Runs a BFS crawl. Pages and errors are streamed through `on_event` as
/// they complete.
pub async fn crawl(
    engine: &Engine,
    seed_input: &str,
    opts: &CrawlOptions,
    mut on_event: impl FnMut(CrawlEvent<'_>),
) -> Result<CrawlResult> {
    let started_at = Instant::now();
    let seed = prepare_seed(engine, seed_input)?;
    let scope = Scope::new(&seed, &opts.scope)?;
    let limit = opts.limit.max(1);

    let robots_token = engine.robots_token();
    let robots = if opts.ignore_robots {
        RobotsInfo {
            rules: RobotsRules::allow_all(),
            sitemaps: Vec::new(),
        }
    } else {
        load_robots(engine.fetcher(), &origin_of(&seed), &robots_token).await
    };
    let crawl_delay = robots
        .rules
        .crawl_delay
        .filter(|d| *d > 0.0)
        .map(Duration::from_secs_f64);
    let delay = match (opts.delay.filter(|d| !d.is_zero()), crawl_delay) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let concurrency = if delay.is_some() {
        1
    } else {
        opts.concurrency.clamp(1, MAX_CRAWL_CONCURRENCY)
    };

    // Rules of other origins (reachable with `allowSubdomains`,
    // `allowExternalLinks` or a redirect) are loaded lazily, once per
    // origin. The guard also checks every redirect hop before it is
    // requested.
    let seed_origin = seed.origin().ascii_serialization();
    let robots_guard = (!opts.ignore_robots).then(|| {
        let guard = RobotsGuard::new(engine.fetcher().clone(), &robots_token);
        guard.preload(&seed, robots.rules.clone());
        Arc::new(guard)
    });
    let scrape_opts = ScrapeOptions {
        robots: robots_guard.clone(),
        ..opts.scrape.clone()
    };

    let mut result = CrawlResult::default();
    let mut visited: HashSet<String> = HashSet::new();
    // Canonical final URLs of the pages returned so far: a link that
    // redirects to an already returned page is not returned again.
    let mut returned: HashSet<String> = HashSet::new();
    let mut frontier: VecDeque<(Url, u32)> = VecDeque::new();
    // Sitemap `<lastmod>` by canonical URL.
    let mut lastmods: HashMap<String, String> = HashMap::new();

    // Enqueue helper: canonical dedupe + robots check.
    let enqueue = |url: Url,
                   depth: u32,
                   visited: &mut HashSet<String>,
                   frontier: &mut VecDeque<(Url, u32)>,
                   result: &mut CrawlResult,
                   on_event: &mut dyn FnMut(CrawlEvent<'_>)| {
        // Dedupe on the canonical form but fetch the URL as linked (minus
        // its fragment): `/docs/` and `/docs` may be served differently.
        let mut url = url;
        url.set_fragment(None);
        if !visited.insert(canonical_key(&url)) {
            return;
        }
        // Other origins are checked against their own robots.txt when
        // their task starts.
        if url.origin().ascii_serialization() == seed_origin && !robots.rules.allowed(&url) {
            let s = url.to_string();
            on_event(CrawlEvent::RobotsBlocked(&s));
            result.robots_blocked.push(s);
            return;
        }
        frontier.push_back((url, depth));
    };

    if opts.sitemap != SitemapMode::Only {
        enqueue(
            seed.clone(),
            0,
            &mut visited,
            &mut frontier,
            &mut result,
            &mut on_event,
        );
    }
    if opts.sitemap != SitemapMode::Skip {
        let mut seeds = robots.sitemaps.clone();
        if let Ok(default) = origin_of(&seed).join("/sitemap.xml") {
            seeds.push(default);
        }
        let found = sitemap::discover(engine.fetcher(), seeds, limit.saturating_mul(4), |u| {
            scope.allows(u)
        })
        .await;
        for (u, lastmod) in found {
            if let Some(m) = lastmod {
                lastmods.entry(canonical_key(&u)).or_insert(m);
            }
            enqueue(
                u,
                1,
                &mut visited,
                &mut frontier,
                &mut result,
                &mut on_event,
            );
        }
    }

    let follow_links = opts.sitemap != SitemapMode::Only;
    let mut in_flight = FuturesUnordered::new();
    let mut started = 0usize;
    let mut launched_any = false;
    let mut last_total = usize::MAX;
    // 403 responses in a row, in completion order.
    let mut forbidden_run = 0usize;

    loop {
        while result.stopped.is_none() && in_flight.len() < concurrency && started < limit {
            let Some((url, depth)) = frontier.pop_front() else {
                break;
            };
            if let Some(d) = delay
                && launched_any
            {
                tokio::time::sleep(d).await;
            }
            launched_any = true;
            started += 1;
            let scrape_opts = &scrape_opts;
            // Seed-origin URLs were checked when queued.
            let foreign_guard = robots_guard
                .as_deref()
                .filter(|_| url.origin().ascii_serialization() != seed_origin);
            in_flight.push(async move {
                if let Some(guard) = foreign_guard
                    && !guard.allowed(&url).await
                {
                    return (url, depth, None);
                }
                let r = engine.scrape_url(&url, scrape_opts, true).await;
                (url, depth, Some(r))
            });
        }
        let total = (result.pages.len() + in_flight.len() + frontier.len()).min(limit);
        if total != last_total {
            last_total = total;
            on_event(CrawlEvent::Total(total));
        }
        let Some((url, depth, outcome)) = in_flight.next().await else {
            break;
        };
        match outcome {
            None => {
                // Blocked by its own origin's robots.txt: not counted.
                started -= 1;
                let s = url.to_string();
                on_event(CrawlEvent::RobotsBlocked(&s));
                result.robots_blocked.push(s);
            }
            Some(Ok(mut outcome)) => {
                let status = outcome.document.metadata.status_code;
                let waf = outcome.document.metadata.waf_action.is_some();
                let final_url = Url::parse(&outcome.document.metadata.url).ok();
                // Only the crawled site can stop the crawl: an external
                // link that turns bots away is an error like any other.
                let on_site = final_url.as_ref().is_none_or(|u| scope.is_site(u));
                if on_site {
                    forbidden_run = if status == 403 { forbidden_run + 1 } else { 0 };
                }
                let stop_reason = if !on_site || result.stopped.is_some() {
                    None
                } else if status == 429 {
                    Some(StopReason::RateLimited)
                } else if waf {
                    Some(StopReason::WafChallenge)
                } else if forbidden_run >= FORBIDDEN_IN_A_ROW {
                    Some(StopReason::Forbidden)
                } else {
                    None
                };
                if let Some(reason) = stop_reason {
                    // The site is blocking the crawler: start nothing new,
                    // let requests already in flight finish. The response is
                    // neither a page nor an error.
                    started -= 1;
                    let meta = outcome.document.metadata;
                    let stop = CrawlStop {
                        url: meta.url,
                        status_code: meta.status_code,
                        reason,
                        retry_after: meta.retry_after,
                    };
                    on_event(CrawlEvent::Stopped(&stop));
                    result.stopped = Some(stop);
                    continue;
                }
                let final_key = final_url
                    .as_ref()
                    .map(canonical_key)
                    .unwrap_or_else(|| canonical_key(&url));
                if status >= 400 || waf {
                    // An error page, or a block that didn't stop the crawl
                    // (another site's, or one that finished after the stop):
                    // reported as an error, not counted, and its links are
                    // not followed.
                    started -= 1;
                    visited.insert(final_key);
                    let err = CrawlError {
                        url: url.to_string(),
                        code: format!("HTTP_{status}"),
                        error: if waf {
                            format!("AWS WAF answered with a challenge (HTTP {status})")
                        } else {
                            status_error(status)
                        },
                    };
                    on_event(CrawlEvent::Error(&err));
                    result.errors.push(err);
                    continue;
                }
                outcome.document.metadata.sitemap_lastmod = lastmods
                    .get(&canonical_key(&url))
                    .or_else(|| lastmods.get(&final_key))
                    .cloned();
                visited.insert(final_key.clone());
                if !returned.insert(final_key) {
                    // Same page reached through a redirect: not counted.
                    started -= 1;
                    continue;
                }
                on_event(CrawlEvent::Page(&outcome.document));
                result.pages.push(outcome.document);
                let may_descend = opts.max_depth.is_none_or(|m| depth < m);
                if follow_links && may_descend {
                    for link in outcome.links {
                        let Ok(u) = Url::parse(&link) else {
                            continue;
                        };
                        if scope.allows(&u) {
                            enqueue(
                                u,
                                depth + 1,
                                &mut visited,
                                &mut frontier,
                                &mut result,
                                &mut on_event,
                            );
                        }
                    }
                }
            }
            Some(Err(e)) if e.code == ErrorCode::RobotsBlocked => {
                // A redirect hop robots.txt disallows: not requested and
                // not counted, like a blocked link.
                started -= 1;
                let blocked = e.blocked_url.unwrap_or_else(|| url.to_string());
                let first_time = Url::parse(&blocked)
                    .map(|u| visited.insert(canonical_key(&u)))
                    .unwrap_or(true);
                if first_time {
                    on_event(CrawlEvent::RobotsBlocked(&blocked));
                    result.robots_blocked.push(blocked);
                }
            }
            Some(Err(e)) => {
                started -= 1;
                forbidden_run = 0;
                let err = CrawlError::new(url.as_str(), &e);
                on_event(CrawlEvent::Error(&err));
                result.errors.push(err);
            }
        }
    }
    let total = result.pages.len();
    if total != last_total {
        on_event(CrawlEvent::Total(total));
    }
    result.not_fetched = frontier.len();
    result.truncated = result.stopped.is_none() && !frontier.is_empty();
    result.elapsed = started_at.elapsed();
    Ok(result)
}

/// The `error` of a page that answered `status` (400 or above).
fn status_error(status: u16) -> String {
    match reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
    {
        Some(reason) => format!("the page answered HTTP {status} {reason}"),
        None => format!("the page answered HTTP {status}"),
    }
}

/// Map options.
#[derive(Debug, Clone)]
pub struct MapOptions {
    pub search: Option<String>,
    pub limit: usize,
    pub include_subdomains: bool,
    pub sitemap: SitemapMode,
    pub timeout: Duration,
    /// Leave out, and report, URLs robots.txt disallows; don't fetch the
    /// start page if it is one of them.
    pub respect_robots: bool,
}

impl Default for MapOptions {
    fn default() -> Self {
        MapOptions {
            search: None,
            limit: DEFAULT_MAP_LIMIT,
            include_subdomains: true,
            sitemap: SitemapMode::Include,
            timeout: Duration::from_millis(crate::model::DEFAULT_TIMEOUT_MS),
            respect_robots: false,
        }
    }
}

/// A URL found by [`map`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapLink {
    pub url: String,
    /// The `<lastmod>` a sitemap gives for this URL, as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lastmod: Option<String>,
}

/// What [`map`] found.
#[derive(Debug, Clone, Default)]
pub struct MapResult {
    pub links: Vec<MapLink>,
    /// With `respect_robots`: URLs robots.txt disallows (canonical form),
    /// which were not fetched or listed.
    pub robots_blocked: Vec<String>,
}

/// Discovers site URLs from sitemaps and the start page.
pub async fn map(engine: &Engine, seed_input: &str, opts: &MapOptions) -> Result<MapResult> {
    let seed = prepare_seed(engine, seed_input)?;
    let limit = opts.limit.clamp(1, MAX_MAP_LIMIT);
    let site = SiteMatcher::new(&seed, opts.include_subdomains);
    let search = opts
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let robots_token = engine.robots_token();
    let robots = if opts.sitemap != SitemapMode::Skip || opts.respect_robots {
        load_robots(engine.fetcher(), &origin_of(&seed), &robots_token).await
    } else {
        RobotsInfo::default()
    };
    let guard = opts.respect_robots.then(|| {
        let guard = RobotsGuard::new(engine.fetcher().clone(), &robots_token);
        guard.preload(&seed, robots.rules.clone());
        Arc::new(guard)
    });

    let mut candidates: Vec<Url> = Vec::new();
    // Sitemap `<lastmod>` by canonical URL.
    let mut lastmods: HashMap<String, String> = HashMap::new();
    let mut page_error: Option<Error> = None;
    if opts.sitemap != SitemapMode::Only {
        let scrape_opts = ScrapeOptions {
            formats: crate::model::Formats {
                links: true,
                ..crate::model::Formats::default()
            },
            only_main_content: false,
            timeout: opts.timeout,
            robots: guard.clone(),
            ..ScrapeOptions::default()
        };
        candidates.push(seed.clone());
        match engine.scrape_url(&seed, &scrape_opts, true).await {
            Ok(outcome) => {
                candidates.extend(outcome.links.iter().filter_map(|l| Url::parse(l).ok()));
            }
            // The start page, or the page it redirects to, is disallowed:
            // the latter is reported below with the other candidates.
            Err(e) if e.code == ErrorCode::RobotsBlocked => {
                candidates.extend(e.blocked_url.as_deref().and_then(|u| Url::parse(u).ok()));
            }
            Err(e) => page_error = Some(e),
        }
    }
    let mut sitemap_count = 0usize;
    if opts.sitemap != SitemapMode::Skip {
        let mut seeds = robots.sitemaps;
        if let Ok(default) = origin_of(&seed).join("/sitemap.xml") {
            seeds.push(default);
        }
        let found = sitemap::discover(engine.fetcher(), seeds, limit.saturating_mul(2), |u| {
            site.matches(u)
        })
        .await;
        sitemap_count = found.len();
        for (u, lastmod) in found {
            if let Some(m) = lastmod {
                lastmods.entry(canonical_key(&u)).or_insert(m);
            }
            candidates.push(u);
        }
    }
    if let Some(e) = page_error
        && sitemap_count == 0
    {
        return Err(e);
    }

    let mut seen = HashSet::new();
    let mut links = Vec::new();
    let mut robots_blocked = Vec::new();
    for u in candidates {
        if links.len() >= limit {
            break;
        }
        if !matches!(u.scheme(), "http" | "https") || !site.matches(&u) {
            continue;
        }
        let canon = canonical_key(&u);
        if let Some(s) = &search
            && !canon.to_lowercase().contains(s.as_str())
        {
            continue;
        }
        if !seen.insert(canon.clone()) {
            continue;
        }
        // Checked as found: the canonical form may drop a trailing slash
        // that a rule matches.
        if let Some(guard) = &guard
            && !guard.allowed(&u).await
        {
            robots_blocked.push(canon);
            continue;
        }
        let lastmod = lastmods.get(&canon).cloned();
        links.push(MapLink {
            url: canon,
            lastmod,
        });
    }
    Ok(MapResult {
        links,
        robots_blocked,
    })
}
