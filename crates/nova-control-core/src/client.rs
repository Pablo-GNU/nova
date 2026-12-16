use nova_link::{Backoff, Dialer, Event};
use nova_pair::{App, PairingClient};
use nova_proto::{
    Capabilities, ControlAttentionList, ControlAttentionResolve, Envelope, ErrorCode, Hello,
    Message, PROTOCOL_MINOR, PROTOCOL_VERSION,
};
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

pub use nova_proto::{
    ControlAttentionChanged as AttentionChanged, ControlAttentionListResult as AttentionList,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connected,
    Connecting,
    Offline { reason: String },
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ClientError {
    #[error("offline")]
    Offline,
    #[error("request timed out")]
    Timeout,
    #[error("core error {code:?}: {message}")]
    Core { code: ErrorCode, message: String },
    #[error("protocol: {0}")]
    Protocol(String),
}

type Reply = oneshot::Sender<Result<Message, ClientError>>;
struct Request {
    message: Message,
    reply: Reply,
}

/// Owns the request channel to a single background link task.
pub struct ControlClient {
    requests: mpsc::Sender<Request>,
    state: watch::Receiver<ConnState>,
    attention: broadcast::Sender<AttentionChanged>,
}

impl ControlClient {
    /// Load the paired identity and start dialing in the background.
    pub async fn connect(dir: &Path) -> Result<Self, ClientError> {
        // Do not create an identity as a side effect of connect.
        if !matches!(
            crate::status(dir).map_err(|e| ClientError::Protocol(e.to_string()))?,
            crate::Status::Paired { .. }
        ) {
            return Err(ClientError::Offline);
        }
        let identity = PairingClient::open(dir, App::Control, crate::info("nova-control"))
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let creds = identity
            .bound_credentials()
            .map_err(|e| ClientError::Protocol(e.to_string()))?
            .ok_or(ClientError::Offline)?;
        let tls = nova_pki::client_config(
            &creds.ca_cert_der,
            creds
                .client_cert_chain
                .into_iter()
                .map(Into::into)
                .collect(),
            &creds.key,
        )
        .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let tls = Arc::new(tls);
        let dialers: Vec<_> = creds
            .core_addrs
            .iter()
            .filter_map(|addr| {
                let (host, port) = addr.rsplit_once(':')?;
                if host.is_empty() || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
                    return None;
                }
                Some(Dialer::new(
                    addr,
                    host,
                    tls.clone(),
                    nova_link::Config::new(&creds.node_id),
                ))
            })
            .collect();
        if dialers.is_empty() {
            return Err(ClientError::Protocol("no valid core address".into()));
        }
        let hello = Hello {
            node_id: creds.node_id,
            client_version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
            protocol_minor: PROTOCOL_MINOR,
            os: std::env::consts::OS.into(),
            child_nodes: vec![],
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                text_in: true,
                text_out: true,
                screen: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (requests, rx) = mpsc::channel(64);
        let (state_tx, state) = watch::channel(ConnState::Connecting);
        let (attention, _) = broadcast::channel(64);
        tokio::spawn(run(
            identity,
            dialers,
            hello,
            rx,
            state_tx,
            attention.clone(),
        ));
        Ok(Self {
            requests,
            state,
            attention,
        })
    }
    pub fn connection_state(&self) -> watch::Receiver<ConnState> {
        self.state.clone()
    }
    pub fn subscribe_attention(&self) -> broadcast::Receiver<AttentionChanged> {
        self.attention.subscribe()
    }
    async fn request(&self, message: Message) -> Result<Message, ClientError> {
        if !matches!(*self.state.borrow(), ConnState::Connected) {
            return Err(ClientError::Offline);
        }
        let (tx, rx) = oneshot::channel();
        tokio::time::timeout(Duration::from_secs(75), async {
            self.requests
                .send(Request { message, reply: tx })
                .await
                .map_err(|_| ClientError::Offline)?;
            rx.await.map_err(|_| ClientError::Offline)?
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }
    pub async fn attention_list(&self, all: bool) -> Result<AttentionList, ClientError> {
        match self
            .request(Message::ControlAttentionList(ControlAttentionList {
                all: Some(all),
            }))
            .await?
        {
            Message::ControlAttentionListResult(list) => Ok(list),
            _ => Err(ClientError::Protocol(
                "unexpected attention list reply".into(),
            )),
        }
    }
    pub async fn attention_resolve(
        &self,
        id: i64,
        note: Option<String>,
        dismiss: bool,
    ) -> Result<(), ClientError> {
        match self
            .request(Message::ControlAttentionResolve(ControlAttentionResolve {
                attention_id: id,
                note,
                dismiss: Some(dismiss),
            }))
            .await?
        {
            Message::ControlAttentionResolveResult(result) if result.ok => Ok(()),
            _ => Err(ClientError::Protocol(
                "unexpected attention resolve reply".into(),
            )),
        }
    }
}

fn next_id() -> Result<String, ClientError> {
    let mut random = [0u8; 10];
    aws_lc_rs::rand::fill(&mut random)
        .map_err(|_| ClientError::Protocol("randomness unavailable".into()))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut n =
        (u128::from(ms) << 80) | random.iter().fold(0u128, |v, b| (v << 8) | u128::from(*b));
    let mut id = [b'0'; 26];
    for c in id.iter_mut().rev() {
        *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(n & 31) as usize];
        n >>= 5;
    }
    Ok(String::from_utf8_lossy(&id).into_owned())
}

async fn run(
    _identity: PairingClient,
    dialers: Vec<Dialer>,
    hello: Hello,
    mut rx: mpsc::Receiver<Request>,
    state: watch::Sender<ConnState>,
    attention: broadcast::Sender<AttentionChanged>,
) {
    let mut attempt = 0u32;
    loop {
        if rx.is_closed() {
            return;
        }
        state.send_replace(ConnState::Connecting);
        let mut connected = None;
        let mut reason = String::new();
        for dialer in &dialers {
            let result = dialer.connect(&hello, Some(1)).await;
            match result {
                Ok((session, ack)) if ack.accepted_minor >= 5 => {
                    connected = Some(session);
                    break;
                }
                Ok(_) => reason = "core does not support control v1".into(),
                Err(e) => reason = e.to_string(),
            }
        }
        if let Some(mut session) = connected {
            attempt = 0;
            let mut pending: HashMap<String, Reply> = HashMap::new();
            let sync_id = match next_id() {
                Ok(id) => id,
                Err(_) => return,
            };
            let sync = Envelope::new(
                &sync_id,
                &hello.node_id,
                None,
                Message::ControlAttentionList(ControlAttentionList { all: Some(false) }),
            );
            if session.send(&sync).await.is_ok() {
                state.send_replace(ConnState::Connected);
                let interval = session
                    .heartbeat_interval()
                    .unwrap_or(Duration::from_secs(15));
                let mut heartbeat =
                    tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
                loop {
                    tokio::select! {
                        req = rx.recv() => match req {
                            None => return,
                            Some(req) if req.reply.is_closed() => {},
                            Some(req) => {
                                let id = match next_id() { Ok(id) => id, Err(e) => { let _ = req.reply.send(Err(e)); continue; } };
                                let env = Envelope::new(&id, &hello.node_id, None, req.message);
                                pending.insert(id, req.reply);
                                if session.send(&env).await.is_err() { break; }
                            }
                        },
                        _ = heartbeat.tick() => {
                            pending.retain(|_, reply| !reply.is_closed());
                            let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                            if session.send_heartbeat(ts).await.is_err() { break; }
                        },
                        event = session.next() => match event {
                            Ok(Event::Message(env)) => {
                                if let Some(code) = env.refusal() { if let Some(reply) = env.r#ref.as_ref().and_then(|id| pending.remove(id)) { let _ = reply.send(Err(ClientError::Core { code, message: "invalid response".into() })); } continue; }
                                if let Message::ControlAttentionChanged(change) = &env.message { let _ = attention.send(change.clone()); continue; }
                                if env.r#ref.as_deref() == Some(sync_id.as_str()) {
                                    if let Message::ControlAttentionListResult(list) = env.message { let _ = attention.send(AttentionChanged { counts: list.counts, item: None }); }
                                    continue;
                                }
                                if let Some(reply) = env.r#ref.as_ref().and_then(|id| pending.remove(id)) {
                                    let result = match env.message { Message::Error(e) => Err(ClientError::Core { code: e.code, message: e.message }), other => Ok(other) };
                                    let _ = reply.send(result);
                                }
                            },
                            Ok(Event::Offline) | Err(_) => break,
                            _ => {}
                        }
                    }
                }
            }
            state.send_replace(ConnState::Offline {
                reason: "connection lost".into(),
            });
            for (_, reply) in pending {
                let _ = reply.send(Err(ClientError::Offline));
            }
            reason = "connection lost".into();
        }
        state.send_replace(ConnState::Offline { reason });
        while let Ok(req) = rx.try_recv() {
            let _ = req.reply.send(Err(ClientError::Offline));
        }
        let delay = Backoff::default().delay(attempt);
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(delay).await;
    }
}
