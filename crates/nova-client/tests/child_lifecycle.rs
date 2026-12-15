#![cfg(target_os = "linux")]
use nova_client::child::{ChildRelay, ChildSpec};
use nova_proto::{Envelope, ExecCommand, ExecRequest, Message};
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout, Instant},
};

fn start(script: &str) -> (ChildRelay, mpsc::Receiver<Envelope>) {
    let (tx, rx) = mpsc::channel(8);
    let spec = ChildSpec {
        child_id: "parent/wsl".into(),
        program: PathBuf::from("sh"),
        args: vec!["-c".into(), script.into()],
    };
    (ChildRelay::start(spec, tx).unwrap(), rx)
}
const PID: &str = "printf '{\"v\":1,\"id\":\"pid\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":%s}}\\n' $$; ";
async fn pid(rx: &mut mpsc::Receiver<Envelope>) -> u32 {
    match rx.recv().await.unwrap().message {
        Message::Heartbeat(h) => h.timestamp_ms as u32,
        _ => panic!("expected pid"),
    }
}
async fn gone(pid: u32) {
    timeout(Duration::from_secs(3), async {
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child still alive");
}
#[tokio::test]
async fn forced_shutdown_and_drop_kill_child() {
    timeout(Duration::from_secs(20), async {
        let (relay, mut rx) = start(&format!("{PID} exec cat >/dev/null"));
        let child_pid = pid(&mut rx).await;
        relay.shutdown().await;
        gone(child_pid).await;
        let script = format!("{PID} trap '' TERM; while :; do :; done");
        let (relay, mut rx) = start(&script);
        let child_pid = pid(&mut rx).await;
        let started = Instant::now();
        relay.shutdown().await;
        assert!(started.elapsed() < Duration::from_secs(4));
        gone(child_pid).await;
        let (relay, mut rx) = start(&script);
        let child_pid = pid(&mut rx).await;
        drop(relay);
        gone(child_pid).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn old_reader_cannot_forward_after_restart() {
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(1);
        let script = "printf '%s\\n' '{\"v\":1,\"id\":\"first\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}' '{\"v\":1,\"id\":\"stale\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'";
        let spec = ChildSpec { child_id: "parent/wsl".into(), program: "sh".into(), args: vec!["-c".into(), script.into()] };
        let relay = ChildRelay::start_with_backoff(spec, tx, Duration::from_millis(300), Duration::from_millis(300), Duration::from_secs(60)).unwrap();
        sleep(Duration::from_millis(550)).await;
        assert_eq!(rx.recv().await.unwrap().id, "first");
        assert_eq!(rx.recv().await.unwrap().id, "first");
        relay.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn exit_clears_inventory_until_next_generation() {
    timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(16);
        let relay = ChildRelay::start_with_backoff(
            ChildSpec {
                child_id: "parent/wsl".into(),
                program: env!("CARGO_BIN_EXE_nova-client").into(),
                args: vec!["run".into(), "--stdio".into()],
            },
            tx,
            Duration::from_secs(3),
            Duration::from_secs(3),
            Duration::from_secs(60),
        )
        .unwrap();
        assert!(matches!(
            rx.recv().await.unwrap().message,
            Message::InventoryReport(_)
        ));
        assert!(relay.last_inventory().is_some());
        relay.restart();
        timeout(Duration::from_secs(2), async {
            while relay.is_running() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(relay.last_inventory().is_none());
        assert!(matches!(
            rx.recv().await.unwrap().message,
            Message::InventoryReport(_)
        ));
        assert!(relay.last_inventory().is_some());
        relay.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn child_exit_fails_unfinished_request() {
    timeout(Duration::from_secs(20), async {
        let (relay, mut rx) = start(&format!("{PID} read line; exit 0"));
        pid(&mut rx).await;
        let request = Envelope::new(
            "unfinished",
            "parent/wsl",
            None,
            Message::FsList(nova_proto::FsList { path: ".".into() }),
        );
        relay.send(&request).await.unwrap();
        let reply = timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.node, "parent/wsl");
        assert_eq!(reply.r#ref.as_deref(), Some("unfinished"));
        let Message::Error(error) = reply.message else {
            panic!("expected error")
        };
        assert_eq!(error.r#ref.as_deref(), Some("unfinished"));
        assert_eq!(error.code, nova_proto::ErrorCode::Offline);
        assert_eq!(error.message, "child wsl exited");
        relay.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn broken_pipe_reports_exit_not_timeout() {
    timeout(Duration::from_secs(20), async {
        let (relay, mut rx) = start(&format!("exec 0<&-; {PID} exec sleep 10"));
        pid(&mut rx).await;
        let request = Envelope::new(
            "broken",
            "parent/wsl",
            None,
            Message::FsList(nova_proto::FsList { path: ".".into() }),
        );
        relay.send(&request).await.unwrap();
        let reply = rx.recv().await.unwrap();
        assert_eq!(reply.r#ref.as_deref(), Some("broken"));
        let Message::Error(error) = reply.message else {
            panic!("expected error")
        };
        assert_eq!(error.code, nova_proto::ErrorCode::Offline);
        assert_eq!(error.message, "child wsl exited");
        relay.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn final_unterminated_line_is_forwarded() {
    timeout(Duration::from_secs(20), async {
        let (relay, mut rx) = start("printf '%s' '{\"v\":1,\"id\":\"final\",\"node\":\"x\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":1}}'");
        let reply = timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert_eq!(reply.id, "final");
        assert_eq!(reply.node, "parent/wsl");
        assert!(matches!(reply.message, Message::Heartbeat(_)));
        relay.shutdown().await;
    }).await.unwrap();
}

#[tokio::test]
async fn oversized_stdout_resynchronizes() {
    timeout(Duration::from_secs(20), async {
        let script = format!(
            "head -c 2000000 /dev/zero | tr '\\0' x; printf '\\n'; {PID} exec cat >/dev/null"
        );
        let (relay, mut rx) = start(&script);
        assert!(pid(&mut rx).await > 0);
        relay.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_write_times_out_and_shutdown_is_bounded() {
    timeout(Duration::from_secs(20), async {
        let script = format!("{PID} while :; do :; done");
        let (relay, mut rx) = start(&script);
        let child_pid = pid(&mut rx).await;
        let env = Envelope::new(
            "x",
            "parent/wsl",
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Shell {
                    line: "x".repeat(2_000_000),
                },
                cwd: None,
                env: Default::default(),
                stdin: false,
                timeout_secs: None,
                max_output_bytes: None,
            }),
        );
        timeout(Duration::from_secs(1), relay.send(&env))
            .await
            .unwrap()
            .unwrap();
        sleep(Duration::from_millis(100)).await;
        for i in 0..64 {
            let mut queued = env.clone();
            queued.id = format!("queued-{i}");
            relay.send(&queued).await.unwrap();
        }
        assert!(matches!(
            relay.send(&env).await,
            Err(nova_client::child::ChildError::Full)
        ));
        let response = rx.recv().await.unwrap();
        assert_eq!(response.r#ref.as_deref(), Some("x"));
        let Message::Error(error) = response.message else {
            panic!("expected error")
        };
        assert_eq!(
            error.message,
            "child wsl did not accept the request in time"
        );
        for i in 0..64 {
            let response = rx.recv().await.unwrap();
            assert_eq!(
                response.r#ref.as_deref(),
                Some(format!("queued-{i}").as_str())
            );
            assert!(matches!(response.message, Message::Error(_)));
        }
        let new_pid = pid(&mut rx).await;
        assert_ne!(child_pid, new_pid);
        relay.shutdown().await;
        gone(child_pid).await;
    })
    .await
    .unwrap();
}
