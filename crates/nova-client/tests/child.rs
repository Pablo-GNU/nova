#![cfg(unix)]
use nova_client::child::{ChildError, ChildRelay, ChildSpec};
use nova_proto::{Envelope, ExecCommand, ExecRequest, Message};
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

fn spec(program: &str, args: &[&str]) -> ChildSpec {
    ChildSpec {
        child_id: "parent/wsl".into(),
        program: PathBuf::from(program),
        args: args.iter().map(|s| s.to_string()).collect(),
    }
}
async fn wait_for(mut condition: impl FnMut() -> bool) {
    while !condition() {
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn real_child_inventory_exec_and_shutdown() {
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(32);
        let relay = ChildRelay::start(
            spec(env!("CARGO_BIN_EXE_nova-client"), &["run", "--stdio"]),
            tx,
        )
        .unwrap();
        let inventory = rx.recv().await.unwrap();
        assert_eq!(inventory.node, "parent/wsl");
        assert!(matches!(inventory.message, Message::InventoryReport(_)));
        assert_eq!(relay.last_inventory(), Some(inventory));
        let env = Envelope::new(
            "request",
            "parent/wsl",
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Shell {
                    line: "echo hi; exit 3".into(),
                },
                cwd: None,
                env: Default::default(),
                stdin: false,
                timeout_secs: None,
                max_output_bytes: None,
            }),
        );
        relay.send(&env).await.unwrap();
        let mut stream = false;
        loop {
            let response = rx.recv().await.unwrap();
            assert_eq!(response.node, "parent/wsl");
            match response.message {
                Message::ExecStream(_) => stream = true,
                Message::ExecResult(result) => {
                    assert_eq!(result.exit_code, Some(3));
                    break;
                }
                _ => {}
            }
        }
        assert!(stream);
        relay.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn malformed_rewrite_restart_and_shutdown() {
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(32);
        let script = "echo bad; echo '{\"v\":1,\"id\":\"x\",\"node\":\"spoof\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'; sleep 0.2";
        let relay = ChildRelay::start_with_backoff(spec("sh", &["-c", script]), tx, Duration::from_millis(400), Duration::from_secs(1), Duration::from_secs(1)).unwrap();
        let response = rx.recv().await.unwrap();
        assert_eq!(response.node, "parent/wsl");
        assert!(matches!(response.message, Message::Heartbeat(_)));
        wait_for(|| !relay.is_running()).await;
        assert!(matches!(relay.send(&response).await, Err(ChildError::NotRunning)));
        wait_for(|| relay.is_running()).await;
        relay.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn malformed_diagnostics_include_decode_errors() {
    if std::env::var_os("NOVA_CHILD_DIAGNOSTIC_TEST").is_some() {
        timeout(Duration::from_secs(20), async {
            let (tx, mut rx) = mpsc::channel(8);
            let script = "printf '\\377\\nnot-json\\n'; printf '%s\\n' '{\"v\":1,\"id\":\"ok\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'; exec cat >/dev/null";
            let relay = ChildRelay::start(spec("sh", &["-c", script]), tx).unwrap();
            assert_eq!(rx.recv().await.unwrap().id, "ok");
            relay.shutdown().await;
        }).await.unwrap();
    } else {
        let output = timeout(
            Duration::from_secs(20),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "malformed_diagnostics_include_decode_errors",
                    "--nocapture",
                ])
                .env("NOVA_CHILD_DIAGNOSTIC_TEST", "1")
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("malformed envelope: invalid utf-8"),
            "{stderr}"
        );
        assert!(
            stderr.contains("malformed envelope: ")
                && stderr
                    .lines()
                    .any(|line| line.contains("malformed envelope:") && !line.contains("utf-8")),
            "{stderr}"
        );
    }
}

#[tokio::test]
async fn invalid_ids_are_rejected() {
    let (tx, _) = mpsc::channel(1);
    for id in ["parent/", "parent/BAD", "parent/a/b", "/wsl", "parent"] {
        let mut s = spec("sh", &[]);
        s.child_id = id.into();
        assert!(ChildRelay::start(s, tx.clone()).is_err(), "{id}");
    }
}

#[tokio::test]
async fn child_secret_messages_are_discarded() {
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(8);
        let script = "echo '{\"v\":1,\"id\":\"s1\",\"node\":\"x\",\"type\":\"control.secret.upsert\",\"payload\":{\"create\":true,\"name\":\"A\",\"value\":\"secret\",\"destinations\":[]}}'; echo '{\"v\":1,\"id\":\"s2\",\"node\":\"x\",\"type\":\"control.secret.changed\",\"payload\":{\"secrets\":[]}}'; echo '{\"v\":1,\"id\":\"ok\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'; exec cat >/dev/null";
        let relay = ChildRelay::start(spec("sh", &["-c", script]), tx).unwrap();
        let response = rx.recv().await.unwrap();
        assert_eq!(response.id, "ok");
        let secret = nova_proto::Envelope::new("x", "parent/wsl", None, nova_proto::Message::ControlSecretChanged(nova_proto::ControlSecretChanged { secrets: vec![] }));
        assert!(relay.send(&secret).await.is_err());
        relay.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn child_renewal_messages_are_discarded() {
    if std::env::var_os("NOVA_CHILD_RENEWAL_TEST").is_none() {
        let output = timeout(Duration::from_secs(20), tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_renewal_messages_are_discarded", "--nocapture"])
            .env("NOVA_CHILD_RENEWAL_TEST", "1").output()).await.unwrap().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().collect::<Vec<_>>(), ["child parent/wsl: cert.renew", "child parent/wsl: cert.renew.result"]);
        return;
    }
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(8);
        let script = "echo '{\"v\":1,\"id\":\"r1\",\"node\":\"x\",\"type\":\"cert.renew\",\"payload\":{\"csr\":\"aa\",\"nonce\":\"secret\"}}'; echo '{\"v\":1,\"id\":\"r2\",\"node\":\"x\",\"type\":\"cert.renew.result\",\"payload\":{\"bundle\":\"secret\"}}'; echo '{\"v\":1,\"id\":\"ok\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'; exec cat >/dev/null";
        let relay = ChildRelay::start(spec("sh", &["-c", script]), tx).unwrap();
        let response = rx.recv().await.unwrap();
        assert_eq!(response.id, "ok");
        assert_eq!(response.node, "parent/wsl");
        assert!(matches!(response.message, Message::Heartbeat(_)));
        relay.shutdown().await;
    }).await.unwrap();
}
