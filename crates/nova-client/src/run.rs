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
    serve_with_capacity(credentials, config, shutdown, 64).await
}

async fn serve_with_capacity(
    credentials: BoundCredentials,
    config: nova_link::Config,
    shutdown: impl Future<Output = ()>,
    outbound_capacity: usize,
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
    let (tx, mut rx) = mpsc::channel(outbound_capacity);
    let handler = Arc::new(Handler::new(&credentials.node_id, tx));
    let (dispatch_tx, mut dispatch_rx) = mpsc::channel(64);
    let dispatcher = handler.clone();
    tokio::spawn(async move {
        while let Some(envelope) = dispatch_rx.recv().await {
            dispatcher.handle(envelope).await;
        }
    });
    let mut permit = None;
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
                reserved = dispatch_tx.clone().reserve_owned(), if permit.is_none() => {
                    permit = Some(reserved.map_err(|_| "dispatcher stopped")?);
                },
                event = session.next(), if permit.is_some() => match event {
                    Ok(Event::Message(envelope)) => {
                        if !matches!(envelope.message, Message::Heartbeat(_)) {
                            permit.take().expect("dispatcher permit").send(envelope);
                        }
                    },
                    Ok(Event::Offline) | Err(_) => break,
                    Ok(_) => {},
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_link::{Acceptor, CertStatus, HelloPolicy};
    use nova_pair::BoundCredentials;
    use nova_pki::{Ca, PkiKey, Role};
    use nova_proto::{Envelope, FsList};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn full_outbound_channel_does_not_deadlock_dispatch() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            let ca = Ca::generate(now).unwrap();
            let server_key = PkiKey::generate().unwrap();
            let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
            let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
            let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), nova_link::Config::new("core"), Arc::new(|_| CertStatus::Valid));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let key = Arc::new(PkiKey::generate().unwrap());
            let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
            let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let client = tokio::spawn(serve_with_capacity(credentials, nova_link::Config::new("node"), async { let _ = stopped.await; }, 1));
            let (socket, _) = listener.accept().await.unwrap();
            let mut session = acceptor.accept(socket).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
            for i in 0..20 {
                session.send(&Envelope::new(format!("list-{i}"), "core", None, Message::FsList(FsList { path: ".".into() }))).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            for i in 0..20 {
                let Event::Message(e) = session.next().await.unwrap() else { panic!("expected response") };
                assert_eq!(e.r#ref.as_deref(), Some(format!("list-{i}").as_str()));
                assert!(matches!(e.message, Message::FsResult(_)), "{:?}", e.message);
            }
            stop.send(()).unwrap();
            client.await.unwrap().unwrap();
        }).await.unwrap();
    }
}
