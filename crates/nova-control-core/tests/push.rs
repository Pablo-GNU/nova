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
        let Event::Message(schedule_list) = session.next().await.unwrap() else { panic!("expected schedule list") };
        assert!(matches!(schedule_list.message, Message::ControlScheduleList(_)));
        let Event::Message(email_list) = session.next().await.unwrap() else { panic!("expected email list") };
        assert!(matches!(email_list.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_list) = session.next().await.unwrap() else { panic!("expected MCP list") };
        assert!(matches!(mcp_list.message, Message::ControlMcpList(_)));
        let Event::Message(secret_list) = session.next().await.unwrap() else { panic!("expected secret list") };
        assert!(matches!(secret_list.message, Message::ControlSecretList(_)));
        let entry = nova_proto::SecretEntry { name: "TOKEN".into(), destinations: vec![], created_at: 1, updated_at: 2, last_used_at: None, used_by: vec![] };
        let secret_result = |secrets| nova_proto::ControlSecretResult { ok: true, secrets: Some(secrets), secret: None, error: None };
        let mut secret_updates = client.subscribe_secrets();
        session.send(&Envelope::new("secret-push", "core", None, Message::ControlSecretChanged(nova_proto::ControlSecretChanged { secrets: vec![entry.clone()] }))).await.unwrap();
        secret_updates.changed().await.unwrap();
        session.send(&Envelope::new("secret-stale", "core", Some(secret_list.id), Message::ControlSecretResult(secret_result(vec![])))).await.unwrap();
        let (listed, ()) = tokio::join!(client.secret_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected secret list") };
            session.send(&Envelope::new("secret-result", "core", Some(request.id), Message::ControlSecretResult(secret_result(vec![entry.clone()])))).await.unwrap();
        });
        assert_eq!(listed.unwrap().secrets.unwrap(), vec![entry.clone()]);
        assert_eq!(client.secrets_snapshot().secrets, vec![entry.clone()]);
        let (stale, ()) = tokio::join!(client.secret_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected secret list") };
            session.send(&Envelope::new("new-secret-push", "core", None, Message::ControlSecretChanged(nova_proto::ControlSecretChanged { secrets: vec![] }))).await.unwrap();
            session.send(&Envelope::new("stale-secret-list", "core", Some(request.id), Message::ControlSecretResult(secret_result(vec![entry.clone()])))).await.unwrap();
        });
        assert!(stale.unwrap().ok);
        assert!(client.secrets_snapshot().secrets.is_empty());
        let (updated, ()) = tokio::join!(client.secret_upsert(true, "TOKEN".into(), Some("fake-value".into()), vec![]), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected upsert") };
            assert!(matches!(request.message, Message::ControlSecretUpsert(_)));
            session.send(&Envelope::new("secret-result", "core", Some(request.id), Message::ControlSecretResult(secret_result(vec![])))).await.unwrap();
        });
        assert!(updated.unwrap().ok);
        for (value, code, message, expected_code, expected_message) in [
            (Some("fake-value"), "already_exists", "Ya existe un secreto con ese nombre", "already_exists", "Ya existe un secreto con ese nombre"),
            (Some("fake-value"), "fake-value", "invalid", "secret_error", "No se pudo guardar el secreto"),
            (Some("fake-value"), "invalid", "echo fake-value", "secret_error", "No se pudo guardar el secreto"),
            (None, "already_exists", "Ya existe un secreto con ese nombre", "already_exists", "Ya existe un secreto con ese nombre"),
            (Some(""), "invalid", "invalid input", "invalid", "invalid input"),
        ] {
            let (response, ()) = tokio::join!(client.secret_upsert(true, "TOKEN".into(), value.map(str::to_owned), vec![]), async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected upsert") };
                assert!(matches!(request.message, Message::ControlSecretUpsert(_)));
                let result = nova_proto::ControlSecretResult { ok: false, secrets: None, secret: None, error: Some(nova_proto::ScheduleError { code: code.into(), message: message.into() }) };
                session.send(&Envelope::new("refused", "core", Some(request.id), Message::ControlSecretResult(result))).await.unwrap();
            });
            let response = response.unwrap();
            assert!(!response.ok);
            let error = response.error.unwrap();
            assert_eq!(error.code, expected_code);
            assert_eq!(error.message, expected_message);
            if expected_code == "secret_error" { assert!(!format!("{error:?}").contains("fake-value")); }
        }
        for (value, message, echoed) in [
            (Some("fake-value"), "Ya existe un secreto con ese nombre", false),
            (Some("fake-value"), "echo fake-value", true),
            (Some("invalid"), "other", true),
            (None, "Ya existe un secreto con ese nombre", false),
            (Some(""), "invalid input", false),
        ] {
            let (response, ()) = tokio::join!(client.secret_upsert(true, "TOKEN".into(), value.map(str::to_owned), vec![]), async {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected upsert") };
                session.send(&Envelope::new("refused-error", "core", Some(request.id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, message: message.into(), r#ref: Some(request.id) }))).await.unwrap();
            });
            let error = response.unwrap_err();
            if echoed {
                assert_eq!(error, nova_control_core::ClientError::Protocol("No se pudo guardar el secreto".into()));
                assert!(!error.to_string().contains(value.unwrap()));
                assert!(!format!("{error:?}").contains(value.unwrap()));
            } else {
                assert_eq!(error, nova_control_core::ClientError::Core { code: "invalid".into(), message: message.into() });
            }
        }
        let (failed, ()) = tokio::join!(client.secret_upsert(true, "TOKEN".into(), Some("fake-value".into()), vec![]), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected upsert") };
            session.send(&Envelope::new("secret-error", "core", Some(request.id.clone()), Message::Error(nova_proto::ErrorPayload { code: nova_proto::ErrorCode::Invalid, message: "fake-value".into(), r#ref: Some(request.id) }))).await.unwrap();
        });
        let error = failed.unwrap_err();
        assert_eq!(error, nova_control_core::ClientError::Protocol("No se pudo guardar el secreto".into()));
        assert!(!error.to_string().contains("fake-value"));
        assert!(!format!("{error:?}").contains("fake-value"));
        let (deleted, ()) = tokio::join!(client.secret_delete("TOKEN"), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected delete") };
            assert!(matches!(request.message, Message::ControlSecretDelete(_)));
            session.send(&Envelope::new("secret-result", "core", Some(request.id), Message::ControlSecretResult(secret_result(vec![])))).await.unwrap();
        });
        assert!(deleted.unwrap().ok);
        let mcp_server: nova_proto::McpServer = serde_json::from_value(serde_json::json!({"id":"m1","name":"MCP","kind":"remote","description":"","enabled":true,"command":null,"args":[],"url":"https://example.com","env":[],"headers":[{"name":"Authorization","has_value":true}],"network":true,"binds":[],"created_at":1,"updated_at":2})).unwrap();
        let mcp_result = |servers| nova_proto::ControlMcpResult { ok:true, servers:Some(servers), server:None, tools:None, error:None };
        let mut mcp_updates = client.subscribe_mcp();
        assert!(client.mcp_snapshot().is_empty());
        session.send(&Envelope::new("mcp-list", "core", Some(mcp_list.id), Message::ControlMcpResult(mcp_result(vec![mcp_server.clone()])))).await.unwrap();
        mcp_updates.changed().await.unwrap();
        assert_eq!(client.mcp_snapshot(), vec![mcp_server.clone()]);
        session.send(&Envelope::new("mcp-change", "core", None, Message::ControlMcpChanged(nova_proto::ControlMcpChanged { servers:vec![] }))).await.unwrap();
        mcp_updates.changed().await.unwrap();
        assert!(client.mcp_snapshot().is_empty());
        let (listed, ()) = tokio::join!(client.mcp_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected MCP list") };
            assert!(matches!(request.message, Message::ControlMcpList(_)));
            session.send(&Envelope::new("mcp-result", "core", Some(request.id), Message::ControlMcpResult(mcp_result(vec![mcp_server.clone()])))).await.unwrap();
        });
        assert_eq!(listed.unwrap().servers.unwrap(), vec![mcp_server.clone()]);
        assert_eq!(client.mcp_snapshot(), vec![mcp_server.clone()]);
        let mcp_input = serde_json::json!({"name":"New","headers":{"Authorization":"secret"}});
        let mcp_empty = nova_proto::ControlMcpResult { ok:true, servers:None, server:None, tools:None, error:None };
        let mcp_test_result = nova_proto::ControlMcpResult { tools:Some(vec![nova_proto::McpTool { name:"tool".into(), description:"description".into() }]), ..mcp_empty.clone() };
        let mcp_refused = nova_proto::ControlMcpResult { ok:false, error:Some(nova_proto::ScheduleError { code:"invalid".into(), message:"missing".into() }), ..mcp_empty.clone() };
        let server = async {
            for (expected, response) in [
                (Message::ControlMcpUpsert(nova_proto::ControlMcpUpsert { server:mcp_input.clone() }), mcp_empty.clone()),
                (Message::ControlMcpDelete(nova_proto::ControlMcpId { id:"m1".into() }), mcp_empty.clone()),
                (Message::ControlMcpTest(nova_proto::ControlMcpId { id:"m1".into() }), mcp_test_result.clone()),
                (Message::ControlMcpDelete(nova_proto::ControlMcpId { id:"missing".into() }), mcp_refused.clone()),
            ] {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected MCP request") };
                assert_eq!(request.message, expected);
                session.send(&Envelope::new("mcp-result", "core", Some(request.id), Message::ControlMcpResult(response))).await.unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.mcp_upsert(mcp_input.clone()).await.unwrap(), mcp_empty);
            assert_eq!(client.mcp_delete("m1").await.unwrap(), mcp_empty);
            assert_eq!(client.mcp_test("m1").await.unwrap(), mcp_test_result);
            assert_eq!(client.mcp_delete("missing").await.unwrap(), mcp_refused);
        };
        tokio::join!(server, calls);
        let (listed, ()) = tokio::join!(client.mcp_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected MCP list") };
            session.send(&Envelope::new("mcp-new", "core", None, Message::ControlMcpChanged(nova_proto::ControlMcpChanged { servers:vec![] }))).await.unwrap();
            session.send(&Envelope::new("mcp-stale", "core", Some(request.id), Message::ControlMcpResult(mcp_result(vec![mcp_server.clone()])))).await.unwrap();
        });
        assert!(listed.unwrap().ok);
        assert!(client.mcp_snapshot().is_empty(), "late list must not overwrite newer MCP push");
        let account: nova_proto::EmailAccount = serde_json::from_value(serde_json::json!({"id":"a","name":"Mail","address":"a@b","imap_host":"imap","imap_port":993,"imap_tls":"tls","smtp_host":"smtp","smtp_port":465,"smtp_tls":"tls","username":"a","has_password":true,"can_read":true,"can_send":false,"can_reply":true})).unwrap();
        let email_result = |accounts| nova_proto::ControlEmailResult { ok:true, accounts:Some(accounts), account:None, test:None, error:None };
        let mut email_updates = client.subscribe_email();
        session.send(&Envelope::new("email-list", "core", Some(email_list.id), Message::ControlEmailResult(email_result(vec![account.clone()])))).await.unwrap();
        email_updates.changed().await.unwrap();
        assert_eq!(client.email_snapshot(), vec![account.clone()]);
        session.send(&Envelope::new("email-change", "core", None, Message::ControlEmailChanged(nova_proto::ControlEmailChanged { accounts:vec![] }))).await.unwrap();
        email_updates.changed().await.unwrap();
        assert!(client.email_snapshot().is_empty());
        let (listed, ()) = tokio::join!(client.email_accounts(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected email accounts") };
            assert!(matches!(request.message, Message::ControlEmailAccounts(_)));
            session.send(&Envelope::new("email-result", "core", Some(request.id), Message::ControlEmailResult(email_result(vec![account.clone()])))).await.unwrap();
        });
        assert_eq!(listed.unwrap().accounts.unwrap(), vec![account.clone()]);
        assert_eq!(client.email_snapshot(), vec![account.clone()]);
        let input = serde_json::json!({"name":"New","password":"secret"});
        let empty_email = nova_proto::ControlEmailResult { ok:true, accounts:None, account:None, test:None, error:None };
        let server = async {
            for expected in [Message::ControlEmailUpsert(nova_proto::ControlEmailUpsert { account:input.clone() }), Message::ControlEmailDelete(nova_proto::ControlEmailId { id:"a".into() }), Message::ControlEmailTest(nova_proto::ControlEmailId { id:"a".into() })] {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected email request") };
                assert_eq!(request.message, expected);
                session.send(&Envelope::new("email-result", "core", Some(request.id), Message::ControlEmailResult(empty_email.clone()))).await.unwrap();
            }
        };
        let calls = async {
            assert_eq!(client.email_upsert(input.clone()).await.unwrap(), empty_email);
            assert_eq!(client.email_delete("a").await.unwrap(), empty_email);
            assert_eq!(client.email_test("a").await.unwrap(), empty_email);
        };
        tokio::join!(server, calls);
        let (listed, ()) = tokio::join!(client.email_accounts(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected email accounts") };
            session.send(&Envelope::new("new-email", "core", None, Message::ControlEmailChanged(nova_proto::ControlEmailChanged { accounts:vec![] }))).await.unwrap();
            session.send(&Envelope::new("stale-email", "core", Some(request.id), Message::ControlEmailResult(email_result(vec![account.clone()])))).await.unwrap();
        });
        assert!(listed.unwrap().ok);
        assert!(client.email_snapshot().is_empty());
        let task: nova_proto::ScheduleTask = serde_json::from_value(serde_json::json!({"id":"one","name":"News","instruction":"Search","cron":"0 7 * * *","describe_es":"diario","enabled":true,"deliver":{"ntfy":true,"voice_device":null,"conversation":false},"next_run_at":null,"last_run":null})).unwrap();
        let result = |tasks| nova_proto::ControlScheduleResult { ok:true, tasks:Some(tasks), task:None, runs:None, error:None };
        let mut schedule_updates = client.subscribe_schedule();
        session.send(&Envelope::new("schedule-list", "core", Some(schedule_list.id), Message::ControlScheduleResult(result(vec![task.clone()])))).await.unwrap();
        schedule_updates.changed().await.unwrap();
        assert_eq!(client.schedule_snapshot(), vec![task.clone()]);
        let changed = nova_proto::ControlScheduleChanged { tasks: vec![] };
        session.send(&Envelope::new("schedule-changed", "core", None, Message::ControlScheduleChanged(changed))).await.unwrap();
        schedule_updates.changed().await.unwrap();
        assert!(client.schedule_snapshot().is_empty());
        let (listed, ()) = tokio::join!(client.schedule_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected list") };
            assert!(matches!(request.message, Message::ControlScheduleList(_)));
            session.send(&Envelope::new("list", "core", Some(request.id), Message::ControlScheduleResult(result(vec![task.clone()])))).await.unwrap();
        });
        assert_eq!(listed.unwrap().tasks.unwrap(), vec![task.clone()]);
        assert_eq!(client.schedule_snapshot(), vec![task.clone()]);
        let input = serde_json::json!({"name":"New","instruction":"do","cron":"0 7 * * *"});
        let empty = nova_proto::ControlScheduleResult { ok:true, tasks:None, task:None, runs:None, error:None };
        let server = async {
            for expected in [
                Message::ControlScheduleUpsert(nova_proto::ControlScheduleUpsert { task:input.clone() }),
                Message::ControlScheduleDelete(nova_proto::ControlScheduleId { id:"one".into() }),
                Message::ControlScheduleEnable(nova_proto::ControlScheduleEnable { id:"one".into(), enabled:false }),
                Message::ControlScheduleRunNow(nova_proto::ControlScheduleId { id:"one".into() }),
                Message::ControlScheduleRuns(nova_proto::ControlScheduleRuns { id:"one".into(), limit:Some(10) }),
            ] {
                let Event::Message(request) = session.next().await.unwrap() else { panic!("expected request") };
                assert_eq!(request.message, expected);
                session.send(&Envelope::new("result", "core", Some(request.id), Message::ControlScheduleResult(empty.clone()))).await.unwrap();
            }
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected rejected delete") };
            assert!(matches!(request.message, Message::ControlScheduleDelete(_)));
            let refused = nova_proto::ControlScheduleResult { ok:false, tasks:None, task:None, runs:None, error:Some(nova_proto::ScheduleError { code:"not_found".into(), message:"missing".into() }) };
            session.send(&Envelope::new("refused", "core", Some(request.id), Message::ControlScheduleResult(refused))).await.unwrap();
        };
        let calls = async {
            assert_eq!(client.schedule_upsert(input.clone()).await.unwrap(), empty);
            assert_eq!(client.schedule_delete("one").await.unwrap(), empty);
            assert_eq!(client.schedule_enable("one", false).await.unwrap(), empty);
            assert_eq!(client.schedule_run_now("one").await.unwrap(), empty);
            assert_eq!(client.schedule_runs("one", Some(10)).await.unwrap(), empty);
            let refused = client.schedule_delete("missing").await.unwrap();
            assert!(!refused.ok); assert_eq!(refused.error.unwrap().code, "not_found");
        };
        tokio::join!(server, calls);
        let (listed, ()) = tokio::join!(client.schedule_list(), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected list") };
            session.send(&Envelope::new("newer", "core", None, Message::ControlScheduleChanged(nova_proto::ControlScheduleChanged { tasks:vec![] }))).await.unwrap();
            session.send(&Envelope::new("stale", "core", Some(request.id), Message::ControlScheduleResult(result(vec![task.clone()])))).await.unwrap();
        });
        assert!(listed.unwrap().ok);
        assert!(client.schedule_snapshot().is_empty(), "late list must not overwrite newer push");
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
        let (pending, ()) = tokio::join!(client.secret_upsert(true, "TOKEN".into(), Some("fake-pending-value".into()), vec![]), async {
            let Event::Message(request) = session.next().await.unwrap() else { panic!("expected upsert") };
            assert!(matches!(request.message, Message::ControlSecretUpsert(_)));
            drop(session);
        });
        let error = pending.unwrap_err();
        assert!(!error.to_string().contains("fake-pending-value"));
        assert!(!format!("{error:?}").contains("fake-pending-value"));
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept()).await.unwrap().unwrap();
        let mut reconnected = acceptor.accept(tcp).await.unwrap();
        reconnected.serve_hello(&HelloPolicy::default()).await.unwrap();
        assert!(matches!(reconnected.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlAttentionList(_))));
        assert!(matches!(reconnected.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlDesktopList(_))));
        let Event::Message(request) = reconnected.next().await.unwrap() else { panic!("expected reconnect list") };
        assert!(matches!(request.message, Message::ControlScheduleList(_)));
        let Event::Message(email_request) = reconnected.next().await.unwrap() else { panic!("expected reconnect email list") };
        assert!(matches!(email_request.message, Message::ControlEmailAccounts(_)));
        let Event::Message(mcp_request) = reconnected.next().await.unwrap() else { panic!("expected reconnect MCP list") };
        assert!(matches!(mcp_request.message, Message::ControlMcpList(_)));
        assert!(matches!(reconnected.next().await.unwrap(), Event::Message(env) if matches!(env.message, Message::ControlSecretList(_))));
        assert!(tokio::time::timeout(Duration::from_millis(200), reconnected.next()).await.is_err(), "upsert must not replay");
        mcp_updates.borrow_and_update();
        reconnected.send(&Envelope::new("reconnect-mcp", "core", Some(mcp_request.id), Message::ControlMcpResult(mcp_result(vec![mcp_server.clone()])))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), mcp_updates.changed()).await.unwrap().unwrap();
        assert_eq!(client.mcp_snapshot(), vec![mcp_server]);
        email_updates.borrow_and_update();
        reconnected.send(&Envelope::new("reconnect-email", "core", Some(email_request.id), Message::ControlEmailResult(email_result(vec![account.clone()])))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), email_updates.changed()).await.unwrap().unwrap();
        assert_eq!(client.email_snapshot(), vec![account]);
        schedule_updates.borrow_and_update();
        reconnected.send(&Envelope::new("reconnect-schedule", "core", Some(request.id), Message::ControlScheduleResult(result(vec![task.clone()])))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), schedule_updates.changed()).await.unwrap().unwrap();
        assert_eq!(client.schedule_snapshot(), vec![task]);
    }).await.unwrap();
}
