#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    decode_line, encode_line, Envelope, ExecCommand, ExecRequest, Message, StreamKind,
};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn stdio_forwards_unsolicited_attention() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            let hello = lines.next_line().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&hello).unwrap()["type"], "hello");
            write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let list = lines.next_line().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&list).unwrap()["type"], "list");
            write.write_all(b"{\"type\":\"sessions\",\"sessions\":[{\"id\":\"s\",\"title\":\"title\",\"cwd\":\"/tmp\",\"state\":\"waiting\",\"since\":42}]}\n").await.unwrap();
            assert!(lines.next_line().await.unwrap().is_none(), "watcher must not attach");
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let inventory = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(matches!(inventory.message, Message::InventoryReport(_)));
        let event = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(event.r#ref.is_none());
        assert!(matches!(event.message, Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::NeedsYou && e.session == "s"));
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn reconnect_enriches_cached_sparse_waiting_question() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let (baseline_tx, baseline_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            // The watcher and the explicit session read connect independently.
            let list = json!({"type":"sessions","sessions":[
                {"id":"s","title":"Session","cwd":"/tmp","state":"waiting","since":1}
            ]}).to_string() + "\n";
            let mut watcher = None;
            let mut bridge = None;
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut write) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                lines.next_line().await.unwrap().unwrap();
                write.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                match request["type"].as_str() {
                    Some("list") => {
                        assert!(watcher.is_none(), "duplicate watcher");
                        watcher = Some(write);
                    }
                    Some("attach") => {
                        assert!(bridge.is_none(), "duplicate bridge");
                        assert_eq!(request["session"], "s");
                        let snapshot = json!({"type":"snapshot","session":"s","messages":[],
                            "state":"waiting","questions":[{"id":"q","method":"select"}]});
                        write.write_all(format!("{snapshot}\n").as_bytes()).await.unwrap();
                        let request: Value = serde_json::from_str(
                            &lines.next_line().await.unwrap().unwrap()
                        ).unwrap();
                        assert_eq!(request["type"], "list");
                        write.write_all(list.as_bytes()).await.unwrap();
                        bridge = Some((write, lines));
                    }
                    other => panic!("unexpected first request: {other:?}"),
                }
            }
            let mut watcher = watcher.expect("watcher list");
            let (mut bridge, mut bridge_lines) = bridge.expect("bridge attach and list");
            baseline_rx.await.unwrap();
            watcher.write_all(list.as_bytes()).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&bridge_lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
            bridge.write_all(format!("{}\n", json!({"type":"event","session":"s","record":{"type":"extension_ui_request","method":"select","id":"q","title":"Choose?","options":["one","two"]}})).as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            bridge.write_all(list.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let request = Envelope::new("read", "core", None, Message::SessionRead(nova_proto::SessionRead { session:"s".into(), since_seq:None, max:None }));
        input.write_all(encode_line(&request).unwrap().as_bytes()).await.unwrap();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if matches!(env.message, Message::SessionReadResult(_)) { break; }
        }
        baseline_tx.send(()).unwrap();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                if e.update_only {
                    assert_eq!(e.detail.as_deref(), Some("Choose?"));
                    assert_eq!(e.question_id.as_deref(), Some("q"));
                    assert_eq!(e.options, Some(vec!["one".into(), "two".into()]));
                    break;
                }
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn finished_event_contains_last_assistant_report_or_title_fallback() {
    use serde_json::{json, Value};
    for case in 0..8 {
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut watcher) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                lines.next_line().await.unwrap().unwrap();
                watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let list = |state| json!({"type":"sessions","sessions":[{"id":"done","title":"Proyecto","cwd":"/tmp","state":state,"since":1}]}).to_string() + "\n";
                watcher.write_all(list("working").as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let terminal = if matches!(case, 4 | 5 | 7) { "error" } else { "idle" };
                watcher.write_all(list(terminal).as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut bridge) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                lines.next_line().await.unwrap().unwrap();
                bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(attach["type"], "attach");
                if case >= 6 {
                    bridge.write_all(format!("{}\n", json!({"type":"error","session":"done","message":"there is no such session"})).as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    return;
                }
                let mut messages = match case {
                    0 => vec![json!({"role":"assistant","content":[{"type":"text","text":"Earlier"}]}), json!({"role":"user","content":"question"}), json!({"role":"assistant","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"Informe final completado."}]})],
                    1 => vec![],
                    2 => vec![json!({"role":"user","content":"question"}), json!({"role":"assistant","content":[{"type":"text","text":"árbol ".repeat(100)}]})],
                    3 => vec![json!({"type":"message_end","message":{"role":"user","content":"question"}}), json!({"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Live final report"}]}})],
                    4 => vec![json!({"role":"user","content":"question"}), json!({"role":"assistant","content":[{"type":"text","text":"Failure report"}]})],
                    _ => vec![],
                };
                for message in &mut messages {
                    let value = if message["type"] == "message_end" { &mut message["message"] } else { message };
                    value["timestamp"] = json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64);
                }
                bridge.write_all(format!("{}\n", json!({"type":"snapshot","session":"done","messages":messages,"state":terminal,"questions":[]})).as_bytes()).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                bridge.write_all(list(terminal).as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_secs(1)).await;
            });
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::AttentionEvent(e) = env.message {
                    if e.kind == if matches!(case, 4 | 5 | 7) { nova_proto::AttentionKind::Failed } else { nova_proto::AttentionKind::Finished } {
                        if !e.update_only {
                            assert_eq!(e.detail.as_deref(), Some(if matches!(case, 4 | 5 | 7) { "Proyecto falló" } else { "Proyecto terminó" }));
                            if matches!(case, 1 | 5 | 6 | 7) {
                                assert!(tokio::time::timeout(Duration::from_millis(700), output.next_line()).await.is_err(), "unexpected duplicate terminal event");
                                break;
                            }
                            continue;
                        } else {
                            assert_eq!(env.crit, Some(vec!["update_only".into()]));
                        }
                        let detail = e.detail.as_deref().unwrap();
                        match case {
                            0 => assert_eq!(detail, "Informe final completado."),
                            1 => assert_eq!(detail, "Proyecto terminó"),
                            2 => { assert!(detail.chars().count() <= 401); assert!(detail.ends_with("árbol…")); },
                            3 => assert_eq!(detail, "Live final report"),
                            4 => assert_eq!(detail, "Failure report"),
                            _ => panic!("unexpected update for case {case}"),
                        }
                        assert!(tokio::time::timeout(Duration::from_millis(500), output.next_line()).await.is_err(), "unexpected extra terminal event");
                        break;
                    }
                }
            }
            drop(input);
            assert!(child.wait().await.unwrap().success());
            server.await.unwrap();
        }).await.unwrap();
    }
}

#[tokio::test]
async fn stale_terminal_snapshot_refreshes_once() {
    use serde_json::{json, Value};
    for newer in [false, true] {
        tokio::time::timeout(Duration::from_secs(15), async {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
            let (refreshed_tx, refreshed_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut watcher) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":"stale","title":"Task","cwd":"/tmp","state":state,"since":now}]}));
                watcher.write_all(list("working").as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                watcher.write_all(list("idle").as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut bridge) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(attach["type"], "attach");
                let snapshot = |ts, text| json!({"type":"snapshot","session":"stale","state":"idle","questions":[],"messages":[{"role":"user","timestamp":ts,"content":"question"},{"role":"assistant","timestamp":ts,"content":text}]}).to_string() + "\n";
                bridge.write_all(snapshot(now - 3_600_000, "old").as_bytes()).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                bridge.write_all(list("idle").as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut refresh) = socket.into_split();
                let mut refresh_lines = BufReader::new(read).lines();
                refresh_lines.next_line().await.unwrap().unwrap();
                refresh.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&refresh_lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "attach");
                bridge.write_all(format!("{}\n", json!({"type":"event","session":"stale","record":{"type":"extension_ui_request","method":"confirm","id":"after-snapshot","title":"Continue?"}})).as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                refresh.write_all(snapshot(if newer { now } else { now - 3_600_000 }, if newer { "new" } else { "old" }).as_bytes()).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                bridge.write_all(list("idle").as_bytes()).await.unwrap();
                refreshed_tx.send(()).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                bridge.write_all(list("idle").as_bytes()).await.unwrap();
                assert!(tokio::time::timeout(Duration::from_millis(300), listener.accept()).await.is_err(), "more than one refresh");
            });
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::AttentionEvent(e) = env.message {
                    if e.kind == nova_proto::AttentionKind::Finished && !e.update_only {
                        assert_eq!(e.detail.as_deref(), Some("Task terminó"));
                        break;
                    }
                }
            }
            refreshed_rx.await.unwrap();
            if newer {
                loop {
                    let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                    if let Message::AttentionEvent(e) = env.message {
                        if e.kind == nova_proto::AttentionKind::Finished {
                            assert!(e.update_only);
                            assert_eq!(e.detail.as_deref(), Some("new"));
                            break;
                        }
                    }
                }
            } else {
                assert!(tokio::time::timeout(Duration::from_millis(300), output.next_line()).await.is_err(), "unexpected duplicate terminal event");
            }
            let request = Envelope::new("read", "core", None, Message::SessionRead(nova_proto::SessionRead { session:"stale".into(), since_seq:None, max:None }));
            input.write_all(encode_line(&request).unwrap().as_bytes()).await.unwrap();
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::SessionReadResult(read) = env.message {
                    assert_eq!(read.state, "idle");
                    assert_eq!(read.questions.len(), 1);
                    assert_eq!(read.questions[0]["id"], "after-snapshot");
                    break;
                }
            }
            server.await.unwrap();
            drop(input);
            assert!(child.wait().await.unwrap().success());
        }).await.unwrap();
    }
}

#[tokio::test]
async fn terminal_summary_run_start_boundaries() {
    use serde_json::{json, Value};
    // Unknown-start boundary inside/outside tolerance, waiting continuation,
    // and a second run after idle, respectively.
    for case in 0..4 {
        tokio::time::timeout(Duration::from_secs(22), async {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut watcher) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                let since = now();
                let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":"boundary","title":"Task","cwd":"/tmp","state":state,"since":since}]}));
                watcher.write_all(list(if case < 2 { "working" } else { "idle" }).as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let timestamp = if case < 2 {
                    since - if case == 0 { 605_000 } else { 605_001 }
                } else {
                    watcher.write_all(list("working").as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let first_start = now();
                    tokio::time::sleep(Duration::from_millis(6_100)).await;
                    watcher.write_all(list(if case == 2 { "waiting" } else { "idle" }).as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    watcher.write_all(list("working").as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    first_start
                };
                watcher.write_all(list("idle").as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut bridge) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "attach");
                let snapshot = format!("{}\n", json!({"type":"snapshot","session":"boundary","state":"idle","questions":[],"messages":[{"role":"user","timestamp":timestamp,"content":"question"},{"role":"assistant","timestamp":timestamp,"content":"answer"}]}));
                bridge.write_all(snapshot.as_bytes()).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                bridge.write_all(list("idle").as_bytes()).await.unwrap();
                if case == 1 || case == 3 {
                    let (socket, _) = listener.accept().await.unwrap();
                    let (read, mut refresh) = socket.into_split();
                    let mut refresh_lines = BufReader::new(read).lines();
                    refresh_lines.next_line().await.unwrap().unwrap();
                    refresh.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&refresh_lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "attach");
                    refresh.write_all(snapshot.as_bytes()).await.unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
                    bridge.write_all(list("idle").as_bytes()).await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            });
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::AttentionEvent(e) = env.message {
                    if e.kind == nova_proto::AttentionKind::Finished && !e.update_only {
                        assert_eq!(e.detail.as_deref(), Some("Task terminó"));
                        break;
                    }
                }
            }
            if case == 0 || case == 2 {
                loop {
                    let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                    if let Message::AttentionEvent(e) = env.message {
                        if e.kind == nova_proto::AttentionKind::Finished {
                            assert!(e.update_only);
                            assert_eq!(e.detail.as_deref(), Some("answer"), "case {case}");
                            break;
                        }
                    }
                }
            }
            server.await.unwrap();
            if case == 1 || case == 3 {
                assert!(tokio::time::timeout(Duration::from_millis(300), output.next_line()).await.is_err(), "unexpected duplicate terminal event in case {case}");
            }
            drop(input);
            assert!(child.wait().await.unwrap().success());
        }).await.unwrap();
    }
}

#[tokio::test]
async fn late_finished_summary_is_discarded_after_resumption() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let session = |id, state| json!({"id":id,"title":"task","cwd":"/tmp","state":state,"since":1});
            let list = |sessions| format!("{}\n", json!({"type":"sessions","sessions":sessions}));
            watcher.write_all(list(vec![session("s", "working"), session("marker", "working")]).as_bytes()).await.unwrap();
            start_rx.await.unwrap();
            watcher.write_all(list(vec![session("s", "idle"), session("marker", "working")]).as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut bridge) = socket.into_split();
            let mut bridge_lines = BufReader::new(read).lines();
            bridge_lines.next_line().await.unwrap().unwrap();
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let attach: Value = serde_json::from_str(&bridge_lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(attach["type"], "attach");
            resume_rx.await.unwrap();
            watcher.write_all(list(vec![session("s", "working")]).as_bytes()).await.unwrap();
            release_rx.await.unwrap();
            bridge.write_all(format!("{}\n", json!({"type":"snapshot","session":"s","state":"idle","questions":[],"messages":[{"role":"assistant","content":"stale summary"}]})).as_bytes()).await.unwrap();
            let request: Value = serde_json::from_str(&bridge_lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], "list");
            bridge.write_all(list(vec![session("s", "idle")]).as_bytes()).await.unwrap();
            // A subsequent read is serialized behind the enrichment read, giving
            // the test a barrier showing the stale response was consumed.
            let request: Value = serde_json::from_str(&bridge_lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], "list");
            bridge.write_all(list(vec![session("s", "working")]).as_bytes()).await.unwrap();
            assert!(bridge_lines.next_line().await.unwrap().is_none());
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .env("NOVA_ATTENTION_DEBOUNCE_MS", "0")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut baseline = std::collections::HashSet::new();
        while baseline.len() < 2 {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                assert_eq!(e.kind, nova_proto::AttentionKind::Cleared);
                baseline.insert(e.session);
            }
        }
        start_tx.send(()).unwrap();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                assert_eq!(e.kind, nova_proto::AttentionKind::Finished);
                assert!(!e.update_only);
                assert_eq!(e.detail.as_deref(), Some("task terminó"));
                break;
            }
        }
        resume_tx.send(()).unwrap();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                assert_eq!((e.session.as_str(), e.kind), ("marker", nova_proto::AttentionKind::Cleared));
                break;
            }
        }
        release_tx.send(()).unwrap();
        let request = Envelope::new("barrier", "core", None, Message::SessionRead(nova_proto::SessionRead { session:"s".into(), since_seq:None, max:None }));
        input.write_all(encode_line(&request).unwrap().as_bytes()).await.unwrap();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert!(!matches!(&env.message, Message::AttentionEvent(e) if e.update_only && e.session == "s"), "late summary was emitted");
            if env.r#ref.as_deref() == Some("barrier") { assert!(matches!(env.message, Message::SessionReadResult(_))); break; }
        }
        assert!(tokio::time::timeout(Duration::from_millis(300), output.next_line()).await.is_err(), "late summary was emitted");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn finished_fallback_survives_watcher_disconnect() {
    use serde_json::json;
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = |state| json!({"type":"sessions","sessions":[{"id":"s","title":"task","cwd":"/tmp","state":state,"since":1}]}).to_string() + "\n";
            watcher.write_all(list("working").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            watcher.write_all(list("idle").as_bytes()).await.unwrap();
            drop(watcher);
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        loop {
            let envelope = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = envelope.message {
                if e.kind == nova_proto::AttentionKind::Finished {
                    assert!(!e.update_only);
                    assert_eq!(e.detail.as_deref(), Some("task terminó"));
                    break;
                }
            }
        }
        server.await.unwrap();
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}

#[tokio::test]
async fn brief_terminal_state_before_resumption_emits_no_event() {
    use serde_json::json;
    for state in ["idle", "error"] {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = |state| json!({"type":"sessions","sessions":[{"id":"s","title":"title","cwd":"/tmp","state":state,"since":1}]}).to_string() + "\n";
            watcher.write_all(list("working").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            watcher.write_all(list(state).as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            watcher.write_all(list("working").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let inventory = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert!(matches!(inventory.message, Message::InventoryReport(_)));
        let baseline = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert!(matches!(baseline.message, Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::Cleared));
        assert!(tokio::time::timeout(Duration::from_millis(2700), output.next_line()).await.is_err(), "transient {state} generated attention");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
    }
}

#[tokio::test]
async fn unattached_waiting_question_is_recovered() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "hello");
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
            let list = json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":"waiting","since":1}]});
            watcher.write_all(format!("{list}\n").as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut bridge) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "hello");
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!((attach["type"].as_str(), attach["session"].as_str()), (Some("attach"), Some("fresh")));
            let snapshot = json!({"type":"snapshot","session":"fresh","messages":[],"state":"waiting","questions":[{"id":"q-1","method":"select","title":"¿Cuál? 🐈","options":[" rojo ","azúl 🐈"]}]});
            bridge.write_all(format!("{snapshot}\n").as_bytes()).await.unwrap();
            let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], "list");
            bridge.write_all(format!("{list}\n").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut errors = BufReader::new(child.stderr.take().unwrap()).lines();
        let event_id = loop {
            let line = output.next_line().await.unwrap().unwrap();
            let env = decode_line(&line).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                if e.kind == nova_proto::AttentionKind::NeedsYou && e.question_id.is_some() {
                    assert!(e.update_only);
                    assert_eq!(env.crit, Some(vec!["update_only".into()]));
                    assert_eq!(e.detail.as_deref(), Some("¿Cuál? 🐈"));
                    assert_eq!(e.question_id.as_deref(), Some("q-1"));
                    assert_eq!(e.options, Some(vec![" rojo ".into(), "azúl 🐈".into()]));
                    break env.id;
                }
            }
        };
        let refusal = Envelope::new("refusal", "core", Some(event_id.clone()), Message::Error(nova_proto::ErrorPayload { code:nova_proto::ErrorCode::Unsupported, message:"unsupported".into(), r#ref:Some(event_id) }));
        input.write_all(encode_line(&refusal).unwrap().as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let line = errors.next_line().await.unwrap().unwrap();
                if line.contains("core refused critical attention update") { break; }
            }
        }).await.expect("missing critical-field diagnostic");
        assert!(tokio::time::timeout(Duration::from_millis(100), output.next_line()).await.is_err(), "refusal was echoed");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn late_question_read_does_not_reopen_cleared_item() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let (release, wait) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = |state| json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":state,"since":1}]}).to_string() + "\n";
            watcher.write_all(list("waiting").as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut bridge) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(attach["type"], "attach");
            watcher.write_all(list("working").as_bytes()).await.unwrap();
            wait.await.unwrap();
            let snapshot = json!({"type":"snapshot","session":"fresh","messages":[],"state":"waiting","questions":[{"id":"q","method":"select","title":"stale","options":["yes"]}]});
            bridge.write_all(format!("{snapshot}\n").as_bytes()).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
            bridge.write_all(list("waiting").as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut opened = false;
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                if e.kind == nova_proto::AttentionKind::NeedsYou { opened = true; }
                if e.kind == nova_proto::AttentionKind::Cleared { assert!(opened); break; }
            }
        }
        release.send(()).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(700), output.next_line()).await.is_err(), "late read emitted another event");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn failed_question_read_keeps_attention_and_logs_diagnostic() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut bridge) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(attach["type"], "attach");
            bridge.write_all(b"{\"type\":\"error\",\"session\":\"fresh\",\"message\":\"no snapshot\"}\n").await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut errors = BufReader::new(child.stderr.take().unwrap()).lines();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                if e.kind == nova_proto::AttentionKind::NeedsYou {
                    assert_eq!((e.detail, e.question_id, e.options), (None, None, None));
                    break;
                }
            }
        }
        loop {
            let line = errors.next_line().await.unwrap().unwrap();
            if line.contains("attention question retrieval failed for session fresh") {
                assert!(line.contains("no snapshot"));
                break;
            }
        }
        assert!(tokio::time::timeout(Duration::from_millis(300), output.next_line()).await.is_err());
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn terminal_question_reads_are_not_retried() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(15), async {
        for (state, questions) in [("working", json!([]))] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut watcher) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                lines.next_line().await.unwrap().unwrap();
                watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let list = |state| json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":state,"since":1}]}).to_string() + "\n";
                watcher.write_all(list("waiting").as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (r, mut bridge) = socket.into_split();
                let mut lines = BufReader::new(r).lines();
                lines.next_line().await.unwrap().unwrap();
                bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(attach["type"], "attach");
                bridge.write_all(format!("{}\n", json!({"type":"snapshot","session":"fresh","messages":[],"state":state,"questions":questions})).as_bytes()).await.unwrap();
                let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], "list");
                bridge.write_all(list(state).as_bytes()).await.unwrap();
                assert!(tokio::time::timeout(Duration::from_millis(2500), lines.next_line()).await.is_err(), "terminal outcome was retried");
            });
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::AttentionEvent(e) = env.message {
                    assert_eq!(e.kind, nova_proto::AttentionKind::NeedsYou);
                    assert_eq!((e.detail, e.question_id, e.options), (None,None,None));
                    break;
                }
            }
            server.await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(100), output.next_line()).await.is_err(), "unexpected enrichment");
            drop(input);
            assert!(child.wait().await.unwrap().success());
        }
    }).await.unwrap();
}

async fn failed_retrieval_retry_case(close_watcher: bool) {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(format!("{}\n", json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":"waiting","since":1}]})).as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut bridge) = socket.into_split();
            let mut bridge_lines = BufReader::new(r).lines();
            bridge_lines.next_line().await.unwrap().unwrap();
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            let attempts = if close_watcher { 1 } else { 3 };
            let mut watcher = Some(watcher);
            let mut lines = Some(lines);
            for i in 0..attempts {
                let request: Value = serde_json::from_str(&bridge_lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], "attach");
                if close_watcher && i == 0 {
                    drop(watcher.take());
                    drop(lines.take());
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                bridge.write_all(b"{\"type\":\"error\",\"session\":\"fresh\",\"message\":\"temporary\"}\n").await.unwrap();
            }
            assert!(tokio::time::timeout(Duration::from_millis(2500), bridge_lines.next_line()).await.is_err(), "unexpected extra retry");
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                assert_eq!(e.kind, nova_proto::AttentionKind::NeedsYou);
                assert_eq!((e.detail, e.question_id, e.options), (None,None,None));
                break;
            }
        }
        server.await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), output.next_line()).await.is_err(), "unexpected enrichment");
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}

#[tokio::test]
async fn exhausted_retries_leave_sparse_attention() { failed_retrieval_retry_case(false).await; }
#[tokio::test]
async fn closed_fetch_channel_stops_retries() { failed_retrieval_retry_case(true).await; }

#[tokio::test]
async fn waiting_question_not_yet_available_retries_and_enriches() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(20), async {
        for questions in [json!([]), json!([{"id":"q","method":"select"}]), json!([{"title":"¿Cuál?","method":"select"}])] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut watcher) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                lines.next_line().await.unwrap().unwrap();
                let list = json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":"waiting","since":1}]});
                watcher.write_all(format!("{list}\n").as_bytes()).await.unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let (read, mut bridge) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await.unwrap().unwrap();
                bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
                let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(attach["type"], "attach");
                bridge.write_all(format!("{}\n", json!({"type":"snapshot","session":"fresh","messages":[],"state":"waiting","questions":questions})).as_bytes()).await.unwrap();
                let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(first["type"], "list");
                bridge.write_all(format!("{list}\n").as_bytes()).await.unwrap();
                bridge.write_all(format!("{}\n", json!({"type":"event","session":"fresh","record":{"type":"extension_ui_request","method":"select","id":"q","title":"¿Cuál?","options":["sí","no"]}})).as_bytes()).await.unwrap();
                let second: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(second["type"], "list");
                bridge.write_all(format!("{list}\n").as_bytes()).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
            });
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut sparse = false;
            loop {
                let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
                if let Message::AttentionEvent(e) = env.message {
                    assert_eq!(e.kind, nova_proto::AttentionKind::NeedsYou);
                    if e.question_id.is_none() { sparse = true; continue; }
                    assert!(sparse && e.update_only);
                    assert_eq!(env.crit, Some(vec!["update_only".into()]));
                    assert_eq!(e.question_id.as_deref(), Some("q"));
                    assert_eq!(e.detail.as_deref(), Some("¿Cuál?"));
                    assert_eq!(e.options, Some(vec!["sí".into(), "no".into()]));
                    break;
                }
            }
            drop(input);
            assert!(child.wait().await.unwrap().success());
            server.await.unwrap();
        }
    }).await.unwrap();
}

#[tokio::test]
async fn transient_question_read_retries_and_enriches() {
    use serde_json::{json, Value};
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            lines.next_line().await.unwrap().unwrap();
            let list = json!({"type":"sessions","sessions":[{"id":"fresh","title":"session","cwd":"/tmp","state":"waiting","since":1}]});
            watcher.write_all(format!("{list}\n").as_bytes()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut bridge) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            lines.next_line().await.unwrap().unwrap();
            bridge.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            for attempt in 0..2 {
                let attach: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(attach["type"], "attach");
                if attempt == 0 { bridge.write_all(b"{\"type\":\"error\",\"session\":\"fresh\",\"message\":\"temporary\"}\n").await.unwrap(); }
                else {
                    bridge.write_all(format!("{}\n", json!({"type":"snapshot","session":"fresh","messages":[],"state":"waiting","questions":[{"id":"q","method":"select","title":"¿Cuál?","options":["sí","no"]}]})).as_bytes()).await.unwrap();
                    let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    assert_eq!(request["type"], "list");
                    bridge.write_all(format!("{list}\n").as_bytes()).await.unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut sparse = false;
        loop {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            if let Message::AttentionEvent(e) = env.message {
                assert_eq!(e.kind, nova_proto::AttentionKind::NeedsYou);
                if e.question_id.is_none() { sparse = true; continue; }
                assert!(sparse);
                assert_eq!(e.question_id.as_deref(), Some("q"));
                assert_eq!(e.detail.as_deref(), Some("¿Cuál?"));
                assert_eq!(e.options, Some(vec!["sí".into(), "no".into()]));
                break;
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn attached_question_and_notice_reach_stdio() {
    use serde_json::{json, Value};
    use tokio::{net::UnixListener, time::timeout};
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut watcher) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "hello");
            watcher.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
            let list = |state| format!("{}\n", json!({"type":"sessions","sessions":[{"id":"s","title":"title","cwd":"/tmp","state":state,"since":1}]}));
            watcher.write_all(list("working").as_bytes()).await.unwrap();
            ready_tx.send(()).unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let (r, mut attached) = socket.into_split();
            let mut lines = BufReader::new(r).lines();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "hello");
            attached.write_all(b"{\"type\":\"hello\",\"version\":1}\n").await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "attach");
            attached.write_all(format!("{}\n", json!({"type":"snapshot","session":"s","messages":[],"state":"working","questions":[{"id":"q","title":"Choose wisely","method":"confirm"}]})).as_bytes()).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap()["type"], "list");
            attached.write_all(list("working").as_bytes()).await.unwrap();
            attached.write_all(format!("{}\n", json!({"type":"event","session":"s","record":{"type":"extension_ui_request","method":"notify","message":"A decision"}})).as_bytes()).await.unwrap();
            watcher.write_all(list("waiting").as_bytes()).await.unwrap();
            assert!(timeout(Duration::from_secs(4), lines.next_line()).await.is_err());
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"]).env("GENTLE_SHELL_SERVER_DIR", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(matches!(decode_line(&output.next_line().await.unwrap().unwrap()).unwrap().message, Message::InventoryReport(_)));
        ready_rx.await.unwrap();
        let request = Envelope::new("read", "wsl", None, Message::SessionRead(nova_proto::SessionRead { session:"s".into(), since_seq:None, max:None }));
        input.write_all(encode_line(&request).unwrap().as_bytes()).await.unwrap();
        let mut notice = false;
        let mut question = false;
        let mut response = false;
        let mut cleared = false;
        while !(notice && question && response && cleared) {
            let env = decode_line(&output.next_line().await.unwrap().unwrap()).unwrap();
            match env.message {
                Message::SessionReadResult(_) => response = true,
                Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::Cleared => { assert_eq!(e.session, "s"); cleared = true; },
                Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::Notice => { assert_eq!(e.detail.as_deref(), Some("A decision")); notice = true; },
                Message::AttentionEvent(e) if e.kind == nova_proto::AttentionKind::NeedsYou => { assert_eq!(e.detail.as_deref(), Some("Choose wisely")); assert_eq!(e.question_id.as_deref(), Some("q")); question = true; },
                other => panic!("unexpected {other:?}"),
            }
        }
        server.await.unwrap();
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}

#[tokio::test]
async fn stdio_inventory_exec_errors_and_eof() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"])
            .env_remove("HOME")
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = decode_line(&lines.next_line().await.unwrap().expect("inventory")).unwrap();
        assert!(matches!(first.message, Message::InventoryReport(_)));
        input.write_all(b"not json\n").await.unwrap();
        let err = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(err.r#ref.is_none());
        assert!(matches!(err.message, Message::Error(e) if e.r#ref.is_none()));
        let oversized = vec![b'x'; nova_link::Limits::default().max_envelope_bytes + 1];
        input.write_all(&oversized).await.unwrap();
        input.write_all(b"\n").await.unwrap();
        let err = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(err.r#ref.is_none());
        assert!(matches!(err.message, Message::Error(e) if e.r#ref.is_none()));
        let list = Envelope::new(
            "list",
            "wsl",
            None,
            Message::FsList(nova_proto::FsList { path: ".".into() }),
        );
        input
            .write_all(encode_line(&list).unwrap().as_bytes())
            .await
            .unwrap();
        let response = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response.r#ref.as_deref(), Some("list"));
        assert!(matches!(response.message, Message::FsResult(_)));
        let request = Envelope::new(
            "exec",
            "wsl",
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Argv {
                    program: "sh".into(),
                    args: vec!["-c".into(), "echo hi; exit 3".into()],
                },
                cwd: None,
                env: BTreeMap::new(),
                stdin: false,
                timeout_secs: None,
                max_output_bytes: None,
            }),
        );
        input
            .write_all(encode_line(&request).unwrap().as_bytes())
            .await
            .unwrap();
        let mut output = Vec::new();
        loop {
            let response =
                decode_line(&lines.next_line().await.unwrap().expect("response")).unwrap();
            assert_eq!(response.r#ref.as_deref(), Some("exec"));
            match response.message {
                Message::ExecStream(s) if s.stream == StreamKind::Stdout => {
                    output.extend(STANDARD.decode(s.chunk).unwrap())
                }
                Message::ExecResult(r) => {
                    assert_eq!(r.exit_code, Some(3));
                    break;
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert_eq!(output, b"hi\n");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        while let Some(line) = lines.next_line().await.unwrap() {
            decode_line(&line).unwrap();
        }
    })
    .await
    .unwrap();
}
