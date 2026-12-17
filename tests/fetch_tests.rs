//! Guarded fetcher integration tests against loopback mock servers.

mod common;

use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use common::spawn_server;
use futures::future::BoxFuture;
use localcrawl::ErrorCode;
use localcrawl::fetch::{FetchOptions, Fetcher};
use localcrawl::policy::{NetworkPolicy, Resolver};
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

fn ua() -> String {
    localcrawl::brand::default_user_agent()
}

fn fetcher(policy: NetworkPolicy) -> Fetcher {
    Fetcher::new(policy, &ua()).expect("fetcher")
}

fn opts() -> FetchOptions {
    FetchOptions::with_timeout(Duration::from_secs(10))
}

fn redirect_to(loc: &str) -> Response {
    (StatusCode::FOUND, [(header::LOCATION, loc.to_string())]).into_response()
}

async fn chain(Path(n): Path<u32>) -> Response {
    if n == 0 {
        "done".into_response()
    } else {
        redirect_to(&format!("/r/{}", n - 1))
    }
}

fn router() -> Router {
    Router::new()
        .route(
            "/latin1-header",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=iso-8859-1")],
                    Bytes::from_static(
                        b"<html><head><meta charset=\"windows-1251\"></head><body>caf\xe9</body></html>",
                    ),
                )
            }),
        )
        .route(
            "/latin1-meta",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    Bytes::from_static(
                        b"<html><head><meta charset=\"iso-8859-1\"></head><body>caf\xe9</body></html>",
                    ),
                )
            }),
        )
        .route("/r/{n}", get(chain))
        .route("/to-imds", get(|| async { redirect_to("http://169.254.169.254/latest/") }))
        .route("/to-file", get(|| async { redirect_to("file:///etc/passwd") }))
        .route("/loop", get(|| async { redirect_to("/loop") }))
        .route(
            "/huge-stream",
            get(|| async {
                let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
                let stream = futures::stream::iter(
                    (0..34).map(move |_| Ok::<_, Infallible>(chunk.clone())),
                );
                Response::new(Body::from_stream(stream))
            }),
        )
        .route(
            "/huge-cl",
            get(|| async { Bytes::from(vec![b'b'; 33 * 1024 * 1024]) }),
        )
        .route(
            "/headers",
            get(|headers: HeaderMap| async move {
                let get = |k: &str| {
                    headers
                        .get(k)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string()
                };
                format!(
                    "ua={}|accept={}|lang={}|x={}",
                    get("user-agent"),
                    get("accept"),
                    get("accept-language"),
                    get("x-custom")
                )
            }),
        )
        .route(
            "/refresh-instant",
            get(|| async {
                axum::response::Html(
                    r#"<html><head><meta http-equiv="refresh" content="0; url=/final"></head><body>redirecting</body></html>"#,
                )
            }),
        )
        .route(
            "/refresh-slow",
            get(|| async {
                axum::response::Html(
                    r#"<html><head><meta http-equiv="refresh" content="300; url=/final"></head><body>slow page</body></html>"#,
                )
            }),
        )
        .route(
            "/final",
            get(|| async { axum::response::Html("<html><body>final page</body></html>") }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "late"
            }),
        )
}

fn url(addr: SocketAddr, path: &str) -> Url {
    Url::parse(&format!("http://127.0.0.1:{}{}", addr.port(), path)).unwrap()
}

#[tokio::test]
async fn charset_precedence_header_then_meta() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let r = f
        .fetch(&url(addr, "/latin1-header"), &opts())
        .await
        .unwrap();
    assert!(r.text().contains("caf\u{e9}"));
    let r = f.fetch(&url(addr, "/latin1-meta"), &opts()).await.unwrap();
    assert!(r.text().contains("caf\u{e9}"));
}

#[tokio::test]
async fn default_headers_and_overrides() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let r = f.fetch(&url(addr, "/headers"), &opts()).await.unwrap();
    let t = r.text();
    assert!(t.contains("LocalCrawl/"), "{t}");
    assert!(t.contains("accept=text/html,application/xhtml+xml"), "{t}");
    assert!(t.contains("lang=en-US,en;q=0.9"), "{t}");

    let mut o = opts();
    o.headers = vec![
        ("Accept-Language".into(), "de-DE".into()),
        ("X-Custom".into(), "yes".into()),
        ("User-Agent".into(), "custom-agent".into()),
    ];
    let t = f.fetch(&url(addr, "/headers"), &o).await.unwrap().text();
    assert!(t.contains("lang=de-DE"), "{t}");
    assert!(t.contains("x=yes"), "{t}");
    assert!(t.contains("ua=custom-agent"), "{t}");
}

#[tokio::test]
async fn redirect_cap_is_ten_hops() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let ok = f.fetch(&url(addr, "/r/10"), &opts()).await.unwrap();
    assert_eq!(ok.text(), "done");
    assert!(ok.url.path().ends_with("/r/0"));
    let err = f.fetch(&url(addr, "/r/11"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
}

#[tokio::test]
async fn redirects_to_forbidden_targets_are_blocked() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let err = f.fetch(&url(addr, "/to-imds"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
    assert!(!err.message.contains("169.254"), "{err}");
    let err = f.fetch(&url(addr, "/to-file"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
    let err = f.fetch(&url(addr, "/loop"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
}

#[tokio::test]
async fn public_only_refuses_loopback() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::PublicOnly);
    let err = f.fetch(&url(addr, "/final"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget);
    let localhost = Url::parse(&format!("http://localhost:{}/final", addr.port())).unwrap();
    let err = f.fetch(&localhost, &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget);
}

struct MapResolver(SocketAddr);

impl Resolver for MapResolver {
    fn lookup(&self, _host: &str, port: u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        let ip = self.0.ip();
        Box::pin(async move { Ok(vec![SocketAddr::new(ip, port)]) })
    }
}

#[tokio::test]
async fn dns_answers_are_filtered_by_policy() {
    let addr = spawn_server(router()).await;
    let resolver = Arc::new(MapResolver(addr));
    // A public-looking hostname that resolves to loopback is refused...
    let guarded =
        Fetcher::with_resolver(NetworkPolicy::PublicOnly, &ua(), resolver.clone()).unwrap();
    let target = Url::parse(&format!("http://rebind.example:{}/final", addr.port())).unwrap();
    let err = guarded.fetch(&target, &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
    assert!(!err.message.contains("127.0.0.1"), "{err}");
    // ...but is reachable when private targets are allowed.
    let open = Fetcher::with_resolver(NetworkPolicy::AllowPrivate, &ua(), resolver).unwrap();
    let ok = open.fetch(&target, &opts()).await.unwrap();
    assert!(ok.text().contains("final page"));
}

#[tokio::test]
async fn body_cap_aborts_oversized_responses() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let err = f
        .fetch(&url(addr, "/huge-stream"), &opts())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ResponseTooLarge, "{err}");
    let err = f.fetch(&url(addr, "/huge-cl"), &opts()).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ResponseTooLarge, "{err}");
}

#[tokio::test]
async fn meta_refresh_followed_only_when_fast() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let r = f
        .fetch_page(&url(addr, "/refresh-instant"), &opts())
        .await
        .unwrap();
    assert_eq!(r.url.path(), "/final");
    assert!(r.text().contains("final page"));
    let r = f
        .fetch_page(&url(addr, "/refresh-slow"), &opts())
        .await
        .unwrap();
    assert_eq!(r.url.path(), "/refresh-slow");
}

#[tokio::test]
async fn timeouts_map_to_scrape_timeout() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let o = FetchOptions::with_timeout(Duration::from_millis(300));
    let err = f.fetch(&url(addr, "/slow"), &o).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ScrapeTimeout, "{err}");
}

#[tokio::test]
async fn transient_connection_drop_is_retried_once() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await;
            if n == 0 {
                // Drop the connection without answering: a transient failure.
                drop(sock);
                continue;
            }
            let body = "recovered";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let r = f.fetch(&url(addr, "/"), &opts()).await.unwrap();
    assert_eq!(r.text(), "recovered");
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
}

/// Answers with the request headers it received, one `name: value` per line.
async fn echo_headers(headers: HeaderMap) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{}: {}\n", k.as_str(), v.to_str().unwrap_or("")))
        .collect()
}

/// Redirect hops keep reqwest's behavior: credentials are dropped when the
/// origin changes, other caller headers stay, and Referer names the
/// previous hop.
#[tokio::test]
async fn redirect_hops_drop_credentials_across_origins() {
    let other = spawn_server(Router::new().route("/echo", get(echo_headers))).await;
    let to_other = format!("http://127.0.0.1:{}/echo", other.port());
    let addr = spawn_server(
        Router::new()
            .route("/same", get(|| async { redirect_to("/echo") }))
            .route("/cross", get(move || async move { redirect_to(&to_other) }))
            .route("/echo", get(echo_headers)),
    )
    .await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let mut o = opts();
    o.headers = vec![
        ("Authorization".into(), "Bearer secret".into()),
        ("Cookie".into(), "c=1".into()),
        ("X-Custom".into(), "kept".into()),
    ];
    let same = f.fetch(&url(addr, "/same"), &o).await.unwrap().text();
    assert!(same.contains("authorization: Bearer secret"), "{same}");
    assert!(same.contains("cookie: c=1"), "{same}");
    assert!(
        same.contains(&format!("referer: {}", url(addr, "/same"))),
        "{same}"
    );
    let cross = f.fetch(&url(addr, "/cross"), &o).await.unwrap().text();
    assert!(
        !cross.contains("authorization") && !cross.contains("cookie"),
        "{cross}"
    );
    assert!(cross.contains("x-custom: kept"), "{cross}");
    assert!(
        cross.contains(&format!("referer: {}", url(addr, "/cross"))),
        "{cross}"
    );
}

/// The timeout covers the whole redirect chain, not each hop.
#[tokio::test]
async fn one_timeout_covers_the_redirect_chain() {
    async fn slow(Path(n): Path<u32>) -> Response {
        tokio::time::sleep(Duration::from_millis(600)).await;
        if n == 0 {
            "done".into_response()
        } else {
            redirect_to(&format!("/slow/{}", n - 1))
        }
    }
    let addr = spawn_server(Router::new().route("/slow/{n}", get(slow))).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let start = std::time::Instant::now();
    let err = f
        .fetch(
            &url(addr, "/slow/3"),
            &FetchOptions::with_timeout(Duration::from_secs(1)),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ScrapeTimeout, "{err}");
    assert!(
        start.elapsed() < Duration::from_millis(2_500),
        "{:?}",
        start.elapsed()
    );
}

/// `max_redirects` caps the hops; 0 returns the redirect itself with its
/// Location and skips meta refresh too (issue #11).
#[tokio::test]
async fn max_redirects_caps_or_stops_following() {
    let addr = spawn_server(router()).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let ok = f.fetch(&url(addr, "/r/0"), &opts()).await.unwrap();
    assert!(ok.location.is_none());

    let mut o = opts();
    o.max_redirects = 0;
    let r = f.fetch(&url(addr, "/r/2"), &o).await.unwrap();
    assert_eq!(r.status, 302);
    assert_eq!(r.url.path(), "/r/2");
    assert_eq!(r.location.as_deref(), Some(url(addr, "/r/1").as_str()));
    let r = f
        .fetch_page(&url(addr, "/refresh-instant"), &o)
        .await
        .unwrap();
    assert_eq!(r.url.path(), "/refresh-instant");

    o.max_redirects = 1;
    let err = f.fetch(&url(addr, "/r/2"), &o).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::BlockedTarget, "{err}");
    assert!(err.message.contains("limit is 1"), "{err}");
    o.max_redirects = 2;
    assert_eq!(
        f.fetch(&url(addr, "/r/2"), &o).await.unwrap().text(),
        "done"
    );
}

/// With a robots guard, every redirect hop and meta-refresh target is
/// checked before it is requested (issue #11).
#[tokio::test]
async fn robots_guard_checks_every_redirect_hop() {
    use axum::extract::State;
    use axum::http::Uri;
    use localcrawl::crawl::robots::RobotsGuard;
    use std::sync::Mutex;

    type Log = Arc<Mutex<Vec<String>>>;
    async fn handler(State(log): State<Log>, uri: Uri) -> Response {
        log.lock().unwrap().push(uri.path().to_string());
        match uri.path() {
            "/robots.txt" => "User-agent: *\nDisallow: /*.pdf$\n".into_response(),
            "/a/" => (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/doc.pdf")]).into_response(),
            "/m" => (
                [(header::CONTENT_TYPE, "text/html")],
                r#"<html><head><meta http-equiv="refresh" content="0; url=/doc.pdf"></head></html>"#,
            )
                .into_response(),
            _ => ([(header::CONTENT_TYPE, "application/pdf")], "%PDF-1.4").into_response(),
        }
    }
    let log = Log::default();
    let addr = spawn_server(Router::new().fallback(handler).with_state(log.clone())).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let mut o = opts();
    o.robots = Some(Arc::new(RobotsGuard::new(f.clone(), "LocalCrawl")));
    for start in ["/a/", "/m"] {
        let err = f.fetch_page(&url(addr, start), &o).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::RobotsBlocked, "{err}");
        assert_eq!(
            err.blocked_url.as_deref(),
            Some(url(addr, "/doc.pdf").as_str())
        );
    }
    assert!(
        !log.lock().unwrap().iter().any(|p| p == "/doc.pdf"),
        "{:?}",
        log.lock().unwrap()
    );
    // robots.txt was fetched once for both checks.
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|p| *p == "/robots.txt")
            .count(),
        1
    );
    // Without a guard the hop is followed.
    let r = f.fetch_page(&url(addr, "/a/"), &opts()).await.unwrap();
    assert_eq!(r.url.path(), "/doc.pdf");
}

/// A raw UTF-8 Location is followed, as reqwest did.
#[tokio::test]
async fn utf8_location_is_followed() {
    use axum::http::{HeaderValue, Uri};
    async fn handler(uri: Uri) -> Response {
        match uri.path() {
            "/utf8" => (
                StatusCode::FOUND,
                [(
                    header::LOCATION,
                    HeaderValue::from_bytes("/café".as_bytes()).unwrap(),
                )],
            )
                .into_response(),
            "/caf%C3%A9" => "done".into_response(),
            p => (StatusCode::NOT_FOUND, p.to_string()).into_response(),
        }
    }
    let addr = spawn_server(Router::new().fallback(handler)).await;
    let f = fetcher(NetworkPolicy::AllowPrivate);
    let r = f.fetch(&url(addr, "/utf8"), &opts()).await.unwrap();
    assert_eq!((r.status, r.text().as_str()), (200, "done"));
    let mut o = opts();
    o.max_redirects = 0;
    let r = f.fetch(&url(addr, "/utf8"), &o).await.unwrap();
    assert_eq!(
        r.location.as_deref(),
        Some(url(addr, "/caf%C3%A9").as_str())
    );
}
