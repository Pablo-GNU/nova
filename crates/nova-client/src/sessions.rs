use nova_proto::{ErrorCode, Message};

pub(crate) fn is_session(m: &Message) -> bool {
    matches!(
        m,
        Message::SessionList(_)
            | Message::SessionOpen(_)
            | Message::SessionSend(_)
            | Message::SessionRead(_)
            | Message::SessionAnswer(_)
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
        SessionReadResult, SessionRecord, SessionSendResult,
    };
    use serde_json::{json, Value};
    use std::{
        collections::{HashMap, VecDeque},
        sync::{Arc, Mutex, OnceLock},
    };
    use tokio::sync::Mutex as AsyncMutex;

    #[derive(Default)]
    struct Buffer {
        seq: u64,
        records: VecDeque<SessionRecord>,
        questions: Vec<Value>,
        state: String,
        attached: bool,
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
        fn snapshot(&mut self, s: Snapshot) {
            self.state = s.state.as_str().unwrap_or("idle").to_owned();
            self.questions = s.questions;
            for m in s.messages {
                self.record(m);
            }
            self.attached = true;
            for v in std::mem::take(&mut self.pending) {
                self.event(v);
            }
        }
    }
    type Buffers = Arc<Mutex<HashMap<String, Buffer>>>;
    #[derive(Default)]
    struct Bridge {
        client: Option<GssClient>,
        buffers: Buffers,
    }
    static BRIDGE: OnceLock<AsyncMutex<Bridge>> = OnceLock::new();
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
            if self.client.as_ref().is_some_and(GssClient::is_closed) {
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
            let mut events = client.subscribe();
            let buffers = self.buffers.clone();
            tokio::spawn(async move {
                while let Ok(v) = events.recv().await {
                    if let Some(session) = v["session"].as_str() {
                        if let Some(buffer) = buffers.lock().unwrap().get_mut(session) {
                            buffer.event(v.clone());
                        }
                    }
                }
            });
            self.client = Some(client);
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
                Err(e) => {
                    self.buffers.lock().unwrap().remove(session);
                    return Err(error(e));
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
        async fn run(&mut self, m: Message) -> Result<Message, (ErrorCode, String)> {
            self.connect().await?;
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
                    self.attach(&session).await?;
                    if let Some(title) = r.title {
                        self.client
                            .as_ref()
                            .unwrap()
                            .request(&session, json!({"type":"set_session_name","name":title}))
                            .await
                            .map_err(error)?;
                    }
                    if let Some(prompt) = r.prompt {
                        self.client.as_ref().unwrap().request(&session, json!({"type":"prompt","message":prompt,"streamingBehavior":"followUp"})).await.map_err(error)?;
                    }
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
                    validate(&r.session)?;
                    self.attach(&r.session).await?;
                    let state = self
                        .client
                        .as_ref()
                        .unwrap()
                        .list()
                        .await
                        .map_err(error)?
                        .into_iter()
                        .find(|s| s.id == r.session)
                        .and_then(|s| s.state.as_str().map(str::to_owned));
                    let mut buffers = self.buffers.lock().unwrap();
                    let b = buffers.get_mut(&r.session).unwrap();
                    if let Some(state) = state {
                        b.state = state;
                    }
                    Ok(Message::SessionReadResult(SessionReadResult {
                        state: b.state.clone(),
                        seq: b.seq,
                        records: b
                            .records
                            .iter()
                            .filter(|v| v.seq > r.since_seq.unwrap_or(0))
                            .take(r.max.unwrap_or(100) as usize)
                            .cloned()
                            .collect(),
                        questions: b.questions.clone(),
                    }))
                }
                Message::SessionAnswer(r) => {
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
                    Ok(Message::SessionAnswerResult(SessionAnswerResult {
                        ok: true,
                    }))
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
    fn validate(s: &str) -> Result<(), (ErrorCode, String)> {
        if s.is_empty() {
            Err((ErrorCode::Invalid, "session must not be empty".into()))
        } else {
            Ok(())
        }
    }
    pub(crate) async fn dispatch(m: Message) -> Result<Message, (ErrorCode, String)> {
        let mut bridge = BRIDGE
            .get_or_init(|| AsyncMutex::new(Bridge::default()))
            .lock()
            .await;
        let result = bridge.run(m).await;
        if matches!(&result, Err((_, msg)) if msg == "server connection closed") {
            bridge.client = None;
            for b in bridge.buffers.lock().unwrap().values_mut() {
                b.attached = false;
            }
        }
        result
    }
}
#[cfg(unix)]
pub(crate) use unix::dispatch;
