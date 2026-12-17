//! Real headless-browser smoke tests. They need an installed Chromium-family
//! browser, so they are ignored by default: run with
//! `cargo test --test browser_tests -- --ignored`.

mod common;

use axum::Router;
use axum::http::header;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use common::spawn_server;
use localcrawl::model::{Formats, ScrapeOptions};
use localcrawl::{BrowserMode, Engine, EngineConfig, NetworkPolicy};
use std::time::Duration;

const SPA: &str = r#"<!DOCTYPE html><html><head><title>Shell</title></head><body>
<div id="root"></div>
<script>
setTimeout(function () {
  var root = document.getElementById('root');
  var h = document.createElement('h1'); h.textContent = 'Rendered by JavaScript';
  root.appendChild(h);
  for (var i = 0; i < 5; i++) {
    var p = document.createElement('p');
    p.textContent = 'Paragraph ' + i + ' was produced on the client after a short delay, long enough to need settlement.';
    root.appendChild(p);
  }
  fetch('/api').then(function (r) { return r.text(); }).then(function (t) {
    var p = document.createElement('p'); p.textContent = 'API says: ' + t; root.appendChild(p);
  });
}, 150);
</script></body></html>"#;

const SHADOW: &str = r#"<!DOCTYPE html><html><head><title>Shadow</title></head><body>
<main><h1>Host page</h1><x-card></x-card></main>
<script>
class XCard extends HTMLElement {
  constructor() { super(); const r = this.attachShadow({ mode: 'open' });
    r.innerHTML = '<p>Text inside an open shadow root that should be flattened into the output.</p>'; }
}
customElements.define('x-card', XCard);
</script></body></html>"#;

const SUBRESOURCE: &str = r#"<!DOCTYPE html><html><head><title>Probe</title></head><body>
<main><h1>Probe</h1><p id="out">pending</p></main>
<script>
fetch('http://169.254.169.254/latest/meta-data/')
  .then(function () { document.getElementById('out').textContent = 'metadata reachable'; })
  .catch(function () { document.getElementById('out').textContent = 'metadata request was refused by the guard proxy'; });
</script></body></html>"#;

const JS_NAV: &str = r#"<!DOCTYPE html><html><head><title>Nav</title></head><body>
<script>location.href = 'http://169.254.169.254/latest/meta-data/';</script></body></html>"#;

/// An app whose bundle lives on a host that does not resolve.
const NEEDS_CDN: &str = r#"<!DOCTYPE html><html><head><title>App</title></head><body>
<div id="root"></div>
<script src="http://cdn.localcrawl-test.invalid/app.js"></script>
</body></html>"#;

/// A short but complete page whose optional CDN script fails to load.
const SHORT_WITH_FAILED_SCRIPT: &str = r#"<!DOCTYPE html><html><head><title>Terms</title></head><body>
<main><h1>Terms of business</h1><p><a href="/terms.pdf">Download the terms (PDF)</a></p></main>
<script src="http://cdn.localcrawl-test.invalid/widget.js"></script>
</body></html>"#;

/// Keeps mutating the DOM, so it never settles.
const BUSY: &str = r#"<!DOCTYPE html><html><head><title>Busy</title></head><body>
<p id="t">tick</p>
<script>setInterval(() => { document.getElementById('t').textContent += ' tick'; }, 50);</script>
</body></html>"#;

async fn site() -> std::net::SocketAddr {
    let router = Router::new()
        .route("/probe", get(|| async { Html(SUBRESOURCE) }))
        .route("/busy", get(|| async { Html(BUSY) }))
        .route("/needs-cdn", get(|| async { Html(NEEDS_CDN) }))
        .route(
            "/short-failed-script",
            get(|| async { Html(SHORT_WITH_FAILED_SCRIPT) }),
        )
        .route(
            "/report.pdf",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/pdf")],
                    common::pdf_fixture(),
                )
                    .into_response()
            }),
        )
        .route("/jsnav", get(|| async { Html(JS_NAV) }))
        .route("/spa", get(|| async { Html(SPA) }))
        .route("/shadow", get(|| async { Html(SHADOW) }))
        .route(
            "/api",
            get(|| async {
                ([(header::CONTENT_TYPE, "text/plain")], "hello from api").into_response()
            }),
        );
    spawn_server(router).await
}

fn engine(mode: BrowserMode) -> Engine {
    let mut cfg = EngineConfig::new(NetworkPolicy::AllowPrivate).with_browser_mode(mode);
    cfg.trace = std::env::var_os("LOCALCRAWL_TRACE").is_some();
    Engine::new(cfg).unwrap()
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn renders_spa_in_auto_mode_and_takes_screenshot() {
    let addr = site().await;
    let e = engine(BrowserMode::Auto);
    let url = format!("http://127.0.0.1:{}/spa", addr.port());
    let doc = e.scrape(&url, &ScrapeOptions::default()).await.unwrap();
    let md = doc.markdown.clone().unwrap();
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-browser"
    );
    assert!(md.contains("# Rendered by JavaScript"), "{md}");
    assert!(md.contains("API says: hello from api"), "{md}");

    let opts = ScrapeOptions {
        formats: Formats {
            markdown: true,
            screenshot: true,
            ..Formats::default()
        },
        timeout: Duration::from_secs(30),
        ..ScrapeOptions::default()
    };
    let doc = e.scrape(&url, &opts).await.unwrap();
    let shot = doc.screenshot.unwrap();
    assert!(
        shot.starts_with("data:image/png;base64,iVBOR"),
        "{}",
        &shot[..40]
    );
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn flattens_open_shadow_roots() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let url = format!("http://127.0.0.1:{}/shadow", addr.port());
    let doc = e.scrape(&url, &ScrapeOptions::default()).await.unwrap();
    let md = doc.markdown.unwrap();
    assert!(md.contains("Text inside an open shadow root"), "{md}");
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn proxy_blocks_metadata_navigation() {
    let e = engine(BrowserMode::Always);
    let err = e
        .scrape(
            "http://169.254.169.254/latest/meta-data/",
            &ScrapeOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, localcrawl::ErrorCode::BlockedTarget);
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn proxy_confines_subresources_and_js_navigation() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let doc = e
        .scrape(
            &format!("http://127.0.0.1:{}/probe", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    let md = doc.markdown.unwrap();
    assert!(md.contains("refused by the guard proxy"), "{md}");

    let err = e
        .scrape(
            &format!("http://127.0.0.1:{}/jsnav", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        localcrawl::ErrorCode::BlockedTarget,
        "{}",
        err.message
    );
    assert!(!err.message.contains("169.254"), "{}", err.message);
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn pdf_in_always_mode_uses_the_document_pipeline() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let url = format!("http://127.0.0.1:{}/report.pdf", addr.port());
    let doc = e.scrape(&url, &ScrapeOptions::default()).await.unwrap();
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-pdf"
    );
    assert_eq!(doc.markdown.as_deref(), Some("Quarterly results improved"));

    let opts = ScrapeOptions {
        formats: Formats {
            markdown: true,
            screenshot: true,
            ..Formats::default()
        },
        ..ScrapeOptions::default()
    };
    let doc = e.scrape(&url, &opts).await.unwrap();
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-pdf"
    );
    assert!(doc.screenshot.is_none());
    assert!(doc.warning.unwrap().contains("Screenshot skipped"));
    e.shutdown().await;
}

/// Open page targets once nothing should be rendering (polls up to `within`).
async fn settles_to(e: &Engine, baseline: usize, within: Duration) -> usize {
    let until = tokio::time::Instant::now() + within;
    loop {
        let n = e.browser_pool().open_page_count().await.unwrap_or(0);
        if n <= baseline || tokio::time::Instant::now() >= until {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn cancelled_renders_close_their_tabs_promptly() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let ready = format!("http://127.0.0.1:{}/spa", addr.port());
    e.scrape(&ready, &ScrapeOptions::default()).await.unwrap();
    let baseline = e.browser_pool().open_page_count().await.unwrap();

    // More renders than tabs, of a page that never settles (each would take
    // the full 10 s settle budget), all abandoned by their callers after 1 s.
    let busy = format!("http://127.0.0.1:{}/busy", addr.port());
    let opts = ScrapeOptions::default();
    let renders =
        (0..8).map(|_| tokio::time::timeout(Duration::from_secs(1), e.scrape(&busy, &opts)));
    for r in futures::future::join_all(renders).await {
        assert!(r.is_err(), "render should still have been running");
    }
    let left = settles_to(&e, baseline, Duration::from_secs(3)).await;
    assert_eq!(left, baseline, "abandoned renders left tabs open");

    let doc = e.scrape(&ready, &ScrapeOptions::default()).await.unwrap();
    assert!(doc.markdown.unwrap().contains("Rendered by JavaScript"));
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn shutdown_never_relaunches_the_browser() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let busy = format!("http://127.0.0.1:{}/busy", addr.port());
    // 8 renders for 6 tabs: two are queued when the pool shuts down.
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let (e, url) = (e.clone(), busy.clone());
            tokio::spawn(async move { e.scrape(&url, &ScrapeOptions::default()).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(e.browser_pool().is_running().await);
    e.shutdown().await;
    for t in tasks {
        let r = tokio::time::timeout(Duration::from_secs(15), t)
            .await
            .expect("render finished after shutdown")
            .unwrap();
        assert!(r.is_err(), "render should fail once the pool is shut down");
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !e.browser_pool().is_running().await,
        "browser relaunched after shutdown"
    );
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn empty_render_after_failed_script_is_flagged() {
    let addr = site().await;
    let e = engine(BrowserMode::Auto);
    let url = format!("http://127.0.0.1:{}/needs-cdn", addr.port());
    let doc = e.scrape(&url, &ScrapeOptions::default()).await.unwrap();
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-browser"
    );
    let w = doc.warning.expect("incomplete-render warning");
    assert!(w.contains("1 of its script or data requests failed"), "{w}");

    // A page that rendered fine carries no such warning.
    let spa = format!("http://127.0.0.1:{}/spa", addr.port());
    let doc = e.scrape(&spa, &ScrapeOptions::default()).await.unwrap();
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
    e.shutdown().await;
}

#[tokio::test]
#[ignore = "requires an installed Chrome/Chromium/Edge"]
async fn short_page_with_a_failed_optional_script_is_not_flagged() {
    let addr = site().await;
    let e = engine(BrowserMode::Always);
    let url = format!("http://127.0.0.1:{}/short-failed-script", addr.port());
    let doc = e.scrape(&url, &ScrapeOptions::default()).await.unwrap();
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-browser"
    );
    assert!(
        doc.markdown
            .as_deref()
            .unwrap_or("")
            .contains("Terms of business"),
        "{:?}",
        doc.markdown
    );
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
    e.shutdown().await;
}
