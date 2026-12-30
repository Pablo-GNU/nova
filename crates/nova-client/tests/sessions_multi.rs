#![cfg(unix)]
use nova_client::Handler;
use nova_proto::decode_frame;
use serde_json::{json, Value};
use tokio::{io::{AsyncBufReadExt, AsyncWriteExt, BufReader}, net::UnixListener, sync::mpsc, time::{timeout, Duration}};

#[tokio::test]
async fn replay_rounds_and_allow_concurrent_reads() {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("server.sock")).unwrap();
        std::env::set_var("GENTLE_SHELL_SERVER_DIR", dir.path());
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel();
        let (release_tx, mut release_rx) = mpsc::channel::<()>(1);
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, write) = socket.into_split();
            let write = std::sync::Arc::new(tokio::sync::Mutex::new(write));
            let mut lines = BufReader::new(read).lines();
            let mut states = std::collections::HashMap::<String, ([bool; 3], usize)>::new();
            while let Some(line) = lines.next_line().await.unwrap() {
                let m: Value = serde_json::from_str(&line).unwrap();
                let session = m["session"].as_str().unwrap_or("");
                let reply = match m["type"].as_str().unwrap() {
                    "hello" => json!({"type":"hello","version":1}),
                    "list" => json!({"type":"sessions","sessions":[]}),
                    "attach" => {
                        states.insert(session.into(), ([false; 3], 0));
                        if session == "form-first-multi" {
                            let messages = vec![json!({"role":"assistant","content":[{"type":"toolCall","name":"ask_user_question","arguments":{"questions":[{"question":"First","multiSelect":true,"options":[{"label":"A"},{"label":"B"},{"label":"C"}]},{"question":"Next","options":[{"label":"X"}]}]}}]})];
                            json!({"type":"snapshot","session":session,"messages":messages,"state":"waiting","questions":[question(0, [false; 3], "First")]})
                        } else if session.starts_with("form") {
                            let header = "H".repeat(100);
                            let messages = vec![json!({"role":"assistant","content":[{"type":"toolCall","name":"ask_user_question","arguments":{"questions":[{"question":"First","options":[{"label":"A"},{"label":"B"}]},{"question":"Second","header":header,"multiSelect":true,"options":[{"label":"A"},{"label":"B"},{"label":"C"}]},{"question":"Third","options":[{"label":"X"}]}]}}]})];
                            json!({"type":"snapshot","session":session,"messages":messages,"state":"waiting","questions":[{"type":"extension_ui_request","id":"0","method":"select","title":"First","options":["A","B","Type something."]}]})
                        } else { json!({"type":"snapshot","session":session,"messages":[],"state":"waiting","questions":[question(0, [false; 3], "Q")]}) }
                    },
                    "answer" => {
                        let value = m["value"].as_str().unwrap().to_owned();
                        sent_tx.send((session.to_owned(), value.clone())).unwrap();
                        let (checked, n) = states.get_mut(session).unwrap();
                        if session == "form-first-multi" {
                            let resolved = json!({"type":"resolved","session":session,"id":m["id"]});
                            write.lock().await.write_all(format!("{resolved}\n").as_bytes()).await.unwrap();
                            let record = if value == "[ ] A" { question(1, [true, false, false], "First") } else if value == "Done" { json!({"type":"extension_ui_request","id":"2","method":"select","title":"Next","options":["X","Type something."]}) } else { continue };
                            let event = json!({"type":"event","session":session,"record":record});
                            write.lock().await.write_all(format!("{event}\n").as_bytes()).await.unwrap();
                            continue;
                        }
                        if session.starts_with("form") {
                            let resolved = json!({"type":"resolved","session":session,"id":m["id"]});
                            write.lock().await.write_all(format!("{resolved}\n").as_bytes()).await.unwrap();
                            *n += 1;
                            let title = if session == "form-changed" { "Other".to_owned() } else { format!("{}: Second", "H".repeat(100)) };
                            let record = match *n {
                                1 => question(1, [false; 3], &title),
                                2 => question(2, [true, false, false], &title),
                                3 => json!({"type":"extension_ui_request","id":"3","method":"select","title":"Third","options":["X","Type something."]}),
                                _ => continue,
                            };
                            let event = json!({"type":"event","session":session,"record":record});
                            write.lock().await.write_all(format!("{event}\n").as_bytes()).await.unwrap();
                            continue;
                        }
                        if value != "Done" && value != "Type something." && value != "otra cosa" {
                            let index = ["A", "B", "C"].iter().position(|label| value.ends_with(label)).unwrap();
                            checked[index] = !checked[index]; *n += 1;
                        }
                        let resolved = json!({"type":"resolved","session":session,"id":m["id"]});
                        write.lock().await.write_all(format!("{resolved}\n").as_bytes()).await.unwrap();
                        if value != "Done" && value != "otra cosa" {
                            let title = if session == "changed" { "Other" } else { "Q" };
                            let record = if value == "Type something." {
                                json!({"type":"extension_ui_request","id":(*n + 1).to_string(),"method":"input","title":title})
                            } else { question(*n, *checked, title) };
                            let event = json!({"type":"event","session":session,"record":record});
                            if session == "delay" {
                                let write = write.clone();
                                let signal = release_rx.recv();
                                tokio::pin!(signal);
                                tokio::select! {
                                    _ = &mut signal => write.lock().await.write_all(format!("{event}\n").as_bytes()).await.unwrap(),
                                    line = lines.next_line() => {
                                        let line = line.unwrap().unwrap();
                                        let read: Value = serde_json::from_str(&line).unwrap();
                                        assert_eq!(read["type"], "list");
                                        write.lock().await.write_all(b"{\"type\":\"sessions\",\"sessions\":[]}\n").await.unwrap();
                                        signal.await;
                                        write.lock().await.write_all(format!("{event}\n").as_bytes()).await.unwrap();
                                    }
                                }
                                continue;
                            }
                            event
                        } else { continue }
                    },
                    other => panic!("unexpected {other}: {m}"),
                };
                write.lock().await.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let (tx, mut rx) = mpsc::channel(16);
        let handler = std::sync::Arc::new(Handler::new("node", tx));
        let request = |id: &str, kind: &str, payload: Value| decode_frame(&json!({"v":1,"id":id,"node":"node","type":kind,"payload":payload}).to_string()).unwrap();
        for session in ["many", "single", "invalid", "changed", "delay", "other", "text", "form-ok", "form-changed", "form-count", "form-first-multi"] {
            handler.handle(request(session, "session.read", json!({"session":session}))).await;
            assert_eq!(serde_json::to_value(rx.recv().await.unwrap().message).unwrap()["type"], "session.read.result");
        }
        handler.handle(request("multi-form", "session.answer.verified", json!({"session":"form-first-multi","question":"0","value":"A","following":[{"value":"X"}]}))).await;
        let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
        assert_eq!(response["payload"]["ok"], true, "{response}");
        for value in ["[ ] A", "Done", "X"] { assert_eq!(sent_rx.recv().await.unwrap(), ("form-first-multi".into(), value.into())); }
        handler.handle(request("bad-select", "session.answer.verified", json!({"session":"form-count","question":"0","values":["bad"]}))).await;
        let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
        assert_eq!(response["payload"]["code"], "invalid", "{response}");
        assert!(sent_rx.try_recv().is_err());
        for session in ["form-ok", "form-changed", "form-count"] {
            let following = if session == "form-count" { json!([{"values":["A"]}]) } else { json!([{"values":["A"]},{"value":"custom"}]) };
            handler.handle(request(session, "session.answer.verified", json!({"session":session,"question":"0","value":"B","following":following}))).await;
            let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
            match session {
                "form-ok" => {
                    assert_eq!(response["payload"]["ok"], true, "{response}");
                    for value in ["B", "[ ] A", "Done", "custom"] { assert_eq!(sent_rx.recv().await.unwrap(), (session.into(), value.into())); }
                }
                "form-changed" => {
                    assert_eq!(response["payload"]["code"], "not_found");
                    assert_eq!(response["payload"]["message"], "Se han contestado 1 de 3 preguntas; la siguiente ha cambiado y sigue pendiente.");
                    assert_eq!(sent_rx.recv().await.unwrap(), (session.into(), "B".into()));
                }
                _ => { assert_eq!(response["payload"]["code"], "invalid"); assert_eq!(response["payload"]["message"], "respuesta no válida"); }
            }
            assert!(sent_rx.try_recv().is_err());
        }
        for (session, payload, expected) in [
            ("many", json!({"values":["A","C"]}), vec!["[ ] A", "[ ] C", "Done"]),
            ("single", json!({"value":"B"}), vec!["[ ] B", "Done"]),
            ("text", json!({"values":["A"], "value":"otra cosa"}), vec!["[ ] A", "Type something.", "otra cosa"]),
        ] {
            let mut payload = payload; payload["session"] = json!(session); payload["question"] = json!("0");
            handler.handle(request(session, "session.answer.verified", payload)).await;
            let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
            assert_eq!(response["payload"]["ok"], true, "{response}");
            for value in expected { assert_eq!(sent_rx.recv().await.unwrap(), (session.into(), value.into())); }
        }
        handler.handle(request("invalid", "session.answer", json!({"session":"invalid","question":"0","values":["X"]}))).await;
        let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
        assert_eq!(response["payload"]["code"], "invalid", "{response}");
        assert!(sent_rx.try_recv().is_err());
        handler.handle(request("changed", "session.answer", json!({"session":"changed","question":"0","values":["A","C"]}))).await;
        let response = serde_json::to_value(rx.recv().await.unwrap().message).unwrap();
        assert_eq!(response["payload"]["code"], "not_found", "{response}");
        assert_eq!(response["payload"]["message"], "La pregunta ha cambiado; vuelve a leerla");
        assert_eq!(sent_rx.recv().await.unwrap(), ("changed".into(), "[ ] A".into()));
        assert!(sent_rx.try_recv().is_err());
        let h = handler.clone();
        let answer = request("delay", "session.answer", json!({"session":"delay","question":"0","values":["A"]}));
        let task = tokio::spawn(async move { h.handle(answer).await });
        assert_eq!(sent_rx.recv().await.unwrap(), ("delay".into(), "[ ] A".into()));
        // Release the server only after the independent read has been dispatched.
        let h = handler.clone();
        let read = request("read", "session.read", json!({"session":"other"}));
        let reader = tokio::spawn(async move { h.handle(read).await });
        let a = timeout(Duration::from_secs(2), rx.recv()).await.expect("read blocked by replay").unwrap();
        assert_eq!(a.r#ref.as_deref(), Some("read"));
        release_tx.send(()).await.unwrap();
        reader.await.unwrap(); task.await.unwrap();
        let b = rx.recv().await.unwrap();
        assert_eq!(b.r#ref.as_deref(), Some("delay"));
        assert_eq!(sent_rx.recv().await.unwrap(), ("delay".into(), "Done".into()));
        server.abort(); std::env::remove_var("GENTLE_SHELL_SERVER_DIR");
    }).await.unwrap();
}
fn question(id: usize, checked: [bool; 3], title: &str) -> Value {
    let mut options: Vec<_> = ["A", "B", "C"].iter().zip(checked).map(|(label, yes)| format!("{} {label}", if yes { "[x]" } else { "[ ]" })).collect();
    options.extend(["Done".into(), "Type something.".into()]);
    json!({"type":"extension_ui_request","id":id.to_string(),"method":"select","title":title,"options":options})
}
