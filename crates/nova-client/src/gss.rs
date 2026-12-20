//! Local gentle-shell-server JSONL client. It is not connected to the node handler.
use serde::Deserialize;
use serde_json::Value;
use std::{future::Future, io, path::PathBuf};
use tokio::sync::broadcast;

pub type Result<T> = io::Result<T>;

#[derive(Debug, Clone, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub state: Value,
    pub since: Value,
    #[serde(default, rename = "parentId")]
    pub parent_id: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Snapshot {
    pub messages: Vec<Value>,
    pub state: Value,
    pub questions: Vec<Value>,
}
#[derive(Debug, Clone)]
pub enum Answer {
    Confirmed(bool),
    Value(String),
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    Resolved,
    Unconfirmed,
}

/// The session operations available to a node handler or a test double.
pub trait SessionClient {
    fn list(&self) -> impl Future<Output = Result<Vec<SessionInfo>>> + Send;
    fn open(&self, cwd: &str) -> impl Future<Output = Result<String>> + Send;
    fn attach(&self, session: &str) -> impl Future<Output = Result<Snapshot>> + Send;
    fn request(&self, session: &str, command: Value) -> impl Future<Output = Result<Value>> + Send;
    fn answer(
        &self,
        session: &str,
        question_id: &str,
        answer: Answer,
    ) -> impl Future<Output = Result<AnswerOutcome>> + Send;
    fn close(&self, session: &str) -> impl Future<Output = Result<()>> + Send;
    fn subscribe(&self) -> broadcast::Receiver<Value>;
}

#[cfg(unix)]
mod platform {
    use super::*;
    use serde_json::json;
    use std::{
        collections::{HashMap, VecDeque},
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Mutex as StdMutex,
        },
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{unix::OwnedWriteHalf, UnixStream},
        sync::{oneshot, Mutex},
        time::{sleep, timeout},
    };
    const LIMIT: u64 = 8 * 1024 * 1024;
    const WAIT: Duration = Duration::from_secs(30);
    const ATTACH_WAIT: Duration = Duration::from_secs(180);
    fn err(message: impl std::fmt::Display) -> io::Error {
        io::Error::other(message.to_string())
    }

    /// Resolve explicit, server directory, XDG state, then home state in that order.
    pub fn socket_path(explicit: Option<PathBuf>) -> Result<PathBuf> {
        resolve_path(
            explicit,
            std::env::var_os("GENTLE_SHELL_SERVER_DIR"),
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
        )
    }
    fn resolve_path(
        explicit: Option<PathBuf>,
        server: Option<std::ffi::OsString>,
        xdg: Option<std::ffi::OsString>,
        home: Option<std::ffi::OsString>,
    ) -> Result<PathBuf> {
        if let Some(path) = explicit {
            return Ok(path);
        }
        if let Some(dir) = server.filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(dir).join("server.sock"));
        }
        if let Some(dir) = xdg.filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(dir).join("gentle-shell-server/server.sock"));
        }
        Ok(PathBuf::from(home.ok_or_else(|| err("HOME is not set"))?)
            .join(".local/state/gentle-shell-server/server.sock"))
    }
    // A line over 8 MiB is a protocol error and closes the connection.
    async fn read_message(
        reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Result<Value> {
        loop {
            let mut line = Vec::new();
            let n = (&mut *reader)
                .take(LIMIT + 2)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|e| err(format!("I/O error: {e}")))?;
            if n == 0 {
                return Err(err("EOF"));
            }
            if line.last() != Some(&b'\n') || line.len() as u64 > LIMIT + 1 {
                return Err(err("invalid or oversized server line"));
            }
            line.pop();
            if line.is_empty() {
                continue;
            }
            let value: Value =
                serde_json::from_slice(&line).map_err(|e| err(format!("parse error: {e}")))?;
            if !value.is_object() {
                return Err(err("server message is not an object"));
            }
            return Ok(value);
        }
    }
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum Key {
        Id(String),
        Session(String, String),
        Answer(String, String),
        Sessions,
    }
    type Waiter = oneshot::Sender<Value>;
    #[derive(Default)]
    struct Pending {
        closed: Option<String>,
        waiters: HashMap<Key, VecDeque<(u64, Waiter)>>,
    }
    struct Registration {
        pending: Arc<StdMutex<Pending>>,
        key: Key,
        token: u64,
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            let mut state = self.pending.lock().unwrap();
            if let Some(queue) = state.waiters.get_mut(&self.key) {
                queue.retain(|(token, _)| *token != self.token);
                if queue.is_empty() {
                    state.waiters.remove(&self.key);
                }
            }
        }
    }
    fn closed(reason: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!("server connection closed: {reason}"),
        )
    }
    fn route(state: &mut Pending, message: Value) -> Option<Value> {
        let typ = message["type"].as_str().unwrap_or("");
        let id = message["id"].as_str();
        let session = message["session"].as_str();
        let mut keys = Vec::new();
        match typ {
            "opened" | "response" => {
                if let Some(id) = id {
                    keys.push(Key::Id(id.into()));
                }
            }
            "sessions" => keys.push(Key::Sessions),
            "snapshot" | "detached" => {
                if let Some(s) = session {
                    keys.push(Key::Session(typ.into(), s.into()));
                }
            }
            "resolved" => {
                if let (Some(s), Some(id)) = (session, id) {
                    keys.push(Key::Answer(s.into(), id.into()));
                }
            }
            "error" => {
                if let (Some(s), Some(id)) = (session, id) {
                    keys.push(Key::Answer(s.into(), id.into()));
                }
                if let Some(id) = id {
                    keys.push(Key::Id(id.into()));
                }
                if let Some(s) = session {
                    keys.push(Key::Session("snapshot".into(), s.into()));
                    keys.push(Key::Session("detached".into(), s.into()));
                } else if id.is_none() {
                    keys.push(Key::Sessions);
                }
            }
            _ => {}
        }
        for key in keys {
            if let Some(queue) = state.waiters.get_mut(&key) {
                if let Some((_, tx)) = queue.pop_front() {
                    match tx.send(message) {
                        Ok(()) => return None,
                        Err(v) => return route(state, v),
                    }
                }
                state.waiters.remove(&key);
            }
        }
        Some(message)
    }
    pub struct GssClient {
        writer: Mutex<OwnedWriteHalf>,
        events: broadcast::Sender<Value>,
        pending: Arc<StdMutex<Pending>>,
        ids: AtomicU64,
    }
    impl GssClient {
        pub async fn connect(socket: Option<PathBuf>) -> Result<Self> {
            Self::connect_with_start(socket, || async {
                let mut cmd = tokio::process::Command::new("gentle-shell-server");
                cmd.arg("start");
                let status = match cmd.status().await {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        let home = std::env::var_os("HOME").ok_or(e)?;
                        tokio::process::Command::new(
                            PathBuf::from(home).join(".local/bin/gentle-shell-server"),
                        )
                        .arg("start")
                        .status()
                        .await?
                    }
                    other => other?,
                };
                if status.success() {
                    Ok(())
                } else {
                    Err(err(format!("gentle-shell-server start failed: {status}")))
                }
            })
            .await
        }
        /// Inject a starter for embedding or testing; it is called at most once.
        pub async fn connect_with_start<F, Fut>(socket: Option<PathBuf>, start: F) -> Result<Self>
        where
            F: FnOnce() -> Fut,
            Fut: Future<Output = Result<()>>,
        {
            let path = socket_path(socket)?;
            let stream = match UnixStream::connect(&path).await {
                Ok(s) => s,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    timeout(Duration::from_secs(10), async {
                        start().await?;
                        loop {
                            match UnixStream::connect(&path).await {
                                Ok(s) => break Ok(s),
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                                    ) =>
                                {
                                    sleep(Duration::from_millis(100)).await
                                }
                                Err(e) => break Err(e),
                            }
                        }
                    })
                    .await
                    .map_err(|_| err("server start timed out"))??
                }
                Err(e) => return Err(e),
            };
            let (r, mut writer) = stream.into_split();
            let mut reader = BufReader::new(r);
            let hello = timeout(WAIT, async {
                writer
                    .write_all(b"{\"type\":\"hello\",\"version\":1}\n")
                    .await?;
                read_message(&mut reader).await
            })
            .await
            .map_err(|_| err("server hello timed out"))??;
            match hello["type"].as_str() {
                Some("hello") if hello["version"] == 1 => (),
                Some("hello") => {
                    return Err(err(format!(
                        "the server speaks protocol version {}",
                        hello["version"]
                    )))
                }
                Some("refused") => {
                    return Err(err(format!(
                        "the server refused: {}",
                        hello["reason"].as_str().unwrap_or("no reason given")
                    )))
                }
                _ => return Err(err("the server sent an unexpected reply")),
            }
            let (events, _) = broadcast::channel(256);
            let pending = Arc::new(StdMutex::new(Pending::default()));
            let shared = pending.clone();
            let tx = events.clone();
            tokio::spawn(async move {
                let reason = loop {
                    match read_message(&mut reader).await {
                        Ok(message) => {
                            if let Some(message) = route(&mut shared.lock().unwrap(), message) {
                                let _ = tx.send(message);
                            }
                        }
                        Err(e) => break e.to_string(),
                    }
                };
                eprintln!("server connection closed: {reason}");
                let mut state = shared.lock().unwrap();
                state.closed = Some(reason);
                state.waiters.clear();
                drop(state);
                let _ = tx.send(json!({"type":"nova_gss_closed"}));
            });
            Ok(Self {
                writer: Mutex::new(writer),
                events,
                pending,
                ids: AtomicU64::new(1),
            })
        }
        fn id(&self) -> String {
            format!("nova-{}", self.ids.fetch_add(1, Ordering::Relaxed))
        }
        async fn exchange(
            &self,
            message: Value,
            kind: &str,
            id: Option<&str>,
            session: Option<&str>,
            wait: Duration,
            quiet_ok: bool,
        ) -> Result<Option<Value>> {
            let key = match kind {
                "opened" | "response" => Key::Id(id.expect("request id").into()),
                "snapshot" | "detached" => {
                    Key::Session(kind.into(), session.expect("session").into())
                }
                "resolved" => Key::Answer(
                    session.expect("session").into(),
                    id.expect("question id").into(),
                ),
                "sessions" => Key::Sessions,
                _ => unreachable!(),
            };
            timeout(
                if kind == "snapshot" {
                    ATTACH_WAIT
                } else {
                    WAIT
                },
                async {
                    let mut writer = self.writer.lock().await;
                    let (tx, rx) = oneshot::channel();
                    let token = self.ids.fetch_add(1, Ordering::Relaxed);
                    {
                        let mut state = self.pending.lock().unwrap();
                        if let Some(reason) = &state.closed {
                            return Err(closed(reason));
                        }
                        state
                            .waiters
                            .entry(key.clone())
                            .or_default()
                            .push_back((token, tx));
                    }
                    let _registration = Registration {
                        pending: self.pending.clone(),
                        key,
                        token,
                    };
                    let mut bytes = serde_json::to_vec(&message).map_err(err)?;
                    bytes.push(b'\n');
                    if let Err(e) = writer.write_all(&bytes).await {
                        let mut state = self.pending.lock().unwrap();
                        let reason = state
                            .closed
                            .get_or_insert_with(|| format!("write I/O error: {e}"))
                            .clone();
                        state.waiters.clear();
                        return Err(closed(&reason));
                    }
                    drop(writer);
                    match timeout(wait, rx).await {
                        Ok(Ok(v)) if v["type"] == "error" => {
                            Err(err(v["message"].as_str().unwrap_or("server error")))
                        }
                        Ok(Ok(v)) => Ok(Some(v)),
                        Ok(Err(_)) => {
                            let state = self.pending.lock().unwrap();
                            Err(closed(state.closed.as_deref().unwrap_or("unknown reason")))
                        }
                        Err(_) if quiet_ok => Ok(None),
                        Err(_) => Err(err("server reply timed out")),
                    }
                },
            )
            .await
            .map_err(|_| err("server request timed out"))?
        }
        pub async fn list(&self) -> Result<Vec<SessionInfo>> {
            let v = self
                .exchange(json!({"type":"list"}), "sessions", None, None, WAIT, false)
                .await?
                .unwrap();
            serde_json::from_value(v["sessions"].clone()).map_err(err)
        }
        pub async fn open(&self, cwd: &str) -> Result<String> {
            let id = self.id();
            let v = self
                .exchange(
                    json!({"type":"open","id":id,"cwd":cwd}),
                    "opened",
                    Some(&id),
                    None,
                    WAIT,
                    false,
                )
                .await?
                .unwrap();
            v["session"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| err("invalid opened reply"))
        }
        pub async fn attach(&self, session: &str) -> Result<Snapshot> {
            let v = self
                .exchange(
                    json!({"type":"attach","session":session}),
                    "snapshot",
                    None,
                    Some(session),
                    ATTACH_WAIT,
                    false,
                )
                .await?
                .unwrap();
            serde_json::from_value(v).map_err(err)
        }
        pub async fn request(&self, session: &str, command: Value) -> Result<Value> {
            let id = self.id();
            let v = self
                .exchange(
                    json!({"type":"request","session":session,"id":id,"command":command}),
                    "response",
                    Some(&id),
                    None,
                    WAIT,
                    false,
                )
                .await?
                .unwrap();
            v.get("record")
                .cloned()
                .ok_or_else(|| err("invalid response reply"))
        }
        /// A matching resolved confirms completion. Silence for five seconds is
        /// reported as unconfirmed for older servers; it does not prove application.
        pub async fn answer(
            &self,
            session: &str,
            question_id: &str,
            answer: Answer,
        ) -> Result<AnswerOutcome> {
            let mut v = json!({"type":"answer","session":session,"id":question_id});
            match answer {
                Answer::Confirmed(b) => v["confirmed"] = json!(b),
                Answer::Value(s) => v["value"] = json!(s),
                Answer::Cancelled => v["cancelled"] = json!(true),
            }
            let reply = self
                .exchange(
                    v,
                    "resolved",
                    Some(question_id),
                    Some(session),
                    Duration::from_secs(5),
                    true,
                )
                .await?;
            Ok(if reply.is_some() {
                AnswerOutcome::Resolved
            } else {
                AnswerOutcome::Unconfirmed
            })
        }
        pub async fn close(&self, session: &str) -> Result<()> {
            self.exchange(
                json!({"type":"close","session":session}),
                "detached",
                None,
                Some(session),
                WAIT,
                false,
            )
            .await?;
            Ok(())
        }
        pub fn subscribe(&self) -> broadcast::Receiver<Value> {
            self.events.subscribe()
        }
        pub(crate) fn is_closed(&self) -> bool {
            self.pending.lock().unwrap().closed.is_some()
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn path_precedence() {
            let path = |explicit: Option<&str>,
                        server: Option<&str>,
                        xdg: Option<&str>,
                        home: Option<&str>| {
                resolve_path(
                    explicit.map(PathBuf::from),
                    server.map(Into::into),
                    xdg.map(Into::into),
                    home.map(Into::into),
                )
                .unwrap()
            };
            assert_eq!(
                path(
                    Some("/explicit"),
                    Some("/server"),
                    Some("/xdg"),
                    Some("/home")
                ),
                PathBuf::from("/explicit")
            );
            assert_eq!(
                path(None, Some("/server"), Some("/xdg"), Some("/home")),
                PathBuf::from("/server/server.sock")
            );
            assert_eq!(
                path(None, None, Some("/xdg"), Some("/home")),
                PathBuf::from("/xdg/gentle-shell-server/server.sock")
            );
            assert_eq!(
                path(None, None, None, Some("/home")),
                PathBuf::from("/home/.local/state/gentle-shell-server/server.sock")
            );
        }
    }
}
#[cfg(unix)]
pub use platform::{socket_path, GssClient};

#[cfg(not(unix))]
pub struct GssClient;
#[cfg(not(unix))]
impl GssClient {
    fn unsupported<T>() -> Result<T> {
        Err(io::Error::other(
            "gentle-shell-server is not supported on this platform",
        ))
    }
    pub async fn connect(_: Option<PathBuf>) -> Result<Self> {
        Self::unsupported()
    }
    pub async fn list(&self) -> Result<Vec<SessionInfo>> {
        Self::unsupported()
    }
    pub async fn open(&self, _: &str) -> Result<String> {
        Self::unsupported()
    }
    pub async fn attach(&self, _: &str) -> Result<Snapshot> {
        Self::unsupported()
    }
    pub async fn request(&self, _: &str, _: Value) -> Result<Value> {
        Self::unsupported()
    }
    pub async fn answer(&self, _: &str, _: &str, _: Answer) -> Result<AnswerOutcome> {
        Self::unsupported()
    }
    pub async fn close(&self, _: &str) -> Result<()> {
        Self::unsupported()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        broadcast::channel(1).1
    }
}
impl SessionClient for GssClient {
    async fn list(&self) -> Result<Vec<SessionInfo>> {
        self.list().await
    }
    async fn open(&self, cwd: &str) -> Result<String> {
        self.open(cwd).await
    }
    async fn attach(&self, session: &str) -> Result<Snapshot> {
        self.attach(session).await
    }
    async fn request(&self, session: &str, command: Value) -> Result<Value> {
        self.request(session, command).await
    }
    async fn answer(
        &self,
        session: &str,
        question_id: &str,
        answer: Answer,
    ) -> Result<AnswerOutcome> {
        self.answer(session, question_id, answer).await
    }
    async fn close(&self, session: &str) -> Result<()> {
        self.close(session).await
    }
    fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.subscribe()
    }
}
