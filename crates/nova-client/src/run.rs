//! Bound client connection lifecycle.
use crate::Handler;
use nova_link::{Dialer, Event, LinkError};
use nova_pair::BoundCredentials;
use nova_proto::{Hello, Message, PROTOCOL_MINOR, PROTOCOL_VERSION};
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

/// Serve a verified credential snapshot until shutdown or a final refusal.
pub async fn serve(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let addr = credentials.core_addrs.first().ok_or("no core address")?;
    let (host, _) = addr.rsplit_once(':').ok_or("invalid core address")?;
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let chain = credentials
        .client_cert_chain
        .into_iter()
        .map(rustls::pki_types::CertificateDer::from)
        .collect();
    let tls = nova_pki::client_config(&credentials.ca_cert_der, chain, &credentials.key)
        .map_err(|e| e.to_string())?;
    let dialer = Dialer::new(addr, name, Arc::new(tls), config);
    let hello = Hello {
        node_id: credentials.node_id.clone(),
        client_version: env!("CARGO_PKG_VERSION").into(),
        protocol_version: PROTOCOL_VERSION,
        protocol_minor: PROTOCOL_MINOR,
        os: std::env::consts::OS.into(),
        child_nodes: vec![],
        app: Some("client".into()),
        capabilities: None,
    };
    let (tx, mut rx) = mpsc::channel(64);
    let handler = Handler::new(&credentials.node_id, tx);
    let mut pending = None;
    tokio::pin!(shutdown);
    loop {
        let mut session = tokio::select! {
            _ = &mut shutdown => return Ok(()),
            result = dialer.connect(&hello, None) => match result {
                Ok((s, _)) => s,
                Err(LinkError::Refused(e)) => return Err(format!("core refused client certificate: {e}; re-issue or re-pair")),
                Err(e) => return Err(e.to_string()),
            }
        };
        let inventory = tokio::select! {
            _ = &mut shutdown => return Ok(()),
            report = handler.inventory_report() => report.map_err(|e| e.to_string())?,
        };
        if session.send(&inventory).await.is_err() {
            continue;
        }
        let interval = session
            .heartbeat_interval()
            .unwrap_or(Duration::from_secs(15));
        let mut heartbeat =
            tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        loop {
            if let Some(message) = pending.take() {
                if session.send(&message).await.is_err() {
                    pending = Some(message);
                    break;
                }
            }
            tokio::select! {
                _ = &mut shutdown => return Ok(()),
                _ = heartbeat.tick() => {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    if session.send_heartbeat(ts).await.is_err() { break; }
                },
                message = rx.recv() => { pending = message; },
                event = session.next() => match event {
                    Ok(Event::Message(envelope)) => {
                        if !matches!(envelope.message, Message::Heartbeat(_)) {
                            let handler = handler.clone();
                            tokio::spawn(async move { handler.handle(envelope).await; });
                        }
                    },
                    Ok(Event::Offline) | Err(_) => break,
                    Ok(_) => {},
                }
            }
        }
    }
}
