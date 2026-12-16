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
    ) -> impl Future<Output = Result<()>> + Send;
    fn close(&self, session: &str) -> impl Future<Output = Result<()>> + Send;
    fn subscribe(&self) -> broadcast::Receiver<Value>;
}

#[cfg(unix)]
mod platform {
    use super::*;
    use serde_json::json;
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{unix::OwnedWriteHalf, UnixStream},
        sync::Mutex,
        time::{sleep, timeout, Instant},
    };
    const LIMIT: u64 = 8 * 1024 * 1024;
    const WAIT: Duration = Duration::from_secs(30);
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
    async fn read_message(
        reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Result<Value> {
        loop {
            let mut line = Vec::new();
            let n = (&mut *reader)
                .take(LIMIT + 2)
                .read_until(b'\n', &mut line)
                .await?;
            if n == 0 {
                return Err(err("server connection closed"));
            }
            if line.last() != Some(&b'\n') || line.len() as u64 > LIMIT + 1 {
                return Err(err("invalid or oversized server line"));
            }
            line.pop();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_slice(&line).map_err(err)?;
            if !value.is_object() {
                return Err(err("server message is not an object"));
            }
            return Ok(value);
        }
    }
    pub struct GssClient {
        writer: Mutex<OwnedWriteHalf>,
        events: broadcast::Sender<Value>,
        closed: tokio::sync::watch::Receiver<bool>,
        serial: Mutex<()>,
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
            let (closed_tx, closed) = tokio::sync::watch::channel(false);
            let tx = events.clone();
            tokio::spawn(async move {
                while let Ok(message) = read_message(&mut reader).await {
                    let _ = tx.send(message);
                }
                let _ = closed_tx.send(true);
            });
            Ok(Self {
                writer: Mutex::new(writer),
                events,
                closed,
                serial: Mutex::new(()),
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
            timeout(WAIT, async {
                // The relay has no request id on list, attach or close. Serialize all
                // exchanges so unsolicited and id-less replies cannot satisfy another call.
                let _guard = self.serial.lock().await;
                let mut rx = self.events.subscribe();
                let mut closed = self.closed.clone();
                if *closed.borrow() { return Err(err("server connection closed")); }
                let mut bytes = serde_json::to_vec(&message).map_err(err)?;
                bytes.push(b'\n');
                self.writer.lock().await.write_all(&bytes).await?;
                let deadline = Instant::now() + wait;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => return if quiet_ok { Ok(None) } else { Err(err("server reply timed out")) },
                        changed = closed.changed() => { let _ = changed; return Err(err("server connection closed")); },
                        received = rx.recv() => {
                            let v = received.map_err(err)?;
                            let typ = v["type"].as_str().unwrap_or("");
                            let id_matches = id.is_none_or(|i| v["id"].as_str() == Some(i));
                            let session_matches = session.is_none_or(|s| v["session"].as_str() == Some(s));
                            if typ == "error" && id_matches && (session.is_none() || v.get("session").is_none() || session_matches) {
                                return Err(err(v["message"].as_str().unwrap_or("server error")));
                            }
                            if typ == kind && id_matches && session_matches { return Ok(Some(v)); }
                        }
                    }
                }
            }).await.map_err(|_| err("server request timed out"))?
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
                    WAIT,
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
        /// accepted for older servers; this does not prove the answer was applied.
        pub async fn answer(&self, session: &str, question_id: &str, answer: Answer) -> Result<()> {
            let mut v = json!({"type":"answer","session":session,"id":question_id});
            match answer {
                Answer::Confirmed(b) => v["confirmed"] = json!(b),
                Answer::Value(s) => v["value"] = json!(s),
                Answer::Cancelled => v["cancelled"] = json!(true),
            }
            self.exchange(
                v,
                "resolved",
                Some(question_id),
                Some(session),
                Duration::from_secs(5),
                true,
            )
            .await?;
            Ok(())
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
    pub async fn answer(&self, _: &str, _: &str, _: Answer) -> Result<()> {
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
    async fn answer(&self, session: &str, question_id: &str, answer: Answer) -> Result<()> {
        self.answer(session, question_id, answer).await
    }
    async fn close(&self, session: &str) -> Result<()> {
        self.close(session).await
    }
    fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.subscribe()
    }
}
