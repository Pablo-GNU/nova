#![cfg(unix)]
use nova_control_core::{pair, ClientError, ConnState, ControlClient};
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{Attention, Certificate, Node, NodeStatus, Role, Store},
};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::Ca;
use std::{
    net::SocketAddr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

async fn wait_connected(rx: &mut tokio::sync::watch::Receiver<ConnState>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if matches!(*rx.borrow_and_update(), ConnState::Connected) {
                break;
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn real_core_attention_and_restart() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let tmp = tempfile::tempdir().unwrap();
        let core = tmp.path().join("core");
        let control = tmp.path().join("control");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        init::init(&core, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&core.join("ca")).unwrap();
        let store = Store::open(core.join("core.db")).unwrap();
        let server = serve::start(Config {
            state_dir: core.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let addr = server.local_addr;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let path = control.clone();
        let pairing = tokio::spawn(async move {
            pair(&path, "127.0.0.1:0".parse().unwrap(), "control", |a| {
                let _ = tx.send(a);
            })
            .await
            .unwrap()
        });
        let announcement = rx.await.unwrap();
        let mut contact = connect(&announcement.endpoint, None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca
            .issue_client(&csr, "control", App::Control.role(), now)
            .unwrap();
        store
            .insert_node(&Node {
                id: "control".into(),
                display_name: "control".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: announcement.fingerprint.clone(),
                role: Role::Control,
                status: NodeStatus::Offline,
                bound_at: now,
                last_seen: None,
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        store
            .insert_certificate(&Certificate {
                serial: cert.serial.clone(),
                node_id: "control".into(),
                role: Role::Control,
                fingerprint: announcement.fingerprint,
                bundle_sent_at: Some(now),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let bundle = Bundle {
            node_id: "control".into(),
            role: "control".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec![addr.to_string()],
            ca_cert: hex(ca.cert_der()),
            client_cert: hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        pairing.await.unwrap();
        let (item, _) = store
            .upsert_attention(&Attention {
                id: 0,
                node: "control".into(),
                session: "s".into(),
                kind: "needs_you".into(),
                title: "title".into(),
                cwd: "/".into(),
                detail: None,
                question_id: None,
                since: now,
                created_at: now,
                updated_at: now,
                resolved_at: None,
                resolution: None,
            })
            .unwrap();
        let client = ControlClient::connect(&control).await.unwrap();
        let mut state = client.connection_state();
        let mut changes = client.subscribe_attention();
        wait_connected(&mut state).await;
        let list = client.attention_list(false).await.unwrap();
        assert_eq!(list.counts.attention, 1);
        assert_eq!(list.items.len(), 1);
        client
            .attention_resolve(item.id, None, false)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let change = changes.recv().await.unwrap();
                if change.item.as_ref().is_some_and(|i| i.id == item.id) {
                    assert_eq!(change.counts.attention, 0);
                    break;
                }
            }
        })
        .await
        .unwrap();
        server.shutdown().await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if !matches!(*state.borrow_and_update(), ConnState::Connected) {
                    break;
                }
                state.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            client.attention_list(false).await,
            Err(ClientError::Offline) | Err(ClientError::Timeout)
        ));
        while changes.try_recv().is_ok() {}
        let server = serve::start(Config {
            state_dir: core,
            listen: addr,
        })
        .await
        .unwrap();
        wait_connected(&mut state).await;
        let change = tokio::time::timeout(Duration::from_secs(10), changes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(change.counts.attention, 0);
        assert!(change.item.is_none());
        server.shutdown().await;
        let _: SocketAddr = addr;
    })
    .await
    .unwrap();
}
