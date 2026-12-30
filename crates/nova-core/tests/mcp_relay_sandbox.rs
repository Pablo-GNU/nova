#![cfg(target_os = "linux")]

use nova_core::{secret_store::SecretStore,storage::{McpInput, McpStore, Store}};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn binary() -> PathBuf {
    std::env::var_os("NOVA_TEST_CORE_BIN").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_nova-core")))
}

fn command(home: &Path) -> Command {
    let mut command = Command::new(binary());
    command.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state-home"))
        .env("XDG_CACHE_HOME", home.join("cache"));
    command
}

fn server(id: &str, script: &str, marker: &str, secret: &str) -> McpInput {
    McpInput {
        id: id.into(), name: id.into(), kind: "local".into(), description: "relay test".into(),
        enabled: true, command: Some("/bin/sh".into()),
        args: vec!["-c".into(), script.into(), marker.into()], url: None,
        env: BTreeMap::from([("TOKEN".into(), Some(secret.into()))]), headers: BTreeMap::new(),
        network: false, binds: vec![], created_at: 1, updated_at: 1,
    }
}

type Capture = Arc<Mutex<Vec<u8>>>;
struct Core {
    child: Child,
    output: Capture,
    readers: Vec<thread::JoinHandle<()>>,
    socket: PathBuf,
}
impl Core {
    fn start(home: &Path, state: &Path) -> Self {
        let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let mut child = command(home).args(["serve", "--state-dir"]).arg(state)
            .args(["--listen", &address.to_string()]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let mut readers = Vec::new();
        for mut pipe in [Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>, Box::new(child.stderr.take().unwrap())] {
            let output = output.clone();
            readers.push(thread::spawn(move || { let mut buf = [0; 4096]; while let Ok(n) = pipe.read(&mut buf) { if n == 0 { break; } output.lock().unwrap().extend_from_slice(&buf[..n]); } }));
        }
        let socket = state.join("brain/ipc/operator.sock");
        let mut core = Self { child, output, readers, socket };
        let deadline = Instant::now() + Duration::from_secs(15);
        while !core.socket.exists() {
            assert!(core.child.try_wait().unwrap().is_none(), "core exited: {}", String::from_utf8_lossy(&core.output.lock().unwrap()));
            assert!(Instant::now() < deadline, "core failed to start: {}", String::from_utf8_lossy(&core.output.lock().unwrap()));
            thread::sleep(Duration::from_millis(20));
        }
        core
    }
    fn stop(&mut self, signal: rustix::process::Signal) {
        if self.child.try_wait().unwrap().is_none() {
            let pid = rustix::process::Pid::from_raw(self.child.id() as i32).unwrap();
            rustix::process::kill_process(pid, signal).unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            while self.child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < until, "core did not stop");
                thread::sleep(Duration::from_millis(20));
            }
        }
        for reader in self.readers.drain(..) { reader.join().unwrap(); }
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in self.readers.drain(..) { let _ = reader.join(); }
    }
}

fn request(socket: &Path, id: &str) -> (UnixStream, String, serde_json::Value) {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
    writeln!(stream, "{}", serde_json::json!({"id":1,"op":"mcp.run","server":id})).unwrap();
    // Read exactly one byte at a time: raw output after the line belongs to the caller.
    let mut line = Vec::new();
    loop { let mut b = [0]; stream.read_exact(&mut b).unwrap(); line.push(b[0]); if b[0] == b'\n' { break; } }
    let text = String::from_utf8(line).unwrap();
    let value = serde_json::from_str(&text).unwrap();
    (stream, text, value)
}

fn proc_cmdlines() -> Vec<Vec<u8>> {
    std::fs::read_dir("/proc").unwrap().filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok()).collect()
}
fn contains(bytes: &[u8], needle: &[u8]) -> bool { bytes.windows(needle.len()).any(|part| part == needle) }
fn wait_marker(marker: &str, present: bool, timeout: Duration) {
    let until = Instant::now() + timeout;
    loop {
        let found = proc_cmdlines().iter().any(|args| contains(args, marker.as_bytes()));
        if found == present { return; }
        assert!(Instant::now() < until, "marker {marker}: expected present={present}");
        thread::sleep(Duration::from_millis(25));
    }
}
fn no_secret(core: &Core, secret: &str) {
    for args in proc_cmdlines() { assert!(!contains(&args, secret.as_bytes()), "secret in process arguments"); }
    assert!(!contains(&core.output.lock().unwrap(), secret.as_bytes()), "secret in core output");
}
fn ready(stream: &mut UnixStream, expected: &[u8]) {
    let mut bytes = vec![0; expected.len()]; stream.read_exact(&mut bytes).unwrap(); assert_eq!(bytes, expected);
}

#[test]
fn real_core_mcp_relay_sandbox() {
    let temp = tempfile::tempdir().unwrap(); let home = temp.path(); let state = home.join("core");
    let output = command(home).args(["init", "--state-dir"]).arg(&state).args(["--name", "localhost"]).output().unwrap();
    assert!(output.status.success(), "init failed: {}", String::from_utf8_lossy(&output.stderr));
    let mut random = [0u8; 16]; getrandom::fill(&mut random).unwrap();
    let nonce: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let secret = format!("relay-secret-{nonce}"); let marker = format!("relay-marker-{nonce}");
    let db = Store::open(state.join("core.db")).unwrap(); let store = McpStore::new(&db, &state);
    SecretStore::new(&db,&state).create("TOKEN",&secret,vec![],"test",1).unwrap();
    store.create(&server("echo", "printf '%s\\n' \"$TOKEN\"; exec cat", "echo", "${secret:TOKEN}")).unwrap();
    store.create(&server("stderr", "printf '%s' \"$TOKEN\" >&2; printf ready; exec cat", "stderr", &secret)).unwrap();
    store.create(&server("marker", "printf ready; while :; do sleep 60; done", &marker, &secret)).unwrap();
    drop(db);
    let mut core = Core::start(home, &state);
    let (_, _, missing) = request(&core.socket, "unknown"); assert_eq!(missing["error"]["code"], "invalid");
    if !Path::new("/usr/bin/bwrap").is_file() {
        let (_, _, reply) = request(&core.socket, "echo"); assert_eq!(reply["error"]["message"], "bwrap no está instalado");
        eprintln!("skipping sandbox relay cases: /usr/bin/bwrap unavailable");
        return;
    }
    let (mut stream, ok, reply) = request(&core.socket, "echo"); assert_eq!(reply["ok"], true); assert!(!ok.contains(&secret));
    ready(&mut stream, format!("{}\n", "*".repeat(secret.len())).as_bytes()); no_secret(&core, &secret);
    { let db=Store::open(state.join("core.db")).unwrap(); assert!(SecretStore::new(&db,&state).get("TOKEN").unwrap().last_used_at.is_some()); }
    let mut ping = serde_json::json!({"jsonrpc":"2.0","id":7,"method":"ping","params":{"data":""}});
    let overhead = serde_json::to_vec(&ping).unwrap().len() + 1;
    ping["params"]["data"] = "x".repeat(300 * 1024 - overhead).into();
    let mut line = serde_json::to_vec(&ping).unwrap(); line.push(b'\n');
    assert_eq!(line.len(), 300 * 1024);
    let mut writer = stream.try_clone().unwrap();
    let send = thread::spawn(move || { writer.write_all(b"\xffraw bytes\n").unwrap(); writer.write_all(&line).unwrap(); });
    let mut echoed = Vec::new(); BufReader::new(&mut stream).read_until(b'\n', &mut echoed).unwrap();
    send.join().unwrap(); assert_eq!(serde_json::from_slice::<serde_json::Value>(&echoed).unwrap(), ping);
    drop(stream);

    let (mut stream, _, reply) = request(&state.join("operator.sock"), "echo"); assert_eq!(reply["ok"], true);
    ready(&mut stream, format!("{}\n", "*".repeat(secret.len())).as_bytes());
    // The relay forwards whole lines, as MCP over stdio does.
    let mut payload: Vec<u8> = (0..300 * 1024).map(|i| (i % 256) as u8).collect();
    *payload.last_mut().unwrap() = b'\n';
    let mut writer = stream.try_clone().unwrap(); let data = payload.clone();
    let send = thread::spawn(move || writer.write_all(&data).unwrap());
    let mut echoed = vec![0; payload.len()]; stream.read_exact(&mut echoed).unwrap(); send.join().unwrap(); assert_eq!(echoed, payload);
    let (mut stderr, ok, reply) = request(&core.socket, "stderr"); assert_eq!(reply["ok"], true); assert!(!ok.contains(&secret)); ready(&mut stderr, b"ready"); no_secret(&core, &secret);
    drop(stderr); drop(stream);

    let (mut marked, _, reply) = request(&core.socket, "marker"); assert_eq!(reply["ok"], true); ready(&mut marked, b"ready");
    wait_marker(&marker, true, Duration::from_secs(8)); drop(marked); wait_marker(&marker, false, Duration::from_secs(8));

    let mut clients = Vec::new();
    for _ in 0..32 {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let (mut s, _, r) = request(&core.socket, "echo");
            if r["ok"] == true { ready(&mut s, format!("{}\n", "*".repeat(secret.len())).as_bytes()); clients.push(s); break; }
            assert_eq!(r["error"]["code"], "busy"); assert!(Instant::now() < until); thread::sleep(Duration::from_millis(50));
        }
    }
    let (_, _, busy) = request(&core.socket, "echo"); assert_eq!(busy["error"]["code"], "busy");
    drop(clients.pop()); let until = Instant::now() + Duration::from_secs(8);
    loop { let (mut s, _, r) = request(&core.socket, "echo"); if r["ok"] == true { ready(&mut s, format!("{}\n", "*".repeat(secret.len())).as_bytes()); break; } assert_eq!(r["error"]["code"], "busy"); assert!(Instant::now() < until); thread::sleep(Duration::from_millis(50)); }
    drop(clients); no_secret(&core, &secret);
    for signal in [rustix::process::Signal::TERM, rustix::process::Signal::KILL] {
        let until = Instant::now() + Duration::from_secs(8);
        let marked = loop {
            let (mut stream, _, reply) = request(&core.socket, "marker");
            if reply["ok"] == true { ready(&mut stream, b"ready"); break stream; }
            assert_eq!(reply["error"]["code"], "busy"); assert!(Instant::now() < until); thread::sleep(Duration::from_millis(50));
        };
        wait_marker(&marker, true, Duration::from_secs(8)); core.stop(signal); let _ = marked.shutdown(std::net::Shutdown::Both); drop(marked); wait_marker(&marker, false, Duration::from_secs(8)); no_secret(&core, &secret);
        if signal == rustix::process::Signal::TERM { core = Core::start(home, &state); }
    }
}
