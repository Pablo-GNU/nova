//! Lifecycle management for the private RPC brain.
use super::{client::BrainClient, retry_busy, BrainEnv};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::{watch, Notify},
    time::Instant,
};

/// Supervisor state; a published client takes precedence over this status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrainStatus {
    NotSetUp,
    Starting,
    Ready,
    Failing,
    SandboxFailed,
}

const MAX_FAILED_STARTS: u32 = 3;

fn launcher_status(env: &BrainEnv) -> BrainStatus {
    if env.launcher().exists() { BrainStatus::Starting } else { BrainStatus::NotSetUp }
}

pub struct BrainSupervisor {
    clients: watch::Receiver<Option<BrainClient>>,
    status: watch::Receiver<BrainStatus>,
    fallback: watch::Sender<Option<(String, String)>>,
    restart: Arc<Notify>,
    job_flag: watch::Sender<bool>,
}

impl BrainSupervisor {
    pub fn start(env: BrainEnv, shutdown: watch::Receiver<bool>) -> Self {
        Self::start_with_backoff(
            env,
            shutdown,
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(300),
        )
    }

    pub fn start_with_token(env: BrainEnv, shutdown: watch::Receiver<bool>, token: String) -> Self {
        Self::start_with_proxy(env, shutdown, token, None)
    }

    pub fn start_with_proxy(env: BrainEnv, shutdown: watch::Receiver<bool>, token: String, proxy: Option<super::config::McpProxy>) -> Self {
        Self::start_inner(env, shutdown, Duration::from_secs(1), Duration::from_secs(60), Duration::from_secs(300), Some(token), proxy)
    }

    pub fn start_with_backoff(
        env: BrainEnv,
        shutdown: watch::Receiver<bool>,
        initial: Duration,
        max: Duration,
        healthy: Duration,
    ) -> Self {
        Self::start_inner(env, shutdown, initial, max, healthy, None, None)
    }

    fn start_inner(env: BrainEnv, shutdown: watch::Receiver<bool>, initial: Duration, max: Duration, healthy: Duration, token: Option<String>, proxy: Option<super::config::McpProxy>) -> Self {
        let (tx, clients) = watch::channel(None);
        let (status_tx, status) = watch::channel(launcher_status(&env));
        let (fallback, _) = watch::channel(None);
        let restart = Arc::new(Notify::new());
        let (job_flag, job_receiver) = watch::channel(false);
        tokio::spawn(run(env, shutdown, tx, status_tx, fallback.clone(), restart.clone(), initial,
            max, healthy, token, proxy, job_receiver));
        Self { clients, status, fallback, restart, job_flag }
    }

    pub(crate) fn job_flag(&self) -> watch::Sender<bool> {
        self.job_flag.clone()
    }

    pub fn restarter(&self) -> Arc<Notify> {
        self.restart.clone()
    }
    pub fn restart(&self) {
        self.restart.notify_one();
    }
    pub fn client(&self) -> Option<BrainClient> {
        self.clients.borrow().clone()
    }
    pub fn watch(&self) -> watch::Receiver<Option<BrainClient>> {
        self.clients.clone()
    }
    pub fn watch_status(&self) -> watch::Receiver<BrainStatus> {
        self.status.clone()
    }
    pub fn fallback_handle(&self) -> watch::Sender<Option<(String, String)>> {
        self.fallback.clone()
    }
}

async fn retry_child_exit<T, F>(child: &mut T, mut attempt: F, shutdown: &mut watch::Receiver<bool>, restart: &Notify, mut backoff: Duration, max: Duration) -> bool
where
    F: for<'a> FnMut(&'a mut T) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'a>>,
{
    loop {
        tokio::select! {
            _ = shutdown.wait_for(|v| *v) => return false,
            _ = tokio::time::sleep(backoff) => {},
            _ = restart.notified() => {},
        }
        let result = tokio::select! {
            _ = shutdown.wait_for(|v| *v) => return false,
            result = attempt(child) => result,
        };
        match result {
            Ok(()) => return true,
            Err(error) => eprintln!("brain termination failed; refusing respawn: {error}"),
        }
        backoff = backoff.saturating_mul(2).min(max);
    }
}

async fn run(
    mut env: BrainEnv,
    mut shutdown: watch::Receiver<bool>,
    tx: watch::Sender<Option<BrainClient>>,
    status: watch::Sender<BrainStatus>,
    fallback: watch::Sender<Option<(String, String)>>,
    restart: Arc<Notify>,
    initial: Duration,
    max: Duration,
    healthy: Duration,
    token: Option<String>,
    proxy: Option<super::config::McpProxy>,
    job_flag: watch::Receiver<bool>,
) {
    if !env.root.is_absolute() {
        match std::env::current_dir() {
            Ok(cwd) => env.root = cwd.join(&env.root),
            Err(error) => {
                eprintln!("brain cannot resolve state directory: {error}");
                status.send_replace(BrainStatus::Failing);
                let _ = shutdown.wait_for(|v| *v).await;
                return;
            }
        }
    }
    let mut attempted = std::collections::HashSet::new();
    let mut backoff = initial;
    let mut missing_prompt_logged = false;
    let mut missing_launcher_logged = false;
    let mut last_sandbox_error: Option<String> = None;
    let mut failed_starts = 0u32;
    // A client can become ready briefly and still crash repeatedly before becoming healthy.
    let mut early_exits = 0u32;
    loop {
        if *shutdown.borrow() {
            break;
        }
        if launcher_status(&env) == BrainStatus::NotSetUp {
            status.send_if_modified(|current| {
                if *current == BrainStatus::NotSetUp { false } else { *current = BrainStatus::NotSetUp; true }
            });
            if !missing_launcher_logged {
                eprintln!("brain not set up; run nova-core brain setup");
                missing_launcher_logged = true;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                _ = shutdown.wait_for(|v| *v) => break,
                _ = restart.notified() => { attempted.clear(); },
            }
            continue;
        }
        if missing_launcher_logged || *status.borrow() == BrainStatus::NotSetUp {
            missing_launcher_logged = false;
            failed_starts = 0;
            early_exits = 0;
            backoff = initial;
            status.send_replace(BrainStatus::Starting);
        }
        let nova = std::env::current_exe().ok().map(|path| path.with_file_name("nova")).unwrap_or_default();
        let checked = tokio::select! {
            result = async {
                super::sandbox::prepare_daemon(&env).map_err(|error| error.to_string())?;
                let mounts = super::sandbox::daemon_mounts(&env, &nova);
                super::sandbox::check(&env, &mounts).await
            } => result,
            _ = shutdown.wait_for(|v| *v) => break,
            _ = restart.notified() => { attempted.clear(); continue; },
        };
        if let Err(reason) = checked {
            status.send_if_modified(|current| { if *current == BrainStatus::SandboxFailed { false } else { *current = BrainStatus::SandboxFailed; true } });
            if last_sandbox_error.as_deref() != Some(&reason) {
                eprintln!("brain sandbox unavailable: {reason}");
                last_sandbox_error = Some(reason);
            }
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {},
                _ = shutdown.wait_for(|v| *v) => break,
                _ = restart.notified() => { attempted.clear(); },
            }
            backoff = backoff.saturating_mul(2).min(max);
            continue;
        }
        last_sandbox_error = None;
        if *status.borrow() == BrainStatus::SandboxFailed { status.send_replace(BrainStatus::Starting); }
        match prepare_version(&env, &mut attempted, &mut shutdown, &restart, &status, Duration::from_secs(300), initial, max).await {
            Preparation::Continue => {},
            Preparation::Restart => { attempted.clear(); continue; },
            Preparation::Shutdown => break,
        }
        let mut initialized = false;
        let mut requested_restart = false;
        let started = Instant::now();
        let spawn_sequence = crate::brain::client::next_spawn_sequence();
        match spawn(&env, &mut missing_prompt_logged, token.as_deref(), proxy.as_ref()) {
            Ok(mut child) => {
                let stdin = child.stdin.take().expect("piped stdin");
                let stdout = child.stdout.take().expect("piped stdout");
                let stderr = child.stderr.take().expect("piped stderr");
                log_stderr(stderr);
                let client = BrainClient::new(stdout, stdin).with_job_flag(job_flag.clone())
                    .with_spawned_at(started).with_spawn_sequence(spawn_sequence)
                    .with_sessions(env.root.join("sessions"));
                let stopping = tokio::select! {
                    result = initialize(&client, &env, &fallback) => {
                        match result {
                            Ok(_) => {
                                initialized = true;
                                failed_starts = 0;
                                tx.send_replace(Some(client.clone()));
                                status.send_replace(BrainStatus::Ready);
                            },
                            Err(error) => {
                                eprintln!("brain initialization failed: {error}");
                                client.close_stdin();
                                let _ = child.start_kill();
                            }
                        }
                        false
                    },
                    _ = shutdown.wait_for(|v| *v) => true,
                };
                let stopping = if stopping {
                    true
                } else {
                    tokio::select! {
                        result = child.wait() => {
                            match result {
                                Ok(exit) => eprintln!("brain exited: {exit}"),
                                Err(error) => {
                                    eprintln!("brain wait failed; refusing respawn: {error}");
                                    tx.send_replace(None); client.close_stdin(); status.send_replace(BrainStatus::Failing);
                                    if !retry_child_exit(&mut child, |child| Box::pin(async move { child.kill().await }), &mut shutdown, &restart, backoff, max).await { break; }
                                }
                            }
                            false
                        }
                        _ = async { let _ = shutdown.wait_for(|v| *v).await; } => true,
                        _ = restart.notified() => {
                            eprintln!("restarting unsettled brain");
                            requested_restart = true;
                            attempted.clear();
                            failed_starts = 0;
                            early_exits = 0;
                            backoff = initial;
                            if let Err(error) = child.kill().await {
                                eprintln!("brain restart kill failed; refusing respawn: {error}");
                                tx.send_replace(None); client.close_stdin(); status.send_replace(BrainStatus::Failing);
                                if !retry_child_exit(&mut child, |child| Box::pin(async move { child.kill().await }), &mut shutdown, &restart, backoff, max).await { break; }
                            }
                            false
                        }
                    }
                };
                if initialized { status.send_replace(BrainStatus::Starting); }
                tx.send_replace(None);
                client.close_stdin();
                if stopping {
                    if tokio::time::timeout(Duration::from_secs(5), child.wait())
                        .await
                        .is_err()
                    {
                        let _ = child.kill().await;
                    }
                    break;
                }
                if started.elapsed() >= healthy {
                    backoff = initial;
                }
            }
            Err(error) => eprintln!("brain spawn failed: {error}"),
        }
        if !initialized {
            failed_starts = failed_starts.saturating_add(1);
            early_exits = 0;
        } else if requested_restart || started.elapsed() >= healthy {
            early_exits = 0;
        } else {
            early_exits = early_exits.saturating_add(1);
        }
        if failed_starts >= MAX_FAILED_STARTS || early_exits >= MAX_FAILED_STARTS {
            status.send_replace(BrainStatus::Failing);
        }
        if launcher_status(&env) == BrainStatus::NotSetUp {
            status.send_if_modified(|current| {
                if *current == BrainStatus::NotSetUp { false } else { *current = BrainStatus::NotSetUp; true }
            });
            if !missing_launcher_logged {
                eprintln!("brain not set up; run nova-core brain setup");
                missing_launcher_logged = true;
            }
            continue;
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {},
            _ = shutdown.wait_for(|v| *v) => break,
            _ = restart.notified() => { attempted.clear(); },
        }
        backoff = backoff.saturating_mul(2).min(max);
    }
}

fn log_stderr(stderr: tokio::process::ChildStderr) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut window = Instant::now();
        let mut count = 0;
        while let Ok(Some(line)) = lines.next_line().await {
            if window.elapsed() >= Duration::from_secs(1) { window = Instant::now(); count = 0; }
            if count < 10 { eprintln!("brain: {line}"); count += 1; }
        }
    });
}

enum Preparation { Continue, Restart, Shutdown }

async fn prepare_version(env: &BrainEnv, attempted: &mut std::collections::HashSet<String>, shutdown: &mut watch::Receiver<bool>, restart: &Notify, status: &watch::Sender<BrainStatus>, timeout: Duration, initial: Duration, max: Duration) -> Preparation {
    use std::path::{Component, Path};
    let version = (|| -> std::io::Result<String> {
        let root = crate::brain_fs::BrainRoot::open(&env.root)?;
        let target = root.read_link(Path::new(".gentle-shell/current"))?;
        let mut parts = target.components();
        let version = match (parts.next(), parts.next(), parts.next()) {
            (Some(Component::Normal(dir)), Some(Component::Normal(version)), None) if dir == "versions" => version.to_str(),
            _ => None,
        }.filter(|v| !v.is_empty() && v.len() <= 128 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_'))
            .ok_or_else(|| std::io::Error::other("invalid current version"))?;
        Ok(version.to_owned())
    })();
    let version = match version { Ok(v) => v, Err(error) => { eprintln!("brain preparation skipped: {error}"); return Preparation::Continue; } };
    let brain = match env.root.parent().and_then(|p| crate::brain_fs::BrainRoot::open(p).ok()) {
        Some(brain) => brain, None => { eprintln!("brain preparation skipped: {version}: brain directory unavailable"); return Preparation::Continue; }
    };
    if brain.read(Path::new("provisioned"), 128).is_ok_and(|v| v == version.as_bytes()) || !attempted.insert(version.clone()) { return Preparation::Continue; }
    eprintln!("brain preparation started: {version}");
    let skills = env.root.parent().unwrap().join("skills");
    let mounts = super::sandbox::Mounts { read_only: vec![skills.clone()], read_write: vec![] };
    let args = vec!["--mode".into(), "rpc".into(), "--no-skills".into(), "--skill".into(), skills.into_os_string(), "--no-prompt-templates".into(), "--no-context-files".into(), "--no-approve".into()];
    let result = super::sandbox::command(env, super::sandbox::Mode::Prepare, &env.launcher(), &args, &env.root.join("work"), &mounts);
    let mut command = match result { Ok(c) => tokio::process::Command::from(c), Err(error) => { eprintln!("brain preparation failed: {version}: {error}"); return Preparation::Continue; } };
    command.current_dir(env.root.join("work")).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    status.send_replace(BrainStatus::Starting);
    let mut child = match retry_busy(|| command.spawn()) { Ok(child) => child, Err(error) => { eprintln!("brain preparation failed: {version}: {error}"); return Preparation::Continue; } };
    log_stderr(child.stderr.take().expect("piped stderr"));
    let mut wait_failed = false;
    let outcome = tokio::select! {
        result = child.wait() => match result {
            Ok(exit) if exit.success() => {
                if let Err(error) = brain.write_atomic(Path::new("provisioned"), version.as_bytes(), 0o600) { eprintln!("brain preparation record failed: {version}: {error}"); } else { eprintln!("brain preparation finished: {version}"); }
                return Preparation::Continue;
            },
            Ok(exit) => { eprintln!("brain preparation failed: {version}: {exit}"); return Preparation::Continue; },
            Err(error) => {
                eprintln!("brain preparation wait failed for {version}; refusing respawn: {error}");
                wait_failed = true;
                Preparation::Continue
            },
        },
        _ = tokio::time::sleep(timeout) => { eprintln!("brain preparation timed out: {version}"); Preparation::Continue },
        _ = shutdown.wait_for(|v| *v) => Preparation::Shutdown,
        _ = restart.notified() => Preparation::Restart,
    };
    if matches!(outcome, Preparation::Restart) { attempted.remove(&version); }
    if wait_failed {
        status.send_replace(BrainStatus::Failing);
        return if retry_child_exit(&mut child, |child| Box::pin(async move { child.kill().await }), shutdown, restart, initial, max).await { Preparation::Continue } else { Preparation::Shutdown };
    }
    if let Err(error) = child.kill().await {
        eprintln!("brain preparation termination failed for {version}; refusing respawn: {error}");
        status.send_replace(BrainStatus::Failing);
        if !retry_child_exit(&mut child, |child| Box::pin(async move { child.kill().await }), shutdown, restart, initial, max).await { return Preparation::Shutdown; }
    }
    outcome
}

async fn initialize(client: &BrainClient, env: &BrainEnv, fallback: &watch::Sender<Option<(String, String)>>) -> Result<(), super::client::BrainError> {
    let default_state = client.check_state_and_compaction().await?;
    client.capture_default_model(&default_state);
    let state = env.root.parent().and_then(std::path::Path::parent);
    let selection = match state.map(crate::services::settings::get_brain) {
        Some(Ok(selection)) => selection,
        Some(Err(error)) => { eprintln!("brain model settings unavailable: {error}"); None },
        None => None,
    };
    if let Some((model, level)) = selection {
        let result = async {
            let (provider, id) = model.split_once('/').ok_or_else(|| super::client::BrainError::Protocol("invalid configured model".into()))?;
            let _guard = client.acquire_model_lock().await?;
            client.command(serde_json::json!({"type":"set_model", "provider":provider, "modelId":id})).await?;
            if let Err(error) = client.command(serde_json::json!({"type":"set_thinking_level", "level":level})).await {
                if let (Some(provider), Some(id)) = (default_state["model"]["provider"].as_str(), default_state["model"]["id"].as_str()) {
                    if let Err(restore) = client.command(serde_json::json!({"type":"set_model", "provider":provider, "modelId":id})).await {
                        eprintln!("brain: default model restoration failed: {restore}");
                    } else if let Some(level) = default_state["thinkingLevel"].as_str() {
                        if let Err(restore) = client.command(serde_json::json!({"type":"set_thinking_level", "level":level})).await { eprintln!("brain: default thinking restoration failed: {restore}"); }
                    }
                } else { eprintln!("brain: default model restoration unavailable"); }
                return Err(error);
            }
            Ok::<_, super::client::BrainError>(())
        }.await;
        match result {
            Ok(()) => { fallback.send_replace(None); },
            Err(error) => { eprintln!("brain: configured model could not be applied: {error}"); fallback.send_replace(Some((model, level))); },
        }
    } else { fallback.send_replace(None); }
    Ok(())
}

fn spawn(
    env: &BrainEnv,
    missing_prompt_logged: &mut bool,
    token: Option<&str>,
    proxy: Option<&super::config::McpProxy>,
) -> std::io::Result<tokio::process::Child> {
    let nova = std::env::current_exe()?.with_file_name("nova");
    spawn_with_nova_proxy(env, missing_prompt_logged, &nova, token, proxy)
}

#[cfg(test)]
fn spawn_with_nova(env: &BrainEnv, missing_prompt_logged: &mut bool, nova: &std::path::Path) -> std::io::Result<tokio::process::Child> {
    spawn_with_nova_token(env, missing_prompt_logged, nova, None)
}

#[cfg(test)]
fn spawn_with_nova_token(env: &BrainEnv, missing_prompt_logged: &mut bool, nova: &std::path::Path, token: Option<&str>) -> std::io::Result<tokio::process::Child> {
    spawn_with_nova_proxy(env, missing_prompt_logged, nova, token, None)
}

fn spawn_with_nova_proxy(
    env: &BrainEnv,
    missing_prompt_logged: &mut bool,
    nova: &std::path::Path,
    token: Option<&str>,
    proxy: Option<&super::config::McpProxy>,
) -> std::io::Result<tokio::process::Child> {
    if let Err(error) = super::config::configure_with_proxy(env, nova, token, proxy) {
        eprintln!("brain configuration reconciliation failed: {}", super::config::reconciliation_diagnostic(error.as_ref()));
        if !super::config::config_is_absent(env) {
            return Err(std::io::Error::other("brain configuration is out of date"));
        }
    }
    let work = env.root.join("work");
    let sessions = super::client::conversations::prepare_sessions(&env.root)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let result = crate::brain_fs::BrainRoot::open(&env.root)
        .and_then(|root| root.private_dir(std::path::Path::new("work")));
    if result.is_err() {
        eprintln!("brain startup refused: work directory is unsafe or unavailable");
        return Err(std::io::Error::other("brain work directory is unsafe or unavailable"));
    }
    let mut command = rpc_command(env, &sessions, missing_prompt_logged, nova)?;
    command
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    // Spawn on this runtime worker: bubblewrap's parent-death signal follows the spawning thread.
    retry_busy(|| command.spawn())
}

fn rpc_command(
    env: &BrainEnv,
    sessions: &std::path::Path,
    missing_prompt_logged: &mut bool,
    nova: &std::path::Path,
) -> std::io::Result<std::process::Command> {
    super::sandbox::prepare_daemon(env).map_err(|error| std::io::Error::other(error.to_string()))?;
    let skills = env.root.parent().expect("brain root has parent").join("skills");
    let mut args: Vec<std::ffi::OsString> = vec!["--mode".into(), "rpc".into(), "--session-dir".into(), sessions.as_os_str().into(), "--continue".into(), "--no-skills".into(), "--skill".into(), skills.into_os_string(), "--no-prompt-templates".into(), "--no-context-files".into(), "--no-approve".into()];
    let mounts = super::sandbox::daemon_mounts(env, nova);
    let prompt = env
        .root
        .parent()
        .expect("brain root has parent")
        .join("system.md");
    if prompt.is_file() {
        args.push("--append-system-prompt".into());
        args.push(prompt.as_os_str().into());
    } else if !*missing_prompt_logged {
        eprintln!(
            "brain system prompt missing at {}; run nova-core brain setup",
            prompt.display()
        );
        *missing_prompt_logged = true;
    }
    super::sandbox::command(env, super::sandbox::Mode::Daemon, &env.launcher(), &args, &env.root.join("work"), &mounts)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_child_exit_retries_and_shutdown_interrupts() {
        let (shutdown_tx, mut shutdown) = watch::channel(false);
        let restart = Notify::new();
        let mut attempts = 0;
        restart.notify_one();
        let result = retry_child_exit(&mut attempts, |n| Box::pin(async move {
            *n += 1;
            if *n < 2 { Err(std::io::Error::other("still running")) } else { Ok(()) }
        }), &mut shutdown, &restart, Duration::from_millis(1), Duration::from_millis(2)).await;
        assert!(result);
        assert_eq!(attempts, 2);
        shutdown_tx.send_replace(true);
        let result = retry_child_exit(&mut attempts, |n| Box::pin(async move { *n += 1; Ok(()) }), &mut shutdown, &restart, Duration::from_secs(60), Duration::from_secs(60)).await;
        assert!(!result);
        assert_eq!(attempts, 2);
    }

    #[cfg(unix)]
    fn fake_bwrap(env: BrainEnv) -> BrainEnv {
        use std::{os::unix::fs::PermissionsExt, sync::OnceLock};
        static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
        let dir = DIR.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("bwrap");
            std::fs::write(&path, "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --chdir) cd \"$2\" || exit 1; shift 2 ;; --) shift; exec \"$@\" ;; *) shift ;; esac; done\nexit 1\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            dir
        });
        env.with_bwrap(dir.path().join("bwrap"))
    }

    #[cfg(unix)]
    fn rpc_test_env(path: &std::path::Path) -> BrainEnv {
        let env = fake_bwrap(BrainEnv::new(path));
        std::fs::create_dir_all(env.root.join("work")).unwrap();
        env
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preparation_restart_retries_interrupted_version() {
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        let temp = tempfile::tempdir().unwrap();
        let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/preparing\"\nexec sleep 30\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("versions/1.0.0", env.root.join(".gentle-shell/current")).unwrap();
        super::super::sandbox::prepare_daemon(&env).unwrap();
        let (_tx, mut shutdown) = watch::channel(false);
        let restart = Notify::new();
        let mut attempted = std::collections::HashSet::new();
        let (status, _) = watch::channel(BrainStatus::Failing);
        let trigger = async { while !env.root.join("preparing").exists() { tokio::time::sleep(Duration::from_millis(5)).await; } assert_eq!(*status.borrow(), BrainStatus::Starting); restart.notify_one(); };
        let (result, ()) = tokio::join!(prepare_version(&env, &mut attempted, &mut shutdown, &restart, &status, Duration::from_secs(5), Duration::from_millis(1), Duration::from_millis(2)), trigger);
        assert!(matches!(result, Preparation::Restart));
        assert!(!attempted.contains("1.0.0"), "interrupted preparation must be retried");
        fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        assert!(matches!(prepare_version(&env, &mut attempted, &mut shutdown, &restart, &status, Duration::from_secs(5), Duration::from_millis(1), Duration::from_millis(2)).await, Preparation::Continue));
        assert_eq!(fs::read_to_string(temp.path().join("brain/provisioned")).unwrap(), "1.0.0");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preparation_timeout_and_shutdown_reap_child() {
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        for shutdown_now in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let env = fake_bwrap(BrainEnv::new(temp.path()));
            fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
            fs::write(env.launcher(), "#!/bin/sh\necho $$ > \"$HOME/pid\"\nexec sleep 30\n").unwrap();
            fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
            symlink("versions/1.0.0", env.root.join(".gentle-shell/current")).unwrap();
            super::super::sandbox::prepare_daemon(&env).unwrap();
            let (tx, mut shutdown) = watch::channel(false);
            let (status, _) = watch::channel(BrainStatus::Failing);
            let restart = Notify::new();
            let mut attempted = std::collections::HashSet::new();
            let trigger = async {
                while !env.root.join("pid").exists() { tokio::time::sleep(Duration::from_millis(5)).await; }
                assert_eq!(*status.borrow(), BrainStatus::Starting);
                if shutdown_now { tx.send_replace(true); }
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(prepare_version(&env, &mut attempted, &mut shutdown, &restart, &status, Duration::from_millis(200), Duration::from_millis(1), Duration::from_millis(2)), trigger) }).await.unwrap();
            assert!(if shutdown_now { matches!(result, Preparation::Shutdown) } else { matches!(result, Preparation::Continue) });
            let pid = fs::read_to_string(env.root.join("pid")).unwrap();
            assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
            assert!(!temp.path().join("brain/provisioned").exists());
            assert!(attempted.contains("1.0.0"));
            if !shutdown_now {
                fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
                let mut sealed = spawn_with_nova(&env, &mut false, &temp.path().join("nova")).unwrap();
                assert!(sealed.wait().await.unwrap().success());
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn daemon_uses_sandbox_mounts() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let bwrap = temp.path().join("bwrap");
        fs::write(&bwrap, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/bwrap-args\"\nexit 0\n").unwrap();
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        let env = BrainEnv::new(temp.path()).with_bwrap(bwrap);
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let nova = temp.path().join("nova"); fs::write(&nova, "").unwrap();
        let ipc = temp.path().join("brain/ipc"); fs::create_dir_all(&ipc).unwrap();
        let prompt = temp.path().join("brain/system.md"); fs::write(&prompt, "prompt").unwrap();
        let mut child = spawn_with_nova(&env, &mut false, &nova).unwrap();
        assert!(child.wait().await.unwrap().success());
        let record = fs::read_to_string(env.root.join("bwrap-args")).unwrap();
        let args: Vec<_> = record.lines().collect();
        assert!(args.contains(&"--new-session"));
        let root = env.root.canonicalize().unwrap();
        assert!(args.windows(3).any(|x| x == ["--ro-bind", root.to_str().unwrap(), env.root.to_str().unwrap()]));
        let skills = temp.path().join("brain/skills");
        for path in [&nova, &prompt, &ipc, &skills] {
            let canonical = path.canonicalize().unwrap();
            assert!(args.windows(3).any(|x| x == ["--ro-bind", canonical.to_str().unwrap(), path.to_str().unwrap()]));
        }
        assert_eq!(args.iter().filter(|&&arg| arg == "--ro-bind").count(), 20 + ["/bin", "/lib", "/lib64", "/sbin"].iter().filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink())).count());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_bwrap_never_launches() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path()).with_bwrap(temp.path().join("missing"));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/launched\"\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let error = spawn_with_nova(&env, &mut false, &temp.path().join("nova")).unwrap_err();
        assert_eq!(error.to_string(), "bubblewrap is not installed at /usr/bin/bwrap");
        assert!(!env.root.join("launched").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_refuses_symlinked_work_without_chmod_target() {
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        let temp = tempfile::tempdir().unwrap(); let env = BrainEnv::new(temp.path());
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let outside = temp.path().join("outside"); fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, env.root.join("work")).unwrap();
        let error = spawn_with_nova(&env, &mut false, &temp.path().join("missing-nova")).unwrap_err();
        assert_eq!(error.to_string(), "brain work directory is unsafe or unavailable");
        assert_eq!(fs::metadata(outside).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_refreshes_managed_configuration_and_preserves_other_servers() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(temp.path().join("brain/setup.complete"), "5.3.0").unwrap();
        let runtime = env.root.join(".gentle-shell/runtime/engram-test");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("engram"), "").unwrap();
        let nova = temp.path().join("nova");
        fs::write(&nova, "").unwrap();
        let agent = env.root.join(".gentle-shell/agent");
        fs::create_dir_all(&agent).unwrap();
        let mcp = agent.join("mcp.json");
        fs::write(&mcp, r#"{"mcpServers":{"nova":{"command":"old","args":["--allow-sessions"]},"other":{"command":"keep"}},"extra":true}"#).unwrap();
        let prompt = temp.path().join("brain/system.md");
        fs::write(&prompt, "stale").unwrap();
        let mut logged = false;
        let mut child = spawn_with_nova_token(&env, &mut logged, &nova, Some("fixed-test-token")).unwrap();
        assert!(child.wait().await.unwrap().success());
        let config: serde_json::Value = serde_json::from_slice(&fs::read(&mcp).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["nova"]["env"]["NOVA_BRAIN_TOKEN"], "fixed-test-token");
        assert_eq!(fs::metadata(&mcp).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(config["mcpServers"]["nova"]["args"], serde_json::json!(["--state-dir", temp.path().join("brain/ipc"), "mcp", "--allow-sessions", "--allow-desktop", "--allow-schedule", "--caller", "nova"]));
        assert_eq!(config["mcpServers"]["other"]["command"], "keep");
        assert_eq!(config["extra"], true);
        let system = fs::read_to_string(&prompt).unwrap();
        assert!(system.contains("screenshot before acting"));
        assert!(system.contains("5-field cron in Europe/Madrid"));
         assert!(system.contains("The user's time zone is Europe/Madrid: every time you say or show is in it."));
        assert!(system.contains("describe_es"));
        assert!(system.contains("node_list"));
        let mut child = spawn_with_nova_token(&env, &mut logged, &nova, Some("fixed-test-token")).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(&mcp).unwrap()).unwrap(), config);
        assert_eq!(fs::read_to_string(prompt).unwrap(), system);
    }

    #[tokio::test]
    async fn startup_reapply_waits_for_model_lock() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path());
        crate::services::settings::set_brain(temp.path(), "p/selected", "high").unwrap();
        let (client_io, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client_io); let client = BrainClient::new(r, w);
        let (r, mut w) = tokio::io::split(fake); let mut lines = BufReader::new(r).lines();
        let first = tokio::spawn({ let client = client.clone(); async move { client.apply_model("p", "other", "low").await } });
        let held: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let init = tokio::spawn({ let client = client.clone(); async move { initialize(&client, &env, &watch::channel(None).0).await } });
        let query: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let reply = |cmd: &serde_json::Value, data: serde_json::Value| format!("{}\n", serde_json::json!({"type":"response","id":cmd["id"],"success":true,"data":data}));
        let state = serde_json::json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"model":{"provider":"p","id":"base"},"thinkingLevel":"low"});
        w.write_all(reply(&query, state.clone()).as_bytes()).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(150), lines.next_line()).await.is_err(), "startup must wait for the model lock");
        w.write_all(reply(&held, state.clone()).as_bytes()).await.unwrap();
        for (kind, data) in [("set_model", serde_json::json!({})), ("set_thinking_level", serde_json::json!({})), ("get_state", state.clone()), ("set_model", serde_json::json!({})), ("set_thinking_level", serde_json::json!({}))] {
            let command: serde_json::Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(command["type"], kind);
            w.write_all(reply(&command, data).as_bytes()).await.unwrap();
        }
        first.await.unwrap().unwrap(); init.await.unwrap().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn broken_mcp_is_repaired_and_launches() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap(); let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = env.root.join(".gentle-shell/runtime/engram-test");
        fs::create_dir_all(&runtime).unwrap(); fs::write(runtime.join("engram"), "").unwrap();
        let nova = temp.path().join("nova"); fs::write(&nova, "").unwrap();
        let path = env.root.join(".gentle-shell/agent/mcp.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap(); fs::write(&path, "broken").unwrap();
        let mut child = spawn_with_nova(&env, &mut false, &nova).unwrap();
        assert!(child.wait().await.unwrap().success());
        let config: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(config["mcpServers"]["nova"].is_object());
    }

    #[cfg(unix)]
    async fn launch_with_active_engram(active: &str) {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/launched\"\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        super::super::config::mcp_tests::install_engram_fixture(
            &env, Some(active), &["3.7.2", "3.9.0"],
        );
        let nova = temp.path().join("nova");
        fs::write(&nova, "").unwrap();
        let mut child = spawn_with_nova(&env, &mut false, &nova).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert!(env.root.join("launched").is_file());
        let path = env.root.join(".gentle-shell/agent/mcp.json");
        let config: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let expected = env.root.join(format!(".gentle-shell/runtime/engram-{active}/engram"));
        assert_eq!(config["mcpServers"]["engram"]["command"], expected.to_str().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_engram_upgrade_launches_active_runtime() {
        launch_with_active_engram("3.9.0").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_engram_rollback_launches_active_runtime() {
        launch_with_active_engram("3.7.2").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconciliation_failure_with_probe_placeholder_launches_without_tools() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/launched\"\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        super::super::sandbox::prepare_daemon(&env).unwrap();
        let path = env.root.join(".gentle-shell/agent/mcp.json");
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        fs::write(&path, " \n{}\t").unwrap();
        let mut child = spawn_with_nova(&env, &mut false, &temp.path().join("missing-nova")).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert!(env.root.join("launched").exists());
        assert_eq!(fs::read(&path).unwrap(), b" \n{}\t");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconciliation_failure_with_existing_mcp_refuses_even_if_clean() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap(); let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap(); fs::write(env.launcher(), "#!/bin/sh\ntouch \"$HOME/launched\"\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = env.root.join(".gentle-shell/runtime/engram-test"); fs::create_dir_all(&runtime).unwrap(); fs::write(runtime.join("engram"), "").unwrap();
        let path = env.root.join(".gentle-shell/agent/mcp.json"); fs::create_dir_all(path.parent().unwrap()).unwrap();
        let config = r#"{"mcpServers":{"legacy":{"command":"old","env":{"TOKEN":"private-test-canary"}}}}"#;
        fs::write(&path, config).unwrap();
        let error = spawn_with_nova(&env, &mut false, &temp.path().join("missing-nova")).unwrap_err();
        assert_eq!(error.to_string(), "brain configuration is out of date");
        assert!(!env.root.join("launched").exists());
        assert_eq!(fs::read_to_string(path).unwrap(), config);
        if std::env::var_os("NOVA_RECONCILIATION_TEST_CHILD").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "brain::supervisor::tests::reconciliation_failure_with_existing_mcp_refuses_even_if_clean", "--nocapture"]).env("NOVA_RECONCILIATION_TEST_CHILD", "1").output().unwrap();
            assert!(output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("brain configuration reconciliation failed: mcp.json: nova executable unavailable"));
            assert!(!stderr.contains("private-test-canary"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconciliation_failure_with_existing_mcp_refuses_launch() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap(); let env = BrainEnv::new(temp.path());
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap(); fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let path = env.root.join(".gentle-shell/agent/mcp.json"); fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"mcpServers":{"legacy":{"type":"http","headers":{"Authorization":"secret"}}}}"#).unwrap();
        assert!(spawn_with_nova(&env, &mut false, &temp.path().join("nova")).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_still_runs_when_configuration_is_unavailable() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = fake_bwrap(BrainEnv::new(temp.path()));
        fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        fs::write(env.launcher(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(env.launcher(), fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = spawn_with_nova(&env, &mut false, &temp.path().join("nova")).unwrap();
        assert!(child.wait().await.unwrap().success());
    }

    #[test]
    fn rpc_arguments_fall_back_when_settings_are_invalid_or_unreadable() {
        for unreadable in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("settings.json");
            if unreadable { std::fs::create_dir(&path).unwrap(); }
            else { std::fs::write(&path, "invalid json").unwrap(); }
            let env = rpc_test_env(temp.path());
            let cmd = rpc_command(&env, &env.root.join("sessions"), &mut false, &temp.path().join("nova")).unwrap();
            let args: Vec<_> = cmd.get_args().collect();
            assert!(!args.contains(&std::ffi::OsStr::new("--model")));
            assert!(!args.contains(&std::ffi::OsStr::new("--thinking")));
            assert!(args.contains(&std::ffi::OsStr::new("--continue")));
        }
    }

    #[test]
    fn rpc_arguments_do_not_include_persisted_brain_model() {
        let temp = tempfile::tempdir().unwrap();
        let env = rpc_test_env(temp.path());
        crate::services::settings::set_brain(temp.path(), "provider/model", "high").unwrap();
        let cmd = rpc_command(&env, &env.root.join("sessions"), &mut false, &temp.path().join("nova")).unwrap();
        let args: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(!args.iter().any(|arg| arg == "--model" || arg == "--thinking"), "{args:?}");
    }

    #[test]
    fn rpc_arguments_use_full_shell_and_prompt_is_optional() {
        let temp = tempfile::tempdir().unwrap();
        let env = rpc_test_env(temp.path());
        let sessions = env.root.join("sessions");
        let mut logged = false;
        let cmd = rpc_command(&env, &sessions, &mut logged, &temp.path().join("nova")).unwrap();
        let args: Vec<_> = cmd.get_args().skip_while(|s| *s != "--").skip(2).map(|s| s.to_os_string()).collect();
        assert_eq!(
            args,
            [
                "--mode".into(),
                "rpc".into(),
                "--session-dir".into(),
                sessions.into_os_string(),
                "--continue".into(),
                "--no-skills".into(), "--skill".into(), temp.path().join("brain/skills").into_os_string(),
                "--no-prompt-templates".into(), "--no-context-files".into(), "--no-approve".into()
            ]
        );
        assert!(logged);
        let prompt = temp.path().join("brain/system.md");
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&prompt, "instructions").unwrap();
        let cmd = rpc_command(&env, &env.root.join("sessions"), &mut logged, &temp.path().join("nova")).unwrap();
        let args: Vec<_> = cmd.get_args().skip_while(|s| *s != "--").skip(2).collect();
        assert_eq!(
            args,
            [
                std::ffi::OsStr::new("--mode"),
                std::ffi::OsStr::new("rpc"),
                std::ffi::OsStr::new("--session-dir"),
                env.root.join("sessions").as_os_str(),
                std::ffi::OsStr::new("--continue"),
                std::ffi::OsStr::new("--no-skills"),
                std::ffi::OsStr::new("--skill"),
                temp.path().join("brain/skills").as_os_str(),
                std::ffi::OsStr::new("--no-prompt-templates"),
                std::ffi::OsStr::new("--no-context-files"),
                std::ffi::OsStr::new("--no-approve"),
                std::ffi::OsStr::new("--append-system-prompt"),
                prompt.as_os_str(),
            ]
        );
    }
}
