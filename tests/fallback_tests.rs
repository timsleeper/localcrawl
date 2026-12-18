//! Browser-fallback decisions when no browser is available.
//! Browser discovery is disabled so results do not depend on the machine.

mod common;

use axum::Router;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use common::{page_html, spawn_server};
use localcrawl::model::{Formats, ScrapeOptions};
use localcrawl::{BrowserMode, Engine, EngineConfig, ErrorCode, NetworkPolicy};
use std::time::Duration;

fn site() -> Router {
    async fn handler(uri: Uri) -> Response {
        let html = |s: String| ([(header::CONTENT_TYPE, "text/html")], s).into_response();
        match uri.path() {
            "/spa" => html(
                r#"<!DOCTYPE html><html><head><title>App</title><script src="/main.js"></script></head><body><div id="root"></div></body></html>"#.into(),
            ),
            "/challenge" => (
                StatusCode::SERVICE_UNAVAILABLE,
                html("<html><head><title>Just a moment...</title></head><body><p>Checking your browser before accessing the site.</p></body></html>".into()),
            )
                .into_response(),
            "/forbidden" => (StatusCode::FORBIDDEN, html(page_html("Forbidden", &[]))).into_response(),
            "/empty" => html(
                r#"<!DOCTYPE html><html><head><title>App</title></head><body><div id="app"></div></body></html>"#.into(),
            ),
            "/empty-404" => (StatusCode::NOT_FOUND, html("<html><body></body></html>".into())).into_response(),
            "/nav" => {
                let items: String = (0..60)
                    .map(|i| format!("<li><a href='/section/{i}'>Documentation section number {i}</a></li>"))
                    .collect();
                html(format!(
                    "<!DOCTYPE html><html><head><title>Docs</title></head><body><div id='root'><ul>{items}</ul><p>Loading.</p></div></body></html>"
                ))
            }
            _ => html(page_html("Static", &[])),
        }
    }
    Router::new().fallback(handler)
}

fn engine(mode: BrowserMode) -> Engine {
    let mut cfg = EngineConfig::new(NetworkPolicy::AllowPrivate).with_browser_mode(mode);
    cfg.discover_browser = false;
    Engine::new(cfg).unwrap()
}

/// A page with no scripts and no text gets no JavaScript warning, but with
/// rendering off the caller is told that nothing was extracted (issue #4).
#[tokio::test]
async fn empty_page_warns_with_browser_never() {
    let addr = spawn_server(site()).await;
    let url = format!("http://127.0.0.1:{}/empty", addr.port());
    let doc = engine(BrowserMode::Never)
        .scrape(&url, &ScrapeOptions::default())
        .await
        .unwrap();
    assert_eq!(doc.markdown.as_deref(), Some(""));
    let w = doc.warning.expect("empty-page warning");
    assert!(w.contains("No text"), "{w}");
    assert!(w.contains("--browser never"), "{w}");

    // Auto mode would not render a page without scripts either, so it
    // stays quiet, and so does an empty error page.
    let doc = engine(BrowserMode::Auto)
        .scrape(&url, &ScrapeOptions::default())
        .await
        .unwrap();
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
    let doc = engine(BrowserMode::Never)
        .scrape(
            &format!("http://127.0.0.1:{}/empty-404", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
}

#[tokio::test]
async fn js_shell_without_browser_warns() {
    let addr = spawn_server(site()).await;
    let url = format!("http://127.0.0.1:{}/spa", addr.port());
    let doc = engine(BrowserMode::Auto)
        .scrape(&url, &ScrapeOptions::default())
        .await
        .unwrap();
    let w = doc.warning.expect("missing-browser warning");
    assert!(w.contains("require JavaScript"), "{w}");
    assert!(w.contains("LOCALCRAWL_CHROME_PATH"), "{w}");
    assert_eq!(
        serde_json::to_value(doc.metadata.engine).unwrap(),
        "local-fetch"
    );

    // With rendering turned off, the warning names the cause, not a
    // missing browser (issue #4).
    let doc = engine(BrowserMode::Never)
        .scrape(&url, &ScrapeOptions::default())
        .await
        .unwrap();
    let w = doc.warning.expect("browser-off warning");
    assert!(w.contains("require JavaScript"), "{w}");
    assert!(w.contains("--browser never"), "{w}");
    assert!(!w.contains("LOCALCRAWL_CHROME_PATH"), "{w}");
    let doc = engine(BrowserMode::Never)
        .scrape(
            &format!("http://127.0.0.1:{}/challenge", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    assert!(doc.warning.unwrap().contains("bot-verification"));

    let static_url = format!("http://127.0.0.1:{}/static", addr.port());
    for mode in [BrowserMode::Auto, BrowserMode::Never] {
        let doc = engine(mode)
            .scrape(&static_url, &ScrapeOptions::default())
            .await
            .unwrap();
        assert!(doc.warning.is_none(), "{:?}", doc.warning);
    }
    let doc = engine(BrowserMode::Never)
        .scrape(
            &format!("http://127.0.0.1:{}/forbidden", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
}

#[tokio::test]
async fn challenge_pages_warn_but_plain_403_does_not() {
    let addr = spawn_server(site()).await;
    let e = engine(BrowserMode::Auto);
    let doc = e
        .scrape(
            &format!("http://127.0.0.1:{}/challenge", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(doc.metadata.status_code, 503);
    assert!(doc.warning.unwrap().contains("bot-verification"));
    let doc = e
        .scrape(
            &format!("http://127.0.0.1:{}/forbidden", addr.port()),
            &ScrapeOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(doc.metadata.status_code, 403);
    assert!(doc.warning.is_none(), "{:?}", doc.warning);
}

#[tokio::test]
async fn always_mode_and_screenshots_need_a_browser() {
    let addr = spawn_server(site()).await;
    let url = format!("http://127.0.0.1:{}/static", addr.port());
    let err = engine(BrowserMode::Always)
        .scrape(&url, &ScrapeOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoBrowser);
    assert_eq!(err.code.http_status(), 501);

    let shot_only = ScrapeOptions {
        formats: Formats {
            screenshot: true,
            ..Formats::default()
        },
        ..ScrapeOptions::default()
    };
    let err = engine(BrowserMode::Auto)
        .scrape(&url, &shot_only)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NoBrowser);

    let with_markdown = ScrapeOptions {
        formats: Formats {
            screenshot: true,
            markdown: true,
            ..Formats::default()
        },
        wait_for: Duration::from_millis(500),
        ..ScrapeOptions::default()
    };
    let doc = engine(BrowserMode::Auto)
        .scrape(&url, &with_markdown)
        .await
        .unwrap();
    assert!(doc.screenshot.is_none());
    assert!(doc.markdown.unwrap().starts_with("# Static"));
    let w = doc.warning.unwrap();
    assert!(w.contains("Screenshot skipped"), "{w}");
    assert!(w.contains("waitFor ignored"), "{w}");
}

/// --plain-links must not hide a navigation-only shell from the fallback
/// check, which counts link text.
#[tokio::test]
async fn nav_shell_is_detected_with_plain_links() {
    let addr = spawn_server(site()).await;
    let url = format!("http://127.0.0.1:{}/nav", addr.port());
    for plain_links in [false, true] {
        let opts = ScrapeOptions {
            only_main_content: false,
            plain_links,
            ..ScrapeOptions::default()
        };
        let doc = engine(BrowserMode::Auto).scrape(&url, &opts).await.unwrap();
        let w = doc.warning.unwrap_or_default();
        assert!(
            w.contains("only rendered navigation"),
            "plain_links={plain_links}: {w}"
        );
        assert_eq!(
            doc.markdown.as_deref().unwrap().contains("]("),
            !plain_links
        );
    }
}
