use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{Certificate, Node, NodeStatus, Role, Store},
};
use nova_link::{Dialer, Event};
use nova_pki::{Ca, PkiKey};
use nova_proto::{Capabilities, ControlAttentionList, Envelope, Hello, Message};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[tokio::test]
async fn control_resolve_audits_actor() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(
                &key.csr_der().unwrap(),
                "control",
                nova_pki::Role::Control,
                now,
            )
            .unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "control".into(),
                display_name: "control".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: key.spki_fingerprint(),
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
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let item = nova_core::storage::Attention {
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
        };
        let (item, _) = store.upsert_attention(&item).unwrap();
        let server = serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("control"),
        );
        let hello = Hello {
            node_id: "control".into(),
            client_version: "1".into(),
            protocol_version: 1,
            os: "linux".into(),
            child_nodes: vec![],
            protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_out: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
        client
            .send(&Envelope::new(
                "resolve",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: item.id,
                    note: None,
                    dismiss: None,
                }),
            ))
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("resolve response")
            .unwrap();
        let Event::Message(reply) = reply else {
            panic!("expected reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("resolve"));
        assert!(matches!(
            reply.message,
            Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: true })
        ));
        assert_eq!(
            store.get_attention(item.id).unwrap().resolution.as_deref(),
            Some("resolved")
        );
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|entry| entry.actor == "control:control"
                && entry.action == "attention.resolve"
                && entry.outcome == "ok"));
        let audit_count = store.list_audit().unwrap().len();
        client
            .send(&Envelope::new(
                "again",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: item.id,
                    note: None,
                    dismiss: None,
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = client.next().await.unwrap() else {
            panic!("expected error")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("again"));
        assert!(matches!(
            reply.message,
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Invalid,
                ..
            })
        ));
        assert_eq!(store.list_audit().unwrap().len(), audit_count);
        let mut other = item.clone();
        other.id = 0;
        other.session = "other".into();
        other.resolved_at = None;
        other.resolution = None;
        let (other, _) = store.upsert_attention(&other).unwrap();
        client
            .send(&Envelope::new(
                "dismiss",
                "control",
                None,
                Message::ControlAttentionResolve(nova_proto::ControlAttentionResolve {
                    attention_id: other.id,
                    note: None,
                    dismiss: Some(true),
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = client.next().await.unwrap() else {
            panic!("expected dismiss result")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("dismiss"));
        assert!(matches!(
            reply.message,
            Message::ControlAttentionResolveResult(nova_proto::SessionCloseResult { ok: true })
        ));
        assert_eq!(
            store.get_attention(other.id).unwrap().resolution.as_deref(),
            Some("dismissed")
        );
        client
            .send(&Envelope::new(
                "text",
                "control",
                None,
                Message::ControlTextInput(nova_proto::ControlTextInput {
                    text: "hello".into(),
                    timeout_secs: None,
                }),
            ))
            .await
            .unwrap();
        let Event::Message(reply) = client.next().await.unwrap() else {
            panic!("expected unsupported")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("text"));
        assert!(matches!(
            reply.message,
            Message::Error(nova_proto::ErrorPayload {
                code: nova_proto::ErrorCode::Unsupported,
                ..
            })
        ));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn control_attention_list_returns_counts() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca = Ca::load(&dir.join("ca")).unwrap();
        let key = PkiKey::generate().unwrap();
        let cert = ca
            .issue_client(
                &key.csr_der().unwrap(),
                "control",
                nova_pki::Role::Control,
                now,
            )
            .unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "control".into(),
                display_name: "control".into(),
                parent_id: None,
                os: "linux".into(),
                user: "u".into(),
                host: "h".into(),
                fingerprint: key.spki_fingerprint(),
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
                fingerprint: key.spki_fingerprint(),
                bundle_sent_at: Some(now),
                not_before: cert.not_before,
                not_after: cert.not_after,
                revoked_at: None,
                revoke_reason: None,
            })
            .unwrap();
        let server = serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = Dialer::new(
            server.local_addr.to_string(),
            "127.0.0.1",
            Arc::new(tls),
            nova_link::Config::new("control"),
        );
        let hello = Hello {
            node_id: "control".into(),
            client_version: "1".into(),
            protocol_version: 1,
            os: "linux".into(),
            child_nodes: vec![],
            protocol_minor: nova_proto::PROTOCOL_MINOR,
            app: Some("control".into()),
            capabilities: Some(Capabilities {
                audio_out: Some(Default::default()),
                ..Default::default()
            }),
        };
        let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
        client
            .send(&Envelope::new(
                "list",
                "control",
                None,
                Message::ControlAttentionList(ControlAttentionList { all: None }),
            ))
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(2), client.next())
            .await
            .expect("attention list response")
            .unwrap();
        let Event::Message(reply) = reply else {
            panic!("expected reply")
        };
        assert_eq!(reply.r#ref.as_deref(), Some("list"));
        let Message::ControlAttentionListResult(result) = reply.message else {
            panic!("expected attention list result")
        };
        assert!(result.items.is_empty());
        assert_eq!(result.counts.attention, 0);
        server.shutdown().await;
    })
    .await
    .unwrap();
}
