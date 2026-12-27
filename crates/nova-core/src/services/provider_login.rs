//! Provider login process coordination.
use std::{path::{Path, PathBuf}, process::{Command, Stdio}, sync::{Arc, Mutex}, time::Duration};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, watch, Notify},
};
use zeroize::Zeroizing;

pub trait Launcher: Send + Sync + 'static {
    fn command(&self) -> Result<Command, &'static str>;
}

impl Launcher for Box<dyn Launcher + Send + Sync> {
    fn command(&self) -> Result<Command, &'static str> {
        (**self).command()
    }
}

/// Runs the embedded bridge in the brain's operator sandbox.
pub struct BrainLauncher {
    env: crate::brain::BrainEnv,
    node: Option<PathBuf>,
    node_error_logged: std::sync::atomic::AtomicBool,
    nova: Option<PathBuf>,
}
impl BrainLauncher {
    pub fn new(env: crate::brain::BrainEnv, node: PathBuf, nova: Option<PathBuf>) -> Self {
        Self { env, node: Some(node), node_error_logged: false.into(), nova }
    }
    /// Resolve Node on each launch so a later installation becomes usable.
    pub fn new_dynamic(env: crate::brain::BrainEnv, nova: Option<PathBuf>) -> Self {
        let error = crate::brain::resolve_node(None).err();
        if let Some(error) = &error { eprintln!("provider login: Node unavailable: {error}"); }
        Self { env, node: None, node_error_logged: error.is_some().into(), nova }
    }
}
impl Launcher for BrainLauncher {
    fn command(&self) -> Result<Command, &'static str> {
        use crate::brain::sandbox::{self, Mode};
        let node = match &self.node {
            Some(node) => node.clone(),
            None => match crate::brain::resolve_node(None) {
                Ok(node) => {
                    self.node_error_logged.store(false, std::sync::atomic::Ordering::Relaxed);
                    node
                }
                Err(error) => {
                    if !self.node_error_logged.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        eprintln!("provider login: Node unavailable: {error}");
                    }
                    return Err("launch");
                }
            },
        };
        let root = crate::brain_fs::BrainRoot::open(&self.env.root).map_err(|_| "launch")?;
        root.write_atomic(Path::new("provider-login.mjs"),
            include_bytes!("../../brain/provider-login.mjs"), 0o600).map_err(|_| "launch")?;
        let helper = self.env.root.join("provider-login.mjs");
        let mut mounts = sandbox::daemon_mounts(&self.env,
            self.nova.as_deref().unwrap_or(Path::new("/nonexistent")));
        if !node.starts_with(&self.env.root) && !node.starts_with("/usr") {
            mounts.read_only.push(node.clone());
        }
        let work = self.env.root.join("work");
        let cwd = if work.is_dir() { work.as_path() } else { self.env.root.as_path() };
        sandbox::command(&self.env, Mode::Operator, &node,
            &[helper.into_os_string()], cwd, &mounts).map_err(|_| "launch")
    }
}

/// A short-lived answer, never formatted, displayed or cloned.
pub struct Secret(Zeroizing<String>);
impl Secret {
    pub fn new(value: String) -> Self { Self(Zeroizing::new(value)) }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub oauth: bool,
    pub api_key: bool,
    pub connected: bool,
}

#[derive(Clone, Serialize)]
pub struct State {
    pub id: Option<String>,
    pub awaiting: bool,
    pub state: String,
    pub url: Option<String>,
    pub user_code: Option<String>,
    pub options: Vec<Choice>,
    pub message: Option<String>,
    pub kind: Option<String>,
    pub restart_required: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice { pub id: String, pub label: String }
impl Default for State {
    fn default() -> Self {
        Self {
            id: None,
            awaiting: false,
            state: "list".into(),
            url: None,
            user_code: None,
            options: Vec::new(),
            message: None,
            kind: None,
            restart_required: false,
        }
    }
}

struct Answer { id: String, value: Secret, sensitive: bool }
struct Shared {
    state: State,
    providers: Vec<Provider>,
    sender: Option<mpsc::Sender<Answer>>,
    cancel: Option<watch::Sender<bool>>,
    stopped: bool,
    login_active: bool,
    terminal_received: bool,
    generation: u64,
    task: Option<tokio::task::AbortHandle>,
    prompt_id: Option<String>,
    prompt_sensitive: bool,
    restart_pending: bool,
    restart_at: Option<tokio::time::Instant>,
}
enum Operation { List, Login(String, String, Option<Secret>), Logout(String) }
struct Completion { providers: Option<Vec<Provider>> }
pub struct ProviderLogin<L: Launcher> {
    launcher: L,
    shared: Arc<Mutex<Shared>>,
    ended: Arc<Notify>,
    timeout: Duration,
}
impl<L: Launcher> ProviderLogin<L> {
    pub fn new(launcher: L) -> Self {
        Self {
            launcher,
            shared: Arc::new(Mutex::new(Shared {
                state: State::default(), providers: Vec::new(), sender: None,
                cancel: None, stopped: false, login_active: false, terminal_received: false,
                generation: 0, task: None, prompt_id: None,
                prompt_sensitive: false,
                restart_pending: false, restart_at: None,
            })),
            ended: Arc::new(Notify::new()),
            timeout: Duration::from_secs(900),
        }
    }
    #[doc(hidden)]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
    pub fn state_now(&self) -> State {
        let shared = self.shared.lock().unwrap();
        let mut state = shared.state.clone();
        state.restart_required = shared.restart_pending;
        state
    }
    pub async fn state(&self) -> State { self.state_now() }
    pub fn acknowledge_restart(&self) {
        let mut shared = self.shared.lock().unwrap();
        shared.restart_pending = false;
        shared.restart_at = None;
    }
    pub(crate) fn acknowledge_restart_after(&self, started: tokio::time::Instant) {
        let mut shared = self.shared.lock().unwrap();
        if shared.restart_at.is_some_and(|at| started > at) {
            shared.restart_pending = false;
            shared.restart_at = None;
        }
    }
    fn begin(&self, operation: Operation)
        -> Result<oneshot::Receiver<Result<Completion, &'static str>>, &'static str>
    {
        let mut shared = self.shared.lock().unwrap();
        if shared.stopped { return Err("shutdown"); }
        if shared.cancel.is_some() { return Err("busy"); }
        match &operation {
            Operation::Login(id, method, key) => {
                if key.as_ref().is_some_and(|key| key.0.starts_with('!') || key.0.len() > 8192) ||
                    (method != "api_key" && key.is_some()) { return Err("invalid"); }
                let provider = shared.providers.iter().find(|p| p.id == *id).ok_or("invalid")?;
                if !matches!(method.as_str(), "oauth" | "api_key") ||
                    (method == "oauth" && !provider.oauth) ||
                    (method == "api_key" && !provider.api_key) { return Err("invalid"); }
            }
            Operation::Logout(id) => {
                if !shared.providers.iter().any(|p| p.id == *id) { return Err("invalid"); }
            }
            Operation::List => (),
        }
        let session_id = if matches!(operation, Operation::Login(..)) {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|_| "random")?;
            let mut id = String::new();
            for byte in random {
                use std::fmt::Write;
                write!(&mut id, "{byte:02x}").map_err(|_| "random")?;
            }
            Some(id)
        } else {
            None
        };
        let command = self.launcher.command().map_err(|_| "launch")?;
        let (sender, receiver) = mpsc::channel(256);
        let (cancel, cancelled) = watch::channel(false);
        let (tx, rx) = oneshot::channel();
        shared.sender = Some(sender);
        shared.cancel = Some(cancel);
        shared.login_active = matches!(operation, Operation::Login(..));
        shared.terminal_received = false;
        if !matches!(operation, Operation::List) {
            shared.prompt_id = None;
            shared.state = State { id: session_id, state: "working".into(), ..State::default() };
        }
        shared.generation = shared.generation.wrapping_add(1);
        let generation = shared.generation;
        let is_list = matches!(operation, Operation::List);
        let target = self.shared.clone();
        let recovery = self.shared.clone();
        let ended = self.ended.clone();
        let timeout = self.timeout;
        let mut task = tokio::spawn(worker(
            command, target, receiver, cancelled, operation, timeout,
        ));
        shared.task = Some(task.abort_handle());
        tokio::spawn(async move {
            let joined = tokio::time::timeout(timeout.saturating_add(Duration::from_secs(6)),
                &mut task).await;
            let result = match joined {
                Ok(Ok(result)) => result,
                other => {
                    let mut kind = if other.is_err() { "timeout" } else { "crash" };
                    if other.is_err() {
                        task.abort();
                        let _ = tokio::time::timeout(Duration::from_secs(1), &mut task).await;
                    }
                    let mut shared = recovery.lock().unwrap();
                    if shared.generation == generation {
                        if shared.cancel.as_ref().is_some_and(|v| *v.borrow()) {
                            kind = "cancelled";
                        }
                        if !is_list {
                            shared.restart_pending = true;
                            shared.restart_at = Some(tokio::time::Instant::now());
                            shared.state = State {
                                id: shared.state.id.clone(), state: "failed".into(),
                                message: Some("No he podido completar la conexión.".into()),
                                kind: Some(kind.into()), ..State::default()
                            };
                        }
                        shared.sender = None;
                        shared.cancel = None;
                        shared.task = None;
                        shared.prompt_id = None;
                        shared.login_active = false;
                        shared.terminal_received = false;
                    }
                    Err(kind)
                }
            };
            let _ = tx.send(result);
            ended.notify_waiters();
            ended.notify_one();
        });
        Ok(rx)
    }
    pub async fn list(&self) -> Result<Vec<Provider>, &'static str> {
        {
            let shared = self.shared.lock().unwrap();
            if shared.stopped { return Err("shutdown"); }
            if shared.login_active { return Ok(shared.providers.clone()); }
        }
        self.begin(Operation::List)?.await.map_err(|_| "crash")??.providers.ok_or("invalid")
    }
    /// Starts a sign-in and tells when it has ended completely.
    pub fn start_tracked(&self, provider: &str, method: &str, key: Option<Secret>)
        -> Result<impl std::future::Future<Output = ()> + Send + 'static, &'static str>
    {
        let done = self.begin(Operation::Login(provider.into(), method.into(), key))?;
        Ok(async move { let _ = done.await; })
    }
    /// Starts a sign-in and returns its result after it has ended completely.
    pub fn start_tracked_result(&self, provider: &str, method: &str, key: Option<Secret>)
        -> Result<impl std::future::Future<Output = Result<(), &'static str>> + Send + 'static,
            &'static str>
    {
        let done = self.begin(Operation::Login(provider.into(), method.into(), key))?;
        Ok(async move { done.await.map_err(|_| "crash")??; Ok(()) })
    }
    /// Starts a sign-out and returns its result after it has ended completely.
    pub fn logout_tracked(&self, provider: &str)
        -> Result<impl std::future::Future<Output = Result<(), &'static str>> + Send + 'static,
            &'static str>
    {
        let done = self.begin(Operation::Logout(provider.into()))?;
        Ok(async move { done.await.map_err(|_| "crash")??; Ok(()) })
    }
    pub async fn start(&self, provider: &str, method: &str, key: Option<Secret>)
        -> Result<(), &'static str>
    {
        let _completion = self.begin(Operation::Login(provider.into(), method.into(), key))?;
        Ok(())
    }
    pub fn answer_now(&self, id: &str, value: Secret) -> Result<(), &'static str> {
        if value.0.starts_with('!') || value.0.len() > 8192 { return Err("invalid"); }
        let mut shared = self.shared.lock().unwrap();
        if shared.state.id.as_deref() != Some(id) { return Err("stale"); }
        let sender = shared.sender.clone().ok_or("stale")?;
        let prompt_id = shared.prompt_id.clone().ok_or("stale")?;
        sender.try_send(Answer { id: prompt_id, value, sensitive: shared.prompt_sensitive })
            .map_err(|_| "busy")?;
        shared.prompt_id = None;
        shared.state.awaiting = false;
        shared.state.state = "working".into();
        Ok(())
    }
    pub async fn answer(&self, id: &str, value: Secret) -> Result<(), &'static str> {
        self.answer_now(id, value)
    }
    pub fn cancel_now(&self) -> Result<(), &'static str> {
        let shared = self.shared.lock().unwrap();
        if shared.terminal_received { return Err("stale"); }
        shared.cancel.as_ref().ok_or("stale")?.send(true).map_err(|_| "stale")
    }
    pub async fn cancel(&self) -> Result<(), &'static str> {
        self.cancel_now()
    }
    pub async fn logout(&self, provider: &str) -> Result<(), &'static str> {
        self.begin(Operation::Logout(provider.into()))?.await.map_err(|_| "crash")??;
        Ok(())
    }
    pub async fn shutdown(&self) {
        loop {
            let notified = self.ended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut shared = self.shared.lock().unwrap();
                shared.stopped = true;
                match &shared.cancel {
                    None => return,
                    Some(cancel) if !shared.terminal_received => { let _ = cancel.send(true); }
                    Some(_) => (),
                }
            }
            if tokio::time::timeout(Duration::from_secs(6), notified).await.is_err() {
                if let Some(task) = &self.shared.lock().unwrap().task { task.abort(); }
            }
        }
    }
}
impl<L: Launcher> Drop for ProviderLogin<L> {
    fn drop(&mut self) {
        if let Some(cancel) = &self.shared.lock().unwrap().cancel { let _ = cancel.send(true); }
    }
}

fn ident(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|c|
        c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}
fn label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}
fn url(value: &str) -> bool {
    if value.len() > 4096 || value.chars().any(char::is_control) { return false; }
    let Ok(uri) = value.parse::<hyper::Uri>() else { return false; };
    uri.scheme_str() == Some("https") && uri.authority().is_some_and(|authority|
        !authority.as_str().contains('@') && !authority.host().is_empty())
}
fn code(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|c|
        c.is_ascii_alphanumeric() || matches!(c, b'-' | b' '))
}
fn providers(value: &serde_json::Value) -> Result<Vec<Provider>, &'static str> {
    let result: Vec<Provider> = serde_json::from_value(value.clone()).map_err(|_| "invalid")?;
    if result.len() > 256 { return Err("invalid"); }
    let mut ids = std::collections::HashSet::new();
    if result.iter().any(|p| !ident(&p.id, 128) || !label(&p.name) || !ids.insert(&p.id)) {
        return Err("invalid");
    }
    Ok(result)
}
struct Fingerprint { len: usize, hash: [u8; 32] }
fn remember(value: &str, fingerprints: &mut Vec<Fingerprint>) -> Result<(), &'static str> {
    if value.chars().count() < 8 { return Ok(()); }
    if fingerprints.len() >= 64 { return Err("invalid"); }
    let mut encoded = Zeroizing::new(Vec::with_capacity(value.len().saturating_mul(3)));
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() ||
            matches!(byte, b'-' | b'_' | b'.' | b'~' | b'!' | b'\'' | b'(' | b')' | b'*')
        {
            encoded.push(byte);
        } else {
            encoded.push(b'%');
            encoded.push(b"0123456789ABCDEF"[(byte >> 4) as usize]);
            encoded.push(b"0123456789ABCDEF"[(byte & 15) as usize]);
        }
    }
    for bytes in [value.as_bytes(), encoded.as_slice()] {
        if !bytes.is_empty() && bytes.len() <= 4096 {
            fingerprints.push(Fingerprint { len: bytes.len(), hash: Sha256::digest(bytes).into() });
        }
    }
    Ok(())
}
fn leaks(value: &serde_json::Value, fingerprints: &[Fingerprint]) -> bool {
    match value {
        serde_json::Value::String(text) => {
            text.len() > 4096 || fingerprints.iter().any(|fingerprint|
                text.as_bytes().windows(fingerprint.len).any(|window|
                    <[u8; 32]>::from(Sha256::digest(window)) == fingerprint.hash))
        }
        serde_json::Value::Array(values) => values.iter().any(|v| leaks(v, fingerprints)),
        serde_json::Value::Object(values) => values.values().any(|v| leaks(v, fingerprints)),
        _ => false,
    }
}
async fn line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R, result: &mut Vec<u8>)
    -> Result<Vec<u8>, &'static str>
{
    loop {
        let bytes = reader.fill_buf().await.map_err(|_| "crash")?;
        if bytes.is_empty() { return Err("crash"); }
        let count = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |i| i + 1);
        if result.len() + count > 65536 { return Err("invalid"); }
        let done = bytes[count - 1] == b'\n';
        result.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if done { return Ok(std::mem::take(result)); }
    }
}
async fn send_answer(stdin: &mut tokio::process::ChildStdin, answer: Answer)
    -> Result<(), &'static str>
{
    #[derive(Serialize)]
    struct Wire<'a> { command: &'static str, id: &'a str, value: &'a str }
    let capacity = answer.value.0.len().saturating_mul(6).saturating_add(answer.id.len() + 128);
    let mut data = Zeroizing::new(Vec::with_capacity(capacity));
    serde_json::to_writer(&mut *data, &Wire {
        command: "answer", id: &answer.id, value: &answer.value.0,
    }).map_err(|_| "invalid")?;
    data.push(b'\n');
    stdin.write_all(&data).await.map_err(|_| "crash")
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) { self.0.abort(); }
}

async fn worker(command: Command, shared: Arc<Mutex<Shared>>, mut receiver: mpsc::Receiver<Answer>,
    mut cancel: watch::Receiver<bool>, mut operation: Operation, timeout: Duration)
    -> Result<Completion, &'static str>
{
    let request = match &operation {
        Operation::List => serde_json::json!({"command":"list"}),
        Operation::Login(provider, method, _) => serde_json::json!({
            "command":"login", "provider":provider, "method":method,
        }),
        Operation::Logout(provider) => serde_json::json!({"command":"logout", "provider":provider}),
    };
    let mut command = tokio::process::Command::from(command);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let spawned = command.spawn();
    let result = if let Ok(mut child) = spawned {
        #[cfg(unix)]
        let group = crate::services::mcp_probe::ProcessGroup::new(child.id().unwrap());
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        let mut drain = tokio::spawn(async move {
            let mut buffer = [0; 4096];
            let mut count = 0u64;
            while let Ok(n) = stderr.read(&mut buffer).await {
                if n == 0 { break; }
                count = count.saturating_add(n as u64);
            }
            count
        });
        let _drain_guard = AbortOnDrop(drain.abort_handle());
        let outcome = async {
            let request = format!("{request}\n");
            tokio::select! {
                biased;
                _ = async { let _ = cancel.wait_for(|v| *v).await; } => return Err("cancelled"),
                result = stdin.write_all(request.as_bytes()) => result.map_err(|_| "crash")?,
            }
            let mut fingerprints = Vec::new();
            let mut events = 0usize;
            let mut buffered = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    _ = async { let _ = cancel.wait_for(|v| *v).await; } => {
                        return Err("cancelled");
                    },
                    answer = receiver.recv() => {
                        let answer = answer.ok_or("cancelled")?;
                        if answer.sensitive { remember(&answer.value.0, &mut fingerprints)?; }
                        tokio::select! {
                            biased;
                            _ = async { let _ = cancel.wait_for(|v| *v).await; } => {
                                return Err("cancelled");
                            }
                            result = send_answer(&mut stdin, answer) => result?,
                        }
                    }
                    result = line(&mut stdout, &mut buffered) => {
                        events += 1;
                        if events > 256 { return Err("invalid"); }
                        let bytes = result?;
                        let event: serde_json::Value = serde_json::from_slice(&bytes)
                            .map_err(|_| "invalid")?;
                        let kind = event.get("event").and_then(|v| v.as_str()).ok_or("invalid")?;
                        if ["url", "id", "code", "options"].iter().any(|key|
                            event.get(*key).is_some_and(|value| leaks(value, &fingerprints))) {
                            return Err("invalid");
                        }
                        if kind == "prompt" {
                            let id = event["id"].as_str().filter(|v| ident(v, 128))
                                .ok_or("invalid")?;
                            if let Operation::Login(_, method, key) = &mut operation {
                                if method == "api_key" && event["type"].as_str() == Some("secret") {
                                    if let Some(value) = key.take() {
                                        remember(&value.0, &mut fingerprints)?;
                                        let answer = Answer {
                                            id: id.into(), value, sensitive: true,
                                        };
                                        tokio::select! {
                                            biased;
                                            _ = async {
                                                let _ = cancel.wait_for(|v| *v).await;
                                            } => return Err("cancelled"),
                                            result = send_answer(&mut stdin, answer) => result?,
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                        let mut shared = shared.lock().unwrap();
                        let mut state = shared.state.clone();
                        let mut prompt_id = None;
                        let mut prompt_sensitive = false;
                        match kind {
                            "list" if matches!(operation, Operation::List) => {
                                return Ok(Completion {
                                    providers: Some(providers(&event["providers"])?),
                                });
                            }
                            "page" if matches!(operation, Operation::Login(..)) => {
                                let value = event["url"].as_str().filter(|v| url(v))
                                    .ok_or("invalid")?;
                                state.url = Some(value.into());
                                state.state = "open".into();
                            }
                            "prompt" if matches!(operation, Operation::Login(..)) => {
                                let id = event["id"].as_str().filter(|v| ident(v, 128))
                                    .ok_or("invalid")?;
                                let prompt = event["type"].as_str().ok_or("invalid")?;
                                if !matches!(prompt, "text" | "secret" | "manual_code" | "select") {
                                    return Err("invalid");
                                }
                                prompt_id = Some(id.to_owned());
                                prompt_sensitive = matches!(prompt, "secret" | "manual_code");
                                let keep_page = state.state == "open" && !state.awaiting &&
                                    prompt != "select";
                                state.awaiting = true;
                                state.options.clear();
                                state.user_code = None;
                                if !keep_page { state.url = None; }
                                if prompt == "select" {
                                    let choices: Vec<Choice> =
                                        serde_json::from_value(event["options"].clone())
                                            .map_err(|_| "invalid")?;
                                    if choices.is_empty() || choices.len() > 40 ||
                                        choices.iter().any(|v|
                                            !ident(&v.id, 128) || !label(&v.label))
                                    {
                                        return Err("invalid");
                                    }
                                    state.state = "choose".into();
                                    state.options = choices;
                                } else {
                                    state.state = if keep_page { "open" } else { "code" }.into();
                                }
                            }
                            "device" if matches!(operation, Operation::Login(..)) => {
                                let link = event["url"].as_str().filter(|v| url(v))
                                    .ok_or("invalid")?;
                                let value = event["code"].as_str().filter(|v| code(v))
                                    .ok_or("invalid")?;
                                state.state = "device".into();
                                state.url = Some(link.into());
                                state.user_code = Some(value.into());
                            }
                            "withdrawn" if matches!(operation, Operation::Login(..)) => {
                                let id = event["id"].as_str().filter(|v| ident(v, 128))
                                    .ok_or("invalid")?;
                                if shared.prompt_id.as_deref() == Some(id) {
                                    shared.prompt_id = None;
                                    state.awaiting = false;
                                }
                            }
                            "progress" if matches!(operation, Operation::Login(..)) => (),
                            "done" if !matches!(operation, Operation::List) => {
                                if matches!(operation, Operation::Login(_, _, Some(_))) {
                                    return Err("invalid");
                                }
                                return Ok(Completion { providers: None });
                            }
                            "failed" => {
                                return Err(match event["kind"].as_str() {
                                    Some("unsupported") => "unsupported",
                                    Some("cancelled") => "cancelled",
                                    Some("login" | "logout" | "list") => "provider",
                                    _ => "invalid",
                                });
                            }
                            _ => return Err("invalid"),
                        }
                        if let Some(id) = prompt_id {
                            shared.prompt_id = Some(id);
                            shared.prompt_sensitive = prompt_sensitive;
                        }
                        shared.state = state;
                    }
                }
            }
        };
        let mut result = tokio::time::timeout(timeout, outcome).await.unwrap_or(Err("timeout"));
        {
            let mut shared = shared.lock().unwrap();
            if *cancel.borrow() { result = Err("cancelled"); }
            shared.terminal_received = true;
        }
        #[cfg(unix)]
        drop(group);
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        if tokio::time::timeout(Duration::from_secs(2), &mut drain).await.is_err() {
            drain.abort();
            let _ = tokio::time::timeout(Duration::from_secs(1), &mut drain).await;
        }
        result
    } else { Err("launch") };
    let mut shared = shared.lock().unwrap();
    match &result {
        Ok(completion) => {
            if let Some(providers) = &completion.providers {
                shared.providers = providers.clone();
            } else {
                shared.restart_pending = true;
                shared.restart_at = Some(tokio::time::Instant::now());
                shared.state = State {
                    id: shared.state.id.clone(),
                    state: "done".into(),
                    restart_required: true,
                    ..State::default()
                };
            }
        }
        Err(kind) if !matches!(operation, Operation::List) => {
            // Pi can persist a credential before its local snapshot synchronization fails.
            shared.restart_pending = true;
            shared.restart_at = Some(tokio::time::Instant::now());
            shared.state = State {
                id: shared.state.id.clone(),
                state: "failed".into(),
                message: Some("No he podido completar la conexión.".into()),
                kind: Some((*kind).into()),
                ..State::default()
            };
        }
        Err(_) => (),
    }
    shared.sender = None;
    shared.cancel = None;
    shared.task = None;
    shared.prompt_id = None;
    shared.login_active = false;
    shared.terminal_received = false;
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn node_outage_is_logged_again_after_recovery() {
        const CHILD: &str = "NOVA_NODE_OUTAGE_TEST_DIR";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            let wrapper = dir.join("bwrap");
            std::fs::write(&wrapper, "").unwrap();
            let env = crate::brain::BrainEnv::new(&dir).with_bwrap(wrapper);
            env.prepare_root().unwrap();
            let launcher = BrainLauncher::new_dynamic(env, None);
            assert!(launcher.command().is_err());
            assert!(launcher.command().is_err());
            let node = dir.join("node");
            std::fs::write(&node, "").unwrap();
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(launcher.command().is_ok());
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(launcher.command().is_err());
            assert!(launcher.command().is_err());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact",
                "services::provider_login::tests::node_outage_is_logged_again_after_recovery",
                "--nocapture"])
            .env("PATH", dir.path()).env(CHILD, dir.path()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stderr)
            .matches("provider login: Node unavailable:").count(), 2);
    }
}
