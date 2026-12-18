//! Command-line interface. This module belongs to the binary and is
//! the only place that writes to stdout.

use clap::{Args, Parser, Subcommand};
use futures::StreamExt;
use localcrawl::brand;
use localcrawl::crawl::export::write_page;
use localcrawl::crawl::robots::RobotsGuard;
use localcrawl::crawl::scope::ScopeOptions;
use localcrawl::crawl::{
    CrawlEvent, CrawlOptions, DEFAULT_CRAWL_CONCURRENCY, FORBIDDEN_IN_A_ROW, MAX_CRAWL_CONCURRENCY,
    MAX_MAP_LIMIT, MapOptions, SitemapMode, StopReason, crawl, map,
};
use localcrawl::fetch::MAX_REDIRECTS;
use localcrawl::init::{AgentId, InitEnv, InitOptions, InitStatus, run_init};
use localcrawl::model::{
    Formats, MAX_WAIT_FOR_MS, ScrapeOptions, parse_header_arg, unknown_formats_warning,
};
use localcrawl::server::{BoundServer, ServerConfig, parse_bind_host};
use localcrawl::{BrowserMode, Engine, EngineConfig, Error, NetworkPolicy};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

fn parse_browser_mode(s: &str) -> Result<BrowserMode, String> {
    s.parse()
}

fn parse_robots_agent(s: &str) -> Result<String, String> {
    if localcrawl::crawl::robots::valid_token(s) {
        Ok(s.to_string())
    } else {
        Err("a robots.txt token has only letters, '_' and '-' (RFC 9309)".to_string())
    }
}

fn parse_sitemap_mode(s: &str) -> Result<SitemapMode, String> {
    s.parse().map_err(|e: Error| e.message)
}

#[derive(Debug, Parser)]
#[command(
    name = "localcrawl",
    version,
    about = "Local-first web scraper: turn web pages and documents into LLM-ready Markdown.",
    propagate_version = true
)]
pub struct Cli {
    /// When to use headless Chromium: auto, never (alias off) or always.
    #[arg(
        long,
        global = true,
        env = "LOCALCRAWL_BROWSER",
        value_name = "MODE",
        default_value = "auto",
        value_parser = parse_browser_mode
    )]
    browser: BrowserMode,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Scrape one or more URLs and print JSON (or Markdown).
    Scrape(ScrapeArgs),
    /// Crawl a site breadth-first, optionally exporting Markdown files.
    Crawl(CrawlArgs),
    /// List a site's URLs from sitemaps and the start page.
    Map(MapArgs),
    /// Run the local HTTP v2 API server.
    Serve(ServeArgs),
    /// Run the MCP server over stdin/stdout.
    Mcp(McpArgs),
    /// Register `localcrawl mcp` with installed AI coding tools.
    Init(InitArgs),
}

#[derive(Debug, Args)]
struct ScrapeArgs {
    /// Target URLs (bare domains get https://).
    #[arg(required = true, value_name = "URLS")]
    urls: Vec<String>,
    /// Comma-separated formats: markdown, html, rawHtml, links, screenshot.
    #[arg(
        short = 'f',
        long = "format",
        default_value = "markdown",
        value_name = "LIST"
    )]
    format: String,
    /// Keep navigation, headers and footers (onlyMainContent = false).
    #[arg(long)]
    full_page: bool,
    /// Remove elements matching this CSS selector, e.g. img (repeatable).
    #[arg(long = "exclude-tags", value_name = "SELECTOR")]
    exclude_tags: Vec<String>,
    /// Render Markdown links as their text, without the URL.
    #[arg(long)]
    plain_links: bool,
    /// Redirects to follow in plain HTTP fetches; 0 returns a redirect as the
    /// page, with its Location in metadata.location.
    #[arg(long, default_value_t = MAX_REDIRECTS, value_name = "N")]
    max_redirects: usize,
    /// Print only Markdown bodies instead of JSON.
    #[arg(long)]
    markdown: bool,
    /// Per-page timeout in milliseconds.
    #[arg(long, default_value_t = 30_000, value_name = "MS")]
    timeout: u64,
    /// Extra wait after page load in milliseconds (max 30000; uses the browser).
    #[arg(long, default_value_t = 0, value_name = "MS")]
    wait_for: u64,
    /// Maximum concurrent scrapes.
    #[arg(short = 'c', long, default_value_t = 16, value_name = "N")]
    concurrency: usize,
    /// Extra request header `Name: Value` (repeatable).
    #[arg(short = 'H', long = "header", value_name = "K:V")]
    headers: Vec<String>,
    /// Obey robots.txt: a disallowed URL fails with ROBOTS_BLOCKED without
    /// being requested; redirects in plain HTTP fetches are checked too.
    #[arg(long)]
    respect_robots: bool,
    /// Refuse localhost and private-network targets.
    #[arg(long)]
    public_only: bool,
    /// Custom User-Agent.
    #[arg(long, value_name = "UA")]
    user_agent: Option<String>,
    /// robots.txt product token to obey (default: taken from the User-Agent).
    #[arg(long, value_name = "TOKEN", value_parser = parse_robots_agent)]
    robots_agent: Option<String>,
}

#[derive(Debug, Args)]
struct CrawlArgs {
    /// Seed URL.
    url: String,
    /// Maximum pages returned (failed pages and pages with status 400 or
    /// above do not count).
    #[arg(short = 'l', long, default_value_t = 100, value_name = "N")]
    limit: usize,
    /// Maximum link hops from the seed.
    #[arg(long, value_name = "N")]
    max_depth: Option<u32>,
    /// Crawl the whole site, not just below the seed path.
    #[arg(long)]
    entire_domain: bool,
    /// Follow links to subdomains of the same registrable domain.
    #[arg(long)]
    allow_subdomains: bool,
    /// Follow links to external domains.
    #[arg(long)]
    allow_external: bool,
    /// URL path regex that pages must match (repeatable).
    #[arg(long = "include", value_name = "REGEX")]
    include: Vec<String>,
    /// URL path regex that excludes pages (repeatable).
    #[arg(long = "exclude", value_name = "REGEX")]
    exclude: Vec<String>,
    /// Sitemap usage: include, skip or only.
    #[arg(long, default_value = "include", value_name = "MODE", value_parser = parse_sitemap_mode)]
    sitemap: SitemapMode,
    /// Concurrent page fetches (1..64; 1 when a delay applies).
    #[arg(short = 'c', long, value_name = "N")]
    concurrency: Option<usize>,
    /// Fixed delay between requests in milliseconds.
    #[arg(long, value_name = "MS")]
    delay: Option<u64>,
    /// Write one Markdown file per page into this directory.
    #[arg(short = 'o', long, value_name = "DIR")]
    out: Option<PathBuf>,
    /// Print one JSON line per page, error, robots.txt block and stop as the
    /// crawl runs, then a summary line.
    #[arg(long, conflicts_with = "out")]
    ndjson: bool,
    /// Comma-separated formats requested per page.
    #[arg(
        short = 'f',
        long = "format",
        default_value = "markdown",
        value_name = "LIST"
    )]
    format: String,
    /// Keep navigation, headers and footers.
    #[arg(long)]
    full_page: bool,
    /// Remove elements matching this CSS selector, e.g. img (repeatable).
    #[arg(long = "exclude-tags", value_name = "SELECTOR")]
    exclude_tags: Vec<String>,
    /// Render Markdown links as their text, without the URL.
    #[arg(long)]
    plain_links: bool,
    /// Redirects to follow in plain HTTP fetches; 0 returns a redirect as the
    /// page, with its Location in metadata.location.
    #[arg(long, default_value_t = MAX_REDIRECTS, value_name = "N")]
    max_redirects: usize,
    /// Per-page timeout in milliseconds.
    #[arg(long, default_value_t = 30_000, value_name = "MS")]
    timeout: u64,
    /// Do not fetch or enforce robots.txt.
    #[arg(long)]
    ignore_robots: bool,
    /// Refuse localhost and private-network targets.
    #[arg(long)]
    public_only: bool,
    /// Custom User-Agent.
    #[arg(long, value_name = "UA")]
    user_agent: Option<String>,
    /// robots.txt product token to obey (default: taken from the User-Agent).
    #[arg(long, value_name = "TOKEN", value_parser = parse_robots_agent)]
    robots_agent: Option<String>,
}

#[derive(Debug, Args)]
struct MapArgs {
    /// Site URL.
    url: String,
    /// Case-insensitive substring filter.
    #[arg(long, value_name = "TEXT")]
    search: Option<String>,
    /// Maximum URLs returned (1..100000).
    #[arg(short = 'l', long, default_value_t = 5_000, value_name = "N")]
    limit: usize,
    /// Only the seed host (subdomains are included by default).
    #[arg(long)]
    no_subdomains: bool,
    /// Sitemap usage: include, skip or only.
    #[arg(long, default_value = "include", value_name = "MODE", value_parser = parse_sitemap_mode)]
    sitemap: SitemapMode,
    /// Return {url, lastmod} objects, with the sitemap's lastmod when it has one.
    #[arg(long)]
    with_lastmod: bool,
    /// Obey robots.txt: disallowed URLs are not fetched or listed, and go to
    /// robotsBlocked instead.
    #[arg(long)]
    respect_robots: bool,
    /// Refuse localhost and private-network targets.
    #[arg(long)]
    public_only: bool,
    /// Custom User-Agent.
    #[arg(long, value_name = "UA")]
    user_agent: Option<String>,
    /// robots.txt product token to obey (default: taken from the User-Agent).
    #[arg(long, value_name = "TOKEN", value_parser = parse_robots_agent)]
    robots_agent: Option<String>,
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Bind address (IP or `localhost`).
    #[arg(long, default_value = "127.0.0.1", value_name = "IP|localhost")]
    host: String,
    /// TCP port.
    #[arg(short = 'p', long, default_value_t = 3002)]
    port: u16,
    /// Bearer token clients must send (or LOCALCRAWL_TOKEN). Required off loopback.
    #[arg(long, value_name = "SECRET")]
    token: Option<String>,
    /// Extra hostname accepted in the Host header (repeatable).
    #[arg(long = "allowed-host", value_name = "HOST")]
    allowed_hosts: Vec<String>,
    /// Let API callers reach localhost/private networks (or LOCALCRAWL_ALLOW_PRIVATE=1).
    #[arg(long)]
    allow_private: bool,
    /// Custom outbound User-Agent.
    #[arg(long, value_name = "UA")]
    user_agent: Option<String>,
}

#[derive(Debug, Args)]
struct McpArgs {
    /// Refuse localhost and private-network targets.
    #[arg(long)]
    public_only: bool,
    /// Custom outbound User-Agent.
    #[arg(long, value_name = "UA")]
    user_agent: Option<String>,
}

#[derive(Debug, Args)]
struct InitArgs {
    /// Tool to configure: claude-code, claude-desktop, cursor, windsurf, gemini, codex (repeatable).
    #[arg(long = "agent", value_name = "NAME")]
    agents: Vec<String>,
    /// Show planned changes without writing anything.
    #[arg(long)]
    dry_run: bool,
    /// Register the server as `mcp --public-only`.
    #[arg(long)]
    public_only: bool,
    /// Key used under mcpServers / [mcp_servers.<ID>].
    #[arg(long, default_value = "localcrawl", value_name = "ID")]
    server_name: String,
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::from(1)
}

fn policy(public_only: bool) -> NetworkPolicy {
    if public_only {
        NetworkPolicy::PublicOnly
    } else {
        NetworkPolicy::AllowPrivate
    }
}

fn build_engine(
    policy: NetworkPolicy,
    mode: BrowserMode,
    user_agent: Option<String>,
    robots_agent: Option<String>,
) -> Result<Engine, ExitCode> {
    let mut config = EngineConfig::new(policy)
        .with_browser_mode(mode)
        .apply_env(user_agent);
    config.robots_agent = robots_agent;
    Engine::new(config).map_err(|e| fail(&e.message))
}

/// `fields` with `"type": kind` first: one `crawl --ndjson` line.
fn tagged(kind: &str, fields: Value) -> Value {
    let mut line = serde_json::Map::new();
    line.insert("type".to_string(), json!(kind));
    if let Value::Object(fields) = fields {
        line.extend(fields);
    }
    Value::Object(line)
}

/// The `crawl --ndjson` line for a crawl event.
fn ndjson_event(ev: &CrawlEvent<'_>) -> Option<Value> {
    Some(match ev {
        CrawlEvent::Page(doc) => tagged("page", json!(doc)),
        CrawlEvent::Error(err) => tagged("error", json!(err)),
        CrawlEvent::RobotsBlocked(url) => tagged("robotsBlocked", json!({ "url": url })),
        CrawlEvent::Stopped(stop) => tagged("stopped", json!(stop)),
        CrawlEvent::Total(_) => return None,
    })
}

/// Writes `v` as one line of compact JSON; false when stdout is closed.
fn write_line(v: &Value) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}").and_then(|()| out.flush()).is_ok()
}

fn print_json(v: &Value) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => println!("{s}"),
        Err(e) => eprintln!("error: could not serialize output: {e}"),
    }
}

/// Runs `fut`, but stops early on Ctrl-C / SIGTERM (exit code 130).
async fn interruptible(
    engine: &Engine,
    fut: impl std::future::Future<Output = ExitCode>,
) -> ExitCode {
    let code = tokio::select! {
        c = fut => c,
        _ = localcrawl::lifecycle::shutdown_signal() => {
            eprintln!("interrupted");
            ExitCode::from(130)
        }
    };
    engine.shutdown().await;
    code
}

fn formats_from_cli(list: &str) -> (Formats, Option<String>) {
    let (formats, unknown) = Formats::from_csv(list);
    (formats, unknown_formats_warning(&unknown))
}

async fn cmd_scrape(mode: BrowserMode, a: ScrapeArgs) -> ExitCode {
    let mut headers = Vec::new();
    for h in &a.headers {
        match parse_header_arg(h) {
            Some(kv) => headers.push(kv),
            None => return fail(&format!("invalid header '{h}': expected 'Name: Value'")),
        }
    }
    let (formats, warning) = formats_from_cli(&a.format);
    let mut opts = ScrapeOptions {
        formats,
        only_main_content: !a.full_page,
        exclude_tags: a.exclude_tags.clone(),
        plain_links: a.plain_links,
        max_redirects: a.max_redirects,
        timeout: Duration::from_millis(a.timeout.max(1)),
        headers,
        wait_for: Duration::from_millis(a.wait_for.min(MAX_WAIT_FOR_MS)),
        warnings: warning.into_iter().collect(),
        ..ScrapeOptions::default()
    };
    let engine = match build_engine(
        policy(a.public_only),
        mode,
        a.user_agent.clone(),
        a.robots_agent.clone(),
    ) {
        Ok(e) => e,
        Err(code) => return code,
    };
    if a.respect_robots {
        let guard = RobotsGuard::new(engine.fetcher().clone(), &engine.robots_token());
        opts.robots = Some(Arc::new(guard));
    }
    let run = async {
        let results: Vec<(String, localcrawl::Result<localcrawl::model::Document>)> =
            futures::stream::iter(a.urls.iter().cloned())
                .map(|u| {
                    let engine = engine.clone();
                    let opts = opts.clone();
                    async move {
                        let r = engine.scrape(&u, &opts).await;
                        (u, r)
                    }
                })
                .buffered(a.concurrency.max(1))
                .collect()
                .await;
        let all_ok = results.iter().all(|(_, r)| r.is_ok());
        if a.markdown {
            for (url, r) in &results {
                match r {
                    Ok(doc) => {
                        if let Some(w) = &doc.warning {
                            eprintln!("warning: {w}");
                        }
                        match &doc.markdown {
                            Some(md) => println!("{md}\n"),
                            None => eprintln!("error: {url}: no markdown was produced"),
                        }
                    }
                    Err(e) => eprintln!("error: {url}: {} ({})", e.message, e.code),
                }
            }
        } else {
            let values: Vec<Value> = results
                .iter()
                .map(|(url, r)| match r {
                    Ok(doc) => doc.envelope(),
                    Err(e) => e.envelope_with_url(url),
                })
                .collect();
            if values.len() == 1 {
                print_json(&values[0]);
            } else {
                print_json(&Value::Array(values));
            }
        }
        if all_ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        }
    };
    interruptible(&engine, run).await
}

async fn cmd_crawl(mode: BrowserMode, a: CrawlArgs) -> ExitCode {
    let (formats, warning) = formats_from_cli(&a.format);
    let opts = CrawlOptions {
        limit: a.limit.max(1),
        max_depth: a.max_depth,
        scope: ScopeOptions {
            entire_domain: a.entire_domain,
            allow_subdomains: a.allow_subdomains,
            allow_external: a.allow_external,
            include_paths: a.include.clone(),
            exclude_paths: a.exclude.clone(),
        },
        sitemap: a.sitemap,
        ignore_robots: a.ignore_robots,
        concurrency: a
            .concurrency
            .unwrap_or(DEFAULT_CRAWL_CONCURRENCY)
            .clamp(1, MAX_CRAWL_CONCURRENCY),
        delay: a.delay.filter(|d| *d > 0).map(Duration::from_millis),
        scrape: ScrapeOptions {
            formats,
            only_main_content: !a.full_page,
            exclude_tags: a.exclude_tags.clone(),
            plain_links: a.plain_links,
            max_redirects: a.max_redirects,
            timeout: Duration::from_millis(a.timeout.max(1)),
            warnings: warning.into_iter().collect(),
            ..ScrapeOptions::default()
        },
    };
    if let Some(dir) = &a.out
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        return fail(&format!("cannot create {}: {e}", dir.display()));
    }
    let engine = match build_engine(
        policy(a.public_only),
        mode,
        a.user_agent.clone(),
        a.robots_agent.clone(),
    ) {
        Ok(e) => e,
        Err(code) => return code,
    };
    let run = async {
        let mut write_error: Option<String> = None;
        let out = a.out.clone();
        // Set when an --ndjson line cannot be written: the reader is gone.
        let stdout_closed = tokio::sync::Notify::new();
        let crawling = crawl(&engine, &a.url, &opts, |ev| {
            if a.ndjson {
                if let Some(line) = ndjson_event(&ev)
                    && !write_line(&line)
                {
                    stdout_closed.notify_one();
                }
                return;
            }
            // With --out, stdout carries only the TSV index; failures and
            // page warnings are reported on stderr as they happen (the JSON
            // mode includes them in its output instead).
            let Some(dir) = &out else {
                return;
            };
            match ev {
                CrawlEvent::Page(doc) => {
                    if let Some(w) = &doc.warning {
                        eprintln!("warning: {}: {w}", doc.metadata.url);
                    }
                    if write_error.is_some() {
                        return;
                    }
                    match write_page(dir, doc) {
                        Ok(f) => println!("{}", f.tsv_line()),
                        Err(e) => {
                            write_error = Some(format!("cannot write into {}: {e}", dir.display()))
                        }
                    }
                }
                CrawlEvent::Error(err) => {
                    eprintln!("error: {}: {} ({})", err.url, err.error, err.code);
                }
                _ => {}
            }
        });
        let result = tokio::select! {
            biased;
            () = stdout_closed.notified() => {
                // Stop crawling for a reader that left; 141 is the status of
                // a process killed by SIGPIPE.
                return ExitCode::from(141);
            }
            r = crawling => r,
        };
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                if a.out.is_some() {
                    return fail(&format!("{} ({})", e.message, e.code));
                }
                if a.ndjson {
                    write_line(&tagged("summary", e.envelope_with_url(&a.url)));
                } else {
                    print_json(&e.envelope_with_url(&a.url));
                }
                return ExitCode::from(1);
            }
        };
        let secs = result.elapsed.as_secs_f64();
        if let Some(stop) = &result.stopped {
            let retry = stop
                .retry_after
                .as_deref()
                .map(|r| format!(" (Retry-After: {r})"))
                .unwrap_or_default();
            let why = match stop.reason {
                StopReason::RateLimited => {
                    format!("{} answered 429 Too Many Requests{retry}", stop.url)
                }
                StopReason::WafChallenge => format!(
                    "{} answered {} with an AWS WAF challenge",
                    stop.url, stop.status_code
                ),
                StopReason::Forbidden => format!(
                    "{FORBIDDEN_IN_A_ROW} pages in a row answered 403 Forbidden, the last {}",
                    stop.url
                ),
            };
            eprintln!("crawl stopped: {why}; no further pages were requested");
        }
        if result.truncated {
            eprintln!(
                "warning: limit {} reached; {} queued URLs were not fetched (raise --limit)",
                opts.limit, result.not_fetched
            );
        }
        let code = if result.stopped.is_some() {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
        if let Some(dir) = &a.out {
            let rate = if secs > 0.0 {
                result.pages.len() as f64 / secs
            } else {
                0.0
            };
            eprintln!(
                "{} pages in {:.2}s ({:.2} pages/s), {} errors, {} skipped by robots.txt, saved to {}",
                result.pages.len(),
                secs,
                rate,
                result.errors.len(),
                result.robots_blocked.len(),
                dir.display()
            );
            if let Some(e) = write_error {
                return fail(&e);
            }
            return code;
        }
        let total = result.pages.len();
        let mut summary = json!({
            "success": true,
            "status": if result.stopped.is_some() { "stopped" } else { "completed" },
            "total": total,
            "completed": total,
            "creditsUsed": 0,
            "elapsedSeconds": (secs * 100.0).round() / 100.0,
            "truncated": result.truncated,
            "notFetched": result.not_fetched,
            "stopped": result.stopped,
        });
        if a.ndjson {
            // Pages, errors and blocked URLs were already streamed.
            write_line(&tagged("summary", summary));
            return code;
        }
        summary["errors"] = json!(result.errors);
        summary["robotsBlocked"] = json!(result.robots_blocked);
        summary["data"] = json!(result.pages);
        print_json(&summary);
        code
    };
    interruptible(&engine, run).await
}

async fn cmd_map(mode: BrowserMode, a: MapArgs) -> ExitCode {
    let opts = MapOptions {
        search: a.search.clone(),
        limit: a.limit.clamp(1, MAX_MAP_LIMIT),
        include_subdomains: !a.no_subdomains,
        sitemap: a.sitemap,
        respect_robots: a.respect_robots,
        ..MapOptions::default()
    };
    let engine = match build_engine(
        policy(a.public_only),
        mode,
        a.user_agent.clone(),
        a.robots_agent.clone(),
    ) {
        Ok(e) => e,
        Err(code) => return code,
    };
    let run = async {
        match map(&engine, &a.url, &opts).await {
            Ok(found) => {
                let links = if a.with_lastmod {
                    json!(found.links)
                } else {
                    json!(found.links.into_iter().map(|l| l.url).collect::<Vec<_>>())
                };
                let mut out = json!({ "success": true, "links": links });
                if a.respect_robots {
                    out["robotsBlocked"] = json!(found.robots_blocked);
                }
                print_json(&out);
                ExitCode::SUCCESS
            }
            Err(e) => {
                print_json(&e.envelope_with_url(&a.url));
                ExitCode::from(1)
            }
        }
    };
    interruptible(&engine, run).await
}

fn job_ttl_from_env() -> Duration {
    match std::env::var(brand::ENV_JOB_TTL_SECS) {
        Ok(v) if !v.trim().is_empty() => match v.trim().parse::<u64>() {
            Ok(secs) if secs > 0 => Duration::from_secs(secs),
            _ => {
                eprintln!(
                    "warning: ignoring invalid {}={v:?}; using 3600 seconds",
                    brand::ENV_JOB_TTL_SECS
                );
                localcrawl::jobs::DEFAULT_JOB_TTL
            }
        },
        _ => localcrawl::jobs::DEFAULT_JOB_TTL,
    }
}

async fn cmd_serve(mode: BrowserMode, a: ServeArgs) -> ExitCode {
    let bind = match parse_bind_host(&a.host) {
        Ok(ip) => ip,
        Err(e) => return fail(&e),
    };
    let token = a
        .token
        .clone()
        .or_else(|| std::env::var(brand::ENV_TOKEN).ok())
        .filter(|t| !t.trim().is_empty());
    let allow_private = a.allow_private || brand::env_flag(brand::ENV_ALLOW_PRIVATE);
    let policy = if allow_private {
        NetworkPolicy::AllowPrivate
    } else {
        NetworkPolicy::PublicOnly
    };
    let engine = match build_engine(policy, mode, a.user_agent.clone(), None) {
        Ok(e) => e,
        Err(code) => return code,
    };
    let mut config = ServerConfig::new(bind, a.port);
    config.token = token;
    config.allowed_hosts = a.allowed_hosts.clone();
    config.job_ttl = job_ttl_from_env();
    let server = match BoundServer::bind(engine.clone(), &config).await {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    let addr = match server.local_addr() {
        Ok(a) => a,
        Err(e) => return fail(&e.to_string()),
    };
    eprintln!("{} listening on http://{addr}", brand::NAME);
    eprintln!("network policy: {}", policy.describe());
    if config.token.is_some() {
        eprintln!("bearer token authentication: enabled");
    }
    match server.run(localcrawl::lifecycle::shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("server error: {e}")),
    }
}

async fn cmd_mcp(mode: BrowserMode, a: McpArgs) -> ExitCode {
    let engine = match build_engine(policy(a.public_only), mode, a.user_agent.clone(), None) {
        Ok(e) => e,
        Err(code) => return code,
    };
    match localcrawl::mcp::serve_stdio(engine).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("mcp transport error: {e}")),
    }
}

fn cmd_init(a: InitArgs) -> ExitCode {
    let mut agents = Vec::new();
    for name in &a.agents {
        match AgentId::from_id(name) {
            Some(id) => agents.push(id),
            None => {
                let known: Vec<&str> = AgentId::all().iter().map(|a| a.id()).collect();
                return fail(&format!(
                    "unknown agent '{name}' (expected one of: {})",
                    known.join(", ")
                ));
            }
        }
    }
    if a.server_name.trim().is_empty() {
        return fail("--server-name must not be empty");
    }
    let env = match InitEnv::from_process_env() {
        Ok(e) => e,
        Err(e) => return fail(&e),
    };
    let command = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(&format!("cannot determine the executable path: {e}")),
    };
    let opts = InitOptions {
        agents,
        dry_run: a.dry_run,
        public_only: a.public_only,
        server_name: a.server_name.clone(),
        command,
    };
    let reports = run_init(&env, &opts);
    if reports.is_empty() {
        println!(
            "No supported AI tools were detected. Use --agent <NAME> to configure one explicitly."
        );
        return ExitCode::SUCCESS;
    }
    let mut ok = true;
    for r in &reports {
        println!("{r}");
        ok &= !matches!(r.status, InitStatus::Skipped(_));
    }
    if a.dry_run {
        println!("(dry run: no files were changed)");
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Parses arguments: help/version exit 0, every other error exits 1.
pub fn parse() -> Result<Cli, ExitCode> {
    match Cli::try_parse() {
        Ok(cli) => Ok(cli),
        Err(e) => {
            use clap::error::ErrorKind;
            let code = match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => 0,
                _ => 1,
            };
            let _ = e.print();
            Err(if code == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
    }
}

/// Runs a parsed command.
pub async fn run(cli: Cli) -> ExitCode {
    let mode = cli.browser;
    match cli.command {
        Command::Scrape(a) => cmd_scrape(mode, a).await,
        Command::Crawl(a) => cmd_crawl(mode, a).await,
        Command::Map(a) => cmd_map(mode, a).await,
        Command::Serve(a) => cmd_serve(mode, a).await,
        Command::Mcp(a) => cmd_mcp(mode, a).await,
        Command::Init(a) => cmd_init(a),
    }
}
