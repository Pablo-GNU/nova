#![cfg(unix)]
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};

fn run(args: &[&str], input: &str, replies: Vec<Value>) -> (std::process::Output, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline { return requests; }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            requests.push(serde_json::from_str(&line).unwrap());
            writeln!(socket, "{reply}").unwrap();
        }
        requests
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(dir.path()).args(args)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    (output, server.join().unwrap())
}

fn check(out: &std::process::Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(out.status.code(), Some(code));
    assert_eq!(out.stdout, stdout.as_bytes());
    assert_eq!(out.stderr, stderr.as_bytes());
    assert!(!stdout.contains("secret-password"));
    assert!(!stderr.contains("secret-password"));
}

#[test]
fn status_forms() {
    for (configured, user, address, expected) in [
        (false, json!(null), json!(null),
            "Web de administración: no escucha (sin contraseña).\n"),
        (false, json!(null), json!("192.168.50.5:8443"),
            "Web de administración: https://192.168.50.5:8443\nNo escucha: sin contraseña.\n"),
        (true, json!("ana"), json!(null),
            "Web de administración: no escucha (dirección no configurada).\nUsuario: ana\n"),
        (true, json!("ana"), json!("192.168.50.5:8443"),
            "Web de administración: https://192.168.50.5:8443\nNo escucha: el puerto está ocupado.\nUsuario: ana\n"),
    ] {
        let (out, requests) = run(&["web", "status"], "", vec![json!({"id":1,"ok":true,
            "configured":configured,"user":user,"listening":false,"address":address})]);
        check(&out, 0, expected, "");
        assert_eq!(requests[0]["op"], "web.status");
    }
}

#[test]
fn web_help_explains_activation() {
    for args in [vec!["web", "--help"], vec!["web", "status", "--help"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_nova")).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty());
        assert!(String::from_utf8(out.stdout).unwrap().contains("Para activarla: nova web password"));
    }
}

#[test]
fn status_listening_shows_address_and_fingerprint() {
    let (out, requests) = run(&["web", "status"], "", vec![json!({"id":1,"ok":true,
        "configured":true,"user":"ana","listening":true,"address":"192.168.50.5:8443",
        "fingerprint":"aabbccdd"})]);
    check(&out, 0, "Web de administración: https://192.168.50.5:8443\n\
        Huella del certificado: AA:BB:CC:DD\nUsuario: ana\n", "");
    assert_eq!(requests[0]["op"], "web.status");
}

#[test]
fn password_success_and_defaults() {
    for (user, expected) in [(json!("ana"), "ana"), (json!(null), "nova")] {
        let (out, requests) = run(&["web", "password"], "secret-password\nignored\n", vec![
            json!({"id":1,"ok":true,"configured":user.is_string(),"user":user}),
            json!({"id":1,"ok":true}),
        ]);
        check(&out, 0, "Contraseña guardada. Las sesiones abiertas se han cerrado.\n", "");
        assert_eq!(requests[0]["op"], "web.status");
        assert_eq!(requests[1]["op"], "web.password");
        assert_eq!(requests[1]["user"], expected);
        assert_eq!(requests[1]["password"], "secret-password");
    }
    let (out, requests) = run(&["web", "password", "--user", "bob"], "secret-password\n",
        vec![json!({"id":1,"ok":true})]);
    check(&out, 0, "Contraseña guardada. Las sesiones abiertas se han cerrado.\n", "");
    assert_eq!(requests[0]["user"], "bob");
}

#[test]
fn password_error_and_empty() {
    let (out, _) = run(&["web", "password", "--user", "ana"], "secret-password\n", vec![
        json!({"id":1,"ok":false,"error":{"code":"invalid","message":"error del core"}}),
    ]);
    check(&out, 1, "", "invalid: error del core\n");
    let (out, requests) = run(&["web", "password", "--user", "ana"], "", vec![]);
    check(&out, 1, "", "La contraseña no puede estar vacía.\n");
    assert!(requests.is_empty());
}
