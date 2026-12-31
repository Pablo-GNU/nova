use nova_proto::{ErrorCode, Message};

pub(crate) fn is_session(m: &Message) -> bool {
    matches!(
        m,
        Message::SessionList(_)
            | Message::SessionOpen(_)
            | Message::SessionSend(_)
            | Message::SessionRead(_)
            | Message::SessionAnswer(_)
            | Message::SessionAnswerVerified(_)
            | Message::SessionClose(_)
    )
}

#[cfg(not(unix))]
pub(crate) async fn dispatch(_: Message) -> Result<Message, (ErrorCode, String)> {
    Err((
        ErrorCode::Unsupported,
        "gentle-shell-server sessions are not supported on this platform".into(),
    ))
}

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::gss::{Answer, AnswerOutcome, GssClient, Snapshot};
    use nova_proto::{
        SessionAnswerResult, SessionCloseResult, SessionInfo, SessionListResult, SessionOpenResult,
        SessionReadResult, SessionRecord, SessionSendResult, SessionAnswer,
    };
    use serde_json::{json, Value};
    use std::{
        collections::{HashMap, VecDeque},
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex, OnceLock,
        },
    };
    use tokio::sync::Mutex as AsyncMutex;

    #[derive(Default)]
    struct Buffer {
        seq: u64,
        records: VecDeque<SessionRecord>,
        questions: Vec<Value>,
        state: String,
        attached: bool,
        initialized: bool,
        pending: Vec<Value>,
    }
    impl Buffer {
        fn record(&mut self, record: Value) {
            self.seq += 1;
            if record["type"] == "extension_ui_request"
                && matches!(
                    record["method"].as_str(),
                    Some("confirm" | "select" | "input" | "editor")
                )
            {
                self.questions.retain(|q| q["id"] != record["id"]);
                self.questions.push(record.clone());
            }
            self.records.push_back(SessionRecord {
                seq: self.seq,
                record,
            });
            if self.records.len() > 500 {
                self.records.pop_front();
            }
        }
        fn event(&mut self, v: Value) {
            if !self.attached {
                self.pending.push(v);
                return;
            }
            match v["type"].as_str() {
                Some("event") => self.record(v["record"].clone()),
                Some("resolved") => self.questions.retain(|q| q["id"] != v["id"]),
                _ => {}
            }
        }
        fn snapshot_messages(&mut self, messages: Vec<Value>, reattaching: bool) {
            let newest = messages.iter().rev().find_map(crate::attention::message_timestamp);
            let previous = self.records.iter().rev().find_map(|r| crate::attention::message_timestamp(&r.record));
            let newer = newest.is_some_and(|new| previous.is_none_or(|old| new > old));
            if !self.initialized || newer {
                self.records.clear();
                if reattaching && self.initialized { self.record(json!({"type":"nova_reattached"})); }
                for m in messages {
                    self.record(m);
                }
                self.initialized = true;
            } else if reattaching {
                self.record(json!({"type":"nova_reattached"}));
            }
        }
        fn snapshot(&mut self, s: Snapshot) {
            self.state = s.state.as_str().unwrap_or("idle").to_owned();
            self.snapshot_messages(s.messages, true);
            self.questions = s.questions;
            self.attached = true;
            for v in std::mem::take(&mut self.pending) {
                self.event(v);
            }
        }
    }
    type Buffers = Arc<Mutex<HashMap<String, Buffer>>>;
    #[derive(Default)]
    struct Bridge {
        client: Option<Arc<GssClient>>,
        buffers: Buffers,
        event_closed: Arc<AtomicBool>,
    }
    static BRIDGE: OnceLock<AsyncMutex<Bridge>> = OnceLock::new();
    static NOTICES: OnceLock<tokio::sync::broadcast::Sender<(String, String)>> = OnceLock::new();
    static REPLAYING: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    static REPLAY_DONE: OnceLock<tokio::sync::broadcast::Sender<String>> = OnceLock::new();

    struct Replaying(String);
    impl Replaying {
        fn new(session: &str) -> Self {
            *REPLAYING.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap().entry(session.to_owned()).or_default() += 1;
            Self(session.to_owned())
        }
    }
    impl Drop for Replaying {
        fn drop(&mut self) {
            let mut active = REPLAYING.get().unwrap().lock().unwrap();
            let count = active.get_mut(&self.0).unwrap();
            *count -= 1;
            if *count == 0 {
                active.remove(&self.0);
                let _ = REPLAY_DONE.get_or_init(|| tokio::sync::broadcast::channel(256).0).send(self.0.clone());
            }
        }
    }
    pub(crate) fn is_replaying(session: &str) -> bool {
        REPLAYING.get().is_some_and(|active| active.lock().unwrap().contains_key(session))
    }
    pub(crate) fn replay_done() -> tokio::sync::broadcast::Receiver<String> {
        REPLAY_DONE.get_or_init(|| tokio::sync::broadcast::channel(256).0).subscribe()
    }
    #[cfg(test)]
    pub(crate) static REPLAY_TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) async fn lock_for_test() -> impl Drop {
        BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_idle() -> bool {
        BRIDGE.get().is_none_or(bridge_is_idle)
    }

    #[cfg(target_os = "linux")]
    fn bridge_is_idle(bridge: &AsyncMutex<Bridge>) -> bool {
        bridge.try_lock().is_ok()
    }

    pub(crate) fn notices() -> tokio::sync::broadcast::Receiver<(String, String)> {
        NOTICES
            .get_or_init(|| tokio::sync::broadcast::channel(256).0)
            .subscribe()
    }

    pub(crate) fn question_state(session: &str) -> Option<bool> {
        let bridge = BRIDGE.get()?.try_lock().ok()?;
        let buffers = bridge.buffers.try_lock().ok()?;
        let buffer = buffers.get(session).filter(|buffer| buffer.attached)?;
        Some(!buffer.questions.is_empty())
    }

    pub(crate) fn question(
        session: &str,
    ) -> (Option<String>, Option<String>, Option<Vec<String>>, bool, Option<(Vec<String>, nova_proto::QuestionInfo)>) {
        let Some(bridge) = BRIDGE.get() else { return (None, None, None, true, None) };
        let Ok(bridge) = bridge.try_lock() else { return (None, None, None, true, None) };
        let Ok(buffers) = bridge.buffers.try_lock() else { return (None, None, None, true, None) };
        let Some(buffer) = buffers.get(session).filter(|b| b.attached) else { return (None, None, None, true, None) };
        let Some(question) = buffer.questions.last() else { return (None, None, None, true, None) };
        let (detail, id, options) = question_fields(question);
        let sparse = !question_complete(question, &detail, &id, &options);
        let records = buffer.records.iter().map(|record| record.record.clone()).collect::<Vec<_>>();
        let described = (question["method"] == "select").then(|| crate::question_info::describe(question, &records)).flatten();
        (detail, id, options, sparse, described)
    }

    pub(crate) fn question_complete(question: &Value, detail: &Option<String>, id: &Option<String>, options: &Option<Vec<String>>) -> bool {
        detail.as_deref().is_some_and(|text| !text.trim().is_empty())
            && id.is_some() && (question["method"] != "select" || options.is_some())
    }

    pub(crate) fn question_fields(question: &Value) -> (Option<String>, Option<String>, Option<Vec<String>>) {
        let detail = question["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| question["message"].as_str())
            .map(str::to_owned);
        let options = question["options"].as_array().and_then(|values| {
            if values.len() > nova_proto::MAX_ASK_OPTIONS {
                return None;
            }
            values
                .iter()
                .map(|value| {
                    let option = value.as_str()?;
                    (option.chars().count() <= nova_proto::MAX_ASK_OPTION_CHARS)
                        .then(|| option.to_owned())
                })
                .collect()
        });
        (detail, question["id"].as_str().map(str::to_owned), options)
    }
    fn error(e: std::io::Error) -> (ErrorCode, String) {
        let msg = e.to_string();
        let lower = msg.to_lowercase();
        let code = if e.kind() == std::io::ErrorKind::NotFound
            || (lower.contains("session")
                && (lower.contains("unknown") || lower.contains("not found")))
        {
            ErrorCode::NotFound
        } else {
            ErrorCode::Internal
        };
        (code, msg)
    }
    impl Bridge {
        async fn connect(&mut self) -> Result<(), (ErrorCode, String)> {
            if self.event_closed.load(Ordering::Acquire)
                || self.client.as_ref().is_some_and(|c| c.is_closed())
            {
                self.client = None;
                for b in self.buffers.lock().unwrap().values_mut() {
                    b.attached = false;
                }
            }
            if self.client.is_some() {
                return Ok(());
            }
            let client = GssClient::connect(None).await.map_err(|e| {
                (
                    ErrorCode::Offline,
                    format!("gentle-shell-server is not available: {e}"),
                )
            })?;
            let events = client.subscribe();
            self.event_closed = Arc::new(AtomicBool::new(false));
            tokio::spawn(collect_events(
                events,
                self.buffers.clone(),
                self.event_closed.clone(),
            ));
            self.client = Some(Arc::new(client));
            let sessions: Vec<String> = self.buffers.lock().unwrap().keys().cloned().collect();
            for session in sessions {
                match self.attach(&session).await {
                    Ok(()) => {}
                    Err((ErrorCode::NotFound, _)) => {
                        self.buffers.lock().unwrap().remove(&session);
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        async fn attach(&mut self, session: &str) -> Result<(), (ErrorCode, String)> {
            if self
                .buffers
                .lock()
                .unwrap()
                .get(session)
                .is_some_and(|b| b.attached)
            {
                return Ok(());
            }
            self.buffers
                .lock()
                .unwrap()
                .entry(session.into())
                .or_default();
            let snapshot = match self.client.as_ref().unwrap().attach(session).await {
                Ok(v) => v,
                Err(e) if e.to_string() == "this client is already attached to that session" => {
                    let mut buffers = self.buffers.lock().unwrap();
                    let buffer = buffers.get_mut(session).unwrap();
                    buffer.initialized = true;
                    buffer.attached = true;
                    buffer.record(json!({"type":"nova_reattached"}));
                    for event in std::mem::take(&mut buffer.pending) {
                        buffer.event(event);
                    }
                    return Ok(());
                }
                Err(e) => {
                    let mut buffers = self.buffers.lock().unwrap();
                    if buffers
                        .get(session)
                        .is_some_and(|b| !b.initialized && b.records.is_empty())
                    {
                        buffers.remove(session);
                    }
                    return Err(if e.to_string() == "there is no such session" {
                        (ErrorCode::NotFound, e.to_string())
                    } else {
                        error(e)
                    });
                }
            };
            self.buffers
                .lock()
                .unwrap()
                .get_mut(session)
                .unwrap()
                .snapshot(snapshot);
            Ok(())
        }
        async fn open_step(
            &self,
            session: &str,
            step: &str,
            command: Value,
        ) -> Result<(), (ErrorCode, String)> {
            let response = self
                .client
                .as_ref()
                .unwrap()
                .request(session, command)
                .await
                .map_err(|e| {
                    (
                        ErrorCode::Internal,
                        format!("session {session}: {step}: {e}"),
                    )
                })?;
            if response["success"] != true {
                return Err((
                    ErrorCode::Internal,
                    format!(
                        "session {session}: {step}: {}",
                        response["error"].as_str().unwrap_or("command failed")
                    ),
                ));
            }
            Ok(())
        }
        async fn run(&mut self, m: Message) -> Result<Message, (ErrorCode, String)> {
            self.connect().await?;
            let verified_answer = matches!(&m, Message::SessionAnswerVerified(_));
            match m {
                Message::SessionList(_) => {
                    let sessions = self
                        .client
                        .as_ref()
                        .unwrap()
                        .list()
                        .await
                        .map_err(error)?
                        .into_iter()
                        .map(|s| SessionInfo {
                            id: s.id,
                            title: s.title,
                            cwd: s.cwd,
                            state: s.state.as_str().unwrap_or("idle").into(),
                            since: s.since,
                        })
                        .collect();
                    Ok(Message::SessionListResult(SessionListResult { sessions }))
                }
                Message::SessionOpen(r) => {
                    if r.cwd.is_empty() {
                        return Err((ErrorCode::Invalid, "cwd must not be empty".into()));
                    }
                    let session = self
                        .client
                        .as_ref()
                        .unwrap()
                        .open(&r.cwd)
                        .await
                        .map_err(error)?;
                    let background_session = session.clone();
                    let (queued_tx, queued_rx) = tokio::sync::oneshot::channel();
                    tokio::spawn(async move {
                        let lock = BRIDGE.get().unwrap().lock();
                        tokio::pin!(lock);
                        let mut queued_tx = Some(queued_tx);
                        let mut bridge = std::future::poll_fn(|cx| {
                            let result = std::future::Future::poll(lock.as_mut(), cx);
                            if let Some(tx) = queued_tx.take() {
                                let _ = tx.send(());
                            }
                            result
                        })
                        .await;
                        let session = &background_session;
                        let result = async {
                            let attach = bridge.attach(session).await;
                            let attach = match attach {
                                Err((_, ref message)) if message.starts_with("server connection closed:") => {
                                    match bridge.connect().await {
                                        Ok(()) => bridge.attach(session).await,
                                        Err(e) => Err(e),
                                    }
                                }
                                other => other,
                            };
                            attach.map_err(|(_, e)| ("attach", format!("session {session}: attach: {e}")))?;
                            if let Some(title) = r.title {
                                bridge.open_step(session, "set_session_name", json!({"type":"set_session_name","name":title})).await.map_err(|(_, e)| ("set_session_name", e))?;
                            }
                            if let Some(prompt) = r.prompt {
                                bridge.open_step(session, "prompt", json!({"type":"prompt","message":prompt,"streamingBehavior":"followUp"})).await.map_err(|(_, e)| ("prompt", e))?;
                            }
                            Ok::<(), (&str, String)>(())
                        }.await;
                        if let Err((step, message)) = result {
                            eprintln!("{message}");
                            bridge
                                .buffers
                                .lock()
                                .unwrap()
                                .entry(session.clone())
                                .or_default()
                                .record(json!({"type":"nova_error","step":step,"message":message}));
                        }
                    });
                    let _ = queued_rx.await;
                    Ok(Message::SessionOpenResult(SessionOpenResult { session }))
                }
                Message::SessionSend(r) => {
                    validate(&r.session)?;
                    self.attach(&r.session).await?;
                    let result = self.client.as_ref().unwrap().request(&r.session, json!({"type":"prompt","message":r.message,"streamingBehavior":"followUp"})).await.map_err(error)?;
                    Ok(Message::SessionSendResult(SessionSendResult {
                        accepted: result["success"].as_bool().unwrap_or(false),
                    }))
                }
                Message::SessionRead(r) => {
                    if r.max.is_some_and(|max| !(1..=500).contains(&max)) {
                        return Err((ErrorCode::Invalid, "max must be between 1 and 500".into()));
                    }
                    validate(&r.session)?;
                    if let Err(e) = self.attach(&r.session).await {
                        let has_error =
                            self.buffers
                                .lock()
                                .unwrap()
                                .get(&r.session)
                                .is_some_and(|b| {
                                    b.records.iter().any(|r| r.record["type"] == "nova_error")
                                });
                        if !has_error {
                            return Err(e);
                        }
                    }
                    let state = self
                        .client
                        .as_ref()
                        .unwrap()
                        .list()
                        .await
                        .ok()
                        .and_then(|sessions| sessions.into_iter().find(|s| s.id == r.session))
                        .and_then(|s| s.state.as_str().map(str::to_owned));
                    let mut buffers = self.buffers.lock().unwrap();
                    let b = buffers.get_mut(&r.session).unwrap();
                    if let Some(state) = state {
                        b.state = state;
                    }
                    let records: Vec<_> = b
                        .records
                        .iter()
                        .filter(|v| v.seq > r.since_seq.unwrap_or(0))
                        .take(r.max.unwrap_or(100) as usize)
                        .cloned()
                        .collect();
                    let seq = records.last().map_or(r.since_seq.unwrap_or(0), |v| v.seq);
                    Ok(Message::SessionReadResult(SessionReadResult {
                        state: b.state.clone(),
                        seq,
                        records,
                        questions: b.questions.clone(),
                    }))
                }
                Message::SessionAnswer(r) | Message::SessionAnswerVerified(r) => {
                    let verified = verified_answer;
                    validate(&r.session)?;
                    let answer = match (r.confirmed, r.value, r.cancelled) {
                        (Some(v), None, None) => Answer::Confirmed(v),
                        (None, Some(v), None) => Answer::Value(v),
                        (None, None, Some(true)) => Answer::Cancelled,
                        _ => {
                            return Err((
                                ErrorCode::Invalid,
                                "exactly one answer is required".into(),
                            ))
                        }
                    };
                    let outcome = self
                        .client
                        .as_ref()
                        .unwrap()
                        .answer(&r.session, &r.question, answer)
                        .await
                        .map_err(error)?;
                    eprintln!("session answer: {outcome:?}");
                    if outcome == AnswerOutcome::Resolved {
                        if let Some(b) = self.buffers.lock().unwrap().get_mut(&r.session) {
                            b.questions.retain(|q| q["id"] != r.question);
                        }
                    }
                    if verified {
                        Ok(Message::SessionAnswerVerifiedResult(SessionAnswerResult {
                            ok: outcome == AnswerOutcome::Resolved,
                        }))
                    } else {
                        Ok(Message::SessionAnswerResult(SessionAnswerResult { ok: true }))
                    }
                }
                Message::SessionClose(r) => {
                    validate(&r.session)?;
                    self.client
                        .as_ref()
                        .unwrap()
                        .close(&r.session)
                        .await
                        .map_err(error)?;
                    self.buffers.lock().unwrap().remove(&r.session);
                    Ok(Message::SessionCloseResult(SessionCloseResult { ok: true }))
                }
                _ => unreachable!(),
            }
        }
    }
    async fn collect_events(
        mut events: tokio::sync::broadcast::Receiver<Value>,
        buffers: Buffers,
        closed: Arc<AtomicBool>,
    ) {
        loop {
            match events.recv().await {
                Ok(v) => {
                    if v["type"] == "nova_gss_closed" {
                        closed.store(true, Ordering::Release);
                        break;
                    }
                    if let Some(session) = v["session"].as_str() {
                        if let Some(buffer) = buffers.lock().unwrap().get_mut(session) {
                            if buffer.attached
                                && v["type"] == "event"
                                && v["record"]["type"] == "extension_ui_request"
                                && v["record"]["method"] == "notify"
                            {
                                if let Some(message) = v["record"]["message"].as_str() {
                                    let _ = NOTICES
                                        .get_or_init(|| tokio::sync::broadcast::channel(256).0)
                                        .send((session.to_owned(), message.to_owned()));
                                }
                            }
                            buffer.event(v.clone());
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    eprintln!("session events lagged; {n} dropped");
                    for buffer in buffers.lock().unwrap().values_mut() {
                        buffer.event(
                            json!({"type":"event","record":{"type":"nova_gap","dropped":n}}),
                        );
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    closed.store(true, Ordering::Release);
                    break;
                }
            }
        }
    }
    fn validate(s: &str) -> Result<(), (ErrorCode, String)> {
        if s.is_empty() {
            Err((ErrorCode::Invalid, "session must not be empty".into()))
        } else {
            Ok(())
        }
    }
    struct ReplaySession {
        client: Arc<GssClient>,
        buffers: Buffers,
        session: String,
        answered: Vec<String>,
    }
    impl crate::question_replay::Session for ReplaySession {
        async fn current(&mut self) -> Option<Value> {
            self.buffers.lock().unwrap().get(&self.session)?.questions.last().cloned()
        }
        async fn changed(&mut self) { tokio::time::sleep(std::time::Duration::from_millis(50)).await; }
        async fn answer(&mut self, id: &str, value: &str) -> Result<bool, String> {
            let resolved = self.client.answer(&self.session, id, Answer::Value(value.to_owned())).await
                .map_err(|e| e.to_string())? == AnswerOutcome::Resolved;
            if resolved {
                self.answered.push(id.to_owned());
                if let Some(buffer) = self.buffers.lock().unwrap().get_mut(&self.session) {
                    buffer.questions.retain(|q| q["id"] != id);
                }
            }
            Ok(resolved)
        }
    }
    fn round(question: &Value) -> Option<crate::question_rounds::Round> {
        if question["method"] != "select" { return None; }
        let options = question["options"].as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()?;
        crate::question_rounds::parse_round(&options)
    }
    async fn release_when_ready(guard: Replaying, buffers: Buffers, session: String, answered: Vec<String>, limit: std::time::Duration) {
        let _guard = guard;
        let _ = tokio::time::timeout(limit, async {
            loop {
                let pending = buffers.lock().unwrap().get(&session).is_some_and(|buffer| {
                    buffer.attached && buffer.questions.iter().any(|question| {
                        question["id"].as_str().is_some_and(|id| !answered.iter().any(|old| old == id))
                    })
                });
                if pending { break; }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }).await;
    }
    fn replay_error(session: &str, failure: crate::question_replay::Failure, progress: Option<(usize, usize)>) -> (ErrorCode, String) {
        use crate::question_replay::Failure;
        eprintln!("session {session}: replay failure {failure:?}");
        let code = match failure { Failure::Invalid => ErrorCode::Invalid, Failure::Changed => ErrorCode::NotFound, Failure::Timeout => ErrorCode::Timeout, Failure::Unconfirmed => ErrorCode::Internal };
        let message = match (failure, progress) {
            (Failure::Invalid, Some((answered, total))) if answered > 0 => format!("Se han contestado {answered} de {total} preguntas; la siguiente respuesta no es válida."),
            (Failure::Invalid, _) => "respuesta no válida".into(),
            (Failure::Changed, Some((answered, total))) if answered > 0 => format!("Se han contestado {answered} de {total} preguntas; la siguiente ha cambiado y sigue pendiente."),
            (Failure::Changed, _) => "La pregunta ha cambiado; vuelve a leerla".into(),
            (_, Some((answered, total))) if answered > 0 => format!("Se han contestado {answered} de {total} preguntas; no se sabe qué ha pasado con la siguiente. Mira la sesión antes de repetir."),
            (Failure::Timeout, _) => "El agente no ha respondido a tiempo; mira la sesión antes de repetir.".into(),
            (Failure::Unconfirmed, _) => "No se sabe si la respuesta ha llegado; mira la sesión antes de repetir.".into(),
        };
        (code, message)
    }
    async fn answer_choices(r: SessionAnswer, verified: bool) -> Result<Message, (ErrorCode, String)> {
        let (client, buffers) = {
            let mut bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
            bridge.connect().await?;
            validate(&r.session)?;
            (bridge.client.as_ref().unwrap().clone(), bridge.buffers.clone())
        };
        if r.values.is_some() && (r.confirmed.is_some() || r.cancelled.is_some()) {
            return Err((ErrorCode::Invalid, "exactly one answer is required".into()));
        }
        let (question, records) = {
            let buffers = buffers.lock().unwrap();
            let buffer = buffers.get(&r.session).ok_or_else(|| (ErrorCode::NotFound, "La pregunta ha cambiado; vuelve a leerla".into()))?;
            let question = buffer.questions.iter().find(|q| q["id"] == r.question).cloned()
                .ok_or_else(|| (ErrorCode::NotFound, "La pregunta ha cambiado; vuelve a leerla".into()))?;
            (question, buffer.records.iter().map(|r| r.record.clone()).collect::<Vec<_>>())
        };
        if !r.following.is_empty() {
            use crate::question_replay::{Planned, Stopped};
            let invalid = || (ErrorCode::Invalid, "respuesta no válida".to_owned());
            if r.confirmed.is_some() || r.cancelled.is_some() { return Err(invalid()); }
            let (labels, info) = crate::question_info::describe(&question, &records).ok_or_else(invalid)?;
            if info.following.len() != r.following.len() { return Err(invalid()); }
            let titles = crate::question_info::following_titles(&question, &records).ok_or_else(invalid)?;
            if titles.len() != r.following.len() { return Err(invalid()); }
            let make = |title: String, labels: Vec<String>, info: &nova_proto::QuestionInfo, values: Vec<String>, text: String, first: bool| {
                let (values, text) = if (first || !info.multi) && values.is_empty() && labels.contains(&text) { (vec![text], String::new()) } else { (values, text) };
                Planned { title, labels, multi: info.multi, free_text: info.free_text, values, text }
            };
            let mut steps = vec![make(question["title"].as_str().ok_or_else(invalid)?.to_owned(), labels, &info, r.values.clone().unwrap_or_default(), r.value.clone().unwrap_or_default(), true)];
            for ((following, answer), title) in info.following.iter().zip(&r.following).zip(titles) {
                steps.push(make(title, following.options.clone(), &following.question, answer.values.clone(), answer.value.clone(), false));
            }
            let mut adapter = ReplaySession { client, buffers, session: r.session.clone(), answered: Vec::new() };
            let replaying = Replaying::new(&r.session);
            let result = crate::question_replay::answer_questionnaire(&mut adapter, &r.question, &steps, std::time::Duration::from_secs(10)).await;
            if result.is_ok() {
                tokio::spawn(release_when_ready(replaying, adapter.buffers.clone(), adapter.session.clone(), adapter.answered.clone(), std::time::Duration::from_secs(1)));
            }
            return match result {
                Ok(()) => Ok(if verified { Message::SessionAnswerVerifiedResult(SessionAnswerResult { ok: true }) } else { Message::SessionAnswerResult(SessionAnswerResult { ok: true }) }),
                Err(Stopped::Invalid) => Err(replay_error(&r.session, crate::question_replay::Failure::Invalid, None)),
                Err(Stopped::After { answered, failure }) => Err(replay_error(&r.session, failure, Some((answered, steps.len())))),
            };
        }
        let values_present = r.values.is_some();
        let wanted = r.values.clone().unwrap_or_else(|| r.value.clone().into_iter().collect());
        let mut adapter = ReplaySession { client, buffers, session: r.session.clone(), answered: Vec::new() };
        let result = if round(&question).is_some() {
            let replaying = Replaying::new(&r.session);
            let result = crate::question_replay::answer_many(&mut adapter, &r.question, &wanted,
                if values_present { r.value.as_deref() } else { None }, std::time::Duration::from_secs(10)).await;
            if result.is_ok() {
                let buffers = adapter.buffers.clone();
                let session = adapter.session.clone();
                let answered = adapter.answered.clone();
                tokio::spawn(release_when_ready(replaying, buffers, session, answered, std::time::Duration::from_secs(1)));
            }
            result
        } else {
            let text = r.value.as_deref().filter(|v| !v.trim().is_empty());
            let value = match (wanted.as_slice(), text) {
                ([value], None) if !values_present || (question["method"] == "select" && question["options"].as_array().is_some_and(|options| options.iter().any(|option| option.as_str() == Some(value)))) => Some(value.as_str()),
                ([], Some(text)) => Some(text),
                _ => None,
            };
            match value {
                None => Err(crate::question_replay::Failure::Invalid),
                Some(value) => {
                    use crate::question_replay::Session;
                    match adapter.answer(&r.question, value).await {
                        Ok(true) => Ok(()), _ => Err(crate::question_replay::Failure::Unconfirmed),
                    }
                }
            }
        };
        match result {
            Ok(()) => Ok(if verified { Message::SessionAnswerVerifiedResult(SessionAnswerResult { ok: true }) } else { Message::SessionAnswerResult(SessionAnswerResult { ok: true }) }),
            Err(failure) => Err(replay_error(&r.session, failure, None)),
        }
    }
    pub(crate) async fn dispatch(m: Message) -> Result<Message, (ErrorCode, String)> {
        if let Message::SessionAnswer(r) | Message::SessionAnswerVerified(r) = &m {
            let choices = if r.values.is_some() || !r.following.is_empty() { true } else if let Some(value) = &r.value {
                let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                let buffers = bridge.buffers.lock().unwrap();
                buffers.get(&r.session).and_then(|b| b.questions.iter().find(|q| q["id"] == r.question))
                    .and_then(round).is_some_and(|round| round.options.iter().any(|(label, _)| label == value))
            } else { false };
            if choices {
                let verified = matches!(&m, Message::SessionAnswerVerified(_));
                return answer_choices(r.clone(), verified).await;
            }
        }
        let mut bridge = BRIDGE
            .get_or_init(|| AsyncMutex::new(Bridge::default()))
            .lock()
            .await;
        let result = bridge.run(m).await;
        if matches!(&result, Err((_, msg)) if msg.starts_with("server connection closed:")) {
            bridge.client = None;
            for b in bridge.buffers.lock().unwrap().values_mut() {
                b.attached = false;
            }
        }
        result
    }
    pub(crate) async fn refresh_snapshot(session: &str) -> Result<(), (ErrorCode, String)> {
        let client = GssClient::connect_with_start(None, || async {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "server unavailable"))
        }).await.map_err(error)?;
        let snapshot = client.attach(session).await.map_err(error)?;
        let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
        let mut buffers = bridge.buffers.lock().unwrap();
        if let Some(buffer) = buffers.get_mut(session) {
            // The refresh uses another connection: its snapshot is not ordered
            // with question and state events on the bridge connection.
            let questions = std::mem::take(&mut buffer.questions);
            buffer.snapshot_messages(snapshot.messages, false);
            buffer.questions = questions;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[cfg(target_os = "linux")]
        #[tokio::test]
        async fn attached_buffer_does_not_make_bridge_busy() {
            let bridge = AsyncMutex::new(Bridge::default());
            {
                let bridge = bridge.lock().await;
                bridge.buffers.lock().unwrap().insert("idle-screen-test".into(), Buffer { attached: true, ..Buffer::default() });
            }
            assert!(bridge_is_idle(&bridge), "attached buffers must not block screen announcement");
            let _locked = bridge.lock().await;
            assert!(!bridge_is_idle(&bridge), "a bridge operation must remain busy");
        }
        #[test]
        fn replay_failures_keep_uncertain_codes_and_progress() {
            use crate::question_replay::Failure;
            for (failure, code, message) in [
                (Failure::Changed, ErrorCode::NotFound, "La pregunta ha cambiado; vuelve a leerla"),
                (Failure::Timeout, ErrorCode::Timeout, "El agente no ha respondido a tiempo; mira la sesión antes de repetir."),
                (Failure::Unconfirmed, ErrorCode::Internal, "No se sabe si la respuesta ha llegado; mira la sesión antes de repetir."),
            ] {
                assert_eq!(replay_error("session", failure, None), (code, message.into()));
            }
            for (failure, code) in [(Failure::Timeout, ErrorCode::Timeout), (Failure::Unconfirmed, ErrorCode::Internal)] {
                assert_eq!(replay_error("session", failure, Some((1, 3))), (code, "Se han contestado 1 de 3 preguntas; no se sabe qué ha pasado con la siguiente. Mira la sesión antes de repetir.".into()));
            }
            assert_eq!(replay_error("session", Failure::Changed, Some((1, 3))), (ErrorCode::NotFound, "Se han contestado 1 de 3 preguntas; la siguiente ha cambiado y sigue pendiente.".into()));
            assert_eq!(replay_error("session", Failure::Invalid, Some((1, 3))), (ErrorCode::Invalid, "Se han contestado 1 de 3 preguntas; la siguiente respuesta no es válida.".into()));
        }
        #[test]
        fn refresh_and_reattachment_markers_preserve_sequence() {
            let mut buffer = Buffer::default();
            buffer.snapshot(Snapshot { messages: vec![json!({"timestamp":1000})], state: json!("idle"), questions: vec![] });
            let seq = buffer.seq;
            buffer.snapshot_messages(vec![json!({"timestamp":1000})], false);
            assert_eq!(buffer.seq, seq);
            buffer.snapshot(Snapshot { messages: vec![json!({"timestamp":2000})], state: json!("idle"), questions: vec![] });
            let records: Vec<_> = buffer.records.iter().filter(|r| r.seq > seq).collect();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].record["type"], "nova_reattached");
            assert!(records[0].seq < records[1].seq);
        }

        #[test]
        fn reattachment_replaces_older_snapshot_and_authoritative_questions() {
            let mut buffer = Buffer::default();
            buffer.snapshot(Snapshot { messages: vec![json!({"role":"assistant","timestamp":1000,"content":"old"})], state: json!("idle"), questions: vec![json!({"id":"q"})] });
            buffer.snapshot(Snapshot { messages: vec![json!({"role":"assistant","timestamp":2000,"content":"new"})], state: json!("idle"), questions: vec![] });
            assert!(buffer.records.iter().any(|r| r.record["content"] == "new"));
            assert!(!buffer.records.iter().any(|r| r.record["content"] == "old"));
            assert!(buffer.questions.is_empty());
            buffer.snapshot(Snapshot { messages: vec![], state: json!("waiting"), questions: vec![json!({"id":"old"})] });
            buffer.snapshot(Snapshot { messages: vec![], state: json!("waiting"), questions: vec![json!({"id":"new"})] });
            assert_eq!(buffer.questions, vec![json!({"id":"new"})]);
        }

        #[tokio::test(start_paused = true)]
        async fn busy_bridge_does_not_block_waiting_event() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{
                io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
                net::UnixListener,
                time::{advance, timeout, Duration},
            };
            let guard = BRIDGE
                .get_or_init(|| AsyncMutex::new(Bridge::default()))
                .lock()
                .await;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("server.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            let task = tokio::spawn(crate::attention::watch_socket(
                Arc::new(crate::Handler::new("node", tx)),
                Some(path),
            ));
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            lines.next_line().await.unwrap().unwrap();
            write
                .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
                .await
                .unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = |state| {
                format!(
                    "{}\n",
                    json!({"type":"sessions","sessions":[{"id":"s","title":"t","cwd":"/tmp","state":state,"since":1}]})
                )
            };
            write.write_all(list("working").as_bytes()).await.unwrap();
            assert!(
                matches!(rx.recv().await.unwrap().message, Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::Cleared)
            );
            write.write_all(list("waiting").as_bytes()).await.unwrap();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            advance(Duration::from_secs(2)).await;
            let event = timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("busy bridge blocked attention")
                .unwrap();
            let Message::AttentionEvent(event) = event.message else {
                panic!("expected event")
            };
            assert_eq!(event.kind, nova_proto::AttentionKind::NeedsYou);
            assert_eq!((event.detail, event.question_id), (None, None));
            task.abort();
            drop(guard);
        }

        #[tokio::test]
        async fn replay_suppresses_and_reissues_pending_question() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{timeout, Duration}};
            for has_question in [true, false] {
                let id = if has_question { "replay-next" } else { "replay-none" };
                let guard = Replaying::new(id);
                {
                    let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                    bridge.buffers.lock().unwrap().insert(id.into(), Buffer { attached: true, questions: vec![json!({"method":"select","id":"old","title":"Q","options":["A"]})], ..Buffer::default() });
                }
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("server.sock");
                let listener = UnixListener::bind(&path).unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                let task = tokio::spawn(crate::attention::watch_socket(Arc::new(crate::Handler::new("node", tx)), Some(path)));
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
                assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err(), "sent while replaying");
                for (qid, title) in [("middle-1", "Second"), ("middle-2", "Third")] {
                    {
                        let bridge = BRIDGE.get().unwrap().lock().await;
                        bridge.buffers.lock().unwrap().get_mut(id).unwrap().questions = vec![json!({"method":"select","id":qid,"title":title,"options":["A"]})];
                    }
                    write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
                    assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err(), "intermediate questionnaire attention");
                }
                {
                    let bridge = BRIDGE.get().unwrap().lock().await;
                    let mut buffers = bridge.buffers.lock().unwrap();
                    buffers.get_mut(id).unwrap().questions = if has_question { vec![json!({"method":"select","id":"new","title":"Next","options":["B"]})] } else { vec![] };
                }
                drop(guard);
                if has_question {
                    let Message::AttentionEvent(event) = timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap().message else { panic!("expected attention") };
                    assert_eq!(event.kind, nova_proto::AttentionKind::NeedsYou);
                    assert_eq!(event.question_id.as_deref(), Some("new"));
                }
                assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err());
                task.abort();
                let bridge = BRIDGE.get().unwrap().lock().await;
                bridge.buffers.lock().unwrap().remove(id);
            }
        }

        #[tokio::test]
        async fn replay_done_unknown_question_state_and_pending_finished() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{sleep, timeout, Duration}};
            for mode in ["detached", "busy", "finished"] {
                let id = format!("replay-done-{mode}");
                let guard = Replaying::new(&id);
                {
                    let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                    bridge.buffers.lock().unwrap().insert(id.clone(), Buffer { attached: mode != "detached", ..Buffer::default() });
                }
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("server.sock");
                let listener = UnixListener::bind(&path).unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                let watcher = tokio::spawn(crate::attention::watch_socket(Arc::new(crate::Handler::new("node", tx)), Some(path)));
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":state,"since":1}]}));
                write.write_all(list(if mode == "finished" { "working" } else { "waiting" }).as_bytes()).await.unwrap();
                if mode == "finished" {
                    assert!(matches!(timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap().message, Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::Cleared));
                    write.write_all(list("idle").as_bytes()).await.unwrap();
                    sleep(Duration::from_millis(100)).await;
                } else {
                    assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err());
                }
                let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
                let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
                let holder = if mode == "busy" {
                    Some(tokio::spawn(async move {
                        let _lock = BRIDGE.get().unwrap().lock().await;
                        let _ = locked_tx.send(());
                        let _ = release_rx.await;
                    }))
                } else { None };
                if mode == "busy" { locked_rx.await.unwrap(); }
                drop(guard);
                let Message::AttentionEvent(event) = timeout(Duration::from_secs(4), rx.recv()).await.expect("watcher blocked or lost event").unwrap().message else { panic!("expected attention") };
                assert_eq!(event.kind, if mode == "finished" { nova_proto::AttentionKind::Finished } else { nova_proto::AttentionKind::NeedsYou });
                let _ = release_tx.send(());
                if let Some(holder) = holder { holder.await.unwrap(); }
                assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err());
                watcher.abort();
                let bridge = BRIDGE.get().unwrap().lock().await;
                bridge.buffers.lock().unwrap().remove(&id);
            }
        }

        #[tokio::test]
        async fn delayed_replay_release_and_timeout() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{sleep, timeout, Duration}};
            use std::sync::atomic::AtomicU16;
            for next in [true, false] {
                let id = if next { "delayed-replay-new" } else { "delayed-replay-timeout" };
                let guard = Replaying::new(id);
                let buffers = {
                    let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                    let buffers = bridge.buffers.clone();
                    let mut buffer = Buffer { attached: true, questions: vec![json!({"method":"select","id":"old","title":"Old","options":["A"]})], ..Buffer::default() };
                    buffer.record(json!({"role":"assistant","content":[{"type":"toolCall","name":"ask_user_question","arguments":{"questions":[{"question":"Q","header":"H","options":[{"label":"A","description":"Alpha"},{"label":"B","description":"Beta"}]}]}}]}));
                    buffers.lock().unwrap().insert(id.into(), buffer);
                    buffers
                };
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("server.sock");
                let listener = UnixListener::bind(&path).unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                let watcher = tokio::spawn(crate::attention::watch_socket_inner(Arc::new(crate::Handler::new("node", tx)), Some(path), Arc::new(AtomicU16::new(19))));
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
                assert!(timeout(Duration::from_millis(100), rx.recv()).await.is_err());
                let started = tokio::time::Instant::now();
                let release = tokio::spawn(release_when_ready(guard, buffers.clone(), id.into(), vec!["old".into()], Duration::from_millis(450)));
                assert!(timeout(Duration::from_millis(200), rx.recv()).await.is_err(), "sent before next question");
                assert!(is_replaying(id), "guard released early");
                if next {
                    buffers.lock().unwrap().get_mut(id).unwrap().questions.push(json!({"method":"select","id":"new","title":"H: Q","options":["[ ] A","[x] B","Done"]}));
                    let Message::AttentionEvent(event) = timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap().message else { panic!("expected attention") };
                    assert_eq!(event.kind, nova_proto::AttentionKind::NeedsYou);
                    assert_eq!(event.question_id.as_deref(), Some("new"));
                    assert_eq!(event.options, Some(vec!["A".into(), "B".into()]));
                    let info = event.question.unwrap();
                    assert!(info.multi);
                    assert_eq!(info.descriptions, vec![Some("Alpha".into()), Some("Beta".into())]);
                } else {
                    // The answered question remains in the buffer and must not extend replay.
                    buffers.lock().unwrap().get_mut(id).unwrap().questions.clear();
                    timeout(Duration::from_secs(2), release).await.unwrap().unwrap();
                    assert!(started.elapsed() >= Duration::from_millis(400));
                    assert!(!is_replaying(id));
                    assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err(), "sent without a pending question");
                }
                assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err(), "extra attention");
                watcher.abort();
                buffers.lock().unwrap().remove(id);
                sleep(Duration::from_millis(10)).await;
            }
        }

        #[tokio::test]
        async fn fetched_question_respects_minor() {
            use std::sync::atomic::AtomicU16;
            let id = "fetched-question-test";
            assert!(question(id).3, "question must not be in an attached buffer");
            let read = SessionReadResult {
                state: "waiting".into(), seq: 1,
                records: vec![SessionRecord { seq: 1, record: json!({"role":"assistant","content":[{"type":"toolCall","name":"ask_user_question","arguments":{"questions":[{"question":"Q","header":"H","options":[{"label":"A","description":"Alpha"},{"label":"B","description":"Beta"}]}]}}]}) }],
                questions: vec![json!({"method":"select","id":"fetched","title":"H: Q","options":["[ ] A","[x] B","Done"]})],
            };
            for version in [19, 18] {
                let (detail, question_id, options, described) = crate::attention::question_fields_from_read(&read).unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(2);
                let handler = crate::Handler::new("node", tx);
                let event = nova_proto::AttentionEvent { session: id.into(), kind: nova_proto::AttentionKind::NeedsYou, title: "t".into(), cwd: "/tmp".into(), since: 1, detail, question_id, options, question: None, update_only: true };
                crate::attention::send_for_minor_described(&handler, event, &AtomicU16::new(version), described).await;
                let Message::AttentionEvent(event) = rx.recv().await.unwrap().message else { panic!("expected attention") };
                assert_eq!(event.question_id.as_deref(), Some("fetched"));
                assert_eq!(event.detail.as_deref(), Some("H: Q"));
                assert!(event.update_only);
                if version == 19 {
                    assert_eq!(event.options, Some(vec!["A".into(), "B".into()]));
                    let info = event.question.unwrap();
                    assert!(info.multi);
                    assert_eq!(info.descriptions, vec![Some("Alpha".into()), Some("Beta".into())]);
                } else {
                    assert_eq!(event.options, Some(vec!["[ ] A".into(), "[x] B".into(), "Done".into()]));
                    assert!(event.question.is_none());
                }
                assert!(rx.try_recv().is_err());
            }
        }

        #[tokio::test]
        async fn waiting_select_respects_question_minor() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{timeout, Duration}};
            use std::sync::atomic::AtomicU16;
            let id = "select-minor-test";
            {
                let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                let mut buffer = Buffer { attached: true, questions: vec![json!({"method":"select","id":"q", "title":"H: Q", "options":["[ ] A","[x] B","Done"]})], ..Buffer::default() };
                buffer.record(json!({"role":"assistant","content":[{"type":"toolCall","name":"ask_user_question","arguments":{"questions":[{"question":"Q","header":"H","options":[{"label":"A","description":"Alpha"},{"label":"B","description":"Beta"}]}]}}]}));
                bridge.buffers.lock().unwrap().insert(id.into(), buffer);
            }
            for version in [19, 18] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("server.sock");
                let listener = UnixListener::bind(&path).unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                let task = tokio::spawn(crate::attention::watch_socket_inner(Arc::new(crate::Handler::new("node", tx)), Some(path), Arc::new(AtomicU16::new(version))));
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
                let Message::AttentionEvent(event) = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap().message else { panic!("expected attention") };
                if version == 19 {
                    assert_eq!(event.options, Some(vec!["A".into(), "B".into()]));
                    let info = event.question.unwrap();
                    assert!(info.multi);
                    assert_eq!(info.descriptions, vec![Some("Alpha".into()), Some("Beta".into())]);
                } else {
                    assert_eq!(event.options, Some(vec!["[ ] A".into(), "[x] B".into(), "Done".into()]));
                    assert!(event.question.is_none());
                }
                task.abort();
            }
            let bridge = BRIDGE.get().unwrap().lock().await;
            bridge.buffers.lock().unwrap().remove(id);
        }

        #[tokio::test]
        async fn waiting_event_carries_select_options_from_attached_session() {
            let _test_guard = REPLAY_TEST_LOCK.lock().await;
            use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, time::{timeout, Duration}};
            let id = "select-options-test";
            {
                let bridge = BRIDGE.get_or_init(|| AsyncMutex::new(Bridge::default())).lock().await;
                bridge.buffers.lock().unwrap().insert(id.into(), Buffer {
                    attached: true,
                    questions: vec![json!({"type":"extension_ui_request","method":"select","id":"q-1","title":"¿Cuál?","options":[" rojo ","azúl 🐈"]})],
                    ..Buffer::default()
                });
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("server.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            let task = tokio::spawn(crate::attention::watch_socket(Arc::new(crate::Handler::new("node", tx)), Some(path)));
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            lines.next_line().await.unwrap().unwrap();
            write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            write.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":id,"title":"t","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
            let event = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            let Message::AttentionEvent(event) = event.message else { panic!("expected attention") };
            assert_eq!(event.kind, nova_proto::AttentionKind::NeedsYou);
            assert_eq!(event.detail.as_deref(), Some("¿Cuál?"));
            assert_eq!(event.question_id.as_deref(), Some("q-1"));
            assert_eq!(event.options, Some(vec![" rojo ".into(), "azúl 🐈".into()]));
            task.abort();
            let bridge = BRIDGE.get().unwrap().lock().await;
            bridge.buffers.lock().unwrap().remove(id);
        }

        #[tokio::test]
        async fn lag_marks_gap_and_continues() {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                let (tx, rx) = tokio::sync::broadcast::channel(2);
                let buffers: Buffers = Arc::default();
                buffers.lock().unwrap().insert(
                    "s".into(),
                    Buffer {
                        attached: true,
                        ..Buffer::default()
                    },
                );
                for i in 0..4 {
                    tx.send(json!({"type":"event","session":"s","record":{"i":i}}))
                        .unwrap();
                }
                let closed = Arc::new(AtomicBool::new(false));
                let task = tokio::spawn(collect_events(rx, buffers.clone(), closed.clone()));
                tokio::task::yield_now().await;
                tx.send(json!({"type":"event","session":"s","record":{"i":4}}))
                    .unwrap();
                drop(tx);
                task.await.unwrap();
                let map = buffers.lock().unwrap();
                let b = &map["s"];
                assert_eq!(b.records[0].record, json!({"type":"nova_gap","dropped":2}));
                assert_eq!(b.records.back().unwrap().record, json!({"i":4}));
                assert_eq!(b.seq, 4);
                assert!(closed.load(Ordering::Acquire));
            })
            .await
            .unwrap();
        }
    }
}
#[cfg(unix)]
pub(crate) use unix::{dispatch, notices, question, question_state, question_complete, question_fields, refresh_snapshot, is_replaying, replay_done};
#[cfg(target_os = "linux")]
pub(crate) use unix::is_idle;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use unix::{lock_for_test, REPLAY_TEST_LOCK};
