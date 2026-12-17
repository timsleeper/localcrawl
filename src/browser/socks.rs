//! In-process loopback SOCKS5 guard proxy (RFC 1928).
//!
//! Headless Chrome is forced to send 100% of its traffic through this proxy.
//! Only `CONNECT` is supported. Every destination is pre-checked against the
//! [`NetworkPolicy`]; domain names are resolved *here* and only approved
//! socket addresses are dialed, which defeats DNS rebinding. Refusal
//! messages describe the category only and never reveal resolved IPs.

use crate::policy::{
    GuardError, NetworkPolicy, Resolver, SharedResolver, parse_ip_literal, resolve_guarded,
};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

pub const VERSION: u8 = 0x05;
pub const CMD_CONNECT: u8 = 0x01;
pub const CMD_BIND: u8 = 0x02;
pub const CMD_UDP_ASSOCIATE: u8 = 0x03;
pub const ATYP_IPV4: u8 = 0x01;
pub const ATYP_DOMAIN: u8 = 0x03;
pub const ATYP_IPV6: u8 = 0x04;

pub const REP_SUCCEEDED: u8 = 0x00;
pub const REP_GENERAL_FAILURE: u8 = 0x01;
pub const REP_NOT_ALLOWED: u8 = 0x02;
pub const REP_HOST_UNREACHABLE: u8 = 0x04;
pub const REP_CONNECTION_REFUSED: u8 = 0x05;
pub const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
pub const REP_ATYP_NOT_SUPPORTED: u8 = 0x08;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A requested destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetAddr {
    Ip(IpAddr),
    Domain(String),
}

/// A refused request: SOCKS reply code plus a category-only explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reply: u8,
    pub message: String,
}

/// Decides whether a destination may be dialed and returns the approved
/// socket addresses.
pub async fn evaluate_target(
    resolver: &dyn Resolver,
    policy: NetworkPolicy,
    target: &TargetAddr,
    port: u16,
) -> Result<Vec<SocketAddr>, Refusal> {
    let host = match target {
        TargetAddr::Ip(ip) => ip.to_string(),
        TargetAddr::Domain(d) => d.clone(),
    };
    match resolve_guarded(resolver, policy, &host, port).await {
        Ok(addrs) => Ok(addrs),
        Err(GuardError::Blocked(v)) => Err(Refusal {
            reply: REP_NOT_ALLOWED,
            message: v.to_string(),
        }),
        Err(GuardError::Resolve(_)) => Err(Refusal {
            reply: REP_HOST_UNREACHABLE,
            message: "host could not be resolved".into(),
        }),
    }
}

/// Handle to a running proxy; aborts the accept loop on drop.
pub struct SocksProxy {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl SocksProxy {
    /// Binds `127.0.0.1:0` and starts serving.
    pub async fn start(
        policy: NetworkPolicy,
        resolver: SharedResolver,
        trace: bool,
    ) -> io::Result<SocksProxy> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let resolver = resolver.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_client(stream, policy, resolver.as_ref(), trace).await
                        && trace
                    {
                        eprintln!("[localcrawl] socks: connection error: {e}");
                    }
                });
            }
        });
        Ok(SocksProxy { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for SocksProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reply(stream: &mut TcpStream, code: u8, bound: Option<SocketAddr>) -> io::Result<()> {
    let mut buf = vec![VERSION, code, 0x00];
    match bound {
        Some(SocketAddr::V4(a)) => {
            buf.push(ATYP_IPV4);
            buf.extend_from_slice(&a.ip().octets());
            buf.extend_from_slice(&a.port().to_be_bytes());
        }
        Some(SocketAddr::V6(a)) => {
            buf.push(ATYP_IPV6);
            buf.extend_from_slice(&a.ip().octets());
            buf.extend_from_slice(&a.port().to_be_bytes());
        }
        None => {
            buf.push(ATYP_IPV4);
            buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
    }
    stream.write_all(&buf).await?;
    stream.flush().await
}

/// Reads the method negotiation and the request; returns `(cmd, target, port)`.
async fn read_request(stream: &mut TcpStream) -> io::Result<Option<(u8, Option<TargetAddr>, u16)>> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await?;
    if head[0] != VERSION {
        return Ok(None);
    }
    let mut methods = vec![0u8; head[1] as usize];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&0x00) {
        stream.write_all(&[VERSION, 0xFF]).await?;
        return Ok(None);
    }
    stream.write_all(&[VERSION, 0x00]).await?;

    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await?;
    if req[0] != VERSION {
        return Ok(None);
    }
    let cmd = req[1];
    let target = match req[3] {
        ATYP_IPV4 => {
            let mut o = [0u8; 4];
            stream.read_exact(&mut o).await?;
            Some(TargetAddr::Ip(IpAddr::V4(Ipv4Addr::from(o))))
        }
        ATYP_IPV6 => {
            let mut o = [0u8; 16];
            stream.read_exact(&mut o).await?;
            Some(TargetAddr::Ip(IpAddr::V6(Ipv6Addr::from(o))))
        }
        ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut name = vec![0u8; len[0] as usize];
            stream.read_exact(&mut name).await?;
            let name = String::from_utf8_lossy(&name).to_string();
            // IP literals sent as domain strings are treated as addresses.
            Some(match parse_ip_literal(&name) {
                Some(ip) => TargetAddr::Ip(ip),
                None => TargetAddr::Domain(name),
            })
        }
        _ => None,
    };
    let mut port = [0u8; 2];
    if target.is_some() {
        stream.read_exact(&mut port).await?;
    }
    Ok(Some((cmd, target, u16::from_be_bytes(port))))
}

async fn handle_client(
    mut stream: TcpStream,
    policy: NetworkPolicy,
    resolver: &dyn Resolver,
    trace: bool,
) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    let request = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_request(&mut stream)).await {
        Ok(r) => r?,
        Err(_) => return Ok(()),
    };
    let Some((cmd, target, port)) = request else {
        return Ok(());
    };
    if cmd != CMD_CONNECT {
        return reply(&mut stream, REP_COMMAND_NOT_SUPPORTED, None).await;
    }
    let Some(target) = target else {
        return reply(&mut stream, REP_ATYP_NOT_SUPPORTED, None).await;
    };
    let addrs = match evaluate_target(resolver, policy, &target, port).await {
        Ok(a) => a,
        Err(refusal) => {
            if trace {
                eprintln!(
                    "[localcrawl] socks: refused connection: {}",
                    refusal.message
                );
            }
            return reply(&mut stream, refusal.reply, None).await;
        }
    };
    let mut last_code = REP_HOST_UNREACHABLE;
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(mut upstream)) => {
                let _ = upstream.set_nodelay(true);
                let bound = upstream.local_addr().ok();
                reply(&mut stream, REP_SUCCEEDED, bound).await?;
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                return Ok(());
            }
            Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                last_code = REP_CONNECTION_REFUSED;
            }
            Ok(Err(_)) | Err(_) => last_code = REP_HOST_UNREACHABLE,
        }
    }
    reply(&mut stream, last_code, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use std::sync::Arc;

    struct Fake;
    impl Resolver for Fake {
        fn lookup(&self, host: &str, port: u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> {
            let ip: Option<IpAddr> = match host {
                "private.test" => Some("10.9.8.7".parse().unwrap()),
                "imds.test" => Some("169.254.169.254".parse().unwrap()),
                "public.test" => Some("93.184.216.34".parse().unwrap()),
                _ => None,
            };
            Box::pin(async move {
                ip.map(|ip| vec![SocketAddr::new(ip, port)])
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nx"))
            })
        }
    }

    fn has_ipv4_literal(s: &str) -> bool {
        let re = regex::Regex::new(r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}").unwrap();
        re.is_match(s)
    }

    #[tokio::test]
    async fn hostname_refusals_never_leak_ips() {
        for (host, policy) in [
            ("private.test", NetworkPolicy::PublicOnly),
            ("imds.test", NetworkPolicy::AllowPrivate),
            ("imds.test", NetworkPolicy::PublicOnly),
            ("localhost", NetworkPolicy::PublicOnly),
            ("metadata.google.internal", NetworkPolicy::AllowPrivate),
        ] {
            let r = evaluate_target(&Fake, policy, &TargetAddr::Domain(host.into()), 80)
                .await
                .unwrap_err();
            assert_eq!(r.reply, REP_NOT_ALLOWED, "{host}");
            assert!(!has_ipv4_literal(&r.message), "{host}: {}", r.message);
            assert!(!r.message.contains("::"), "{host}: {}", r.message);
        }
        let ok = evaluate_target(
            &Fake,
            NetworkPolicy::PublicOnly,
            &TargetAddr::Domain("public.test".into()),
            443,
        )
        .await
        .unwrap();
        assert_eq!(ok, vec!["93.184.216.34:443".parse().unwrap()]);
    }

    #[tokio::test]
    async fn proxy_starts_on_loopback() {
        let p = SocksProxy::start(NetworkPolicy::PublicOnly, Arc::new(Fake), false)
            .await
            .unwrap();
        assert!(p.addr().ip().is_loopback());
        assert_ne!(p.addr().port(), 0);
    }
}
