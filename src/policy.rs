//! Network policy: URL, hostname and IP classification for SSRF defense,
//! plus the guarded resolver shared by the HTTP fetcher and the
//! SOCKS5 guard proxy.
//!
//! Refusal messages deliberately describe only the *category* of a refusal
//! and never include a resolved IP address.

use crate::error::{Error, ErrorCode};
use futures::future::BoxFuture;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use url::{Host, Url};

/// Which destinations outbound traffic may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkPolicy {
    /// Only public internet addresses.
    PublicOnly,
    /// Public plus loopback / private-network addresses. Link-local and cloud
    /// metadata addresses stay blocked.
    AllowPrivate,
}

impl NetworkPolicy {
    pub fn describe(self) -> &'static str {
        match self {
            NetworkPolicy::PublicOnly => {
                "public-only (localhost and private-network targets are blocked)"
            }
            NetworkPolicy::AllowPrivate => {
                "allow-private (localhost and private-network targets are allowed; link-local/metadata always blocked)"
            }
        }
    }
}

/// Classification of an IP address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpClass {
    /// Globally routable.
    Public,
    /// Loopback, private, reserved, documentation, multicast...: blocked in `PublicOnly`.
    Private,
    /// Link-local and cloud metadata: blocked in every mode.
    Forbidden,
}

/// Classification of a DNS hostname.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClass {
    Normal,
    /// `localhost`, `*.localhost`, `*.local`, `*.internal`, `metadata`.
    Local,
    /// `metadata.google.internal`.
    Forbidden,
}

/// Why a destination was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    Scheme(String),
    Credentials,
    NoHost,
    MetadataHost,
    LocalHostname,
    PrivateAddress,
    LinkLocalAddress,
    ResolvesPrivate,
    ResolvesLinkLocal,
    /// More redirects than the limit, which it carries.
    TooManyRedirects(usize),
    RedirectLoop,
}

/// A refused destination. Implements `std::error::Error` so it can travel
/// through the HTTP client's error chain and be recovered by downcasting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyViolation {
    pub reason: BlockReason,
}

impl PolicyViolation {
    pub fn new(reason: BlockReason) -> Self {
        PolicyViolation { reason }
    }

    /// Short category description; never contains an IP address.
    pub fn detail(&self) -> String {
        match &self.reason {
            BlockReason::Scheme(s) => {
                format!("scheme '{s}' is not allowed (only http and https)")
            }
            BlockReason::Credentials => "URLs with embedded credentials are not allowed".into(),
            BlockReason::NoHost => "URL has no host".into(),
            BlockReason::MetadataHost => "host is a cloud metadata endpoint".into(),
            BlockReason::LocalHostname => {
                "host is a local/internal hostname and private targets are disabled".into()
            }
            BlockReason::PrivateAddress => {
                "address is a private/loopback/reserved address and private targets are disabled"
                    .into()
            }
            BlockReason::LinkLocalAddress => "address is a link-local/metadata address".into(),
            BlockReason::ResolvesPrivate => {
                "host resolves to a private address and private targets are disabled".into()
            }
            BlockReason::ResolvesLinkLocal => {
                "host resolves to a link-local/metadata address".into()
            }
            BlockReason::TooManyRedirects(limit) => {
                format!("too many redirects (limit is {limit})")
            }
            BlockReason::RedirectLoop => "redirect loop detected".into(),
        }
    }
}

impl fmt::Display for PolicyViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "blocked by network policy: {}", self.detail())
    }
}

impl std::error::Error for PolicyViolation {}

impl From<PolicyViolation> for Error {
    fn from(v: PolicyViolation) -> Self {
        Error::new(ErrorCode::BlockedTarget, v.to_string())
    }
}

/// Alibaba Cloud metadata address, always blocked.
const ALIBABA_METADATA: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200);

/// Classifies an IPv4 address.
pub fn classify_ipv4(ip: Ipv4Addr) -> IpClass {
    let o = ip.octets();
    // Always blocked: link-local (cloud IMDS) and Alibaba metadata.
    if o[0] == 169 && o[1] == 254 {
        return IpClass::Forbidden;
    }
    if ip == ALIBABA_METADATA {
        return IpClass::Forbidden;
    }
    let private = o[0] == 127 // loopback
        || o[0] == 10 // RFC 1918
        || (o[0] == 172 && (16..=31).contains(&o[1])) // RFC 1918
        || (o[0] == 192 && o[1] == 168) // RFC 1918
        || o[0] == 0 // "this" network
        || (o[0] == 100 && (64..=127).contains(&o[1])) // RFC 6598 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        || o[0] >= 224; // multicast 224/4, reserved 240/4, broadcast
    if private {
        IpClass::Private
    } else {
        IpClass::Public
    }
}

/// Returns the IPv4 address embedded in an IPv4-mapped, IPv4-compatible,
/// NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`) IPv6 address.
fn embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let tail = |a: u16, b: u16| Ipv4Addr::new((a >> 8) as u8, a as u8, (b >> 8) as u8, b as u8);
    // ::ffff:0:0/96 (mapped)
    if s[0..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff {
        return Some(tail(s[6], s[7]));
    }
    // ::/96 (deprecated IPv4-compatible); `::` and `::1` are handled by the caller.
    if s[0..6] == [0, 0, 0, 0, 0, 0] {
        return Some(tail(s[6], s[7]));
    }
    // 64:ff9b::/96 (NAT64 well-known prefix)
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return Some(tail(s[6], s[7]));
    }
    // 2002::/16 (6to4) carries the IPv4 address in bits 16..48.
    if s[0] == 0x2002 {
        return Some(tail(s[1], s[2]));
    }
    None
}

/// Classifies an IPv6 address.
pub fn classify_ipv6(ip: Ipv6Addr) -> IpClass {
    if ip.is_unspecified() || ip.is_loopback() {
        return IpClass::Private;
    }
    let s = ip.segments();
    // fe80::/10 link-local: always blocked.
    if (s[0] & 0xffc0) == 0xfe80 {
        return IpClass::Forbidden;
    }
    if let Some(v4) = embedded_ipv4(ip) {
        return classify_ipv4(v4);
    }
    let private = (s[0] & 0xff00) == 0xff00 // multicast
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfec0 // deprecated site-local
        || (s[0] == 0x2001 && s[1] == 0x0db8); // documentation
    if private {
        IpClass::Private
    } else {
        IpClass::Public
    }
}

pub fn classify_ip(ip: IpAddr) -> IpClass {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => classify_ipv6(v6),
    }
}

/// Lowercases a hostname and strips any trailing dots.
pub fn normalize_hostname(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Classifies a DNS hostname (not an IP literal).
pub fn classify_hostname(host: &str) -> HostClass {
    let h = normalize_hostname(host);
    if h == "metadata.google.internal" {
        return HostClass::Forbidden;
    }
    if h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata"
    {
        return HostClass::Local;
    }
    HostClass::Normal
}

/// Parses an IP literal, accepting bracketed IPv6 (`[::1]`).
pub fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    let h = host.trim();
    let h = h
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(h);
    h.parse::<IpAddr>().ok()
}

impl NetworkPolicy {
    /// Whether a resolved/literal IP may be dialed.
    pub fn ip_allowed(self, ip: IpAddr) -> bool {
        match classify_ip(ip) {
            IpClass::Public => true,
            IpClass::Private => self == NetworkPolicy::AllowPrivate,
            IpClass::Forbidden => false,
        }
    }

    /// Checks an IP literal supplied by the caller.
    pub fn check_ip(self, ip: IpAddr) -> Result<(), PolicyViolation> {
        match classify_ip(ip) {
            IpClass::Public => Ok(()),
            IpClass::Private if self == NetworkPolicy::AllowPrivate => Ok(()),
            IpClass::Private => Err(PolicyViolation::new(BlockReason::PrivateAddress)),
            IpClass::Forbidden => Err(PolicyViolation::new(BlockReason::LinkLocalAddress)),
        }
    }

    /// Checks a host string: IP literals are classified as addresses, names
    /// by the hostname rules.
    pub fn check_host(self, host: &str) -> Result<(), PolicyViolation> {
        if let Some(ip) = parse_ip_literal(host) {
            return self.check_ip(ip);
        }
        if host.trim().is_empty() {
            return Err(PolicyViolation::new(BlockReason::NoHost));
        }
        match classify_hostname(host) {
            HostClass::Normal => Ok(()),
            HostClass::Local if self == NetworkPolicy::AllowPrivate => Ok(()),
            HostClass::Local => Err(PolicyViolation::new(BlockReason::LocalHostname)),
            HostClass::Forbidden => Err(PolicyViolation::new(BlockReason::MetadataHost)),
        }
    }

    /// Pre-flight check of a URL before any network I/O.
    pub fn check_url(self, url: &Url) -> Result<(), PolicyViolation> {
        let scheme = url.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(PolicyViolation::new(BlockReason::Scheme(
                scheme.to_string(),
            )));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(PolicyViolation::new(BlockReason::Credentials));
        }
        match url.host() {
            None => Err(PolicyViolation::new(BlockReason::NoHost)),
            Some(Host::Ipv4(ip)) => self.check_ip(IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => self.check_ip(IpAddr::V6(ip)),
            Some(Host::Domain(d)) => self.check_host(d),
        }
    }
}

/// DNS lookup abstraction so the guard can be tested offline.
pub trait Resolver: Send + Sync + 'static {
    fn lookup(&self, host: &str, port: u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>>;
}

/// The operating system resolver (via `tokio::net::lookup_host`).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn lookup(&self, host: &str, port: u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
        let host = host.to_string();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), port)).await?;
            Ok(addrs.collect())
        })
    }
}

/// Shared handle to a resolver.
pub type SharedResolver = Arc<dyn Resolver>;

pub fn system_resolver() -> SharedResolver {
    Arc::new(SystemResolver)
}

/// Error from [`resolve_guarded`].
#[derive(Debug)]
pub enum GuardError {
    Blocked(PolicyViolation),
    Resolve(io::Error),
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuardError::Blocked(v) => write!(f, "{v}"),
            GuardError::Resolve(e) => write!(f, "DNS resolution failed: {e}"),
        }
    }
}

/// Resolves `host` and returns only the addresses the policy permits.
///
/// IP literals are checked directly. Hostnames are pre-checked by name, then
/// resolved; every resolved address is filtered through the policy, and the
/// caller must dial only the returned addresses (which defeats DNS
/// rebinding between check and connect).
/// Pauses before the second and third lookup attempt. Resolvers on flaky
/// networks (an unreachable first DNS server, split DNS on VPN or lab
/// adapters) often answer a repeated query correctly.
const LOOKUP_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(200), Duration::from_millis(600)];
/// Upper bound for one lookup attempt.
const LOOKUP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

/// Looks a name up, retrying failed, empty or slow answers twice.
async fn lookup_with_retry(
    resolver: &dyn Resolver,
    host: &str,
    port: u16,
) -> io::Result<Vec<SocketAddr>> {
    let mut retries = LOOKUP_RETRY_DELAYS.iter();
    loop {
        let err =
            match tokio::time::timeout(LOOKUP_ATTEMPT_TIMEOUT, resolver.lookup(host, port)).await {
                Ok(Ok(addrs)) if !addrs.is_empty() => return Ok(addrs),
                Ok(Ok(_)) => io::Error::new(io::ErrorKind::NotFound, "no addresses found"),
                Ok(Err(e)) => e,
                Err(_) => io::Error::new(io::ErrorKind::TimedOut, "DNS lookup timed out"),
            };
        match retries.next() {
            Some(delay) => tokio::time::sleep(*delay).await,
            None => return Err(err),
        }
    }
}

pub async fn resolve_guarded(
    resolver: &dyn Resolver,
    policy: NetworkPolicy,
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, GuardError> {
    if let Some(ip) = parse_ip_literal(host) {
        policy.check_ip(ip).map_err(GuardError::Blocked)?;
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    policy.check_host(host).map_err(GuardError::Blocked)?;
    let resolved = lookup_with_retry(resolver, &normalize_hostname(host), port)
        .await
        .map_err(GuardError::Resolve)?;
    let mut allowed = Vec::new();
    let mut saw_forbidden = false;
    for addr in resolved {
        if policy.ip_allowed(addr.ip()) {
            if !allowed.contains(&addr) {
                allowed.push(addr);
            }
        } else if classify_ip(addr.ip()) == IpClass::Forbidden {
            saw_forbidden = true;
        }
    }
    if allowed.is_empty() {
        let reason = if saw_forbidden {
            BlockReason::ResolvesLinkLocal
        } else {
            BlockReason::ResolvesPrivate
        };
        return Err(GuardError::Blocked(PolicyViolation::new(reason)));
    }
    Ok(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn allowed(policy: NetworkPolicy, s: &str) -> bool {
        policy.check_url(&url(s)).is_ok()
    }

    const PUBLIC: NetworkPolicy = NetworkPolicy::PublicOnly;
    const PRIVATE: NetworkPolicy = NetworkPolicy::AllowPrivate;

    #[test]
    fn public_addresses_pass_in_both_modes() {
        for u in [
            "https://example.com/",
            "http://93.184.216.34/",
            "https://8.8.8.8/dns",
            "http://[2606:4700:4700::1111]/",
            "https://[::ffff:8.8.8.8]/",
            "https://100.63.255.255/",
            "https://100.128.0.1/",
        ] {
            assert!(allowed(PUBLIC, u), "public-only should allow {u}");
            assert!(allowed(PRIVATE, u), "allow-private should allow {u}");
        }
    }

    #[test]
    fn private_targets_blocked_only_in_public_only() {
        for u in [
            "http://127.0.0.1/",
            "http://127.1.2.3:8080/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
            "http://192.168.1.1/",
            "http://100.64.0.1/",
            "http://100.100.100.201/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[fec0::1]/",
            "http://[ff02::1]/",
            "http://[2001:db8::1]/",
            "http://192.0.0.1/",
            "http://192.0.2.1/",
            "http://198.51.100.1/",
            "http://203.0.113.1/",
            "http://198.18.0.1/",
            "http://198.19.255.1/",
            "http://224.0.0.1/",
            "http://240.0.0.1/",
            "http://255.255.255.255/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:10.0.0.1]/",
            "http://[64:ff9b::10.0.0.1]/",
            "http://localhost/",
            "http://LOCALHOST./",
            "http://app.localhost/",
            "http://printer.local/",
            "http://service.internal/",
            "http://metadata/",
            "http://2130706433/", // decimal form of 127.0.0.1
        ] {
            assert!(!allowed(PUBLIC, u), "public-only should block {u}");
            assert!(allowed(PRIVATE, u), "allow-private should allow {u}");
        }
    }

    #[test]
    fn always_blocked_in_both_modes() {
        for u in [
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.0.1/",
            "http://100.100.100.200/",
            "http://[fe80::1]/",
            "http://[febf::1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[64:ff9b::169.254.169.254]/",
            "http://[::169.254.169.254]/",
            "http://[2002:a9fe:a9fe::1]/",
            "http://metadata.google.internal/",
            "http://METADATA.GOOGLE.INTERNAL./computeMetadata/v1/",
            "file:///etc/passwd",
            "ftp://example.com/",
            "gopher://example.com/",
            "chrome://settings",
            "https://user:pw@example.com/",
            "https://user@example.com/",
        ] {
            assert!(!allowed(PUBLIC, u), "public-only should block {u}");
            assert!(!allowed(PRIVATE, u), "allow-private should block {u}");
        }
    }

    #[test]
    fn alibaba_rule_is_exact() {
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(100, 100, 100, 200)),
            IpClass::Forbidden
        );
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(100, 100, 100, 201)),
            IpClass::Private
        );
        assert!(allowed(PRIVATE, "http://100.100.100.201/"));
        assert!(!allowed(PRIVATE, "http://100.100.100.200/"));
    }

    #[test]
    fn violation_messages_have_no_ip() {
        let v = PRIVATE
            .check_url(&url("http://169.254.169.254/"))
            .unwrap_err();
        assert!(!v.to_string().contains("169.254"));
        let e: Error = v.into();
        assert_eq!(e.code, ErrorCode::BlockedTarget);
    }

    struct FakeResolver(HashMap<String, Vec<IpAddr>>);

    impl Resolver for FakeResolver {
        fn lookup(&self, host: &str, port: u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
            let out = self.0.get(host).cloned();
            Box::pin(async move {
                out.map(|ips| {
                    ips.into_iter()
                        .map(|ip| SocketAddr::new(ip, port))
                        .collect()
                })
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nxdomain"))
            })
        }
    }

    fn fake() -> FakeResolver {
        let mut m = HashMap::new();
        m.insert("public.test".into(), vec!["93.184.216.34".parse().unwrap()]);
        m.insert(
            "rebind.test".into(),
            vec![
                "127.0.0.1".parse().unwrap(),
                "93.184.216.34".parse().unwrap(),
            ],
        );
        m.insert("private.test".into(), vec!["10.1.2.3".parse().unwrap()]);
        m.insert("imds.test".into(), vec!["169.254.169.254".parse().unwrap()]);
        FakeResolver(m)
    }

    /// Fails the first `fail_first` lookups, then answers with a public IP.
    struct Flaky {
        fail_first: usize,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Resolver for Flaky {
        fn lookup(
            &self,
            _host: &str,
            port: u16,
        ) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let fail = n < self.fail_first;
            Box::pin(async move {
                if fail {
                    Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "No such host is known.",
                    ))
                } else {
                    Ok(vec![SocketAddr::new(
                        "93.184.216.34".parse().unwrap(),
                        port,
                    )])
                }
            })
        }
    }

    #[tokio::test]
    async fn transient_lookup_failures_are_retried() {
        let flaky = Flaky {
            fail_first: 2,
            calls: Default::default(),
        };
        let addrs = resolve_guarded(&flaky, PUBLIC, "cdn.test", 443)
            .await
            .unwrap();
        assert_eq!(addrs, vec!["93.184.216.34:443".parse().unwrap()]);
        assert_eq!(flaky.calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Three failures in a row are reported, without further attempts.
        let dead = Flaky {
            fail_first: usize::MAX,
            calls: Default::default(),
        };
        assert!(matches!(
            resolve_guarded(&dead, PUBLIC, "gone.test", 443).await,
            Err(GuardError::Resolve(_))
        ));
        assert_eq!(dead.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn guarded_resolution_filters_addresses() {
        let r = fake();
        let ok = resolve_guarded(&r, PUBLIC, "public.test", 443)
            .await
            .unwrap();
        assert_eq!(ok, vec!["93.184.216.34:443".parse().unwrap()]);

        // Mixed answer: only the public address survives in public-only mode.
        let mixed = resolve_guarded(&r, PUBLIC, "rebind.test", 80)
            .await
            .unwrap();
        assert_eq!(mixed, vec!["93.184.216.34:80".parse().unwrap()]);
        let both = resolve_guarded(&r, PRIVATE, "rebind.test", 80)
            .await
            .unwrap();
        assert_eq!(both.len(), 2);

        match resolve_guarded(&r, PUBLIC, "private.test", 80).await {
            Err(GuardError::Blocked(v)) => {
                assert_eq!(v.reason, BlockReason::ResolvesPrivate);
                assert!(!v.to_string().contains("10.1.2.3"));
            }
            other => panic!("unexpected {other:?}"),
        }
        match resolve_guarded(&r, PRIVATE, "imds.test", 80).await {
            Err(GuardError::Blocked(v)) => {
                assert_eq!(v.reason, BlockReason::ResolvesLinkLocal);
                assert!(!v.to_string().contains("169.254"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            resolve_guarded(&r, PUBLIC, "localhost", 80).await,
            Err(GuardError::Blocked(_))
        ));
        assert!(matches!(
            resolve_guarded(&r, PUBLIC, "missing.test", 80).await,
            Err(GuardError::Resolve(_))
        ));
    }
}
