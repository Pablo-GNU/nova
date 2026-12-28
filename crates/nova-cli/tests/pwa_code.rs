#![cfg(unix)]
use std::{io::{BufRead, BufReader, Write}, os::unix::net::UnixListener, process::Command};

fn run(response: &str) -> std::process::Output {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let response = response.to_owned();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline, "CLI did not connect");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("accept: {error}"),
            }
        };
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["op"], "pwa.code");
        writeln!(stream, "{response}").unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(tmp.path()).args(["pwa", "code"]).output().unwrap();
    server.join().unwrap();
    output
}

#[test]
fn code_output_and_error() {
    let output = run(concat!(r#"{"id":1,"ok":true,"code":"ABCDE-FGHJK","expires_in":600,"#,
        r#""origin":"https://nova.example:443"}"#));
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, concat!("Código: ABCDE-FGHJK\n", "Vale 10 minutos y un solo uso.\n",
        "Escríbelo en Nova, en el iPhone: https://nova.example:443\n").as_bytes());
    assert!(output.stderr.is_empty());
    let output = run(concat!(r#"{"id":1,"ok":false,"error":{"code":"unavailable","#,
        r#""message":"La PWA no está activada en este Nova."}}"#));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, "La PWA no está activada en este Nova.\n".as_bytes());
}

#[tokio::test(flavor = "multi_thread")]
async fn real_core_code() {
    use nova_core::daemon::{init, pwa::PwaConfig, serve::{self, AnnouncementConfig, Config}};
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("core");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap().as_secs() as i64;
    init::init(&state, &["127.0.0.1".into()], now).unwrap();
    let listen = "127.0.0.1:0".parse().unwrap();
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pwa_address = reserved.local_addr().unwrap();
    drop(reserved);
    let pwa = PwaConfig::for_tests(pwa_address, "nova.example.ts.net");
    let core = serve::start_with_pwa(Config { state_dir: state.clone(), listen }, vec![listen],
        None, AnnouncementConfig::default(), None, Ok(Some(pwa))).await.unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(&state).args(["pwa", "code"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    let code = lines[0].strip_prefix("Código: ").unwrap();
    assert_eq!(code.len(), 11);
    assert_eq!(code.as_bytes()[5], b'-');
    assert_eq!(lines[1], "Vale 10 minutos y un solo uso.");
    assert_eq!(lines[2], format!("Escríbelo en Nova, en el iPhone: https://nova.example.ts.net:{}",
        pwa_address.port()));
    core.shutdown().await;
}

#[test]
fn help_lists_pwa_code() {
    let output = Command::new(env!("CARGO_BIN_EXE_nova")).args(["pwa", "--help"]).output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout).unwrap().contains("code"));
}
