//! Crawl & map integration tests against a loopback mock site.

mod common;

use common::{TempDir, lastmod_site_router, page_html, site_router, spawn_server, test_engine};
use localcrawl::crawl::export::{file_name, write_page};
use localcrawl::crawl::scope::ScopeOptions;
use localcrawl::crawl::{CrawlEvent, CrawlOptions, MapOptions, SitemapMode, crawl, map};
use std::collections::BTreeSet;

fn paths(urls: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    urls.into_iter()
        .map(|u| url::Url::parse(&u).unwrap().path().to_string())
        .collect()
}

#[tokio::test]
async fn crawl_scope_robots_sitemaps_and_errors() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/", addr.port());
    let mut streamed = 0;
    let mut totals = Vec::new();
    let result = crawl(&engine, &seed, &CrawlOptions::default(), |ev| match ev {
        CrawlEvent::Page(_) => streamed += 1,
        CrawlEvent::Total(t) => totals.push(t),
        _ => {}
    })
    .await
    .unwrap();

    let got = paths(result.pages.iter().map(|d| d.metadata.url.clone()));
    let want: BTreeSet<String> = [
        "/docs/",
        "/docs/a",
        "/docs/a/deep",
        "/docs/b",
        "/docs/from-sitemap",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(got, want);
    assert_eq!(streamed, 5);
    assert!(!totals.is_empty());
    assert_eq!(
        paths(result.robots_blocked.clone()),
        ["/docs/secret".to_string()].into_iter().collect()
    );
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].url.ends_with("/docs/binary"));
    assert_eq!(result.errors[0].code, "UNSUPPORTED_CONTENT_TYPE");
    let home = result
        .pages
        .iter()
        .find(|d| d.metadata.url.ends_with("/docs/"))
        .unwrap();
    assert_eq!(home.metadata.page.title.as_deref(), Some("Docs Home"));
    assert!(home.markdown.as_deref().unwrap().contains("# Docs Home"));
}

#[tokio::test]
async fn failed_pages_do_not_consume_the_limit() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/", addr.port());
    let opts = CrawlOptions {
        limit: 4,
        sitemap: SitemapMode::Skip,
        concurrency: 1,
        ..CrawlOptions::default()
    };
    let result = crawl(&engine, &seed, &opts, |_| {}).await.unwrap();
    // /docs/, a, b, binary (fails), then deep: 4 successes despite one error.
    assert_eq!(result.pages.len(), 4);
    assert_eq!(result.errors.len(), 1);
}

#[tokio::test]
async fn depth_limit_sitemap_only_and_ignore_robots() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/", addr.port());

    let shallow = CrawlOptions {
        max_depth: Some(0),
        sitemap: SitemapMode::Skip,
        ..CrawlOptions::default()
    };
    let r = crawl(&engine, &seed, &shallow, |_| {}).await.unwrap();
    assert_eq!(
        paths(r.pages.iter().map(|d| d.metadata.url.clone())).len(),
        1
    );

    let only = CrawlOptions {
        sitemap: SitemapMode::Only,
        ..CrawlOptions::default()
    };
    let r = crawl(&engine, &seed, &only, |_| {}).await.unwrap();
    assert_eq!(
        paths(r.pages.iter().map(|d| d.metadata.url.clone())),
        ["/docs/from-sitemap".to_string()].into_iter().collect()
    );

    let ignore = CrawlOptions {
        ignore_robots: true,
        sitemap: SitemapMode::Skip,
        max_depth: Some(1),
        ..CrawlOptions::default()
    };
    let r = crawl(&engine, &seed, &ignore, |_| {}).await.unwrap();
    assert!(r.robots_blocked.is_empty());
    assert!(
        r.pages
            .iter()
            .any(|d| d.metadata.url.ends_with("/docs/secret"))
    );
}

#[tokio::test]
async fn include_exclude_and_entire_domain() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/", addr.port());
    let opts = CrawlOptions {
        sitemap: SitemapMode::Skip,
        scope: ScopeOptions {
            entire_domain: true,
            exclude_paths: vec!["^/docs/a".into()],
            ..ScopeOptions::default()
        },
        ..CrawlOptions::default()
    };
    let r = crawl(&engine, &seed, &opts, |_| {}).await.unwrap();
    let got = paths(r.pages.iter().map(|d| d.metadata.url.clone()));
    assert!(got.contains("/docs-old"));
    assert!(got.contains("/blog/post"));
    assert!(!got.contains("/docs/a"));
    assert!(!got.contains("/docs/a/deep"));

    let bad = CrawlOptions {
        scope: ScopeOptions {
            include_paths: vec!["[unclosed".into()],
            ..ScopeOptions::default()
        },
        ..CrawlOptions::default()
    };
    let err = crawl(&engine, &seed, &bad, |_| {}).await.unwrap_err();
    assert_eq!(err.code, localcrawl::ErrorCode::BadRequest);
}

#[tokio::test]
async fn map_combines_page_links_and_sitemaps() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/", addr.port());
    let urls = |found: localcrawl::crawl::MapResult| -> Vec<String> {
        found.links.into_iter().map(|l| l.url).collect()
    };
    let links = urls(map(&engine, &seed, &MapOptions::default()).await.unwrap());
    let base = format!("http://127.0.0.1:{}", addr.port());
    assert_eq!(links[0], format!("{base}/docs"));
    assert!(links.contains(&format!("{base}/docs/a")));
    assert!(links.contains(&format!("{base}/docs/b")));
    assert!(links.contains(&format!("{base}/blog/outside")));
    assert!(links.contains(&format!("{base}/docs/from-sitemap")));
    assert!(!links.iter().any(|l| l.contains("other.invalid")));
    assert!(!links.iter().any(|l| l.contains('#')));
    let unique: BTreeSet<&String> = links.iter().collect();
    assert_eq!(unique.len(), links.len());

    let searched = map(
        &engine,
        &seed,
        &MapOptions {
            search: Some("SITEMAP".into()),
            ..MapOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(urls(searched), vec![format!("{base}/docs/from-sitemap")]);

    let limited = map(
        &engine,
        &seed,
        &MapOptions {
            limit: 2,
            sitemap: SitemapMode::Skip,
            ..MapOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(limited.links.len(), 2);
}

#[tokio::test]
async fn export_writes_front_matter_files() {
    let addr = spawn_server(site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/docs/a/deep", addr.port());
    let r = crawl(
        &engine,
        &seed,
        &CrawlOptions {
            sitemap: SitemapMode::Skip,
            ..CrawlOptions::default()
        },
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(r.pages.len(), 1);
    let dir = TempDir::new("export");
    let f = write_page(dir.path(), &r.pages[0]).unwrap();
    let url = format!("http://127.0.0.1:{}/docs/a/deep", addr.port());
    assert_eq!(f.file_name, file_name(&url));
    assert!(
        f.file_name
            .starts_with(&format!("127.0.0.1_{}_docs_a_deep-", addr.port())),
        "{}",
        f.file_name
    );
    let text = std::fs::read_to_string(dir.path().join(&f.file_name)).unwrap();
    assert!(
        text.starts_with(&format!(
            "---\nurl: \"{url}\"\ntitle: \"Deep Page\"\nstatusCode: 200\n---\n\n# Deep Page"
        )),
        "{text}"
    );
}

/// Pages finish in a different order on each run; exported file names must
/// not depend on that order (issue #7).
#[tokio::test]
async fn export_file_names_do_not_depend_on_crawl_order() {
    use axum::extract::State;
    use axum::http::{Uri, header};
    use axum::response::IntoResponse;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn handler(State(reverse): State<Arc<AtomicBool>>, uri: Uri) -> impl IntoResponse {
        let path = uri.path().to_string();
        let n: u64 = path
            .trim_matches('/')
            .strip_prefix("p")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        // Run 1 finishes p0 first; run 2 finishes p7 first.
        let rank = if reverse.load(Ordering::SeqCst) {
            7 - n
        } else {
            n
        };
        tokio::time::sleep(std::time::Duration::from_millis(rank * 40)).await;
        let links: Vec<String> = (0..8).map(|i| format!("/p{i}")).collect();
        let links: Vec<&str> = links.iter().map(String::as_str).collect();
        (
            [(header::CONTENT_TYPE, "text/html")],
            page_html(
                &format!("Page {path}"),
                if path == "/" { &links } else { &[] },
            ),
        )
    }

    let reverse = Arc::new(AtomicBool::new(false));
    let router = axum::Router::new()
        .fallback(handler)
        .with_state(reverse.clone());
    let addr = spawn_server(router).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = CrawlOptions {
        sitemap: SitemapMode::Skip,
        concurrency: 8,
        ..CrawlOptions::default()
    };
    let mut runs = Vec::new();
    for rev in [false, true] {
        reverse.store(rev, Ordering::SeqCst);
        let dir = TempDir::new("export-order");
        let r = crawl(&engine, &seed, &opts, |_| {}).await.unwrap();
        let order: Vec<String> = r.pages.iter().map(|d| d.metadata.url.clone()).collect();
        let mut names: Vec<String> = r
            .pages
            .iter()
            .map(|d| write_page(dir.path(), d).unwrap().file_name)
            .collect();
        names.sort();
        runs.push((order, names));
    }
    assert_ne!(
        runs[0].0, runs[1].0,
        "the two runs should finish in a different order"
    );
    assert_eq!(runs[0].1.len(), 9);
    assert_eq!(runs[0].1, runs[1].1);
}

/// Resolves every name to loopback (keeping the requested port).
struct LoopbackResolver;

impl localcrawl::policy::Resolver for LoopbackResolver {
    fn lookup(
        &self,
        _host: &str,
        port: u16,
    ) -> futures::future::BoxFuture<'static, std::io::Result<Vec<std::net::SocketAddr>>> {
        Box::pin(async move { Ok(vec![std::net::SocketAddr::from(([127, 0, 0, 1], port))]) })
    }
}

#[tokio::test]
async fn external_origins_are_checked_against_their_own_robots() {
    use axum::http::{Uri, header};
    use axum::response::IntoResponse;

    async fn partner(uri: Uri) -> axum::response::Response {
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /private\n".into_response(),
            p => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html(&format!("Partner {p}"), &[]),
            )
                .into_response(),
        }
    }
    let partner_addr = spawn_server(axum::Router::new().fallback(partner)).await;
    let public = format!("http://partner.test:{}/public", partner_addr.port());
    let private = format!("http://partner.test:{}/private", partner_addr.port());
    // The blocked link comes first, so it is checked while the limit is full.
    let links = [private.clone(), public.clone()];
    let home = move || {
        let links = links.clone();
        async move {
            let refs: Vec<&str> = links.iter().map(String::as_str).collect();
            (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html("Home", &refs),
            )
        }
    };
    // The seed's own rules must not leak onto the partner origin.
    let home_robots = || async { "User-agent: *\nDisallow: /public\n" };
    let home_addr = spawn_server(
        axum::Router::new()
            .route("/", axum::routing::get(home))
            .route("/robots.txt", axum::routing::get(home_robots)),
    )
    .await;

    let engine = localcrawl::Engine::with_resolver(
        localcrawl::EngineConfig::new(localcrawl::NetworkPolicy::AllowPrivate)
            .with_browser_mode(localcrawl::BrowserMode::Never),
        std::sync::Arc::new(LoopbackResolver),
    )
    .unwrap();
    let opts = CrawlOptions {
        limit: 2,
        sitemap: SitemapMode::Skip,
        scope: ScopeOptions {
            allow_external: true,
            ..ScopeOptions::default()
        },
        ..CrawlOptions::default()
    };
    let seed = format!("http://127.0.0.1:{}/", home_addr.port());
    let result = crawl(&engine, &seed, &opts, |_| {}).await.unwrap();
    let got: BTreeSet<String> = result
        .pages
        .iter()
        .map(|d| d.metadata.url.clone())
        .collect();
    // The blocked URL did not use up the limit of 2.
    assert_eq!(got, BTreeSet::from([seed.clone(), public]));
    assert_eq!(result.robots_blocked, vec![private]);
}

#[tokio::test]
async fn redirects_to_returned_pages_are_not_duplicated() {
    use axum::http::{StatusCode, Uri, header};
    use axum::response::IntoResponse;

    async fn site(uri: Uri) -> axum::response::Response {
        let html = |title: &str, links: &[&str]| {
            (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html(title, links),
            )
                .into_response()
        };
        let redirect = |to: &'static str| {
            (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, to)]).into_response()
        };
        match uri.path() {
            "/" => html("Home", &["/home", "/old", "/a", "/b"]),
            "/home" => redirect("/"),
            "/old" => redirect("/a"),
            "/a" => html("Page A", &[]),
            "/b" => html("Page B", &[]),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }
    let addr = spawn_server(axum::Router::new().fallback(site)).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = CrawlOptions {
        // Duplicates must not use up the limit: 3 distinct pages fit.
        limit: 3,
        sitemap: SitemapMode::Skip,
        ..CrawlOptions::default()
    };
    let mut streamed = Vec::new();
    let result = crawl(&engine, &seed, &opts, |ev| {
        if let CrawlEvent::Page(d) = ev {
            streamed.push(d.metadata.url.clone());
        }
    })
    .await
    .unwrap();
    let urls: Vec<String> = result
        .pages
        .iter()
        .map(|d| d.metadata.url.clone())
        .collect();
    assert_eq!(urls.len(), 3, "{urls:?}");
    assert_eq!(
        paths(urls),
        BTreeSet::from(["/".into(), "/a".into(), "/b".into()])
    );
    assert_eq!(streamed.len(), 3);
}

/// Requests seen by a mock site, in order.
type RequestLog = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// A site whose sitemap lists `/p/00` .. `/p/{n-1}`. `/p/01` answers 429
/// with `Retry-After: 60` when `with_429` is set; every request is logged.
async fn sitemap_site(n: usize, with_429: bool) -> (std::net::SocketAddr, RequestLog) {
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};

    #[derive(Clone)]
    struct Site {
        n: usize,
        with_429: bool,
        log: RequestLog,
    }

    async fn handler(State(site): State<Site>, uri: Uri, headers: HeaderMap) -> Response {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_string();
        let path = uri.path().to_string();
        site.log.lock().unwrap().push(path.clone());
        match path.as_str() {
            "/robots.txt" => "User-agent: *\nAllow: /\n".into_response(),
            "/sitemap.xml" => {
                let urls: String = (0..site.n)
                    .map(|i| format!("<url><loc>http://{host}/p/{i:02}</loc></url>"))
                    .collect();
                (
                    [(header::CONTENT_TYPE, "application/xml")],
                    format!("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{urls}</urlset>"),
                )
                    .into_response()
            }
            "/p/01" if site.with_429 => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "60")],
                "Too many requests",
            )
                .into_response(),
            p if p.starts_with("/p/") => (
                [(header::CONTENT_TYPE, "text/html")],
                page_html(&format!("Page {p}"), &[]),
            )
                .into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    let log = RequestLog::default();
    let router = axum::Router::new().fallback(handler).with_state(Site {
        n,
        with_429,
        log: log.clone(),
    });
    (spawn_server(router).await, log)
}

fn page_requests(log: &RequestLog) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|p| p.starts_with("/p/"))
        .cloned()
        .collect()
}

/// A 429 stops the crawl: no new request after it, and the result says why
/// (issue #1).
#[tokio::test]
async fn crawl_stops_on_429() {
    let (addr, log) = sitemap_site(20, true).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = CrawlOptions {
        sitemap: SitemapMode::Only,
        concurrency: 1,
        ..CrawlOptions::default()
    };
    let result = crawl(&engine, &seed, &opts, |_| {}).await.unwrap();
    assert_eq!(page_requests(&log), ["/p/00", "/p/01"]);
    let stop = result.stopped.expect("the crawl should report the stop");
    assert!(stop.url.ends_with("/p/01"), "{}", stop.url);
    assert_eq!(stop.status_code, 429);
    assert_eq!(stop.retry_after.as_deref(), Some("60"));
    // The 429 response is not returned as a page, and nothing was cut short
    // by the limit.
    assert_eq!(
        paths(result.pages.iter().map(|d| d.metadata.url.clone())),
        BTreeSet::from(["/p/00".into()])
    );
    assert!(!result.truncated);
}

/// Reaching the limit with URLs still queued is reported (issue #10).
#[tokio::test]
async fn crawl_reports_truncation_at_the_limit() {
    let (addr, _log) = sitemap_site(30, false).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = |limit| CrawlOptions {
        limit,
        sitemap: SitemapMode::Only,
        concurrency: 1,
        ..CrawlOptions::default()
    };
    let cut = crawl(&engine, &seed, &opts(10), |_| {}).await.unwrap();
    assert_eq!(cut.pages.len(), 10);
    assert!(cut.truncated);
    assert_eq!(cut.not_fetched, 20);
    assert!(cut.stopped.is_none());

    let whole = crawl(&engine, &seed, &opts(30), |_| {}).await.unwrap();
    assert_eq!(whole.pages.len(), 30);
    assert!(!whole.truncated);
    assert_eq!(whole.not_fetched, 0);
}

/// The robots.txt group follows the User-Agent the requests carry, or an
/// explicit robots agent (issue #5).
#[tokio::test]
async fn robots_group_follows_the_user_agent() {
    use axum::http::{Uri, header};
    use axum::response::{IntoResponse, Response};

    async fn handler(uri: Uri) -> Response {
        match uri.path() {
            "/robots.txt" => "User-agent: my-crawler\nDisallow: /x/\n\nUser-agent: LocalCrawl\nDisallow: /lc/\n\nUser-agent: *\nDisallow: /star/\n".into_response(),
            p => (
                [(header::CONTENT_TYPE, "text/html")],
                page_html(&format!("Page {p}"), if p == "/" { &["/x/page", "/lc/page", "/star/page"] } else { &[] }),
            )
                .into_response(),
        }
    }
    let addr = spawn_server(axum::Router::new().fallback(handler)).await;
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = CrawlOptions {
        sitemap: SitemapMode::Skip,
        ..CrawlOptions::default()
    };
    let engine = |ua: Option<&str>, robots_agent: Option<&str>| {
        let mut config = localcrawl::EngineConfig::new(localcrawl::NetworkPolicy::AllowPrivate)
            .with_browser_mode(localcrawl::BrowserMode::Never);
        if let Some(ua) = ua {
            config.user_agent = ua.to_string();
        }
        config.robots_agent = robots_agent.map(str::to_string);
        localcrawl::Engine::new(config).unwrap()
    };
    let blocked = |r: &localcrawl::crawl::CrawlResult| paths(r.robots_blocked.clone());
    let set = |v: &[&str]| {
        v.iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<String>>()
    };

    // Default User-Agent: the LocalCrawl group.
    let r = crawl(&engine(None, None), &seed, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(blocked(&r), set(&["/lc/page"]));
    // A crawler named in a "compatible" comment gets its own group.
    let ua = "Mozilla/5.0 (compatible; my-crawler/1.0)";
    let r = crawl(&engine(Some(ua), None), &seed, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(blocked(&r), set(&["/x/page"]));
    // A User-Agent that names no crawler gets only the * group.
    let r = crawl(&engine(Some("curl/8.5.0"), None), &seed, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(blocked(&r), set(&["/star/page"]));
    // An explicit robots agent wins over the User-Agent.
    let r = crawl(&engine(Some(ua), Some("LocalCrawl")), &seed, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(blocked(&r), set(&["/lc/page"]));
}

/// Pages listed in a sitemap carry its lastmod, in crawl and map results
/// (issue #3).
#[tokio::test]
async fn sitemap_lastmod_reaches_pages_and_map() {
    use std::collections::BTreeMap;
    let addr = spawn_server(lastmod_site_router()).await;
    let engine = test_engine();
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let path = |u: &str| url::Url::parse(u).unwrap().path().to_string();
    let want: BTreeMap<String, Option<String>> = BTreeMap::from([
        ("/".into(), Some("2026-02-02".into())),
        ("/a".into(), Some("2026-01-01T10:00:00+00:00".into())),
        ("/b".into(), None),
        ("/linked".into(), None),
    ]);

    let r = crawl(&engine, &seed, &CrawlOptions::default(), |_| {})
        .await
        .unwrap();
    let got: BTreeMap<String, Option<String>> = r
        .pages
        .iter()
        .map(|d| (path(&d.metadata.url), d.metadata.sitemap_lastmod.clone()))
        .collect();
    assert_eq!(got, want);

    let links = map(&engine, &seed, &MapOptions::default())
        .await
        .unwrap()
        .links;
    let got: BTreeMap<String, Option<String>> = links
        .into_iter()
        .map(|l| (path(&l.url), l.lastmod))
        .collect();
    assert_eq!(got, want);
}

/// Redirect hops are checked against the robots.txt of the origin they
/// lead to, before they are requested (issue #11).
#[tokio::test]
async fn crawl_checks_robots_on_redirect_hops() {
    use axum::extract::State;
    use axum::http::{StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};

    type Log = std::sync::Arc<std::sync::Mutex<Vec<String>>>;
    async fn other(State(log): State<Log>, uri: Uri) -> Response {
        log.lock().unwrap().push(uri.path().to_string());
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /page\n".into_response(),
            _ => (
                [(header::CONTENT_TYPE, "text/html")],
                page_html("Other", &[]),
            )
                .into_response(),
        }
    }
    #[derive(Clone)]
    struct Site {
        log: Log,
        other: String,
    }
    async fn main_site(State(s): State<Site>, uri: Uri) -> Response {
        s.log.lock().unwrap().push(uri.path().to_string());
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /*.pdf$\n".into_response(),
            "/a/" => (
                StatusCode::MOVED_PERMANENTLY,
                [(header::LOCATION, "/doc.pdf")],
            )
                .into_response(),
            "/ext" => (
                StatusCode::FOUND,
                [(header::LOCATION, format!("{}/page", s.other))],
            )
                .into_response(),
            "/doc.pdf" => ([(header::CONTENT_TYPE, "application/pdf")], "%PDF-1.4").into_response(),
            _ => (
                [(header::CONTENT_TYPE, "text/html")],
                page_html("Home", &["/a/", "/ext"]),
            )
                .into_response(),
        }
    }
    let other_log = Log::default();
    let other_addr = spawn_server(
        axum::Router::new()
            .fallback(other)
            .with_state(other_log.clone()),
    )
    .await;
    let log = Log::default();
    let site = Site {
        log: log.clone(),
        other: format!("http://127.0.0.1:{}", other_addr.port()),
    };
    let addr = spawn_server(
        axum::Router::new()
            .fallback(main_site)
            .with_state(site.clone()),
    )
    .await;
    let seed = format!("http://127.0.0.1:{}/", addr.port());
    let opts = CrawlOptions {
        sitemap: SitemapMode::Skip,
        ..CrawlOptions::default()
    };
    let r = crawl(&test_engine(), &seed, &opts, |_| {}).await.unwrap();
    let blocked: BTreeSet<String> = r.robots_blocked.iter().cloned().collect();
    assert_eq!(
        blocked,
        BTreeSet::from([
            format!("http://127.0.0.1:{}/doc.pdf", addr.port()),
            format!("{}/page", site.other)
        ])
    );
    assert_eq!(
        paths(r.pages.iter().map(|d| d.metadata.url.clone())),
        BTreeSet::from(["/".to_string()])
    );
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(
        !log.lock().unwrap().iter().any(|p| p == "/doc.pdf"),
        "{:?}",
        log.lock().unwrap()
    );
    assert_eq!(*other_log.lock().unwrap(), ["/robots.txt"]);

    // A seed that redirects to another origin obeys that origin's rules.
    let seed_to_other = format!("http://127.0.0.1:{}/ext", addr.port());
    let r = crawl(&test_engine(), &seed_to_other, &opts, |_| {}).await;
    let r = r.unwrap();
    assert_eq!(r.robots_blocked, [format!("{}/page", site.other)]);
    assert!(!other_log.lock().unwrap().iter().any(|p| p == "/page"));

    // --ignore-robots follows the hop.
    let ignore = CrawlOptions {
        ignore_robots: true,
        ..opts.clone()
    };
    let r = crawl(&test_engine(), &seed, &ignore, |_| {}).await.unwrap();
    assert!(r.robots_blocked.is_empty());
    assert!(log.lock().unwrap().iter().any(|p| p == "/doc.pdf"));
}
