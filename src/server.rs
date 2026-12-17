//! Local HTTP v2 REST API (`localcrawl serve`).
//!
//! Routing is done by hand inside a single handler so the security gate runs
//! before *every* request, including unknown routes, and sees the raw path.

use crate::api::{
    as_object, parse_batch_request, parse_crawl_request, parse_map_request, required_string,
};
use crate::brand;
use crate::crawl::map;
use crate::engine::Engine;
use crate::error::{Error, ErrorCode};
use crate::jobs::{JobKind, JobStore, start_batch, start_crawl};
use crate::model::ScrapeOptions;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde_json::{Value, json};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// Maximum request body for JSON endpoints.
pub const MAX_REQUEST_BODY: usize = 2 * 1024 * 1024;
pub const DEFAULT_PORT: u16 = 3002;
/// Oversized bodies up to this size are drained before answering 413.
const MAX_DRAIN_BYTES: usize = 16 * 1024 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

pub const ROUTES: &[&str] = &[
    "GET /health",
    "POST /v2/scrape",
    "POST /v2/map",
    "POST /v2/crawl",
    "GET /v2/crawl/{id}",
    "DELETE /v2/crawl/{id}",
    "POST /v2/batch/scrape",
    "GET /v2/batch/scrape/{id}",
    "DELETE /v2/batch/scrape/{id}",
];

/// Server settings.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: IpAddr,
    pub port: u16,
    pub token: Option<String>,
    pub allowed_hosts: Vec<String>,
    pub job_ttl: Duration,
}

impl ServerConfig {
    pub fn new(bind: IpAddr, port: u16) -> Self {
        ServerConfig {
            bind,
            port,
            token: None,
            allowed_hosts: Vec::new(),
            job_ttl: crate::jobs::DEFAULT_JOB_TTL,
        }
    }
}

/// `--host` value: an IP literal or `localhost`.
pub fn parse_bind_host(s: &str) -> Result<IpAddr, String> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let t = t
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .unwrap_or(t);
    t.parse::<IpAddr>()
        .map_err(|_| format!("invalid --host '{s}': expected an IP address or 'localhost'"))
}

/// Refuses non-loopback binds without a non-empty token.
pub fn validate_bind(bind: IpAddr, token: Option<&str>) -> Result<(), String> {
    let has_token = token.is_some_and(|t| !t.trim().is_empty());
    if !bind.is_loopback() && !has_token {
        return Err(format!(
            "refusing to listen on non-loopback address {bind} without a bearer token: pass --token <SECRET> or set {}",
            brand::ENV_TOKEN
        ));
    }
    Ok(())
}

/// Constant-time byte comparison (no early exit, length folded in).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u64;
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= u64::from(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Host header → bare lowercase host (port and IPv6 brackets stripped).
pub fn host_from_header(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    let host = if let Some(rest) = v.strip_prefix('[') {
        rest.split(']').next()?.to_string()
    } else if v.matches(':').count() > 1 {
        // Bare IPv6 without brackets.
        v.to_string()
    } else {
        v.split(':').next()?.to_string()
    };
    let host = host.trim().to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether a path has `.` or `..` segments (also percent-encoded).
pub fn has_dot_segment(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    path.split('/').any(|seg| {
        let s = seg.to_ascii_lowercase().replace("%2e", ".");
        s == "." || s == ".."
    })
}

struct AppState {
    engine: Engine,
    jobs: Arc<JobStore>,
    token: Option<String>,
    allowed_hosts: Vec<String>,
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut resp = (status, body.to_string()).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn error_response(e: &Error) -> Response {
    let status = StatusCode::from_u16(e.code.http_status()).unwrap_or(StatusCode::BAD_GATEWAY);
    json_response(status, &e.envelope())
}

fn not_found() -> Response {
    let mut body = Error::new(
        ErrorCode::NotFound,
        format!("route not found; supported routes: {}", ROUTES.join(", ")),
    )
    .envelope();
    body["routes"] = json!(ROUTES);
    json_response(StatusCode::NOT_FOUND, &body)
}

impl AppState {
    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(host_from_header)
        else {
            return false;
        };
        self.allowed_hosts.contains(&host)
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some(expected) = &self.token else {
            return true;
        };
        let Some(value) = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
        else {
            return false;
        };
        let presented = match value.get(..7) {
            Some(scheme) if scheme.eq_ignore_ascii_case("bearer ") => &value[7..],
            _ => return false,
        };
        constant_time_eq(presented.trim().as_bytes(), expected.as_bytes())
    }
}

fn cross_site(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::ORIGIN) {
        return true;
    }
    match headers.get("sec-fetch-site").and_then(|h| h.to_str().ok()) {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "same-origin" | "none"
        ),
        None => false,
    }
}

/// The security gate. Returns a rejection response if any check fails.
fn gate(state: &AppState, req: &Request) -> Option<Response> {
    let headers = req.headers();
    if !state.host_allowed(headers) {
        return Some(error_response(&Error::new(
            ErrorCode::HostNotAllowed,
            "Host header is not allowed (use localhost/127.0.0.1 or add --allowed-host)",
        )));
    }
    if !state.authorized(headers) {
        let mut resp = error_response(&Error::new(
            ErrorCode::Unauthorized,
            "missing or invalid bearer token",
        ));
        resp.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return Some(resp);
    }
    if req.method() == Method::OPTIONS || cross_site(headers) {
        return Some(error_response(&Error::new(
            ErrorCode::HostNotAllowed,
            "cross-site and CORS preflight requests are not allowed",
        )));
    }
    if req.method() == Method::POST {
        let json_ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|ct| {
                ct.trim_start()
                    .to_ascii_lowercase()
                    .starts_with("application/json")
            });
        if !json_ct {
            return Some(error_response(&Error::new(
                ErrorCode::UnsupportedMediaType,
                "POST requests must use Content-Type: application/json",
            )));
        }
    }
    let raw_path = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or_else(|| req.uri().path());
    if has_dot_segment(raw_path) {
        return Some(error_response(&Error::bad_request(
            "paths with '.' or '..' segments are not allowed",
        )));
    }
    None
}

async fn read_json(req: Request) -> Result<Value, Response> {
    let too_large = || {
        error_response(&Error::too_large(format!(
            "request body exceeds the {} byte limit",
            MAX_REQUEST_BODY
        )))
    };
    let declared = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|len| len > MAX_DRAIN_BYTES) {
        return Err(too_large());
    }
    // Oversized bodies are drained (bounded in size and time) before the 413
    // is sent, so clients still writing the body reliably receive it instead
    // of a connection reset.
    let mut stream = req.into_body().into_data_stream();
    let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    let mut buf: Vec<u8> = Vec::new();
    let mut total = 0usize;
    loop {
        let next = match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(n) => n,
            Err(_) if total > MAX_REQUEST_BODY => break,
            Err(_) => {
                return Err(error_response(&Error::timeout(
                    "timed out reading the request body",
                )));
            }
        };
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| {
            error_response(&Error::bad_request(format!(
                "could not read request body: {e}"
            )))
        })?;
        total += chunk.len();
        if total > MAX_DRAIN_BYTES {
            break;
        }
        if total <= MAX_REQUEST_BODY {
            buf.extend_from_slice(&chunk);
        }
    }
    if total > MAX_REQUEST_BODY {
        return Err(too_large());
    }
    serde_json::from_slice::<Value>(&buf)
        .map_err(|e| error_response(&Error::bad_request(format!("invalid JSON body: {e}"))))
}

fn base_url(headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1");
    format!("http://{host}")
}

async fn dispatch(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Some(rejection) = gate(&state, &req) {
        return rejection;
    }
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let base = base_url(req.headers());
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();

    match (method.as_str(), segments.as_slice()) {
        ("GET", ["health"]) => json_response(
            StatusCode::OK,
            &json!({ "status": "ok", "engine": brand::NAME, "version": brand::VERSION }),
        ),
        ("POST", ["v2", "scrape"]) => {
            let body = match read_json(req).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            let result = async {
                let obj = as_object(&body)?;
                let url = required_string(obj, "url")?;
                let opts = ScrapeOptions::from_json(obj)?;
                state.engine.scrape(&url, &opts).await
            }
            .await;
            match result {
                Ok(doc) => json_response(StatusCode::OK, &doc.envelope()),
                Err(e) => error_response(&e),
            }
        }
        ("POST", ["v2", "map"]) => {
            let body = match read_json(req).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            let result = async {
                let (url, opts) = parse_map_request(as_object(&body)?)?;
                map(&state.engine, &url, &opts).await
            }
            .await;
            match result {
                Ok(links) => {
                    let links: Vec<Value> =
                        links.into_iter().map(|u| json!({ "url": u })).collect();
                    json_response(StatusCode::OK, &json!({ "success": true, "links": links }))
                }
                Err(e) => error_response(&e),
            }
        }
        ("POST", ["v2", "crawl"]) => {
            let body = match read_json(req).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            let result = as_object(&body)
                .and_then(parse_crawl_request)
                .and_then(|(url, opts)| start_crawl(&state.engine, &state.jobs, &url, opts));
            match result {
                Ok(id) => json_response(
                    StatusCode::OK,
                    &json!({ "success": true, "id": id, "url": format!("{base}/v2/crawl/{id}") }),
                ),
                Err(e) => error_response(&e),
            }
        }
        ("POST", ["v2", "batch", "scrape"]) => {
            let body = match read_json(req).await {
                Ok(b) => b,
                Err(r) => return r,
            };
            match as_object(&body).and_then(parse_batch_request) {
                Ok((urls, opts, concurrency)) => {
                    let id = start_batch(&state.engine, &state.jobs, urls, opts, concurrency);
                    json_response(
                        StatusCode::OK,
                        &json!({ "success": true, "id": id, "url": format!("{base}/v2/batch/scrape/{id}") }),
                    )
                }
                Err(e) => error_response(&e),
            }
        }
        ("GET", ["v2", "crawl", id]) => job_status(&state, id, JobKind::Crawl),
        ("GET", ["v2", "batch", "scrape", id]) => job_status(&state, id, JobKind::Batch),
        ("DELETE", ["v2", "crawl", id]) => job_cancel(&state, id, JobKind::Crawl),
        ("DELETE", ["v2", "batch", "scrape", id]) => job_cancel(&state, id, JobKind::Batch),
        _ => not_found(),
    }
}

fn job_not_found() -> Response {
    error_response(&Error::new(
        ErrorCode::JobNotFound,
        "job not found or expired",
    ))
}

fn job_status(state: &AppState, id: &str, kind: JobKind) -> Response {
    match state.jobs.status(id, kind) {
        Some(v) => json_response(StatusCode::OK, &v),
        None => job_not_found(),
    }
}

fn job_cancel(state: &AppState, id: &str, kind: JobKind) -> Response {
    match state.jobs.cancel(id, kind) {
        Some(status) => json_response(
            StatusCode::OK,
            &json!({ "success": true, "status": status.as_str() }),
        ),
        None => job_not_found(),
    }
}

/// Builds the router for an engine and job store.
pub fn router(engine: Engine, jobs: Arc<JobStore>, config: &ServerConfig) -> Router {
    let mut allowed: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    if !config.bind.is_unspecified() {
        allowed.push(config.bind.to_string().to_ascii_lowercase());
    }
    for h in &config.allowed_hosts {
        if let Some(h) = host_from_header(h) {
            allowed.push(h);
        }
    }
    let state = Arc::new(AppState {
        engine,
        jobs,
        token: config.token.clone().filter(|t| !t.trim().is_empty()),
        allowed_hosts: allowed,
    });
    Router::new().fallback(dispatch).with_state(state)
}

/// A bound server that has not started serving yet.
pub struct BoundServer {
    listener: TcpListener,
    router: Router,
    jobs: Arc<JobStore>,
    engine: Engine,
}

impl BoundServer {
    /// Validates the configuration and binds the listener.
    pub async fn bind(engine: Engine, config: &ServerConfig) -> Result<BoundServer, String> {
        validate_bind(config.bind, config.token.as_deref())?;
        let listener = TcpListener::bind(SocketAddr::new(config.bind, config.port))
            .await
            .map_err(|e| format!("cannot listen on {}:{}: {e}", config.bind, config.port))?;
        let jobs = JobStore::new(config.job_ttl);
        let router = router(engine.clone(), jobs.clone(), config);
        Ok(BoundServer {
            listener,
            router,
            jobs,
            engine,
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `shutdown` resolves, then cancels jobs and closes the
    /// browser.
    pub async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let trimmer = crate::lifecycle::spawn_idle_trimmer(self.engine.activity());
        let result = axum::serve(self.listener, self.router)
            .with_graceful_shutdown(shutdown)
            .await;
        trimmer.abort();
        self.jobs.cancel_all();
        self.engine.shutdown().await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_parsing() {
        assert_eq!(
            host_from_header("localhost:3002").as_deref(),
            Some("localhost")
        );
        assert_eq!(host_from_header("[::1]:3002").as_deref(), Some("::1"));
        assert_eq!(host_from_header("127.0.0.1").as_deref(), Some("127.0.0.1"));
        assert_eq!(
            host_from_header("EVIL.example:3002").as_deref(),
            Some("evil.example")
        );
        assert_eq!(host_from_header("::1").as_deref(), Some("::1"));
        assert_eq!(host_from_header(""), None);
        assert_eq!(host_from_header("  "), None);
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn bind_validation() {
        let lan: IpAddr = "0.0.0.0".parse().unwrap();
        assert!(validate_bind(lan, None).is_err());
        assert!(validate_bind(lan, Some("  ")).is_err());
        assert!(validate_bind(lan, Some("t0ken")).is_ok());
        assert!(validate_bind("127.0.0.1".parse().unwrap(), None).is_ok());
        assert!(validate_bind("::1".parse().unwrap(), None).is_ok());
        assert_eq!(
            parse_bind_host("localhost"),
            Ok("127.0.0.1".parse().unwrap())
        );
        assert_eq!(parse_bind_host("[::1]"), Ok("::1".parse().unwrap()));
        assert!(parse_bind_host("example.com").is_err());
    }

    #[test]
    fn dot_segments() {
        assert!(has_dot_segment("/v2/../health"));
        assert!(has_dot_segment("/v2/./scrape"));
        assert!(has_dot_segment("/v2/%2e%2E/x"));
        assert!(has_dot_segment("/v2/.%2e/x"));
        assert!(has_dot_segment("/.."));
        assert!(!has_dot_segment("/v2/scrape"));
        assert!(!has_dot_segment("/v2/file.name/..x"));
        assert!(!has_dot_segment("/v2/scrape?x=../y"));
    }
}
