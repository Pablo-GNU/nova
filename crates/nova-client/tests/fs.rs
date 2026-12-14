use base64::{engine::general_purpose::STANDARD, Engine};
use nova_client::Handler as RealHandler;
struct Handler {
    inner: RealHandler,
    rx: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Envelope>>,
}
impl Handler {
    fn new(node: &str) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Self {
            inner: RealHandler::new(node, tx),
            rx: tokio::sync::Mutex::new(rx),
        }
    }
    fn with_idle_timeout(node: &str, idle: Duration) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Self {
            inner: RealHandler::with_idle_timeout(node, idle, tx),
            rx: tokio::sync::Mutex::new(rx),
        }
    }
    async fn handle(&self, envelope: Envelope) -> Vec<Envelope> {
        self.inner.handle(envelope).await;
        let mut rx = self.rx.lock().await;
        let mut result = Vec::new();
        loop {
            let e = rx.recv().await.unwrap();
            let done = matches!(&e.message, Message::Error(_) | Message::ExecResult(_))
                || matches!(&e.message, Message::FsResult(r) if r.last);
            result.push(e);
            if done {
                return result;
            }
        }
    }
}

use nova_proto::{
    decode_frame, Envelope, ErrorCode, FsList, FsMkdir, FsRead, FsWrite, Message, WriteMode,
};
use std::time::Duration;

fn request(message: Message) -> Envelope {
    Envelope::new("request", "node", None, message)
}
fn path(p: &std::path::Path) -> String {
    p.to_str().unwrap().to_owned()
}
async fn run(message: Message) -> Vec<Envelope> {
    Handler::new("node").handle(request(message)).await
}
fn write(p: &std::path::Path, data: &[u8], mode: WriteMode, unix_mode: Option<u32>) -> Message {
    Message::FsWrite(FsWrite {
        path: path(p),
        data: STANDARD.encode(data),
        seq: 0,
        last: true,
        transfer: None,
        unix_mode,
        write_mode: mode,
    })
}
fn ok(v: &[Envelope]) {
    assert!(matches!(&v[0].message, Message::FsResult(_)));
    assert_eq!(v[0].r#ref.as_deref(), Some("request"));
}

#[tokio::test]
async fn concurrent_list_during_large_chunked_write() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let dir = tmp.path().join("list");
        std::fs::create_dir(&dir).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let h = RealHandler::new("node", tx);
        let data = vec![b'x'; 5 * 1024 * 1024];
        let chunks: Vec<_> = (0..3)
            .map(|i| {
                let mut message = chunk(&file, WriteMode::Create, i, i == 2, &data);
                if i == 2 {
                    message.id = "final".into();
                }
                message
            })
            .collect();
        h.handle(chunks[0].clone()).await;
        assert!(matches!(
            rx.recv().await.unwrap().message,
            Message::FsResult(_)
        ));
        let writer_handler = h.clone();
        let writer = tokio::spawn(async move {
            for message in chunks.into_iter().skip(1) {
                writer_handler.handle(message).await;
            }
        });
        tokio::task::yield_now().await;
        let mut list = request(Message::FsList(FsList { path: path(&dir) }));
        list.id = "list".into();
        tokio::time::timeout(Duration::from_secs(1), async {
            h.handle(list).await;
            loop {
                let response = rx.recv().await.unwrap();
                assert!(matches!(response.message, Message::FsResult(_)));
                if response.r#ref.as_deref() == Some("list") {
                    break;
                }
                assert_ne!(
                    response.r#ref.as_deref(),
                    Some("final"),
                    "final result arrived before list"
                );
            }
        })
        .await
        .unwrap();
        assert!(!writer.is_finished(), "final write completed before list");
        writer.await.unwrap();
        assert_eq!(std::fs::metadata(file).unwrap().len(), 15 * 1024 * 1024);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn filesystem_roundtrip() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("dir");
        ok(&run(Message::FsMkdir(FsMkdir {
            path: path(&dir),
            parents: false,
            unix_mode: Some(0o750),
        }))
        .await);
        let file = dir.join("file");
        ok(&run(write(&file, b"abc", WriteMode::Create, Some(0o640))).await);
        let fail = run(write(&file, b"bad", WriteMode::Create, None)).await;
        assert!(matches!(&fail[0].message, Message::Error(_)));
        assert_eq!(std::fs::read(&file).unwrap(), b"abc");
        ok(&run(write(&file, b"def", WriteMode::Append, None)).await);
        let chunks = run(Message::FsRead(FsRead {
            path: path(&file),
            offset: 1,
            length: 5,
        }))
        .await;
        let mut bytes = Vec::new();
        for (i, env) in chunks.iter().enumerate() {
            if let Message::FsResult(r) = &env.message {
                assert_eq!(r.seq, i as u64);
                assert_eq!(r.last, i + 1 == chunks.len());
                bytes.extend(STANDARD.decode(r.data.as_ref().unwrap()).unwrap());
            } else {
                panic!("expected result");
            }
        }
        assert_eq!(bytes, b"bcdef");
        ok(&run(write(&file, b"x", WriteMode::Overwrite, None)).await);
        assert_eq!(std::fs::read(&file).unwrap(), b"x");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o640
            );
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
        let list = run(Message::FsList(FsList { path: path(&dir) })).await;
        if let Message::FsResult(r) = &list[0].message {
            assert!(r
                .entries
                .as_ref()
                .unwrap()
                .iter()
                .any(|e| e.name == "file" && e.kind == nova_proto::FsEntryKind::File));
        } else {
            panic!("expected list");
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn chunked_write_publishes_only_after_last() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let handler = Handler::new("node");
        let mut first = request(write(&file, b"abc", WriteMode::Create, None));
        first.id = "first".into();
        if let Message::FsWrite(w) = &mut first.message {
            w.last = false;
        }
        let response = handler.handle(first).await;
        assert!(matches!(response[0].message, Message::FsResult(_)));
        assert!(!file.exists());
        let mut next = request(write(&file, b"def", WriteMode::Create, None));
        if let Message::FsWrite(w) = &mut next.message {
            w.seq = 1;
            w.transfer = Some("first".into());
        }
        ok(&handler.handle(next).await);
        assert_eq!(std::fs::read(file).unwrap(), b"abcdef");
    })
    .await
    .unwrap();
}

fn chunk(p: &std::path::Path, mode: WriteMode, seq: u64, last: bool, data: &[u8]) -> Envelope {
    let mut e = request(write(p, data, mode, None));
    if seq == 0 {
        e.id = "first".into();
    }
    if let Message::FsWrite(w) = &mut e.message {
        w.seq = seq;
        w.last = last;
        w.transfer = (seq > 0).then(|| "first".into());
    }
    e
}

fn assert_invalid(v: &[Envelope]) {
    assert!(matches!(&v[0].message, Message::Error(e) if e.code == ErrorCode::Invalid));
}

#[tokio::test]
async fn staging_publish_modes_and_invalid_sequence() {
    tokio::time::timeout(Duration::from_secs(20), async {
        for mode in [WriteMode::Overwrite, WriteMode::Create, WriteMode::Append] {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("file");
            std::fs::write(&file, b"old").unwrap();
            let h = Handler::new("node");
            assert!(matches!(
                h.handle(chunk(&file, mode, 0, false, b"new")).await[0].message,
                Message::FsResult(_)
            ));
            assert_eq!(std::fs::read(&file).unwrap(), b"old");
            let response = h.handle(chunk(&file, mode, 1, true, b"!")).await;
            if mode == WriteMode::Create {
                assert_invalid(&response);
                assert_eq!(std::fs::read(&file).unwrap(), b"old");
            } else {
                ok(&response);
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    if mode == WriteMode::Append {
                        b"oldnew!".as_slice()
                    } else {
                        b"new!".as_slice()
                    }
                );
            }
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        }
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let h = Handler::new("node");
        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Create, 0, false, b"x"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Create, 2, true, b"y"))
                .await,
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Create, 1, true, b"y"))
                .await,
        );
        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Create, 0, false, b"x"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Append, 1, true, b"y"))
                .await,
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        assert!(!file.exists());
    })
    .await
    .unwrap();
}

async fn rejected_continuation_discards_transfer(case: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let other = tmp.path().join("other");
        std::fs::write(&file, b"original").unwrap();
        let h = Handler::new("node");
        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Overwrite, 0, false, b"staged"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read(&file).unwrap(), b"original");

        let mut next = chunk(&file, WriteMode::Overwrite, 1, true, b"more");
        if let Message::FsWrite(w) = &mut next.message {
            match case {
                "path" => w.path = path(&other),
                "mode" => w.unix_mode = Some(0o600),
                "base64" => w.data = "!invalid!".into(),
                _ => panic!("unknown case"),
            }
        }
        assert_invalid(&h.handle(next).await);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read(&file).unwrap(), b"original");
        assert!(!other.exists());
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Overwrite, 1, true, b"more"))
                .await,
        );

        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Overwrite, 0, false, b"fresh"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        ok(&h
            .handle(chunk(&file, WriteMode::Overwrite, 1, true, b"!"))
            .await);
        assert_eq!(std::fs::read(&file).unwrap(), b"fresh!");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn changed_path_discards_transfer() {
    rejected_continuation_discards_transfer("path").await;
}

#[tokio::test]
async fn changed_unix_mode_discards_transfer() {
    rejected_continuation_discards_transfer("mode").await;
}

#[tokio::test]
async fn invalid_base64_discards_transfer() {
    rejected_continuation_discards_transfer("base64").await;
}

#[tokio::test]
async fn duplicate_first_chunk_preserves_existing_transfer() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let h = Handler::new("node");
        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Create, 0, false, b"old"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Create, 0, false, b"new"))
                .await,
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        ok(&h
            .handle(chunk(&file, WriteMode::Create, 1, true, b"!"))
            .await);
        assert_eq!(std::fs::read(&file).unwrap(), b"old!");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn staged_size_and_transfer_count_limits() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let h = Handler::new("node");
        let data = vec![b'x'; 16 * 1024 * 1024];
        assert!(matches!(h.handle(chunk(&file, WriteMode::Create, 0, false, &data)).await[0].message, Message::FsResult(_)));
        assert_invalid(&h.handle(chunk(&file, WriteMode::Create, 1, true, b"x")).await);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        for i in 0..8 {
            let mut first = chunk(&file, WriteMode::Create, 0, false, b"x");
            first.id = format!("transfer-{i}");
            assert!(matches!(h.handle(first).await[0].message, Message::FsResult(_)));
        }
        let mut ninth = chunk(&file, WriteMode::Create, 0, false, b"x");
        ninth.id = "ninth".into();
        assert!(matches!(&h.handle(ninth).await[0].message, Message::Error(e) if e.code == ErrorCode::Busy));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 8);
    }).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn idle_transfer_expires_without_another_request() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let h = Handler::with_idle_timeout("node", Duration::from_secs(5));
        assert!(matches!(
            h.handle(chunk(&file, WriteMode::Create, 0, false, b"x"))
                .await[0]
                .message,
            Message::FsResult(_)
        ));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        tokio::time::advance(Duration::from_secs(6)).await;
        let dir = tmp.path().to_owned();
        tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while std::fs::read_dir(&dir).unwrap().count() != 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "transfer did not expire"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        })
        .await
        .unwrap();
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Create, 1, true, b"y"))
                .await,
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn expiry_rearms_after_several_chunks() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let h = Handler::with_idle_timeout("node", Duration::from_millis(300));
        for seq in 0..4 {
            assert!(matches!(
                h.handle(chunk(&file, WriteMode::Create, seq, false, b"x"))
                    .await[0]
                    .message,
                Message::FsResult(_)
            ));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_invalid(
            &h.handle(chunk(&file, WriteMode::Create, 4, true, b"x"))
                .await,
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn checked_out_fifo_append_returns_busy() {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("fifo");
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) { return; }
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let h = RealHandler::new("node", tx);
        h.handle(chunk(&fifo, WriteMode::Append, 0, false, b"x")).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::FsResult(_)));
        let writer = h.clone();
        let last = chunk(&fifo, WriteMode::Append, 1, true, b"y");
        let task = tokio::spawn(async move { writer.handle(last).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!task.is_finished());
        let mut probe = chunk(&fifo, WriteMode::Append, 1, true, b"z");
        probe.id = "probe".into();
        h.handle(probe).await;
        assert!(matches!(rx.recv().await.unwrap().message, Message::Error(e) if e.code == ErrorCode::Busy));
        let reader = std::thread::spawn(move || {
            let mut reader = std::fs::OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(fifo).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut buf = [0; 2];
            loop {
                match reader.read(&mut buf) {
                    Ok(2) => return buf,
                    Ok(0) | Err(_) => {},
                    other => panic!("unexpected read: {other:?}"),
                }
                assert!(std::time::Instant::now() < deadline, "FIFO writer did not unblock");
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        task.await.unwrap();
        assert_eq!(reader.join().unwrap(), *b"xy");
        assert!(matches!(rx.recv().await.unwrap().message, Message::Error(_) | Message::FsResult(_)));
    }).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_overwrite_must_not_replace_target() {
    use std::{fs, os::unix::fs::PermissionsExt};
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("target");
        fs::write(&file, b"old").unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).unwrap();
        let response = run(write(&file, b"new", WriteMode::Overwrite, None)).await;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let bytes = fs::read(&file).unwrap();
        match &response[0].message {
            Message::Error(e) => {
                assert_eq!(e.code, ErrorCode::Denied);
                assert_eq!(bytes, b"old");
            }
            Message::FsResult(_) => assert_eq!(bytes, b"new"),
            other => panic!("unexpected response: {other:?}"),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn refuses_before_action() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let mut env = request(write(&file, b"bad", WriteMode::Create, None));
        env.crit = Some(vec!["future".into()]);
        let replies = Handler::new("node").handle(env).await;
        assert!(
            matches!(&replies[0].message, Message::Error(e) if e.code == ErrorCode::Unsupported)
        );
        assert!(!file.exists());
        let unknown =
            decode_frame(r#"{"v":1,"id":"u","node":"node","type":"future","payload":{}}"#).unwrap();
        let replies = Handler::new("node").handle(unknown).await;
        assert!(
            matches!(&replies[0].message, Message::Error(e) if e.code == ErrorCode::Unsupported)
        );
    })
    .await
    .unwrap();
}
