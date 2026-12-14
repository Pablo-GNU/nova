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
    if credentials.core_addrs.is_empty() {
        return Err("no core address".into());
    }
    let chain = credentials
        .client_cert_chain
        .into_iter()
        .map(rustls::pki_types::CertificateDer::from)
        .collect();
    let tls = nova_pki::client_config(&credentials.ca_cert_der, chain, &credentials.key)
        .map_err(|e| e.to_string())?;
    let tls = Arc::new(tls);
    let dialers = credentials
        .core_addrs
        .iter()
        .map(|addr| {
            let (host, _) = addr.rsplit_once(':').ok_or("invalid core address")?;
            let name = host.trim_start_matches('[').trim_end_matches(']');
            Ok(Dialer::new(addr, name, tls.clone(), config.clone()))
        })
        .collect::<Result<Vec<_>, &str>>()?;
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
    let mut backoff = Duration::from_secs(1);
    loop {
        let mut session = loop {
            let mut connected = None;
            let mut not_enrolled = false;
            for dialer in &dialers {
                let result = tokio::select! {
                    _ = &mut shutdown => return Ok(()),
                    result = dialer.connect(&hello, Some(1)) => result,
                };
                match result {
                    Ok((session, _)) => {
                        connected = Some(session);
                        break;
                    }
                    Err(LinkError::Refused(e)) => {
                        return Err(format!(
                            "core refused client certificate: {e}; re-issue or re-pair"
                        ))
                    }
                    Err(LinkError::NotEnrolled(_)) => not_enrolled = true,
                    Err(_) => {}
                }
            }
            if let Some(session) = connected {
                break session;
            }
            let delay = if not_enrolled {
                backoff.max(Duration::from_secs(60))
            } else {
                backoff
            };
            tokio::select! {
                _ = &mut shutdown => return Ok(()),
                _ = tokio::time::sleep(delay) => {},
            }
            backoff = (delay * 2).min(Duration::from_secs(if not_enrolled { 600 } else { 60 }));
        };
        backoff = Duration::from_secs(1);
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
                            handler.handle(envelope).await;
                        }
                    },
                    Ok(Event::Offline) | Err(_) => break,
                    Ok(_) => {},
                }
            }
        }
    }
}
