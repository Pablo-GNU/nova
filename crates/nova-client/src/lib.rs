#![forbid(unsafe_code)]
//! Node-side filesystem handling for decoded nova envelopes.
pub mod attention;
pub mod child;
mod exec;
mod fs;
pub mod gss;
pub mod inventory;
pub mod oem;
pub mod run;
mod sessions;
mod signal;
pub mod stdio;

use exec::Running;
use fs::Transfers;
use nova_proto::{Envelope, ErrorCode, ErrorPayload, Message, NodeLimits};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::mpsc;

const CHUNK: usize = 256 * 1024;
const READ_CAP: u64 = 16 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct Handler {
    outbound: mpsc::Sender<Envelope>,
    running: Running,
    node: String,
    transfers: Transfers,
    idle: Duration,
    limits: NodeLimits,
}
impl Handler {
    pub fn new(node: &str, outbound: mpsc::Sender<Envelope>) -> Self {
        Self::with_idle_timeout(node, IDLE, outbound)
    }
    /// Configure transfer expiry; Tokio's clock can be controlled in tests.
    pub fn with_idle_timeout(node: &str, idle: Duration, outbound: mpsc::Sender<Envelope>) -> Self {
        Self {
            outbound,
            running: Arc::new(Mutex::new(HashMap::new())),
            node: node.into(),
            transfers: Arc::new(Mutex::new(HashMap::new())),
            idle,
            limits: NodeLimits {
                default_timeout_secs: 60,
                max_timeout_secs: 3600,
                default_max_output_bytes: 1048576,
                max_output_bytes: 16777216,
            },
        }
    }
    /// Construct a handler with an explicit local exec policy.
    pub fn with_limits(node: &str, limits: NodeLimits, outbound: mpsc::Sender<Envelope>) -> Self {
        let mut handler = Self::new(node, outbound);
        handler.limits = limits;
        handler
    }
    /// Accept only envelopes decoded by nova-proto or delivered by nova-link.
    pub async fn handle(&self, envelope: Envelope) {
        let reference = envelope.id.clone();
        if let Some(code) = envelope.refusal() {
            let _ = self
                .outbound
                .send(self.error(&reference, code, "unsupported request"))
                .await;
            return;
        }
        if matches!(envelope.message, Message::Error(_)) {
            return;
        }
        if self.handle_exec(&reference, &envelope).await {
            return;
        }
        let result = if sessions::is_session(&envelope.message) {
            sessions::dispatch(envelope.message)
                .await
                .map(|message| vec![message])
        } else {
            self.dispatch(&reference, envelope.message).await
        };
        let messages = match result {
            Ok(messages) => messages
                .into_iter()
                .map(|message| self.reply(&reference, message))
                .collect(),
            Err((code, message)) => vec![self.error(&reference, code, &message)],
        };
        for message in messages {
            if self.outbound.send(message).await.is_err() {
                break;
            }
        }
    }

    /// Gather a fresh unsolicited inventory report without blocking the runtime.
    pub async fn inventory_report(&self) -> Result<Envelope, tokio::task::JoinError> {
        let report = tokio::task::spawn_blocking(inventory::gather).await?;
        let mut envelope = self.reply("", Message::InventoryReport(report));
        envelope.r#ref = None;
        Ok(envelope)
    }

    fn cancel_all(&self) {
        let running = self.running.lock().expect("running mutex poisoned");
        for handle in running.values() {
            if let Some(cancel) = &handle.cancel {
                let _ = cancel.send(());
            }
        }
    }

    fn reply(&self, reference: &str, message: Message) -> Envelope {
        let ms = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut random = [0; 10];
        // If the RNG fails, do not silently reuse response IDs.
        aws_lc_rs::rand::fill(&mut random).expect("OS randomness unavailable");
        let mut n =
            (u128::from(ms) << 80) | random.iter().fold(0u128, |v, b| (v << 8) | u128::from(*b));
        let mut id = [b'0'; 26];
        for c in id.iter_mut().rev() {
            *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(n & 31) as usize];
            n >>= 5;
        }
        Envelope::new(
            String::from_utf8_lossy(&id),
            &self.node,
            Some(reference.into()),
            message,
        )
    }
    fn error(&self, reference: &str, code: ErrorCode, message: &str) -> Envelope {
        self.reply(
            reference,
            Message::Error(ErrorPayload {
                code,
                message: message.into(),
                r#ref: Some(reference.into()),
            }),
        )
    }
}

fn io_error(e: io::Error) -> (ErrorCode, String) {
    let code = match e.kind() {
        io::ErrorKind::NotFound => ErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::Denied,
        io::ErrorKind::InvalidInput | io::ErrorKind::AlreadyExists => ErrorCode::Invalid,
        io::ErrorKind::TimedOut => ErrorCode::Timeout,
        _ => ErrorCode::Internal,
    };
    (code, e.to_string())
}
