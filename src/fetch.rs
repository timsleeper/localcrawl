//! Guarded plain-HTTP fetch layer.
//!
//! * Shared HTTP/1.1 + HTTP/2 connection pool over rustls (ring provider,
//!   webpki roots), automatic gzip/brotli/zstd/deflate decoding.
//! * Custom DNS resolver that filters every resolved address through the
//!   [`NetworkPolicy`]; system proxies are disabled so the guard always sees
//!   the real target.
//! * Redirects followed hop by hop (max 10 by default): each target is
//!   checked against the network policy and, when a [`RobotsGuard`] is set,
//!   robots.txt before it is requested; loops are rejected, and credentials
//!   are dropped once a hop changes origin.
//! * 32 MiB body cap enforced on `Content-Length` and while streaming.
//! * One retry after 250 ms on transient transport errors.
//! * `<meta http-equiv="refresh">` following (≤ 3 hops, delay ≤ 5 s).

use crate::charset::decode_body;
use crate::crawl::robots::RobotsGuard;
use crate::error::{Error, ErrorCode, Result};
use crate::policy::{
    BlockReason, GuardError, NetworkPolicy, PolicyViolation, SharedResolver, resolve_guarded,
    system_resolver,
};
use bytes::{Bytes, BytesMut};
use regex::Regex;
use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION,
    PROXY_AUTHORIZATION, REFERER, WWW_AUTHENTICATE,
};
use std::error::Error as StdError;
use std::io;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use url::Url;

/// Hard cap on response bodies: 32 MiB.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Redirects followed per request by default.
pub const MAX_REDIRECTS: usize = 10;
/// Maximum meta-refresh hops followed per page.
pub const MAX_META_REFRESH_HOPS: usize = 3;
/// Only bodies up to this size are inspected for meta refresh.
pub const META_REFRESH_SCAN_LIMIT: usize = 100 * 1024;
/// Meta refreshes with a longer delay are ignored.
pub const META_REFRESH_MAX_DELAY: f64 = 5.0;

pub const DEFAULT_ACCEPT: &str =
    "text/html,application/xhtml+xml,application/xml;q=0.9,text/markdown;q=0.9,*/*;q=0.8";
pub const DEFAULT_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

const RETRY_DELAY: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const POOL_MAX_IDLE_PER_HOST: usize = 64;

/// Per-request options.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Covers the whole request, redirects included.
    pub timeout: Duration,
    /// Caller headers; they override the defaults.
    pub headers: Vec<(String, String)>,
    pub max_bytes: usize,
    /// Redirects followed. With 0, a redirect response is returned as is
    /// (with [`FetchedResponse::location`]) and meta refresh is not followed.
    pub max_redirects: usize,
    /// When set, every redirect target (HTTP or meta refresh) must be
    /// allowed by its robots.txt. The starting URL is the caller's to check.
    pub robots: Option<Arc<RobotsGuard>>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        FetchOptions {
            timeout: Duration::from_secs(30),
            headers: Vec::new(),
            max_bytes: MAX_BODY_BYTES,
            max_redirects: MAX_REDIRECTS,
            robots: None,
        }
    }
}

impl FetchOptions {
    pub fn with_timeout(timeout: Duration) -> Self {
        FetchOptions {
            timeout,
            ..Default::default()
        }
    }
}

/// A completed HTTP response with its full (capped) body.
#[derive(Debug, Clone)]
pub struct FetchedResponse {
    /// Final URL after redirects.
    pub url: Url,
    pub status: u16,
    pub content_type: Option<String>,
    /// The `Retry-After` header, as sent.
    pub retry_after: Option<String>,
    /// The `x-amzn-waf-action` header (`challenge` or `captcha`), as sent:
    /// AWS WAF answered instead of the site.
    pub waf_action: Option<String>,
    /// For a redirect response returned as is: its `Location`, resolved
    /// against the response URL.
    pub location: Option<String>,
    pub body: Bytes,
}

impl FetchedResponse {
    /// The MIME essence (lowercase, parameters stripped).
    pub fn mime(&self) -> Option<String> {
        self.content_type.as_deref().map(mime_essence)
    }

    /// Body decoded to text using the charset rules.
    pub fn text(&self) -> String {
        decode_body(self.content_type.as_deref(), &self.body)
    }
}

/// Lowercased MIME type without parameters.
pub fn mime_essence(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// reqwest DNS adapter that applies the network policy to resolved addresses.
struct GuardedDns {
    policy: NetworkPolicy,
    resolver: SharedResolver,
}

impl reqwest::dns::Resolve for GuardedDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let policy = self.policy;
        let resolver = self.resolver.clone();
        Box::pin(async move {
            match resolve_guarded(resolver.as_ref(), policy, &host, 0).await {
                Ok(addrs) => Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs),
                Err(GuardError::Blocked(v)) => Err(Box::new(v) as Box<dyn StdError + Send + Sync>),
                Err(GuardError::Resolve(e)) => Err(Box::new(e) as Box<dyn StdError + Send + Sync>),
            }
        })
    }
}

/// Builds the rustls client configuration (ring provider + webpki roots).
///
/// rustls marks the *ring* provider deprecated in favour of aws-lc-rs (for
/// post-quantum key exchange). We deliberately stay on *ring*: aws-lc-rs
/// brings the `OpenSSL` license into the dependency tree, which the license
/// policy only tolerates when unavoidable, and it needs a heavier
/// C/assembly toolchain on Windows.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn tls_config() -> Result<rustls::ClientConfig> {
    let provider = Arc::new(ring_provider());
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::fetch(format!("TLS configuration error: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

/// The target of a redirect response the fetcher follows (301, 302, 303,
/// 307, 308 with a valid `Location`), as reqwest would follow it.
fn redirect_target(resp: &reqwest::Response, url: &Url) -> Option<Url> {
    let followed = matches!(
        resp.status(),
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    );
    followed
        .then(|| url.join(location_header(resp)?.trim()).ok())
        .flatten()
}

/// The `Location` header as text. UTF-8 is accepted, as reqwest's redirect
/// handling does (`HeaderValue::to_str` allows only visible ASCII).
fn location_header(resp: &reqwest::Response) -> Option<&str> {
    std::str::from_utf8(resp.headers().get(LOCATION)?.as_bytes()).ok()
}

/// Whether a hop from `from` to `to` changes scheme, host or port; then the
/// caller's credentials are dropped, as reqwest does.
fn changes_origin(from: &Url, to: &Url) -> bool {
    from.scheme() != to.scheme()
        || from.host_str() != to.host_str()
        || from.port_or_known_default() != to.port_or_known_default()
}

/// The `Referer` reqwest sends on a redirect: the previous URL without
/// credentials or fragment, and none from https to http.
fn redirect_referer(previous: &Url, next: &Url) -> Option<HeaderValue> {
    if next.scheme() == "http" && previous.scheme() == "https" {
        return None;
    }
    let mut referer = previous.clone();
    let _ = referer.set_username("");
    let _ = referer.set_password(None);
    referer.set_fragment(None);
    HeaderValue::from_str(referer.as_str()).ok()
}

/// Classified fetch failure.
struct Failure {
    error: Error,
    transient: bool,
}

impl Failure {
    fn fatal(error: Error) -> Self {
        Failure {
            error,
            transient: false,
        }
    }
}

/// Visits every error in a source chain, also looking inside `io::Error`
/// wrappers (whose inner error is not exposed through `source()`).
fn walk_chain<'a>(
    err: &'a (dyn StdError + 'static),
    f: &mut dyn FnMut(&'a (dyn StdError + 'static)),
) {
    let mut cur: Option<&'a (dyn StdError + 'static)> = Some(err);
    let mut depth = 0;
    while let Some(e) = cur {
        depth += 1;
        if depth > 32 {
            break;
        }
        f(e);
        if let Some(ioe) = e.downcast_ref::<io::Error>()
            && let Some(inner) = ioe.get_ref()
        {
            walk_chain(inner, f);
        }
        cur = e.source();
    }
}

fn find_violation(err: &(dyn StdError + 'static)) -> Option<PolicyViolation> {
    let mut found = None;
    walk_chain(err, &mut |e| {
        if found.is_none()
            && let Some(v) = e.downcast_ref::<PolicyViolation>()
        {
            found = Some(v.clone());
        }
    });
    found
}

fn chain_text(err: &(dyn StdError + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    walk_chain(err, &mut |e| {
        let s = e.to_string();
        if !parts.iter().any(|p| p.contains(&s)) {
            parts.push(s);
        }
    });
    parts.join(": ")
}

fn is_tls_error(err: &(dyn StdError + 'static)) -> bool {
    let mut tls = false;
    walk_chain(err, &mut |e| {
        if e.downcast_ref::<rustls::Error>().is_some() {
            tls = true;
        }
    });
    if tls {
        return true;
    }
    let text = chain_text(err).to_ascii_lowercase();
    text.contains("certificate") || text.contains("unsupported protocol")
}

fn is_transient(err: &(dyn StdError + 'static)) -> bool {
    let mut transient = false;
    walk_chain(err, &mut |e| {
        if let Some(ioe) = e.downcast_ref::<io::Error>() {
            match ioe.kind() {
                io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof => transient = true,
                _ => {}
            }
        }
    });
    if transient {
        return true;
    }
    let text = chain_text(err).to_ascii_lowercase();
    text.contains("connection reset")
        || text.contains("connection closed before message completed")
        || text.contains("connection was reset")
        || text.contains("forcibly closed")
        || text.contains("broken pipe")
        || text.contains("unexpected eof")
        || text.contains("temporary failure in name resolution")
        || text.contains("try again")
        || text.contains("temporary error during hostname resolution")
}

fn classify_reqwest(err: reqwest::Error, timeout: Duration) -> Failure {
    let dyn_err: &(dyn StdError + 'static) = &err;
    if let Some(v) = find_violation(dyn_err) {
        return Failure::fatal(v.into());
    }
    if err.is_timeout() {
        return Failure::fatal(Error::timeout(format!(
            "request timed out after {} ms",
            timeout.as_millis()
        )));
    }
    let text = chain_text(dyn_err);
    if is_tls_error(dyn_err) {
        return Failure::fatal(Error::fetch(format!("TLS error: {text}")));
    }
    let transient = is_transient(dyn_err);
    Failure {
        error: Error::fetch(text),
        transient,
    }
}

/// The guarded HTTP fetcher. Cheap to clone (shares the connection pool).
#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    policy: NetworkPolicy,
    user_agent: String,
}

impl std::fmt::Debug for Fetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fetcher")
            .field("policy", &self.policy)
            .field("user_agent", &self.user_agent)
            .finish()
    }
}

impl Fetcher {
    /// Creates a fetcher using the system DNS resolver.
    pub fn new(policy: NetworkPolicy, user_agent: &str) -> Result<Self> {
        Self::with_resolver(policy, user_agent, system_resolver())
    }

    /// Creates a fetcher with an injected resolver (used by tests).
    pub fn with_resolver(
        policy: NetworkPolicy,
        user_agent: &str,
        resolver: SharedResolver,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static(DEFAULT_ACCEPT));
        headers.insert(
            ACCEPT_LANGUAGE,
            HeaderValue::from_static(DEFAULT_ACCEPT_LANGUAGE),
        );
        let ua = HeaderValue::from_str(user_agent)
            .map_err(|_| Error::bad_request("invalid User-Agent header value"))?;
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls_config()?)
            .no_proxy()
            .dns_resolver(GuardedDns { policy, resolver })
            // Redirects are followed in `fetch_once`, one checked hop at a time.
            .redirect(reqwest::redirect::Policy::none())
            .tcp_nodelay(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
            .user_agent(ua)
            .default_headers(headers)
            .build()
            .map_err(|e| Error::fetch(format!("failed to build HTTP client: {e}")))?;
        Ok(Fetcher {
            client,
            policy,
            user_agent: user_agent.to_string(),
        })
    }

    pub fn policy(&self) -> NetworkPolicy {
        self.policy
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Fetches a URL (following guarded redirects) with one transient retry.
    pub async fn fetch(&self, url: &Url, opts: &FetchOptions) -> Result<FetchedResponse> {
        self.policy.check_url(url)?;
        match self.fetch_once(url, opts).await {
            Ok(r) => Ok(r),
            Err(f) if f.transient => {
                tokio::time::sleep(RETRY_DELAY).await;
                self.fetch_once(url, opts).await.map_err(|f| f.error)
            }
            Err(f) => Err(f.error),
        }
    }

    async fn fetch_once(
        &self,
        url: &Url,
        opts: &FetchOptions,
    ) -> std::result::Result<FetchedResponse, Failure> {
        let mut overrides = HeaderMap::new();
        for (k, v) in &opts.headers {
            let name = HeaderName::from_bytes(k.trim().as_bytes()).map_err(|_| {
                Failure::fatal(Error::bad_request(format!("invalid header name: {k}")))
            })?;
            let value = HeaderValue::from_str(v.trim()).map_err(|_| {
                Failure::fatal(Error::bad_request(format!("invalid value for header {k}")))
            })?;
            overrides.insert(name, value);
        }
        let max = opts.max_bytes;
        let timeout = opts.timeout;
        let deadline = tokio::time::Instant::now() + timeout;
        let work = async move {
            // Every URL requested so far, for the hop limit and loops.
            let mut requested: Vec<Url> = Vec::new();
            let mut current = url.clone();
            // Set once a hop changes origin; stays set for later hops.
            let mut drop_credentials = false;
            let mut resp = loop {
                let mut headers = overrides.clone();
                if drop_credentials {
                    for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION, WWW_AUTHENTICATE] {
                        headers.remove(name);
                    }
                    headers.remove("cookie2");
                }
                if let Some(previous) = requested.last()
                    && let Some(referer) = redirect_referer(previous, &current)
                {
                    headers.insert(REFERER, referer);
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let resp = self
                    .client
                    .get(current.clone())
                    .timeout(remaining)
                    .headers(headers)
                    .send()
                    .await
                    .map_err(|e| classify_reqwest(e, timeout))?;
                let Some(target) = redirect_target(&resp, &current) else {
                    break resp;
                };
                if opts.max_redirects == 0 {
                    break resp;
                }
                requested.push(current.clone());
                if requested.len() > opts.max_redirects {
                    let v = PolicyViolation::new(BlockReason::TooManyRedirects(opts.max_redirects));
                    return Err(Failure::fatal(v.into()));
                }
                if requested.contains(&target) {
                    let v = PolicyViolation::new(BlockReason::RedirectLoop);
                    return Err(Failure::fatal(v.into()));
                }
                self.policy
                    .check_url(&target)
                    .map_err(|v| Failure::fatal(v.into()))?;
                if let Some(robots) = &opts.robots
                    && !robots.allowed(&target).await
                {
                    return Err(Failure::fatal(Error::robots_blocked(&target)));
                }
                drop_credentials |= changes_origin(&current, &target);
                current = target;
            };
            let final_url = current;
            let status = resp.status().as_u16();
            let header = |name| {
                resp.headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v.trim().to_string())
            };
            let content_type = header(reqwest::header::CONTENT_TYPE);
            let retry_after = header(reqwest::header::RETRY_AFTER);
            let waf_action = header(reqwest::header::HeaderName::from_static(
                "x-amzn-waf-action",
            ));
            let location = resp
                .status()
                .is_redirection()
                .then(|| location_header(&resp))
                .flatten()
                .map(|loc| {
                    let loc = loc.trim();
                    final_url
                        .join(loc)
                        .map_or_else(|_| loc.to_string(), |u| u.to_string())
                });
            if let Some(len) = resp.content_length()
                && len > max as u64
            {
                return Err(Failure::fatal(too_large(max)));
            }
            let mut buf = BytesMut::new();
            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if buf.len() + chunk.len() > max {
                            return Err(Failure::fatal(too_large(max)));
                        }
                        buf.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(e) => return Err(classify_reqwest(e, timeout)),
                }
            }
            Ok(FetchedResponse {
                url: final_url,
                status,
                content_type,
                retry_after,
                waf_action,
                location,
                body: buf.freeze(),
            })
        };
        // Outer guard in case the client-level timeout does not fire, and
        // for the robots.txt checks between hops.
        match tokio::time::timeout(timeout + Duration::from_secs(1), work).await {
            Ok(r) => r,
            Err(_) => Err(Failure::fatal(Error::timeout(format!(
                "request timed out after {} ms",
                timeout.as_millis()
            )))),
        }
    }

    /// Fetches a page and follows instant `<meta http-equiv="refresh">`
    /// redirects (≤ 3 hops, delay ≤ 5 s, bodies ≤ 100 KiB), unless
    /// `max_redirects` is 0.
    pub async fn fetch_page(&self, url: &Url, opts: &FetchOptions) -> Result<FetchedResponse> {
        let mut resp = self.fetch(url, opts).await?;
        let hops = if opts.max_redirects == 0 {
            0
        } else {
            MAX_META_REFRESH_HOPS
        };
        for _ in 0..hops {
            if resp.body.len() > META_REFRESH_SCAN_LIMIT || !looks_like_html_response(&resp) {
                break;
            }
            let text = resp.text();
            let Some((delay, target)) = find_meta_refresh(&text, &resp.url) else {
                break;
            };
            if delay > META_REFRESH_MAX_DELAY || same_document(&target, &resp.url) {
                break;
            }
            self.policy.check_url(&target)?;
            if let Some(robots) = &opts.robots
                && !robots.allowed(&target).await
            {
                return Err(Error::robots_blocked(&target));
            }
            resp = self.fetch(&target, opts).await?;
        }
        Ok(resp)
    }
}

fn too_large(max: usize) -> Error {
    Error::new(
        ErrorCode::ResponseTooLarge,
        format!(
            "response body exceeds the {} MiB limit",
            max / (1024 * 1024)
        ),
    )
}

fn same_document(a: &Url, b: &Url) -> bool {
    let mut a = a.clone();
    let mut b = b.clone();
    a.set_fragment(None);
    b.set_fragment(None);
    a == b
}

fn looks_like_html_response(resp: &FetchedResponse) -> bool {
    match resp.mime() {
        Some(m) if m == "text/html" || m == "application/xhtml+xml" => true,
        Some(m) if m.contains("json") => false,
        Some(m) if !(m.starts_with("text/") || m.contains("xml")) => false,
        _ => {
            let head = &resp.body[..resp.body.len().min(1024)];
            let s = String::from_utf8_lossy(head).to_ascii_lowercase();
            let s = s.trim_start();
            s.starts_with("<!doctype html") || s.starts_with("<html") || s.contains("<head")
        }
    }
}

static META_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("valid meta regex"));

static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-z_:][-a-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
        .expect("valid attribute regex")
});

/// Parses simple `name="value"` attributes from a tag string.
pub fn parse_tag_attrs(tag: &str) -> Vec<(String, String)> {
    ATTR_RE
        .captures_iter(tag)
        .map(|c| {
            let name = c[1].to_ascii_lowercase();
            let value = c
                .get(2)
                .or_else(|| c.get(3))
                .or_else(|| c.get(4))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            (name, value)
        })
        .collect()
}

/// Parses a refresh `content` value into `(delay_seconds, optional_url)`.
pub fn parse_refresh_content(content: &str) -> Option<(f64, Option<String>)> {
    let c = content.trim();
    let end = c
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(c.len());
    let delay: f64 = c[..end].parse().ok()?;
    let rest = c[end..].trim_start_matches(|ch: char| ch.is_whitespace() || ch == ';' || ch == ',');
    let rest = match rest.get(..3) {
        Some(p) if p.eq_ignore_ascii_case("url") => {
            let after = rest[3..].trim_start();
            match after.strip_prefix('=') {
                Some(r) => r.trim_start(),
                None => rest,
            }
        }
        _ => rest,
    };
    let target = rest.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    Some((
        delay,
        if target.is_empty() {
            None
        } else {
            Some(target.to_string())
        },
    ))
}

/// Finds the first `<meta http-equiv="refresh">` with a target URL.
pub fn find_meta_refresh(html: &str, base: &Url) -> Option<(f64, Url)> {
    for m in META_TAG_RE.find_iter(html) {
        let attrs = parse_tag_attrs(m.as_str());
        let is_refresh = attrs
            .iter()
            .any(|(k, v)| k == "http-equiv" && v.trim().eq_ignore_ascii_case("refresh"));
        if !is_refresh {
            continue;
        }
        let Some((_, content)) = attrs.iter().find(|(k, _)| k == "content") else {
            continue;
        };
        let Some((delay, Some(target))) = parse_refresh_content(content) else {
            continue;
        };
        if let Ok(url) = base.join(&target) {
            return Some((delay, url));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_content_parsing() {
        assert_eq!(
            parse_refresh_content("0; url=https://example.com/next"),
            Some((0.0, Some("https://example.com/next".into())))
        );
        assert_eq!(
            parse_refresh_content("5;URL='/a b'"),
            Some((5.0, Some("/a b".into())))
        );
        assert_eq!(
            parse_refresh_content("2.5, /x"),
            Some((2.5, Some("/x".into())))
        );
        assert_eq!(parse_refresh_content("30"), Some((30.0, None)));
        assert_eq!(parse_refresh_content("soon"), None);
    }

    #[test]
    fn meta_refresh_detection() {
        let base = Url::parse("https://example.com/dir/page").unwrap();
        let html =
            r#"<html><head><META CONTENT="0; URL=/target" HTTP-EQUIV="Refresh"></head></html>"#;
        let (d, u) = find_meta_refresh(html, &base).unwrap();
        assert_eq!(d, 0.0);
        assert_eq!(u.as_str(), "https://example.com/target");

        let slow = r#"<meta http-equiv="refresh" content="300; url=next.html">"#;
        let (d, u) = find_meta_refresh(slow, &base).unwrap();
        assert_eq!(d, 300.0);
        assert_eq!(u.as_str(), "https://example.com/dir/next.html");

        assert!(find_meta_refresh(r#"<meta name="x" content="0; url=/y">"#, &base).is_none());
        assert!(find_meta_refresh(r#"<meta http-equiv="refresh" content="10">"#, &base).is_none());
    }

    #[test]
    fn mime_essence_strips_params() {
        assert_eq!(mime_essence("Text/HTML; charset=UTF-8"), "text/html");
    }

    #[test]
    fn fetcher_builds() {
        // Guards against rustls version drift breaking the preconfigured TLS downcast.
        let f = Fetcher::new(
            NetworkPolicy::PublicOnly,
            &crate::brand::default_user_agent(),
        );
        assert!(f.is_ok(), "{:?}", f.err());
    }
}
