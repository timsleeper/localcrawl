//! Shared helpers for integration tests: loopback mock servers and a raw
//! HTTP/1.1 client (so request paths are sent verbatim, unnormalized).
#![allow(dead_code)]

use axum::Router;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Serves `router` on an ephemeral loopback port and returns its address.
pub async fn spawn_server(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

/// A parsed raw HTTP response.
#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl RawResponse {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", self.body))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Sends one raw HTTP/1.1 request with `Connection: close` and reads the response.
pub async fn raw_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> RawResponse {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
        req.push_str(&format!("Host: 127.0.0.1:{}\r\n", addr.port()));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    // Write concurrently with reading: a server may answer (e.g. 413) and
    // close before the whole body was sent.
    let (mut rd, mut wr) = stream.into_split();
    let writer = tokio::spawn(async move {
        let _ = wr.write_all(req.as_bytes()).await;
        wr
    });
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match rd.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) if !buf.is_empty() => break,
            Err(e) => panic!("read: {e}"),
        }
    }
    drop(writer.await);
    parse_response(&buf)
}

fn parse_response(buf: &[u8]) -> RawResponse {
    let text = String::from_utf8_lossy(buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    let body = if chunked {
        dechunk(body)
    } else {
        body.to_string()
    };
    RawResponse {
        status,
        headers,
        body,
    }
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size_line, rest)) = s.split_once("\r\n") {
        let size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
        if size == 0 || rest.len() < size {
            break;
        }
        out.push_str(&rest[..size]);
        s = rest[size..].trim_start_matches("\r\n");
    }
    out
}

/// A unique temporary directory removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "localcrawl-test-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).expect("mkdir");
        TempDir(p)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Prose filler so pages comfortably pass content heuristics.
pub fn prose(seed: &str) -> String {
    format!(
        "{seed} explains the topic in plain words so that readers can follow along. \
         It covers background, motivation and a worked example, then closes with a \
         short summary that repeats the key points for {seed}."
    )
}

/// A simple HTML page with a title, prose and links.
pub fn page_html(title: &str, links: &[&str]) -> String {
    let anchors: String = links
        .iter()
        .map(|l| format!("<li><a href=\"{l}\">link to {l}</a></li>"))
        .collect();
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><title>{title}</title></head><body>\
         <nav><a href=\"/\">Home</a></nav><main><h1>{title}</h1><p>{}</p><p>{}</p>\
         <ul>{anchors}</ul></main></body></html>",
        prose(title),
        prose(&format!("{title} part two"))
    )
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).expect("gzip");
    enc.finish().expect("gzip")
}

/// Mock documentation site used by crawl, map, server and MCP tests.
///
/// * `/robots.txt` disallows `/docs/secret` and lists a sitemap index.
/// * The sitemap index points at a gzipped URL set.
/// * `/docs/` links to in-scope, out-of-scope, asset, robots-blocked,
///   duplicate and failing (binary) URLs.
pub fn site_router() -> Router {
    use axum::http::{HeaderMap, StatusCode, Uri, header};
    use axum::response::{IntoResponse, Response};

    async fn handler(uri: Uri, headers: HeaderMap) -> Response {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_string();
        let html = |body: String| {
            ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
        };
        match uri.path() {
            "/robots.txt" => (
                [(header::CONTENT_TYPE, "text/plain")],
                format!(
                    "User-agent: *\nDisallow: /docs/secret\n\nSitemap: http://{host}/sitemap_index.xml\n"
                ),
            )
                .into_response(),
            "/sitemap_index.xml" => (
                [(header::CONTENT_TYPE, "application/xml")],
                format!(
                    "<?xml version=\"1.0\"?><sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\
                     <sitemap><loc>http://{host}/sitemap-docs.xml.gz</loc></sitemap></sitemapindex>"
                ),
            )
                .into_response(),
            "/sitemap-docs.xml.gz" => (
                [(header::CONTENT_TYPE, "application/gzip")],
                gzip(
                    format!(
                        "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\
                         <url><loc>http://{host}/docs/from-sitemap</loc></url>\
                         <url><loc>http://{host}/blog/outside</loc></url></urlset>"
                    )
                    .as_bytes(),
                ),
            )
                .into_response(),
            "/docs/" => html(page_html(
                "Docs Home",
                &[
                    "a",
                    "b#frag",
                    "b/",
                    "secret",
                    "/docs-old",
                    "/blog/post",
                    "img.png",
                    "http://other.invalid/x",
                    "binary",
                    "a",
                ],
            )),
            "/docs/a" => html(page_html("Page A", &["/docs/a/deep", "/docs/"])),
            "/docs/a/deep" => html(page_html("Deep Page", &[])),
            "/docs/b" | "/docs/b/" => html(page_html("Page B", &[])),
            "/docs/from-sitemap" => html(page_html("From Sitemap", &[])),
            "/docs/secret" => html(page_html("Secret", &[])),
            "/docs-old" => html(page_html("Old Docs", &[])),
            "/blog/post" | "/blog/outside" => html(page_html("Blog", &[])),
            "/docs/binary" => (
                [(header::CONTENT_TYPE, "application/octet-stream")],
                vec![0u8, 1, 2, 3, 255, 254],
            )
                .into_response(),
            "/slow/" => {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                html(page_html("Slow", &["a"]))
            }
            "/plain.txt" => (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "just text",
            )
                .into_response(),
            _ => (StatusCode::NOT_FOUND, html(page_html("Not Found", &[]))).into_response(),
        }
    }
    Router::new().fallback(handler)
}

/// Site whose sitemap gives `lastmod` for `/` and `/a` but not `/b`;
/// `/` also links to `/linked`, which is not in the sitemap.
pub fn lastmod_site_router() -> Router {
    use axum::http::{HeaderMap, Uri, header};
    use axum::response::{IntoResponse, Response};

    async fn handler(uri: Uri, headers: HeaderMap) -> Response {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_string();
        match uri.path() {
            "/robots.txt" => "User-agent: *\nAllow: /\n".into_response(),
            "/sitemap.xml" => (
                [(header::CONTENT_TYPE, "application/xml")],
                format!(
                    "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\
                     <url><loc>http://{host}/</loc><lastmod>2026-02-02</lastmod></url>\
                     <url><loc>http://{host}/a</loc><lastmod>2026-01-01T10:00:00+00:00</lastmod></url>\
                     <url><loc>http://{host}/b</loc></url></urlset>"
                ),
            )
                .into_response(),
            p => (
                [(header::CONTENT_TYPE, "text/html")],
                page_html(&format!("Page {p}"), if p == "/" { &["/linked"] } else { &[] }),
            )
                .into_response(),
        }
    }
    Router::new().fallback(handler)
}

/// An engine for loopback mock servers: private targets allowed, no browser.
pub fn test_engine() -> localcrawl::Engine {
    localcrawl::Engine::new(
        localcrawl::EngineConfig::new(localcrawl::NetworkPolicy::AllowPrivate)
            .with_browser_mode(localcrawl::BrowserMode::Never),
    )
    .expect("engine")
}

/// Two-page PDF: page 1 says "Quarterly results improved", page 2 is
/// empty (counts as scanned); title "Annual Report".
pub fn pdf_fixture() -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
    let mut kids = Vec::new();
    for text in ["Quarterly results improved", ""] {
        let ops = if text.is_empty() {
            vec![]
        } else {
            vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 18.into()]),
                Operation::new("Td", vec![72.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(text)]),
                Operation::new("ET", vec![]),
            ]
        };
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        kids.push(Object::from(page));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let info = doc.add_object(dictionary! { "Title" => Object::string_literal("Annual Report") });
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}
