use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::brain::{operator, BrainEnv};

const LIMIT: usize = 256 * 1024;

type Runner = dyn Fn(Kind, &mut dyn FnMut(&[u8])) -> i32 + Send + Sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind { Update, Upgrade, Extensions }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start { Started, Busy(Option<Kind>), TurnRunning, Unavailable }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Idle,
    Running { kind: Kind, started: i64 },
    Ok { kind: Kind, started: i64, ended: i64 },
    Failed { kind: Kind, started: i64, ended: i64, code: i32 },
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Snapshot {
    pub status: Status,
    pub output: String,
    pub next_cursor: u64,
    pub dropped: bool,
}

struct State {
    status: Status,
    text: String,
    base: u64,
    job_start: u64,
    next: u64,
    restart: bool,
    utf8: Vec<u8>,
    escape: u8,
    line: String,
    long_line: bool,
}

impl State {
    fn append(&mut self, data: &[u8]) {
        self.utf8.extend_from_slice(data);
        loop {
            match std::str::from_utf8(&self.utf8) {
                Ok(text) => {
                    let text = text.to_owned();
                    self.utf8.clear();
                    self.append_text(&text);
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    let text = String::from_utf8(self.utf8.drain(..valid).collect()).unwrap();
                    self.append_text(&text);
                    if let Some(length) = error.error_len() {
                        self.utf8.drain(..length);
                        self.append_text("�");
                    } else {
                        break;
                    }
                }
            }
        }
    }

    fn append_text(&mut self, text: &str) {
        for c in text.chars() {
            if c == '\n' && matches!(self.escape, 3 | 4) {
                self.escape = 0;
            }
            match self.escape {
                1 => {
                    self.escape = match c { '[' => 2, ']' => 3, _ => 0 };
                    continue;
                }
                2 => {
                    if ('\u{40}'..='\u{7e}').contains(&c) { self.escape = 0; }
                    continue;
                }
                3 => {
                    if c == '\u{7}' { self.escape = 0; }
                    if c == '\u{1b}' { self.escape = 4; }
                    continue;
                }
                4 => {
                    self.escape = if c == '\\' { 0 } else { 3 };
                    continue;
                }
                _ => {}
            }
            if c == '\u{1b}' { self.escape = 1; continue; }
            if c.is_control() && c != '\n' && c != '\t' { continue; }
            if c == '\n' {
                self.flush_line(true);
            } else if !self.long_line {
                if self.line.len() + c.len_utf8() > 8192 {
                    self.line.clear();
                    self.long_line = true;
                } else {
                    self.line.push(c);
                }
            }
        }
    }

    fn flush_line(&mut self, newline: bool) {
        let line = if self.long_line {
            "[línea demasiado larga]".to_owned()
        } else if job_credential(&self.line) {
            "[línea oculta: podía contener una clave]".to_owned()
        } else {
            redact_paths_and_urls(&self.line)
        };
        self.text.push_str(&line);
        self.next += line.len() as u64;
        if newline {
            self.text.push('\n');
            self.next += 1;
        }
        self.line.clear();
        self.long_line = false;
        if self.text.len() > LIMIT {
            let mut drop = self.text.len() - LIMIT;
            while !self.text.is_char_boundary(drop) { drop += 1; }
            self.text.drain(..drop);
            self.base += drop as u64;
        }
    }
}

// Credential names hide the whole line intentionally; false positives such as monkey=banana
// are accepted because values cannot be delimited safely (spaces, quotes, JSON).
fn job_credential(line: &str) -> bool {
    use crate::daemon::pending_actions::{credential_name, credential_value};
    let lower = line.to_ascii_lowercase();
    let field = line.contains([':', '=', '"', '\'']);
    if line.split(|c: char| c.is_whitespace()
        || matches!(c, ':' | '=' | '"' | '\'' | ',' | '{' | '}'))
        .filter(|word| !word.is_empty()).any(|word| credential_value(word)
            || credential_name(word) && (!word.eq_ignore_ascii_case("token") || field)) {
        return true;
    }
    if ["token=", "key=", "password=", "secret="].iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    ["bearer ", "basic ", "token "].iter().any(|marker| {
        lower.match_indices(marker).any(|(index, _)| {
            if index > 0 && lower.as_bytes()[index - 1].is_ascii_alphanumeric() { return false; }
            let tail = line[index + marker.len()..].trim_start_matches(|c: char|
                c.is_whitespace() || matches!(c, '"' | '\'' | '(' | '[' | '{'));
            let length = tail.bytes().take_while(|c|
                c.is_ascii_alphanumeric() || b"+/=._~-".contains(c)).count();
            let value = &tail[..length];
            let mixed = value.bytes().any(|c| c.is_ascii_lowercase())
                && value.bytes().any(|c| c.is_ascii_uppercase());
            let digit = value.bytes().any(|c| c.is_ascii_digit());
            if *marker == "token " { return length >= 8 && (digit || mixed); }
            length >= 16 || length >= 6 && (digit
                || value.bytes().any(|c| b"+/=._~-".contains(&c))
                || *marker == "basic " && mixed
                    && value.bytes().skip(1).any(|c| c.is_ascii_uppercase()))
        })
    })
}

fn redact_paths_and_urls(line: &str) -> String {
    let mut homes = String::new();
    let mut rest = line;
    loop {
        let next = ["/home/", "/Users/"].iter().filter_map(|prefix| {
            rest.find(prefix).map(|index| (index, *prefix))
        }).min_by_key(|(index, _)| *index);
        let Some((index, prefix)) = next else { break };
        let tail = &rest[index + prefix.len()..];
        let end = tail.find(|c: char| {
            c == '/' || c.is_whitespace() || matches!(c, '"' | '\'' | ':' | ',')
        }).unwrap_or(tail.len());
        if end > 0 {
            homes.push_str(&rest[..index]);
            homes.push('~');
            rest = &tail[end..];
        } else {
            homes.push_str(&rest[..index + prefix.len()]);
            rest = tail;
        }
    }
    homes.push_str(rest);
    let mut result = String::new();
    let mut rest = homes.as_str();
    while let Some(index) = rest.find("://") {
        let authority = &rest[index + 3..];
        let end = authority.find(|c: char| {
            c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>')
        }).unwrap_or(authority.len());
        result.push_str(&rest[..index + 3]);
        let host = &authority[..end];
        result.push_str(host.rsplit_once('@').map_or(host, |(_, host)| host));
        rest = &authority[end..];
    }
    result.push_str(rest);
    result
}

pub struct BrainJobs {
    state: Arc<Mutex<State>>,
    runner: Arc<Runner>,
    busy: Arc<dyn Fn() -> bool + Send + Sync>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    lock_path: PathBuf,
    versions: Arc<dyn Fn() -> Result<serde_json::Value, String> + Send + Sync>,
    turn_gate: Arc<dyn Fn() -> Option<Arc<tokio::sync::Mutex<()>>> + Send + Sync>,
    running_flag: tokio::sync::watch::Sender<bool>,
}

impl BrainJobs {
    pub fn new(
        runner: impl Fn(Kind, &mut dyn FnMut(&[u8])) -> i32 + Send + Sync + 'static,
        busy: impl Fn() -> bool + Send + Sync + 'static,
        lock_path: PathBuf,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        let version_env = lock_path.parent().and_then(Path::parent).map(BrainEnv::new);
        Self {
            state: Arc::new(Mutex::new(State { status: Status::Idle, text: String::new(),
                base: 0, job_start: 0, next: 0, restart: false, utf8: Vec::new(), escape: 0,
                line: String::new(), long_line: false })), 
            runner: Arc::new(runner),
            busy: Arc::new(busy),
            clock: Arc::new(clock),
            lock_path,
            versions: Arc::new(move || match &version_env {
                Some(env) => production_versions(env),
                None => Err("Versiones no disponibles.".into()),
            }),
            turn_gate: Arc::new(|| None),
            running_flag: tokio::sync::watch::channel(false).0,
        }
    }

    pub fn with_turn_gate(self, gate: Arc<tokio::sync::Mutex<()>>) -> Self {
        self.with_turn_gate_source(move || Some(gate.clone()))
    }

    pub fn with_turn_gate_source(
        mut self,
        source: impl Fn() -> Option<Arc<tokio::sync::Mutex<()>>> + Send + Sync + 'static,
    ) -> Self {
        self.turn_gate = Arc::new(source);
        self
    }

    pub fn with_running_flag(mut self, flag: tokio::sync::watch::Sender<bool>) -> Self {
        self.running_flag = flag;
        self
    }

    pub fn with_versions(
        mut self,
        source: impl Fn() -> Result<serde_json::Value, String> + Send + Sync + 'static,
    ) -> Self {
        self.versions = Arc::new(source);
        self
    }

    pub fn versions(&self) -> Result<serde_json::Value, String> {
        (self.versions)()
    }

    pub fn start(&self, kind: Kind) -> Start {
        self.start_with_completion(kind).0
    }

    pub fn start_with_completion(
        &self, kind: Kind,
    ) -> (Start, tokio::sync::watch::Receiver<Option<Status>>) {
        let (completion, receiver) = tokio::sync::watch::channel(None);
        (self.start_inner(kind, completion), receiver)
    }

    fn start_inner(&self, kind: Kind, completion: tokio::sync::watch::Sender<Option<Status>>)
        -> Start {
        let mut state = self.state.lock().unwrap();
        if let Status::Running { kind, .. } = state.status { return Start::Busy(Some(kind)); }
        if state.restart { return Start::Busy(None); }
        let original_gate = (self.turn_gate)();
        let turn_guard = match &original_gate {
            Some(gate) => match gate.clone().try_lock_owned() {
                Ok(guard) => Some(guard),
                Err(_) => return Start::TurnRunning,
            },
            None => None,
        };
        // Without an injected client gate, a turn can start after this check; CLI has no gate.
        if (self.busy)() { return Start::TurnRunning; }
        let lock = match operator::lock(&self.lock_path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Start::Busy(None);
            }
            Err(error) => {
                eprintln!("brain job lock unavailable: {error}");
                return Start::Unavailable;
            }
        };
        self.running_flag.send_replace(true);
        let replacement_gate = (self.turn_gate)();
        let replacement_guard = match replacement_gate {
            Some(gate) if original_gate.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &gate)) => {
                match gate.try_lock_owned() {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        self.running_flag.send_replace(false);
                        return Start::TurnRunning;
                    }
                }
            }
            _ => None,
        };
        let started = (self.clock)();
        state.text.clear();
        state.base = state.next;
        state.job_start = state.next;
        state.utf8.clear();
        state.escape = 0;
        state.line.clear();
        state.long_line = false;
        state.status = Status::Running { kind, started };
        let flag = self.running_flag.clone();
        let shared = self.state.clone();
        let runner = self.runner.clone();
        let clock = self.clock.clone();
        std::thread::spawn(move || {
            // An administrator stopping core ends the sandbox, as it does for the CLI.
            let _lock = lock;
            let _turn_guard = turn_guard;
            let _replacement_guard = replacement_guard;
            let mut output = |bytes: &[u8]| shared.lock().unwrap().append(bytes);
            let code = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runner(kind, &mut output)
            })).unwrap_or(1);
            let mut state = shared.lock().unwrap();
            if !state.utf8.is_empty() {
                state.utf8.clear();
                state.append_text("�");
            }
            if !state.line.is_empty() || state.long_line {
                state.flush_line(false);
            }
            let ended = clock();
            drop(_lock);
            drop(_turn_guard);
            drop(_replacement_guard);
            state.status = if code == 0 { Status::Ok { kind, started, ended } }
                else { Status::Failed { kind, started, ended, code } };
            completion.send_replace(Some(state.status.clone()));
            flag.send_replace(false);
        });
        Start::Started
    }

    pub fn state(&self, cursor: u64) -> Snapshot {
        let state = self.state.lock().unwrap();
        let mut index = cursor.saturating_sub(state.base).min(state.text.len() as u64) as usize;
        while index < state.text.len() && !state.text.is_char_boundary(index) { index += 1; }
        Snapshot { status: state.status.clone(), output: state.text[index..].to_owned(),
            next_cursor: state.next, dropped: state.base > state.job_start && cursor < state.base }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state.lock().unwrap().status, Status::Running { .. })
    }

    pub fn reserve_restart(&self) -> Option<RestartReservation> {
        let mut state = self.state.lock().unwrap();
        if state.restart || matches!(state.status, Status::Running { .. }) { return None; }
        let lock = match operator::lock(&self.lock_path) {
            Ok(lock) => Some(lock),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return None,
            Err(error) => {
                eprintln!("restart lock unavailable: {error}");
                None
            }
        };
        state.restart = true;
        Some(RestartReservation { state: self.state.clone(), committed: false, lock })
    }
}

pub struct RestartReservation {
    state: Arc<Mutex<State>>,
    committed: bool,
    lock: Option<std::fs::File>,
}
impl RestartReservation {
    pub fn commit(&mut self) { self.committed = true; }
}
impl Drop for RestartReservation {
    fn drop(&mut self) {
        if self.committed {
            if let Some(lock) = self.lock.take() { std::mem::forget(lock); }
        } else {
            self.lock.take();
            self.state.lock().unwrap().restart = false;
        }
    }
}

pub fn production_versions(env: &BrainEnv) -> Result<serde_json::Value, String> {
    let current = env.root.join(".gentle-shell/current");
    let target = std::fs::read_link(current).map_err(|_| "Versiones no disponibles.".to_string())?;
    let name = target.file_name().and_then(|name| name.to_str())
        .ok_or("Versiones no disponibles.")?;
    let (shell, pi) = name.rsplit_once('-').ok_or("Versiones no disponibles.")?;
    if shell.is_empty() || pi.is_empty() || !name.bytes().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')
    }) {
        return Err("Versiones no disponibles.".into());
    }
    Ok(serde_json::json!({"nova": env!("CARGO_PKG_VERSION"), "brain": shell,
        "pi": pi, "extensions": "no se sabe"}))
}

#[derive(Clone, Copy)]
struct Limits {
    idle: Duration,
    total: Duration,
    grace: Duration,
}

fn run_command(mut command: Command, limits: Limits, sink: &mut dyn FnMut(&[u8])) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match crate::brain::retry_busy(|| command.spawn()) {
        Ok(child) => child,
        Err(error) => {
            sink(error.to_string().as_bytes());
            return 1;
        }
    };
    #[cfg(unix)]
    let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (send, receive) = std::sync::mpsc::sync_channel(8);
    for mut input in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)] {
        let send = send.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            while let Ok(n) = input.read(&mut buf) {
                if n == 0 { break; }
                if send.send(buf[..n].to_vec()).is_err() { break; }
            }
        });
    }
    drop(send);
    let started = Instant::now();
    let mut last_output = started;
    let mut ended = None;
    let mut disconnected = false;
    loop {
        if ended.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => ended = Some((status, Instant::now())),
                Ok(None) => (),
                Err(error) => {
                    sink(error.to_string().as_bytes());
                    let _ = child.kill();
                    let _ = child.wait();
                    return 1;
                }
            }
        }
        let now = Instant::now();
        if let Some((status, at)) = ended {
            if disconnected || now.duration_since(at) >= Duration::from_secs(2) {
                return status.code().unwrap_or(1);
            }
        } else if now.duration_since(started) >= limits.total
            || now.duration_since(last_output) >= limits.idle {
            #[cfg(unix)]
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::TERM);
            #[cfg(not(unix))]
            let _ = child.kill();
            std::thread::sleep(limits.grace);
            #[cfg(unix)]
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            let _ = child.wait();
            sink("\nLa actualización no respondía y se ha detenido.\n".as_bytes());
            return 1;
        }
        let deadline = match ended {
            Some((_, at)) => at + Duration::from_secs(2),
            None => (started + limits.total).min(last_output + limits.idle),
        };
        let wait = deadline.saturating_duration_since(now).min(Duration::from_millis(50));
        if disconnected {
            std::thread::sleep(wait);
        } else {
            match receive.recv_timeout(wait) {
                Ok(bytes) => {
                    last_output = Instant::now();
                    sink(&bytes);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => disconnected = true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

pub fn production_runner(
    env: BrainEnv,
    nova: PathBuf,
) -> impl Fn(Kind, &mut dyn FnMut(&[u8])) -> i32 + Send + Sync {
    move |kind, emit| {
        let args: Vec<std::ffi::OsString> = match kind {
            Kind::Update => vec!["update".into()],
            Kind::Upgrade => vec!["upgrade".into()],
            Kind::Extensions => vec!["update".into(), "--extensions".into()],
        };
        let command = match operator::command(&env, Path::new(&nova), &args) {
            Ok(command) => command,
            Err(error) => { emit(error.to_string().as_bytes()); return 1; }
        };
        run_command(command, Limits { idle: Duration::from_secs(15 * 60),
            total: Duration::from_secs(60 * 60), grace: Duration::from_secs(5) }, emit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    fn wait(jobs: &BrainJobs) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let state = jobs.state(0);
            if !matches!(state.status, Status::Running { .. }) {
                return state;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn turn_reservation_excludes_job_and_job_excludes_turn() {
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let held = gate.clone().try_lock_owned().unwrap();
        let control = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = control.clone();
        let jobs = BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
            let (lock, cond) = &*worker;
            let mut released = lock.lock().unwrap();
            while !*released { released = cond.wait(released).unwrap(); }
            0
        }, || false, dir.path().join("lock"), || 42).with_turn_gate(gate.clone());
        assert_eq!(jobs.start(Kind::Update), Start::TurnRunning);
        drop(held);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        assert!(gate.try_lock().is_err());
        let (lock, cond) = &*control;
        *lock.lock().unwrap() = true;
        cond.notify_all();
        wait(&jobs);
        assert!(gate.try_lock().is_ok());
    }

    #[test]
    fn replacement_during_job_start_is_checked_before_running() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let held = gate.try_lock().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let selected = calls.clone();
        let replacement = gate.clone();
        let jobs = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || false,
            dir.path().join("lock"), || 42)
            .with_turn_gate_source(move || {
                if selected.fetch_add(1, Ordering::SeqCst) == 0 { None }
                else { Some(replacement.clone()) }
            });
        assert_eq!(jobs.start(Kind::Update), Start::TurnRunning);
        assert!(!jobs.is_running());
        drop(held);
    }

    #[test]
    fn replacement_client_gate_is_checked_on_each_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = Arc::new(tokio::sync::Mutex::new(()));
        let second = Arc::new(tokio::sync::Mutex::new(()));
        let current = Arc::new(Mutex::new(Some(first.clone())));
        let source = current.clone();
        let jobs = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || false,
            dir.path().join("lock"), || 42)
            .with_turn_gate_source(move || source.lock().unwrap().clone());
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        wait(&jobs);
        *current.lock().unwrap() = Some(second.clone());
        let held = second.try_lock().unwrap();
        assert_eq!(jobs.start(Kind::Update), Start::TurnRunning);
        drop(held);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        wait(&jobs);
    }

    #[cfg(unix)]
    #[test]
    fn runner_limits_output_exit_and_descendant_pipes() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher");
        let limits = Limits { idle: Duration::from_millis(150), total: Duration::from_millis(500),
            grace: Duration::from_millis(30) };
        let run = |script: &str, limits| {
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            let mut output = Vec::new();
            let started = Instant::now();
            let code = run_command(Command::new(&path), limits, &mut |chunk| {
                output.extend_from_slice(chunk);
            });
            (code, String::from_utf8(output).unwrap(), started.elapsed())
        };
        let (code, output, _) = run("echo stdout; echo stderr >&2; exit 7", limits);
        assert_eq!(code, 7);
        assert!(output.contains("stdout\n"));
        assert!(output.contains("stderr\n"));
        let (code, output, elapsed) = run("exec /bin/sleep 5", limits);
        assert_ne!(code, 0);
        assert!(output.contains("La actualización no respondía y se ha detenido."));
        assert!(elapsed < Duration::from_secs(3));
        let (code, output, elapsed) = run("while :; do echo x; /bin/sleep 0.02; done", limits);
        assert_ne!(code, 0);
        assert!(output.contains("La actualización no respondía y se ha detenido."));
        assert!(elapsed >= limits.total);
        assert!(elapsed < Duration::from_secs(3));
        let longer = Limits { idle: Duration::from_secs(10), total: Duration::from_secs(10),
            grace: limits.grace };
        let (code, output, elapsed) = run("/bin/sleep 4 & echo finished; exit 0", longer);
        assert_eq!(code, 0);
        assert!(output.contains("finished\n"));
        assert!(elapsed < Duration::from_secs(3));
        let mut output = Vec::new();
        let code = run_command(Command::new(dir.path().join("missing")), limits,
            &mut |chunk| output.extend_from_slice(chunk));
        assert_ne!(code, 0);
        assert!(!output.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn timed_out_job_fails_and_releases_lock_and_turn_gate() {
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("stall");
        fs::write(&script, "#!/bin/sh\ntrap '' TERM\nwhile :; do /bin/sleep 1; done\n")
            .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let lock = dir.path().join("lock");
        let jobs = BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
            run_command(Command::new(&script), Limits { idle: Duration::from_millis(100),
                total: Duration::from_secs(3), grace: Duration::from_millis(30) }, output)
        }, || false, lock.clone(), || 42).with_turn_gate(gate.clone());
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let snapshot = wait(&jobs);
        assert!(matches!(snapshot.status, Status::Failed { .. }));
        assert!(snapshot.output.contains("La actualización no respondía y se ha detenido."));
        assert!(operator::lock(&lock).is_ok());
        assert!(gate.try_lock().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn production_runner_passes_kind_arguments_to_operator() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("bwrap");
        fs::write(&stub, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap(stub);
        fs::create_dir_all(&env.root).unwrap();
        let runner = production_runner(env, dir.path().join("nova"));
        for (kind, expected) in [(Kind::Update, "update\n"), (Kind::Upgrade, "upgrade\n"),
            (Kind::Extensions, "update\n--extensions\n")] {
            let mut output = Vec::new();
            assert_eq!(runner(kind, &mut |chunk| output.extend_from_slice(chunk)), 0);
            assert!(String::from_utf8(output).unwrap().ends_with(expected));
        }
    }

    #[test]
    fn fresh_reader_does_not_report_previous_job_output_as_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = BrainJobs::new(|_, output: &mut dyn FnMut(&[u8])| {
            output(b"hello\n");
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        wait(&jobs);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let result = wait(&jobs);
        assert_eq!(result.output, "hello\n");
        assert!(!result.dropped);
    }

    #[test]
    fn home_and_url_credentials_are_redacted_across_every_split() {
        let input = b"/home/maple/file /Users/alice/file https://user:pass@example.test/x\n";
        for split in 0..=input.len() {
            let dir = tempfile::tempdir().unwrap();
            let jobs = BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
                output(&input[..split]);
                output(&input[split..]);
                0
            }, || false, dir.path().join("lock"), || 42);
            assert_eq!(jobs.start(Kind::Update), Start::Started);
            assert_eq!(wait(&jobs).output, "~/file ~/file https://example.test/x\n");
        }
    }

    #[test]
    fn job_output_hides_home_and_credentials_byte_by_byte() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = BrainJobs::new(|_, output: &mut dyn FnMut(&[u8])| {
            for byte in b"/home/ava\nBearer abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMN\n" {
                output(&[*byte]);
            }
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let output = wait(&jobs).output;
        assert!(!output.contains("/home/ava"), "{output}");
        assert!(!output.contains("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMN"), "{output}");
    }

    #[test]
    fn job_redaction_covers_markers_homes_and_ordinary_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut input = String::new();
        for marker in ["bEaReR ", "BaSiC ", "ToKeN=", "KeY=", "PaSsWoRd=", "SeCrEt="] {
            input.push_str(&format!("{marker}abc123\nprefix {marker}\"abc123\" suffix\n"));
        }
        input.push_str(concat!(
            "/home/x /home/x\" /home/x: /home/x, /home/x\n",
            "/Users/x /Users/x\" /Users/x: /Users/x, /Users/x\n",
            "keyboard=us\n/homework\n"
        ));
        let jobs = BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
            for byte in input.bytes() { output(&[byte]); }
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let output = wait(&jobs).output;
        assert!(!output.contains("abc123"), "{output}");
        assert!(!output.contains("bEaReR "), "{output}");
        assert!(!output.contains("prefix BaSiC"), "{output}");
        assert_eq!(output.lines().filter(|line| line.contains("línea oculta")).count(), 12);
        assert!(output.contains("~ ~\" ~: ~, ~\n~ ~\" ~: ~, ~\n"), "{output}");
        assert!(output.ends_with("keyboard=us\n/homework\n"), "{output}");
    }

    #[test]
    fn job_redaction_hides_credential_lines_and_preserves_ordinary_text() {
        let dir = tempfile::tempdir().unwrap();
        let input = concat!("password: hunter22\n", "{\"api_key\": \"abc123\"}\n",
            "{\"access_token\": \"abc123\"}\n", "apikey=abc123\n", "PGPASSWORD=abc123\n",
            "authToken=abc123\n", "clientSecret=abc123\n", "password=correct horse battery\n",
            "monkey=banana\nBearer abc123\nBearer abcdefghijklmnop\n",
            "Basic setup complete\nbasic authentication failed for registry\n",
            "missing bearer token in request\n");
        let jobs = BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
            for byte in input.bytes() { output(&[byte]); }
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let expected = format!("{}Basic setup complete\nbasic authentication failed for registry\n\
            missing bearer token in request\n",
            "[línea oculta: podía contener una clave]\n".repeat(11));
        assert_eq!(wait(&jobs).output, expected);
    }

    #[test]
    fn credential_tokens_with_punctuation_and_prose_are_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let input = concat!("Bearer abc123)\n", "Bearer abc123;\n", "Bearer  abc123\n",
            "Basic [dXNlcjpwYXNz]\n", "using token abcdef123456\n",
            "using token abCdefgh\n", "Basic setup\n", "Basic Settings\n",
            "using token abc1234\n",
            "missing bearer token in request\n");
        let jobs = BrainJobs::new(move |_, output: &mut dyn FnMut(&[u8])| {
            for byte in input.bytes() { output(&[byte]); }
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let expected = format!("{}Basic setup\nBasic Settings\nusing token abc1234\n\
            missing bearer token in request\n",
            "[línea oculta: podía contener una clave]\n".repeat(6));
        assert_eq!(wait(&jobs).output, expected);
    }

    #[test]
    fn unterminated_osc_ends_at_newline() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = BrainJobs::new(|_, output: &mut dyn FnMut(&[u8])| {
            output(b"before\x1b]unfinished\nafter\n");
            0
        }, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        assert_eq!(wait(&jobs).output, "before\nafter\n");
    }

    #[test]
    fn credential_lines_are_hidden_even_when_split_or_unterminated() {
        let dir = tempfile::tempdir().unwrap();
        let runner = |_, output: &mut dyn FnMut(&[u8])| {
            output(b"Maple\napi_");
            output(b"key=secretvalue\nMagnet\npassword=");
            output(b"secretvalue");
            0
        };
        let jobs = BrainJobs::new(runner, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        assert_eq!(wait(&jobs).output, concat!("Maple\n",
            "[línea oculta: podía contener una clave]\n", "Magnet\n",
            "[línea oculta: podía contener una clave]"));
    }

    #[test]
    fn oversized_line_is_hidden_and_marked() {
        let dir = tempfile::tempdir().unwrap();
        let runner = |_, output: &mut dyn FnMut(&[u8])| {
            output(&vec![b'a'; 9000]);
            output(b"password=secretvalue\nMaple\n");
            0
        };
        let jobs = BrainJobs::new(runner, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let output = wait(&jobs).output;
        assert!(!output.contains("secretvalue"));
        assert!(output.contains("[línea demasiado larga]"));
        assert!(output.ends_with("Maple\n"));
    }

    #[cfg(unix)]
    #[test]
    fn local_versions_use_only_current_link_name() {
        use std::{fs, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path());
        let shell = env.root.join(".gentle-shell");
        fs::create_dir_all(&shell).unwrap();
        symlink("versions/5.4.0-1.6.0", shell.join("current")).unwrap();
        let jobs = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || false,
            dir.path().join("brain/update.lock"), || 42);
        let versions = jobs.versions().unwrap();
        assert_eq!(versions["brain"], "5.4.0");
        assert_eq!(versions["pi"], "1.6.0");
        assert_eq!(versions["nova"], env!("CARGO_PKG_VERSION"));
        assert_eq!(versions["extensions"], "no se sabe");
    }

    #[test]
    fn versions_come_from_injected_source() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || false,
            dir.path().join("lock"), || 42)
            .with_versions(|| Ok(serde_json::json!({"brain": "1", "nova": "2"})));
        assert_eq!(jobs.versions().unwrap()["brain"], "1");
    }

    #[test]
    fn fake_jobs_complete_with_output() {
        let dir = tempfile::tempdir().unwrap();
        let runner = |kind, output: &mut dyn FnMut(&[u8])| {
            match kind {
                Kind::Update => { output(b"Maple completed\n"); 0 }
                Kind::Upgrade => { output(b"Magnet failed\n"); 7 }
                Kind::Extensions => 0,
            }
        };
        let jobs = BrainJobs::new(runner, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let result = wait(&jobs);
        assert!(matches!(result.status, Status::Ok { kind: Kind::Update, .. }));
        assert_eq!(result.output, "Maple completed\n");
        assert_eq!(jobs.start(Kind::Upgrade), Start::Started);
        let result = wait(&jobs);
        assert!(matches!(result.status, Status::Failed { kind: Kind::Upgrade, code: 7, .. }));
        assert_eq!(result.output, "Magnet failed\n");
    }

    #[test]
    fn busy_and_lock_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let runner_gate = gate.clone();
        let jobs = BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
            let (lock, wake) = &*runner_gate;
            let mut released = lock.lock().unwrap();
            while !*released { released = wake.wait(released).unwrap(); }
            0
        }, || false, dir.path().join("lock"), || 42);
        let other = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || false,
            dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Extensions), Start::Started);
        assert_eq!(jobs.start(Kind::Update), Start::Busy(Some(Kind::Extensions)));
        assert_eq!(other.start(Kind::Update), Start::Busy(None));
        assert!(jobs.reserve_restart().is_none());
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
        wait(&jobs);
        assert!(jobs.reserve_restart().is_some());
        let busy = BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0, || true,
            dir.path().join("lock"), || 42);
        assert_eq!(busy.start(Kind::Update), Start::TurnRunning);
    }

    #[test]
    fn output_is_bounded_and_sanitized_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let runner = |_, output: &mut dyn FnMut(&[u8])| {
            for _ in 0..1024 {
                output(&vec![b'x'; 1023]);
                output(b"\n");
            }
            output(b"\n\x1b[31mMaple\x1b[0m\x01 ");
            output(&[0xc3]);
            output(&[0xb1, b'\n']);
            0
        };
        let jobs = BrainJobs::new(runner, || false, dir.path().join("lock"), || 42);
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        let state = wait(&jobs);
        assert!(state.dropped);
        assert!(state.output.len() <= 256 * 1024);
        assert!(state.output.ends_with("\nMaple ñ\n"));
        assert_eq!(jobs.state(state.next_cursor).output, "");
    }
}
