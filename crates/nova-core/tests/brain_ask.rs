#![cfg(unix)]
use nova_core::{
    brain::client::BrainClient,
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::Store,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[path = "common/fake_bwrap.rs"]
mod fake_bwrap;

async fn request(dir: &std::path::Path, value: Value) -> Vec<Value> {
    let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock"))
        .await
        .unwrap();
    socket
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = BufReader::new(socket).lines();
    let mut result = Vec::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        result.push(serde_json::from_str(&line).unwrap());
    }
    result
}

#[tokio::test]
async fn compacting_brain_reports_starting_then_recovers() {
    fake_bwrap::install();
    use std::{fs, os::unix::fs::PermissionsExt};
    use nova_core::brain::BrainEnv;
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let env = BrainEnv::new(&dir);
        let launcher = env.launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *get_state*)
      if [ ! -f "$HOME/seen" ]; then
        touch "$HOME/seen"
        printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":true,"autoCompactionEnabled":true}}\n' "$id"
      else
        while [ ! -f "$HOME/release" ]; do sleep 0.05; done
        printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id"
      fi ;;
    *get_last_assistant_text*) printf '{"id":%s,"type":"response","success":true,"data":{"text":"ok"}}\n' "$id" ;;
    *prompt*) printf '{"id":%s,"type":"response","success":true,"data":{"disposition":"handled"}}\n' "$id" ;;
  esac
done
"##).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        while !env.root.join("seen").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        let response = request(&dir, json!({"id":1,"op":"brain.ask","message":"hello"})).await;
        assert_eq!(response, vec![json!({"id":1,"ok":false,"error":{"code":"unavailable","message":"brain is starting, try again in a moment"}})]);
        fs::write(env.root.join("release"), "").unwrap();
        while server.brain().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(request(&dir, json!({"id":2,"op":"brain.ask","message":"hello"})).await, vec![json!({"id":2,"ok":true,"event":"answer","text":"ok","aborted":false})]);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn crashing_brain_reports_failure_then_recovers() {
    fake_bwrap::install();
    use std::{fs, os::unix::fs::PermissionsExt};
    use nova_core::brain::BrainEnv;
    tokio::time::timeout(Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let env = BrainEnv::new(&dir);
        let launcher = env.launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, r##"#!/bin/sh
printf 'attempt\n' >> "$HOME/attempts"
count=$(wc -l < "$HOME/attempts")
if [ "$count" -le 3 ]; then exit 1; fi
if [ "$count" -gt 4 ]; then
  touch "$HOME/respawning"
  while [ ! -f "$HOME/restart_release" ]; do sleep 0.05; done
fi
while [ ! -f "$HOME/recover" ]; do sleep 0.05; done
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *get_state*) printf '{"id":%s,"type":"response","success":true,"data":{"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}}\n' "$id" ;;
    *get_last_assistant_text*) printf '{"id":%s,"type":"response","success":true,"data":{"text":"ok"}}\n' "$id" ;;
    *prompt*) printf '{"id":%s,"type":"response","success":true,"data":{"disposition":"handled"}}\n' "$id" ;;
    *crash*) exit 1 ;;
  esac
done
"##).unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        while fs::read_to_string(env.root.join("attempts")).map(|s| s.lines().count()).unwrap_or(0) < 4 { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(request(&dir, json!({"id":1,"op":"brain.ask","message":"hello"})).await, vec![json!({"id":1,"ok":false,"error":{"code":"unavailable","message":"brain keeps failing to start; check the nova-core journal"}})]);
        fs::write(env.root.join("recover"), "").unwrap();
        while server.brain().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(request(&dir, json!({"id":2,"op":"brain.ask","message":"hello"})).await, vec![json!({"id":2,"ok":true,"event":"answer","text":"ok","aborted":false})]);
        let _ = server.brain().unwrap().command(json!({"type":"crash"})).await;
        while server.brain().is_some() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert_eq!(request(&dir, json!({"id":3,"op":"brain.ask","message":"hello"})).await, vec![json!({"id":3,"ok":false,"error":{"code":"unavailable","message":"brain is starting, try again in a moment"}})]);
        while !env.root.join("respawning").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
        assert!(server.brain().is_none());
        fs::write(env.root.join("restart_release"), "").unwrap();
        while server.brain().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn brain_ask_socket() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let response = request(&dir, json!({"id":1,"op":"brain.ask","message":"hello"})).await;
        assert_eq!(response, vec![json!({"id":1,"ok":false,"error":{"code":"unavailable","message":"brain is not running (run nova-core brain setup)"}})]);
        let response = request(&dir, json!({"id":2,"op":"brain.ask","message":""})).await;
        assert_eq!(response[0]["error"]["code"], "invalid");
        let (client, fake) = tokio::io::duplex(8192);
        let (r,w) = tokio::io::split(client);
        server.set_brain_for_test(BrainClient::new(r,w));
        tokio::spawn(async move {
            let (r,mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(prompt["message"].as_str().unwrap().starts_with("secret message\n\n[Nota interna de Nova] Ahora: "));
            for value in [json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), json!({"type":"tool_execution_start","toolName":"search"}), json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hel"}}), json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"lo"}}), json!({"type":"agent_settled","aborted":false})] { w.write_all(format!("{value}\n").as_bytes()).await.unwrap(); }
            let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(last["type"], "get_last_assistant_text");
            w.write_all(format!("{}\n",json!({"type":"response","id":last["id"],"success":true,"data":{"text":"hello"}})).as_bytes()).await.unwrap();
        });
        let response = request(&dir, json!({"id":3,"op":"brain.ask","message":"secret message","actor":"mcp"})).await;
        assert_eq!(response, vec![json!({"id":3,"event":"tool","name":"search"}),json!({"id":3,"event":"text","delta":"hel"}),json!({"id":3,"event":"text","delta":"lo"}),json!({"id":3,"ok":true,"event":"answer","text":"hello","aborted":false})]);
        let audit = store.list_audit().unwrap();
        let last = audit.last().unwrap();
        assert_eq!(last.actor, "mcp");
        assert_eq!(last.action, "brain.ask");
        assert_eq!(last.outcome, "ok");
        assert_eq!(serde_json::from_str::<Value>(&last.params_json).unwrap(), json!({"message_sha256":"bb0b57005f01018b","chars":14}));
        assert!(!last.params_json.contains("secret message"));
        let (client, fake) = tokio::io::duplex(8192);
        let (r,w) = tokio::io::split(client);
        server.set_brain_for_test(BrainClient::new(r,w));
        let _fake = fake;
        let response = request(&dir, json!({"id":4,"op":"brain.ask","message":"wait","timeout_secs":1})).await;
        assert_eq!(response, vec![json!({"id":4,"ok":false,"error":{"code":"timeout","message":"brain operation timed out"}})]);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn brain_ask_reports_model_error() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        server.set_brain_for_test(BrainClient::new(r, w));
        let task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for event in [json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}}), json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"Codex error: unsupported model"}}), json!({"type":"agent_settled","aborted":false})] {
                w.write_all(format!("{event}\n").as_bytes()).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        assert_eq!(request(&dir, json!({"id":9,"op":"brain.ask","message":"hello"})).await, vec![json!({"id":9,"ok":false,"error":{"code":"model","message":"Codex error: unsupported model"}})]);
        task.await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn brain_limits_and_non_brain_read_limit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let (client, fake) = tokio::io::duplex(100_000);
        let (r, w) = tokio::io::split(client);
        server.set_brain_for_test(BrainClient::new(r, w));
        let task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let message = prompt["message"].as_str().unwrap();
            assert_eq!(message.split_once("\n\n[Nota interna de Nova] Ahora: ").unwrap().0.len(), 48 * 1024);
            w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"handled"}})).as_bytes()).await.unwrap();
            let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"ok"}})).as_bytes()).await.unwrap();
        });
        assert_eq!(request(&dir, json!({"id":1,"op":"brain.ask","message":"x".repeat(48 * 1024)})).await, vec![json!({"id":1,"ok":true,"event":"answer","text":"ok","aborted":false})]);
        task.await.unwrap();
        assert_eq!(request(&dir, json!({"id":2,"op":"brain.ask","message":"x".repeat(48 * 1024 + 1)})).await, vec![json!({"id":2,"ok":false,"error":{"code":"invalid","message":"message too large (max 49152 bytes)"}})]);
        assert_eq!(request(&dir, json!({"id":3,"op":"brain.ask","message":"x","timeout_secs":1801})).await, vec![json!({"id":3,"ok":false,"error":{"code":"invalid","message":"invalid message or timeout_secs"}})]);
        let mut socket = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
        socket.write_all(&vec![b'x'; 65_538]).await.unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), BufReader::new(socket).read_line(&mut line)).await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"id":null,"ok":false,"error":{"code":"invalid","message":"request too large"}}));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn queued_brain_ask_timeout_does_not_abort_active_ask() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let (client, fake) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        server.set_brain_for_test(BrainClient::new(r, w));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let fake_task = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(fake);
            let mut lines = BufReader::new(r).lines();
            let prompt: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert!(prompt["message"].as_str().unwrap().starts_with("first\n\n[Nota interna de Nova] Ahora: "));
            w.write_all(format!("{}\n", json!({"type":"response","id":prompt["id"],"success":true,"data":{"disposition":"started"}})).as_bytes()).await.unwrap();
            started_tx.send(()).unwrap();
            finish_rx.await.unwrap();
            w.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n").await.unwrap();
            let last: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(last["type"], "get_last_assistant_text");
            w.write_all(format!("{}\n", json!({"type":"response","id":last["id"],"success":true,"data":{"text":"done"}})).as_bytes()).await.unwrap();
        });
        let first_dir = dir.clone();
        let first = tokio::spawn(async move { request(&first_dir, json!({"id":1,"op":"brain.ask","message":"first","timeout_secs":10})).await });
        started_rx.await.unwrap();
        let second = tokio::time::timeout(Duration::from_secs(3), request(&dir, json!({"id":2,"op":"brain.ask","message":"second","timeout_secs":1}))).await.unwrap();
        assert_eq!(second, vec![json!({"id":2,"ok":false,"error":{"code":"timeout","message":"brain operation timed out"}})]);
        finish_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap(), vec![json!({"id":1,"ok":true,"event":"answer","text":"done","aborted":false})]);
        fake_task.await.unwrap();
        server.shutdown().await;
    }).await.unwrap();
}
