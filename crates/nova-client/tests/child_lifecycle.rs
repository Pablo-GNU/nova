#![cfg(target_os = "linux")]
use nova_client::child::{ChildError, ChildRelay, ChildSpec};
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
        assert!(matches!(relay.send(&env).await, Err(ChildError::Timeout)));
        relay.shutdown().await;
        gone(child_pid).await;
    })
    .await
    .unwrap();
}
