//! Loopback SOCKS5 guard proxy wire-level tests.

use localcrawl::browser::socks::{
    ATYP_DOMAIN, ATYP_IPV4, CMD_CONNECT, CMD_UDP_ASSOCIATE, REP_COMMAND_NOT_SUPPORTED,
    REP_NOT_ALLOWED, REP_SUCCEEDED, SocksProxy,
};
use localcrawl::policy::{NetworkPolicy, system_resolver};
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn echo_server() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

/// Performs the greeting and sends one request; returns (reply code, stream).
async fn socks_request(
    proxy: SocketAddr,
    cmd: u8,
    atyp: u8,
    addr: &[u8],
    port: u16,
) -> (u8, TcpStream) {
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(&[5, 1, 0]).await.unwrap();
    let mut greet = [0u8; 2];
    s.read_exact(&mut greet).await.unwrap();
    assert_eq!(greet, [5, 0]);
    let mut req = vec![5, cmd, 0, atyp];
    if atyp == ATYP_DOMAIN {
        req.push(addr.len() as u8);
    }
    req.extend_from_slice(addr);
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[0], 5);
    (rep[1], s)
}

async fn proxy(policy: NetworkPolicy) -> SocksProxy {
    SocksProxy::start(policy, system_resolver(), false)
        .await
        .unwrap()
}

#[tokio::test]
async fn public_only_rejects_loopback_private_and_local_names() {
    let echo = echo_server().await;
    let p = proxy(NetworkPolicy::PublicOnly).await;
    let (code, _) = socks_request(
        p.addr(),
        CMD_CONNECT,
        ATYP_IPV4,
        &[127, 0, 0, 1],
        echo.port(),
    )
    .await;
    assert_eq!(code, REP_NOT_ALLOWED);
    let (code, _) = socks_request(p.addr(), CMD_CONNECT, ATYP_IPV4, &[10, 0, 0, 1], 80).await;
    assert_eq!(code, REP_NOT_ALLOWED);
    for name in [
        "localhost",
        "router.local",
        "svc.internal",
        "127.0.0.1",
        "[::1]",
    ] {
        let (code, _) = socks_request(
            p.addr(),
            CMD_CONNECT,
            ATYP_DOMAIN,
            name.as_bytes(),
            echo.port(),
        )
        .await;
        assert_eq!(code, REP_NOT_ALLOWED, "{name}");
    }
}

#[tokio::test]
async fn allow_private_reaches_loopback_but_not_metadata() {
    let echo = echo_server().await;
    let p = proxy(NetworkPolicy::AllowPrivate).await;
    let (code, mut s) = socks_request(
        p.addr(),
        CMD_CONNECT,
        ATYP_IPV4,
        &[127, 0, 0, 1],
        echo.port(),
    )
    .await;
    assert_eq!(code, REP_SUCCEEDED);
    s.write_all(b"ping through proxy").await.unwrap();
    let mut buf = [0u8; 18];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping through proxy");

    let (code, _) =
        socks_request(p.addr(), CMD_CONNECT, ATYP_IPV4, &[169, 254, 169, 254], 80).await;
    assert_eq!(code, REP_NOT_ALLOWED);
    let (code, _) = socks_request(
        p.addr(),
        CMD_CONNECT,
        ATYP_DOMAIN,
        b"metadata.google.internal",
        80,
    )
    .await;
    assert_eq!(code, REP_NOT_ALLOWED);
    let (code, _) = socks_request(p.addr(), CMD_CONNECT, ATYP_DOMAIN, b"100.100.100.200", 80).await;
    assert_eq!(code, REP_NOT_ALLOWED);
}

#[tokio::test]
async fn udp_associate_and_bind_are_not_supported() {
    let p = proxy(NetworkPolicy::AllowPrivate).await;
    let (code, _) = socks_request(p.addr(), CMD_UDP_ASSOCIATE, ATYP_IPV4, &[0, 0, 0, 0], 0).await;
    assert_eq!(code, REP_COMMAND_NOT_SUPPORTED);
    let (code, _) = socks_request(p.addr(), 0x02, ATYP_IPV4, &[127, 0, 0, 1], 80).await;
    assert_eq!(code, REP_COMMAND_NOT_SUPPORTED);
}

#[tokio::test]
async fn requires_no_auth_method() {
    let p = proxy(NetworkPolicy::AllowPrivate).await;
    let mut s = TcpStream::connect(p.addr()).await.unwrap();
    // Offer only username/password auth: the proxy must refuse (0xFF).
    s.write_all(&[5, 1, 2]).await.unwrap();
    let mut greet = [0u8; 2];
    s.read_exact(&mut greet).await.unwrap();
    assert_eq!(greet, [5, 0xFF]);
}
