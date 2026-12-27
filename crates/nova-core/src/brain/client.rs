//! Asynchronous JSONL client for a separately managed brain RPC stream.
pub(crate) mod conversations;
use serde_json::{json, Value};
use crate::services::turn_origin::BrainOrigin;
pub use crate::services::turn_origin::TurnOrigin;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot, watch, Mutex as AsyncMutex},
};

#[cfg(test)]
mod scheduled_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test(flavor = "multi_thread")]
    async fn replacement_client_waits_for_running_job() {
        use crate::brain_jobs::{BrainJobs, Kind, Start};
        use std::sync::Condvar;
        let dir = tempfile::tempdir().unwrap();
        let (first_io, _first_peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(first_io);
        let (flag, receiver) = watch::channel(false);
        let first = BrainClient::new(reader, writer).with_job_flag(receiver.clone());
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = release.clone();
        let jobs = BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
            let (lock, cond) = &*worker;
            let mut ready = lock.lock().unwrap();
            while !*ready { ready = cond.wait(ready).unwrap(); }
            0
        }, || false, dir.path().join("lock"), || 42)
            .with_turn_gate(first.job_gate()).with_running_flag(flag);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let (second_io, second_peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(second_io);
        let second = BrainClient::new(reader, writer).with_job_flag(receiver);
        assert!(matches!(second.try_ask_when_idle("scheduled", Duration::from_secs(1)).await,
            Err(BrainError::Busy)));
        let mut lines = BufReader::new(second_peer).lines();
        let ask = tokio::spawn(async move { second.ask("hello", Duration::from_secs(2)).await });
        assert!(tokio::time::timeout(Duration::from_millis(50), lines.next_line()).await.is_err());
        let (lock, cond) = &*release;
        *lock.lock().unwrap() = true;
        cond.notify_all();
        let prompt = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await.unwrap().unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&prompt).unwrap()["type"], "prompt");
        ask.abort();
    }

    #[tokio::test]
    async fn effective_origin_turns_are_unique_across_clients() {
        let (first_io, first_peer) = tokio::io::duplex(8192);
        let (second_io, second_peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(first_io);
        let first = BrainClient::new(reader, writer);
        let (reader, writer) = tokio::io::split(second_io);
        let second = BrainClient::new(reader, writer);
        let mut first_lines = BufReader::new(first_peer).lines();
        let mut second_lines = BufReader::new(second_peer).lines();
        let first_ask = tokio::spawn({
            let client = first.clone();
            async move { client.ask("first", Duration::from_secs(30)).await }
        });
        let second_ask = tokio::spawn({
            let client = second.clone();
            async move { client.ask("second", Duration::from_secs(30)).await }
        });
        first_lines.next_line().await.unwrap().unwrap();
        second_lines.next_line().await.unwrap().unwrap();
        let first_origin = first.effective_origin();
        let second_origin = second.effective_origin();
        assert!(first_origin.running && second_origin.running);
        assert_ne!(first_origin.turn, second_origin.turn);
        first_ask.abort();
        second_ask.abort();
    }

    #[tokio::test]
    async fn effective_origin_tracks_ask_completion_and_cancellation() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let (reader, mut writer) = tokio::io::split(peer);
        let mut lines = BufReader::new(reader).lines();
        let ask = tokio::spawn({ let client = client.clone(); async move { client.ask("first", Duration::from_secs(2)).await } });
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(client.effective_origin().actor_id, "schedule");
        assert!(!client.effective_origin().trusted);
        writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})).as_bytes()).await.unwrap();
        assert_eq!(ask.await.unwrap().unwrap().text, "ok");
        assert_eq!(client.effective_origin().actor_id, "schedule");
        let ask = tokio::spawn({ let client = client.clone(); async move { client.ask("second", Duration::from_secs(30)).await } });
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        ask.abort();
        assert!(ask.await.unwrap_err().is_cancelled());
        assert_eq!(client.effective_origin().actor_id, "schedule");
        assert!(!client.effective_origin().trusted);
    }

    #[tokio::test]
    async fn prompt_images_are_included_only_when_present() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let peer = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(peer);
            let mut lines = BufReader::new(reader).lines();
            for expected in [None, Some(json!([{"type":"image","data":"aGk=","mimeType":"image/png"}]))] {
                let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(prompt.get("images"), expected.as_ref());
                writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
                let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})).as_bytes()).await.unwrap();
            }
        });
        client.ask_with_events("hello", Vec::new(), Duration::from_secs(2), scheduled_origin(), |_| {}).await.unwrap();
        client.ask_with_events("hello", vec![("image/png".into(), "aGk=".into())], Duration::from_secs(2), scheduled_origin(), |_| {}).await.unwrap();
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn scheduled_turn_is_visible_in_active_conversation_history() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let peer = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(peer);
            let mut lines = BufReader::new(reader).lines();
            let mut messages = Vec::new();
            while let Some(line) = lines.next_line().await.unwrap() {
                let cmd: Value = serde_json::from_str(&line).unwrap();
                let data = match cmd["type"].as_str().unwrap() {
                    "prompt" => {
                        messages.push(json!({"role":"user","content":cmd["message"]}));
                        messages.push(json!({"role":"assistant","content":"resultado"}));
                        json!({"disposition":"handled"})
                    }
                    "get_last_assistant_text" => json!({"text":"resultado"}),
                    "get_state" => json!({"sessionId":"session01"}),
                    "get_messages" => json!({"messages":messages}),
                    other => panic!("unexpected command {other}"),
                };
                writer.write_all(format!("{}\n", json!({"type":"response","id":cmd["id"],"success":true,"data":data})).as_bytes()).await.unwrap();
                if cmd["type"] == "get_messages" { break; }
            }
        });
        let prompt = "[Tarea programada «Noticias» — 01/01 01:00 Madrid]\nBusca";
        assert_eq!(client.try_ask_when_idle(prompt, Duration::from_secs(2)).await.unwrap().text, "resultado");
        let history = client.conversation_history().await.unwrap();
        assert_eq!(history, json!({"id":"session01","messages":[{"role":"user","text":prompt},{"role":"assistant","text":"resultado"}]}));
        client.close_stdin();
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn interactive_preempts_scheduled_and_proceeds() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let (reader, mut writer) = tokio::io::split(peer);
        let mut lines = BufReader::new(reader).lines();
        let scheduled = tokio::spawn({ let client = client.clone(); async move { client.try_ask_when_idle("scheduled", Duration::from_secs(30)).await } });
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["message"], "scheduled");
        writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        let user = tokio::spawn({ let client = client.clone(); async move { client.ask("user", Duration::from_secs(2)).await } });
        let abort: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(1), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(abort["type"], "abort");
        assert!(matches!(tokio::time::timeout(Duration::from_secs(1), scheduled).await.unwrap().unwrap(), Err(BrainError::Preempted)));
        writer.write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n").await.unwrap();
        let prompt = loop {
            let command: Value = serde_json::from_str(&tokio::time::timeout(Duration::from_secs(1), lines.next_line()).await.unwrap().unwrap().unwrap()).unwrap();
            if command["type"] == "prompt" { break command; }
            assert_eq!(command["type"], "abort");
        };
        assert_eq!(prompt["message"], "user");
        writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(last["type"], "get_last_assistant_text");
        writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"answer"}})).as_bytes()).await.unwrap();
        assert_eq!(user.await.unwrap().unwrap().text, "answer");
    }

    #[tokio::test]
    async fn interactive_waiter_does_not_preempt_interactive_ask() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let (reader, mut writer) = tokio::io::split(peer);
        let mut lines = BufReader::new(reader).lines();
        let first = tokio::spawn({ let client = client.clone(); async move { client.ask("first", Duration::from_secs(2)).await } });
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        let second = tokio::spawn({ let client = client.clone(); async move { client.ask("second", Duration::from_millis(100)).await } });
        assert!(matches!(second.await.unwrap(), Err(BrainError::Timeout)));
        assert!(tokio::time::timeout(Duration::from_millis(30), lines.next_line()).await.is_err());
        writer.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
        let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        writer.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"first answer"}})).as_bytes()).await.unwrap();
        assert_eq!(first.await.unwrap().unwrap().text, "first answer");
    }

    #[tokio::test]
    async fn scheduled_timeout_never_sends_abort() {
        let (stream, peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        let (reader, mut writer) = tokio::io::split(peer);
        let mut lines = BufReader::new(reader).lines();
        let ask = tokio::spawn({ let client = client.clone(); async move { client.try_ask_when_idle("scheduled", Duration::from_millis(100)).await } });
        let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(prompt["type"], "prompt");
        writer.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
        assert!(matches!(ask.await.unwrap(), Err(BrainError::Timeout)));
        assert!(tokio::time::timeout(Duration::from_millis(30), lines.next_line()).await.is_err());
    }

    #[tokio::test]
    async fn busy_scheduled_ask_never_sends_abort_or_prompt() {
        let (stream, mut peer) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(stream);
        let client = BrainClient::new(reader, writer);
        client.run.send_replace(RunState::Running);
        assert!(matches!(client.try_ask_when_idle("scheduled", Duration::from_secs(1)).await, Err(BrainError::Busy)));
        let mut bytes = [0; 128];
        assert!(tokio::time::timeout(Duration::from_millis(30), peer.read(&mut bytes)).await.is_err());
    }
}

const MAX_LINE: usize = 8 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const STUCK_RESET: Duration = Duration::from_secs(120);
const ABORT_SETTLE_WAIT: Duration = Duration::from_secs(10);
static SPAWN_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_spawn_sequence() -> u64 { SPAWN_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1 }

#[derive(Debug, thiserror::Error)]
pub enum BrainError {
    #[error("brain connection closed")]
    Closed,
    #[error("brain command failed: {0}")]
    Command(String),
    #[error("{0}")]
    Model(String),
    #[error("brain operation timed out")]
    Timeout,
    #[error("brain is busy; retry shortly")]
    Busy,
    #[error("scheduled brain operation preempted")]
    Preempted,
    #[error("invalid brain protocol: {0}")]
    Protocol(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct AskOutcome {
    pub text: String,
    pub aborted: bool,
    pub tools: Vec<String>,
}

type Pending = HashMap<u64, oneshot::Sender<Value>>;
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunState {
    Idle,
    Pending,
    Running,
}

#[derive(Default)]
struct State {
    closed: bool,
    pending: Pending,
    prompt_id: Option<u64>,
    run_since: Option<tokio::time::Instant>,
    last_event: Option<tokio::time::Instant>,
    agent_started: bool,
}
fn close(state: &Mutex<State>, closed: &watch::Sender<bool>) {
    let mut state = state.lock().unwrap();
    state.closed = true;
    state.pending.clear();
    let _ = closed.send(true);
}
struct PendingGuard {
    state: Arc<Mutex<State>>,
    id: u64,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.state.lock().unwrap().pending.remove(&self.id);
    }
}

struct ScheduledGuard {
    scheduled: Arc<Mutex<Option<watch::Sender<bool>>>>,
    lines: mpsc::UnboundedSender<Value>,
    run: watch::Sender<RunState>,
    abort_on_drop: bool,
}
impl Drop for ScheduledGuard {
    fn drop(&mut self) {
        if self.abort_on_drop && *self.run.borrow() != RunState::Idle {
            let _ = self.lines.send(json!({"type":"abort"}));
        }
        *self.scheduled.lock().unwrap() = None;
    }
}

struct AbortGuard(Option<mpsc::UnboundedSender<Value>>);
fn scheduled_origin() -> TurnOrigin { TurnOrigin::new("schedule", false) }

#[cfg(test)]
mod turn_end_tests {
    use super::*;

    #[test]
    fn all_guards_broadcast_their_turn() {
        let origin = Arc::new(Mutex::new(BrainOrigin::default()));
        let mut ends = turn_ends();
        let untrusted = u64::MAX - 1;
        let trusted = u64::MAX;
        origin.lock().unwrap().begin(
            untrusted, TurnOrigin::new("terminal", false), std::time::Instant::now(),
        );
        drop(OriginGuard { origin: origin.clone(), turn: untrusted });
        origin.lock().unwrap().begin(
            trusted, TurnOrigin::new("control", true), std::time::Instant::now(),
        );
        drop(OriginGuard { origin, turn: trusted });
        let mut observed = Vec::new();
        while let Ok(turn) = ends.try_recv() {
            observed.push(turn);
        }
        assert!(observed.contains(&untrusted));
        assert!(observed.contains(&trusted));
    }
}

static TURN_ENDS: std::sync::LazyLock<broadcast::Sender<u64>> =
    std::sync::LazyLock::new(|| broadcast::channel(256).0);

pub(crate) fn turn_ends() -> broadcast::Receiver<u64> {
    TURN_ENDS.subscribe()
}

#[cfg(test)]
pub(crate) fn test_end_turn(turn: u64) {
    let _ = TURN_ENDS.send(turn);
}

struct OriginGuard { origin: Arc<Mutex<BrainOrigin>>, turn: u64 }
impl Drop for OriginGuard {
    fn drop(&mut self) {
        self.origin.lock().unwrap_or_else(|e| e.into_inner()).end(self.turn, tokio::time::Instant::now().into_std());
        let _ = TURN_ENDS.send(self.turn);
    }
}

impl Drop for AbortGuard {
    fn drop(&mut self) {
        if let Some(lines) = self.0.take() {
            let _ = lines.send(json!({"type":"abort"}));
        }
    }
}

#[derive(Clone)]
pub struct BrainClient {
    lines: mpsc::UnboundedSender<Value>,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<State>>,
    next_id: Arc<AtomicU64>,
    origin: Arc<Mutex<BrainOrigin>>,
    ask_lock: Arc<AsyncMutex<()>>,
    job_flag: Option<watch::Receiver<bool>>,
    scheduled: Arc<Mutex<Option<watch::Sender<bool>>>>,
    default_model: Arc<Mutex<Option<(String, String, String)>>>,
    sessions: Option<Arc<std::path::PathBuf>>,
    closed: watch::Receiver<bool>,
    run: watch::Sender<RunState>,
    stop: watch::Sender<bool>,
    stuck_reset: Duration,
    abort_settle_wait: Duration,
    queued_idle_timeout: Duration,
    spawned_at: tokio::time::Instant,
    spawn_sequence: u64,
}

impl BrainClient {
    pub(crate) fn with_job_flag(mut self, flag: watch::Receiver<bool>) -> Self {
        self.job_flag = Some(flag);
        self
    }

    /// Share the active client's turn gate with an administrative brain job.
    pub fn job_gate(&self) -> Arc<AsyncMutex<()>> {
        self.ask_lock.clone()
    }

    pub(crate) fn with_spawned_at(mut self, spawned_at: tokio::time::Instant) -> Self {
        self.spawned_at = spawned_at;
        self
    }

    pub(crate) fn spawned_at(&self) -> tokio::time::Instant { self.spawned_at }

    pub(crate) fn with_spawn_sequence(mut self, sequence: u64) -> Self {
        self.spawn_sequence = sequence;
        self
    }

    pub(crate) fn spawn_sequence(&self) -> u64 { self.spawn_sequence }

    pub fn new<R: AsyncRead + Unpin + Send + 'static, W: AsyncWrite + Unpin + Send + 'static>(
        reader: R,
        writer: W,
    ) -> Self {
        Self::with_timeouts(reader, writer, STUCK_RESET, ABORT_SETTLE_WAIT)
    }

    #[doc(hidden)]
    pub fn with_timeouts<
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    >(
        mut reader: R,
        mut writer: W,
        stuck_reset: Duration,
        abort_settle_wait: Duration,
    ) -> Self {
        let (lines, mut rx) = mpsc::unbounded_channel::<Value>();
        let (events, _) = broadcast::channel(1024);
        let state = Arc::new(Mutex::new(State::default()));
        let (closed_tx, closed) = watch::channel(false);
        let (run, _) = watch::channel(RunState::Idle);
        let reader_run = run.clone();
        let (stop, mut stop_rx) = watch::channel(false);
        let writer_closed = closed_tx.clone();
        let writer_state = state.clone();
        tokio::spawn(async move {
            loop {
                let value = tokio::select! {
                    biased;
                    _ = stop_rx.wait_for(|v| *v) => break,
                    value = rx.recv() => match value { Some(value) => value, None => break },
                };
                let mut bytes = value.to_string().into_bytes();
                bytes.push(b'\n');
                if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
                    break;
                }
            }
            close(&writer_state, &writer_closed);
        });
        let reader_state = state.clone();
        let reader_events = events.clone();
        let reader_lines = lines.clone();
        tokio::spawn(async move {
            let mut chunk = [0; 8192];
            let mut line = Vec::new();
            let mut oversized = false;
            loop {
                let n = match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                for &byte in &chunk[..n] {
                    if byte == b'\n' {
                        if oversized {
                            let _ = reader_events.send(
                                json!({"type":"error", "error":"brain RPC line exceeds 8 MiB"}),
                            );
                        } else {
                            if line.last() == Some(&b'\r') {
                                line.pop();
                            }
                            match serde_json::from_slice::<Value>(&line) {
                                Ok(value) => {
                                    {
                                        let mut state = reader_state.lock().unwrap();
                                        if value["type"] != "response" {
                                            state.last_event = Some(tokio::time::Instant::now());
                                        }
                                        match value["type"].as_str() {
                                            Some("agent_start") => {
                                                state.agent_started = true;
                                                state.run_since = Some(tokio::time::Instant::now());
                                                reader_run.send_replace(RunState::Running);
                                            }
                                            Some("agent_settled") => {
                                                state.run_since = None;
                                                reader_run.send_replace(RunState::Idle);
                                            }
                                            Some("response")
                                                if value["id"].as_u64().is_some()
                                                    && value["id"].as_u64() == state.prompt_id =>
                                            {
                                                state.prompt_id = None;
                                                if value["success"] != true
                                                    || value["data"]["disposition"] == "handled"
                                                {
                                                    state.run_since = None;
                                                    reader_run.send_replace(RunState::Idle);
                                                } else if matches!(
                                                    value["data"]["disposition"].as_str(),
                                                    Some("started" | "queued")
                                                ) {
                                                    if *reader_run.borrow() != RunState::Running {
                                                        state.run_since =
                                                            Some(tokio::time::Instant::now());
                                                    }
                                                    reader_run.send_replace(RunState::Running);
                                                } else {
                                                    eprintln!(
                                                        "unrecognized brain prompt disposition: {}",
                                                        value["data"]["disposition"]
                                                    );
                                                    if !state.agent_started {
                                                        state.run_since = None;
                                                        reader_run.send_replace(RunState::Idle);
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    if value["type"] == "response" {
                                        if let Some(id) = value["id"].as_u64() {
                                            if let Some(tx) =
                                                reader_state.lock().unwrap().pending.remove(&id)
                                            {
                                                let _ = tx.send(value);
                                            }
                                        }
                                    } else {
                                        if value["type"] == "extension_ui_request"
                                            && matches!(
                                                value["method"].as_str(),
                                                Some("select" | "confirm" | "input" | "editor")
                                            )
                                        {
                                            let _ = reader_lines.send(json!({"type":"extension_ui_response", "id":value["id"], "cancelled":true}));
                                        }
                                        let _ = reader_events.send(value);
                                    }
                                }
                                Err(error) => {
                                    let _ = reader_events
                                        .send(json!({"type":"error", "error":error.to_string()}));
                                }
                            }
                        }
                        line.clear();
                        oversized = false;
                    } else if !oversized {
                        if line.len() == MAX_LINE {
                            line.clear();
                            oversized = true;
                        } else {
                            line.push(byte);
                        }
                    }
                }
            }
            close(&reader_state, &closed_tx);
        });
        Self {
            lines,
            events,
            state,
            next_id: Arc::new(AtomicU64::new(1)),
            origin: Arc::new(Mutex::new(BrainOrigin::default())),
            ask_lock: Arc::new(AsyncMutex::new(())),
            job_flag: None,
            scheduled: Arc::new(Mutex::new(None)),
            default_model: Arc::new(Mutex::new(None)),
            sessions: None,
            closed,
            run,
            stop,
            stuck_reset,
            abort_settle_wait,
            queued_idle_timeout: COMMAND_TIMEOUT,
            spawned_at: tokio::time::Instant::now(),
            spawn_sequence: next_spawn_sequence(),
        }
    }

    pub(crate) fn capture_default_model(&self, state: &Value) {
        let selection = state["model"]["provider"].as_str().zip(state["model"]["id"].as_str()).zip(state["thinkingLevel"].as_str())
            .map(|((provider, model), level)| (provider.to_owned(), model.to_owned(), level.to_owned()));
        *self.default_model.lock().unwrap() = selection;
    }

    pub(crate) fn default_model(&self) -> Option<(String, String, String)> {
        self.default_model.lock().unwrap().clone()
    }

    pub(crate) fn with_sessions(mut self, sessions: std::path::PathBuf) -> Self {
        self.sessions = Some(Arc::new(sessions));
        self
    }

    pub(crate) fn close_stdin(&self) {
        let _ = self.stop.send(true);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }

    /// Give an interactive turn priority over a scheduled turn, but not another user.
    pub(crate) fn preempt_scheduled(&self) {
        if let Some(tx) = self.scheduled.lock().unwrap().as_ref() { tx.send_replace(true); }
    }

    /// Wait for a run to finish, optionally aborting a forcibly cancelled turn.
    pub async fn settle(&self, timeout: Duration, abort: bool) -> bool {
        let mut run = self.run.subscribe();
        let mut closed = self.closed.clone();
        if *closed.borrow() || *run.borrow_and_update() == RunState::Idle {
            return true;
        }
        if abort { let _ = self.lines.send(json!({"type":"abort"})); }
        tokio::time::timeout(timeout, async {
            tokio::select! {
                _ = run.wait_for(|state| *state == RunState::Idle) => {},
                _ = closed.wait_for(|closed| *closed) => {},
            }
        }).await.is_ok()
    }

    pub async fn command(&self, mut cmd: Value) -> Result<Value, BrainError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let object = cmd
            .as_object_mut()
            .ok_or_else(|| BrainError::Protocol("command must be an object".into()))?;
        object.insert("id".into(), json!(id));
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(BrainError::Closed);
            }
            state.pending.insert(id, tx);
            let is_prompt = cmd["type"] == "prompt";
            if is_prompt {
                state.prompt_id = Some(id);
                state.run_since = Some(tokio::time::Instant::now());
                state.agent_started = false;
                self.run.send_replace(RunState::Pending);
            }
            if self.lines.send(cmd).is_err() {
                state.pending.remove(&id);
                if is_prompt {
                    state.prompt_id = None;
                    state.run_since = None;
                    self.run.send_replace(RunState::Idle);
                }
                return Err(BrainError::Closed);
            }
        }
        let _pending = PendingGuard {
            state: self.state.clone(),
            id,
        };
        let result = tokio::time::timeout(COMMAND_TIMEOUT, rx).await;
        let response = result
            .map_err(|_| BrainError::Timeout)?
            .map_err(|_| BrainError::Closed)?;
        if response["success"] == true {
            Ok(response.get("data").cloned().unwrap_or(Value::Null))
        } else {
            Err(BrainError::Command(
                response["error"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .to_owned(),
            ))
        }
    }

    fn close_uncertain(&self) {
        // Do not send another operation after an indeterminate mutation.
        self.state.lock().unwrap().closed = true;
        self.close_stdin();
    }

    async fn mutation(&self, command: Value) -> Result<Value, BrainError> {
        match self.command(command).await {
            Err(BrainError::Timeout) => { self.close_uncertain(); Err(BrainError::Timeout) },
            Err(BrainError::Command(_)) => {
                self.close_uncertain();
                Err(BrainError::Command("brain operation rejected".into()))
            },
            result => result,
        }
    }

    async fn idle_state(&self, allow_busy: bool) -> Result<Value, BrainError> {
        let state = self.command(json!({"type":"get_state"})).await.map_err(|error| match error {
            BrainError::Command(_) => BrainError::Command("brain state unavailable".into()),
            other => other,
        })?;
        let valid = state["isStreaming"].is_boolean() && state["isCompacting"].is_boolean();
        if !valid || (!allow_busy && (state["isStreaming"] != false || state["isCompacting"] != false)) {
            return Err(BrainError::Command("brain is busy or state is invalid".into()));
        }
        Ok(state)
    }

    async fn model_idle_state(&self) -> Result<Value, BrainError> {
        let state = self.idle_state(true).await?;
        if state["isStreaming"] != false || state["isCompacting"] != false { return Err(BrainError::Busy); }
        Ok(state)
    }

    pub(crate) async fn check_state_and_compaction(&self) -> Result<Value, BrainError> {
        self.check_state_and_compaction_with_busy(false).await
    }

    pub(crate) async fn check_state_and_compaction_with_busy(&self, allow_busy: bool) -> Result<Value, BrainError> {
        let mut state = self.idle_state(allow_busy).await?;
        if state["autoCompactionEnabled"] == false {
            self.mutation(json!({"type":"set_auto_compaction", "enabled":true})).await?;
            state = self.idle_state(allow_busy).await?;
        }
        match state["autoCompactionEnabled"].as_bool() {
            Some(true) => {},
            Some(false) => eprintln!("brain automatic compaction remains disabled after enabling; chat remains available"),
            None => eprintln!("brain automatic compaction state is invalid; chat remains available"),
        }
        Ok(state)
    }

    async fn wait_for_queued_idle(&self, reply: &mut oneshot::Sender<Result<Value, BrainError>>) -> Result<Value, BrainError> {
        let state = tokio::time::timeout(self.queued_idle_timeout, async {
            loop {
                let state = tokio::select! {
                    biased;
                    _ = reply.closed() => return Err(BrainError::Closed),
                    state = self.idle_state(true) => state?,
                };
                if state["isStreaming"] == false && state["isCompacting"] == false {
                    return Ok::<_, BrainError>(state);
                }
                tokio::select! {
                    _ = reply.closed() => return Err(BrainError::Closed),
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {},
                }
            }
        }).await.map_err(|_| BrainError::Timeout)??;
        if state["autoCompactionEnabled"] == false {
            // Do not cancel a mutation when the polling deadline expires.
            self.check_state_and_compaction().await?;
        }
        Ok(state)
    }

    pub async fn apply_model(&self, provider: &str, model: &str, level: &str) -> Result<Value, BrainError> {
        self.apply_model_with_previous(provider, model, level, None, None).await.map(|(current, _, _)| current)
    }

    pub(crate) async fn acquire_model_lock(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, BrainError> {
        tokio::time::timeout(crate::daemon::serve::MAX_FOREIGN_RUN_WAIT, self.ask_lock.clone().lock_owned()).await.map_err(|_| BrainError::Timeout)
    }

    pub(crate) async fn apply_model_with_previous(&self, provider: &str, model: &str, level: &str, mut cancelled: Option<watch::Receiver<bool>>, started: Option<Arc<std::sync::atomic::AtomicBool>>) -> Result<(Value, Value, tokio::sync::OwnedMutexGuard<()>), BrainError> {
        let guard = if cancelled.is_some() {
            self.ask_lock.clone().try_lock_owned().map_err(|_| BrainError::Busy)?
        } else {
            self.acquire_model_lock().await?
        };
        let client = self.clone();
        let (mut tx, rx) = oneshot::channel();
        let (provider, model, level) = (provider.to_owned(), model.to_owned(), level.to_owned());
        tokio::spawn(async move {
            let result = async {
                let previous = tokio::select! {
                    biased;
                    _ = tx.closed() => return Err(BrainError::Closed),
                    _ = async { match cancelled.as_mut() { Some(cancelled) => { let _ = cancelled.wait_for(|closed| *closed).await; }, None => std::future::pending().await } } => return Err(BrainError::Closed),
                    state = tokio::time::timeout(Duration::from_secs(5), client.model_idle_state()) => state.map_err(|_| BrainError::Busy)??,
                };
                if tx.is_closed() || cancelled.as_ref().is_some_and(|cancelled| *cancelled.borrow()) { return Err(BrainError::Closed); }
                if let Some(started) = started { started.store(true, Ordering::SeqCst); }
                client.command(json!({"type":"set_model", "provider":provider, "modelId":model})).await?;
                let applied = async {
                    client.command(json!({"type":"set_thinking_level", "level":level})).await?;
                    let current = client.command(json!({"type":"get_state"})).await?;
                    if current["model"]["provider"].as_str().is_none() || current["model"]["id"].as_str().is_none() || current["thinkingLevel"].as_str().is_none() {
                        return Err(BrainError::Protocol("invalid brain state".into()));
                    }
                    Ok(current)
                }.await;
                match applied {
                    Ok(current) => Ok((current, previous, guard)),
                    Err(error) => {
                        if let (Some(provider), Some(model), Some(level)) = (previous["model"]["provider"].as_str(), previous["model"]["id"].as_str(), previous["thinkingLevel"].as_str()) {
                            if let Err(restore) = client.command(json!({"type":"set_model", "provider":provider, "modelId":model})).await {
                                return Err(BrainError::Command(format!("{error}; previous model restoration failed: {restore}")));
                            }
                            if let Err(restore) = client.command(json!({"type":"set_thinking_level", "level":level})).await {
                                return Err(BrainError::Command(format!("{error}; previous level restoration failed: {restore}")));
                            }
                        } else { return Err(BrainError::Protocol(format!("{error}; previous model unavailable for restoration"))); }
                        Err(error)
                    }
                }
            }.await;
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| BrainError::Closed)?
    }

    /// Restore while the caller still owns the model transaction's ask lock.
    pub(crate) async fn restore_model_locked(&self, _guard: &tokio::sync::OwnedMutexGuard<()>, provider: &str, model: &str, level: &str) -> Result<Value, BrainError> {
        self.command(json!({"type":"set_model", "provider":provider, "modelId":model})).await?;
        self.command(json!({"type":"set_thinking_level", "level":level})).await?;
        self.command(json!({"type":"get_state"})).await
    }

    pub async fn conversation_new(&self) -> Result<Value, BrainError> {
        self.conversation_new_inner(false).await
    }

    pub(crate) async fn conversation_new_queued(&self) -> Result<Value, BrainError> {
        self.conversation_new_inner(true).await
    }

    async fn conversation_new_inner(&self, queued: bool) -> Result<Value, BrainError> {
        let guard = tokio::time::timeout(COMMAND_TIMEOUT, self.ask_lock.clone().lock_owned())
            .await.map_err(|_| BrainError::Timeout)?;
        let client = self.clone();
        let (mut tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let result = async {
                let _guard = guard;
                if !queued && *client.run.borrow() != RunState::Idle {
                    return Err(BrainError::Command("brain is busy".into()));
                }
                if queued { client.wait_for_queued_idle(&mut tx).await?; }
                else { client.check_state_and_compaction().await?; }
                if tx.is_closed() { return Err(BrainError::Closed); }
                let result = client.mutation(json!({"type":"new_session"})).await?;
                match result["cancelled"].as_bool() {
                    Some(false) => {},
                    Some(true) => return Err(BrainError::Command("new session cancelled".into())),
                    None => { client.close_uncertain(); return Err(BrainError::Protocol("invalid new session response".into())); },
                }
                let state = match client.check_state_and_compaction().await {
                    Ok(state) => state,
                    Err(error) => { client.close_uncertain(); return Err(error); },
                };
                let id = state["sessionId"].as_str().filter(|s| conversations::id_valid(s))
                    .ok_or_else(|| { client.close_uncertain(); BrainError::Protocol("invalid session id".into()) })?;
                Ok(json!({"id":id}))
            }.await;
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| BrainError::Closed)?
    }

    pub fn effective_origin(&self) -> TurnOrigin {
        self.origin.lock().unwrap_or_else(|e| e.into_inner()).effective(tokio::time::Instant::now().into_std())
    }

    pub(crate) fn running_turn(&self) -> Option<u64> {
        self.origin.lock().unwrap_or_else(|e| e.into_inner()).running_turn()
    }

    pub async fn try_ask_when_idle(&self, message: &str, timeout: Duration) -> Result<AskOutcome, BrainError> {
        self.ask_inner(message, Vec::new(), timeout, scheduled_origin(), |_| {}, true).await
    }

    pub async fn ask(&self, message: &str, timeout: Duration) -> Result<AskOutcome, BrainError> {
        self.ask_with_events(message, Vec::new(), timeout, scheduled_origin(), |_| {}).await
    }

    pub async fn ask_with_events<F: FnMut(&Value)>(
        &self,
        message: &str,
        images: Vec<(String, String)>,
        timeout: Duration,
        origin: TurnOrigin,
        on_event: F,
    ) -> Result<AskOutcome, BrainError> {
        self.ask_inner(message, images, timeout, origin, on_event, false).await
    }

    async fn ask_inner<F: FnMut(&Value)>(
        &self, message: &str, images: Vec<(String, String)>, timeout: Duration, origin: TurnOrigin, mut on_event: F, idle_only: bool,
    ) -> Result<AskOutcome, BrainError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut preempt = None;
        let _guard = if idle_only {
            let mut scheduled = self.scheduled.lock().unwrap();
            let guard = self.ask_lock.try_lock().map_err(|_| BrainError::Busy)?;
            if self.job_flag.as_ref().is_some_and(|flag| *flag.borrow()) {
                return Err(BrainError::Busy);
            }
            let (tx, rx) = watch::channel(false);
            *scheduled = Some(tx);
            preempt = Some(rx);
            guard
        } else {
            let lock = self.ask_lock.lock();
            tokio::pin!(lock);
            loop {
                self.preempt_scheduled();
                tokio::select! {
                    result = &mut lock => break result,
                    _ = tokio::time::sleep_until(deadline) => return Err(BrainError::Timeout),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                }
            }
        };
        if !idle_only {
            if let Some(mut flag) = self.job_flag.clone() {
                if *flag.borrow() {
                    tokio::time::timeout_at(deadline, flag.wait_for(|running| !*running)).await
                        .map_err(|_| BrainError::Timeout)?.map_err(|_| BrainError::Closed)?;
                }
            }
        }
        let mut scheduled_guard = idle_only.then(|| ScheduledGuard {
            scheduled: self.scheduled.clone(), lines: self.lines.clone(), run: self.run.clone(), abort_on_drop: false,
        });
        let mut run = self.run.subscribe();
        let mut closed = self.closed.clone();
        if *run.borrow_and_update() != RunState::Idle {
            if idle_only { return Err(BrainError::Busy); }
            let _ = self.lines.send(json!({"type":"abort"}));
            tokio::select! {
                result = tokio::time::timeout_at(deadline, run.wait_for(|run| *run == RunState::Idle)) => {
                    match result {
                        Ok(result) => { result.map_err(|_| BrainError::Closed)?; }
                        Err(_) => {
                            let mut state = self.state.lock().unwrap();
                            if *self.run.borrow() != RunState::Idle {
                                if let Some(since) = state.run_since {
                                    let last = state.last_event.map_or(since, |event| event.max(since));
                                    let elapsed = last.elapsed();
                                    if elapsed >= self.stuck_reset {
                                        eprintln!("brain run state reset after {} s without events", elapsed.as_secs());
                                        state.run_since = None;
                                        state.prompt_id = None;
                                        self.run.send_replace(RunState::Idle);
                                    }
                                }
                            }
                            return Err(BrainError::Timeout);
                        }
                    }
                }
                _ = closed.wait_for(|closed| *closed) => return Err(BrainError::Closed),
            }
        }
        let turn = NEXT_TURN.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |turn| {
            turn.checked_add(1)
        }).expect("brain turn ID space exhausted");
        self.origin.lock().unwrap_or_else(|e| e.into_inner()).begin(turn, origin, tokio::time::Instant::now().into_std());
        let _origin_guard = OriginGuard { origin: self.origin.clone(), turn };
        if let Some(guard) = scheduled_guard.as_mut() { guard.abort_on_drop = true; }
        let mut events = self.subscribe();
        let mut abort = AbortGuard(if idle_only { None } else { Some(self.lines.clone()) });
        let operation = async {
            let mut prompt = json!({"type":"prompt", "message":message});
            if !images.is_empty() {
                prompt["images"] = Value::Array(images.into_iter().map(|(mime, data)| json!({"type":"image", "data":data, "mimeType":mime})).collect());
            }
            let disposition = self.command(prompt).await?;
            let mut outcome = AskOutcome {
                text: String::new(),
                aborted: false,
                tools: Vec::new(),
            };
            if disposition["disposition"] != "handled" {
                let mut last_assistant_error = None;
                let mut retry_error = None;
                loop {
                    let event = tokio::select! {
                        event = events.recv() => event.map_err(|e| BrainError::Protocol(e.to_string()))?,
                        _ = closed.wait_for(|closed| *closed) => return Err(BrainError::Closed),
                    };
                    on_event(&event);
                    match event["type"].as_str() {
                        Some("message_update")
                            if event["assistantMessageEvent"]["type"] == "text_delta" =>
                        {
                            if let Some(delta) = event["assistantMessageEvent"]["delta"].as_str() {
                                outcome.text.push_str(delta);
                            }
                        }
                        Some("message_end") if event["message"]["role"] == "assistant" => {
                            last_assistant_error = (event["message"]["stopReason"] == "error")
                                .then(|| {
                                    event["message"]["errorMessage"]
                                        .as_str()
                                        .unwrap_or("unknown error")
                                        .to_owned()
                                });
                        }
                        Some("auto_retry_end") if event["success"] == false => {
                            retry_error = Some(
                                event["finalError"]
                                    .as_str()
                                    .unwrap_or("unknown error")
                                    .to_owned(),
                            );
                        }
                        Some("tool_execution_start") => {
                            if let Some(name) = event["toolName"].as_str() {
                                outcome.tools.push(name.to_owned());
                            }
                        }
                        Some("agent_settled") => {
                            outcome.aborted = event["aborted"].as_bool().unwrap_or(false);
                            break;
                        }
                        _ => {}
                    }
                }
                if let Some(error) = retry_error.or(last_assistant_error) {
                    return Err(BrainError::Model(error));
                }
            }
            let last = self
                .command(json!({"type":"get_last_assistant_text"}))
                .await?;
            if let Some(text) = last["text"].as_str() {
                outcome.text = text.to_owned();
            }
            Ok(outcome)
        };
        let result = if let Some(mut preempt) = preempt {
            tokio::select! {
                biased;
                _ = preempt.wait_for(|value| *value) => {
                    if *self.run.borrow() != RunState::Idle {
                        let _ = self.lines.send(json!({"type":"abort"}));
                    }
                    if let Some(guard) = scheduled_guard.as_mut() { guard.abort_on_drop = false; }
                    return Err(BrainError::Preempted);
                }
                result = tokio::time::timeout_at(deadline, operation) => result,
            }
        } else {
            tokio::time::timeout_at(deadline, operation).await
        };
        if let Some(guard) = scheduled_guard.as_mut() { guard.abort_on_drop = false; }
        match result {
            Ok(result) if !matches!(result, Err(BrainError::Timeout)) => {
                if result.is_ok() || matches!(result, Err(BrainError::Model(_))) {
                    abort.0 = None;
                }
                result
            }
            _ => {
                if idle_only { return Err(BrainError::Timeout); }
                let _ = self.lines.send(json!({"type":"abort"}));
                abort.0 = None;
                let _ = tokio::time::timeout(self.abort_settle_wait, async {
                    tokio::select! {
                        _ = run.wait_for(|run| *run == RunState::Idle) => {},
                        _ = closed.wait_for(|closed| *closed) => {},
                    }
                })
                .await;
                Err(BrainError::Timeout)
            }
        }
    }
}
