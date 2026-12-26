#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::BoundCredentials;
use nova_pki::{Ca, PkiKey, Role};
use nova_proto::{Envelope, FileOffer, FileParty, FilePartyKind, Message};
use std::{sync::Arc, time::{Duration, SystemTime, UNIX_EPOCH}};
use tokio::net::TcpListener;

const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
fn offer(id: &str, path: Option<String>) -> Message {
    Message::FileOffer(FileOffer { transfer_id: id.into(), name: format!("{id}.txt"), size: 5, sha256: HASH.into(), mime: "text/plain".into(), from: FileParty { kind: FilePartyKind::Core, id: None }, to: FileParty { kind: FilePartyKind::Node, id: Some("node".into()) }, path, conversation: None, session:None, note:None })
}

#[tokio::test]
async fn explicit_default_directory_is_used() {
    let tmp = tempfile::tempdir().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(10);
    let handler = nova_client::Handler::with_file_default_dir("node", tx, tmp.path().to_path_buf());
    handler.handle(Envelope::new("offer", "core", None, offer("default", None))).await;
    assert!(matches!(rx.recv().await.unwrap().message, Message::FileAccept(ref a) if a.offset == 0));
    handler.handle(Envelope::new("chunk", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id: "default".into(), offset: 0, data: STANDARD.encode(b"hello") }))).await;
    assert!(matches!(rx.recv().await.unwrap().message, Message::FileAck(ref a) if a.offset == 5));
    handler.handle(Envelope::new("done", "core", None, Message::FileDone(nova_proto::FileDone { transfer_id: "default".into() }))).await;
    assert!(matches!(rx.recv().await.unwrap().message, Message::FileResult(ref r) if r.ok && r.path.as_deref() == tmp.path().join("default.txt").to_str()));
    assert_eq!(std::fs::read(tmp.path().join("default.txt")).unwrap(), b"hello");
}

#[tokio::test]
async fn sends_requested_files() {
    use nova_proto::{FileFetch, FileAccept, FileAck, FileResult};
    use sha2::{Digest, Sha256};
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![42u8; 600 * 1024];
        let path = tmp.path().join("source.pdf");
        std::fs::write(&path, &data).unwrap();
        let large = tmp.path().join("large");
        std::fs::File::create(&large).unwrap().set_len(100 * 1024 * 1024 + 1).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials {
            node_id: "node".into(),
            role: "node".into(),
            ca_cert_der: ca.cert_der().to_vec(),
            ca_certs: vec![ca.cert_der().to_vec()],
            ca_certs_all: vec![ca.cert_der().to_vec()],
            core_addrs: vec![listener.local_addr().unwrap().to_string()],
            client_cert_chain: vec![cert.der],
            key,
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        for (id, offset) in [("whole", 0u64), ("resume", 100u64)] {
            let fetch = FileFetch { transfer_id: id.into(), path: path.to_string_lossy().into(), to: FileParty { kind: FilePartyKind::Core, id: None }, dest_path: Some("/tmp/dest.pdf".into()) };
            session.send(&Envelope::new(id, "core", None, Message::FileFetch(fetch))).await.unwrap();
            let Event::Message(offer) = session.next().await.unwrap() else { panic!("offer") };
            let Message::FileOffer(ref o) = offer.message else { panic!("unexpected {:?}", offer.message) };
            assert_eq!(o.transfer_id, id); assert_eq!(o.size, data.len() as u64); assert_eq!(o.sha256, format!("{:x}", Sha256::digest(&data))); assert_eq!(o.name, "source.pdf"); assert_eq!(o.mime, "application/pdf"); assert_eq!(o.path.as_deref(), Some("/tmp/dest.pdf")); assert_eq!(o.from, FileParty { kind: FilePartyKind::Node, id: Some("node".into()) });
            session.send(&Envelope::new(format!("{id}-accept"), "core", Some(offer.id), Message::FileAccept(FileAccept { transfer_id: id.into(), offset }))).await.unwrap();
            let mut cursor = offset as usize; let mut chunks = 0;
            loop {
                let Event::Message(e) = session.next().await.unwrap() else { panic!("chunk or done") };
                match e.message {
                    Message::FileChunk(c) => { let bytes = STANDARD.decode(c.data).unwrap(); assert_eq!(c.offset, cursor as u64); assert_eq!(bytes, data[cursor..cursor + bytes.len()]); cursor += bytes.len(); chunks += 1; session.send(&Envelope::new(format!("ack-{chunks}"), "core", Some(e.id), Message::FileAck(FileAck { transfer_id: id.into(), offset: cursor as u64 }))).await.unwrap(); }
                    Message::FileDone(d) => { assert_eq!(d.transfer_id, id); assert_eq!(cursor, data.len()); assert_eq!(chunks, 3); session.send(&Envelope::new("result", "core", Some(e.id), Message::FileResult(FileResult { transfer_id: id.into(), ok: true, path: Some("/tmp/dest.pdf".into()), error: None }))).await.unwrap(); break; }
                    other => panic!("unexpected {other:?}"),
                }
            }
            let Event::Message(result) = session.next().await.unwrap() else { panic!("fetch result") };
            assert_eq!(result.r#ref.as_deref(), Some(id)); assert!(matches!(result.message, Message::FileResult(r) if r.ok && r.path.as_deref() == Some("/tmp/dest.pdf")));
        }
        for (id, path, expected) in [("missing", tmp.path().join("missing"), Some("No existe el archivo")), ("directory", tmp.path().to_path_buf(), Some("Es una carpeta")), ("large", large, Some("El archivo supera 100 MB")), ("relative", "relative".into(), None)] {
            let fetch = FileFetch { transfer_id: id.into(), path: path.to_string_lossy().into(), to: FileParty { kind: FilePartyKind::Core, id: None }, dest_path: None };
            session.send(&Envelope::new(id, "core", None, Message::FileFetch(fetch))).await.unwrap();
            let Event::Message(e) = session.next().await.unwrap() else { panic!("error result") };
            assert_eq!(e.r#ref.as_deref(), Some(id));
            let Message::FileResult(r) = e.message else { panic!("wrong error") }; assert!(!r.ok); if let Some(expected) = expected { assert_eq!(r.error.as_deref(), Some(expected)); }
        }
        stop.send(()).unwrap(); client.await.unwrap().unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn receives_and_rejects_files() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials {
            node_id: "node".into(),
            role: "node".into(),
            ca_cert_der: ca.cert_der().to_vec(),
            ca_certs: vec![ca.cert_der().to_vec()],
            ca_certs_all: vec![ca.cert_der().to_vec()],
            core_addrs: vec![listener.local_addr().unwrap().to_string()],
            client_cert_chain: vec![cert.der],
            key,
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        let explicit = tmp.path().join("explicit.txt");
        for (id, path, data, expected) in [("explicit", Some(explicit.to_string_lossy().into_owned()), b"hello".as_slice(), Some(explicit.clone())), ("default", Some(tmp.path().to_string_lossy().into_owned()), b"hello".as_slice(), Some(tmp.path().join("default.txt"))), ("bad", Some(tmp.path().to_string_lossy().into_owned()), b"xxxxx".as_slice(), None)] {
            let request = format!("{id}-offer");
            session.send(&Envelope::new(&request, "core", None, offer(id, path))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("no offer response") };
            assert_eq!(reply.r#ref.as_deref(), Some(request.as_str()));
            assert!(matches!(reply.message, Message::FileAccept(ref a) if a.offset == 0), "{:?}", reply.message);
            if id == "explicit" {
                session.send(&Envelope::new("invalid-base64", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id: id.into(), offset: 0, data: "!!".into() }))).await.unwrap();
                let Event::Message(reply) = session.next().await.unwrap() else { panic!("no error") };
                assert_eq!(reply.r#ref.as_deref(), Some("invalid-base64"));
                assert!(matches!(reply.message, Message::Error(ref e) if e.code == nova_proto::ErrorCode::Invalid));
            }
            for (offset, bytes) in [(0, &data[..2]), (2, &data[2..])] {
                let request = format!("{id}-chunk-{offset}");
                session.send(&Envelope::new(&request, "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id: id.into(), offset, data: STANDARD.encode(bytes) }))).await.unwrap();
                let Event::Message(reply) = session.next().await.unwrap() else { panic!("no ack") };
                assert_eq!(reply.r#ref.as_deref(), Some(request.as_str()));
                assert!(matches!(reply.message, Message::FileAck(ref a) if a.offset == offset + bytes.len() as u64));
                if id == "explicit" && offset == 0 {
                    session.send(&Envelope::new("resume", "core", None, offer(id, Some(explicit.to_string_lossy().into_owned())))).await.unwrap();
                    let Event::Message(reply) = session.next().await.unwrap() else { panic!("no resume") };
                    assert_eq!(reply.r#ref.as_deref(), Some("resume"));
                    assert!(matches!(reply.message, Message::FileAccept(ref a) if a.offset == 2));
                }
            }
            let request = format!("{id}-done");
            session.send(&Envelope::new(&request, "core", None, Message::FileDone(nova_proto::FileDone { transfer_id: id.into() }))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("no result") };
            assert_eq!(reply.r#ref.as_deref(), Some(request.as_str()));
            let Message::FileResult(result) = reply.message else { panic!("wrong result") };
            if let Some(path) = expected { assert!(result.ok); assert_eq!(result.path.as_deref(), path.to_str()); assert_eq!(std::fs::read(path).unwrap(), b"hello"); }
            else { assert!(!result.ok); assert_eq!(result.error.as_deref(), Some("El archivo llegó dañado")); assert!(!tmp.path().join("bad.txt").exists()); }
        }
        for i in 0..5 {
            let id = format!("pending{i}");
            session.send(&Envelope::new(&id, "core", None, offer(&id, Some(tmp.path().to_string_lossy().into_owned())))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("no response") };
            assert_eq!(reply.r#ref.as_deref(), Some(id.as_str()));
            if i < 4 { assert!(matches!(reply.message, Message::FileAccept(_))); }
            else { assert!(matches!(reply.message, Message::FileReject(ref r) if r.code == "Busy")); }
        }
        session.send(&Envelope::new("cancel", "core", None, Message::FileCancel(nova_proto::FileCancel { transfer_id: "pending0".into(), reason: "test".into() }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("no cancel result") };
        assert_eq!(reply.r#ref.as_deref(), Some("cancel"));
        assert!(matches!(reply.message, Message::FileResult(ref r) if !r.ok && r.error.as_deref() == Some("cancelado")));
        assert!(!tmp.path().join("pending0.txt.novapart").exists());
        session.send(&Envelope::new("fs-preserve", "core", None, Message::FsList(nova_proto::FsList { path: tmp.path().to_string_lossy().into_owned() }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("no fs result") };
        assert_eq!(reply.r#ref.as_deref(), Some("fs-preserve"));
        assert!(matches!(reply.message, Message::FsResult(_)));
        stop.send(()).unwrap(); client.await.unwrap().unwrap();
    }).await.unwrap();
}
