use nova_core::brain::{BrainEnv, sandbox::{command, Mode, Mounts}};
use std::{ffi::OsString, path::Path, process::Command};

fn bwrap_available() -> bool {
    if !Path::new("/usr/bin/bwrap").is_file() { eprintln!("skipped: /usr/bin/bwrap unavailable"); return false; }
    let (_dir, env) = setup();
    let output = command(&env, Mode::Daemon, Path::new("/bin/sh"), &["-c".into(), "true".into()], &env.root, &Mounts::default()).unwrap().output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Operation not permitted") || stderr.contains("No permissions to create new namespace") { eprintln!("skipped: bubblewrap namespaces unavailable: {stderr}"); return false; }
    assert!(output.status.success(), "bubblewrap probe: {stderr}");
    true
}

fn setup() -> (tempfile::TempDir, BrainEnv) {
    let dir = tempfile::tempdir().unwrap();
    let env = BrainEnv::new(dir.path());
    std::fs::create_dir_all(&env.root).unwrap();
    (dir, env)
}

fn shell(env: &BrainEnv, script: &str, args: &[OsString]) -> Command {
    let mut shell_args = vec![OsString::from("-c"), script.into(), "sandbox".into()];
    shell_args.extend_from_slice(args);
    command(env, Mode::Daemon, Path::new("/bin/sh"), &shell_args, &env.root, &Mounts::default()).unwrap()
}

#[test]
fn real_bubblewrap_isolation() {
    if !bwrap_available() { return; }
    let dir = tempfile::tempdir().unwrap();
    let env = BrainEnv::new(dir.path());
    std::fs::create_dir_all(env.root.join("work")).unwrap();
    let ipc = dir.path().join("brain/ipc");
    std::fs::create_dir_all(&ipc).unwrap();
    std::fs::write(ipc.join("proof"), "ipc").unwrap();
    for path in ["core.db", "secrets.key", "ca/key", "server/key", "operator.sock"] {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "private").unwrap();
    }
    let extra = dir.path().join("extra");
    std::fs::write(&extra, "readonly").unwrap();
    let script = r#"
for f in "$1/core.db" "$1/secrets.key" "$1/ca/key" "$1/server/key" "$1/operator.sock"; do
  [ ! -r "$f" ] || exit 11
  for d in /proc/[0-9]*/root /proc/[0-9]*/cwd; do [ ! -r "$d$f" ] || exit 12; done
done
[ ! -e /run ] && [ ! -e /var/run/docker.sock ] || exit 13
[ "$(cat "$2")" = readonly ] || exit 14
(echo changed > "$2") 2>/dev/null && exit 15
[ "$(cat "$3/proof")" = ipc ] || exit 16
echo written > "$HOME/work/proof" || exit 17
exit 7
"#;
    let args: Vec<OsString> = [OsString::from("-c"), script.into(), "sandbox".into(), dir.path().as_os_str().into(), extra.as_os_str().into(), ipc.as_os_str().into()].into();
    let mounts = Mounts { read_only: vec![extra], read_write: vec![ipc] };
    let output = command(&env, Mode::Daemon, Path::new("/bin/sh"), &args, &env.root, &mounts).unwrap().output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(7), "{stderr}");
    assert_eq!(std::fs::read_to_string(env.root.join("work/proof")).unwrap(), "written\n");
}

#[cfg(unix)]
#[test]
fn symlinked_state_runs_at_alias() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    if !bwrap_available() { return; }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("real");
    std::fs::create_dir(&state).unwrap();
    let alias = dir.path().join("alias");
    symlink(&state, &alias).unwrap();
    let env = BrainEnv::new(&alias);
    let work = env.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let program = env.root.join("script");
    std::fs::write(&program, "#!/bin/sh\n[ \"$HOME\" = \"$1\" ] && [ \"$PWD\" = \"$1/work\" ] && [ \"$0\" = \"$1/script\" ] && echo yes > \"$HOME/work/proof\"\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = command(&env, Mode::Daemon, &program, &[env.root.as_os_str().into()], &work, &Mounts::default()).unwrap().output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::fs::read_to_string(work.join("proof")).unwrap(), "yes\n");
}

#[test]
fn real_home_is_hidden() {
    if !bwrap_available() { return; }
    let (dir, env) = setup();
    let Some(home) = std::env::var_os("HOME") else { eprintln!("skipped: HOME not set"); return; };
    let home = std::path::PathBuf::from(home);
    let path = if dir.path().starts_with(&home) {
        let canary = dir.path().join("home-canary");
        std::fs::write(&canary, "private").unwrap();
        canary
    } else { home };
    let output = shell(&env, "[ ! -e \"$1\" ]", &[path.into_os_string()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn sandbox_runtime_environment() {
    if !bwrap_available() { return; }
    if std::env::var_os("NOVA_SANDBOX_WRAPPER").is_some() {
        let (_dir, env) = setup();
        let output = shell(&env, "env", &[]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.lines().any(|line| line.starts_with("NOVA_SANDBOX_CANARY=")));
        assert!(stdout.lines().any(|line| line == format!("HOME={}", env.root.display())));
        assert!(stdout.lines().any(|line| line == "PATH=/usr/bin:/bin"));
        assert!(stdout.lines().any(|line| line == "TZ=Europe/Madrid"));
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "sandbox_runtime_environment"]).env("NOVA_SANDBOX_WRAPPER", "1").env("NOVA_SANDBOX_CANARY", "private").output().unwrap();
    assert!(output.status.success(), "{} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

#[test]
fn stdin_eof_reaches_sandbox() {
    if !bwrap_available() { return; }
    let (_dir, env) = setup();
    let output = shell(&env, "cat", &[]).stdin(std::process::Stdio::null()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stdout.is_empty());
}

fn sleep_running(duration: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else { panic!("cannot inspect /proc"); };
    entries.flatten().any(|entry| {
        if !entry.file_name().to_string_lossy().bytes().all(|c| c.is_ascii_digit()) { return false; }
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else { return false; };
        let parts: Vec<_> = cmdline.split(|&byte| byte == 0).collect();
        parts.len() >= 2 && parts[0].ends_with(b"sleep") && parts[1] == duration.as_bytes()
    })
}

#[test]
fn killed_bubblewrap_cleans_setsid_child() {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    if !bwrap_available() { return; }
    let (_dir, env) = setup();
    let duration = format!("{}", 1_000_000 + (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() % 1_000_000_000));
    let mut child = shell(&env, "setsid sleep \"$1\" & wait", &[duration.clone().into()]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sleep_running(&duration) && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(20)); }
    let seen = sleep_running(&duration);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(seen, "setsid sleep was never observed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while sleep_running(&duration) && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(20)); }
    assert!(!sleep_running(&duration), "setsid sleep survived bubblewrap");
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_runs_isolated_and_connects_to_read_only_ipc() {
    use nova_core::brain::supervisor::{BrainStatus, BrainSupervisor};
    use std::{os::unix::fs::{symlink, PermissionsExt}, time::Duration};
    use tokio::{io::AsyncReadExt, net::UnixListener, sync::watch};
    if !bwrap_available() { return; }
    let (dir, env) = setup();
    let ipc = dir.path().join("brain/ipc");
    std::fs::create_dir_all(&ipc).unwrap();
    std::fs::write(dir.path().join("secrets.key"), "private").unwrap();
    let socket = ipc.join("operator.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let python = Path::new("/usr/bin/python3").is_file();
    if !python { eprintln!("skipped: python3 missing; socket connection check only"); }
    let launcher = env.launcher();
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let script = format!(r##"#!/bin/sh
[ ! -r '{}/secrets.key' ] || exit 21
(touch '{}/planted') 2>/dev/null && exit 22
(echo planted > "$HOME/planted") 2>/dev/null && exit 24
(echo planted > "$HOME/.gentle-shell/agent/skills/x") 2>/dev/null && exit 25
(echo planted > "$HOME/.gentle-shell/agent/settings.json") 2>/dev/null && exit 26
{}
printf 'isolated\n' > "$HOME/work/proof"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  printf '{{"id":%s,"type":"response","success":true,"data":{{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}}}\n' "$id"
done
"##, dir.path().display(), ipc.display(), if python { "python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(b\"hello\")' \"$HOME/../ipc/operator.sock\" || exit 23" } else { ":" });
    let target = launcher.with_file_name("fake-launcher");
    std::fs::write(&target, script).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("fake-launcher", &launcher).unwrap();
    let (stop, rx) = watch::channel(false);
    let supervisor = BrainSupervisor::start_with_backoff(env, rx, Duration::from_millis(50), Duration::from_millis(100), Duration::from_secs(300));
    let mut status = supervisor.watch_status();
    tokio::time::timeout(Duration::from_secs(10), status.wait_for(|s| *s == BrainStatus::Ready)).await.unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("brain/root/work/proof")).unwrap(), "isolated\n");
    assert!(!ipc.join("planted").exists());
    if python {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await.unwrap().unwrap();
        let mut bytes = [0; 5]; stream.read_exact(&mut bytes).await.unwrap(); assert_eq!(&bytes, b"hello");
    }
    let running = || std::fs::read_dir("/proc").unwrap().flatten().any(|entry| {
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else { return false; };
        cmdline.split(|&b| b == 0).any(|arg| arg == launcher.as_os_str().as_encoded_bytes())
    });
    assert!(running(), "launcher not observed before shutdown");
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(7), async { while running() { tokio::time::sleep(Duration::from_millis(20)).await; } }).await.expect("sandboxed launcher survived shutdown");
}

#[test]
fn parent_environment_is_cleared() {
    if std::env::var_os("NOVA_SANDBOX_WRAPPER").is_some() {
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        let cmd = command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()).unwrap();
        assert!(!cmd.get_envs().any(|(key, _)| key == "NOVA_SANDBOX_CANARY"));
        assert!(cmd.get_envs().any(|(key, value)| key == "TZ" && value == Some(std::ffi::OsStr::new("Europe/Madrid"))));
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "parent_environment_is_cleared"]).env("NOVA_SANDBOX_WRAPPER", "1").env("NOVA_SANDBOX_CANARY", "private").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
