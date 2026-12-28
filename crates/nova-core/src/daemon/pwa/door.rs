use std::{collections::HashMap, io, sync::{Arc, Weak, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use http_body_util::{BodyExt, Limited, StreamBody};
use hyper::{body::{Bytes, Incoming}, header, Method, Request, Response, StatusCode};
use serde::Deserialize;
use tokio::{io::{AsyncRead, AsyncReadExt, AsyncWriteExt}, sync::{mpsc, watch, Mutex, OwnedSemaphorePermit,
    Semaphore}, task::JoinSet};
use tokio_tungstenite::{tungstenite::{handshake::derive_accept_key,
    protocol::{frame::coding::CloseCode, CloseFrame, Message, Role, WebSocketConfig}},
    WebSocketStream};

pub trait Backend: Send + Sync + 'static {
    fn pair<'a>(&'a self, code: &'a str, name: &'a str)
        -> BoxFuture<'a, Result<String, PairRefusal>>;
    fn resolve<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Option<Session>, ()>>;
    fn open<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, Result<Channel, ()>>;
    fn leave<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, Result<(), ()>>;
    fn file<'a>(&'a self, _node_id: &'a str, _id: &'a str) -> BoxFuture<'a, Option<FileBody>> {
        Box::pin(async { None })
    }
}

pub struct FileBody {
    pub name: String,
    pub mime: String,
    pub length: u64,
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairRefusal { WrongCode, Expired, NoCode, TooMany, Busy }

pub struct Session { pub node_id: String, pub renewed: bool }
pub struct Channel {
    pub to_gateway: mpsc::Sender<Frame>,
    pub from_gateway: mpsc::Receiver<Frame>,
    pub closed: watch::Receiver<bool>,
}
pub enum Frame { Text(String), Binary(Bytes) }

#[derive(Clone, Copy)]
pub struct DoorTimeouts {
    ping: Duration,
    silence: Duration,
    slow: Duration,
    body: Duration,
    pair: Duration,
    backend: Duration,
    file_wait: Duration,
    file_idle: Duration,
    pub(super) stop: Duration,
}
impl Default for DoorTimeouts {
    fn default() -> Self {
        Self { ping: Duration::from_secs(20), silence: Duration::from_secs(60),
            slow: Duration::from_secs(10), body: Duration::from_secs(10),
            pair: Duration::from_secs(30), backend: Duration::from_secs(10),
            file_wait: Duration::from_secs(10), file_idle: Duration::from_secs(30),
            stop: Duration::from_millis(1900) }
    }
}
impl DoorTimeouts {
    #[doc(hidden)]
    pub fn for_tests() -> Self {
        Self { ping: Duration::from_millis(50), silence: Duration::from_millis(250),
            slow: Duration::from_millis(200), body: Duration::from_millis(200),
            pair: Duration::from_millis(1100), backend: Duration::from_millis(1100),
            file_wait: Duration::from_millis(200), file_idle: Duration::from_secs(30),
            stop: Duration::from_millis(1500) }
    }
    #[doc(hidden)]
    pub fn with_file_idle_for_tests(mut self, idle: Duration) -> Self {
        self.file_idle = idle;
        self
    }
    #[doc(hidden)]
    pub fn with_silence_for_tests(mut self, silence: Duration) -> Self {
        self.silence = silence;
        self
    }
    #[doc(hidden)]
    pub fn with_slow_for_tests(mut self, slow: Duration) -> Self {
        self.slow = slow;
        self
    }
}

type Permits = Arc<(OwnedSemaphorePermit, OwnedSemaphorePermit)>;
type Socket = WebSocketStream<hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>>;

pub(super) struct Hub {
    current: Mutex<HashMap<String, (u64, watch::Sender<bool>)>>,
    next: AtomicU64,
    tasks: Mutex<JoinSet<()>>,
    pairing: Semaphore,
    open_log: std::sync::Mutex<Option<std::time::Instant>>,
    files: Mutex<HashMap<String, Weak<Semaphore>>>,
    timeouts: DoorTimeouts,
}
impl Hub {
    pub(super) fn new(timeouts: DoorTimeouts) -> Self {
        Self { current: Mutex::new(HashMap::new()), next: AtomicU64::new(0),
            tasks: Mutex::new(JoinSet::new()), pairing: Semaphore::new(1),
            open_log: std::sync::Mutex::new(None), files: Mutex::new(HashMap::new()), timeouts }
    }
    async fn file_permit(&self, node: &str) -> Option<OwnedSemaphorePermit> {
        let mut files = self.files.lock().await;
        files.retain(|_, entry| entry.strong_count() > 0);
        let slots = files.get(node).and_then(Weak::upgrade).unwrap_or_else(|| {
            let slots = Arc::new(Semaphore::new(4));
            files.insert(node.to_owned(), Arc::downgrade(&slots));
            slots
        });
        drop(files);
        tokio::time::timeout(self.timeouts.file_wait, slots.acquire_owned()).await.ok()?.ok()
    }
    fn log_open_failure(&self) {
        let mut last = self.open_log.lock().unwrap_or_else(|error| error.into_inner());
        if last.is_none_or(|instant| instant.elapsed() >= Duration::from_secs(60)) {
            eprintln!("pwa: backend open failed");
            *last = Some(std::time::Instant::now());
        }
    }
    pub(super) async fn finish(&self) {
        let mut tasks = self.tasks.lock().await;
        while tasks.join_next().await.is_some() {}
    }
    pub(super) async fn abort(&self) {
        self.tasks.lock().await.abort_all();
    }
}

const COOKIE: &str = "__Host-nova-pwa";
const ATTRS: &str = "; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=34560000";
const CLEAR: &str = "__Host-nova-pwa=; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";

fn json(status: StatusCode, body: &'static str, host: &str) -> Response<super::PwaBody> {
    super::response(status, Bytes::from_static(body.as_bytes()), "application/json", host)
}

fn origin(request: &Request<Incoming>, host: &str) -> bool {
    let mut values = request.headers().get_all(header::ORIGIN).iter();
    let value = values.next().and_then(|v| v.to_str().ok());
    value == Some(format!("https://{host}").as_str()) && values.next().is_none()
}

fn cookie(request: &Request<Incoming>) -> Result<Option<&str>, ()> {
    let mut token = None;
    for value in request.headers().get_all(header::COOKIE) {
        let value = value.to_str().map_err(|_| ())?;
        for part in value.split(';') {
            let Some((name, value)) = part.trim().split_once('=') else { continue };
            if name == COOKIE {
                if token.is_some() || !valid_token(value) { return Err(()); }
                token = Some(value);
            }
        }
    }
    Ok(token)
}

async fn resolve(backend: &dyn Backend, token: &str, timeouts: DoorTimeouts)
    -> Result<Option<Session>, ()> {
    match tokio::time::timeout(timeouts.backend, backend.resolve(token)).await {
        Ok(result) => result,
        Err(_) => { eprintln!("pwa: backend resolve timed out"); Err(()) }
    }
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn set_cookie(response: &mut Response<super::PwaBody>, token: &str) -> Result<(), ()> {
    if !valid_token(token) { return Err(()); }
    let value = format!("{COOKIE}={token}{ATTRS}").parse().map_err(|_| ())?;
    response.headers_mut().insert(header::SET_COOKIE, value);
    Ok(())
}

enum ReadEnd { Closed, Failed }

async fn read_socket(stream: &mut futures_util::stream::SplitStream<Socket>,
    to_gateway: mpsc::Sender<Frame>, control: mpsc::Sender<Message>, timeouts: DoorTimeouts)
    -> ReadEnd {
    loop {
        let message = match tokio::time::timeout(timeouts.silence, stream.next()).await {
            Ok(Some(Ok(message))) => message,
            _ => return ReadEnd::Failed,
        };
        let frame = match message {
            Message::Text(text) => Some(Frame::Text(text.to_string())),
            Message::Binary(bytes) => Some(Frame::Binary(bytes)),
            Message::Ping(bytes) => {
                if !matches!(tokio::time::timeout(timeouts.slow,
                    control.send(Message::Pong(bytes))).await, Ok(Ok(()))) {
                    return ReadEnd::Failed;
                }
                None
            }
            Message::Pong(_) => None,
            Message::Close(_) => return ReadEnd::Closed,
            _ => return ReadEnd::Failed,
        };
        if let Some(frame) = frame {
            if !matches!(tokio::time::timeout(timeouts.slow, to_gateway.send(frame)).await,
                Ok(Ok(()))) { return ReadEnd::Failed; }
        }
    }
}

async fn write_socket(sink: &mut futures_util::stream::SplitSink<Socket, Message>,
    mut from_gateway: mpsc::Receiver<Frame>, mut control: mpsc::Receiver<Message>,
    timeouts: DoorTimeouts) {
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + timeouts.ping,
        timeouts.ping);
    loop {
        let message = tokio::select! {
            biased;
            Some(message) = control.recv() => message,
            _ = ping.tick() => Message::Ping(Bytes::new()),
            value = from_gateway.recv() => match value {
                Some(Frame::Text(text)) if text.len() <= 1024 * 1024 => Message::Text(text.into()),
                Some(Frame::Binary(bytes)) if bytes.len() <= 1024 * 1024 => Message::Binary(bytes),
                _ => return,
            },
        };
        if !matches!(tokio::time::timeout(timeouts.slow, sink.send(message)).await, Ok(Ok(()))) {
            return;
        }
    }
}

async fn wait_revoked(closed: &mut watch::Receiver<bool>) {
    loop {
        if *closed.borrow_and_update() { return; }
        if closed.changed().await.is_err() {
            if *closed.borrow() { return; }
            std::future::pending::<()>().await;
        }
    }
}

async fn socket_loop(socket: Socket, mut channel: Channel, mut stop: watch::Receiver<bool>,
    mut replaced: watch::Receiver<bool>, timeouts: DoorTimeouts) {
    let (mut sink, mut stream) = socket.split();
    let (control, controls) = mpsc::channel(8);
    let reason = tokio::select! {
        biased;
        _ = super::wait_for_stop(&mut stop) => Some(1001),
        _ = super::wait_for_stop(&mut replaced) => Some(4000),
        _ = wait_revoked(&mut channel.closed) => Some(4001),
        result = read_socket(&mut stream, channel.to_gateway, control, timeouts) => match result {
            ReadEnd::Closed => None,
            ReadEnd::Failed => Some(1001),
        },
        _ = write_socket(&mut sink, channel.from_gateway, controls, timeouts) => Some(1001),
    };
    let reason = if reason == Some(1001) && *channel.closed.borrow() {
        Some(4001)
    } else { reason };
    let limit = timeouts.stop.min(Duration::from_millis(500));
    if let Some(reason) = reason {
        let close = Message::Close(Some(CloseFrame {
            code: CloseCode::from(reason), reason: "".into(),
        }));
        let _ = tokio::time::timeout(limit, sink.send(close)).await;
    } else {
        // Tungstenite queues the reply when the peer's close frame is read.
        let _ = tokio::time::timeout(limit, async {
            let _ = sink.flush().await;
            if let Ok(mut socket) = sink.reunite(stream) {
                let _ = socket.get_mut().shutdown().await;
            }
        }).await;
    }
}

fn file_type(mime: &str) -> &'static str {
    match mime {
        "image/png" => "image/png", "image/jpeg" => "image/jpeg", "image/gif" => "image/gif",
        "image/webp" => "image/webp", "audio/ogg" => "audio/ogg", "audio/mpeg" => "audio/mpeg",
        "audio/wav" => "audio/wav", "audio/webm" => "audio/webm", "audio/mp4" => "audio/mp4",
        "application/pdf" => "application/pdf", "text/plain" => "text/plain",
        _ => "application/octet-stream",
    }
}

fn file_name(name: &str) -> String {
    let clean: String = name.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        .take(120).collect();
    let clean = clean.trim_start_matches(['.', ' ']);
    let clean = if clean.is_empty() { "download" } else { clean };
    let mut encoded = String::new();
    for byte in clean.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(&mut encoded, "%{byte:02X}").unwrap();
        }
    }
    encoded
}

fn file_stream(file: FileBody, permit: OwnedSemaphorePermit, idle: Duration) -> super::PwaBody {
    type Chunk = (Result<hyper::body::Frame<Bytes>, io::Error>,
        Option<tokio::sync::oneshot::Sender<()>>);
    let (tx, rx) = mpsc::channel::<Chunk>(1);
    let permit = Arc::new(std::sync::Mutex::new(Some(permit)));
    let producer_permit = permit.clone();
    let timed_out = Arc::new(AtomicBool::new(false));
    let producer_timeout = timed_out.clone();
    tokio::spawn(async move {
        let mut reader = file.reader;
        let mut remaining = file.length;
        while remaining != 0 {
            let mut chunk = vec![0u8; remaining.min(64 * 1024) as usize];
            let read = tokio::select! {
                _ = tx.closed() => return,
                read = tokio::time::timeout(idle, reader.read(&mut chunk)) => read,
            };
            let count = match read {
                Ok(Ok(0)) => {
                    let _ = tx.try_send((Err(io::Error::new(io::ErrorKind::UnexpectedEof,
                        "short file")), None));
                    return;
                }
                Ok(Ok(count)) => count,
                Ok(Err(error)) => { let _ = tx.try_send((Err(error), None)); return; }
                Err(_) => {
                    producer_permit.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let _ = tx.try_send((Err(io::Error::new(io::ErrorKind::TimedOut,
                        "file read timed out")), None));
                    return;
                }
            };
            chunk.truncate(count);
            remaining -= count as u64;
            let frame = Ok(hyper::body::Frame::data(Bytes::from(chunk)));
            let (ack, received) = tokio::sync::oneshot::channel();
            if !matches!(tokio::time::timeout(idle, tx.send((frame, Some(ack)))).await,
                Ok(Ok(()))) || !matches!(tokio::time::timeout(idle, received).await, Ok(Ok(()))) {
                producer_timeout.store(true, Ordering::Release);
                producer_permit.lock().unwrap_or_else(|e| e.into_inner()).take();
                return;
            }
        }
    });
    let stream = futures_util::stream::unfold((rx, permit, timed_out),
        |(mut rx, permit, timed_out)| async move {
            rx.recv().await.map(|(frame, ack)| {
                let frame = if timed_out.load(Ordering::Acquire) {
                    Err(io::Error::new(io::ErrorKind::TimedOut, "file write timed out"))
                } else { frame };
                if let Some(ack) = ack { let _ = ack.send(()); }
                (frame, (rx, permit, timed_out))
            })
        });
    StreamBody::new(stream).boxed_unsync()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair { code: String, name: String }

pub(super) async fn route(mut request: Request<Incoming>, host: &str,
    backend: Option<Arc<dyn Backend>>, hub: Arc<Hub>, stop: watch::Receiver<bool>,
    permits: Permits) -> Response<super::PwaBody> {
    if !super::valid_host(&request, host) {
        return json(StatusCode::MISDIRECTED_REQUEST, "{}", host);
    }
    let Some(backend) = backend else { return json(StatusCode::NOT_FOUND, "{}", host) };
    let path = request.uri().path();
    match (request.method(), path) {
        (&Method::POST, "/api/pair") => {
            if !origin(&request, host) { return json(StatusCode::FORBIDDEN, "{}", host); }
            if cookie(&request).is_err() { return json(StatusCode::BAD_REQUEST, "{}", host); }
            let mut types = request.headers().get_all(header::CONTENT_TYPE).iter();
            let kind = types.next().and_then(|v| v.to_str().ok()).unwrap_or("");
            if !kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json")
                || types.next().is_some() {
                return json(StatusCode::BAD_REQUEST, "{}", host);
            }
            let body = tokio::time::timeout(hub.timeouts.body,
                Limited::new(request.into_body(), 1024).collect()).await;
            let bytes = match body {
                Ok(Ok(body)) => body.to_bytes(),
                Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
                    return json(StatusCode::PAYLOAD_TOO_LARGE, "{}", host);
                }
                Ok(Err(_)) => return json(StatusCode::BAD_REQUEST, "{}", host),
                Err(_) => return json(StatusCode::REQUEST_TIMEOUT, "{}", host),
            };
            let Ok(pair) = serde_json::from_slice::<Pair>(&bytes) else {
                return json(StatusCode::BAD_REQUEST, "{}", host);
            };
            if pair.name.is_empty() || pair.name.chars().count() > 40
                || pair.name.chars().any(char::is_control) {
                return json(StatusCode::BAD_REQUEST, "{}", host);
            }
            let Ok(_permit) = hub.pairing.try_acquire() else {
                return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
            };
            match tokio::time::timeout(hub.timeouts.pair, backend.pair(&pair.code, &pair.name)).await {
                Ok(Ok(token)) => {
                    let mut result = json(StatusCode::OK, "{}", host);
                    if set_cookie(&mut result, &token).is_err() {
                        eprintln!("pwa: pairing failed");
                        return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
                    }
                    eprintln!("pwa: pairing succeeded");
                    result
                }
                Err(_) => {
                    eprintln!("pwa: backend pair timed out");
                    json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host)
                }
                Ok(Err(refusal)) => {
                    eprintln!("pwa: pairing refused");
                    let (status, body) = match refusal {
                        PairRefusal::WrongCode => (StatusCode::FORBIDDEN, "{\"error\":\"wrong_code\"}"),
                        PairRefusal::Expired => (StatusCode::FORBIDDEN, "{\"error\":\"expired\"}"),
                        PairRefusal::NoCode => (StatusCode::FORBIDDEN, "{\"error\":\"no_code\"}"),
                        PairRefusal::TooMany => (StatusCode::FORBIDDEN, "{\"error\":\"too_many\"}"),
                        PairRefusal::Busy => (StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}"),
                    };
                    json(status, body, host)
                }
            }
        }
        (&Method::GET, "/api/session") => {
            let token = match cookie(&request) {
                Ok(token) => token,
                Err(()) => return json(StatusCode::BAD_REQUEST, "{}", host),
            };
            let session = match token {
                Some(token) => match resolve(backend.as_ref(), token, hub.timeouts).await {
                    Ok(session) => session,
                    Err(()) => return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host),
                },
                None => None,
            };
            let mut result = json(StatusCode::OK,
                if session.is_some() { "{\"paired\":true}" } else { "{\"paired\":false}" }, host);
            if session.is_some_and(|session| session.renewed) {
                if let Some(token) = token { let _ = set_cookie(&mut result, token); }
            }
            result
        }
        (&Method::POST, "/api/leave") => {
            if !origin(&request, host) { return json(StatusCode::FORBIDDEN, "{}", host); }
            let token = match cookie(&request) {
                Ok(Some(token)) => token,
                Ok(None) => return json(StatusCode::UNAUTHORIZED, "{}", host),
                Err(()) => return json(StatusCode::BAD_REQUEST, "{}", host),
            };
            let session = match resolve(backend.as_ref(), token, hub.timeouts).await {
                Ok(Some(session)) => session,
                Ok(None) => return json(StatusCode::UNAUTHORIZED, "{}", host),
                Err(()) => return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host),
            };
            if !matches!(tokio::time::timeout(hub.timeouts.backend,
                backend.leave(&session.node_id)).await, Ok(Ok(()))) {
                return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
            }
            let mut result = json(StatusCode::OK, "{}", host);
            result.headers_mut().insert(header::SET_COOKIE, header::HeaderValue::from_static(CLEAR));
            result
        }
        (&Method::GET, path) if path.starts_with("/api/file/") => {
            let id = &path["/api/file/".len()..];
            if id.is_empty() || id.len() > 64 || !id.bytes().all(|c|
                c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')) {
                return json(StatusCode::NOT_FOUND, "{}", host);
            }
            let token = match cookie(&request) {
                Ok(Some(token)) => token,
                Ok(None) => return json(StatusCode::UNAUTHORIZED, "{}", host),
                Err(()) => return json(StatusCode::BAD_REQUEST, "{}", host),
            };
            let session = match resolve(backend.as_ref(), token, hub.timeouts).await {
                Ok(Some(session)) => session,
                Ok(None) => return json(StatusCode::NOT_FOUND, "{}", host),
                Err(()) => return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host),
            };
            let Some(permit) = hub.file_permit(&session.node_id).await else {
                let mut busy = json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
                busy.headers_mut().insert(header::RETRY_AFTER,
                    header::HeaderValue::from_static("1"));
                return busy;
            };
            let file = match tokio::time::timeout(hub.timeouts.backend,
                backend.file(&session.node_id, id)).await {
                Ok(Some(file)) => file,
                Ok(None) => return json(StatusCode::NOT_FOUND, "{}", host),
                Err(_) => {
                    let mut busy = json(StatusCode::SERVICE_UNAVAILABLE,
                        "{\"error\":\"busy\"}", host);
                    busy.headers_mut().insert(header::RETRY_AFTER,
                        header::HeaderValue::from_static("1"));
                    return busy;
                }
            };
            let mime = file_type(&file.mime);
            let force_download = request.uri().query().is_some_and(|query|
                query.split('&').any(|item| item == "download=1"));
            let disposition = if !force_download && (mime.starts_with("image/")
                || matches!(mime, "application/pdf" | "text/plain")) {
                "inline"
            } else { "attachment" };
            let name = file_name(&file.name);
            let length = file.length;
            let content_type = if mime == "text/plain" {
                "text/plain; charset=utf-8"
            } else { mime };
            let mut result = super::response(StatusCode::OK, Bytes::new(), content_type, host);
            result.headers_mut().insert(header::CONTENT_SECURITY_POLICY,
                header::HeaderValue::from_static(super::file_policy()));
            if result.headers().contains_key("x-frame-options") {
                result.headers_mut().insert("x-frame-options",
                    header::HeaderValue::from_static("SAMEORIGIN"));
            }
            result.headers_mut().insert(header::CONTENT_LENGTH, length.to_string().parse().unwrap());
            result.headers_mut().insert(header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, max-age=3600"));
            result.headers_mut().insert(header::CONTENT_DISPOSITION,
                format!("{disposition}; filename*=UTF-8''{name}").parse().unwrap());
            *result.body_mut() = file_stream(file, permit, hub.timeouts.file_idle);
            result
        }
        (_, path) if path.starts_with("/api/file/") => {
            json(StatusCode::METHOD_NOT_ALLOWED, "{}", host)
        }
        (&Method::GET, "/api/socket") => {
            if !origin(&request, host) { return json(StatusCode::FORBIDDEN, "{}", host); }
            let mut lengths = request.headers().get_all(header::CONTENT_LENGTH).iter();
            if request.headers().contains_key(header::TRANSFER_ENCODING)
                || lengths.next().is_some_and(|value| value.as_bytes() != b"0")
                || lengths.next().is_some() {
                return json(StatusCode::BAD_REQUEST, "{}", host);
            }
            let token = match cookie(&request) {
                Ok(Some(token)) => token,
                Ok(None) => return json(StatusCode::UNAUTHORIZED, "{}", host),
                Err(()) => return json(StatusCode::BAD_REQUEST, "{}", host),
            };
            let session = match resolve(backend.as_ref(), token, hub.timeouts).await {
                Ok(Some(session)) => session,
                Ok(None) => return json(StatusCode::UNAUTHORIZED, "{}", host),
                Err(()) => return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host),
            };
            let contains = |header_name| request.headers().get_all(header_name).iter()
                .filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(','))
                .any(|v| v.trim().eq_ignore_ascii_case("upgrade"));
            let upgrade = request.headers().get(header::UPGRADE).and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
            let version = request.headers().get("sec-websocket-version")
                .and_then(|v| v.to_str().ok()) == Some("13");
            let protocol = request.headers().get_all("sec-websocket-protocol").iter()
                .filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(','))
                .any(|v| v.trim() == "nova.pwa.1");
            let key = request.headers().get("sec-websocket-key").and_then(|v| v.to_str().ok())
                .filter(|value| STANDARD.decode(value).is_ok_and(|bytes| bytes.len() == 16));
            if !contains(header::CONNECTION) || !upgrade || !version || !protocol || key.is_none() {
                return json(StatusCode::BAD_REQUEST, "{}", host);
            }
            let accept = derive_accept_key(key.unwrap().as_bytes());
            let channel = match tokio::time::timeout(hub.timeouts.backend,
                backend.open(&session.node_id)).await {
                Ok(Ok(channel)) => channel,
                _ => {
                    hub.log_open_failure();
                    return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
                }
            };
            let upgrade = hyper::upgrade::on(&mut request);
            let id = hub.next.fetch_add(1, Ordering::Relaxed);
            let (sender, replaced) = watch::channel(false);
            if let Some((_, previous)) = hub.current.lock().await
                .insert(session.node_id.clone(), (id, sender)) {
                previous.send_replace(true);
            }
            let worker_hub = hub.clone();
            let node = session.node_id;
            let mut tasks = hub.tasks.lock().await;
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
                let _permits = permits;
                if let Ok(stream) = upgrade.await {
                    let config = WebSocketConfig::default().max_message_size(Some(1024 * 1024))
                        .max_frame_size(Some(1024 * 1024));
                    let socket = WebSocketStream::from_raw_socket(
                        hyper_util::rt::TokioIo::new(stream), Role::Server, Some(config)).await;
                    socket_loop(socket, channel, stop, replaced, worker_hub.timeouts).await;
                }
                let mut current = worker_hub.current.lock().await;
                if current.get(&node).is_some_and(|(active, _)| *active == id) {
                    current.remove(&node);
                }
            });
            let mut result = super::response(StatusCode::SWITCHING_PROTOCOLS, Bytes::new(),
                "application/json", host);
            result.headers_mut().insert(header::UPGRADE, header::HeaderValue::from_static("websocket"));
            result.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("Upgrade"));
            result.headers_mut().insert("sec-websocket-accept", accept.parse().unwrap());
            result.headers_mut().insert("sec-websocket-protocol",
                header::HeaderValue::from_static("nova.pwa.1"));
            result
        }
        (_, "/api/pair" | "/api/session" | "/api/leave" | "/api/socket") => {
            json(StatusCode::METHOD_NOT_ALLOWED, "{}", host)
        }
        _ => json(StatusCode::NOT_FOUND, "{}", host),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stalled_file_consumer_releases_slot_and_does_not_receive_queued_data() {
        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().acquire_owned().await.unwrap();
        let file = FileBody { name: "test".into(), mime: "text/plain".into(), length: 7,
            reader: Box::new(&b"example"[..]) };
        let mut body = file_stream(file, permit, Duration::from_millis(50));
        tokio::time::timeout(Duration::from_secs(2), async {
            while slots.available_permits() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        assert!(body.frame().await.unwrap().is_err());
    }

    #[test]
    fn open_failures_are_logged_at_most_once_a_minute() {
        let hub = Hub::new(DoorTimeouts::default());
        hub.log_open_failure();
        let first = *hub.open_log.lock().unwrap();
        hub.log_open_failure();
        assert_eq!(*hub.open_log.lock().unwrap(), first);
        *hub.open_log.lock().unwrap() = Some(std::time::Instant::now() - Duration::from_secs(60));
        hub.log_open_failure();
        assert!(hub.open_log.lock().unwrap().unwrap().elapsed() < Duration::from_secs(1));
    }
}
