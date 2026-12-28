use crate::{conversations::OwnedSession, events, host::Session};
use nova_control_core::{ChatEvent, ChatReply, ControlClient};
use std::{future::Future, pin::Pin, sync::{atomic::Ordering, Arc}};
use tokio::sync::mpsc;

pub type ChatFuture<'a> =
    Pin<Box<dyn Future<Output = mpsc::UnboundedReceiver<ChatReply>> + Send + 'a>>;
pub type CancelFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

pub trait ChatClient: Send + Sync + 'static {
    fn ask(&self, text: String, attachments: Vec<String>) -> ChatFuture<'_>;
    fn cancel(&self, id: u64) -> CancelFuture<'_>;
}

impl ChatClient for ControlClient {
    fn ask(&self, text: String, attachments: Vec<String>) -> ChatFuture<'_> {
        Box::pin(async move {
            let mut stream = self.ask_with_attachments(&text, None, attachments).await;
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                loop {
                    let reply = tokio::select! {
                        reply = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)) => reply,
                        _ = tx.closed() => return,
                    };
                    match reply {
                        Some(reply) => if tx.send(reply).is_err() { return; },
                        None => return,
                    }
                }
            });
            rx
        })
    }
    fn cancel(&self, id: u64) -> CancelFuture<'_> {
        Box::pin(async move { let _ = self.cancel_turn(id).await; })
    }
}

pub async fn chat_send(
    session: Arc<OwnedSession>, client: Arc<dyn ChatClient>, text: String,
    attachments: Option<Vec<String>>,
) -> Result<String, String> {
    nova_control_app::validate_chat(&text).map_err(str::to_string)?;
    session.state.chats.lock().unwrap().start_chat().map_err(str::to_string)?;
    let mut stream = client.ask(text.clone(), attachments.unwrap_or_default()).await;
    let first = stream.recv().await;
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
    let shared = first.as_ref().and_then(|reply| reply.turn_id);
    let id = {
        let mut chats = session.state.chats.lock().unwrap();
        let id = if let Some(id) = shared {
            chats.turns.register_local(id, &text);
            let turn = chats.turns.turns.get_mut(&id).unwrap();
            if matches!(turn.state, nova_control_app::TurnState::Done |
                nova_control_app::TurnState::Cancelled | nova_control_app::TurnState::Error)
                && !turn.finished {
                turn.finished = true;
                chats.gate.finish_chat();
            }
            id.to_string()
        } else {
            let id = session.state.next_chat.fetch_add(1, Ordering::Relaxed).to_string();
            chats.transcript.start(&id, &text);
            id
        };
        chats.streams.insert(id.clone(), cancel);
        id
    };
    let task_id = id.clone();
    session.spawn_background({
        let session = session.clone();
        async move {
            let mut next = first.and_then(|reply| match reply {
                ChatReply { turn_id: Some(_), event: ChatEvent::Delta { ref text } }
                    if text.is_empty() => None,
                reply => Some(reply.event),
            });
            loop {
                let event = if let Some(event) = next.take() { Some(event) } else {
                    tokio::select! {
                        reply = stream.recv() => reply.map(|reply| reply.event),
                        _ = &mut cancelled => Some(ChatEvent::Error {
                            code: "cancelled".into(), message: "cancelled".into(),
                        }),
                    }
                }.unwrap_or_else(|| ChatEvent::Error {
                    code: "offline".into(), message: "Conexión perdida".into(),
                });
                let view = Session { state: &session.state, host: &*session.host };
                let done = if let Some(id) = shared { events::own_turn_reply(&view, id, event) }
                    else { events::chat_event(&view, &task_id, event) };
                if done { return; }
            }
        }
    });
    Ok(id)
}

pub async fn chat_cancel(
    session: Arc<OwnedSession>, client: Option<Arc<dyn ChatClient>>, chat_id: String,
) {
    let cancel = session.state.chats.lock().unwrap().streams.remove(&chat_id);
    if let Some(cancel) = cancel { let _ = cancel.send(()); }
    if let (Ok(id), Some(client)) = (chat_id.parse::<u64>(), client) { client.cancel(id).await; }
}

pub type QuestionFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;
pub trait QuestionClient: Send + Sync {
    fn answer<'a>(&'a self, node: &'a str, session: &'a str, question: &'a str,
        value: String) -> QuestionFuture<'a>;
    fn resolve(&self, id: i64) -> QuestionFuture<'_>;
}
impl QuestionClient for ControlClient {
    fn answer<'a>(&'a self, node: &'a str, session: &'a str, question: &'a str,
        value: String) -> QuestionFuture<'a> {
        Box::pin(async move {
            self.session_answer(node, session, question, nova_control_core::Answer::Value(value))
                .await.map(|result| result.ok).map_err(|error| error.to_string())
        })
    }
    fn resolve(&self, id: i64) -> QuestionFuture<'_> {
        Box::pin(async move {
            self.attention_resolve(id, None, false).await.map(|_| true)
                .map_err(|error| error.to_string())
        })
    }
}

pub async fn answer_ask(
    session: &OwnedSession, client: &dyn QuestionClient, node: &str, session_id: &str,
    question_id: &str, attention_id: i64, value: String,
) -> Result<(), String> {
    {
        let mut chats = session.state.chats.lock().unwrap();
        let valid = chats.asks.values().flatten().any(|ask| {
            ask["attention_id"].as_i64() == Some(attention_id)
                && ask["node"] == node && ask["session"] == session_id
                && ask["question_id"] == question_id && ask["answered"] != true
                && ask["options"].as_array()
                    .is_some_and(|options| options.iter().any(|option| option == &value))
        });
        if !valid || !chats.in_flight.insert(attention_id) {
            return Err("La pregunta ya no está disponible".into());
        }
    }
    let result = client.answer(node, session_id, question_id, value.clone()).await
        .and_then(|ok| if ok { Ok(()) } else { Err("La sesión no aceptó la respuesta".into()) });
    let mut chats = session.state.chats.lock().unwrap();
    chats.in_flight.remove(&attention_id);
    if result.is_ok() {
        let len = chats.transcript.messages().len() + chats.turns.to_messages().len();
        chats.choices.record(len, value.clone());
        chats.version += 1;
        for ask in chats.asks.values_mut().flatten()
            .filter(|ask| ask["attention_id"].as_i64() == Some(attention_id)) {
            ask["answered"] = serde_json::json!(true);
            ask["choice"] = serde_json::json!(value);
        }
    }
    result
}

pub async fn resolve_ask(
    session: &OwnedSession, client: &dyn QuestionClient, attention_id: i64,
) -> Result<(), String> {
    {
        let mut chats = session.state.chats.lock().unwrap();
        if !chats.asks.values().flatten().any(|ask| {
            ask["attention_id"].as_i64() == Some(attention_id) && ask["answered"] == true
        }) || !chats.in_flight.insert(attention_id) {
            return Err("La pregunta ya no está disponible".into());
        }
    }
    let result = client.resolve(attention_id).await.map(|_| ());
    let mut chats = session.state.chats.lock().unwrap();
    chats.in_flight.remove(&attention_id);
    if result.is_ok() { chats.resolve(attention_id); chats.version += 1; }
    result
}

pub trait PresenceClient: Send + Sync {
    fn presence(&self, active: bool) -> CancelFuture<'_>;
}
impl PresenceClient for ControlClient {
    fn presence(&self, active: bool) -> CancelFuture<'_> {
        Box::pin(async move { ControlClient::presence(self, active).await })
    }
}

pub async fn presence(
    session: &OwnedSession, client: Option<&dyn PresenceClient>, active: bool,
    foreground: Option<bool>,
) -> Result<(), String> {
    if foreground.unwrap_or(false) {
        if session.state.snapshot.lock().unwrap()["pairing"]["active"] == true {
            session.state.pairing_foreground.notify_one();
        }
        return Ok(());
    }
    let client = client.ok_or("Sin conexión")?;
    {
        let mut presence = session.state.presence.lock().unwrap();
        let now = presence.0.elapsed().as_millis().min(u64::MAX as u128) as u64;
        if !nova_control_app::should_send(now, presence.1, active) { return Ok(()); }
        if active { presence.1 = Some(now); }
    }
    client.presence(active).await;
    Ok(())
}

/// Session commands not available through the client-only dispatcher.
pub const SESSION_COMMANDS: &[&str] = &[
    "bridge_snapshot", "attention_list", "desktop_snapshot", "conversation_new",
    "conversation_switch", "chat_send", "chat_cancel", "answer_ask", "resolve_ask",
    "presence", "persona_get", "settings_get", "settings_set_voice", "schedule_list",
    "files_received", "files_outgoing", "file_delete", "attachment_preview", "file_send",
];

fn client(session: &OwnedSession) -> Result<Arc<ControlClient>, String> {
    session.state.client.lock().unwrap().clone().ok_or_else(|| "Sin conexión".into())
}

/// Dispatch commands that require session state or host services.
pub async fn call_session(
    session: Arc<OwnedSession>, name: &str, args: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use crate::commands::{arg, optional};
    use serde_json::json;
    match name {
        "bridge_snapshot" => {
            let mut snapshot = session.state.snapshot.lock().unwrap().clone();
            let chats = session.state.chats.lock().unwrap();
            snapshot["messages"] = chats.messages();
            snapshot["transcript_version"] = json!(chats.version);
            snapshot["conversation_uncertain"] = json!(chats.conversation_uncertain);
            snapshot["conversation_id"] = json!(chats.conversation_id);
            Ok(snapshot)
        }
        "attention_list" => {
            let client = client(&session)?;
            if session.host.kind() != crate::host::HostKind::Desktop {
                crate::conversations::resync_conversation(&session, &*client).await;
            }
            let list = client.attention_list(false).await.map_err(|error| error.to_string())?;
            match session.host.kind() {
                crate::host::HostKind::Mobile => {
                    session.host.set_attention_count(list.counts.attention);
                }
                crate::host::HostKind::Browser => session.view().emit("badge", json!({
                    "count": list.counts.attention
                })),
                crate::host::HostKind::Desktop => {},
            }
            Ok(json!(list))
        }
        "settings_get" => {
            let dir = session.host.state_dir()
                .map_err(|_| "Directorio de sesión no disponible".to_string())?;
            let mut value = crate::settings::get(Ok(&dir), false,
                Err("El inicio automático solo está disponible en Windows.".into()), true);
            value["core_alternative"] = serde_json::Value::Null;
            value["alternative_error"] = serde_json::Value::Null;
            Ok(value)
        }
        "settings_set_voice" => {
            let enabled = arg(args, "enabled")?;
            let dir = session.host.state_dir()
                .map_err(|_| "Directorio de sesión no disponible".to_string())?;
            crate::settings::set_voice(&dir, enabled)
                .map_err(|_| "No se pudo guardar el ajuste de voz".to_string())?;
            if let Ok(client) = client(&session) {
                if matches!(
                    *client.connection_state().borrow(), nova_control_core::ConnState::Connected
                ) {
                    crate::settings::sync_result(client.set_voice(enabled).await)?;
                }
            }
            Ok(serde_json::Value::Null)
        }
        "schedule_list" => {
            let client = client(&session)?;
            let mut result = json!(client.schedule_list().await
                .map_err(|error| error.to_string())?);
            if let Ok(dir) = session.host.state_dir() {
                if let Ok(nova_control_core::Status::Paired { id, .. }) =
                    nova_control_core::status(&dir) {
                    result["control_id"] = json!(id);
                }
            }
            Ok(result)
        }
        "files_received" => crate::browser_files::files_received(&session),
        "files_outgoing" => crate::browser_files::files_outgoing(&session),
        "file_send" => {
            let args = crate::browser_files::SendArgs {
                token: optional(args, "token")?, to_kind: arg(args, "toKind")?,
                to_id: optional(args, "toId")?, dest_path: optional(args, "destPath")?,
                conversation: optional(args, "conversation")?, session: optional(args, "session")?,
                note: optional(args, "note")?, upload_id: arg(args, "uploadId")?,
            };
            let client = client(&session)?;
            crate::browser_files::file_send(&session, &*client, args).await
        }
        "file_delete" => {
            let id: String = arg(args, "path")?;
            crate::browser_files::file_delete(&session, &id)?;
            Ok(serde_json::Value::Null)
        }
        "attachment_preview" => {
            let id: String = arg(args, "path")?;
            if id.starts_with("attachments/") {
                let client = client(&session)?;
                crate::browser_files::remote_attachment_preview(&session, &*client, &id)
                    .await.map(|value| json!(value))
            } else {
                crate::browser_files::attachment_preview(&session, &id)
            }
        }
        "desktop_snapshot" => Ok(json!(client(&session)?.desktop_snapshot())),
        "persona_get" => client(&session)?.settings_get().await.map(|value| json!(value))
            .map_err(|error| error.to_string()),
        "conversation_new" => {
            let client = client(&session)?;
            crate::conversations::conversation_mutation(session, client, None).await
        }
        "conversation_switch" => {
            let id = arg(args, "id")?;
            let client = client(&session)?;
            crate::conversations::conversation_mutation(session, client, Some(id)).await
        }
        "chat_send" => {
            let text: String = arg(args, "text")?;
            let attachments = optional(args, "attachments")?;
            nova_control_app::validate_chat(&text).map_err(str::to_string)?;
            let client = client(&session)?;
            chat_send(session, client, text, attachments).await.map(|id| json!(id))
        }
        "chat_cancel" => {
            let id = arg(args, "chatId")?;
            let client = client(&session).ok().map(|client| client as Arc<dyn ChatClient>);
            chat_cancel(session, client, id).await;
            Ok(serde_json::Value::Null)
        }
        "answer_ask" => {
            let node: String = arg(args, "node")?;
            let session_id: String = arg(args, "session")?;
            let question: String = arg(args, "questionId")?;
            let attention = arg(args, "attentionId")?;
            let value = arg(args, "value")?;
            let client = client(&session)?;
            answer_ask(&session, &*client, &node, &session_id, &question, attention, value).await?;
            Ok(serde_json::Value::Null)
        }
        "resolve_ask" => {
            let id = arg(args, "attentionId")?;
            let client = client(&session)?;
            resolve_ask(&session, &*client, id).await?;
            Ok(serde_json::Value::Null)
        }
        "presence" => {
            let active = arg(args, "active")?;
            let foreground = optional(args, "foreground")?;
            let client = client(&session).ok();
            presence(&session, client.as_deref().map(|c| c as &dyn PresenceClient), active,
                foreground).await?;
            Ok(serde_json::Value::Null)
        }
        _ => Err("orden desconocida".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{conversations::OwnedSession, host::{Bridge, Host}};
    use nova_control_core::{ChatEvent, ChatReply};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[derive(Default)]
    struct FakeHost(Mutex<Vec<(String, Value)>>);
    impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
        fn emit(&self, name: &str, value: Value) {
            self.0.lock().unwrap().push((name.into(), value));
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) {}
    }
    struct FakeClient {
        sent: Mutex<Vec<(String, Vec<String>)>>,
        cancels: Mutex<Vec<u64>>,
        replies: Mutex<Option<mpsc::UnboundedReceiver<ChatReply>>>,
    }
    impl ChatClient for FakeClient {
        fn ask(&self, text: String, attachments: Vec<String>) -> ChatFuture<'_> {
            self.sent.lock().unwrap().push((text, attachments));
            let replies = self.replies.lock().unwrap().take().unwrap();
            Box::pin(async move { replies })
        }
        fn cancel(&self, id: u64) -> CancelFuture<'_> {
            self.cancels.lock().unwrap().push(id);
            Box::pin(async {})
        }
    }
    #[tokio::test]
    async fn dispatch_snapshot_and_unknown_work_without_client() {
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(FakeHost::default()), runtime: tokio::runtime::Handle::current() });
        let snapshot = crate::commands::dispatch(session.clone(), "bridge_snapshot", &json!({}))
            .await.unwrap();
        assert_eq!(snapshot["messages"], json!([]));
        assert_eq!(snapshot["transcript_version"], 0);
        assert_eq!(crate::commands::dispatch(session, "not-a-command", &json!({})).await,
            Err("orden desconocida".into()));
    }
    struct SettingsHost(std::path::PathBuf);
    impl Host for SettingsHost {
        fn emit(&self, _: &str, _: Value) {}
        fn emit_to(&self, _: &str, _: &str, _: Value) {}
        fn files_dir(&self) -> Result<std::path::PathBuf, String> { Ok(self.0.join("files")) }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> { Ok(self.0.clone()) }
    }
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nova-browser-settings-{}-{}",
                std::process::id(), std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { std::fs::remove_dir_all(&self.0).unwrap(); }
    }
    #[tokio::test]
    async fn browser_voice_settings_are_session_scoped_and_never_expose_paths() {
        let first = Scratch::new();
        let second = Scratch::new();
        let session = |dir: &Scratch| Arc::new(OwnedSession {
            state: Arc::new(Bridge::default()), host: Arc::new(SettingsHost(dir.0.clone())),
            runtime: tokio::runtime::Handle::current(),
        });
        let a = session(&first);
        let b = session(&second);
        let get = crate::commands::dispatch(a.clone(), "settings_get", &json!({})).await.unwrap();
        assert_eq!(get["platform"], "mobile");
        assert_eq!(get["voice"], false);
        assert_eq!(crate::commands::dispatch(a.clone(), "settings_set_voice",
            &json!({"enabled":true})).await.unwrap(), Value::Null);
        let result = crate::commands::dispatch(a.clone(), "settings_get", &json!({}))
            .await.unwrap();
        assert_eq!(result["voice"], true);
        assert_eq!(crate::commands::dispatch(a.clone(), "settings_set_voice",
            &json!({"enabled":"bad"})).await.unwrap_err(), "falta o no es válido: enabled");
        assert_eq!(crate::commands::dispatch(a.clone(), "settings_get", &json!({}))
            .await.unwrap()["voice"], true);
        assert_eq!(crate::commands::dispatch(b, "settings_get", &json!({})).await.unwrap()["voice"],
            false);
        assert!(!result.to_string().contains(&first.0.to_string_lossy().to_string()));
        assert_eq!(crate::commands::dispatch(a, "settings_set_core_alternative", &json!({})).await,
            Err("orden desconocida".into()));
    }
    #[derive(Default)]
    struct FakePresence(Mutex<Vec<bool>>);
    impl PresenceClient for FakePresence {
        fn presence(&self, active: bool) -> CancelFuture<'_> {
            self.0.lock().unwrap().push(active);
            Box::pin(async {})
        }
    }
    #[tokio::test]
    async fn presence_throttles_activity_but_not_inactivity() {
        let session = OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(FakeHost::default()), runtime: tokio::runtime::Handle::current() };
        let client = FakePresence::default();
        presence(&session, Some(&client), true, None).await.unwrap();
        presence(&session, Some(&client), true, None).await.unwrap();
        presence(&session, Some(&client), false, None).await.unwrap();
        presence(&session, None, true, Some(true)).await.unwrap();
        assert_eq!(*client.0.lock().unwrap(), vec![true, false]);
    }
    struct FakeQuestions(Mutex<Vec<String>>);
    impl QuestionClient for FakeQuestions {
        fn answer(&self, _: &str, _: &str, _: &str, _: String) -> QuestionFuture<'_> {
            self.0.lock().unwrap().push("answer".into());
            Box::pin(async { Ok(true) })
        }
        fn resolve(&self, _: i64) -> QuestionFuture<'_> {
            self.0.lock().unwrap().push("resolve".into());
            Box::pin(async { Ok(true) })
        }
    }
    #[tokio::test]
    async fn answers_and_resolves_only_once() {
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: Arc::new(FakeHost::default()), runtime: tokio::runtime::Handle::current() });
        session.state.chats.lock().unwrap().asks.insert("chat".into(), vec![json!({
            "attention_id": 4, "node":"n", "session":"s", "question_id":"q",
            "options":["yes"]
        })]);
        let client = FakeQuestions(Mutex::new(vec![]));
        assert_eq!(answer_ask(&session, &client, "n", "s", "q", 4, "yes".into()).await,
            Ok(()));
        assert_eq!(answer_ask(&session, &client, "n", "s", "q", 4, "yes".into()).await,
            Err("La pregunta ya no está disponible".into()));
        assert_eq!(resolve_ask(&session, &client, 4).await, Ok(()));
        assert_eq!(resolve_ask(&session, &client, 4).await,
            Err("La pregunta ya no está disponible".into()));
        assert_eq!(*client.0.lock().unwrap(), vec!["answer", "resolve"]);
    }
    #[tokio::test]
    async fn send_and_cancel_preserve_transcript_events_and_attachment_ids() {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession { state: Arc::new(Bridge::default()),
            host: host.clone(), runtime: tokio::runtime::Handle::current() });
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(ChatReply { turn_id: None, event: ChatEvent::Delta { text: "hello".into() } })
            .unwrap();
        let client = Arc::new(FakeClient { sent: Mutex::new(vec![]),
            cancels: Mutex::new(vec![]), replies: Mutex::new(Some(rx)) });
        let id = chat_send(session.clone(), client.clone(), "question".into(),
            Some(vec!["uploaded-id".into()])).await.unwrap();
        assert_eq!(id, "1");
        assert_eq!(*client.sent.lock().unwrap(), vec![("question".into(),
            vec!["uploaded-id".into()])]);
        tokio::task::yield_now().await;
        assert_eq!(host.0.lock().unwrap()[0].0, "chat-event");
        assert_eq!(host.0.lock().unwrap()[0].1["text"], "hello");
        assert!(session.state.chats.lock().unwrap().messages().as_array().unwrap().len() >= 1);
        let (second_tx, second_rx) = mpsc::unbounded_channel();
        second_tx.send(ChatReply { turn_id: None,
            event: ChatEvent::Delta { text: "second".into() } }).unwrap();
        let second = Arc::new(FakeClient { sent: Mutex::new(vec![]),
            cancels: Mutex::new(vec![]), replies: Mutex::new(Some(second_rx)) });
        let second_id = chat_send(session.clone(), second.clone(), "another".into(), None)
            .await.unwrap();
        assert_eq!(second_id, "2");
        assert_eq!(session.state.chats.lock().unwrap().streams.len(), 2);
        chat_cancel(session.clone(), Some(second), second_id).await;
        tokio::task::yield_now().await;
        chat_cancel(session.clone(), Some(client.clone()), id).await;
        tokio::task::yield_now().await;
        let events = host.0.lock().unwrap();
        assert_eq!(events.last().unwrap().1["code"], "cancelled");
        assert_eq!(*client.cancels.lock().unwrap(), vec![1]);
        assert_eq!(events.last().unwrap().1["kind"], json!("error"));
    }
}
