use nova_control_core::{pair, ChatEvent, ChatPush, ConnState, ControlClient};
use futures_util::StreamExt;
use nova_link::{Acceptor, CertStatus, Config, Event, HelloPolicy};
use nova_pair::{connect, hex, App, Bundle};
use nova_pki::{Ca, PkiKey};
use nova_proto::{ControlChatOrigin, ControlChatPush, ControlChatPushKind, Envelope, Message};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

#[tokio::test]
async fn fake_core_push_and_presence() {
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
        let mut pushes = client.subscribe_chat_push();
        let mut turns = client.subscribe_turns();
        let mut conversations = client.subscribe_conversation();
        let (tcp, _) = listener.accept().await.unwrap();
        let mut session = acceptor.accept(tcp).await.unwrap();
        session.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        let Event::Message(desktop_list) = session.next().await.unwrap() else { panic!("expected desktop list") };
        assert!(matches!(desktop_list.message, Message::ControlDesktopList(_)));
        let desktop = nova_proto::ControlDesktopChanged { pending: vec![nova_proto::ControlDesktopPending { request_id: 7, node: "n".into(), controller: "Nova".into(), expires_ms: 12345 }], active: vec![], queue: vec![] };
        let mut desktop_updates = client.subscribe_desktop();
        session.send(&Envelope::new("desktop-list", "core", Some(desktop_list.id), Message::ControlDesktopChanged(desktop.clone()))).await.unwrap();
        desktop_updates.changed().await.unwrap();
        assert_eq!(client.desktop_snapshot(), desktop);
        // Core dropped its empty changed push; the periodic list must repair the snapshot.
        let Event::Message(refresh) = tokio::time::timeout(Duration::from_secs(12), session.next()).await.expect("desktop refresh missing").unwrap() else { panic!("expected refresh") };
        assert!(matches!(refresh.message, Message::ControlDesktopList(_)));
        let empty = nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] };
        session.send(&Envelope::new("refresh", "core", Some(refresh.id), Message::ControlDesktopChanged(empty))).await.unwrap();
        desktop_updates.changed().await.unwrap();
        assert!(client.desktop_snapshot().pending.is_empty());
        session.send(&Envelope::new("desktop-again", "core", None, Message::ControlDesktopChanged(desktop.clone()))).await.unwrap();
        desktop_updates.changed().await.unwrap();
        let (answer, ()) = tokio::join!(client.desktop_answer(7, true), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected desktop answer") };
            assert_eq!(request.message, Message::ControlDesktopAnswer(nova_proto::ControlDesktopAnswer { request_id: 7, accept: true }));
            session.send(&Envelope::new("desktop-answer", "core", Some(request.id), Message::ControlDesktopChanged(nova_proto::ControlDesktopChanged { pending: vec![], active: vec![], queue: vec![] }))).await.unwrap();
        });
        answer.unwrap();
        assert!(client.desktop_snapshot().pending.is_empty());
        let mut state = client.connection_state();
        while !matches!(*state.borrow_and_update(), ConnState::Connected) { state.changed().await.unwrap(); }
        session.send(&Envelope::new("push", "core", None, Message::ControlChatPush(ControlChatPush { chat_id: "id".into(), kind: ControlChatPushKind::Delta, text: Some("hi".into()), aborted: None, code: None, message: None, origin: ControlChatOrigin::Nova, asks: None }))).await.unwrap();
        assert_eq!(pushes.recv().await.unwrap(), ChatPush { chat_id: "id".into(), event: ChatEvent::Delta { text: "hi".into() }, origin: "nova".into(), asks: None });
        let asks = vec![nova_proto::PushAsk { node: "n".into(), session: "s".into(), question_id: "q".into(), title: "¿Cuál?".into(), options: vec![" rojo ".into(), "azúl 🐈".into()], attention_id: 42 }];
        session.send(&Envelope::new("final", "core", None, Message::ControlChatPush(ControlChatPush { chat_id: "id".into(), kind: ControlChatPushKind::Final, text: Some("choose".into()), aborted: Some(false), code: None, message: None, origin: ControlChatOrigin::Nova, asks: Some(asks.clone()) }))).await.unwrap();
        let final_push = pushes.recv().await.unwrap();
        assert_eq!(final_push, ChatPush { chat_id: "id".into(), event: ChatEvent::Final { text: "choose".into(), aborted: false }, origin: "nova".into(), asks: Some(asks) });
        use nova_proto::{ControlTurnEvent, ControlTurnEventKind, ControlTextReply, ControlTextReplyKind};
        for kind in [ControlTurnEventKind::Queued, ControlTurnEventKind::Started] {
            let event = ControlTurnEvent { conversation_id: None, turn_id: 42, origin: "control".into(), kind, text: None, tool: None, aborted: None, code: None, message: None, position: None };
            session.send(&Envelope::new("turn", "core", None, Message::ControlTurnEvent(event.clone()))).await.unwrap();
            assert_eq!(turns.recv().await.unwrap(), event);
        }
        let change = nova_proto::ControlConversationChanged { id: "active".into(), messages: vec![serde_json::json!({"role":"assistant","text":"hi"})], origin: Some("control".into()) };
        let invalid = nova_proto::ControlConversationChanged { id: String::new(), ..change.clone() };
        session.send(&Envelope::new("invalid-change", "core", None, Message::ControlConversationChanged(invalid))).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), conversations.recv()).await.is_err());
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::Error(_)) && env.r#ref.as_deref() == Some("invalid-change")));
        session.send(&Envelope::new("change", "core", None, Message::ControlConversationChanged(change.clone()))).await.unwrap();
        assert_eq!(conversations.recv().await.unwrap(), change);
        let history = nova_proto::ControlConversationHistoryResult { id: "active".into(), messages: change.messages.clone(), last_turn_id: 42, running_turn_id: None };
        let (actual, ()) = tokio::join!(client.conversation_history(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected history request") };
            assert!(matches!(request.message, Message::ControlConversationHistory(_)));
            session.send(&Envelope::new("history", "core", Some(request.id), Message::ControlConversationHistoryResult(history.clone()))).await.unwrap();
        });
        assert_eq!(actual.unwrap(), history);
        session.send(&Envelope::new("unknown", "core", None, Message::Unknown(nova_proto::UnknownMessage { type_name: "control.future.push".into(), payload: serde_json::json!({}) }))).await.unwrap();
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::Error(_)) && env.r#ref.as_deref() == Some("unknown")));
        let mut chat = client.ask_with_turns("hello", None).await;
        let Event::Message(request) = session.next().await.unwrap() else { panic!("expected input") };
        assert!(matches!(request.message, Message::ControlTextInput(_)));
        session.send(&Envelope::new("reply", "core", Some(request.id.clone()), Message::ControlTextReply(ControlTextReply { r#ref: request.id, turn_id: Some(42), kind: ControlTextReplyKind::Final, text: Some("hi".into()), tool: None, aborted: Some(false), code: None, message: None }))).await.unwrap();
        let item = chat.next().await.unwrap();
        assert_eq!(item.turn_id, Some(42));
        assert_eq!(item.event, ChatEvent::Final { text: "hi".into(), aborted: false });
        assert!(chat.next().await.is_none());
        client.cancel_turn(42).await.unwrap();
        let cancellation = session.next().await.unwrap();
        assert!(matches!(&cancellation, Event::Message(env) if matches!(env.message, Message::ControlTextCancel(ref c) if c.turn_id == Some(42) && c.r#ref.is_empty()) && env.r#ref.is_none()), "{cancellation:?}");
        client.presence(true).await;
        assert!(matches!(session.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlPresence(ref p) if p.active)));
    }).await.unwrap();
}
