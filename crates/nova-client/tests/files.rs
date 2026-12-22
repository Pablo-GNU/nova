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
    Message::FileOffer(FileOffer { transfer_id: id.into(), name: format!("{id}.txt"), size: 5, sha256: HASH.into(), mime: "text/plain".into(), from: FileParty { kind: FilePartyKind::Core, id: None }, to: FileParty { kind: FilePartyKind::Node, id: Some("node".into()) }, path, conversation: None })
}

#[tokio::test]
async fn receives_and_rejects_files() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", tmp.path());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let server_key = PkiKey::generate().unwrap();
        let server = ca.issue_server(&["127.0.0.1".into()], &server_key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![server.der.into()], &server_key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = Arc::new(PkiKey::generate().unwrap());
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", Role::Node, now).unwrap();
        let credentials = BoundCredentials { node_id: "node".into(), role: "node".into(), ca_cert_der: ca.cert_der().to_vec(), core_addrs: vec![listener.local_addr().unwrap().to_string()], client_cert_chain: vec![cert.der], key };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let client = tokio::spawn(nova_client::run::serve(credentials, Config::new("node"), async { let _ = stopped.await; }));
        let (socket, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(socket).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::InventoryReport(_))));
        let explicit = tmp.path().join("explicit.txt");
        for (id, path, data, expected) in [("explicit", Some(explicit.to_string_lossy().into_owned()), b"hello".as_slice(), Some(explicit.clone())), ("default", None, b"hello".as_slice(), Some(tmp.path().join("Nova/Recibidos/default.txt"))), ("bad", None, b"xxxxx".as_slice(), None)] {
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
            else { assert!(!result.ok); assert_eq!(result.error.as_deref(), Some("El archivo llegó dañado")); assert!(!tmp.path().join("Nova/Recibidos/bad.txt").exists()); }
        }
        for i in 0..5 {
            let id = format!("pending{i}");
            session.send(&Envelope::new(&id, "core", None, offer(&id, None))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("no response") };
            assert_eq!(reply.r#ref.as_deref(), Some(id.as_str()));
            if i < 4 { assert!(matches!(reply.message, Message::FileAccept(_))); }
            else { assert!(matches!(reply.message, Message::FileReject(ref r) if r.code == "Busy")); }
        }
        session.send(&Envelope::new("cancel", "core", None, Message::FileCancel(nova_proto::FileCancel { transfer_id: "pending0".into(), reason: "test".into() }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("no cancel result") };
        assert_eq!(reply.r#ref.as_deref(), Some("cancel"));
        assert!(matches!(reply.message, Message::FileResult(ref r) if !r.ok && r.error.as_deref() == Some("cancelado")));
        assert!(!tmp.path().join("Nova/Recibidos/pending0.txt.novapart").exists());
        session.send(&Envelope::new("fs-preserve", "core", None, Message::FsList(nova_proto::FsList { path: tmp.path().to_string_lossy().into_owned() }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("no fs result") };
        assert_eq!(reply.r#ref.as_deref(), Some("fs-preserve"));
        assert!(matches!(reply.message, Message::FsResult(_)));
        stop.send(()).unwrap(); client.await.unwrap().unwrap();
    }).await.unwrap();
}
