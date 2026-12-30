use crate::{daemon::serve::Shared, services::notice_engine::{Destination, Notice, Sent},
    storage::Store};
use std::{path::PathBuf, sync::Arc, time::{SystemTime, UNIX_EPOCH}};
use super::{send::{self, Prepared}, store::LocalLog, Connector, Outcome, PushStore, Urgency, Vapid};

pub(crate) struct PushDestination {
    node_id: String,
    prefix: String,
    state_dir: PathBuf,
    vapid: Arc<Vapid>,
    subject: String,
    shared: Shared,
    connector: Arc<Connector>,
    local_log: LocalLog,
}

impl PushDestination {
    pub(crate) fn new(node_id: String, state_dir: PathBuf, vapid: Arc<Vapid>, subject: String,
        shared: Shared, connector: Arc<Connector>) -> Self {
        let prefix = format!("webpush.{node_id}");
        Self { node_id, prefix, state_dir, vapid, subject, shared, connector,
            local_log: LocalLog::default() }
    }
}

impl Destination for PushDestination {
    fn prefix(&self) -> &str { &self.prefix }
    fn skip_old_on_start(&self) -> bool { false }
    fn quiet(&self, store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool {
        crate::daemon::quiet_ops::is_quiet(store, &self.node_id, now)
    }
    async fn send(&self, notice: Notice) -> Sent {
        let (ttl, urgency) = delivery(&notice);
        let prepared = {
            let Ok(guard) = self.shared.lock() else { return Sent::Failed };
            let Ok(items) = guard.0.list_attention(true) else { return Sent::Failed };
            let count = items.iter().filter(|item| crate::services::attention::visible(&item.kind))
                .count();
            let Ok(plain) = serde_json::to_vec(&payload(&notice, count)) else {
                return Sent::Failed;
            };
            let store = PushStore::with_log(&guard.0, &self.state_dir, &self.local_log);
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            send::prepare(&store, &self.vapid, &self.subject, &self.node_id, &plain, ttl,
                urgency, now as i64)
        };
        let outcome = match prepared {
            Prepared::Outcome(outcome) => outcome,
            Prepared::Send { request, sealed } => {
                let result = send::send(request, &self.connector).await;
                let Ok(guard) = self.shared.lock() else { return Sent::Failed };
                let store = PushStore::with_log(&guard.0, &self.state_dir, &self.local_log);
                send::finish(&store, &self.node_id, &sealed, result)
            }
        };
        match outcome {
            Outcome::Delivered | Outcome::Gone => Sent::Done,
            Outcome::Rejected => { eprintln!("web push: notification rejected"); Sent::Done }
            Outcome::Retry(_) | Outcome::Local => Sent::Failed,
        }
    }
}

fn payload(notice: &Notice, open: usize) -> serde_json::Value {
    let node: String = notice.node.chars()
        .map(|c| if c.is_control() { ' ' } else { c }).collect();
    serde_json::json!({"title": format!("Nova · {node}"), "body": notice.body,
        "tag": notice.identity, "silent": notice.silent, "count": open})
}
fn delivery(notice: &Notice) -> (u32, Urgency) {
    let important = notice.kind == "needs_you" || notice.permission;
    let ttl = if important { 86400 } else { 14400 };
    let urgency = if notice.silent { Urgency::Low } else if important { Urgency::High }
        else { Urgency::Normal };
    (ttl, urgency)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(kind: &str, permission: bool, silent: bool) -> Notice {
        Notice { id: 5, kind: kind.into(), node: "desk\nphone".into(), title: "ignored".into(),
            body: "private summary".into(), silent, identity: "item-5".into(), permission }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn destination_sends_encrypted_payload_without_holding_store_lock() {
        use aws_lc_rs::{aead, agreement};
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
        use http_body_util::{BodyExt, Full};
        use hyper::{body::Bytes, service::service_fn};
        use hyper_util::rt::TokioIo;
        use std::{collections::{HashMap, HashSet}, sync::Mutex, time::Duration};
        use tokio::{net::TcpListener, sync::oneshot};
        use tokio_rustls::{rustls, TlsAcceptor};

        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','x','x','x','a','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let public = B64.encode(private.compute_public_key().unwrap().as_ref());
        let auth = B64.encode([7;16]);
        let data = json!({"endpoint":"https://web.push.apple.com/abc", "keys": {
            "p256dh":public, "auth":auth }});
        let receiver = super::super::Receiver::new(&public, &auth).unwrap();
        let vapid = Arc::new(Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap());
        let shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(),
            Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(),
            tokio::sync::broadcast::channel(64).0, tokio::sync::mpsc::channel(256).0)));
        for (status, success) in [(201, true), (410, true), (400, true), (503, false)] {
            {
                let guard = shared.lock().unwrap();
                PushStore::new(&guard.0, dir.path()).set("a", &data, &vapid.public_key, 1).unwrap();
            }
            let rcgen::CertifiedKey { cert, signing_key } =
                rcgen::generate_simple_self_signed(vec!["web.push.apple.com".into()]).unwrap();
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut roots = rustls::RootCertStore::empty();
            roots.add(cert.der().clone()).unwrap();
            let client = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
                .with_no_client_auth();
            let tls = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
                .with_single_cert(vec![cert.der().clone()], signing_key.into()).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let connector = Arc::new(Connector { config: Arc::new(client), address: Some(address),
                timeout: Duration::from_secs(5), error: None });
            let (body_tx, body_rx) = oneshot::channel();
            let (gate_tx, gate_rx) = oneshot::channel();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let socket = TlsAcceptor::from(Arc::new(tls)).accept(socket).await.unwrap();
                let state = Mutex::new(Some((body_tx, gate_rx)));
                let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                    let (tx, gate) = state.lock().unwrap().take().unwrap();
                    async move {
                        assert_eq!(request.headers()["ttl"], "86400");
                        assert_eq!(request.headers()["urgency"], "high");
                        let body = request.into_body().collect().await.unwrap().to_bytes().to_vec();
                        tx.send(body).unwrap();
                        gate.await.unwrap();
                        Ok::<_, std::convert::Infallible>(hyper::Response::builder().status(status)
                            .body(Full::new(Bytes::new())).unwrap())
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), service).await;
            });
            let destination = Arc::new(PushDestination::new("a".into(), dir.path().to_owned(),
                vapid.clone(), "mailto:a@b".into(), shared.clone(), connector));
            let task = tokio::spawn(async move { destination.send(sample("needs_you", false, false)).await });
            let body = body_rx.await.unwrap();
            let other = shared.clone();
            let unlocked = tokio::spawn(async move { other.try_lock().is_ok() }).await.unwrap();
            assert!(unlocked, "store lock held while awaiting response");
            let salt = body[..16].try_into().unwrap();
            let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &body[21..86]);
            agreement::agree(&private, &peer, (), |secret| {
                let (key, nonce) = super::super::keys(&receiver, &salt, &body[21..86], secret)
                    .unwrap();
                let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM,
                    &key).unwrap());
                let mut ciphertext = body[86..].to_vec();
                let plain = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::empty(), &mut ciphertext).unwrap();
                let end = plain.iter().position(|b| *b == 2).unwrap();
                let value: serde_json::Value = serde_json::from_slice(&plain[..end]).unwrap();
                assert_eq!(value, payload(&sample("needs_you", false, false), 0));
                Ok(())
            }).unwrap();
            gate_tx.send(()).unwrap();
            let result = task.await.unwrap();
            assert_eq!(matches!(result, Sent::Done), success, "HTTP {status}");
            server.await.unwrap();
            let guard = shared.lock().unwrap();
            assert_eq!(guard.0.push_subscriptions().unwrap().is_empty(), status == 410);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn independent_engines_hold_then_summarize() {
        use aws_lc_rs::{aead, agreement};
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
        use http_body_util::{BodyExt, Full};
        use hyper::{body::Bytes, service::service_fn};
        use hyper_util::rt::TokioIo;
        use std::{collections::{HashMap, HashSet}, sync::Mutex, time::Duration};
        use tokio::{net::TcpListener, sync::{mpsc, watch}};
        use tokio_rustls::{rustls, TlsAcceptor};

        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        for id in ["a", "b"] {
            db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,role,status,bound_at)
                VALUES(?1,?1,'ios','x','x',?1,'control','offline',1)", [id]).unwrap();
        }
        db.set_setting("quiet.config", &json!({"revision": 1, "config": {"version": 1,
            "schedules": [], "manual": [{"target": {"device":"a"}, "on": true}],
            "skips": []}}).to_string()).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/abc", "keys": {
            "p256dh":B64.encode(private.compute_public_key().unwrap().as_ref()),
            "auth":B64.encode([7;16]) }});
        let vapid = Arc::new(Vapid::load_or_create(&dir.path().join("vapid.key")).unwrap());
        for id in ["a", "b"] {
            PushStore::new(&db, dir.path()).set(id, &data, &vapid.public_key, 1).unwrap();
        }
        let shared = Arc::new(Mutex::new((db, HashMap::new(), HashMap::new(), HashSet::new(),
            Duration::from_secs(1), HashMap::new(), Duration::from_secs(1), HashMap::new(),
            tokio::sync::broadcast::channel(64).0, tokio::sync::mpsc::channel(256).0)));
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["web.push.apple.com".into()]).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty(); roots.add(cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots)
            .with_no_client_auth();
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], signing_key.into()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connector = Arc::new(Connector { config: Arc::new(client),
            address: Some(listener.local_addr().unwrap()), timeout: Duration::from_secs(5),
            error: None });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let tls = Arc::new(tls);
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let tls = tls.clone(); let tx = tx.clone();
                tokio::spawn(async move {
                    let socket = TlsAcceptor::from(tls).accept(socket).await.unwrap();
                    let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let tx = tx.clone();
                        async move {
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            tx.send(body).unwrap();
                            Ok::<_, std::convert::Infallible>(hyper::Response::new(
                                Full::new(Bytes::new())))
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service).await;
                });
            }
        });
        let (stop, shutdown) = watch::channel(false);
        let mut engines = Vec::new();
        for id in ["a", "b"] {
            let destination = Arc::new(PushDestination::new(id.into(), dir.path().to_owned(),
                vapid.clone(), "mailto:a@b".into(), shared.clone(), connector.clone()));
            engines.push(tokio::spawn(crate::services::notice_engine::run(shared.clone(),
                destination, shutdown.clone())));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let rows = {
            let guard = shared.lock().unwrap();
            let mut rows = Vec::new();
            for id in ["first", "second"] {
                let (title, detail) = if id == "first" {
                    ("Nuevo dispositivo vinculado",
                        "phone se ha vinculado a Nova. Si no has sido tú, revócalo.")
                } else { (id, id) };
                let item = crate::storage::Attention { question: None, id: 0, node: "host".into(),
                    session: id.into(), kind: "finished".into(),
                    title: title.into(), cwd: "/".into(),
                    detail: Some(detail.into()), question_id: None, options: None, since: now,
                    created_at: now, updated_at: now, resolved_at: None, resolution: None };
                rows.push(guard.0.upsert_attention(&item).unwrap().0);
            }
            crate::services::attention::broadcast_change(&guard.0, &guard.8, None, vec![]);
            rows
        };
        let receiver = super::super::Receiver::new(
            data["keys"]["p256dh"].as_str().unwrap(), data["keys"]["auth"].as_str().unwrap())
            .unwrap();
        let decode = |body: &[u8]| {
            let salt = body[..16].try_into().unwrap();
            let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &body[21..86]);
            agreement::agree(&private, &peer, (), |secret| {
                let (key, nonce) = super::super::keys(&receiver, &salt, &body[21..86], secret)
                    .unwrap();
                let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM,
                    &key).unwrap());
                let mut ciphertext = body[86..].to_vec();
                let plain = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::empty(), &mut ciphertext).unwrap();
                let end = plain.iter().position(|b| *b == 2).unwrap();
                Ok(serde_json::from_slice::<serde_json::Value>(&plain[..end]).unwrap())
            }).unwrap()
        };
        let mut tags = HashSet::new();
        let mut linked_seen = false;
        for _ in 0..2 {
            let body = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await.unwrap().unwrap();
            let payload = decode(&body);
            let tag = payload["tag"].as_str().unwrap();
            assert!(tag.starts_with("webpush.b.sent."));
            assert!(tags.insert(tag.to_owned()));
            if payload["body"] == "phone se ha vinculado a Nova. Si no has sido tú, revócalo." {
                linked_seen = true;
            }
        }
        assert!(linked_seen);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let guard = shared.lock().unwrap();
                if rows.iter().all(|row| guard.0.get_setting(&format!(
                    "webpush.a.held.{}.finished.s{}", row.id, row.since)).unwrap().is_some()) {
                    break;
                }
                drop(guard);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
        {
            let guard = shared.lock().unwrap();
            guard.0.set_setting("quiet.config", &json!({"revision": 2, "config": {"version": 1,
                "schedules": [], "manual": [], "skips": []}}).to_string()).unwrap();
        }
        crate::daemon::quiet_ops::notify_change();
        let body = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
        let summary = decode(&body);
        assert_eq!(summary["tag"], "webpush.a.summary");
        assert_eq!(summary["body"], "Mientras estabas en no molestar han llegado 2 avisos.");
        assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv()).await.is_err());
        stop.send(true).unwrap();
        for engine in engines { engine.await.unwrap(); }
        server.abort();
    }

    #[test]
    fn payload_and_delivery_tables() {
        for (kind, permission, silent, ttl, urgency) in [
            ("needs_you", false, false, 86400, "High"),
            ("finished", true, false, 86400, "High"),
            ("finished", false, false, 14400, "Normal"),
            ("needs_you", false, true, 86400, "Low"),
            ("finished", false, true, 14400, "Low"),
        ] {
            let notice = sample(kind, permission, silent);
            assert_eq!(payload(&notice, 3), json!({"title":"Nova · desk phone",
                "body":"private summary", "tag":"item-5", "silent":silent,"count":3}));
            let actual = delivery(&notice);
            assert_eq!(actual.0, ttl);
            assert_eq!(format!("{:?}", actual.1), urgency);
        }
    }
}
