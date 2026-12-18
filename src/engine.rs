//! Scrape orchestrator: guarded fetch, content dispatch, bounded
//! CPU-heavy parsing and the automatic headless-browser fallback.

use crate::brand;
use crate::browser::{BrowserConfig, BrowserPool, NO_BROWSER_MESSAGE, RenderRequest, RenderedPage};
use crate::charset::decode_body;
use crate::docs::{self, DocKind};
use crate::error::{Error, ErrorCode, Result};
use crate::fetch::{FetchOptions, FetchedResponse, Fetcher, MAX_BODY_BYTES};
use crate::heuristics::{
    CHALLENGE_MIN_VISIBLE, RENDER_QUALITY_RATIO, VisibleStats, is_nav_only_shell,
    looks_like_bot_challenge, needs_javascript, visible_stats,
};
use crate::html::{HtmlOptions, HtmlOutput, PageMetadata, html_to_markdown, process_html};
use crate::model::{Document, EngineKind, Metadata, ScrapeOptions, join_warnings, normalize_url};
use crate::policy::{NetworkPolicy, SharedResolver, system_resolver};
use crate::sniff::{ContentKind, classify};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Semaphore;
use url::Url;

/// When headless Chromium is used (`--browser`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserMode {
    #[default]
    Auto,
    Never,
    Always,
}

impl FromStr for BrowserMode {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(BrowserMode::Auto),
            "never" | "off" => Ok(BrowserMode::Never),
            "always" => Ok(BrowserMode::Always),
            other => Err(format!(
                "invalid browser mode '{other}' (expected auto, never, off or always)"
            )),
        }
    }
}

/// Number of parallel CPU-bound parses (`available_parallelism`, fallback 4).
pub fn default_parallelism() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// Engine configuration.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub policy: NetworkPolicy,
    pub user_agent: String,
    /// robots.txt product token; `None` derives it from `user_agent`.
    pub robots_agent: Option<String>,
    pub browser_mode: BrowserMode,
    pub chrome_path: Option<PathBuf>,
    pub scroll: bool,
    pub trace: bool,
    pub parse_concurrency: usize,
    pub max_tabs: usize,
    /// Auto-discover an installed browser (tests disable this).
    pub discover_browser: bool,
}

impl EngineConfig {
    pub fn new(policy: NetworkPolicy) -> Self {
        EngineConfig {
            policy,
            user_agent: brand::default_user_agent(),
            robots_agent: None,
            browser_mode: BrowserMode::Auto,
            chrome_path: None,
            scroll: false,
            trace: false,
            parse_concurrency: default_parallelism(),
            max_tabs: crate::browser::pool::DEFAULT_MAX_TABS,
            discover_browser: true,
        }
    }

    pub fn with_browser_mode(mut self, mode: BrowserMode) -> Self {
        self.browser_mode = mode;
        self
    }

    /// Applies `LOCALCRAWL_CHROME_PATH`, `LOCALCRAWL_SCROLL`,
    /// `LOCALCRAWL_TRACE` and `LOCALCRAWL_USER_AGENT` (an explicit
    /// `user_agent` argument wins over the environment).
    pub fn apply_env(mut self, user_agent: Option<String>) -> Self {
        self.chrome_path = std::env::var_os(brand::ENV_CHROME_PATH)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        self.scroll = brand::env_flag(brand::ENV_SCROLL);
        self.trace = brand::env_flag(brand::ENV_TRACE);
        let env_ua = std::env::var(brand::ENV_USER_AGENT)
            .ok()
            .filter(|s| !s.trim().is_empty());
        if let Some(ua) = user_agent.filter(|s| !s.trim().is_empty()).or(env_ua) {
            self.user_agent = ua;
        }
        self
    }
}

/// In-flight work counter used by the idle memory trimmer.
#[derive(Debug, Default)]
pub struct Activity {
    in_flight: AtomicUsize,
    dirty: AtomicBool,
}

impl Activity {
    pub fn enter(self: &Arc<Self>) -> ActivityGuard {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.dirty.store(true, Ordering::SeqCst);
        ActivityGuard(self.clone())
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// True once per idle period after work happened.
    pub fn take_idle_after_work(&self) -> bool {
        self.in_flight() == 0 && self.dirty.swap(false, Ordering::SeqCst)
    }
}

/// Marks one unit of in-flight work.
pub struct ActivityGuard(Arc<Activity>);

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.0.dirty.store(true, Ordering::SeqCst);
    }
}

/// A scraped page plus every link found on it (for the crawler).
#[derive(Debug, Clone)]
pub struct ScrapeOutcome {
    pub document: Document,
    pub links: Vec<String>,
}

struct Inner {
    config: EngineConfig,
    fetcher: Fetcher,
    browser: BrowserPool,
    parse: Semaphore,
    activity: Arc<Activity>,
}

/// The shared scraping engine. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// Why a browser re-render was attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fallback {
    Challenge,
    JsShell,
    NavShell,
}

struct HtmlPage {
    out: HtmlOutput,
    raw: String,
    stats: VisibleStats,
}

impl Engine {
    pub fn new(config: EngineConfig) -> Result<Engine> {
        Engine::with_resolver(config, system_resolver())
    }

    /// Engine whose plain fetcher uses an injected resolver (tests).
    pub fn with_resolver(config: EngineConfig, resolver: SharedResolver) -> Result<Engine> {
        if !cfg!(windows)
            && config.browser_mode != BrowserMode::Never
            && let Some(exe) = config.chrome_path.as_deref()
            && crate::browser::discover::is_windows_program(exe)
        {
            return Err(Error::no_browser(format!(
                "{env} points to a Windows program ({}), which localcrawl cannot use as its browser on this system. On WSL, install Chrome or Chromium inside WSL and set {env} to its path, or unset {env}.",
                exe.display(),
                env = brand::ENV_CHROME_PATH,
            )));
        }
        let fetcher = Fetcher::with_resolver(config.policy, &config.user_agent, resolver)?;
        let mut bc = BrowserConfig::new(config.policy, &config.user_agent);
        bc.chrome_path = config.chrome_path.clone();
        bc.scroll = config.scroll;
        bc.trace = config.trace;
        bc.max_tabs = config.max_tabs;
        bc.discover = config.discover_browser;
        let parse = Semaphore::new(config.parse_concurrency.max(1));
        Ok(Engine {
            inner: Arc::new(Inner {
                config,
                fetcher,
                browser: BrowserPool::new(bc),
                parse,
                activity: Arc::new(Activity::default()),
            }),
        })
    }

    pub fn config(&self) -> &EngineConfig {
        &self.inner.config
    }

    pub fn policy(&self) -> NetworkPolicy {
        self.inner.config.policy
    }

    /// The robots.txt product token this engine's requests identify as:
    /// the configured robots agent, else one derived from the User-Agent,
    /// else `*` (only the `*` group applies).
    pub fn robots_token(&self) -> String {
        let config = self.config();
        config
            .robots_agent
            .clone()
            .or_else(|| crate::crawl::robots::token_from_user_agent(&config.user_agent))
            .unwrap_or_else(|| "*".to_string())
    }

    pub fn fetcher(&self) -> &Fetcher {
        &self.inner.fetcher
    }

    pub fn activity(&self) -> Arc<Activity> {
        self.inner.activity.clone()
    }

    pub fn browser_mode(&self) -> BrowserMode {
        self.inner.config.browser_mode
    }

    /// Test hook: the shared browser pool.
    #[doc(hidden)]
    pub fn browser_pool(&self) -> &BrowserPool {
        &self.inner.browser
    }

    /// Closes the browser (if it was launched) and removes its profile.
    pub async fn shutdown(&self) {
        self.inner.browser.shutdown().await;
    }

    /// Runs CPU-heavy work on the blocking pool, bounded by the parse
    /// semaphore. Panics become `PARSE_FAILED`.
    pub async fn run_blocking<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let _permit = self
            .inner
            .parse
            .acquire()
            .await
            .map_err(|_| Error::parse("parser pool is shut down"))?;
        let joined =
            tokio::task::spawn_blocking(move || std::panic::catch_unwind(AssertUnwindSafe(f)))
                .await;
        match joined {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(Error::parse("internal error while processing the page")),
            Err(e) => Err(Error::parse(format!("processing task failed: {e}"))),
        }
    }

    /// Scrapes a user-supplied URL string.
    pub async fn scrape(&self, input: &str, opts: &ScrapeOptions) -> Result<Document> {
        let url = normalize_url(input)?;
        self.scrape_url(&url, opts, false).await.map(|o| o.document)
    }

    /// Scrapes a parsed URL; with `collect_links` every page link is
    /// returned in the outcome even if `links` was not requested.
    pub async fn scrape_url(
        &self,
        url: &Url,
        opts: &ScrapeOptions,
        collect_links: bool,
    ) -> Result<ScrapeOutcome> {
        let _activity = self.inner.activity.enter();
        self.policy().check_url(url)?;
        // Before any fetch or render: the browser paths below don't go
        // through the fetcher's redirect checks.
        if let Some(robots) = &opts.robots
            && !robots.allowed(url).await
        {
            return Err(Error::robots_blocked(url));
        }
        let mut warnings = opts.warnings.clone();
        let formats = opts.formats;
        let mode = self.browser_mode();
        let available = mode != BrowserMode::Never && self.inner.browser.is_available();

        if mode == BrowserMode::Always {
            if !available {
                return Err(Error::no_browser(NO_BROWSER_MESSAGE));
            }
            let page = self.render(url, opts).await?;
            if !page.is_non_html() {
                return self
                    .rendered_document(url, page, opts, collect_links, warnings)
                    .await;
            }
            if formats.screenshot {
                warnings.push("Screenshot skipped: the target is not an HTML page.".into());
            }
            return self.plain(url, opts, collect_links, warnings, false).await;
        }

        let direct = formats.screenshot || !opts.wait_for.is_zero();
        if direct {
            let screenshot_only = formats.screenshot && !formats.has_non_screenshot();
            if !available {
                let why = if mode == BrowserMode::Never {
                    "browser rendering is disabled (--browser never)"
                } else {
                    "no Chrome/Chromium-family browser was found"
                };
                if screenshot_only {
                    return Err(Error::no_browser(if mode == BrowserMode::Never {
                        "A screenshot requires the headless browser, but browser rendering is disabled (--browser never).".to_string()
                    } else {
                        NO_BROWSER_MESSAGE.to_string()
                    }));
                }
                if formats.screenshot {
                    warnings.push(format!("Screenshot skipped: {why}."));
                }
                if !opts.wait_for.is_zero() && mode == BrowserMode::Auto {
                    warnings.push(format!("waitFor ignored: {why}."));
                }
                return self.plain(url, opts, collect_links, warnings, false).await;
            }
            match self.render(url, opts).await {
                Ok(page) if !page.is_non_html() => {
                    return self
                        .rendered_document(url, page, opts, collect_links, warnings)
                        .await;
                }
                Ok(_) => {
                    if formats.screenshot {
                        warnings.push("Screenshot skipped: the target is not an HTML page.".into());
                    }
                }
                Err(e) => {
                    if screenshot_only || e.code == ErrorCode::BlockedTarget {
                        return Err(e);
                    }
                    let suffix = if formats.screenshot {
                        " without a screenshot"
                    } else {
                        ""
                    };
                    warnings.push(format!(
                        "Browser rendering failed ({}); returned the plain HTTP result{suffix}.",
                        e.message
                    ));
                }
            }
            return self.plain(url, opts, collect_links, warnings, false).await;
        }

        let heuristics = mode == BrowserMode::Auto;
        self.plain(url, opts, collect_links, warnings, heuristics)
            .await
    }

    async fn render(&self, url: &Url, opts: &ScrapeOptions) -> Result<RenderedPage> {
        let req = RenderRequest {
            url: url.clone(),
            timeout: opts.timeout + opts.wait_for,
            wait_for: opts.wait_for,
            headers: opts.headers.clone(),
            screenshot: opts.formats.screenshot,
        };
        self.inner.browser.render(&req).await
    }

    fn html_options(opts: &ScrapeOptions, collect_links: bool) -> HtmlOptions {
        HtmlOptions {
            only_main_content: opts.only_main_content,
            include_tags: opts.include_tags.clone(),
            exclude_tags: opts.exclude_tags.clone(),
            want_html: opts.formats.html,
            want_links: opts.formats.links || collect_links,
            plain_links: opts.plain_links,
        }
    }

    async fn process(&self, raw: String, final_url: &Url, hopts: HtmlOptions) -> Result<HtmlPage> {
        let final_url = final_url.clone();
        self.run_blocking(move || {
            let mut out = process_html(&raw, &final_url, &hopts);
            let stats = visible_stats(
                out.linked_markdown
                    .take()
                    .as_deref()
                    .unwrap_or(&out.markdown),
            );
            HtmlPage { out, raw, stats }
        })
        .await
    }

    async fn rendered_document(
        &self,
        source: &Url,
        page: RenderedPage,
        opts: &ScrapeOptions,
        collect_links: bool,
        mut warnings: Vec<String>,
    ) -> Result<ScrapeOutcome> {
        let final_url = page.final_url.clone().unwrap_or_else(|| source.clone());
        let processed = self
            .process(
                page.html.clone(),
                &final_url,
                Self::html_options(opts, collect_links),
            )
            .await?;
        warnings.extend(incomplete_render_warning(
            page.failed_resources,
            processed.stats,
        ));
        warnings.extend(browser_redirect_warning(
            opts.max_redirects,
            source,
            &final_url,
        ));
        Ok(build_html_document(HtmlDoc {
            source,
            final_url: &final_url,
            status: page.status.unwrap_or(200),
            content_type: page
                .content_type
                .clone()
                .or_else(|| Some("text/html".to_string())),
            engine: EngineKind::Browser,
            page: processed,
            opts,
            warnings,
            screenshot: page.screenshot,
        }))
    }

    async fn plain(
        &self,
        url: &Url,
        opts: &ScrapeOptions,
        collect_links: bool,
        mut warnings: Vec<String>,
        heuristics: bool,
    ) -> Result<ScrapeOutcome> {
        let fetch_opts = FetchOptions {
            timeout: opts.timeout,
            headers: opts.headers.clone(),
            max_bytes: MAX_BODY_BYTES,
            max_redirects: opts.max_redirects,
            robots: opts.robots.clone(),
        };
        let resp = match self.inner.fetcher.fetch_page(url, &fetch_opts).await {
            Ok(r) => r,
            Err(e) => {
                let transport = matches!(e.code, ErrorCode::FetchFailed | ErrorCode::ScrapeTimeout);
                // Chrome follows redirects on its own: with max_redirects 0
                // the caller asked for no request beyond this URL's.
                if heuristics
                    && transport
                    && opts.max_redirects != 0
                    && self.inner.browser.is_available()
                    && let Ok(page) = self.render(url, opts).await
                    && !page.is_non_html()
                {
                    return self
                        .rendered_document(url, page, opts, collect_links, warnings)
                        .await;
                }
                return Err(e);
            }
        };

        let retry_after = resp.retry_after.clone();
        let waf_action = resp.waf_action.clone();
        let location = resp.location.clone();
        // A redirect returned as the page (max_redirects 0): its body is a
        // short notice at most, and a browser render would follow it.
        let redirect = location.is_some();
        let heuristics = heuristics && !redirect;
        let kind = match classify(&resp.body, resp.content_type.as_deref(), &resp.url) {
            ContentKind::Html => ContentKind::Html,
            _ if redirect => ContentKind::Text,
            kind => kind,
        };
        let outcome = match kind {
            ContentKind::Document(k) => self.document(url, resp, k, opts, warnings).await,
            ContentKind::Text => {
                let FetchedResponse {
                    url: final_url,
                    status,
                    content_type,
                    body,
                    ..
                } = resp;
                let ct = content_type.clone();
                let text = self
                    .run_blocking(move || decode_body(ct.as_deref(), &body))
                    .await?;
                let f = opts.formats;
                let document = Document {
                    markdown: f.markdown.then(|| text.clone()),
                    html: None,
                    raw_html: f.raw_html.then_some(text),
                    links: f.links.then(Vec::new),
                    screenshot: None,
                    warning: join_warnings(&warnings),
                    metadata: metadata(
                        PageMetadata::default(),
                        url,
                        &final_url,
                        status,
                        content_type,
                        None,
                        EngineKind::Fetch,
                    ),
                };
                Ok(ScrapeOutcome {
                    document,
                    links: Vec::new(),
                })
            }
            ContentKind::Unsupported => Err(Error::new(
                ErrorCode::UnsupportedContentType,
                match resp.mime() {
                    Some(m) if !m.is_empty() => {
                        format!(
                            "unsupported content type '{m}': only HTML, text and documents can be converted"
                        )
                    }
                    _ => {
                        "unsupported binary content: only HTML, text and documents can be converted"
                            .to_string()
                    }
                },
            )),
            ContentKind::Html => {
                let FetchedResponse {
                    url: final_url,
                    status,
                    content_type,
                    body,
                    ..
                } = resp;
                let hopts = Self::html_options(opts, collect_links);
                let ct = content_type.clone();
                let fu = final_url.clone();
                let page = self
                    .run_blocking(move || {
                        let raw = decode_body(ct.as_deref(), &body);
                        drop(body);
                        let mut out = process_html(&raw, &fu, &hopts);
                        let stats = visible_stats(
                            out.linked_markdown
                                .take()
                                .as_deref()
                                .unwrap_or(&out.markdown),
                        );
                        HtmlPage { out, raw, stats }
                    })
                    .await?;

                // With rendering off, still say when the result may be
                // incomplete.
                let rendering_off = self.browser_mode() == BrowserMode::Never && !redirect;
                if (heuristics || rendering_off)
                    && let Some(reason) = classify_fallback(status, &page)
                {
                    if heuristics && self.inner.browser.is_available() {
                        match self.render(url, opts).await {
                            Ok(rendered) if !rendered.is_non_html() => {
                                let rendered_url =
                                    rendered.final_url.clone().unwrap_or_else(|| url.clone());
                                let r = self
                                    .process(
                                        rendered.html.clone(),
                                        &rendered_url,
                                        Self::html_options(opts, collect_links),
                                    )
                                    .await?;
                                match accept_render(reason, &page, &r) {
                                    Ok(()) => {
                                        warnings.extend(incomplete_render_warning(
                                            rendered.failed_resources,
                                            r.stats,
                                        ));
                                        warnings.extend(browser_redirect_warning(
                                            opts.max_redirects,
                                            url,
                                            &rendered_url,
                                        ));
                                        return Ok(build_html_document(HtmlDoc {
                                            source: url,
                                            final_url: &rendered_url,
                                            status: rendered.status.unwrap_or(200),
                                            content_type: rendered
                                                .content_type
                                                .clone()
                                                .or_else(|| Some("text/html".to_string())),
                                            engine: EngineKind::Browser,
                                            page: r,
                                            opts,
                                            warnings,
                                            screenshot: None,
                                        }));
                                    }
                                    Err(why) => warnings.push(why),
                                }
                            }
                            Ok(_) => {}
                            Err(e) => warnings.push(format!(
                                "{} but browser rendering failed: {}. Returned the plain HTTP result.",
                                reason_text(reason),
                                e.message
                            )),
                        }
                    } else if reason != Fallback::Challenge
                        || looks_like_bot_challenge(
                            page.out.metadata.title.as_deref(),
                            &page.out.markdown,
                            &page.raw,
                        )
                    {
                        warnings.push(if rendering_off {
                            format!(
                                "{} but browser rendering is disabled (--browser never), so the plain HTTP result may be incomplete.",
                                reason_text(reason)
                            )
                        } else {
                            format!(
                                "{} but no Chrome/Chromium-family browser was found, so the plain HTTP result may be incomplete. Install Google Chrome, Chromium, Microsoft Edge or Brave, or set LOCALCRAWL_CHROME_PATH.",
                                reason_text(reason)
                            )
                        });
                    }
                } else if rendering_off && (200..300).contains(&status) && page.stats.visible == 0 {
                    warnings.push(
                        "No text was extracted from this page, and browser rendering is disabled (--browser never). If the page builds its content with JavaScript, try --browser auto."
                            .to_string(),
                    );
                }

                Ok(build_html_document(HtmlDoc {
                    source: url,
                    final_url: &final_url,
                    status,
                    content_type,
                    engine: EngineKind::Fetch,
                    page,
                    opts,
                    warnings,
                    screenshot: None,
                }))
            }
        };
        // Browser-rendered documents returned above carry the browser's
        // status, not this response's headers.
        outcome.map(|mut o| {
            o.document.metadata.retry_after = retry_after;
            o.document.metadata.waf_action = waf_action;
            o.document.metadata.location = location;
            o
        })
    }

    async fn document(
        &self,
        source: &Url,
        resp: FetchedResponse,
        kind: DocKind,
        opts: &ScrapeOptions,
        mut warnings: Vec<String>,
    ) -> Result<ScrapeOutcome> {
        let FetchedResponse {
            url: final_url,
            status,
            content_type,
            body,
            ..
        } = resp;
        let parsed = self
            .run_blocking(move || parse_any_document(kind, &body))
            .await?
            .map_err(|e| {
                Error::document(format!("could not parse {} document: {e}", kind_name(kind)))
            })?;
        warnings.extend(parsed.warnings);
        let engine = if kind == DocKind::Pdf {
            EngineKind::Pdf
        } else {
            EngineKind::Document
        };
        let page = PageMetadata {
            title: parsed.title,
            ..PageMetadata::default()
        };
        let f = opts.formats;
        let document = Document {
            markdown: f.markdown.then_some(parsed.markdown),
            html: None,
            raw_html: None,
            links: f.links.then(Vec::new),
            screenshot: None,
            warning: join_warnings(&warnings),
            metadata: metadata(
                page,
                source,
                &final_url,
                status,
                content_type,
                parsed.num_pages,
                engine,
            ),
        };
        Ok(ScrapeOutcome {
            document,
            links: Vec::new(),
        })
    }
}

/// A parsed document of any kind (EPUB chapters go through the HTML
/// converter).
fn parse_any_document(
    kind: DocKind,
    bytes: &[u8],
) -> std::result::Result<docs::ParsedDocument, String> {
    if kind != DocKind::Epub {
        return docs::parse_document(kind, bytes);
    }
    let book = docs::extract_epub(bytes)?;
    let mut parts = Vec::new();
    for chapter in &book.chapters {
        let base = Url::parse("epub:///")
            .and_then(|b| b.join(&chapter.path))
            .unwrap_or_else(|_| Url::parse("epub:///").expect("static URL"));
        let md = html_to_markdown(&chapter.html, &base);
        if !md.trim().is_empty() {
            parts.push(md);
        }
    }
    Ok(docs::ParsedDocument {
        markdown: parts.join("\n\n"),
        title: book.title,
        num_pages: None,
        warnings: Vec::new(),
    })
}

fn kind_name(kind: DocKind) -> &'static str {
    match kind {
        DocKind::Pdf => "PDF",
        DocKind::Docx => "DOCX",
        DocKind::Doc => "DOC",
        DocKind::Xlsx => "XLSX",
        DocKind::Xls => "XLS",
        DocKind::Pptx => "PPTX",
        DocKind::Ppt => "PPT",
        DocKind::Odt => "ODT",
        DocKind::Ods => "ODS",
        DocKind::Odp => "ODP",
        DocKind::Rtf => "RTF",
        DocKind::Epub => "EPUB",
    }
}

fn reason_text(reason: Fallback) -> &'static str {
    match reason {
        Fallback::Challenge => "This page looks like a bot-verification challenge",
        Fallback::JsShell => "This page appears to require JavaScript to render its content",
        Fallback::NavShell => {
            "This page appears to be a JavaScript app shell that only rendered navigation"
        }
    }
}

/// Decides whether a plain result should be re-rendered in the browser.
fn classify_fallback(status: u16, page: &HtmlPage) -> Option<Fallback> {
    let title = page.out.metadata.title.as_deref();
    if status == 403
        || status == 503
        || looks_like_bot_challenge(title, &page.out.markdown, &page.raw)
    {
        return Some(Fallback::Challenge);
    }
    if needs_javascript(status, &page.raw, page.stats.visible) {
        return Some(Fallback::JsShell);
    }
    if (200..400).contains(&status) && is_nav_only_shell(&page.raw, page.stats) {
        return Some(Fallback::NavShell);
    }
    None
}

/// Flags a render that produced no text at all while some of the page's
/// scripts or data requests failed: the page most likely could not build its
/// content (e.g. a CDN host that did not resolve). Renders with any text are
/// not flagged: optional scripts (analytics, widgets) fail often without
/// changing a page, and from the outside that can't be told apart from a
/// partial render, so partial renders go undetected.
fn incomplete_render_warning(failed_resources: usize, stats: VisibleStats) -> Option<String> {
    (failed_resources > 0 && stats.visible == 0).then(|| {
        format!(
            "The page rendered with no text and {failed_resources} of its script or data requests failed to load (for example, a host could not be resolved or was blocked by the network policy), so the content is probably missing. Retrying may help."
        )
    })
}

/// Chrome follows redirects on its own, so `max_redirects` 0 cannot stop a
/// browser render: say so when the render ended on another URL.
fn browser_redirect_warning(max_redirects: usize, source: &Url, final_url: &Url) -> Option<String> {
    let mut a = source.clone();
    let mut b = final_url.clone();
    a.set_fragment(None);
    b.set_fragment(None);
    (max_redirects == 0 && a != b).then(|| {
        format!(
            "The browser followed a redirect to {final_url}; --max-redirects 0 applies only to plain HTTP fetches."
        )
    })
}

/// Applies the fallback acceptance rules to a browser re-render.
fn accept_render(
    reason: Fallback,
    plain: &HtmlPage,
    rendered: &HtmlPage,
) -> std::result::Result<(), String> {
    let p = plain.stats.visible;
    let r = rendered.stats.visible;
    match reason {
        Fallback::Challenge => {
            if looks_like_bot_challenge(
                rendered.out.metadata.title.as_deref(),
                &rendered.out.markdown,
                &rendered.raw,
            ) {
                return Err("This page looks like a bot-verification challenge and the headless browser could not get past it; returned the plain HTTP result.".into());
            }
            if r > p.max(CHALLENGE_MIN_VISIBLE) {
                Ok(())
            } else {
                Err(format!(
                    "The headless browser was used because the server answered with an access challenge, but its result was rejected ({r} visible characters vs. {p}); returned the plain HTTP result."
                ))
            }
        }
        Fallback::JsShell => {
            if r as f64 >= RENDER_QUALITY_RATIO * p as f64 {
                Ok(())
            } else {
                Err(format!(
                    "This page appears to require JavaScript, but the rendered result was rejected because it contained less content than the plain HTTP result ({r} vs. {p} visible characters; possibly a consent wall or a partially loaded page)."
                ))
            }
        }
        Fallback::NavShell => {
            let prose = |s: VisibleStats| s.visible.saturating_sub(s.link_label);
            if prose(rendered.stats) > prose(plain.stats) {
                Ok(())
            } else {
                Err(
                    "This page appears to be a JavaScript app shell that only rendered navigation; the headless browser did not produce more content, so the plain HTTP result was returned."
                        .into(),
                )
            }
        }
    }
}

fn metadata(
    page: PageMetadata,
    source: &Url,
    final_url: &Url,
    status: u16,
    content_type: Option<String>,
    num_pages: Option<usize>,
    engine: EngineKind,
) -> Metadata {
    Metadata {
        page,
        source_url: source.to_string(),
        url: final_url.to_string(),
        status_code: status,
        content_type,
        num_pages,
        retry_after: None,
        waf_action: None,
        location: None,
        sitemap_lastmod: None,
        engine,
        credits_used: 0,
    }
}

struct HtmlDoc<'a> {
    source: &'a Url,
    final_url: &'a Url,
    status: u16,
    content_type: Option<String>,
    engine: EngineKind,
    page: HtmlPage,
    opts: &'a ScrapeOptions,
    warnings: Vec<String>,
    screenshot: Option<String>,
}

fn build_html_document(d: HtmlDoc<'_>) -> ScrapeOutcome {
    let HtmlPage { out, raw, .. } = d.page;
    let f = d.opts.formats;
    let mut warnings = d.warnings;
    warnings.extend(out.warnings);
    let links = out.links;
    let document = Document {
        markdown: f.markdown.then_some(out.markdown),
        html: if f.html {
            Some(out.html.unwrap_or_default())
        } else {
            None
        },
        raw_html: f.raw_html.then_some(raw),
        links: f.links.then(|| links.clone()),
        screenshot: if f.screenshot { d.screenshot } else { None },
        warning: join_warnings(&warnings),
        metadata: metadata(
            out.metadata,
            d.source,
            d.final_url,
            d.status,
            d.content_type,
            None,
            d.engine,
        ),
    };
    ScrapeOutcome { document, links }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thin_renders_with_failed_requests_are_flagged() {
        let stats = |visible| VisibleStats {
            visible,
            link_label: 0,
        };
        let w = incomplete_render_warning(3, stats(0)).unwrap();
        assert!(w.contains("3 of its script or data requests failed"), "{w}");
        // Any text at all (even a lone `# Country` heading), or nothing
        // failed: no warning.
        assert!(incomplete_render_warning(3, stats(8)).is_none());
        assert!(incomplete_render_warning(3, stats(5_000)).is_none());
        assert!(incomplete_render_warning(0, stats(0)).is_none());
    }

    #[test]
    fn browser_mode_parsing() {
        assert_eq!("auto".parse::<BrowserMode>(), Ok(BrowserMode::Auto));
        assert_eq!("OFF".parse::<BrowserMode>(), Ok(BrowserMode::Never));
        assert_eq!("never".parse::<BrowserMode>(), Ok(BrowserMode::Never));
        assert_eq!(" always ".parse::<BrowserMode>(), Ok(BrowserMode::Always));
        assert!("sometimes".parse::<BrowserMode>().is_err());
    }

    #[test]
    fn activity_tracking() {
        let a = Arc::new(Activity::default());
        assert!(!a.take_idle_after_work());
        {
            let _g = a.enter();
            assert_eq!(a.in_flight(), 1);
            assert!(!a.take_idle_after_work());
        }
        assert!(a.take_idle_after_work());
        assert!(!a.take_idle_after_work());
    }

    #[test]
    fn browser_redirect_warning_only_for_max_redirects_zero() {
        let u = |s: &str| Url::parse(s).unwrap();
        let w = browser_redirect_warning(0, &u("https://e.com/a"), &u("https://e.com/b")).unwrap();
        assert!(w.contains("https://e.com/b"), "{w}");
        assert!(
            browser_redirect_warning(10, &u("https://e.com/a"), &u("https://e.com/b")).is_none()
        );
        assert!(
            browser_redirect_warning(0, &u("https://e.com/a"), &u("https://e.com/a#x")).is_none()
        );
    }

    fn page(md: &str, raw: &str) -> HtmlPage {
        let out = HtmlOutput {
            markdown: md.to_string(),
            ..HtmlOutput::default()
        };
        HtmlPage {
            stats: visible_stats(md),
            out,
            raw: raw.to_string(),
        }
    }

    #[test]
    fn fallback_classification_and_acceptance() {
        let shell = page("", r#"<div id="root"></div><script src=a.js></script>"#);
        assert_eq!(classify_fallback(200, &shell), Some(Fallback::JsShell));
        assert_eq!(classify_fallback(403, &shell), Some(Fallback::Challenge));
        let normal = page(&"word ".repeat(500), "<p>text</p>");
        assert_eq!(classify_fallback(200, &normal), None);

        // JS shell: rendered must keep >= 80% of plain content.
        let plain = page(&"x".repeat(100), "");
        let good = page(&"y".repeat(80), "");
        let bad = page(&"y".repeat(79), "");
        assert!(accept_render(Fallback::JsShell, &plain, &good).is_ok());
        assert!(accept_render(Fallback::JsShell, &plain, &bad).is_err());

        // Challenge: rendered must exceed max(plain, 200) and not be a challenge.
        let plain = page("Just a moment...", "");
        let still = page(&format!("Just a moment... {}", "z".repeat(500)), "");
        let ok = page(&"z".repeat(201), "");
        let short = page(&"z".repeat(200), "");
        assert!(accept_render(Fallback::Challenge, &plain, &still).is_err());
        assert!(accept_render(Fallback::Challenge, &plain, &ok).is_ok());
        assert!(accept_render(Fallback::Challenge, &plain, &short).is_err());
    }
}
