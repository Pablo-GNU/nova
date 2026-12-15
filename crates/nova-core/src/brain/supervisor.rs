//! Lifecycle management for the private RPC brain.
use super::{client::BrainClient, retry_busy, BrainEnv};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::watch,
    time::Instant,
};

pub struct BrainSupervisor {
    clients: watch::Receiver<Option<BrainClient>>,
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

    pub fn start_with_backoff(
        env: BrainEnv,
        shutdown: watch::Receiver<bool>,
        initial: Duration,
        max: Duration,
        healthy: Duration,
    ) -> Self {
        let (tx, clients) = watch::channel(None);
        tokio::spawn(run(env, shutdown, tx, initial, max, healthy));
        Self { clients }
    }

    pub fn client(&self) -> Option<BrainClient> {
        self.clients.borrow().clone()
    }
    pub fn watch(&self) -> watch::Receiver<Option<BrainClient>> {
        self.clients.clone()
    }
}

async fn run(
    env: BrainEnv,
    mut shutdown: watch::Receiver<bool>,
    tx: watch::Sender<Option<BrainClient>>,
    initial: Duration,
    max: Duration,
    healthy: Duration,
) {
    if !env.launcher().exists() {
        eprintln!("brain not set up; run nova-core brain setup");
        let _ = shutdown.wait_for(|v| *v).await;
        return;
    }
    let mut backoff = initial;
    loop {
        if *shutdown.borrow() {
            break;
        }
        let started = Instant::now();
        match spawn(&env) {
            Ok(mut child) => {
                let stdin = child.stdin.take().expect("piped stdin");
                let stdout = child.stdout.take().expect("piped stdout");
                let stderr = child.stderr.take().expect("piped stderr");
                tokio::spawn(async move {
                    let mut lines = BufReader::new(stderr).lines();
                    let mut window = Instant::now();
                    let mut count = 0;
                    while let Ok(Some(line)) = lines.next_line().await {
                        if window.elapsed() >= Duration::from_secs(1) {
                            window = Instant::now();
                            count = 0;
                        }
                        if count < 10 {
                            eprintln!("brain: {line}");
                            count += 1;
                        }
                    }
                });
                let client = BrainClient::new(stdout, stdin);
                tx.send_replace(Some(client.clone()));
                let stopping = tokio::select! {
                    status = child.wait() => { eprintln!("brain exited: {status:?}"); false }
                    _ = shutdown.wait_for(|v| *v) => true,
                };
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
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {},
            _ = shutdown.wait_for(|v| *v) => break,
        }
        backoff = backoff.saturating_mul(2).min(max);
    }
}

fn spawn(env: &BrainEnv) -> std::io::Result<tokio::process::Child> {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let work = env.root.join("work");
    let sessions = env.root.join("sessions");
    for path in [&work, &sessions] {
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let mut command = env.command([
        "--mode",
        "rpc",
        "--session-dir",
        sessions
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 session path"))?,
        "--continue",
    ]);
    command
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    retry_busy(|| command.spawn())
}
