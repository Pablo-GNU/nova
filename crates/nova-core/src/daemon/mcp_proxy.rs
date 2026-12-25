use std::{collections::HashMap, convert::Infallible, error::Error, sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}}, time::Duration};
use futures_util::stream;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{body::{Bytes, Frame, Incoming}, header::{HeaderName, HeaderValue}, service::service_fn, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::{watch, Semaphore, OwnedSemaphorePermit}, task::{JoinHandle, JoinSet}};

pub(crate) struct Upstream { pub url: String, pub headers: Vec<(String, String)>, pub secret_values: Vec<String>, pub guard_home_assistant: bool, pub audit_blocked: Option<Arc<dyn Fn(Option<&str>) + Send + Sync>> }
pub(crate) type Resolver = Arc<dyn Fn(&str) -> Option<Upstream> + Send + Sync>;
type BoxError = Box<dyn Error + Send + Sync>;
type ProxyBody = UnsyncBoxBody<Bytes, BoxError>;
struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop { fn drop(&mut self) { self.0.abort(); } }
struct Ctx { token: String, resolve: Resolver, trusted: Arc<dyn Fn() -> bool + Send + Sync>, permits: Arc<Semaphore>, waiting: Mutex<HashMap<String, Weak<Semaphore>>>, waiting_logs: Mutex<HashMap<String, std::time::Instant>>, header_timeout: Duration }

#[cfg(test)]
pub(crate) async fn serve(listener: TcpListener, token: String, resolve: Resolver, shutdown: watch::Receiver<bool>) {
    serve_with_timeout(listener, token, resolve, shutdown, Duration::from_secs(120)).await;
}

pub(crate) async fn serve_with_trust(listener: TcpListener, token: String, resolve: Resolver, shutdown: watch::Receiver<bool>, trusted: Arc<dyn Fn() -> bool + Send + Sync>) {
    serve_with_timeout_and_trust(listener, token, resolve, shutdown, Duration::from_secs(120), trusted).await;
}

#[cfg(test)]
async fn serve_with_timeout(listener: TcpListener, token: String, resolve: Resolver, shutdown: watch::Receiver<bool>, header_timeout: Duration) {
    serve_with_timeout_and_trust(listener, token, resolve, shutdown, header_timeout, Arc::new(|| true)).await;
}

async fn serve_with_timeout_and_trust(listener: TcpListener, token: String, resolve: Resolver, mut shutdown: watch::Receiver<bool>, header_timeout: Duration, trusted: Arc<dyn Fn() -> bool + Send + Sync>) {
    if *shutdown.borrow() { return; }
    let ctx = Arc::new(Ctx { token, resolve, trusted, permits: Arc::new(Semaphore::new(64)), waiting: Mutex::new(HashMap::new()), waiting_logs: Mutex::new(HashMap::new()), header_timeout });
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
pub(crate) fn unique_json(bytes: &[u8]) -> Option<serde_json::Value> {
    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
    struct Unique(serde_json::Value);
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Parse;
            impl<'de> Visitor<'de> for Parse {
                type Value = Unique;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("JSON without duplicate keys") }
                fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Unique,E> { Ok(Unique(v.into())) }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Unique,E> { Ok(Unique(v.into())) }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Unique,E> { Ok(Unique(v.into())) }
                fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Unique,E> { serde_json::Number::from_f64(v).map(|n| Unique(n.into())).ok_or_else(|| E::custom("invalid number")) }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Unique,E> { Ok(Unique(v.into())) }
                fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Unique,E> { Ok(Unique(v.into())) }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Unique,E> { Ok(Unique(serde_json::Value::Null)) }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique,A::Error> { let mut values = Vec::new(); while let Some(Unique(value)) = seq.next_element()? { values.push(value); } Ok(Unique(values.into())) }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique,A::Error> { let mut values = serde_json::Map::new(); while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? { if values.insert(key, value).is_some() { return Err(serde::de::Error::custom("duplicate key")); } } Ok(Unique(values.into())) }
            }
            d.deserialize_any(Parse)
        }
    }
    serde_json::from_slice::<Unique>(bytes).ok().map(|value| value.0)
}

fn blocked_call(id: &serde_json::Value, name: &str, args: &serde_json::Value) -> Response<ProxyBody> {
    let hint = if matches!(name, "HassTurnOn" | "HassTurnOff" | "intent__HassTurnOn" | "intent__HassTurnOff")
        && crate::services::action_policy::classify_home_assistant_tool(name, &serde_json::json!({"domain":args.get("domain")})) == crate::services::action_policy::Decision::Hold {
        " Si es una luz, una escena o un reproductor, repite la llamada indicando domain."
    } else { "" };
    let text = format!("Esta acción necesita la aprobación del usuario y NO se ha hecho. Pídela con la herramienta http_request de Nova al servicio de Home Assistant con su entity_id: quedará pendiente en el móvil y en el PC. No busques otra vía.{hint}");
    blocked_response(id, &text)
}

pub(crate) fn blocked_value(id: &serde_json::Value, text: &str) -> serde_json::Value {
    serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,"content":[{"type":"text","text":text}]}})
}

pub(crate) fn allowed_method(method: &str) -> bool {
    method.starts_with("notifications/") || matches!(method, "initialize" | "ping" | "tools/list" | "resources/list" | "resources/templates/list" | "resources/read" | "prompts/list" | "prompts/get" | "logging/setLevel" | "completion/complete")
}

fn blocked_response(id: &serde_json::Value, text: &str) -> Response<ProxyBody> {
    let body = blocked_value(id, text).to_string();
    Response::builder().status(StatusCode::OK).header(hyper::header::CONTENT_TYPE, "application/json").body(Full::new(Bytes::from(body)).map_err(|never| match never {}).boxed_unsync()).unwrap()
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
    let untrusted_user = !upstream.guard_home_assistant && !(ctx.trusted)();
    let audit_untrusted = || { if upstream.guard_home_assistant || untrusted_user { if let Some(audit) = &upstream.audit_blocked { audit(None); } } };
    if req.headers().get(hyper::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()).is_some_and(|n| n > LIMIT as u64) {
        audit_untrusted();
        return fail(&id, "request too large", StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (parts, body) = req.into_parts();
    let oversized = Arc::new(AtomicBool::new(false));
    let body: ProxyBody = if (upstream.guard_home_assistant || untrusted_user) && parts.method == Method::POST {
        let mut types = parts.headers.get_all(hyper::header::CONTENT_TYPE).iter();
        let content_type_ok = types.next().and_then(|v| v.to_str().ok()).is_some_and(|v| {
            let mut parts = v.split(';');
            parts.next().is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
                && parts.all(|part| {
                    if part.trim().is_empty() {
                        return true;
                    }
                    let Some((name, value)) = part.trim().split_once('=') else { return false; };
                    if !name.trim().eq_ignore_ascii_case("charset") { return true; }
                    let value = value.trim();
                    let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(value);
                    value.eq_ignore_ascii_case("utf-8")
                })
        }) && types.next().is_none();
        if parts.headers.contains_key(hyper::header::TRANSFER_ENCODING) || !content_type_ok { audit_untrusted(); return fixed(StatusCode::BAD_REQUEST, "invalid request"); }
        let bytes = match tokio::time::timeout(ctx.header_timeout,
            Limited::new(body, 1024 * 1024).collect()).await {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(_)) => {
                audit_untrusted();
                return fixed(StatusCode::PAYLOAD_TOO_LARGE, "request too large");
            }
            Err(_) => {
                audit_untrusted();
                return fixed(StatusCode::REQUEST_TIMEOUT, "request timed out");
            }
        };
        let Some(value) = unique_json(&bytes) else { audit_untrusted(); return fixed(StatusCode::BAD_REQUEST, "invalid request"); };
        let Some(object) = value.as_object() else { audit_untrusted(); return fixed(StatusCode::BAD_REQUEST, "invalid request"); };
        match object.get("method") {
            None if object.contains_key("id") && (object.contains_key("result") || object.contains_key("error")) => (),
            Some(serde_json::Value::String(method)) if method == "tools/call" => {
                let params = object.get("params").and_then(|v| v.as_object());
                let name = params.and_then(|p| p.get("name")).and_then(|v| v.as_str()).unwrap_or("");
                let args = params.and_then(|p| p.get("arguments")).unwrap_or(&serde_json::Value::Null);
                if untrusted_user || crate::services::action_policy::classify_home_assistant_tool(name, args) == crate::services::action_policy::Decision::Hold {
                    let safe = (!name.is_empty() && name.len() <= 200 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')).then_some(name);
                    if let Some(audit) = &upstream.audit_blocked { audit(safe); }
                    let id = object.get("id").unwrap_or(&serde_json::Value::Null);
                    return if untrusted_user { blocked_response(id, crate::services::turn_origin::REFUSAL) } else { blocked_call(id, name, args) };
                }
            }
            Some(serde_json::Value::String(method)) if allowed_method(method) => (),
            _ => { audit_untrusted(); return fixed(StatusCode::FORBIDDEN, "method refused"); },
        }
        Full::new(bytes).map_err(|never| match never {}).boxed_unsync()
    } else {
        let flag = oversized.clone();
        Limited::new(body, LIMIT).map_err(move |err: BoxError| -> BoxError { if err.is::<http_body_util::LengthLimitError>() { flag.store(true, Ordering::Relaxed); } std::io::Error::other("request body failed").into() }).boxed_unsync()
    };
    let (ep, socket) = match tokio::time::timeout(Duration::from_secs(10), crate::services::mcp_probe::connect(&upstream.url)).await {
        Ok(Ok(value)) => value,
        _ => return fail(&id, "upstream connection failed", StatusCode::BAD_GATEWAY),
    };
    let (mut sender, connection) = match hyper::client::conn::http1::handshake(TokioIo::new(socket)).await {
        Ok(value) => value, Err(_) => return fail(&id, "upstream connection failed", StatusCode::BAD_GATEWAY),
    };
    let driver = AbortOnDrop(tokio::spawn(async move { let _ = connection.await; }));
    let mut secrets: Vec<Vec<u8>> = upstream.secret_values.iter().map(|value| value.as_bytes().to_vec()).collect();
    let mut request = Request::builder().method(&parts.method).uri(&ep.path);
    let Some(headers) = request.headers_mut() else { return fail(&id, "invalid request", StatusCode::BAD_GATEWAY); };
    let hop_headers = connection_names(&parts.headers);
    for (name, value) in &parts.headers { if allowed_request(name) && !hop_headers.contains(name) { headers.append(name, value.clone()); } }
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
    let request = match request.body(body) { Ok(r) => r, Err(_) => return fail(&id, "invalid request", StatusCode::BAD_GATEWAY) };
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
    async fn proxy_guard_rejects_non_utf8_charset_and_audits() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let remote = tokio::spawn(async move {
            loop {
                let (mut socket, _) = upstream.accept().await.unwrap();
                let mut buf = [0; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }
        });
        for guarded in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let audits = Arc::new(Mutex::new(Vec::new()));
            let seen = audits.clone();
            let resolve: Resolver = Arc::new(move |_| {
                let seen = seen.clone();
                Some(Upstream { url: format!("http://{upstream_addr}/"), headers: vec![],
                    secret_values: vec![], guard_home_assistant: guarded,
                    audit_blocked: Some(Arc::new(move |name| {
                        seen.lock().unwrap().push(name.map(str::to_owned));
                    })) })
            });
            let (stop, rx) = watch::channel(false);
            let server = tokio::spawn(serve_with_timeout_and_trust(listener, "token".into(),
                resolve, rx, Duration::from_secs(2), Arc::new(|| false)));
            for (content_type, status) in [
                ("application/json; charset=iso-8859-1", "400"),
                ("application/json; CHARSET=\"UTF-16\"", "400"),
                ("application/json; charset=utf-8", "200"),
                ("application/json; CHARSET=\"UtF-8\"", "200"),
                ("application/json", "200"),
                ("application/json;", "200"),
            ] {
                let body = br#"{"method":"ping"}"#;
                let request = format!("POST /mcp/a HTTP/1.1\r\nHost: local\r\n\
                    X-Nova-Proxy-Token: token\r\nContent-Type: {content_type}\r\n\
                    Content-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(),
                    std::str::from_utf8(body).unwrap());
                let response = raw_request(addr, request.as_bytes()).await;
                assert!(response.starts_with(&format!("HTTP/1.1 {status}")), "{response}");
            }
            assert_eq!(&*audits.lock().unwrap(), &[None, None]);
            stop.send(true).unwrap();
            server.await.unwrap();
        }
        remote.abort();
    }

    #[tokio::test]
    async fn proxy_guard_times_out_incomplete_body_and_audits() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for guarded in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let audits = Arc::new(Mutex::new(Vec::new()));
            let seen = audits.clone();
            let resolve: Resolver = Arc::new(move |_| {
                let seen = seen.clone();
                Some(Upstream { url: "http://127.0.0.1:1/".into(), headers: vec![],
                    secret_values: vec![], guard_home_assistant: guarded,
                    audit_blocked: Some(Arc::new(move |name| {
                        seen.lock().unwrap().push(name.map(str::to_owned));
                    })) })
            });
            let (stop, rx) = watch::channel(false);
            let server = tokio::spawn(serve_with_timeout_and_trust(listener, "token".into(),
                resolve, rx, Duration::from_millis(100), Arc::new(|| false)));
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            socket.write_all(b"POST /mcp/a HTTP/1.1\r\nHost: local\r\n\
                X-Nova-Proxy-Token: token\r\nContent-Type: application/json\r\n\
                Content-Length: 100\r\nConnection: close\r\n\r\n{").await.unwrap();
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut response))
                .await.expect("body timeout").unwrap();
            assert!(response.starts_with(b"HTTP/1.1 408"));
            assert_eq!(&*audits.lock().unwrap(), &[None]);
            stop.send(true).unwrap();
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn proxy_untrusted_user_tools_refused_and_trusted_streams() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let remote = tokio::spawn(async move {
            loop { let Ok((mut socket, _)) = upstream.accept().await else { break; }; let tx = seen_tx.clone(); tokio::spawn(async move {
                let mut all = Vec::new(); let mut buf = [0; 4096];
                loop { let n = socket.read(&mut buf).await.unwrap(); if n == 0 { break; } all.extend_from_slice(&buf[..n]); if let Some(pos) = all.windows(4).position(|w| w == b"\r\n\r\n") { let head = String::from_utf8_lossy(&all[..pos]).to_ascii_lowercase(); let len = head.lines().find_map(|s| s.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0); if all.len() >= pos + 4 + len { tx.send(all[pos+4..pos+4+len].to_vec()).unwrap(); break; } } }
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }); }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let audit = Arc::new(Mutex::new(Vec::new())); let audit_calls = audit.clone();
        let resolve: Resolver = Arc::new(move |_| { let audit = audit_calls.clone(); Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values: vec![], guard_home_assistant: false, audit_blocked: Some(Arc::new(move |name| audit.lock().unwrap().push(name.map(str::to_owned)))) }) });
        let trusted = Arc::new(AtomicBool::new(false)); let flag = trusted.clone();
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve_with_trust(listener, "token".into(), resolve, rx, Arc::new(move || flag.load(Ordering::SeqCst))));
        let send = |body: &'static [u8]| async move { let mut req = format!("POST /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).into_bytes(); req.extend(body); raw_request(addr, &req).await };
        let call = br#"{ "jsonrpc":"2.0", "id":7, "method":"tools/call", "params":{"name":"example"} }"#;
        let response = send(call).await;
        let json: serde_json::Value = serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"jsonrpc":"2.0","id":7,"result":{"isError":true,"content":[{"type":"text","text":crate::services::turn_origin::REFUSAL}]}}));
        assert!(seen_rx.try_recv().is_err()); assert_eq!(&*audit.lock().unwrap(), &[Some("example".to_owned())]);
        for malformed in [br#"[]"#.as_slice(), br#"{"method":"ping","method":"tools/call"}"#, br#"not json"#] { assert!(!send(malformed).await.starts_with("HTTP/1.1 200")); }
        assert_eq!(&*audit.lock().unwrap(), &[Some("example".to_owned()), None, None, None]);
        assert!(seen_rx.try_recv().is_err());
        let list = br#"{"jsonrpc":"2.0","id":8,"method":"tools/list"}"#;
        assert!(send(list).await.starts_with("HTTP/1.1 200")); assert_eq!(seen_rx.recv().await.unwrap(), list);
        trusted.store(true, Ordering::SeqCst);
        assert!(send(call).await.starts_with("HTTP/1.1 200")); assert_eq!(seen_rx.recv().await.unwrap(), call);
        stop.send(true).unwrap(); server.await.unwrap(); remote.abort();
    }

    #[tokio::test]
    async fn proxy_guards_home_assistant_tool_calls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = upstream.local_addr().unwrap();
        let remote = tokio::spawn(async move {
            if let Ok(Ok((mut socket, _))) = tokio::time::timeout(Duration::from_secs(2), upstream.accept()).await {
                let mut bytes = [0; 4096]; let _ = socket.read(&mut bytes).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
                true
            } else { false }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::<String>::new())); let audit_calls = calls.clone();
        let resolve: Resolver = Arc::new(move |_| { let calls = audit_calls.clone(); Some(Upstream { url: format!("http://{address}/api/mcp"), headers: vec![], secret_values: vec![], guard_home_assistant: true, audit_blocked: Some(Arc::new(move |name| calls.lock().unwrap().push(name.unwrap_or("").to_owned()))), }) });
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"HassTurnOff","arguments":{"name":"limit"}}}"#;
        let mut req = format!("POST /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).into_bytes(); req.extend(body);
        let response = raw_request(addr, &req).await;
        assert!(response.contains("Esta acción necesita la aprobación"), "{response}");
        assert!(response.contains("Si es una luz, una escena o un reproductor, repite la llamada indicando domain."), "{response}");
        assert_eq!(&*calls.lock().unwrap(), &["HassTurnOff"]);
        assert!(!remote.await.unwrap());
        stop.send(true).unwrap(); server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_guard_rejects_malformed_and_forwards_checked_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap(); let address = upstream.local_addr().unwrap();
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let remote = tokio::spawn(async move {
            loop { let Ok((mut socket, _)) = upstream.accept().await else { break; }; let tx = seen_tx.clone(); tokio::spawn(async move {
                let mut all = Vec::new(); let mut buf = [0; 4096];
                loop { let n = socket.read(&mut buf).await.unwrap(); if n == 0 { break; } all.extend_from_slice(&buf[..n]); if let Some(pos) = all.windows(4).position(|w| w == b"\r\n\r\n") { let head = String::from_utf8_lossy(&all[..pos]).to_ascii_lowercase(); let len = head.lines().find_map(|s| s.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0); if all.len() >= pos + 4 + len { tx.send(all[pos+4..pos+4+len].to_vec()).unwrap(); break; } } }
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }); }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let audits = Arc::new(Mutex::new(Vec::new()));
        let seen_audits = audits.clone();
        let resolve: Resolver = Arc::new(move |_| {
            let seen = seen_audits.clone();
            Some(Upstream { url: format!("http://{address}/api/mcp"), headers: vec![], secret_values: vec![], guard_home_assistant: true, audit_blocked: Some(Arc::new(move |name| seen.lock().unwrap().push(name.map(str::to_owned)))) })
        });
        let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
        let send = |body: Vec<u8>, content_type: &'static str| async move { let mut req = format!("POST /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).into_bytes(); req.extend(body); raw_request(addr, &req).await };
        let blocked = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"HassTurnOff","arguments":{"name":"limit"}}}"#;
        assert!(send(blocked.to_vec(), "application/json").await.contains("Esta acción necesita la aprobación"));
        for body in [br#"[]"#.as_slice(), br#"{"method":"ping","method":"tools/call"}"#, br#"{"method":"tools/call","params":{"name":"HassTurnOff","arguments":{"domain":"light","domain":"automation"}}}"#, br#"{"method":"ping"} true"#] { assert!(!send(body.to_vec(), "application/json").await.starts_with("HTTP/1.1 200")); }
        assert!(!send(br#"{"method":"ping"}"#.to_vec(), "text/plain").await.starts_with("HTTP/1.1 200"));
        assert!(!send(vec![b'x'; 1024*1024+1], "application/json").await.starts_with("HTTP/1.1 200"));
        let chunked = b"POST /mcp/a HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert!(!raw_request(addr, chunked).await.starts_with("HTTP/1.1 200"));
        assert!(!send(br#"{"method":"dangerous"}"#.to_vec(), "application/json").await.starts_with("HTTP/1.1 200"));
        assert_eq!(&*audits.lock().unwrap(), &[Some("HassTurnOff".to_owned()), None, None, None, None, None, None, None, None]);
        assert!(seen_rx.try_recv().is_err());
        for body in [br#"{ "jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"HassTurnOff","arguments":{"domain":"light"}} }"#.as_slice(), br#"{"jsonrpc":"2.0","id":3,"method":"initialize"}"#, br#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#] {
            assert!(send(body.to_vec(), "application/json").await.starts_with("HTTP/1.1 200"));
            assert_eq!(seen_rx.recv().await.unwrap(), body);
        }
        assert!(seen_rx.try_recv().is_err()); stop.send(true).unwrap(); server.await.unwrap(); remote.abort();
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
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values: vec![], guard_home_assistant: false, audit_blocked: None }));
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
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values: vec![], guard_home_assistant: false, audit_blocked: None }));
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
            (id == "id" && enabled.load(Ordering::SeqCst)).then(|| Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![], guard_home_assistant: false, audit_blocked: None })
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
            let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
            let (stop, rx) = watch::channel(false); let server = tokio::spawn(serve(listener, "token".into(), resolve, rx));
            let output = raw_request(addr, b"GET /mcp/id HTTP/1.1\r\nHost: local\r\nX-Nova-Proxy-Token: token\r\nConnection: close\r\n\r\n").await;
            assert!(output.starts_with("HTTP/1.1 502"), "{output}"); assert!(!output.to_ascii_lowercase().contains("location:"));
            task.await.unwrap(); stop.send(true).unwrap(); server.await.unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let resolve: Resolver = Arc::new(|_| Some(Upstream { url: "http://127.0.0.1:1/secret".into(), headers: vec![("authorization".into(), "secret123".into())], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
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
            let resolve: Resolver = Arc::new(move |_| flag.load(Ordering::SeqCst).then(|| Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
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
            let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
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
                let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/"), headers: vec![("authorization".into(), "secret123".into())], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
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
        let resolve: Resolver = Arc::new(move |_| Some(Upstream { url: format!("http://{address}/target?x=1"), headers: vec![("authorization".into(), "Bearer secret123".into()), ("mcp-custom".into(), "configured".into())], secret_values:vec![], guard_home_assistant: false, audit_blocked: None }));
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
        let resolve:Resolver=Arc::new(move |_| Some(Upstream { url:format!("http://{address}/"),headers:vec![("authorization".into(),"prefix-secret123-suffix".into())],secret_values:vec!["secret123".into()], guard_home_assistant: false, audit_blocked: None }));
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
