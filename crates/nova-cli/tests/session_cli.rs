#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
};

fn run(args: &[&str], result: Value, input: Option<&str>) -> (std::process::Output, Value) {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(v) => break v,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(_) => return Value::Null,
            }
        };
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        writeln!(socket, "{result}").unwrap();
        serde_json::from_str(&line).unwrap()
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir")
        .arg(tmp.path())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    (output, server.join().unwrap())
}

#[test]
fn session_commands() {
    let cases = [
        (
            vec!["session", "list", "desk"],
            json!({"sessions":[{"id":"s\u{1b}","state":"idle","title":"hi","cwd":"/tmp"}]}),
            json!({"id":1,"op":"session","action":"list","node":"desk"}),
            "ID\tSTATE\tTITLE\tCWD\ns�\tidle\thi\t/tmp\n",
        ),
        (
            vec![
                "session", "open", "desk", "/tmp", "--title", "title", "--prompt", "hi",
            ],
            json!({"session":"s"}),
            json!({"id":1,"op":"session","action":"open","node":"desk","cwd":"/tmp","title":"title","prompt":"hi"}),
            "s\n",
        ),
        (
            vec!["session", "send", "desk", "s", "hello", "world"],
            json!({"accepted":true}),
            json!({"id":1,"op":"session","action":"send","node":"desk","session":"s","message":"hello world"}),
            "sent\n",
        ),
        (
            vec!["session", "read", "desk", "s", "--since", "2", "--max", "3"],
            json!({"seq":4,"records":[{"seq":3,"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}},{"seq":4,"record":{"type":"tool_execution_start","toolName":"bash"}},{"seq":5,"record":{"type":"mystery"}}],"questions":[{"id":"q","title":"Sure?"}]}),
            json!({"id":1,"op":"session","action":"read","node":"desk","session":"s","since_seq":2,"max":3}),
            "hello\n· bash\n? q: Sure?\nseq: 4\n",
        ),
        (
            vec!["session", "answer", "desk", "s", "q", "--no"],
            json!({"ok":false}),
            json!({"id":1,"op":"session","action":"answer","node":"desk","session":"s","question":"q","confirmed":false}),
            "answered (unconfirmed)\n",
        ),
        (
            vec!["session", "close", "desk", "s"],
            json!({"ok":true}),
            json!({"id":1,"op":"session","action":"close","node":"desk","session":"s"}),
            "closed\n",
        ),
    ];
    for (args, result, request, stdout) in cases {
        let (out, got) = run(&args, json!({"id":1,"ok":true,"result":result}), None);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, stdout.as_bytes());
        assert!(out.stderr.is_empty());
        assert_eq!(got, request);
    }
}

#[test]
fn stdin_json_and_error() {
    let (out, req) = run(
        &["session", "send", "n", "s", "-"],
        json!({"id":1,"ok":true,"result":{"accepted":false}}),
        Some("input\n"),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"not accepted\n");
    assert!(out.stderr.is_empty());
    assert_eq!(req["message"], "input\n");
    let result = json!({"seq":0,"records":[],"questions":[]});
    let (out, _) = run(
        &["session", "read", "n", "s", "--json"],
        json!({"id":1,"ok":true,"result":result}),
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        result
    );
    assert!(out.stderr.is_empty());
    let (out, _) = run(
        &["session", "list", "n"],
        json!({"id":1,"ok":false,"error":{"code":"bad\u{1b}","message":"no\u{1b}"}}),
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, "bad�: no�\n".as_bytes());
}

#[test]
fn session_read_human_turn() {
    let records = vec![
        json!({"type":"agent_start"}),
        json!({"type":"message_end","message":{"role":"user","content":"hello"}}),
        json!({"type":"message_start"}),
        json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"ready"}}),
        json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"secret"},{"type":"text","text":"ready"}]}}),
        json!({"type":"extension_ui_request","method":"confirm","id":"q1","title":"Allow?","message":"Run it?"}),
        json!({"type":"extension_ui_request","method":"select","id":"q2","title":"Choose","options":["One","Two"]}),
        json!({"type":"extension_ui_request","method":"notify","message":"Decided","notifyType":"warning"}),
        json!({"type":"extension_ui_request","method":"setStatus","statusText":"noise"}),
        json!({"type":"session_info_changed"}),
        json!({"type":"tool_execution_start","toolName":"bash"}),
        json!({"type":"agent_end"}),
        json!({"type":"agent_settled"}),
    ];
    let result = json!({"seq":13,"records":records.into_iter().enumerate().map(|(i,record)| json!({"seq":i+1,"record":record})).collect::<Vec<_>>(),"questions":[]});
    let (out, _) = run(
        &["session", "read", "n", "s"],
        json!({"id":1,"ok":true,"result":result}),
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "> hello\nready\n? [confirm] Allow? — Run it? (answer: nova session answer n s q1 --yes|--no)\n? [select] Choose — One, Two (answer: nova session answer n s q2 --value <value>)\n! [warning] Decided\n· bash\n— done\nseq: 13\n");
    let (out, _) = run(
        &["session", "read", "n", "s", "--json"],
        json!({"id":1,"ok":true,"result":result}),
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        result
    );
}

fn assert_read(result: Value, expected: &str) {
    let (out, request) = run(
        &["session", "read", "n", "s"],
        json!({"id":1,"ok":true,"result":result}),
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    assert_eq!(
        request,
        json!({"id":1,"op":"session","action":"read","node":"n","session":"s"})
    );
}

#[test]
fn session_read_proof_input_editor() {
    assert_read(json!({"seq":2,"records":[
        {"seq":1,"record":{"type":"extension_ui_request","method":"input","id":"i","title":"Enter","placeholder":"here"}},
        {"seq":2,"record":{"type":"extension_ui_request","method":"editor","id":"e","title":"Edit","prefill":"draft"}}
    ],"questions":[]}), "? [input] Enter — here (answer: nova session answer n s i --value <value>)\n? [editor] Edit — draft (answer: nova session answer n s e --value <value>)\nseq: 2\n");
}

#[test]
fn session_read_proof_pending_once() {
    let question = json!({"type":"extension_ui_request","method":"confirm","id":"q","title":"Proceed?","message":"Sure?"});
    assert_read(
        json!({"seq":1,"records":[{"seq":1,"record":question}],"questions":[question]}),
        "? [confirm] Proceed? — Sure? (answer: nova session answer n s q --yes|--no)\nseq: 1\n",
    );
}

#[test]
fn session_read_proof_errors() {
    assert_read(json!({"seq":4,"records":[
        {"seq":1,"record":{"type":"nova_error","step":"prompt","message":"failed"}},
        {"seq":2,"record":{"type":"nova_gap","dropped":3}},
        {"seq":3,"record":{"type":"nova_reattached"}},
        {"seq":4,"record":{"type":"tool_execution_end","toolName":"bash","isError":true,"result":{"content":[{"type":"text","text":"bad command"}]}}}
    ],"questions":[]}), "! prompt: failed\n! 3 records dropped\n! session reattached\n! tool bash: bad command\nseq: 4\n");
}

#[test]
fn session_read_proof_sanitization() {
    assert_read(json!({"seq":2,"records":[
        {"seq":1,"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hi\u{1b}[31m\u{7}there"}]}}},
        {"seq":2,"record":{"type":"extension_ui_request","method":"input","id":"q","title":"Name\u{1b}[2J\u{7}?"}}
    ],"questions":[]}), "hi�[31m�there\n? [input] Name�[2J�? (answer: nova session answer n s q --value <value>)\nseq: 2\n");
}

#[test]
fn session_read_snapshot_history() {
    assert_read(
        json!({"seq":5,"records":[
        {"seq":1,"record":{"role":"system","content":"","sections":{"secret":"hidden"}}},
        {"seq":2,"record":{"role":"user","content":[{"type":"text","text":"Check this"}],"timestamp":1}},
        {"seq":3,"record":{"role":"assistant","api":"claude-bridge","content":[{"type":"thinking","thinking":"hidden"},{"type":"toolCall","id":"toolu_1","name":"bash","arguments":{}},{"type":"toolCall","id":"toolu_2","name":"read","arguments":{}},{"type":"text","text":"Checking"}]}},
        {"seq":4,"record":{"role":"toolResult","toolCallId":"toolu_1","isError":false,"content":[{"type":"text","text":"hidden result"}],"durationMs":45}},
        {"seq":5,"record":{"role":"assistant","content":[{"type":"text","text":"Done"}]}}
    ],"questions":[]}),
        "> Check this\n· bash\n· read\nChecking\nDone\nseq: 5\n",
    );
}

#[test]
fn session_read_snapshot_tool_error() {
    assert_read(
        json!({"seq":1,"records":[{"seq":1,"record":{"role":"toolResult","toolCallId":"toolu_1","toolName":"bash","isError":true,"content":[{"type":"text","text":"failed\u{1b}"}]}}],"questions":[]}),
        "! tool bash: failed�\nseq: 1\n",
    );
}

#[test]
fn session_read_multiline_messages() {
    assert_read(json!({"seq":4,"records":[
        {"seq":1,"record":{"role":"user","content":"first\r\nsecond\u{1b}[31m\nthird"}},
        {"seq":2,"record":{"role":"assistant","content":[{"type":"text","text":"snapshot\r\nresponse\u{7}"}]}},
        {"seq":3,"record":{"type":"message_end","message":{"role":"user","content":"live\nuser"}}},
        {"seq":4,"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"live\nassistant\u{1b}[0m"}]}}}
    ],"questions":[]}), "> first\n  second�[31m\n  third\nsnapshot\nresponse�\n> live\n  user\nlive\nassistant�[0m\nseq: 4\n");
}

#[test]
fn session_read_rejects_invalid_max() {
    for max in ["0", "501"] {
        let out = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(["session", "read", "n", "s", "--max", max])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}

#[test]
fn answer_requires_one_choice() {
    for args in [
        vec!["session", "answer", "n", "s", "q"],
        vec!["session", "answer", "n", "s", "q", "--yes", "--no"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_nova"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}
