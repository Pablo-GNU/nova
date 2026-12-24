use nova_control_core::{pair, ControlClient};
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::{Ca, PkiKey};
use nova_proto::{Envelope, Message, FileStatus};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

#[tokio::test]
async fn file_status_updates_outgoing() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));

        let target_call = client.file_targets();
        let server = async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected targets request") };
            assert!(matches!(request.message, Message::ControlFilesTargets(_)));
            let result = nova_proto::ControlFilesTargetsResult { nodes:vec![nova_proto::FileTarget { id:"node".into(), online:true }], controls:vec![] };
            session.send(&Envelope::new("targets-result", "core", Some(request.id), Message::ControlFilesTargetsResult(result.clone()))).await.unwrap();
            result
        };
        let (actual, expected) = tokio::join!(target_call, server);
        assert_eq!(actual.unwrap(), expected);
        let remote = "attachments/conversation/image.png";
        let cache = tmp.path().join("cache");
        let download = client.attachment_cached(remote, &cache);
        let responder = async {
            for offset in [0, 262144] {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected attachment request") };
                assert!(matches!(request.message, Message::ControlFilesAttachmentRead(ref read) if read.path == remote && read.offset == offset));
                let data = if offset == 0 { format!("{}AA==", "AAAA".repeat(87381)) } else { "AQID".into() };
                let result = nova_proto::ControlFilesAttachmentResult { ok:true, data:Some(data), size:Some(262147), mime:Some("image/png".into()), error:None };
                session.send(&Envelope::new("attachment", "core", Some(request.id), Message::ControlFilesAttachmentResult(result))).await.unwrap();
            }
        };
        let (actual, ()) = tokio::join!(download, responder);
        let cached = actual.unwrap();
        let hash: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, remote.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(cached, cache.join(format!("{hash}.png")));
        let bytes = std::fs::read(&cached).unwrap(); assert_eq!(bytes.len(), 262147); assert!(bytes[..262144].iter().all(|b| *b == 0)); assert_eq!(&bytes[262144..], &[1,2,3]);
        assert_eq!(client.attachment_cached(remote, &cache).await.unwrap(), cached);
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
        for (index, result) in [
            nova_proto::ControlFilesAttachmentResult { ok:false, data:None, size:None, mime:None, error:Some("Adjunto no disponible".into()) },
            nova_proto::ControlFilesAttachmentResult { ok:true, data:Some("".into()), size:Some(3), mime:Some("image/png".into()), error:None },
            nova_proto::ControlFilesAttachmentResult { ok:true, data:Some("!".into()), size:Some(3), mime:Some("image/png".into()), error:None },
            nova_proto::ControlFilesAttachmentResult { ok:true, data:Some("AQID".into()), size:Some(3), mime:Some("image/jpeg".into()), error:None },
        ].into_iter().enumerate() {
            let path = format!("attachments/conversation/bad{index}.png");
            let download = client.attachment_cached(&path, &cache);
            let responder = async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected attachment request") };
                assert!(matches!(request.message, Message::ControlFilesAttachmentRead(ref read) if read.path == path && read.offset == 0));
                session.send(&Envelope::new("bad-attachment", "core", Some(request.id), Message::ControlFilesAttachmentResult(result))).await.unwrap();
            };
            let (actual, ()) = tokio::join!(download, responder);
            assert!(actual.is_err()); assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
        }
        let mut updates = client.subscribe_outgoing();
        assert!(client.outgoing_snapshot().is_empty());
        let first = FileStatus { transfer_id: "one".into(), state: "pending".into(), path: None, error: None };
        session.send(&Envelope::new("status", "core", None, Message::FileStatus(first.clone()))).await.unwrap();
        updates.changed().await.unwrap();
        assert_eq!(client.outgoing_snapshot()[0].status, first);
        let second = FileStatus { transfer_id: "one".into(), state: "delivered".into(), path: Some("/saved".into()), error: None };
        session.send(&Envelope::new("status2", "core", None, Message::FileStatus(second.clone()))).await.unwrap();
        updates.changed().await.unwrap();
        assert_eq!(client.outgoing_snapshot()[0].status, second);
        let server = async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected targets request") };
            assert!(matches!(request.message, Message::ControlFilesTargets(_)));
            let status = FileStatus { transfer_id:"referenced".into(), state:"failed".into(), path:None, error:Some("failure".into()) };
            session.send(&Envelope::new("status-reply", "core", Some(request.id), Message::FileStatus(status))).await.unwrap();
        };
        let call = async { tokio::time::timeout(Duration::from_secs(2), client.file_targets()).await.expect("referenced status was swallowed") };
        let (result, ()) = tokio::join!(call, server);
        assert_eq!(result.unwrap_err(), nova_control_core::ClientError::Protocol("unexpected file targets reply".into()));
        assert_eq!(client.outgoing_snapshot()[0].status, second);
        assert_eq!(client.outgoing_snapshot().len(), 1);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn dropped_upload_is_failed_and_old_terminal_statuses_are_pruned() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id:"control".into(), role:"control".into(), nonce:contact.hello.nonce.clone(), core_addrs:vec![addr.to_string()], ca_cert:hex(ca.cert_der()), client_cert:hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap(); pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        let source = tmp.path().join("abandoned.txt"); std::fs::write(&source, b"hello").unwrap();
        let to = nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None };
        let id = {
            let upload = client.send_file(&source, to, None, None, None, None, |_,_| {});
            tokio::pin!(upload);
            let event = tokio::select! { result = &mut upload => panic!("upload ended early: {result:?}"), event = session.next() => event.unwrap() };
            let Event::Message(env) = event else { panic!("expected offer") };
            let Message::FileOffer(offer) = env.message else { panic!("expected offer") };
            assert_eq!(client.outgoing_snapshot()[0].status.state, "sending");
            offer.transfer_id
        };
        let snapshot = client.outgoing_snapshot();
        assert_eq!(snapshot[0].status.transfer_id, id);
        assert_eq!(snapshot[0].status.state, "failed");
        assert_eq!(snapshot[0].status.error.as_deref(), Some("Envío interrumpido"));
        let mut updates = client.subscribe_outgoing();
        for (id, state) in [("delivered", "delivered"), ("pending", "pending"), ("active", "sending")] {
            session.send(&Envelope::new(id, "core", None, Message::FileStatus(FileStatus { transfer_id:id.into(), state:state.into(), path:None, error:None }))).await.unwrap();
            updates.changed().await.unwrap();
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(24 * 60 * 60 + 1)).await;
        let snapshot = client.outgoing_snapshot();
        assert_eq!(snapshot.len(), 2);
        assert!(snapshot.iter().any(|entry| entry.status.transfer_id == "pending"));
        assert!(snapshot.iter().any(|entry| entry.status.transfer_id == "active"));
        tokio::time::resume();
    }).await.expect("test timed out");
}

#[tokio::test]
async fn retry_identity_includes_destination() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let source = tmp.path().join("same.txt");
        std::fs::write(&source, b"hello").unwrap();
        let server = async {
            let mut ids = Vec::new();
            for expected in [("a", None), ("b", None), ("a", Some("/other")), ("a", None)] {
                let Event::Message(env) = session.next().await.unwrap() else { panic!("offer expected") };
                let Message::FileOffer(offer) = env.message else { panic!("offer expected") };
                assert_eq!(offer.to.id.as_deref(), Some(expected.0));
                assert_eq!(offer.path.as_deref(), expected.1);
                ids.push(offer.transfer_id.clone());
                session.send(&Envelope::new("reject", "core", Some(env.id), Message::FileReject(nova_proto::FileReject { transfer_id:offer.transfer_id, code:"denied".into(), message:"no".into() }))).await.unwrap();
            }
            assert_ne!(ids[0], ids[1]);
            assert_ne!(ids[0], ids[2]);
            assert_ne!(ids[0], ids[3]);
        };
        let uploads = async {
            for (id, path) in [("a", None), ("b", None), ("a", Some("/other")), ("a", None)] {
                let to = nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some(id.into()) };
                assert!(client.send_file(&source, to, path.map(str::to_owned), None, None, None, |_,_| {}).await.is_err());
            }
        };
        tokio::join!(server, uploads);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn uploads_are_concurrent_and_failed_result_gets_new_id() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id:"control".into(), role:"control".into(), nonce:contact.hello.nonce.clone(), core_addrs:vec![addr.to_string()], ca_cert:hex(ca.cert_der()), client_cert:hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        let first = tmp.path().join("first.txt"); let second = tmp.path().join("second.txt");
        std::fs::write(&first, b"").unwrap(); std::fs::write(&second, b"").unwrap();
        let to = nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None };
        let server = async {
            let Event::Message(a) = session.next().await.unwrap() else { panic!("first offer") };
            let Event::Message(b) = tokio::time::timeout(Duration::from_secs(3), session.next()).await.expect("second upload blocked by first").unwrap() else { panic!("second offer") };
            let (a, b) = if matches!(&a.message, Message::FileOffer(o) if o.name == "first.txt") { (a,b) } else { (b,a) };
            let Message::FileOffer(first_offer) = a.message else { panic!("first offer") };
            let Message::FileOffer(second_offer) = b.message else { panic!("second offer") };
            assert_eq!(second_offer.name, "second.txt");
            session.send(&Envelope::new("reject", "core", Some(a.id), Message::FileReject(nova_proto::FileReject { transfer_id:first_offer.transfer_id, code:"denied".into(), message:"no".into() }))).await.unwrap();
            let id = second_offer.transfer_id;
            session.send(&Envelope::new("accept", "core", Some(b.id), Message::FileAccept(nova_proto::FileAccept { transfer_id:id.clone(), offset:0 }))).await.unwrap();
            let Event::Message(done) = session.next().await.unwrap() else { panic!("done") };
            assert!(matches!(done.message, Message::FileDone(ref d) if d.transfer_id == id));
            session.send(&Envelope::new("failed", "core", Some(done.id), Message::FileResult(nova_proto::FileResult { transfer_id:id.clone(), ok:false, path:None, error:Some("failed".into()) }))).await.unwrap();
            let Event::Message(retry) = session.next().await.unwrap() else { panic!("retry") };
            let Message::FileOffer(retry_offer) = retry.message else { panic!("retry offer") };
            assert_ne!(retry_offer.transfer_id, id);
            session.send(&Envelope::new("reject-retry", "core", Some(retry.id), Message::FileReject(nova_proto::FileReject { transfer_id:retry_offer.transfer_id, code:"denied".into(), message:"no".into() }))).await.unwrap();
            let Event::Message(first_same) = session.next().await.unwrap() else { panic!("same-key offer") };
            let Message::FileOffer(first_same_offer) = first_same.message else { panic!("same-key offer") };
            assert!(tokio::time::timeout(Duration::from_millis(200), session.next()).await.is_err(), "same-key upload was not serialized");
            session.send(&Envelope::new("reject-same", "core", Some(first_same.id), Message::FileReject(nova_proto::FileReject { transfer_id:first_same_offer.transfer_id.clone(), code:"denied".into(), message:"no".into() }))).await.unwrap();
            let Event::Message(second_same) = session.next().await.unwrap() else { panic!("second same-key offer") };
            let Message::FileOffer(second_same_offer) = second_same.message else { panic!("second same-key offer") };
            assert_ne!(first_same_offer.transfer_id, second_same_offer.transfer_id);
            session.send(&Envelope::new("reject-same-again", "core", Some(second_same.id), Message::FileReject(nova_proto::FileReject { transfer_id:second_same_offer.transfer_id, code:"denied".into(), message:"no".into() }))).await.unwrap();
        };
        let uploads = async {
            let (a, b) = tokio::join!(client.send_file(&first, to.clone(), None, None, None, None, |_,_| {}), client.send_file(&second, to.clone(), None, None, None, None, |_,_| {}));
            assert!(a.is_err()); assert_eq!(b.unwrap_err(), nova_control_core::ClientError::Protocol("failed".into()));
            assert!(client.send_file(&second, to.clone(), None, None, None, None, |_,_| {}).await.is_err());
            let (a, b) = tokio::join!(client.send_file(&first, to.clone(), None, None, None, None, |_,_| {}), client.send_file(&first, to, None, None, None, None, |_,_| {}));
            assert!(a.is_err()); assert!(b.is_err());
        };
        tokio::join!(server, uploads);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn upload_600k_in_acknowledged_chunks() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let source = tmp.path().join("document.PDF");
        std::fs::write(&source, vec![0u8; 600 * 1024]).unwrap();
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Core, id: None };
        let progress = std::sync::Mutex::new(Vec::new());
        let server = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("offer expected") };
            let Message::FileOffer(offer) = env.message else { panic!("offer expected") };
            let snapshot: Vec<_> = client.outgoing_snapshot().iter().map(|item| item.as_json()).collect();
            assert_eq!(snapshot[0]["transfer_id"], offer.transfer_id);
            assert_eq!(snapshot[0]["name"], "document.PDF");
            assert_eq!(snapshot[0]["to"], serde_json::json!({"kind":"core"}));
            assert_eq!(snapshot[0]["state"], "sending");
            assert_eq!(offer.name, "document.PDF"); assert_eq!(offer.size, 600 * 1024); assert_eq!(offer.mime, "application/pdf");
            let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &vec![0u8; 600 * 1024]);
            let expected: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(offer.sha256, expected);
            assert_eq!(offer.from, nova_proto::FileParty { kind: nova_proto::FilePartyKind::Control, id: Some("control".into()) });
            assert_eq!(offer.to, to); assert_eq!(offer.path.as_deref(), Some("/dest")); assert_eq!(offer.conversation.as_deref(), Some("conversation"));
            let id = offer.transfer_id;
            session.send(&Envelope::new("accept", "core", Some(env.id), Message::FileAccept(nova_proto::FileAccept { transfer_id: id.clone(), offset: 0 }))).await.unwrap();
            let mut offset = 0;
            for expected in [256 * 1024, 256 * 1024, 88 * 1024] {
                let Event::Message(env) = session.next().await.unwrap() else { panic!("chunk expected") };
                let Message::FileChunk(chunk) = env.message else { panic!("chunk expected") };
                assert_eq!(chunk.transfer_id, id); assert_eq!(chunk.offset, offset);
                let mut encoded = "A".repeat(expected / 3 * 4);
                match expected % 3 { 1 => encoded.push_str("AA=="), 2 => encoded.push_str("AAA="), _ => {} }
                assert_eq!(chunk.data, encoded); offset += expected as u64;
                session.send(&Envelope::new("ack", "core", Some(env.id), Message::FileAck(nova_proto::FileAck { transfer_id: id.clone(), offset }))).await.unwrap();
            }
            let Event::Message(env) = session.next().await.unwrap() else { panic!("done expected") };
            assert!(matches!(env.message, Message::FileDone(ref done) if done.transfer_id == id));
            session.send(&Envelope::new("result", "core", Some(env.id), Message::FileResult(nova_proto::FileResult { transfer_id: id.clone(), ok: true, path: None, error: None }))).await.unwrap(); id
        };
        let upload = client.send_file(&source, to.clone(), Some("/dest".into()), Some("conversation".into()), None, None, |done,total| progress.lock().unwrap().push((done,total)));
        let (result, id) = tokio::join!(upload, server);
        assert_eq!(result.unwrap(), id);
        let mut changes = client.subscribe_outgoing();
        session.send(&Envelope::new("status", "core", None, Message::FileStatus(FileStatus { transfer_id:id.clone(), state:"delivered".into(), path:Some("/saved".into()), error:None }))).await.unwrap();
        changes.changed().await.unwrap();
        let snapshot: Vec<_> = client.outgoing_snapshot().iter().map(|item| item.as_json()).collect();
        assert_eq!(snapshot[0]["transfer_id"], id);
        assert_eq!(snapshot[0]["name"], "document.PDF");
        assert_eq!(snapshot[0]["to"], serde_json::json!({"kind":"core"}));
        assert_eq!(snapshot[0]["state"], "delivered");
        assert_eq!(snapshot[0]["path"], "/saved");
        let updates = progress.lock().unwrap(); assert_eq!(updates.last(), Some(&(600 * 1024, 600 * 1024)));
        assert!(updates.iter().all(|(done,total)| *done <= *total && *total == 600 * 1024));
        drop(updates);
        let invalid = client.send_file(&source, nova_proto::FileParty { kind: nova_proto::FilePartyKind::Node, id: Some("node".into()) }, None, None, Some("session".into()), Some("é".repeat(2049)), |_,_| panic!("invalid note sent")).await;
        assert!(matches!(invalid, Err(nova_control_core::ClientError::InvalidInput(_))));
        let server_session = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("offer expected") };
            let Message::FileOffer(offer) = env.message else { panic!("offer expected") };
            assert_eq!(offer.session.as_deref(), Some("session")); assert_eq!(offer.note.as_deref(), Some("hola")); assert_eq!(offer.path, None);
            session.send(&Envelope::new("reject", "core", Some(env.id), Message::FileReject(nova_proto::FileReject { transfer_id:offer.transfer_id, code:"denied".into(), message:"no".into() }))).await.unwrap();
        };
        let upload_session = client.send_file(&source, nova_proto::FileParty { kind: nova_proto::FilePartyKind::Node, id: Some("node".into()) }, Some("/ignored".into()), None, Some("session".into()), Some("hola".into()), |_,_| {});
        let (result, ()) = tokio::join!(upload_session, server_session); assert!(result.is_err());
    }).await.expect("test timed out");
}

#[tokio::test]
async fn upload_resumes_after_reconnect() {
    tokio::time::timeout(Duration::from_secs(40), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let source = tmp.path().join("resume.txt"); std::fs::write(&source, vec![0u8; 600 * 1024]).unwrap();
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Core, id: None };
        let server = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("offer") };
            let Message::FileOffer(offer) = env.message else { panic!("offer") }; let id = offer.transfer_id;
            session.send(&Envelope::new("accept", "core", Some(env.id), Message::FileAccept(nova_proto::FileAccept { transfer_id: id.clone(), offset: 0 }))).await.unwrap();
            let Event::Message(env) = session.next().await.unwrap() else { panic!("chunk") };
            assert!(matches!(env.message, Message::FileChunk(ref chunk) if chunk.offset == 0));
            session.send(&Envelope::new("ack", "core", Some(env.id), Message::FileAck(nova_proto::FileAck { transfer_id: id.clone(), offset: 256 * 1024 }))).await.unwrap();
            let Event::Message(env) = session.next().await.unwrap() else { panic!("second chunk") };
            assert!(matches!(env.message, Message::FileChunk(ref chunk) if chunk.offset == 256 * 1024));
            drop(session);
            let (tcp, _) = listener.accept().await.unwrap(); let mut session = acceptor.accept(tcp).await.unwrap();
            session.serve_hello(&HelloPolicy::default()).await.unwrap();
            for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
            let Event::Message(env) = session.next().await.unwrap() else { panic!("resumed offer") };
            let Message::FileOffer(offer) = env.message else { panic!("resumed offer") }; assert_eq!(offer.transfer_id, id);
            session.send(&Envelope::new("accept2", "core", Some(env.id), Message::FileAccept(nova_proto::FileAccept { transfer_id: id.clone(), offset: 256 * 1024 }))).await.unwrap();
            for (offset, end) in [(256 * 1024, 512 * 1024), (512 * 1024, 600 * 1024)] {
                let Event::Message(env) = session.next().await.unwrap() else { panic!("resumed chunk") };
                assert!(matches!(env.message, Message::FileChunk(ref chunk) if chunk.transfer_id == id && chunk.offset == offset));
                session.send(&Envelope::new("ack2", "core", Some(env.id), Message::FileAck(nova_proto::FileAck { transfer_id: id.clone(), offset: end }))).await.unwrap();
            }
            let Event::Message(env) = session.next().await.unwrap() else { panic!("done") };
            assert!(matches!(env.message, Message::FileDone(ref done) if done.transfer_id == id));
            session.send(&Envelope::new("result", "core", Some(env.id), Message::FileResult(nova_proto::FileResult { transfer_id: id.clone(), ok: true, path: None, error: None }))).await.unwrap(); id
        };
        let progress = std::sync::Mutex::new(Vec::new());
        let uploads = async {
            assert!(client.send_file(&source, to.clone(), None, None, None, None, |_,_| {}).await.is_err());
            let mut state = client.connection_state();
            loop { if matches!(*state.borrow(), nova_control_core::ConnState::Connected) { break; } state.changed().await.unwrap(); }
            client.send_file(&source, to, None, None, None, None, |done,total| progress.lock().unwrap().push((done,total))).await.unwrap()
        };
        let (result, id) = tokio::join!(uploads, server); assert_eq!(result, id);
        assert_eq!(*progress.lock().unwrap(), vec![(256 * 1024, 600 * 1024), (512 * 1024, 600 * 1024), (600 * 1024, 600 * 1024)]);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn upload_mime_and_rejections() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let cases = [
            ("pdf", "application/pdf"), ("png", "image/png"), ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"),
            ("gif", "image/gif"), ("webp", "image/webp"), ("txt", "text/plain"), ("csv", "text/csv"), ("json", "application/json"),
            ("docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            ("xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            ("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation"),
            ("doc", "application/msword"), ("xls", "application/vnd.ms-excel"), ("ppt", "application/vnd.ms-powerpoint"),
            ("odt", "application/vnd.oasis.opendocument.text"), ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
            ("odp", "application/vnd.oasis.opendocument.presentation"), ("zip", "application/zip"), ("mp4", "video/mp4"),
            ("mp3", "audio/mpeg"), ("xyz", "application/octet-stream"),
        ];
        for (ext, _) in cases { std::fs::write(tmp.path().join(format!("file.{ext}")), b"").unwrap(); }
        let oversized = tmp.path().join("large"); std::fs::File::create(&oversized).unwrap().set_len(100 * 1024 * 1024 + 1).unwrap();
        let boundary = tmp.path().join("boundary"); std::fs::File::create(&boundary).unwrap().set_len(100 * 1024 * 1024).unwrap();
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Core, id: None };
        let server = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("boundary offer expected") };
            let Message::FileOffer(offer) = env.message else { panic!("boundary offer expected") };
            assert_eq!(offer.size, 100 * 1024 * 1024);
            session.send(&Envelope::new("reject", "core", Some(env.id), Message::FileReject(nova_proto::FileReject { transfer_id: offer.transfer_id, code: "denied".into(), message: "no".into() }))).await.unwrap();
            for (_, mime) in cases {
                let Event::Message(env) = session.next().await.unwrap() else { panic!("offer expected") };
                let Message::FileOffer(offer) = env.message else { panic!("offer expected") };
                assert_eq!(offer.mime, mime);
                session.send(&Envelope::new("reject", "core", Some(env.id), Message::FileReject(nova_proto::FileReject { transfer_id: offer.transfer_id, code: "denied".into(), message: "no".into() }))).await.unwrap();
            }
        };
        let uploads = async {
            let error = client.send_file(&oversized, to.clone(), None, None, None, None, |_,_| panic!("progress on invalid file")).await.unwrap_err();
            assert!(matches!(error, nova_control_core::ClientError::InvalidInput(_)));
            let error = client.send_file(&boundary, to.clone(), None, None, None, None, |_,_| panic!("progress on rejected offer")).await.unwrap_err();
            assert_eq!(error, nova_control_core::ClientError::Core { code: "denied".into(), message: "no".into() });
            for (ext, _) in cases {
                let path = tmp.path().join(format!("file.{ext}"));
                let error = client.send_file(&path, to.clone(), None, None, None, None, |_,_| panic!("progress on rejected offer")).await.unwrap_err();
                assert_eq!(error, nova_control_core::ClientError::Core { code: "denied".into(), message: "no".into() });
            }
        };
        tokio::join!(uploads, server);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn upload_nonzero_bytes_and_failed_result() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let source = tmp.path().join("bytes.bin"); std::fs::write(&source, [0u8, 1, 2, 3, 254, 255, 255]).unwrap();
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Core, id: None };
        let server = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("offer") };
            let Message::FileOffer(offer) = env.message else { panic!("offer") }; let id = offer.transfer_id;
            session.send(&Envelope::new("accept", "core", Some(env.id), Message::FileAccept(nova_proto::FileAccept { transfer_id: id.clone(), offset: 0 }))).await.unwrap();
            let Event::Message(env) = session.next().await.unwrap() else { panic!("chunk") };
            let Message::FileChunk(chunk) = env.message else { panic!("chunk") };
            assert_eq!(chunk.data, "AAECA/7//w=="); assert_eq!(chunk.offset, 0);
            session.send(&Envelope::new("ack", "core", Some(env.id), Message::FileAck(nova_proto::FileAck { transfer_id: id.clone(), offset: 7 }))).await.unwrap();
            let Event::Message(env) = session.next().await.unwrap() else { panic!("done") };
            assert!(matches!(env.message, Message::FileDone(_)));
            session.send(&Envelope::new("result", "core", Some(env.id), Message::FileResult(nova_proto::FileResult { transfer_id: id, ok: false, path: None, error: Some("bad hash".into()) }))).await.unwrap();
        };
        let upload = async {
            assert_eq!(client.send_file(&source, to, None, None, None, None, |_,_| {}).await.unwrap_err(), nova_control_core::ClientError::Protocol("bad hash".into()));
        };
        tokio::join!(upload, server);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn receive_published_despite_sidecar_error_and_restart_stale_offer() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id:"control".into(), role:"control".into(), nonce:contact.hello.nonce.clone(), core_addrs:vec![addr.to_string()], ca_cert:hex(ca.cert_der()), client_cert:hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let files = tmp.path().join("inbox");
        let client = ControlClient::connect_with_config(tmp.path(), nova_control_core::ClientConfig { files_dir:Some(files.clone()), ..Default::default() }).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        let hash: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b"hello").as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let offer = nova_proto::FileOffer { transfer_id:"publish".into(), name:"hello.txt".into(), size:5, sha256:hash, mime:"text/plain".into(), from:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None }, to:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some("control".into()) }, path:None, conversation:None, session:None, note:None };
        session.send(&Envelope::new("offer", "core", None, Message::FileOffer(offer.clone()))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(ref a) if a.offset == 0)));
        session.send(&Envelope::new("chunk", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"publish".into(), offset:0, data:"aGVsbG8=".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAck(ref a) if a.offset == 5)));
        let side = files.join(".nova-publish.novapart.json");
        std::fs::remove_file(&side).unwrap();
        std::fs::create_dir(&side).unwrap();
        session.send(&Envelope::new("done", "core", None, Message::FileDone(nova_proto::FileDone { transfer_id:"publish".into() }))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("expected result") };
        assert_eq!(reply.r#ref.as_deref(), Some("done"));
        assert!(matches!(reply.message, Message::FileResult(ref r) if r.ok && r.path.as_deref() == files.join("hello.txt").to_str() && r.error.is_none()));
        assert_eq!(std::fs::read(files.join("hello.txt")).unwrap(), b"hello");
        assert_eq!(client.received_files_snapshot().len(), 1);
        std::fs::remove_dir(&side).unwrap();
        std::fs::write(&side, serde_json::to_vec(&offer).unwrap()).unwrap();
        assert!(!files.join(".nova-publish.novapart").exists());
        session.send(&Envelope::new("again", "core", None, Message::FileOffer(offer))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if env.r#ref.as_deref() == Some("again") && matches!(env.message, Message::FileAccept(ref a) if a.offset == 0)));
        assert_eq!(std::fs::metadata(files.join(".nova-publish.novapart")).unwrap().len(), 0);
        assert_eq!(std::fs::read(files.join("hello.txt")).unwrap(), b"hello");
    }).await.expect("test timed out");
}

#[tokio::test]
async fn receive_evicts_idle_and_cleans_old_orphans() {
    tokio::time::timeout(Duration::from_secs(1800), async {
        let tmp = tempfile::tempdir().unwrap();
        let files = tmp.path().join("inbox");
        std::fs::create_dir(&files).unwrap();
        for name in [".nova-old.novapart", ".nova-old.novapart.json", ".nova-new.novapart", "ordinary.novapart"] {
            let file = std::fs::File::create(files.join(name)).unwrap();
            if name.contains("old") || name.starts_with("ordinary") {
                file.set_modified(SystemTime::now() - Duration::from_secs(25 * 60 * 60)).unwrap();
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id:"control".into(), role:"control".into(), nonce:contact.hello.nonce.clone(), core_addrs:vec![addr.to_string()], ca_cert:hex(ca.cert_der()), client_cert:hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect_with_config(tmp.path(), nova_control_core::ClientConfig { files_dir:Some(files.clone()), ..Default::default() }).await.unwrap();
        assert!(!files.join(".nova-old.novapart").exists());
        assert!(!files.join(".nova-old.novapart.json").exists());
        assert!(files.join(".nova-new.novapart").exists());
        assert!(files.join("ordinary.novapart").exists());
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        tokio::time::pause();
        let hash: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b"hello").as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let mut offer = nova_proto::FileOffer { transfer_id:"idle0".into(), name:"hello.txt".into(), size:5, sha256:hash, mime:"text/plain".into(), from:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None }, to:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some("control".into()) }, path:None, conversation:None, session:None, note:None };
        for i in 0..4 {
            offer.transfer_id = format!("idle{i}");
            session.send(&Envelope::new(format!("offer{i}"), "core", None, Message::FileOffer(offer.clone()))).await.unwrap();
            assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(ref a) if a.offset == 0)));
        }
        session.send(&Envelope::new("chunk", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"idle0".into(), offset:0, data:"aGU=".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAck(ref a) if a.offset == 2)));
        drop(session);
        tokio::time::advance(Duration::from_secs(601)).await;
        tokio::time::resume();
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(20), listener.accept()).await.unwrap().unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        offer.transfer_id = "new-transfer".into();
        session.send(&Envelope::new("new", "core", None, Message::FileOffer(offer.clone()))).await.unwrap();
        let response = loop { if let Event::Message(env) = session.next().await.unwrap() { if env.r#ref.as_deref() == Some("new") { break env; } } };
        assert!(matches!(response.message, Message::FileAccept(ref a) if a.offset == 0), "unexpected response: {response:?}");
        offer.transfer_id = "idle0".into();
        session.send(&Envelope::new("resume", "core", None, Message::FileOffer(offer))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(ref a) if a.offset == 2)));
        assert_eq!(std::fs::read(files.join(".nova-idle0.novapart")).unwrap(), b"he");
        assert!(client.received_files_snapshot().is_empty());
    }).await.expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receive_pipelined_chunk_then_done_in_order() {
    tokio::time::timeout(Duration::from_secs(90), async {
      for _ in 0..20 {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move { pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap() });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let files = tmp.path().join("inbox");
        let client = ControlClient::connect_with_config(tmp.path(), nova_control_core::ClientConfig { files_dir: Some(files.clone()), ..Default::default() }).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        let data = vec![0u8; 256 * 1024];
        let hash: String = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &data).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let offer = nova_proto::FileOffer { transfer_id:"pipeline".into(), name:"pipeline.bin".into(), size:data.len() as u64, sha256:hash, mime:"application/octet-stream".into(), from:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None }, to:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some("control".into()) }, path:None, conversation:None, session:None, note:None };
        session.send(&Envelope::new("offer", "core", None, Message::FileOffer(offer))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(ref a) if a.offset == 0)));
        let mut encoded = "A".repeat(data.len() / 3 * 4);
        encoded.push_str("AA==");
        session.send(&Envelope::new("chunk", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"pipeline".into(), offset:0, data:encoded }))).await.unwrap();
        session.send(&Envelope::new("done", "core", None, Message::FileDone(nova_proto::FileDone { transfer_id:"pipeline".into() }))).await.unwrap();
        let Event::Message(ack) = session.next().await.unwrap() else { panic!("expected acknowledgement") };
        assert_eq!(ack.r#ref.as_deref(), Some("chunk"));
        assert!(matches!(ack.message, Message::FileAck(ref ack) if ack.offset == data.len() as u64));
        let Event::Message(result) = session.next().await.unwrap() else { panic!("expected result") };
        assert_eq!(result.r#ref.as_deref(), Some("done"));
        assert!(matches!(result.message, Message::FileResult(ref result) if result.ok && result.path.as_deref() == files.join("pipeline.bin").to_str()));
        assert_eq!(std::fs::read(files.join("pipeline.bin")).unwrap(), data);
        assert_eq!(client.received_files_snapshot().len(), 1);
      }
    }).await.expect("test timed out");
}

#[tokio::test]
async fn receive_files_verify_and_preserve_existing() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let files = tmp.path().join("inbox");
        std::fs::create_dir(&files).unwrap();
        let client = ControlClient::connect_with_config(tmp.path(), nova_control_core::ClientConfig { files_dir: Some(files.clone()), ..Default::default() }).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let original = files.join("report.txt");
        std::fs::write(&original, b"existing").unwrap();
        let data = vec![0u8; 600 * 1024];
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &data);
        let hash: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let from = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Node, id: Some("node1".into()) };
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Control, id: Some("control".into()) };
        let mut updates = client.subscribe_received_files();
        assert!(client.received_files_snapshot().is_empty());
        for corrupt in [false, true] {
            let id = if corrupt { "bad" } else { "good" };
            let offer = nova_proto::FileOffer { transfer_id: id.into(), name: "report.txt".into(), size: data.len() as u64, sha256: if corrupt { "0".repeat(64) } else { hash.clone() }, mime: "text/plain".into(), from: from.clone(), to: to.clone(), path: None, conversation: None, session:None, note:None };
            session.send(&Envelope::new(format!("offer-{id}"), "core", None, Message::FileOffer(offer))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("accept expected") };
            assert_eq!(reply.r#ref.as_deref(), Some(format!("offer-{id}").as_str()));
            assert!(matches!(reply.message, Message::FileAccept(ref a) if a.transfer_id == id && a.offset == 0));
            let mut offset = 0u64;
            for size in [256 * 1024usize, 256 * 1024, 88 * 1024] {
                let mut encoded = "A".repeat(size / 3 * 4);
                match size % 3 { 1 => encoded.push_str("AA=="), 2 => encoded.push_str("AAA="), _ => {} }
                let request = format!("chunk-{id}-{offset}");
                session.send(&Envelope::new(&request, "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id: id.into(), offset, data: encoded }))).await.unwrap();
                offset += size as u64;
                let Event::Message(reply) = session.next().await.unwrap() else { panic!("ack expected") };
                assert_eq!(reply.r#ref.as_deref(), Some(request.as_str()));
                assert!(matches!(reply.message, Message::FileAck(ref ack) if ack.transfer_id == id && ack.offset == offset));
            }
            session.send(&Envelope::new(format!("done-{id}"), "core", None, Message::FileDone(nova_proto::FileDone { transfer_id: id.into() }))).await.unwrap();
            let Event::Message(reply) = session.next().await.unwrap() else { panic!("result expected") };
            assert_eq!(reply.r#ref.as_deref(), Some(format!("done-{id}").as_str()));
            let Message::FileResult(result) = reply.message else { panic!("result expected") };
            assert_eq!(result.ok, !corrupt);
            if corrupt {
                assert_eq!(result.error.as_deref(), Some("El archivo llegó dañado"));
                assert_eq!(result.path, None);
                assert!(!files.join("report (2).txt").exists());
                assert_eq!(client.received_files_snapshot().len(), 1);
            } else {
                let output = files.join("report (1).txt");
                assert_eq!(result.path.as_deref(), Some(output.to_str().unwrap()));
                assert_eq!(std::fs::read(&output).unwrap(), data);
                updates.changed().await.unwrap();
                let snapshot = client.received_files_snapshot();
                assert_eq!(snapshot.len(), 1);
                let entry = &snapshot[0];
                assert_eq!(entry.transfer_id, id); assert_eq!(entry.name, "report.txt"); assert_eq!(entry.mime, "text/plain");
                assert_eq!(entry.size, data.len() as u64); assert_eq!(entry.path, output); assert_eq!(entry.from, from);
                assert!(entry.received_at > 0);
            }
        }
        assert_eq!(std::fs::read(original).unwrap(), b"existing");
        assert_eq!(std::fs::read_dir(&files).unwrap().count(), 2);
    }).await.expect("test timed out");
}

#[tokio::test]
async fn receive_without_directory_rejects_offer() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let client = ControlClient::connect(tmp.path()).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let offer = nova_proto::FileOffer { transfer_id:"disabled".into(), name:"x".into(), size:0, sha256:"0".repeat(64), mime:"text/plain".into(), from:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None }, to:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some("control".into()) }, path:Some("/tmp/ignored".into()), conversation:None, session:None, note:None };
        session.send(&Envelope::new("offer", "core", None, Message::FileOffer(offer))).await.unwrap();
        let Event::Message(reply) = session.next().await.unwrap() else { panic!("reject expected") };
        assert_eq!(reply.r#ref.as_deref(), Some("offer"));
        assert!(matches!(reply.message, Message::FileReject(ref r) if r.transfer_id == "disabled" && r.message == "Este dispositivo no acepta archivos"));
        assert!(client.received_files_snapshot().is_empty());
    }).await.expect("test timed out");
}

#[tokio::test]
async fn receive_resumes_rejects_bad_chunks_and_cancels() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = Ca::generate(now).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_server(&["127.0.0.1".into()], &key, now).unwrap();
        let tls = nova_pki::server_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let acceptor = Acceptor::new(tls, ca.cert_der().to_vec(), Config::new("core"), Arc::new(|_| CertStatus::Valid));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path = tmp.path().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| { let _ = tx.send(a); }).await.unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "control", App::Control.role(), now).unwrap();
        let bundle = Bundle { node_id: "control".into(), role: "control".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec![addr.to_string()], ca_cert: hex(ca.cert_der()), client_cert: hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        pairing.await.unwrap();
        let files = tmp.path().join("inbox");
        std::fs::create_dir(&files).unwrap();
        let client = ControlClient::connect_with_config(tmp.path(), nova_control_core::ClientConfig { files_dir: Some(files.clone()), ..Default::default() }).await.unwrap();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));


        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b"hello");
        let hash: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let offer = nova_proto::FileOffer { transfer_id:"resume".into(), name:"hello.txt".into(), size:5, sha256:hash, mime:"text/plain".into(), from:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Core, id:None }, to:nova_proto::FileParty { kind:nova_proto::FilePartyKind::Control, id:Some("control".into()) }, path:None, conversation:None, session:None, note:None };
        session.send(&Envelope::new("offer1", "core", None, Message::FileOffer(offer.clone()))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(ref a) if a.offset == 0)));
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(files.join(".nova-resume.novapart.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        session.send(&Envelope::new("bad", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"resume".into(), offset:0, data:"%%%!".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if env.r#ref.as_deref() == Some("bad") && matches!(env.message, Message::FileReject(_))));
        #[cfg(unix)] {
            let part = files.join(".nova-resume.novapart");
            std::fs::rename(&part, files.join("held-part")).unwrap();
            std::fs::write(&part, b"decoy").unwrap();
        }
        session.send(&Envelope::new("first", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"resume".into(), offset:0, data:"aGU=".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAck(ref a) if a.offset == 2)));
        #[cfg(unix)] {
            let part = files.join(".nova-resume.novapart");
            assert_eq!(std::fs::read(&part).unwrap(), b"decoy");
            assert_eq!(std::fs::read(files.join("held-part")).unwrap(), b"he");
            std::fs::remove_file(&part).unwrap();
            std::fs::rename(files.join("held-part"), part).unwrap();
        }
        assert!(std::fs::read_dir(&files).unwrap().any(|e| e.unwrap().path().extension().is_some_and(|e| e == "novapart")));
        drop(session);
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        for _ in 0..6 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
        session.send(&Envelope::new("offer2", "core", None, Message::FileOffer(offer.clone()))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if env.r#ref.as_deref() == Some("offer2") && matches!(env.message, Message::FileAccept(ref a) if a.offset == 2)));
        session.send(&Envelope::new("wrong", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"resume".into(), offset:0, data:"aGU=".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileReject(_))));
        assert!(client.received_files_snapshot().is_empty());
        session.send(&Envelope::new("second", "core", None, Message::FileChunk(nova_proto::FileChunk { transfer_id:"resume".into(), offset:2, data:"bGxv".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAck(ref a) if a.offset == 5)));
        session.send(&Envelope::new("done", "core", None, Message::FileDone(nova_proto::FileDone { transfer_id:"resume".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileResult(ref r) if r.ok)));
        assert_eq!(std::fs::read(files.join("hello.txt")).unwrap(), b"hello");
        assert_eq!(client.received_files_snapshot().len(), 1);
        let mut second = offer; second.transfer_id = "cancel".into(); second.name = "cancel.txt".into();
        session.send(&Envelope::new("cancel-offer", "core", None, Message::FileOffer(second))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::FileAccept(_))));
        session.send(&Envelope::new("cancel-request", "core", None, Message::FileCancel(nova_proto::FileCancel { transfer_id:"cancel".into(), reason:"stop".into() }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if env.r#ref.as_deref() == Some("cancel-request") && matches!(env.message, Message::FileResult(ref r) if !r.ok && r.error.as_deref() == Some("cancelado"))));
        assert_eq!(client.received_files_snapshot().len(), 1);
        assert_eq!(std::fs::read_dir(files).unwrap().count(), 1);
    }).await.expect("test timed out");
}
