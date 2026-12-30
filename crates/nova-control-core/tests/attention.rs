#![cfg(unix)]
use futures_util::StreamExt;
use nova_control_core::{pair, ChatEvent, ClientError, ConnState, ControlClient};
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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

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
        store.set_setting("approvals.device.control", "1").unwrap();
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
                question: None,
                options: None,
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
        // Replace the resolved item while the client cannot receive change events.
        let (replacement, _) = store.upsert_attention(&Attention {
            id: 0, node: "control".into(), session: "s".into(), kind: "needs_you".into(),
            title: "new question".into(), cwd: "/".into(), detail: None,
            question_id: Some("new-question".into()), question: None, options: None, since: now + 1,
            created_at: now + 1, updated_at: now + 1, resolved_at: None, resolution: None,
        }).unwrap();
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
        assert_eq!(change.counts.attention, 1);
        assert!(change.item.is_none());
        let snapshot = client.attention_list(false).await.unwrap();
        assert_eq!(snapshot.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![replacement.id]);
        assert_ne!(replacement.id, item.id);

        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"tool_execution_start","toolName":"search"}), serde_json::json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hel"}}), serde_json::json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            let last: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n",serde_json::json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hello"}})).as_bytes()).await.unwrap();
        });
        let mut chat = client.ask("hello", None).await;
        assert_eq!(chat.next().await, Some(ChatEvent::Tool { name: "search".into() }));
        assert_eq!(chat.next().await, Some(ChatEvent::Delta { text: "hel".into() }));
        assert_eq!(chat.next().await, Some(ChatEvent::Final { text: "hello".into(), aborted: false }));
        assert_eq!(chat.next().await, None);
        fake_task.await.unwrap();
        let mut oversized = client.ask(&"x".repeat(48 * 1024 + 1), None).await;
        assert!(matches!(oversized.next().await, Some(ChatEvent::Error { code, .. }) if code == "invalid"));
        assert_eq!(oversized.next().await, None);
        assert!(matches!(client.session_list("missing").await, Err(ClientError::Core { .. })));
        let key = nova_pki::PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "node", nova_pki::Role::Node, now).unwrap();
        store.insert_node(&Node { id: "node".into(), display_name: "node".into(), parent_id: None, os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: key.spki_fingerprint(), role: Role::Node, status: NodeStatus::Offline, bound_at: now, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.insert_certificate(&Certificate { serial: cert.serial.clone(), node_id: "node".into(), role: Role::Node, fingerprint: key.spki_fingerprint(), bundle_sent_at: Some(now), not_before: cert.not_before, not_after: cert.not_after, revoked_at: None, revoke_reason: None }).unwrap();
        let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let dial = nova_link::Dialer::new(addr.to_string(), "127.0.0.1", std::sync::Arc::new(tls), nova_link::Config::new("node"));
        let hello = nova_proto::Hello { node_id: "node".into(), client_version: "1".into(), protocol_version: 1, os: "linux".into(), child_nodes: vec![], protocol_minor: nova_proto::PROTOCOL_MINOR, app: None, capabilities: None };
        let (mut node, _) = dial.connect(&hello, Some(1)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async { while store.get_node("node").unwrap().status != NodeStatus::Online { tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
        let node_task = tokio::spawn(async move {
            for index in 0..9 {
                let nova_link::Event::Message(request) = node.next().await.unwrap() else { panic!("expected node request") };
                use nova_proto::*;
                let response = match (index, request.message) {
                    (0, Message::SessionList(_)) => Message::SessionListResult(SessionListResult { sessions: vec![SessionInfo { id: "s".into(), title: "title".into(), cwd: "/tmp".into(), state: "idle".into(), since: serde_json::json!(42) }] }),
                    (1, Message::SessionRead(r)) => { assert_eq!((r.session.as_str(),r.since_seq,r.max), ("s",Some(2),Some(3))); Message::SessionReadResult(SessionReadResult { state:"idle".into(),seq:2,records:vec![],questions:vec![] }) },
                    (2, Message::SessionSend(r)) => { assert_eq!((r.session.as_str(),r.message.as_str()),("s","hi")); Message::SessionSendResult(SessionSendResult { accepted:true }) },
                    (3..=6, Message::SessionAnswer(r)) => { assert_eq!((r.session.as_str(),r.question.as_str()),("s","q")); let expected = match index { 3 => (Some(true),None,None), 4 => (Some(false),None,None), 5 => (None,Some("answer"),None), _ => (None,None,Some(true)) }; assert_eq!((r.confirmed,r.value.as_deref(),r.cancelled),expected); Message::SessionAnswerResult(SessionAnswerResult { ok:true }) },
                    (7, Message::SessionOpen(r)) => { assert_eq!((r.cwd.as_str(),r.title.as_deref(),r.prompt.as_deref()),("/tmp",Some("title"),Some("prompt"))); Message::SessionOpenResult(SessionOpenResult { session:"new".into() }) },
                    (8, Message::SessionClose(r)) => { assert_eq!(r.session,"s"); Message::SessionCloseResult(SessionCloseResult { ok:true }) },
                    other => panic!("unexpected request {other:?}"),
                };
                node.send(&Envelope::new(format!("node-reply-{index}"), "node", Some(request.id), response)).await.unwrap();
            }
        });
        let sessions = client.session_list("node").await.unwrap();
        assert_eq!(sessions.sessions.len(), 1);
        assert_eq!(sessions.sessions[0].id, "s");
        assert_eq!(client.session_read("node", "s", Some(2), Some(3)).await.unwrap().seq, 2);
        assert!(client.session_send("node", "s", "hi").await.unwrap().accepted);
        for answer in [nova_control_core::Answer::Yes, nova_control_core::Answer::No, nova_control_core::Answer::Value("answer".into()), nova_control_core::Answer::Cancel] { assert!(client.session_answer("node", "s", "q", answer).await.unwrap().ok); }
        assert_eq!(client.session_open("node", "/tmp", Some("title".into()), Some("prompt".into())).await.unwrap().session, "new");
        assert!(client.session_close("node", "s").await.unwrap().ok);
        node_task.await.unwrap();
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), serde_json::json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"model failed"}}), serde_json::json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{event}\n").as_bytes()).await.unwrap(); }
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        let mut chat = client.ask("error", None).await;
        assert!(matches!(chat.next().await, Some(ChatEvent::Error { code, .. }) if code == "model"));
        assert_eq!(chat.next().await, None);
        fake_task.await.unwrap();
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n",serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            let _ = started_tx.send(());
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let mut chats = Vec::new();
        for _ in 0..4 { chats.push(client.ask("wait", None).await); }
        started_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(client.attention_list(false).await.is_ok(), "queued chats must not consume request slots");
        drop(chats);
        let list = tokio::time::timeout(Duration::from_secs(2), client.attention_list(false)).await.expect("attention immediately after abandoning chats");
        assert!(list.is_ok(), "abandoned chats must free all slots: {list:?}");
        fake_task.abort();
        let (brain, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(brain);
        server.set_brain_for_test(nova_core::brain::client::BrainClient::new(r, w));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n",serde_json::json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            let _ = started_tx.send(());
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let mut chat = client.ask("wait", None).await;
        started_rx.await.unwrap();
        server.shutdown().await;
        assert!(matches!(chat.next().await, Some(ChatEvent::Error { code, .. }) if code == "offline"));
        assert_eq!(chat.next().await, None);
        fake_task.abort();
        let _: SocketAddr = addr;
    })
    .await
    .unwrap();
}
