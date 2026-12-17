//! HTTP v2 server integration tests.

mod common;

use common::{
    RawResponse, lastmod_site_router, raw_request, site_router, spawn_server, test_engine,
};
use localcrawl::jobs::JobStore;
use localcrawl::server::{BoundServer, ServerConfig, router};
use localcrawl::{BrowserMode, Engine, EngineConfig, NetworkPolicy};
use serde_json::Value;
use std::net::SocketAddr;
use std::time::Duration;

const JSON: (&str, &str) = ("Content-Type", "application/json");

async fn start(config: ServerConfig, engine: Engine) -> SocketAddr {
    let jobs = JobStore::new(config.job_ttl);
    spawn_server(router(engine, jobs, &config)).await
}

async fn default_server() -> SocketAddr {
    start(
        ServerConfig::new("127.0.0.1".parse().unwrap(), 3002),
        test_engine(),
    )
    .await
}

async fn post(addr: SocketAddr, path: &str, body: &str) -> RawResponse {
    raw_request(addr, "POST", path, &[JSON], Some(body)).await
}

async fn get(addr: SocketAddr, path: &str) -> RawResponse {
    raw_request(addr, "GET", path, &[], None).await
}

fn assert_error(r: &RawResponse, status: u16, code: &str) {
    assert_eq!(r.status, status, "{}", r.body);
    let v = r.json();
    assert_eq!(v["success"], false);
    assert_eq!(v["code"], code, "{}", r.body);
    assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));
}

async fn wait_for_job(addr: SocketAddr, path: &str) -> Value {
    for _ in 0..200 {
        let r = get(addr, path).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let v = r.json();
        if v["status"] != "scraping" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job did not finish");
}

#[tokio::test]
async fn health() {
    let addr = default_server().await;
    let r = get(addr, "/health").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    let v = r.json();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["engine"], "localcrawl");
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn host_allowlist() {
    let mut config = ServerConfig::new("127.0.0.1".parse().unwrap(), 3002);
    config.allowed_hosts = vec!["Crawler".into()];
    let addr = start(config, test_engine()).await;
    for host in [
        "localhost:3002",
        "127.0.0.1:3002",
        "[::1]:3002",
        "crawler:3002",
        "LOCALHOST",
    ] {
        let r = raw_request(addr, "GET", "/health", &[("Host", host)], None).await;
        assert_eq!(r.status, 200, "{host}");
    }
    for host in [
        "evil.example:3002",
        "",
        "127.0.0.2",
        "localhost.evil.example",
    ] {
        let r = raw_request(addr, "GET", "/health", &[("Host", host)], None).await;
        assert_error(&r, 403, "HOST_NOT_ALLOWED");
    }
}

#[tokio::test]
async fn bearer_token() {
    let mut config = ServerConfig::new("127.0.0.1".parse().unwrap(), 3002);
    config.token = Some("s3cret-token".into());
    let addr = start(config, test_engine()).await;
    let r = get(addr, "/health").await;
    assert_error(&r, 401, "UNAUTHORIZED");
    assert!(!r.body.contains("s3cret"));
    for bad in [
        "Bearer wrong",
        "Basic s3cret-token",
        "Bearer",
        "s3cret-token",
        "Bearer s3cret-token2",
    ] {
        let r = raw_request(addr, "GET", "/health", &[("Authorization", bad)], None).await;
        assert_error(&r, 401, "UNAUTHORIZED");
        assert!(!r.body.contains("s3cret"));
    }
    for good in [
        "Bearer s3cret-token",
        "bearer s3cret-token",
        "BEARER s3cret-token",
    ] {
        let r = raw_request(addr, "GET", "/health", &[("Authorization", good)], None).await;
        assert_eq!(r.status, 200, "{good}");
    }
}

#[tokio::test]
async fn non_loopback_bind_requires_token() {
    let config = ServerConfig::new("0.0.0.0".parse().unwrap(), 0);
    let err = BoundServer::bind(test_engine(), &config)
        .await
        .err()
        .unwrap();
    assert!(err.contains("token"), "{err}");
    let ok = BoundServer::bind(
        test_engine(),
        &ServerConfig::new("127.0.0.1".parse().unwrap(), 0),
    )
    .await;
    assert!(ok.is_ok());
}

#[tokio::test]
async fn json_only_and_csrf_guards() {
    let addr = default_server().await;
    let body = r#"{"url":"http://127.0.0.1:1/"}"#;
    let r = raw_request(
        addr,
        "POST",
        "/v2/scrape",
        &[("Content-Type", "text/plain")],
        Some(body),
    )
    .await;
    assert_error(&r, 415, "UNSUPPORTED_MEDIA_TYPE");
    let r = raw_request(addr, "POST", "/v2/scrape", &[], Some(body)).await;
    assert_error(&r, 415, "UNSUPPORTED_MEDIA_TYPE");
    let r = raw_request(
        addr,
        "POST",
        "/v2/scrape",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        Some("url=x"),
    )
    .await;
    assert_error(&r, 415, "UNSUPPORTED_MEDIA_TYPE");

    let r = raw_request(
        addr,
        "GET",
        "/health",
        &[("Origin", "https://evil.example")],
        None,
    )
    .await;
    assert_eq!(r.status, 403);
    assert!(r.header("access-control-allow-origin").is_none());
    let r = raw_request(
        addr,
        "GET",
        "/health",
        &[("Sec-Fetch-Site", "cross-site")],
        None,
    )
    .await;
    assert_eq!(r.status, 403);
    let r = raw_request(
        addr,
        "GET",
        "/health",
        &[("Sec-Fetch-Site", "same-origin")],
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    let r = raw_request(
        addr,
        "OPTIONS",
        "/v2/scrape",
        &[("Access-Control-Request-Method", "POST")],
        None,
    )
    .await;
    assert_eq!(r.status, 403);
    assert!(r.header("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn dot_segments_rejected_on_raw_socket() {
    let addr = default_server().await;
    for path in [
        "/v2/../health",
        "/./health",
        "/v2/%2e%2e/health",
        "/v2/crawl/..",
    ] {
        let r = get(addr, path).await;
        assert_error(&r, 400, "BAD_REQUEST");
    }
}

#[tokio::test]
async fn body_limit_and_bad_requests() {
    let addr = default_server().await;
    let big = format!(r#"{{"url":"{}"}}"#, "a".repeat(2 * 1024 * 1024 + 10));
    let r = post(addr, "/v2/scrape", &big).await;
    assert_error(&r, 413, "RESPONSE_TOO_LARGE");
    let r = post(addr, "/v2/scrape", "{not json").await;
    assert_error(&r, 400, "BAD_REQUEST");
    let r = post(addr, "/v2/scrape", r#"{"formats":["markdown"]}"#).await;
    assert_error(&r, 400, "BAD_REQUEST");
    let r = post(addr, "/v2/scrape", r#"{"url":"http://exa mple.com"}"#).await;
    assert_error(&r, 400, "BAD_REQUEST");
    let r = post(addr, "/v2/batch/scrape", r#"{"urls":[]}"#).await;
    assert_error(&r, 400, "BAD_REQUEST");
    let r = post(
        addr,
        "/v2/crawl",
        r#"{"url":"http://127.0.0.1:1/","includePaths":["("]}"#,
    )
    .await;
    assert_error(&r, 400, "BAD_REQUEST");
}

#[tokio::test]
async fn unknown_routes() {
    let addr = default_server().await;
    for (m, p) in [
        ("GET", "/nope"),
        ("GET", "/v2/scrape"),
        ("PUT", "/v2/crawl/x"),
        ("GET", "/v1/scrape"),
    ] {
        let r = raw_request(addr, m, p, &[], None).await;
        assert_error(&r, 404, "NOT_FOUND");
        assert!(r.json()["routes"].as_array().is_some_and(|a| a.len() == 9));
    }
    let r = get(addr, "/v2/crawl/00000000-0000-0000-0000-000000000000").await;
    assert_error(&r, 404, "JOB_NOT_FOUND");
    let r = raw_request(addr, "DELETE", "/v2/batch/scrape/nope", &[], None).await;
    assert_error(&r, 404, "JOB_NOT_FOUND");
}

#[tokio::test]
async fn scrape_endpoint() {
    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let target = format!("http://127.0.0.1:{}/docs/a", site.port());
    let body = format!(
        r#"{{"url":"{target}","formats":["markdown","links","html",{{"type":"rawHtml"}},"json"],"unknownField":true}}"#
    );
    let r = post(addr, "/v2/scrape", &body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    assert_eq!(v["success"], true);
    let d = &v["data"];
    assert!(d["markdown"].as_str().unwrap().starts_with("# Page A"));
    assert!(d["html"].as_str().unwrap().contains("<h1>Page A</h1>"));
    assert!(d["rawHtml"].as_str().unwrap().contains("<nav>"));
    assert!(
        d["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l.as_str().unwrap().ends_with("/docs/a/deep"))
    );
    assert!(d.get("screenshot").is_none());
    assert!(d["warning"].as_str().unwrap().contains("json"));
    let m = &d["metadata"];
    assert_eq!(m["title"], "Page A");
    assert_eq!(m["language"], "en");
    assert_eq!(m["sourceURL"], target);
    assert_eq!(m["url"], target);
    assert_eq!(m["statusCode"], 200);
    assert_eq!(m["contentType"], "text/html; charset=utf-8");
    assert_eq!(m["engine"], "local-fetch");
    assert_eq!(m["creditsUsed"], 0);

    // Default formats: markdown only.
    let r = post(addr, "/v2/scrape", &format!(r#"{{"url":"{target}"}}"#)).await;
    let d = &r.json()["data"];
    assert!(d.get("markdown").is_some());
    assert!(d.get("links").is_none() && d.get("html").is_none() && d.get("warning").is_none());

    // Plain text passthrough.
    let r = post(
        addr,
        "/v2/scrape",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/plain.txt","formats":["markdown","rawHtml"]}}"#,
            site.port()
        ),
    )
    .await;
    let d = &r.json()["data"];
    assert_eq!(d["markdown"], "just text");
    assert_eq!(d["rawHtml"], "just text");

    // Binary content.
    let r = post(
        addr,
        "/v2/scrape",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/docs/binary"}}"#,
            site.port()
        ),
    )
    .await;
    assert_error(&r, 415, "UNSUPPORTED_CONTENT_TYPE");

    // 404 pages are still scraped, with their status code.
    let r = post(
        addr,
        "/v2/scrape",
        &format!(r#"{{"url":"http://127.0.0.1:{}/missing"}}"#, site.port()),
    )
    .await;
    assert_eq!(r.json()["data"]["metadata"]["statusCode"], 404);
}

#[tokio::test]
async fn public_only_server_blocks_private_targets() {
    let site = spawn_server(site_router()).await;
    let engine = Engine::new(
        EngineConfig::new(NetworkPolicy::PublicOnly).with_browser_mode(BrowserMode::Never),
    )
    .unwrap();
    let addr = start(
        ServerConfig::new("127.0.0.1".parse().unwrap(), 3002),
        engine,
    )
    .await;
    for target in [
        format!("http://localhost:{}/docs/a", site.port()),
        format!("http://127.0.0.1:{}/docs/a", site.port()),
        "http://169.254.169.254/latest/meta-data".to_string(),
        "file:///etc/passwd".to_string(),
    ] {
        let r = post(addr, "/v2/scrape", &format!(r#"{{"url":"{target}"}}"#)).await;
        assert_error(&r, 403, "BLOCKED_TARGET");
    }
    let r = post(
        addr,
        "/v2/scrape",
        &format!(r#"{{"url":"http://localhost:{}/"}}"#, site.port()),
    )
    .await;
    assert!(!r.body.contains("127.0.0.1"), "{}", r.body);
    let r = post(
        addr,
        "/v2/crawl",
        &format!(r#"{{"url":"http://localhost:{}/"}}"#, site.port()),
    )
    .await;
    assert_error(&r, 403, "BLOCKED_TARGET");
}

#[tokio::test]
async fn map_endpoint() {
    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let r = post(
        addr,
        "/v2/map",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/docs/","search":"sitemap"}}"#,
            site.port()
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    assert_eq!(v["success"], true);
    assert_eq!(
        v["links"],
        serde_json::json!([{ "url": format!("http://127.0.0.1:{}/docs/from-sitemap", site.port()) }])
    );
}

#[tokio::test]
async fn crawl_job_lifecycle() {
    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let r = post(addr, "/v2/crawl", &format!(r#"{{"url":"http://127.0.0.1:{}/docs/","limit":10,"scrapeOptions":{{"formats":["markdown"]}}}}"#, site.port())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(
        v["url"],
        format!("http://127.0.0.1:{}/v2/crawl/{id}", addr.port())
    );
    let done = wait_for_job(addr, &format!("/v2/crawl/{id}")).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["completed"], 5);
    assert_eq!(done["total"], 5);
    assert_eq!(done["creditsUsed"], 0);
    assert!(done["expiresInSeconds"].as_u64().unwrap() > 3000);
    assert_eq!(done["data"].as_array().unwrap().len(), 5);
    assert_eq!(done["errors"][0]["code"], "UNSUPPORTED_CONTENT_TYPE");
    assert_eq!(done["truncated"], false);
    assert_eq!(done["notFetched"], 0);
    assert!(done["stopped"].is_null(), "{done}");
    // Batch routes do not see crawl jobs.
    let r = get(addr, &format!("/v2/batch/scrape/{id}")).await;
    assert_error(&r, 404, "JOB_NOT_FOUND");
    let r = raw_request(addr, "DELETE", &format!("/v2/crawl/{id}"), &[], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["status"], "completed");
}

#[tokio::test]
async fn crawl_cancellation() {
    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let r = post(
        addr,
        "/v2/crawl",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/slow/","ignoreRobotsTxt":true,"sitemap":"skip"}}"#,
            site.port()
        ),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let r = get(addr, &format!("/v2/crawl/{id}")).await;
    assert_eq!(r.json()["status"], "scraping");
    let r = raw_request(addr, "DELETE", &format!("/v2/crawl/{id}"), &[], None).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json(),
        serde_json::json!({ "success": true, "status": "cancelled" })
    );
    let r = get(addr, &format!("/v2/crawl/{id}")).await;
    assert_eq!(r.json()["status"], "cancelled");
    assert_eq!(r.json()["completed"], 0);
}

#[tokio::test]
async fn batch_job_lifecycle() {
    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let p = site.port();
    let r = post(
        addr,
        "/v2/batch/scrape",
        &format!(r#"{{"urls":["http://127.0.0.1:{p}/docs/a","http://127.0.0.1:{p}/docs/b","http://127.0.0.1:{p}/docs/binary","not a url"],"maxConcurrency":2,"formats":["links"]}}"#),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(
        v["url"],
        format!("http://127.0.0.1:{}/v2/batch/scrape/{id}", addr.port())
    );
    let done = wait_for_job(addr, &format!("/v2/batch/scrape/{id}")).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["total"], 4);
    assert_eq!(done["completed"], 2);
    assert_eq!(done["errors"].as_array().unwrap().len(), 2);
    for d in done["data"].as_array().unwrap() {
        assert!(d.get("links").is_some());
        assert!(d.get("markdown").is_none());
    }
    let r = raw_request(addr, "DELETE", &format!("/v2/batch/scrape/{id}"), &[], None).await;
    assert_eq!(r.status, 200);
}

#[tokio::test]
async fn jobs_expire_after_ttl() {
    let site = spawn_server(site_router()).await;
    let mut config = ServerConfig::new("127.0.0.1".parse().unwrap(), 3002);
    config.job_ttl = Duration::from_millis(2_000);
    let addr = start(config, test_engine()).await;
    let r = post(
        addr,
        "/v2/batch/scrape",
        &format!(r#"{{"urls":["http://127.0.0.1:{}/docs/a"]}}"#, site.port()),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let r = get(addr, &format!("/v2/batch/scrape/{id}")).await;
    assert_eq!(r.status, 200);
    tokio::time::sleep(Duration::from_millis(2_300)).await;
    let r = get(addr, &format!("/v2/batch/scrape/{id}")).await;
    assert_error(&r, 404, "JOB_NOT_FOUND");
    let r = raw_request(addr, "DELETE", &format!("/v2/batch/scrape/{id}"), &[], None).await;
    assert_error(&r, 404, "JOB_NOT_FOUND");
}

/// Crawl jobs report a limit that cut them short and a 429 that stopped
/// them (issues #10 and #1).
#[tokio::test]
async fn crawl_job_reports_truncation_and_429_stop() {
    use axum::http::{StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};

    let site = spawn_server(site_router()).await;
    let addr = default_server().await;
    let r = post(
        addr,
        "/v2/crawl",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/docs/","limit":2,"sitemap":"skip"}}"#,
            site.port()
        ),
    )
    .await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let done = wait_for_job(addr, &format!("/v2/crawl/{id}")).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["completed"], 2);
    assert_eq!(done["truncated"], true);
    assert!(done["notFetched"].as_u64().unwrap() >= 1, "{done}");

    async fn limited(uri: Uri) -> Response {
        match uri.path() {
            "/" => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html("Home", &["/a", "/b"]),
            )
                .into_response(),
            "/a" => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "120")],
                "slow down",
            )
                .into_response(),
            _ => (
                [(header::CONTENT_TYPE, "text/html")],
                common::page_html("Other", &[]),
            )
                .into_response(),
        }
    }
    let site = spawn_server(axum::Router::new().fallback(limited)).await;
    let r = post(addr, "/v2/crawl", &format!(r#"{{"url":"http://127.0.0.1:{}/","sitemap":"skip","ignoreRobotsTxt":true,"maxConcurrency":1}}"#, site.port())).await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let done = wait_for_job(addr, &format!("/v2/crawl/{id}")).await;
    assert_eq!(done["status"], "stopped", "{done}");
    assert_eq!(done["stopped"]["statusCode"], 429);
    assert_eq!(done["stopped"]["retryAfter"], "120");
    assert!(done["stopped"]["url"].as_str().unwrap().ends_with("/a"));
    assert_eq!(done["completed"], 1);
}

/// `/v2/map` link objects carry the sitemap's lastmod when it has one
/// (issue #3).
#[tokio::test]
async fn map_endpoint_includes_lastmod() {
    let site = spawn_server(lastmod_site_router()).await;
    let addr = default_server().await;
    let r = post(
        addr,
        "/v2/map",
        &format!(
            r#"{{"url":"http://127.0.0.1:{}/","sitemap":"only"}}"#,
            site.port()
        ),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v = r.json();
    let links = v["links"].as_array().unwrap();
    let a = links
        .iter()
        .find(|l| l["url"].as_str().unwrap().ends_with("/a"))
        .unwrap();
    assert_eq!(a["lastmod"], "2026-01-01T10:00:00+00:00");
    let b = links
        .iter()
        .find(|l| l["url"].as_str().unwrap().ends_with("/b"))
        .unwrap();
    assert!(b.get("lastmod").is_none(), "{b}");
}
