use std::{collections::HashMap, convert::Infallible, error::Error, sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}}, time::Duration};
use futures_util::stream;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{body::{Bytes, Frame, Incoming}, header::{HeaderName, HeaderValue}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::{watch, Semaphore, OwnedSemaphorePermit}, task::{JoinHandle, JoinSet}};

pub(crate) struct Upstream { pub url: String, pub headers: Vec<(String, String)>, pub secret_values: Vec<String> }
pub(crate) type Resolver = Arc<dyn Fn(&str) -> Option<Upstream> + Send + Sync>;
type BoxError = Box<dyn Error + Send + Sync>;
type ProxyBody = UnsyncBoxBody<Bytes, BoxError>;
struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop { fn drop(&mut self) { self.0.abort(); } }
struct Ctx { token: String, resolve: Resolver, permits: Arc<Semaphore>, waiting: Mutex<HashMap<String, Weak<Semaphore>>>, waiting_logs: Mutex<HashMap<String, std::time::Instant>>, header_timeout: Duration }

pub(crate) async fn serve(listener: TcpListener, token: String, resolve: Resolver, shutdown: watch::Receiver<bool>) {
    serve_with_timeout(listener, token, resolve, shutdown, Duration::from_secs(120)).await;
}

async fn serve_with_timeout(listener: TcpListener, token: String, resolve: Resolver, mut shutdown: watch::Receiver<bool>, header_timeout: Duration) {
    if *shutdown.borrow() { return; }
    let ctx = Arc::new(Ctx { token, resolve, permits: Arc::new(Semaphore::new(64)), waiting: Mutex::new(HashMap::new()), waiting_logs: Mutex::new(HashMap::new()), header_timeout });
    let mut connections = JoinSet::new();
    let connection_permits = Arc::new(Semaphore::new(64));
    let mut connection_log: Option<std::time::Instant> = None;
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    let Ok(permit) = connection_permits.clone().try_acquire_owned() else {
                        if connection_log.is_none_or(|last| last.elapsed() >= Duration::from_secs(60)) {
                            eprintln!("mcp proxy: connection limit reached");
                            connection_log = Some(std::time::Instant::now());
                        }
                        continue;
                    };
                    let ctx = ctx.clone();
                    connections.spawn(async move {
                        let _permit = permit;
                        let service = service_fn(move |request| handle(request, ctx.clone()));
                        let mut builder = hyper::server::conn::http1::Builder::new();
                        builder.timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10));
                        let _ = builder.serve_connection(TokioIo::new(socket), service).await;
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            _ = connections.join_next(), if !connections.is_empty() => {},
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

fn fixed(status: StatusCode, message: &'static str) -> Response<ProxyBody> {
    let body = Full::new(Bytes::from_static(message.as_bytes())).map_err(|never| match never {}).boxed_unsync();
    Response::builder().status(status).body(body).unwrap()
}
fn fail(id: &str, reason: &'static str, status: StatusCode) -> Response<ProxyBody> {
    eprintln!("mcp proxy {id}: {reason}"); fixed(status, reason)
}
fn connection_names(headers: &hyper::HeaderMap) -> Vec<HeaderName> {
    headers.get_all(hyper::header::CONNECTION).iter().flat_map(|value| value.as_bytes().split(|b| *b == b','))
        .filter_map(|part| std::str::from_utf8(part).ok()?.trim().parse().ok()).collect()
}
fn allowed_request(name: &HeaderName) -> bool {
    matches!(name.as_str(), "content-type" | "accept" | "last-event-id" | "user-agent") || name.as_str().starts_with("mcp-")
}
fn allowed_response(name: &HeaderName) -> bool {
    matches!(name.as_str(), "content-type" | "content-length" | "cache-control" | "retry-after" | "www-authenticate") || name.as_str().starts_with("mcp-")
}
struct ResponseState { body: Incoming, masker: Masker, _driver: AbortOnDrop, _permit: OwnedSemaphorePermit, finished: bool }
async fn handle(req: Request<Incoming>, ctx: Arc<Ctx>) -> Result<Response<ProxyBody>, Infallible> {
    let result = handle_inner(req, ctx).await;
    Ok(result)
}
async fn handle_inner(req: Request<Incoming>, ctx: Arc<Ctx>) -> Response<ProxyBody> {
    let mut tokens = req.headers().get_all("x-nova-proxy-token").iter();
    let valid = tokens.next().is_some_and(|v| v.as_bytes().ct_eq(ctx.token.as_bytes()).into()) && tokens.next().is_none();
    if !valid { return fixed(StatusCode::FORBIDDEN, "forbidden"); }
    if !matches!(*req.method(), Method::POST | Method::GET | Method::DELETE) { return fixed(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"); }
    let Some(id) = req.uri().path().strip_prefix("/mcp/").filter(|s| !s.is_empty() && !s.contains('/')) else { return fixed(StatusCode::NOT_FOUND, "not found"); };
    if req.uri().query().is_some() { return fixed(StatusCode::NOT_FOUND, "not found"); }
    let id = id.to_owned();
    let Ok(permit) = ctx.permits.clone().try_acquire_owned() else { return fixed(StatusCode::SERVICE_UNAVAILABLE, "busy"); };
    let resolve = ctx.resolve.clone(); let lookup_id = id.clone();
    let Ok(Some(upstream)) = tokio::task::spawn_blocking(move || resolve(&lookup_id)).await else { return fixed(StatusCode::NOT_FOUND, "not found"); };
    let waiting = {
        let Ok(mut waiting) = ctx.waiting.lock() else { return fixed(StatusCode::SERVICE_UNAVAILABLE, "busy"); };
        waiting.retain(|_, entry| entry.strong_count() > 0);
        if let Some(existing) = waiting.get(&id).and_then(Weak::upgrade) { existing } else {
            let semaphore = Arc::new(Semaphore::new(16));
            waiting.insert(id.clone(), Arc::downgrade(&semaphore));
            semaphore
        }
    };
    let Ok(header_permit) = waiting.try_acquire_owned() else {
        if let Ok(mut logs) = ctx.waiting_logs.lock() {
            logs.retain(|_, last| last.elapsed() < Duration::from_secs(60));
            if !logs.contains_key(&id) {
                eprintln!("mcp proxy: server {id}: too many waiting requests");
                logs.insert(id.clone(), std::time::Instant::now());
            }
        }
        return fixed(StatusCode::SERVICE_UNAVAILABLE, "busy");
    };
    const LIMIT: usize = 16 * 1024 * 1024;
    if req.headers().get(hyper::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()).is_some_and(|n| n > LIMIT as u64) {
        return fail(&id, "request too large", StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (ep, socket) = match tokio::time::timeout(Duration::from_secs(10), crate::services::mcp_probe::connect(&upstream.url)).await {
        Ok(Ok(value)) => value,
        _ => return fail(&id, "upstream connection failed", StatusCode::BAD_GATEWAY),
    };
    let (mut sender, connection) = match hyper::client::conn::http1::handshake(TokioIo::new(socket)).await {
        Ok(value) => value, Err(_) => return fail(&id, "upstream connection failed", StatusCode::BAD_GATEWAY),
    };
    let driver = AbortOnDrop(tokio::spawn(async move { let _ = connection.await; }));
    let mut secrets: Vec<Vec<u8>> = upstream.secret_values.iter().map(|value| value.as_bytes().to_vec()).collect();
    let mut request = Request::builder().method(req.method()).uri(&ep.path);
    let Some(headers) = request.headers_mut() else { return fail(&id, "invalid request", StatusCode::BAD_GATEWAY); };
    let hop_headers = connection_names(req.headers());
    for (name, value) in req.headers() { if allowed_request(name) && !hop_headers.contains(name) { headers.append(name, value.clone()); } }
    let Ok(host) = HeaderValue::from_str(&ep.authority) else { return fail(&id, "invalid upstream", StatusCode::BAD_GATEWAY); };
    headers.insert(hyper::header::HOST, host);
    headers.insert(hyper::header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    for (name, value) in &upstream.headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else { return fail(&id, "invalid headers", StatusCode::BAD_GATEWAY); };
        if matches!(name.as_str(), "host" | "connection" | "transfer-encoding" | "content-length" | "accept-encoding" | "x-nova-proxy-token" | "upgrade" | "te" | "trailer" | "proxy-authorization" | "proxy-connection" | "keep-alive") { return fail(&id, "invalid headers", StatusCode::BAD_GATEWAY); }
        let Ok(mut parsed) = HeaderValue::from_str(value) else { return fail(&id, "invalid headers", StatusCode::BAD_GATEWAY); };
        parsed.set_sensitive(true); headers.insert(name, parsed);
        secrets.push(value.as_bytes().to_vec());
        if let Some((scheme, rest)) = value.split_once(' ') { if !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric()) { secrets.push(rest.as_bytes().to_vec()); } }
    }
    let oversized = Arc::new(AtomicBool::new(false)); let flag = oversized.clone();
    let limited = Limited::new(req.into_body(), LIMIT).map_err(move |err: BoxError| { if err.is::<http_body_util::LengthLimitError>() { flag.store(true, Ordering::Relaxed); } std::io::Error::other("request body failed") }).boxed_unsync();
    let request = match request.body(limited) { Ok(r) => r, Err(_) => return fail(&id, "invalid request", StatusCode::BAD_GATEWAY) };
    let response = match tokio::time::timeout(ctx.header_timeout, sender.send_request(request)).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) if oversized.load(Ordering::Relaxed) => return fail(&id, "request too large", StatusCode::PAYLOAD_TOO_LARGE),
        Ok(Err(_)) => return fail(&id, "upstream request failed", StatusCode::BAD_GATEWAY),
        Err(_) => return fail(&id, "upstream response timed out; the request may have completed, check before repeating it", StatusCode::GATEWAY_TIMEOUT),
    };
    drop(header_permit);
    if response.status().is_redirection() || response.status() == StatusCode::SWITCHING_PROTOCOLS || response.headers().get_all(hyper::header::CONTENT_ENCODING).iter().any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity")) {
        return fail(&id, "upstream response refused", StatusCode::BAD_GATEWAY);
    }
    let mut builder = Response::builder().status(response.status());
    let hop_headers = connection_names(response.headers());
    for (name, value) in response.headers() {
        if allowed_response(name) && !hop_headers.contains(name) {
            let mut masker = Masker::new(secrets.clone()); let mut data = masker.push(value.as_bytes()); data.extend(masker.finish());
            if name == hyper::header::CONTENT_LENGTH && data != value.as_bytes() { return fail(&id, "invalid upstream response", StatusCode::BAD_GATEWAY); }
            let Ok(value) = HeaderValue::from_bytes(&data) else { return fail(&id, "invalid upstream response", StatusCode::BAD_GATEWAY); };
            builder.headers_mut().unwrap().append(name, value);
        }
    }
    let state = ResponseState { body: response.into_body(), masker: Masker::new(secrets), _driver: driver, _permit: permit, finished: false };
    let frames = stream::unfold(state, |mut state| async move {
        loop {
            if state.finished { return None; }
            match state.body.frame().await {
                Some(Ok(frame)) => if let Ok(data) = frame.into_data() {
                    let data = state.masker.push(&data);
                    if !data.is_empty() { return Some((Ok::<_, BoxError>(Frame::data(Bytes::from(data))), state)); }
                },
                Some(Err(_)) => { state.finished = true; return Some((Err(std::io::Error::other("upstream response failed").into()), state)); }
                None => { state.finished = true; let data = state.masker.finish(); if !data.is_empty() { return Some((Ok(Frame::data(Bytes::from(data))), state)); } return None; }
            }
        }
    });
    builder.body(StreamBody::new(frames).boxed_unsync()).unwrap()
}

pub(crate) struct Masker { secrets: Vec<Vec<u8>>, tail: Vec<u8>, masked: Vec<bool> }
impl Masker {
    pub(crate) fn new(mut secrets: Vec<Vec<u8>>) -> Self {
        secrets.retain(|s| s.len() >= 4);
        secrets.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
        Self { secrets, tail: Vec::new(), masked: Vec::new() }
    }
    pub(crate) fn push(&mut self, data: &[u8]) -> Vec<u8> {
        self.tail.extend_from_slice(data);
        self.masked.resize(self.tail.len(), false);
        self.process(false)
    }
    pub(crate) fn finish(&mut self) -> Vec<u8> { self.process(true) }
    fn process(&mut self, end: bool) -> Vec<u8> {
        let mut output = Vec::new();
        let mut pos = 0;
        while pos < self.tail.len() {
            let remaining = &self.tail[pos..];
            if !end && self.secrets.iter().any(|s| s.len() > remaining.len() && s.starts_with(remaining)) { break; }
            for secret in self.secrets.iter().filter(|s| remaining.starts_with(s)) {
                self.masked[pos..pos + secret.len()].fill(true);
            }
            output.push(if self.masked[pos] { b'*' } else { remaining[0] });
            pos += 1;
        }
        self.tail.drain(..pos);
        self.masked.drain(..pos);
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn raw_request(addr: std::net::SocketAddr, request: &[u8]) -> String {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut socket = TcpStream::connect(addr).await.unwrap(); socket.write_all(request).await.unwrap();
            let mut data = Vec::new(); socket.read_to_end(&mut data).await.unwrap(); String::from_utf8_lossy(&data).into_owned()
        }).await.expect("request timed out")
    }
    #[tokio::test]
    async fn proxy_limits_connections_before_headers() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let (stop, rx) = watch::channel(false);
        let server = tokio::spawn(serve(listener, "token".into(), Arc::new(|_| None), rx));
        let mut clients = Vec::new();
        for _ in 0..64 {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
            clients.push(socket);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        for _ in 0..3 {
            let mut extra = TcpStream::connect(addr).await.unwrap();
            let _ = extra.write_all(b"GET / HTTP/1.1\r\nHost:").await;
            let mut byte = [0];
            let closed = tokio::time::timeout(Duration::from_secs(1), extra.read(&mut byte)).await.expect("extra connection was not closed");
            assert!(matches!(closed, Ok(0) | Err(_)));
        }
        drop(clients.pop());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let response = raw_request(addr, b"GET / HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n").await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        stop.send(true).unwrap(); tokio::time::timeout(Duration::from_secs(1), server).await.unwrap().unwrap();
    }

    #[test]
    fn limit_logs_are_rate_limited() {
        for (test, expected) in [
            ("daemon::mcp_proxy::tests::proxy_limits_connections_before_headers", "mcp proxy: connection limit reached"),
            ("daemon::mcp_proxy::tests::proxy_limits_waiting_headers_per_server", "mcp proxy: server a: too many waiting requests"),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", test, "--nocapture"]).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(stderr.lines().filter(|line| *line == expected).count(), 1, "{stderr}");
        }
    }

    #[tokio::test]
    async fn proxy_closes_incomplete_headers() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), Arc::new(|_| None), rx));
        let mut client = TcpStream::connect(addr).await.unwrap(); client.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
        let mut result = Vec::new();
        tokio::time::timeout(Duration::from_secs(12), client.read_to_end(&mut result)).await.expect("headers timeout did not close connection").unwrap();
        assert!(!result.starts_with(b"HTTP/1.1 200"));
        stop.send(true).unwrap(); server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_limits_waiting_headers_per_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
        let (ready, mut ready_rx) = tokio::sync::mpsc::channel(16);
        let upstream_task = tokio::spawn(async move {
            let mut held = Vec::new();
            for _ in 0..16 {
                let (mut socket, _) = upstream.accept().await.unwrap(); let mut b = [0; 4096]; socket.read(&mut b).await.unwrap();
                held.push(socket); ready.send(()).await.unwrap();
            }
            let (mut other, _) = upstream.accept().await.unwrap(); let mut b = [0; 4096]; other.read(&mut b).await.unwrap();
            other.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            held
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values: vec![] }));
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        let request = b"GET /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n";
        let mut clients = Vec::new();
        for _ in 0..16 { clients.push(tokio::spawn(raw_request(addr, request))); }
        for _ in 0..16 { tokio::time::timeout(Duration::from_secs(3), ready_rx.recv()).await.unwrap().unwrap(); }
        for _ in 0..3 {
            let rejected = raw_request(addr, request).await;
            assert!(rejected.starts_with("HTTP/1.1 503"), "{rejected}");
        }
        let other = raw_request(addr, b"GET /mcp/b HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
        assert!(other.starts_with("HTTP/1.1 200"), "{other}");
        let held = upstream_task.await.unwrap(); drop(held);
        for client in clients { let _ = client.await; }
        stop.send(true).unwrap(); server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_upstream_header_timeout_is_bounded() {
        use tokio::io::AsyncReadExt;
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
        let remote = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut data = [0; 4096]; assert_ne!(socket.read(&mut data).await.unwrap(), 0);
            let mut data = [0; 1]; assert_eq!(socket.read(&mut data).await.unwrap(), 0);
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values: vec![] }));
        let (stop, rx) = watch::channel(false);
        let server = tokio::spawn(serve_with_timeout(listener, "token".into(), resolve, rx, Duration::from_millis(100)));
        let response = raw_request(addr, b"GET /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
        assert!(response.starts_with("HTTP/1.1 504"), "{response}"); assert!(response.ends_with("upstream response timed out; the request may have completed, check before repeating it"));
        remote.await.unwrap(); stop.send(true).unwrap(); server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_refuses_invalid_and_disabled() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
        let enabled = Arc::new(AtomicBool::new(false)); let calls = Arc::new(AtomicUsize::new(0));
        let resolve: Resolver = { let enabled = enabled.clone(); let calls = calls.clone(); Arc::new(move |id| {
            calls.fetch_add(1, Ordering::SeqCst);
            (id == "id" && enabled.load(Ordering::SeqCst)).then(|| Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![] })
        }) };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        for (request, status) in [
            ("GET /mcp/id HTTP/1.1\r\nHost: local\r\nConnection: close\r\n\r\n", 403),
            ("GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: wrong\r\nConnection: close\r\n\r\n", 403),
            ("GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 403),
            ("PUT /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 405),
            ("GET /mcp/id/extra HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 404),
            ("GET /mcp/id?x=1 HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 404),
            ("GET /mcp/unknown HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 404),
            ("GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n", 404),
        ] { let response = raw_request(addr, request.as_bytes()).await; assert!(response.starts_with(&format!("HTTP/1.1 {status}")), "{response}"); }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(100), upstream.accept()).await.is_err());
        stop.send(true).unwrap(); tokio::time::timeout(std::time::Duration::from_secs(2), server).await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn proxy_refuses_redirect_compression_and_large_content_length() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for response in ["HTTP/1.1 302 Found\r\nLocation: http://example.invalid/\r\nContent-Length: 0\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n"] {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
            let task = tokio::spawn(async move { let (mut socket, _) = upstream.accept().await.unwrap(); let mut b = [0; 4096]; let _ = socket.read(&mut b).await; socket.write_all(response.as_bytes()).await.unwrap(); });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
            let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![] }));
            let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
            let output = raw_request(addr, b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
            assert!(output.starts_with("HTTP/1.1 502"), "{output}"); assert!(!output.to_ascii_lowercase().contains("location:"));
            task.await.unwrap(); stop.send(true).unwrap(); server.await.unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let resolve: Resolver = Arc::new(|_| Some(Upstream { url: "http://127.0.0.1:1/secret".into(), headers: vec![("authorization".into(), "secret123".into())], secret_values:vec![] }));
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        let output = raw_request(addr, b"POST /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nContent-Length: 16777217\r\nConnection: close\r\n\r\n").await;
        assert!(output.starts_with("HTTP/1.1 413"), "{output}");
        let output = raw_request(addr, b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
        assert!(output.starts_with("HTTP/1.1 502")); assert!(!output.contains("secret")); assert!(!output.contains("127.0.0.1"));
        stop.send(true).unwrap(); server.await.unwrap();
    }
    #[tokio::test]
    async fn proxy_disabling_applies_to_next_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use std::sync::atomic::{AtomicBool, Ordering};
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
            let task = tokio::spawn(async move { let (mut socket, _) = upstream.accept().await.unwrap(); let mut b=[0;4096]; let _ = socket.read(&mut b).await; socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap(); upstream });
            let enabled = Arc::new(AtomicBool::new(true)); let flag = enabled.clone();
            let resolve: Resolver = Arc::new(move |_| flag.load(Ordering::SeqCst).then(|| Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![] }));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
            let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
            let request = b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n";
            assert!(raw_request(addr, request).await.starts_with("HTTP/1.1 200")); let upstream = task.await.unwrap(); enabled.store(false, Ordering::SeqCst);
            assert!(raw_request(addr, request).await.starts_with("HTTP/1.1 404"));
            assert!(tokio::time::timeout(std::time::Duration::from_millis(100), upstream.accept()).await.is_err());
            stop.send(true).unwrap(); server.await.unwrap();
        }).await.expect("disable test timed out");
    }
    #[tokio::test]
    async fn proxy_rejects_oversized_chunked_request() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
            let task = tokio::spawn(async move { let (mut socket, _) = upstream.accept().await.unwrap(); let mut data = Vec::new(); let _ = socket.read_to_end(&mut data).await; data });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
            let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![] }));
            let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket.write_all(b"POST /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n1000001\r\n").await.unwrap();
            let _ = socket.write_all(&vec![b'x'; 16 * 1024 * 1024 + 1]).await;
            let _ = socket.write_all(b"\r\n0\r\n\r\n").await;
            let mut response = Vec::new(); let _ = socket.read_to_end(&mut response).await;
            let upstream_data = task.await.unwrap(); assert!(!upstream_data.ends_with(b"\r\n0\r\n\r\n"));
            assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 413"), "{}", String::from_utf8_lossy(&response));
            stop.send(true).unwrap(); server.await.unwrap();
        }).await.expect("chunk limit test timed out");
    }
    #[tokio::test]
    async fn proxy_sse_stream_disconnect_and_shutdown() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        for shutdown in [false, true] {
            tokio::time::timeout(std::time::Duration::from_secs(8), async {
                let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
                let task = tokio::spawn(async move {
                    let (mut socket, _) = upstream.accept().await.unwrap(); let mut b = [0; 4096]; let _ = socket.read(&mut b).await.unwrap();
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
                    socket.write_all(b"a\r\ndata: secr\r\n").await.unwrap(); tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    socket.write_all(b"7\r\net123\n\n\r\n").await.unwrap();
                    assert_eq!(socket.read(&mut b).await.unwrap(), 0, "upstream remained connected");
                });
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
                let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![("authorization".into(), "secret123".into())], secret_values:vec![] }));
                let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve_with_timeout(listener, "token".into(), resolve, rx, Duration::from_millis(100)));
                let mut client = TcpStream::connect(addr).await.unwrap();
                client.write_all(b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\n\r\n").await.unwrap();
                let mut all = Vec::new(); let mut b = [0; 4096];
                while !all.windows(4).any(|w| w == b"**\n\n") { let n = client.read(&mut b).await.unwrap(); assert_ne!(n, 0); all.extend_from_slice(&b[..n]); }
                assert!(!all.windows(9).any(|w| w == b"secret123"));
                if shutdown { stop.send(true).unwrap(); server.await.unwrap(); let n = client.read(&mut b).await.unwrap(); assert_eq!(n, 0); } else { drop(client); task.await.unwrap(); stop.send(true).unwrap(); server.await.unwrap(); return; }
                task.await.unwrap();
            }).await.expect("stream test timed out");
        }
    }
    #[tokio::test]
    async fn proxy_injects_header_and_masks_response() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = upstream.local_addr().unwrap();
        let remote = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut request = vec![0; 8192]; let n = socket.read(&mut request).await.unwrap();
            let text = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
            assert!(text.starts_with("get /target?x=1 http/1.1"));
            assert!(text.contains("authorization: bearer secret123")); assert!(!text.contains("authorization: client"));
            assert!(!text.contains("x-nova-proxy-token")); assert!(!text.contains("cookie:"));
            assert!(text.contains("mcp-session-id: session1")); assert!(text.contains("mcp-custom: configured")); assert!(!text.contains("mcp-custom: client")); assert!(!text.contains("mcp-hop:"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nMcp-Session-Id: secret123\r\nConnection: close\r\n\r\nsecret123").await.unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address_proxy = listener.local_addr().unwrap();
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/target?x=1"), headers: vec![("authorization".into(), "Bearer secret123".into()), ("mcp-custom".into(), "configured".into())], secret_values:vec![] }));
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        let run = async {
            let mut socket = TcpStream::connect(address_proxy).await.unwrap();
            socket.write_all(b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nAuthorization: client\r\nCookie: client\r\nMcp-Session-Id: session1\r\nMcp-Custom: client\r\nMcp-Hop: secret\r\nConnection: close, mcp-hop\r\n\r\n").await.unwrap();
            let mut response = Vec::new(); socket.read_to_end(&mut response).await.unwrap();
            let text = String::from_utf8(response).unwrap().to_ascii_lowercase();
            assert!(text.starts_with("http/1.1 200"), "{text}"); assert!(text.contains("mcp-session-id: *********"));
            assert!(text.contains("content-length: 9")); assert!(text.ends_with("*********"));
            remote.await.unwrap();
        };
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), run).await;
        let _ = stop.send(true); server.await.unwrap(); outcome.expect("proxy timed out");
    }
    #[tokio::test]
    async fn proxy_masks_bare_secret_in_embedded_header_across_chunks() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream=TcpListener::bind("127.0.0.1:0").await.unwrap(); let address=upstream.local_addr().unwrap();
        let remote=tokio::spawn(async move {
            let (mut socket,_)=upstream.accept().await.unwrap(); let mut request=[0;4096]; let n=socket.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..n]).to_ascii_lowercase().contains("authorization: prefix-secret123-suffix"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nsecr\r\n").await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            socket.write_all(b"5\r\net123\r\n0\r\n\r\n").await.unwrap();
        });
        let listener=TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr=listener.local_addr().unwrap();
        let resolve:Resolver=Arc::new(move |_| Some(Upstream { url:format!("http://{address}/"),headers:vec![("authorization".into(),"prefix-secret123-suffix".into())],secret_values:vec!["secret123".into()] }));
        let (stop,rx)=watch::channel(false); let server=tokio::spawn(serve(listener,"token".into(),resolve,rx));
        let output=raw_request(addr,b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
        remote.await.unwrap(); stop.send(true).unwrap(); server.await.unwrap();
        assert!(output.starts_with("HTTP/1.1 200")); assert!(!output.contains("secret123")); assert!(output.contains("****"));
    }
    #[test]
    fn masker_all_splits_and_length() {
        let input = b"data: Bearer abcd1234, abcd1234!\n\n";
        let expected = b"data: ***************, ********!\n\n";
        for split in 0..=input.len() {
            let mut m = Masker::new(vec![b"Bearer abcd1234".to_vec(), b"abcd1234".to_vec()]);
            let mut result = m.push(&input[..split]); result.extend(m.push(&input[split..])); result.extend(m.finish());
            assert_eq!(result, expected, "split {split}"); assert_eq!(result.len(), input.len());
        }
    }
    #[test]
    fn masker_overlaps_and_event_flush() {
        let mut m = Masker::new(vec![b"abcd".to_vec(), b"abcdef".to_vec()]);
        let mut output = m.push(b"abc"); assert!(output.is_empty());
        output.extend(m.push(b"def\n\n")); assert_eq!(output, b"******\n\n");
        assert!(m.finish().is_empty());
        let mut m = Masker::new(vec![b"abcdef".to_vec(), b"defghi".to_vec()]);
        let mut output = m.push(b"abcdef"); output.extend(m.push(b"ghi!")); output.extend(m.finish());
        assert_eq!(output, b"*********!");
    }
}
