#![cfg(unix)]
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Command;

fn run(args: &[&str], replies: Vec<Value>) -> (std::process::Output, Vec<Value>) {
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
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(dir.path()).args(args).output().unwrap();
    (output, server.join().unwrap())
}

fn reply() -> Value {
    json!({"ok":true,"quiet":{"revision":3,"tz":"Europe/Madrid",
        "schedules":[{"id":"s1","name":"Noche","days":[1,3,5],"start":"00:00",
            "end":"07:30","targets":["terminals"],"enabled":true}],
        "manual":[],"devices":[{"id":"t1","name":"Mesa","kind":"terminal",
            "active":true,"source":"schedule","schedule":"s1","until":"2026-12-26T07:30:00+01:00"}]}})
}

#[test]
fn quiet_cli_requests_and_output() {
    for args in [vec!["quiet"], vec!["quiet", "status"]] {
        let (out, requests) = run(&args, vec![reply()]);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(requests[0]["op"], "quiet.get");
        let text = String::from_utf8(out.stdout).unwrap();
        for word in ["mesa", "silencio", "horario", "07:30", "noche"] {
            assert!(text.to_lowercase().contains(word), "{text}");
        }
    }
    for (args, targets, on) in [
        (vec!["quiet", "on"], json!(["all"]), true),
        (vec!["quiet", "off", "phones", "pc"], json!(["phones", "pc"]), false),
    ] {
        let (out, requests) = run(&args, vec![reply()]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(requests[0], json!({"id":1,"actor":"operator","op":"quiet.set",
            "targets":targets,"on":on}));
    }
    let (out, requests) = run(&["quiet", "schedule", "add", "--name", "Noche", "--days",
        "lun,mié,5", "--from", "00:00", "--to", "07:30", "--devices", "terminals,phones"],
        vec![reply()]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(requests[0]["schedule"], json!({"id":"","name":"Noche","days":[1,3,5],
        "start":"00:00","end":"07:30","targets":["terminals","phones"],"enabled":true}));
    let (out, requests) = run(&["quiet", "schedule", "edit", "s1", "--name", "Otro"],
        vec![reply(), reply()]);
    assert_eq!(out.status.code(), Some(0));
    let mut expected = reply()["quiet"]["schedules"][0].clone();
    expected["name"] = json!("Otro");
    assert_eq!(requests[0]["op"], "quiet.get");
    assert_eq!(requests[1]["schedule"], expected);
    for (action, enabled) in [("enable", true), ("disable", false)] {
        let (out, requests) = run(&["quiet", "schedule", action, "s1"], vec![reply(), reply()]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(requests[1]["schedule"]["enabled"], enabled);
    }
    let (out, requests) = run(&["quiet", "schedule", "remove", "s1"], vec![reply()]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(requests[0]["op"], "quiet.schedule_remove");
    assert_eq!(requests[0]["id"], 1);
    assert_eq!(requests[0]["schedule_id"], "s1");
}

#[test]
fn quiet_days_errors_and_help() {
    let (out, requests) = run(&["quiet", "schedule", "add", "--name", "x", "--days", "lun,no",
        "--from", "00:00", "--to", "07:30"], vec![]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(requests.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no"));
    let (out, _) = run(&["quiet", "--help"], vec![]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for word in ["status", "on", "off", "schedule", "--json"] { assert!(text.contains(word)); }
}
