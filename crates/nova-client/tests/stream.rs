#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_client::Handler;
use nova_proto::{
    Envelope, ErrorCode, ExecCancel, ExecCommand, ExecRequest, ExecStdin, Message, StreamKind,
};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::mpsc;

fn request(line: &str, stdin: bool) -> Envelope {
    Envelope::new(
        "exec",
        "node",
        None,
        Message::ExecRequest(ExecRequest {
            command: ExecCommand::Shell { line: line.into() },
            cwd: None,
            env: BTreeMap::new(),
            stdin,
            timeout_secs: None,
            max_output_bytes: None,
        }),
    )
}
fn input(target: &str, chunk: &[u8], eof: bool) -> Envelope {
    Envelope::new(
        "stdin",
        "node",
        Some(target.into()),
        Message::ExecStdin(ExecStdin {
            chunk: STANDARD.encode(chunk),
            eof,
        }),
    )
}
async fn collect(rx: &mut mpsc::Receiver<Envelope>) -> Vec<Envelope> {
    let mut replies = Vec::new();
    loop {
        let e = rx.recv().await.unwrap();
        let done = matches!(e.message, Message::ExecResult(_) | Message::Error(_));
        replies.push(e);
        if done {
            return replies;
        }
    }
}
fn output(replies: &[Envelope], kind: StreamKind) -> Vec<u8> {
    let mut data = Vec::new();
    let mut seq = 0;
    for e in replies {
        assert_eq!(e.r#ref.as_deref(), Some("exec"));
        if let Message::ExecStream(s) = &e.message {
            if s.stream == kind {
                assert_eq!(s.seq, seq);
                seq += 1;
                data.extend(STANDARD.decode(&s.chunk).unwrap());
            }
        }
    }
    assert!(
        matches!(replies.last().unwrap().message, Message::ExecResult(ref r) if r.exit_code == Some(0))
    );
    data
}
#[tokio::test]
async fn streams_output_before_result() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler
            .handle(request("echo out; echo err 1>&2; echo out2", false))
            .await;
        let replies = collect(&mut rx).await;
        assert_eq!(output(&replies, StreamKind::Stdout), b"out\nout2\n");
        assert_eq!(output(&replies, StreamKind::Stderr), b"err\n");
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn large_output_reassembles() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler
            .handle(request("head -c 700000 /dev/zero", false))
            .await;
        let replies = collect(&mut rx).await;
        assert!(
            replies
                .iter()
                .filter(|e| matches!(e.message, Message::ExecStream(_)))
                .count()
                > 1
        );
        assert_eq!(output(&replies, StreamKind::Stdout), vec![0; 700000]);
        assert!(output(&replies, StreamKind::Stderr).is_empty());
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn stdin_eof_and_finished_request() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("cat", true)).await;
        handler.handle(input("exec", b"hello ", false)).await;
        handler.handle(input("exec", b"world\n", true)).await;
        let replies = collect(&mut rx).await;
        assert_eq!(output(&replies, StreamKind::Stdout), b"hello world\n");
        assert!(output(&replies, StreamKind::Stderr).is_empty());
        handler.handle(input("exec", b"late", false)).await;
        let e = rx.recv().await.unwrap();
        assert_eq!(e.r#ref.as_deref(), Some("stdin"));
        assert!(matches!(e.message, Message::Error(e) if e.code == ErrorCode::NotFound));
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn blocked_stdin_does_not_block_cancel() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("sleep 30", true)).await;
        for _ in 0..4 {
            tokio::time::timeout(
                Duration::from_secs(1),
                handler.handle(input("exec", &[0; 65536], false)),
            )
            .await
            .unwrap();
        }
        handler
            .handle(Envelope::new(
                "cancel",
                "node",
                Some("exec".into()),
                Message::ExecCancel(ExecCancel {}),
            ))
            .await;
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecResult(r) => {
                    assert!(r.cancelled);
                    break;
                }
                Message::Error(e) => assert_eq!(e.code, ErrorCode::NotFound),
                other => panic!("unexpected reply: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn duplicate_id_is_distinguishable_from_command_failure() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("sleep 30", false)).await;
        handler.handle(request("exit 1", false)).await;
        let reply = rx.recv().await.unwrap();
        assert_eq!(reply.r#ref.as_deref(), Some("exec"));
        assert!(matches!(reply.message, Message::Error(e) if e.code == ErrorCode::Busy && e.message == "duplicate request id" && e.r#ref.as_deref() == Some("exec")));
        handler.handle(Envelope::new("cancel", "node", Some("exec".into()), Message::ExecCancel(ExecCancel {}))).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::ExecResult(r) if r.cancelled));
    }).await.unwrap();
}
#[tokio::test]
async fn full_stdin_queue_returns_busy() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("sleep 30", true)).await;
        for _ in 0..20 {
            tokio::time::timeout(Duration::from_secs(1), handler.handle(input("exec", &[0; 65536], false))).await.unwrap();
        }
        assert!(matches!(rx.recv().await.unwrap().message, Message::Error(e) if e.code == ErrorCode::Busy));
        handler.handle(Envelope::new("cancel", "node", Some("exec".into()), Message::ExecCancel(ExecCancel {}))).await;
        loop {
            match rx.recv().await.unwrap().message {
                Message::ExecResult(r) => { assert!(r.cancelled); break; }
                Message::Error(e) => assert!(matches!(e.code, ErrorCode::Busy | ErrorCode::NotFound)),
                other => panic!("unexpected reply: {other:?}"),
            }
        }
    }).await.unwrap();
}
#[tokio::test]
async fn closed_pipe_reports_each_accepted_input() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("exec 0<&-; echo ready; sleep 5", true)).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::ExecStream(_)));
        for id in ["stdin-1", "stdin-2"] {
            let mut item = input("exec", b"data", false);
            item.id = id.into();
            handler.handle(item).await;
        }
        for id in ["stdin-1", "stdin-2"] {
            let reply = rx.recv().await.unwrap();
            assert_eq!(reply.r#ref.as_deref(), Some(id));
            assert!(matches!(reply.message, Message::Error(ref error) if error.code == ErrorCode::Internal && error.r#ref.as_deref() == Some(id)));
        }
    }).await.unwrap();
}

#[tokio::test]
async fn cancelled_command_reports_queued_input() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(request("sleep 30", true)).await;
        for id in ["stdin-1", "stdin-2"] {
            let mut item = input("exec", &[0; 65536], false);
            item.id = id.into();
            handler.handle(item).await;
        }
        handler
            .handle(Envelope::new(
                "cancel",
                "node",
                Some("exec".into()),
                Message::ExecCancel(ExecCancel {}),
            ))
            .await;
        let mut errors = Vec::new();
        let mut cancelled = false;
        while errors.len() < 2 || !cancelled {
            let reply = rx.recv().await.unwrap();
            match reply.message {
                Message::Error(error) => {
                    assert_eq!(error.code, ErrorCode::NotFound);
                    assert_eq!(error.message, "command finished");
                    assert_eq!(reply.r#ref, error.r#ref);
                    errors.push(reply.r#ref.unwrap());
                }
                Message::ExecResult(result) => {
                    assert!(result.cancelled);
                    cancelled = true;
                }
                other => panic!("unexpected reply: {other:?}"),
            }
        }
        errors.sort();
        assert_eq!(errors, ["stdin-1", "stdin-2"]);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancel_during_pending_result_is_not_silently_lost() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(1);
        let h = Handler::new("node", tx);
        h.handle(request("printf x", false)).await;
        while rx.is_empty() {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;

        let cancel = Envelope::new(
            "late",
            "node",
            Some("exec".into()),
            Message::ExecCancel(ExecCancel {}),
        );
        let (_, (result, rejected)) = tokio::join!(h.handle(cancel), async {
            let mut result = None;
            let mut rejected = false;
            while let Ok(Some(e)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
                match e.message {
                    Message::ExecStream(_) => {}
                    Message::ExecResult(r) => result = Some(r),
                    Message::Error(err) => {
                        assert_eq!(e.r#ref.as_deref(), Some("late"));
                        assert_eq!(err.r#ref, e.r#ref);
                        assert_eq!(err.code, ErrorCode::NotFound);
                        rejected = true;
                    }
                    other => panic!("unexpected {other:?}"),
                }
                if result.is_some() && rejected {
                    break;
                }
            }
            (result.unwrap(), rejected)
        });
        assert!(result.cancelled || rejected, "cancel silently lost");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reports_actual_termination_signal_name() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(4);
        let h = Handler::new("node", tx);
        h.handle(request("kill -TERM $$", false)).await;
        let Message::ExecResult(r) = rx.recv().await.unwrap().message else {
            panic!("expected exec.result");
        };
        assert_eq!(r.signal.as_deref(), Some("SIGTERM"));
        assert_eq!(r.exit_code, None);
        assert!(!r.cancelled && !r.timed_out);
    })
    .await
    .unwrap();
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[tokio::test]
async fn linux_signal_names() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(4);
        let h = Handler::new("node", tx);
        for (number, name) in [(29, "SIGIO"), (30, "SIGPWR")] {
            h.handle(request(&format!("kill -{number} $$"), false))
                .await;
            let Message::ExecResult(r) = rx.recv().await.unwrap().message else {
                panic!("expected exec.result");
            };
            assert_eq!(r.signal.as_deref(), Some(name));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unknown_stdin_is_not_found() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(64);
        let handler = Handler::new("node", tx);
        handler.handle(input("missing", b"", true)).await;
        let e = rx.recv().await.unwrap();
        assert_eq!(e.r#ref.as_deref(), Some("stdin"));
        assert!(matches!(e.message, Message::Error(e) if e.code == ErrorCode::NotFound));
    })
    .await
    .unwrap();
}
