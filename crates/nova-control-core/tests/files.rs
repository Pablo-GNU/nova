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

        let mut updates = client.subscribe_outgoing();
        assert!(client.outgoing_snapshot().is_empty());
        let first = FileStatus { transfer_id: "one".into(), state: "pending".into(), path: None, error: None };
        session.send(&Envelope::new("status", "core", None, Message::FileStatus(first.clone()))).await.unwrap();
        updates.changed().await.unwrap();
        assert_eq!(client.outgoing_snapshot(), vec![first]);
        let second = FileStatus { transfer_id: "one".into(), state: "delivered".into(), path: Some("/saved".into()), error: None };
        session.send(&Envelope::new("status2", "core", None, Message::FileStatus(second.clone()))).await.unwrap();
        updates.changed().await.unwrap();
        assert_eq!(client.outgoing_snapshot(), vec![second]);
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


        let source = tmp.path().join("document.PDF");
        std::fs::write(&source, vec![0u8; 600 * 1024]).unwrap();
        let to = nova_proto::FileParty { kind: nova_proto::FilePartyKind::Core, id: None };
        let progress = std::sync::Mutex::new(Vec::new());
        let server = async {
            let Event::Message(env) = session.next().await.unwrap() else { panic!("offer expected") };
            let Message::FileOffer(offer) = env.message else { panic!("offer expected") };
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
        let upload = client.send_file(&source, to.clone(), Some("/dest".into()), Some("conversation".into()), |done,total| progress.lock().unwrap().push((done,total)));
        let (result, id) = tokio::join!(upload, server);
        assert_eq!(result.unwrap(), id);
        let updates = progress.lock().unwrap(); assert_eq!(updates.last(), Some(&(600 * 1024, 600 * 1024)));
        assert!(updates.iter().all(|(done,total)| *done <= *total && *total == 600 * 1024));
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
            for _ in 0..5 { assert!(matches!(session.next().await.unwrap(), Event::Message(_))); }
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
            assert!(client.send_file(&source, to.clone(), None, None, |_,_| {}).await.is_err());
            let mut state = client.connection_state();
            loop { if matches!(*state.borrow(), nova_control_core::ConnState::Connected) { break; } state.changed().await.unwrap(); }
            client.send_file(&source, to, None, None, |done,total| progress.lock().unwrap().push((done,total))).await.unwrap()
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
            let error = client.send_file(&oversized, to.clone(), None, None, |_,_| panic!("progress on invalid file")).await.unwrap_err();
            assert!(matches!(error, nova_control_core::ClientError::InvalidInput(_)));
            let error = client.send_file(&boundary, to.clone(), None, None, |_,_| panic!("progress on rejected offer")).await.unwrap_err();
            assert_eq!(error, nova_control_core::ClientError::Core { code: "denied".into(), message: "no".into() });
            for (ext, _) in cases {
                let path = tmp.path().join(format!("file.{ext}"));
                let error = client.send_file(&path, to.clone(), None, None, |_,_| panic!("progress on rejected offer")).await.unwrap_err();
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
            assert_eq!(client.send_file(&source, to, None, None, |_,_| {}).await.unwrap_err(), nova_control_core::ClientError::Protocol("bad hash".into()));
        };
        tokio::join!(upload, server);
    }).await.expect("test timed out");
}
