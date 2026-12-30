#![cfg(unix)]
use nova_core::brain::{supervisor::BrainSupervisor, BrainEnv};
use serde_json::json;
use std::{fs, io::Write, os::unix::fs::PermissionsExt, time::Duration};
use tokio::sync::watch;

#[path = "common/fake_bwrap.rs"]
mod fake_bwrap;

fn test_env(state: &std::path::Path) -> BrainEnv {
    fake_bwrap::install();
    BrainEnv::new(state)
}

fn launcher(env: &BrainEnv) {
    let path = env.launcher();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::set_permissions(&env.root, fs::Permissions::from_mode(0o700)).unwrap();
    let tmp = path.with_extension("tmp");
    let mut file = fs::File::create(&tmp).unwrap();
    file.write_all(r##"#!/bin/sh
printf 'spawn\n' >> "$HOME/count"
printf '%s\n' "$@" > "$HOME/args"
if [ -f "$HOME/gate" ]; then
  touch "$HOME/waiting"
  while [ ! -f "$HOME/release" ]; do sleep 0.01; done
fi
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$HOME/commands"
  case "$line" in
    *crash*) exit 7 ;;
    *get_state*) [ ! -f "$HOME/stall" ] || continue; id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); printf '{"id":%s,"type":"response","command":"get_state","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id" ;;
  esac
done
printf 'exit\n' >> "$HOME/exits"
"##.as_bytes()).unwrap();
    file.sync_all().unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o755))
        .unwrap();
    drop(file);
    fs::rename(tmp, path).unwrap();
}

const WORKING_BWRAP: &str = "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --chdir) cd \"$2\" || exit 1; shift 2 ;; --) shift; exec \"$@\" ;; *) shift ;; esac; done\nexit 1\n";

fn write_bwrap(path: &std::path::Path, script: &str) {
    let tmp = path.with_extension("new");
    fs::write(&tmp, script).unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(tmp, path).unwrap();
}

#[tokio::test]
async fn sandbox_failure_and_missing_recover_without_launching() {
    use nova_core::brain::supervisor::BrainStatus;
    for initially_missing in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let bwrap = dir.path().join("bwrap");
        if !initially_missing { write_bwrap(&bwrap, "#!/bin/sh\necho 'bwrap: No permissions to create new namespace' >&2\nexit 1\n"); }
        let env = test_env(dir.path()).with_bwrap(bwrap.clone());
        launcher(&env);
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_secs(2), Duration::from_secs(2), Duration::from_secs(300));
        let mut status = supervisor.watch_status();
        tokio::time::timeout(Duration::from_secs(1), status.wait_for(|s| *s == BrainStatus::SandboxFailed)).await.unwrap().unwrap();
        assert!(!root.join("count").exists());
        assert!(supervisor.client().is_none());
        write_bwrap(&bwrap, WORKING_BWRAP);
        supervisor.restart();
        tokio::time::timeout(Duration::from_secs(3), status.wait_for(|s| *s == BrainStatus::Ready)).await.unwrap().unwrap();
        assert!(root.join("count").exists());
        shutdown.send(true).unwrap();
    }
}

#[tokio::test]
async fn shutdown_interrupts_hung_sandbox_check() {
    let dir = tempfile::tempdir().unwrap();
    let bwrap = dir.path().join("bwrap");
    write_bwrap(&bwrap, "#!/bin/sh\ntouch \"$HOME/check-started\"\nexec sleep 30\n");
    let env = test_env(dir.path()).with_bwrap(bwrap);
    launcher(&env);
    let root = env.root.clone();
    let (shutdown, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start(env, rx);
    let mut status = supervisor.watch_status();
    tokio::time::timeout(Duration::from_secs(2), async { while !root.join("check-started").exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async { while status.changed().await.is_ok() {} }).await.expect("shutdown waited for check");
    assert!(!root.join("count").exists());
}

async fn some(rx: &mut watch::Receiver<Option<nova_core::brain::client::BrainClient>>) {
    rx.wait_for(|v| v.is_some()).await.unwrap();
}

#[tokio::test]
async fn startup_reapplies_selection_before_ready() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"persona":"neutral","brain_model":"p/good","brain_thinking":"high"}"#).unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        std::fs::write(env.launcher(), r##"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/attempts"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$HOME/commands"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in *set_thinking_level*) touch "$HOME/waiting"; while [ ! -f "$HOME/release" ]; do sleep 0.01; done ;; esac
  printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id"
done
"##).unwrap();
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut clients = supervisor.watch();
        while !root.join("waiting").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(supervisor.client().is_none());
        let commands = fs::read_to_string(root.join("commands")).unwrap();
        let model = commands.lines().find(|line| line.contains("set_model")).unwrap();
        let model: serde_json::Value = serde_json::from_str(model).unwrap();
        assert_eq!(model["provider"], "p"); assert_eq!(model["modelId"], "good");
        let level = commands.lines().find(|line| line.contains("set_thinking_level")).unwrap();
        let level: serde_json::Value = serde_json::from_str(level).unwrap(); assert_eq!(level["level"], "high");
        fs::write(root.join("release"), "").unwrap();
        some(&mut clients).await;
        let attempts = std::fs::read_to_string(root.join("attempts")).unwrap();
        assert!(!attempts.contains("--model")); assert!(!attempts.contains("--thinking"));
        supervisor.restart();
        clients.wait_for(|value| value.is_none()).await.unwrap();
        some(&mut clients).await;
        let commands = fs::read_to_string(root.join("commands")).unwrap();
        assert_eq!(commands.lines().filter(|line| line.contains("set_model")).count(), 2);
        assert_eq!(commands.lines().filter(|line| line.contains("set_thinking_level")).count(), 2);
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn prepares_once_per_version() {
    use std::os::unix::fs::symlink;
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        let current = env.root.join(".gentle-shell/current");
        symlink("versions/1.0.0", &current).unwrap();
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut clients = supervisor.watch();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(dir.path().join("brain/provisioned")).unwrap(), "1.0.0");
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 2);
        supervisor.restart();
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 3);
        fs::remove_file(&current).unwrap();
        symlink("versions/2.0.0", &current).unwrap();
        supervisor.restart();
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(dir.path().join("brain/provisioned")).unwrap(), "2.0.0");
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 5);
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn failed_preparation_retries_only_after_requested_restart() {
    use std::os::unix::fs::symlink;
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        symlink("versions/1.0.0", env.root.join(".gentle-shell/current")).unwrap();
        let original = fs::read_to_string(env.launcher()).unwrap();
        fs::write(env.launcher(), original.replacen("#!/bin/sh\n", "#!/bin/sh\ncase \" $* \" in *' --continue '*) ;; *) echo prepare >> \"$HOME/preparations\"; exit 1 ;; esac\n", 1)).unwrap();
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut clients = supervisor.watch();
        some(&mut clients).await;
        assert!(!dir.path().join("brain/provisioned").exists());
        assert_eq!(fs::read_to_string(root.join("preparations")).unwrap().lines().count(), 1);
        let _ = supervisor.client().unwrap().command(json!({"type":"crash"})).await;
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 2);
        assert_eq!(fs::read_to_string(root.join("preparations")).unwrap().lines().count(), 1);
        supervisor.restart();
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 3);
        assert_eq!(fs::read_to_string(root.join("preparations")).unwrap().lines().count(), 2);
        assert!(!dir.path().join("brain/provisioned").exists());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn missing_or_odd_current_skips_preparation() {
    use std::os::unix::fs::symlink;
    for target in [None, Some("../bad"), Some("versions/../../bad")] {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path()); launcher(&env);
        if let Some(target) = target { symlink(target, env.root.join(".gentle-shell/current")).unwrap(); }
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start(env, rx);
        tokio::time::timeout(Duration::from_secs(5), some(&mut supervisor.watch())).await.unwrap();
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 1);
        assert!(!dir.path().join("brain/provisioned").exists());
        shutdown.send(true).unwrap();
    }
}

#[tokio::test]
async fn provisioned_link_is_not_followed() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path()); launcher(&env);
    symlink("versions/1.0.0", env.root.join(".gentle-shell/current")).unwrap();
    let outside = dir.path().join("outside"); fs::write(&outside, "1.0.0").unwrap();
    let marker = dir.path().join("brain/provisioned"); symlink(&outside, &marker).unwrap();
    let root = env.root.clone();
    let (shutdown, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start(env, rx);
    tokio::time::timeout(Duration::from_secs(5), some(&mut supervisor.watch())).await.unwrap();
    assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 2);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "1.0.0");
    assert!(!fs::symlink_metadata(&marker).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(marker).unwrap(), "1.0.0");
    shutdown.send(true).unwrap();
}

#[tokio::test]
async fn startup_without_selection_sends_no_model_commands() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    launcher(&env);
    let root = env.root.clone();
    let (shutdown, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
    let mut clients = supervisor.watch();
    tokio::time::timeout(Duration::from_secs(5), some(&mut clients)).await.unwrap();
    let commands = fs::read_to_string(root.join("commands")).unwrap();
    assert!(!commands.contains("set_model"));
    assert!(!commands.contains("set_thinking_level"));
    assert!(supervisor.fallback_handle().borrow().is_none());
    shutdown.send(true).unwrap();
}

#[tokio::test]
async fn repeated_start_failures_stay_failing_until_ready() {
    use nova_core::brain::supervisor::BrainStatus;
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        fs::write(env.launcher(), "#!/bin/sh\nexit 1\n").unwrap();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut status = supervisor.watch_status();
        status.wait_for(|s| *s == BrainStatus::Failing).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(*status.borrow(), BrainStatus::Failing);
        assert!(supervisor.client().is_none());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn repeated_early_exits_after_ready_report_failing() {
    use nova_core::brain::supervisor::BrainStatus;
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        fs::write(env.launcher(), r##"#!/bin/sh
printf 'attempt\n' >> "$HOME/attempts"
count=$(wc -l < "$HOME/attempts")
if [ "$count" -gt 3 ]; then
  while [ ! -f "$HOME/release" ]; do sleep 0.05; done
fi
IFS= read -r line
id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id"
exit 1
"##).unwrap();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut status = supervisor.watch_status();
        status.wait_for(|s| *s == BrainStatus::Failing).await.unwrap();
        assert!(supervisor.client().is_none());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn disappeared_launcher_changes_ready_to_not_setup() {
    use nova_core::brain::supervisor::BrainStatus;
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        let path = env.launcher();
        let moved = env.root.join("launcher-disabled");
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut status = supervisor.watch_status();
        status.wait_for(|s| *s == BrainStatus::Ready).await.unwrap();
        let client = supervisor.client().unwrap();
        fs::rename(&path, &moved).unwrap();
        let _ = client.command(json!({"type":"crash"})).await;
        status.wait_for(|s| *s == BrainStatus::NotSetUp).await.unwrap();
        assert!(supervisor.client().is_none());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(*status.borrow(), BrainStatus::NotSetUp);
        fs::write(moved.parent().unwrap().join("gate"), "").unwrap();
        fs::rename(&moved, &path).unwrap();
        status.wait_for(|s| *s == BrainStatus::Starting).await.unwrap();
        while !moved.parent().unwrap().join("waiting").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(supervisor.client().is_none());
        fs::write(moved.parent().unwrap().join("release"), "").unwrap();
        status.wait_for(|s| *s == BrainStatus::Ready).await.unwrap();
        assert!(supervisor.client().unwrap().command(json!({"type":"get_state"})).await.is_ok());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn not_setup_does_not_repeat_status_notifications() {
    use nova_core::brain::supervisor::BrainStatus;
    let dir = tempfile::tempdir().unwrap();
    let (shutdown, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start_with_backoff(test_env(dir.path()), rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
    let mut status = supervisor.watch_status();
    assert_eq!(*status.borrow_and_update(), BrainStatus::NotSetUp);
    assert!(tokio::time::timeout(Duration::from_millis(150), status.changed()).await.is_err(), "duplicate NotSetUp notification");
    shutdown.send(true).unwrap();
}

#[tokio::test]
async fn not_setup_stays_idle() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start(env, rx);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(supervisor.client().is_none());
        shutdown.send(true).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn missing_launcher_is_polled_quickly_even_with_long_backoff() {
    use nova_core::brain::supervisor::BrainStatus;
    let dir = tempfile::tempdir().unwrap();
    let env = test_env(dir.path());
    let (shutdown, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start_with_backoff(test_env(dir.path()), rx, Duration::from_secs(5), Duration::from_secs(60), Duration::from_secs(300));
    let mut status = supervisor.watch_status();
    tokio::time::sleep(Duration::from_millis(100)).await;
    launcher(&env);
    tokio::time::timeout(Duration::from_secs(3), status.wait_for(|s| *s == BrainStatus::Ready)).await.expect("launcher polling was delayed by restart backoff").unwrap();
    shutdown.send(true).unwrap();
}

#[tokio::test]
async fn initially_missing_launcher_recovers_after_installation() {
    use nova_core::brain::supervisor::BrainStatus;
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(test_env(dir.path()), rx, Duration::from_millis(20), Duration::from_millis(40), Duration::from_secs(300));
        let mut status = supervisor.watch_status();
        assert_eq!(*status.borrow(), BrainStatus::NotSetUp);
        launcher(&env);
        status.wait_for(|s| *s == BrainStatus::Ready).await.unwrap();
        assert!(supervisor.client().unwrap().command(json!({"type":"get_state"})).await.is_ok());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn shutdown_interrupts_unanswered_startup() {
    tokio::time::timeout(Duration::from_secs(3), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        fs::write(env.root.join("stall"), "").unwrap();
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start(env, rx);
        while !root.join("count").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(supervisor.client().is_none());
        shutdown.send(true).unwrap();
        while !root.join("exits").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(supervisor.client().is_none());
    }).await.unwrap();
}

#[tokio::test]
async fn requested_restart_replaces_client() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        let root = env.root.clone();
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(50), Duration::from_millis(100), Duration::from_secs(300));
        let mut clients = supervisor.watch();
        some(&mut clients).await;
        supervisor.restart();
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(fs::read_to_string(root.join("count")).unwrap().lines().count(), 2);
        assert!(supervisor.client().unwrap().command(json!({"type":"get_state"})).await.is_ok());
        shutdown.send(true).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn starts_restarts_and_shuts_down() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        launcher(&env);
        let root = dir.path().join("brain/root");
        let (shutdown, rx) = watch::channel(false);
        let supervisor = BrainSupervisor::start_with_backoff(
            env,
            rx,
            Duration::from_millis(200),
            Duration::from_millis(400),
            Duration::from_secs(300),
        );
        let mut clients = supervisor.watch();
        some(&mut clients).await;
        let client = supervisor.client().unwrap();
        assert_eq!(
            client.command(json!({"type":"get_state"})).await.unwrap(),
            json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})
        );
        let _ = client.command(json!({"type":"crash"})).await;
        clients.wait_for(|v| v.is_none()).await.unwrap();
        some(&mut clients).await;
        assert_eq!(
            supervisor
                .client()
                .unwrap()
                .command(json!({"type":"get_state"}))
                .await
                .unwrap(),
            json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})
        );
        assert!(
            fs::read_to_string(root.join("count"))
                .unwrap()
                .lines()
                .count()
                >= 2
        );
        let args = fs::read_to_string(root.join("args")).unwrap();
        assert!(args.contains("--session-dir\n"));
        assert!(args.contains("--continue\n"));
        shutdown.send(true).unwrap();
        clients.wait_for(|v| v.is_none()).await.unwrap();
        loop {
            if root.join("exits").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let count = fs::read_to_string(root.join("count")).unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(fs::read_to_string(root.join("count")).unwrap(), count);
    })
    .await
    .unwrap();
}
