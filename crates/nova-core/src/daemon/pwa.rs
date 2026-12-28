use std::{convert::Infallible, net::{IpAddr, SocketAddr}, sync::Arc, time::Duration};

use http_body_util::Full;
use hyper::{body::{Bytes, Incoming}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::watch, task::JoinSet};
use tokio_rustls::{rustls, TlsAcceptor};

/// Parse a listener address restricted to the Tailscale IPv4 range.
pub fn parse_listen(value: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = value.parse().map_err(|_| "invalid PWA listen address")?;
    match address.ip() {
        IpAddr::V4(ip) if u32::from(ip) & 0xffc0_0000 == 0x6440_0000
            && address.port() != 0 => Ok(address),
        _ => Err("PWA listen address must be a Tailscale IPv4 address with a nonzero port".into()),
    }
}

pub struct PwaConfig {
    listen: SocketAddr,
    host: String,
    loopback: bool,
}

impl PwaConfig {
    pub fn new(listen: SocketAddr, name: &str) -> Result<Self, String> {
        parse_listen(&listen.to_string())?;
        if name.is_empty() || name.len() > 253 || !name.split('.').all(|label| {
            !label.is_empty() && label.len() <= 63 && !label.starts_with('-')
                && !label.ends_with('-') && label.bytes().all(|c|
                    c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        }) {
            return Err("invalid PWA host name".into());
        }
        Ok(Self { listen, host: format!("{name}:{}", listen.port()), loopback: false })
    }

    #[doc(hidden)]
    pub fn for_tests(listen: SocketAddr, name: &str) -> Self {
        assert_eq!(listen.ip(), IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        Self { listen, host: format!("{name}:{}", listen.port()), loopback: true }
    }
}

fn peer_allowed(peer: IpAddr, loopback: bool) -> bool {
    match peer {
        IpAddr::V4(ip) => {
            u32::from(ip) & 0xffc0_0000 == 0x6440_0000
                || loopback && ip == std::net::Ipv4Addr::LOCALHOST
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => peer_allowed(IpAddr::V4(ip), loopback),
            None => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        },
    }
}

struct StaticFile {
    path: &'static str,
    kind: &'static str,
    bytes: &'static [u8],
}

const FILES: &[StaticFile] = &[
    StaticFile { path: "/", kind: "text/html; charset=utf-8",
        bytes: include_bytes!("../../pwa/index.html") },
    StaticFile { path: "/manifest.webmanifest", kind: "application/manifest+json",
        bytes: include_bytes!("../../pwa/manifest.webmanifest") },
    StaticFile { path: "/sw.js", kind: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../pwa/sw.js") },
    StaticFile { path: "/icon-192.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/icon-192.png") },
    StaticFile { path: "/icon-512.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/icon-512.png") },
    StaticFile { path: "/apple-touch-icon.png", kind: "image/png",
        bytes: include_bytes!("../../pwa/apple-touch-icon.png") },
];

fn response(status: StatusCode, body: Bytes, kind: &'static str) -> Response<Full<Bytes>> {
    Response::builder().status(status).header("content-type", kind)
        .header("content-security-policy", concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; ",
            "img-src 'self' blob: data:; connect-src 'self'; manifest-src 'self'; ",
            "worker-src 'self'; media-src 'self' blob:; form-action 'none'; ",
            "base-uri 'none'; frame-ancestors 'none'"))
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cross-origin-opener-policy", "same-origin")
        .header("permissions-policy", "microphone=(self), camera=(), geolocation=()")
        .header("strict-transport-security", "max-age=31536000")
        .header("cache-control", "no-store")
        .body(Full::new(body)).unwrap()
}

fn respond(request: &Request<Incoming>, host: &str) -> Response<Full<Bytes>> {
    let mut hosts = request.headers().get_all(hyper::header::HOST).iter();
    if hosts.next().and_then(|v| v.to_str().ok()) != Some(host) || hosts.next().is_some() {
        return response(StatusCode::MISDIRECTED_REQUEST, Bytes::new(), "text/plain");
    }
    let Some(file) = FILES.iter().find(|file| file.path == request.uri().path()) else {
        return response(StatusCode::NOT_FOUND, Bytes::new(), "text/plain");
    };
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        let mut result = response(StatusCode::METHOD_NOT_ALLOWED, Bytes::new(), "text/plain");
        result.headers_mut().insert(hyper::header::ALLOW,
            hyper::header::HeaderValue::from_static("GET, HEAD"));
        return result;
    }
    let digest = Sha256::digest(file.bytes);
    let etag = format!("\"{}\"", digest.iter().map(|b| format!("{b:02x}"))
        .collect::<String>());
    let unchanged = request.headers().get_all(hyper::header::IF_NONE_MATCH).iter()
        .filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(','))
        .map(str::trim).any(|value| value == "*" || value.strip_prefix("W/")
            .unwrap_or(value) == etag);
    let status = if unchanged { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let body = if unchanged || request.method() == Method::HEAD {
        Bytes::new()
    } else {
        Bytes::from_static(file.bytes)
    };
    let mut result = response(status, body, file.kind);
    let headers = result.headers_mut();
    headers.insert(hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-cache"));
    headers.insert(hyper::header::ETAG, etag.parse().unwrap());
    if !unchanged {
        headers.insert(hyper::header::CONTENT_LENGTH,
            file.bytes.len().to_string().parse().unwrap());
    }
    result
}

pub async fn serve(listener: TcpListener, tls: Arc<rustls::ServerConfig>, config: PwaConfig,
    mut stop: watch::Receiver<bool>) {
    if listener.local_addr().ok() != Some(config.listen) { return; }
    let acceptor = TlsAcceptor::from(tls);
    let mut connections = JoinSet::new();
    loop {
        if *stop.borrow() { break; }
        tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() { break; }
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => (),
            accepted = listener.accept() => {
                let Ok((socket, peer)) = accepted else { break };
                if !peer_allowed(peer.ip(), config.loopback) { continue; }
                let acceptor = acceptor.clone();
                let host = config.host.clone();
                let mut connection_stop = stop.clone();
                connections.spawn(async move {
                    let stream = tokio::select! {
                        _ = connection_stop.changed() => return,
                        result = tokio::time::timeout(Duration::from_secs(10),
                            acceptor.accept(socket)) => match result {
                                Ok(Ok(stream)) => stream,
                                _ => return,
                            },
                    };
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10));
                    let service = service_fn(move |request: Request<Incoming>| {
                        let result = respond(&request, &host);
                        async move { Ok::<_, Infallible>(result) }
                    });
                    let connection = builder.serve_connection(TokioIo::new(stream), service);
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = &mut connection => (),
                        _ = async {
                            loop {
                                if *connection_stop.borrow() { break; }
                                if connection_stop.changed().await.is_err() { break; }
                            }
                        } => {
                            connection.as_mut().graceful_shutdown();
                            let _ = connection.await;
                        }
                    }
                });
            }
        }
    }
    drop(listener);
    if tokio::time::timeout(Duration::from_millis(1900), async {
        while connections.join_next().await.is_some() {}
    }).await.is_err() {
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_boundaries_and_mapped_addresses() {
        for (ip, production, test) in [
            ("100.63.255.255", false, false), ("100.64.0.0", true, true),
            ("100.127.255.255", true, true), ("100.128.0.0", false, false),
            ("fd7a:115c:a1df:ffff::1", false, false), ("fd7a:115c:a1e0::", true, true),
            ("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff", true, true),
            ("fd7a:115c:a1e1::", false, false), ("::ffff:100.64.0.1", true, true),
            ("::ffff:127.0.0.1", false, true), ("127.0.0.1", false, true),
            ("127.0.0.2", false, false), ("::1", false, false),
        ] {
            let ip = ip.parse().unwrap();
            assert_eq!(peer_allowed(ip, false), production, "{ip}");
            assert_eq!(peer_allowed(ip, true), test, "{ip}");
        }
    }
}
