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
