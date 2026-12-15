use nova_client::Handler;
use nova_proto::{
    decode_line, encode_line, Envelope, ErrorCode, FsEntryKind, FsList, FsStat, InventoryRequest,
    Message,
};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::mpsc,
};

async fn request(
    handler: &Handler,
    rx: &mut mpsc::Receiver<Envelope>,
    id: &str,
    message: Message,
) -> Envelope {
    handler
        .handle(Envelope::new(id, "node", None, message))
        .await;
    let response = rx.recv().await.unwrap();
    assert_eq!(response.r#ref.as_deref(), Some(id));
    response
}
fn stat(path: &Path) -> Message {
    Message::FsStat(FsStat {
        path: path.to_string_lossy().into_owned(),
    })
}

#[tokio::test]
async fn stat_entries_and_missing() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"abc").unwrap();
        #[cfg(unix)]
        let link = { let link = dir.path().join("link"); std::os::unix::fs::symlink(&file, &link).unwrap(); link };
        let (tx, mut rx) = mpsc::channel(8);
        let handler = Handler::new("node", tx);
        let mut cases = vec![(file.as_path(), FsEntryKind::File), (dir.path(), FsEntryKind::Dir)];
        #[cfg(unix)]
        cases.push((&link, FsEntryKind::Symlink));
        for (path, expected) in cases {
            let response = request(&handler, &mut rx, "stat", stat(path)).await;
            let Message::FsStatResult(result) = response.message else { panic!("expected stat result"); };
            let metadata = std::fs::symlink_metadata(path).unwrap();
            assert_eq!(result.kind, expected);
            assert_eq!(result.size, metadata.len());
            assert_eq!(result.readonly, metadata.permissions().readonly());
            assert_eq!(result.mtime_ms, metadata.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis().min(u128::from(u64::MAX)) as u64));
            #[cfg(unix)]
            { use std::os::unix::fs::PermissionsExt; assert_eq!(result.unix_mode, metadata.permissions().mode() & 0o7777); }
            #[cfg(not(unix))]
            assert_eq!(result.unix_mode, 0);
        }
        let missing = dir.path().join("missing");
        let response = request(&handler, &mut rx, "missing", stat(&missing)).await;
        assert!(matches!(response.message, Message::Error(e) if e.code == ErrorCode::NotFound && e.r#ref.as_deref() == Some("missing")));
        assert!(!missing.exists());
        let response = request(&handler, &mut rx, "list", Message::FsList(FsList { path: dir.path().to_string_lossy().into_owned() })).await;
        assert!(matches!(response.message, Message::FsResult(r) if r.entries.as_ref().unwrap().iter().any(|e| e.name == "file")));
    }).await.unwrap();
}

#[tokio::test]
async fn refresh_inventory() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (tx, mut rx) = mpsc::channel(8);
        let handler = Handler::new("node", tx);
        let response = request(
            &handler,
            &mut rx,
            "refresh",
            Message::InventoryRequest(InventoryRequest {}),
        )
        .await;
        let Message::InventoryReport(report) = response.message else {
            panic!("expected inventory");
        };
        assert!(!report.hostname.is_empty());
        assert!(!report.arch.is_empty());
        assert!(report.cpu_cores > 0);
        assert!(handler.inventory_report().await.unwrap().r#ref.is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stdio_answers_stat_and_refresh() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"abc").unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(matches!(
            decode_line(&lines.next_line().await.unwrap().unwrap())
                .unwrap()
                .message,
            Message::InventoryReport(_)
        ));
        for (id, message) in [
            ("stat", stat(&file)),
            ("refresh", Message::InventoryRequest(InventoryRequest {})),
        ] {
            input
                .write_all(
                    encode_line(&Envelope::new(id, "wsl", None, message))
                        .unwrap()
                        .as_bytes(),
                )
                .await
                .unwrap();
            let response = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response.r#ref.as_deref(), Some(id));
            match (id, response.message) {
                ("stat", Message::FsStatResult(r)) => {
                    assert_eq!(r.kind, FsEntryKind::File);
                    assert_eq!(r.size, 3);
                }
                ("refresh", Message::InventoryReport(r)) => assert!(!r.hostname.is_empty()),
                (_, other) => panic!("unexpected response: {other:?}"),
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .unwrap();
}
