use std::{collections::HashMap, sync::{Arc, atomic::{AtomicU64, Ordering}}, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{future::BoxFuture, SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::{Bytes, Incoming}, header, Method, Request, Response, StatusCode};
use serde::Deserialize;
use tokio::{sync::{mpsc, watch, Mutex, OwnedSemaphorePermit, Semaphore}, task::JoinSet};
use tokio_tungstenite::{tungstenite::{handshake::derive_accept_key,
    protocol::{frame::coding::CloseCode, CloseFrame, Message, Role, WebSocketConfig}},
    WebSocketStream};

pub trait Backend: Send + Sync + 'static {
    fn pair<'a>(&'a self, code: &'a str, name: &'a str)
        -> BoxFuture<'a, Result<String, PairRefusal>>;
    fn resolve<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Option<Session>>;
    fn open<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, Result<Channel, ()>>;
    fn leave<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, ()>;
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
    pub(super) stop: Duration,
}
impl Default for DoorTimeouts {
    fn default() -> Self {
        Self { ping: Duration::from_secs(20), silence: Duration::from_secs(60),
            slow: Duration::from_secs(10), body: Duration::from_secs(10),
            stop: Duration::from_millis(1900) }
    }
}
impl DoorTimeouts {
    #[doc(hidden)]
    pub fn for_tests() -> Self {
        Self { ping: Duration::from_millis(50), silence: Duration::from_millis(250),
            slow: Duration::from_millis(200), body: Duration::from_millis(200),
            stop: Duration::from_millis(1500) }
    }
    #[doc(hidden)]
    pub fn with_silence_for_tests(mut self, silence: Duration) -> Self {
        self.silence = silence;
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
    timeouts: DoorTimeouts,
}
impl Hub {
    pub(super) fn new(timeouts: DoorTimeouts) -> Self {
        Self { current: Mutex::new(HashMap::new()), next: AtomicU64::new(0),
            tasks: Mutex::new(JoinSet::new()), pairing: Semaphore::new(1), timeouts }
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

fn json(status: StatusCode, body: &'static str, host: &str) -> Response<Full<Bytes>> {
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

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn set_cookie(response: &mut Response<Full<Bytes>>, token: &str) -> Result<(), ()> {
    if !valid_token(token) { return Err(()); }
    let value = format!("{COOKIE}={token}{ATTRS}").parse().map_err(|_| ())?;
    response.headers_mut().insert(header::SET_COOKIE, value);
    Ok(())
}

async fn send(socket: &mut Socket, message: Message, stop: &mut watch::Receiver<bool>,
    replaced: &mut watch::Receiver<bool>, closed: &mut watch::Receiver<bool>,
    timeouts: DoorTimeouts) -> Option<u16> {
    tokio::select! {
        biased;
        _ = super::wait_for_stop(stop) => Some(1001),
        _ = super::wait_for_stop(replaced) => Some(4000),
        _ = super::wait_for_stop(closed) => Some(4001),
        result = tokio::time::timeout(timeouts.slow, socket.send(message)) => {
            if matches!(result, Ok(Ok(()))) { None } else { Some(1001) }
        }
    }
}

async fn socket_loop(mut socket: Socket, mut channel: Channel, mut stop: watch::Receiver<bool>,
    mut replaced: watch::Receiver<bool>, timeouts: DoorTimeouts) {
    let mut deadline = tokio::time::Instant::now() + timeouts.silence;
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + timeouts.ping,
        timeouts.ping);
    let reason = loop {
        let outgoing = tokio::select! {
            biased;
            _ = super::wait_for_stop(&mut stop) => break 1001,
            _ = super::wait_for_stop(&mut replaced) => break 4000,
            _ = super::wait_for_stop(&mut channel.closed) => break 4001,
            _ = tokio::time::sleep_until(deadline) => break 1001,
            _ = ping.tick() => Some(Message::Ping(Bytes::new())),
            value = channel.from_gateway.recv() => match value {
                Some(Frame::Text(text)) if text.len() <= 1024 * 1024 => Some(Message::Text(text.into())),
                Some(Frame::Binary(bytes)) if bytes.len() <= 1024 * 1024 => Some(Message::Binary(bytes)),
                _ => break 1001,
            },
            value = socket.next() => {
                deadline = tokio::time::Instant::now() + timeouts.silence;
                let frame = match value {
                    Some(Ok(Message::Text(text))) => Some(Frame::Text(text.to_string())),
                    Some(Ok(Message::Binary(bytes))) => Some(Frame::Binary(bytes)),
                    Some(Ok(Message::Ping(bytes))) => {
                        if let Some(reason) = send(&mut socket, Message::Pong(bytes), &mut stop,
                            &mut replaced, &mut channel.closed, timeouts).await { break reason; }
                        None
                    }
                    Some(Ok(Message::Pong(_))) => None,
                    _ => break 1001,
                };
                if let Some(frame) = frame {
                    let result = tokio::select! {
                        biased;
                        _ = super::wait_for_stop(&mut stop) => break 1001,
                        _ = super::wait_for_stop(&mut replaced) => break 4000,
                        _ = super::wait_for_stop(&mut channel.closed) => break 4001,
                        result = tokio::time::timeout(timeouts.slow,
                            channel.to_gateway.send(frame)) => result,
                    };
                    if !matches!(result, Ok(Ok(()))) { break 1001; }
                }
                None
            }
        };
        if let Some(message) = outgoing {
            if let Some(reason) = send(&mut socket, message, &mut stop, &mut replaced,
                &mut channel.closed, timeouts).await { break reason; }
        }
    };
    let close = Message::Close(Some(CloseFrame { code: CloseCode::from(reason), reason: "".into() }));
    let _ = tokio::time::timeout(timeouts.stop.min(Duration::from_millis(500)),
        socket.send(close)).await;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair { code: String, name: String }

pub(super) async fn route(mut request: Request<Incoming>, host: &str,
    backend: Option<Arc<dyn Backend>>, hub: Arc<Hub>, stop: watch::Receiver<bool>,
    permits: Permits) -> Response<Full<Bytes>> {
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
                Ok(Err(_)) => return json(StatusCode::PAYLOAD_TOO_LARGE, "{}", host),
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
            match backend.pair(&pair.code, &pair.name).await {
                Ok(token) => {
                    let mut result = json(StatusCode::OK, "{}", host);
                    if set_cookie(&mut result, &token).is_err() {
                        eprintln!("pwa: pairing failed");
                        return json(StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}", host);
                    }
                    eprintln!("pwa: pairing succeeded");
                    result
                }
                Err(refusal) => {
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
            let session = match token { Some(token) => backend.resolve(token).await, None => None };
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
            let Some(session) = backend.resolve(token).await else {
                return json(StatusCode::UNAUTHORIZED, "{}", host);
            };
            backend.leave(&session.node_id).await;
            let mut result = json(StatusCode::OK, "{}", host);
            result.headers_mut().insert(header::SET_COOKIE, header::HeaderValue::from_static(CLEAR));
            result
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
            let Some(session) = backend.resolve(token).await else {
                return json(StatusCode::UNAUTHORIZED, "{}", host);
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
            let Ok(channel) = backend.open(&session.node_id).await else {
                return json(StatusCode::SERVICE_UNAVAILABLE, "{}", host);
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
