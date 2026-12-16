#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::Command,
};

fn run(args: &[&str], responses: Vec<Value>) -> (std::process::Output, Vec<Value>) {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5))
                    }
                    Err(_) => return requests,
                }
            };
            let mut line = String::new();
            BufReader::new(&socket).read_line(&mut line).unwrap();
            requests.push(serde_json::from_str(&line).unwrap());
            writeln!(socket, "{response}").unwrap();
        }
        requests
    });
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir")
        .arg(tmp.path())
        .args(args)
        .output()
        .unwrap();
    (output, server.join().unwrap())
}
fn list(items: Value) -> Value {
    json!({"id":1,"ok":true,"items":items,"counts":{"needs_you":2,"failed":1,"finished":3,"notice":1,"attention":3}})
}
#[test]
fn list_rows_and_empty() {
    let items = json!([{"id":7,"node":"desk","session":"s1","kind":"needs_you","title":"Question","detail":"hello\nworld","created_at":0},{"id":8,"node":"lap","session":"s2","kind":"notice","title":"News","detail":"info","created_at":0}]);
    let (out, req) = run(&["attention"], vec![list(items)]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("ID\tNODE\tSESSION\tKIND\tAGE\tTITLE\n"));
    assert!(s.contains("7\tdesk\ts1\tneeds_you\t"));
    assert!(s.contains("Question\n  hello�world\n"));
    assert!(s.contains("News\n  info\n"));
    assert!(s.contains("2 need you · 1 failed · 3 finished · 1 notice\n"));
    assert_eq!(
        req,
        vec![json!({"id":1,"op":"attention","action":"list","all":false})]
    );
    let (out, _) = run(&["attention", "list"], vec![list(json!([]))]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"nothing pending\n");
    assert!(out.stderr.is_empty());
}
#[test]
fn age_uses_milliseconds_and_created_at_fallback() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let items = json!([
        {"id":1,"node":"n","session":"s","kind":"failed","title":"ms","since":(now-120)*1000,"created_at":now},
        {"id":2,"node":"n","session":"s","kind":"failed","title":"zero","since":0,"created_at":now-120},
        {"id":3,"node":"n","session":"s","kind":"failed","title":"missing","created_at":now-120}
    ]);
    let (out, _) = run(&["attention"], vec![list(items)]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8(out.stdout).unwrap();
    for title in ["ms", "zero", "missing"] {
        assert!(stdout.contains(&format!("\t2m\t{title}\n")), "{stdout}");
    }
}
#[test]
fn json_all() {
    let response = list(json!([]));
    let (out, req) = run(
        &["attention", "list", "--all", "--json"],
        vec![response.clone()],
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        response
    );
    assert_eq!(
        req,
        vec![json!({"id":1,"op":"attention","action":"list","all":true})]
    );
}
#[test]
fn mutations_and_error() {
    for (args, request, expected) in [
        (
            vec!["attention", "resolve", "42", "--note", "done"],
            json!({"id":1,"op":"attention","action":"resolve","attention_id":42,"note":"done"}),
            "resolved 42\n",
        ),
        (
            vec!["attention", "dismiss", "43"],
            json!({"id":1,"op":"attention","action":"dismiss","attention_id":43}),
            "dismissed 43\n",
        ),
    ] {
        let (out, req) = run(&args, vec![json!({"id":1,"ok":true,"item":{}})]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, expected.as_bytes());
        assert!(out.stderr.is_empty());
        assert_eq!(req, vec![request]);
    }
    let (out, req) = run(
        &["attention", "dismiss", "99"],
        vec![json!({"id":1,"ok":false,"error":{"code":"not_found","message":"not found"}})],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"not_found: not found\n");
    assert_eq!(req[0]["attention_id"], 99);
}
#[test]
fn ask_hint() {
    for (response, expected) in [
        (
            json!({"id":1,"ok":true,"counts":{"attention":2}}),
            "⚑ 2 pendientes — nova attention\n",
        ),
        (json!({"id":1,"ok":true,"counts":{"attention":0}}), ""),
        (
            json!({"id":1,"ok":false,"error":{"code":"internal","message":"bad"}}),
            "",
        ),
    ] {
        let (out, req) = run(
            &["ask", "hello"],
            vec![
                json!({"id":1,"ok":true,"event":"answer","text":"answer","aborted":false}),
                response,
            ],
        );
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, b"answer\n");
        assert_eq!(out.stderr, expected.as_bytes());
        assert_eq!(
            req,
            vec![
                json!({"id":1,"op":"brain.ask","message":"hello"}),
                json!({"id":1,"op":"attention","action":"list","all":false})
            ]
        );
    }
}
