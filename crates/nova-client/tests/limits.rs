#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_client::Handler;
use nova_proto::{Envelope, ErrorCode, ExecCancel, ExecCommand, ExecRequest, Message, NodeLimits};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::mpsc;

fn request(line: &str, timeout: Option<u64>, cap: Option<u64>) -> Envelope {
    Envelope::new(
        "exec",
        "node",
        None,
        Message::ExecRequest(ExecRequest {
            command: ExecCommand::Shell { line: line.into() },
            cwd: None,
            env: BTreeMap::new(),
            stdin: false,
            timeout_secs: timeout,
            max_output_bytes: cap,
        }),
    )
}
fn cancel(target: &str) -> Envelope {
    Envelope::new(
        "cancel",
        "node",
        Some(target.into()),
        Message::ExecCancel(ExecCancel {}),
    )
}
async fn next_result(rx: &mut mpsc::Receiver<Envelope>) -> nova_proto::ExecResult {
    loop {
        match rx.recv().await.unwrap().message {
            Message::ExecResult(r) => return r,
            Message::Error(e) => panic!("unexpected error: {e:?}"),
            _ => {}
        }
    }
}
async fn pids(rx: &mut mpsc::Receiver<Envelope>) -> (u32, u32) {
    let mut bytes = Vec::new();
    loop {
        let e = rx.recv().await.unwrap();
        if let Message::ExecStream(s) = e.message {
            bytes.extend(STANDARD.decode(s.chunk).unwrap());
        }
        if bytes.iter().filter(|&&b| b == b'\n').count() >= 2 {
            break;
        }
    }
    let s = String::from_utf8(bytes).unwrap();
    let mut lines = s.lines();
    (
        lines.next().unwrap().parse().unwrap(),
        lines.next().unwrap().parse().unwrap(),
    )
}
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z')),
        _ => false,
    }
}
async fn eventually_gone(pid: u32) -> bool {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !gone(pid) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}
#[tokio::test]
async fn custom_limits_apply_defaults_clamp_above_max_and_reject_zero() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::with_limits("node", NodeLimits { default_timeout_secs: 1, max_timeout_secs: 2, default_max_output_bytes: 3, max_output_bytes: 5 }, tx);
        for (timeout, cap) in [(Some(0), None), (None, Some(0))] {
            h.handle(request("exit 0", timeout, cap)).await;
            assert!(matches!(rx.recv().await.unwrap().message, Message::Error(e) if e.code == ErrorCode::Invalid));
        }
        h.handle(request("printf 12345; sleep 30", None, None)).await;
        let mut bytes = Vec::new();
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecStream(s) => bytes.extend(STANDARD.decode(s.chunk).unwrap()),
                Message::ExecResult(r) => { assert_eq!(bytes, b"123"); assert!(r.truncated && r.timed_out); break; }
                e => panic!("unexpected {e:?}"),
            }
        }
        h.handle(request("printf 123456", None, Some(6))).await;
        let mut bytes = Vec::new();
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecStream(s) => bytes.extend(STANDARD.decode(s.chunk).unwrap()),
                Message::ExecResult(r) => { assert_eq!(bytes, b"12345"); assert!(r.truncated && !r.timed_out); assert_eq!(r.exit_code, Some(0)); break; }
                e => panic!("unexpected {e:?}"),
            }
        }
        let start = tokio::time::Instant::now();
        h.handle(request("sleep 30", Some(3), None)).await;
        let result = next_result(&mut rx).await;
        assert!(result.timed_out && !result.cancelled);
        assert!(start.elapsed() >= Duration::from_millis(1500));
        assert!(start.elapsed() < Duration::from_secs(3));
    }).await.unwrap();
}
#[tokio::test]
async fn cancel_group() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64); let h = Handler::new("node", tx);
        h.handle(request("echo $$; sleep 30 & echo $!; wait", None, None)).await;
        let (shell, grandchild) = pids(&mut rx).await;
        h.handle(cancel("exec")).await;
        let r = next_result(&mut rx).await;
        assert!(r.cancelled && !r.timed_out && r.signal.as_deref() == Some("SIGKILL"));
        assert!(eventually_gone(shell).await && eventually_gone(grandchild).await);
        h.handle(cancel("exec")).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::Error(e) if e.code == ErrorCode::NotFound));
    }).await.unwrap();
}
#[tokio::test]
async fn timeout_group() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request("echo $$; sleep 30 & echo $!; wait", Some(1), None))
            .await;
        let (shell, grandchild) = pids(&mut rx).await;
        let r = next_result(&mut rx).await;
        assert!(r.timed_out && !r.cancelled && r.signal.as_deref() == Some("SIGKILL"));
        assert!(eventually_gone(shell).await && eventually_gone(grandchild).await);
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn timeout_with_escaped_descendant() {
    let (tx, mut rx) = mpsc::channel(64);
    let h = Handler::new("node", tx);
    h.handle(request(
        "setsid sleep 30 & echo $!; sleep 30",
        Some(1),
        None,
    ))
    .await;
    let pid = loop {
        if let Message::ExecStream(s) = rx.recv().await.unwrap().message {
            break String::from_utf8(STANDARD.decode(s.chunk).unwrap())
                .unwrap()
                .trim()
                .parse::<i32>()
                .unwrap();
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(20), next_result(&mut rx)).await;
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).unwrap(),
        rustix::process::Signal::KILL,
    );
    let result = result.unwrap();
    assert!(result.timed_out && result.truncated);
}
#[tokio::test]
async fn timeout_after_group_disappears_preserves_exit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request("setsid sleep 3 & exit 7", Some(1), None))
            .await;
        let result = next_result(&mut rx).await;
        assert_eq!(result.exit_code, Some(7));
        assert_eq!(result.signal, None);
        assert!(result.timed_out && !result.cancelled);
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn timeout_after_leader_exit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request("sleep 30 & echo $!; exit 0", Some(1), None))
            .await;
        let pid = loop {
            if let Message::ExecStream(s) = rx.recv().await.unwrap().message {
                break String::from_utf8(STANDARD.decode(s.chunk).unwrap())
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .unwrap();
            }
        };
        let result = next_result(&mut rx).await;
        let dead = eventually_gone(pid).await;
        if !dead {
            let _ = rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid as i32).unwrap(),
                rustix::process::Signal::KILL,
            );
        }
        assert!(result.timed_out && !result.cancelled);
        assert!(dead, "background process survived timeout");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancel_after_leader_exit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request("sleep 30 & echo $!; exit 0", Some(10), None))
            .await;
        let pid = loop {
            if let Message::ExecStream(s) = rx.recv().await.unwrap().message {
                break String::from_utf8(STANDARD.decode(s.chunk).unwrap())
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .unwrap();
            }
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        h.handle(cancel("exec")).await;
        let result = next_result(&mut rx).await;
        let dead = eventually_gone(pid).await;
        if !dead {
            let _ = rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid as i32).unwrap(),
                rustix::process::Signal::KILL,
            );
        }
        assert!(result.cancelled && !result.timed_out);
        assert!(dead, "background process survived cancellation");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slow_output_after_leader_exit() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request(
            "(for i in 1 2 3; do echo x; sleep 1.5; done) & exit 0",
            Some(10),
            None,
        ))
        .await;
        let mut bytes = Vec::new();
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecStream(s) => bytes.extend(STANDARD.decode(s.chunk).unwrap()),
                Message::ExecResult(r) => {
                    assert_eq!(bytes, b"x\nx\nx\n");
                    assert!(!r.truncated && !r.timed_out && !r.cancelled);
                    assert_eq!(r.exit_code, Some(0));
                    break;
                }
                e => panic!("unexpected {e:?}"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn combined_output_cap() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(request(
            "printf 12345; printf abcdef >&2; exit 7",
            None,
            Some(8),
        ))
        .await;
        let mut bytes = 0;
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecStream(s) => bytes += STANDARD.decode(s.chunk).unwrap().len(),
                Message::ExecResult(r) => {
                    assert_eq!(bytes, 8);
                    assert!(r.truncated);
                    assert_eq!(r.exit_code, Some(7));
                    break;
                }
                e => panic!("unexpected {e:?}"),
            }
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn unknown_cancel() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let h = Handler::new("node", tx);
        h.handle(cancel("missing")).await;
        let e = rx.recv().await.unwrap();
        assert_eq!(e.r#ref.as_deref(), Some("cancel"));
        assert!(matches!(e.message, Message::Error(e) if e.code == ErrorCode::NotFound));
    })
    .await
    .unwrap();
}
