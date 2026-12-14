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
    Envelope, ErrorCode, FsEntryKind, FsList, FsMkdir, FsRead, FsWrite, Message, WriteMode,
};
use std::{path::Path, time::Duration};

fn path(p: &Path) -> String {
    p.to_str().unwrap().into()
}
async fn run(message: Message) -> Vec<Envelope> {
    Handler::new("node")
        .handle(Envelope::new("request", "node", None, message))
        .await
}
fn write(p: &Path, mode: WriteMode, unix_mode: Option<u32>) -> Message {
    Message::FsWrite(FsWrite {
        path: path(p),
        data: STANDARD.encode(b"data"),
        seq: 0,
        last: true,
        transfer: None,
        unix_mode,
        write_mode: mode,
    })
}
fn success(v: &[Envelope]) {
    assert!(matches!(v[0].message, Message::FsResult(_)));
}
fn error(v: &[Envelope], code: ErrorCode) {
    assert!(
        matches!(&v[0].message, Message::Error(e) if e.code == code),
        "{v:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn published_modes() {
    use std::os::unix::fs::PermissionsExt;
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let baseline = tmp.path().join("baseline");
        std::fs::write(&baseline, b"").unwrap();
        let default = std::fs::metadata(&baseline).unwrap().permissions().mode() & 0o7777;
        let staged = tmp.path().join("staged");
        let handler = Handler::new("node");
        let mut first = Envelope::new(
            "first",
            "node",
            None,
            write(&staged, WriteMode::Create, None),
        );
        if let Message::FsWrite(w) = &mut first.message {
            w.last = false;
        }
        assert!(matches!(
            handler.handle(first).await[0].message,
            Message::FsResult(_)
        ));
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p != &baseline)
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            std::fs::metadata(&entries[0]).unwrap().permissions().mode() & 0o7777,
            default
        );
        let mut last = Envelope::new(
            "last",
            "node",
            None,
            write(&staged, WriteMode::Create, None),
        );
        if let Message::FsWrite(w) = &mut last.message {
            w.seq = 1;
            w.transfer = Some("first".into());
        }
        success(&handler.handle(last).await);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
        for mode in [WriteMode::Create, WriteMode::Overwrite, WriteMode::Append] {
            let f = tmp.path().join(format!("{mode:?}"));
            success(&run(write(&f, mode, None)).await);
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
                default
            );
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
            success(&run(write(&f, WriteMode::Overwrite, None)).await);
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
                0o640
            );
            success(&run(write(&f, WriteMode::Overwrite, Some(0o604))).await);
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
                0o604
            );
        }
        let f = tmp.path().join("explicit");
        success(&run(write(&f, WriteMode::Create, Some(0o620))).await);
        assert_eq!(
            std::fs::metadata(f).unwrap().permissions().mode() & 0o7777,
            0o620
        );
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 6);
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn listing_real_types_and_metadata() {
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixListener,
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("file"), b"abc").unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();
        symlink("file", root.join("link")).unwrap();
        let _socket = UnixListener::bind(root.join("socket")).unwrap();
        let fifo = match std::process::Command::new("mkfifo")
            .arg(root.join("fifo"))
            .status()
        {
            Ok(s) if s.success() => true,
            other => {
                eprintln!("skipping FIFO: mkfifo unavailable or failed: {other:?}");
                false
            }
        };
        let response = run(Message::FsList(FsList { path: path(root) })).await;
        let Message::FsResult(r) = &response[0].message else {
            panic!("expected listing")
        };
        let entries = r.entries.as_ref().unwrap();
        let mut expected = vec![
            ("file", FsEntryKind::File),
            ("dir", FsEntryKind::Dir),
            ("link", FsEntryKind::Symlink),
            ("socket", FsEntryKind::Socket),
        ];
        if fifo {
            expected.push(("fifo", FsEntryKind::Fifo));
        }
        assert_eq!(entries.len(), expected.len());
        for (name, kind) in expected {
            let e = entries.iter().find(|e| e.name == name).unwrap();
            let m = std::fs::symlink_metadata(root.join(name)).unwrap();
            assert_eq!(e.kind, kind);
            assert_eq!(e.size, m.len());
            assert_eq!(e.unix_mode, m.permissions().mode() & 0o7777);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn multi_chunk_read() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("large");
        let bytes: Vec<u8> = (0..(256 * 1024 * 2 + 17))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&f, &bytes).unwrap();
        let replies = run(Message::FsRead(FsRead {
            path: path(&f),
            offset: 0,
            length: bytes.len() as u64,
        }))
        .await;
        assert_eq!(replies.len(), 3);
        let mut actual = Vec::new();
        for (i, env) in replies.iter().enumerate() {
            let Message::FsResult(r) = &env.message else {
                panic!("expected chunk")
            };
            assert_eq!(r.seq, i as u64);
            assert_eq!(r.last, i == replies.len() - 1);
            actual.extend(STANDARD.decode(r.data.as_ref().unwrap()).unwrap());
        }
        assert_eq!(actual, bytes);
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn read_non_regular_and_symlink() {
    use std::os::unix::{fs::symlink, net::UnixListener};
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let read = |p: &Path| {
            Message::FsRead(FsRead {
                path: path(p),
                offset: 0,
                length: 10,
            })
        };
        let socket = root.join("socket");
        let _listener = UnixListener::bind(&socket).unwrap();
        error(&run(read(&socket)).await, ErrorCode::Invalid);
        error(&run(read(root)).await, ErrorCode::Invalid);
        let file = root.join("file");
        std::fs::write(&file, b"hello").unwrap();
        let link = root.join("link");
        symlink(&file, &link).unwrap();
        let response = run(read(&link)).await;
        let Message::FsResult(result) = &response[0].message else {
            panic!("expected data")
        };
        assert_eq!(
            STANDARD.decode(result.data.as_ref().unwrap()).unwrap(),
            b"hello"
        );
        let fifo = root.join("fifo");
        match std::process::Command::new("mkfifo").arg(&fifo).status() {
            Ok(s) if s.success() => {
                let response = tokio::time::timeout(Duration::from_secs(1), run(read(&fifo)))
                    .await
                    .expect("FIFO read blocked");
                error(&response, ErrorCode::Invalid);
            }
            other => eprintln!("skipping FIFO: mkfifo unavailable or failed: {other:?}"),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn read_cap_boundary() {
    tokio::time::timeout(Duration::from_secs(20), async {
        const CAP: usize = 16 * 1024 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("file");
        let bytes = vec![42; CAP];
        std::fs::write(&file, &bytes).unwrap();
        let read = |length| {
            Message::FsRead(FsRead {
                path: path(&file),
                offset: 0,
                length,
            })
        };
        let replies = run(read(CAP as u64)).await;
        let mut actual = Vec::new();
        for (i, env) in replies.iter().enumerate() {
            let Message::FsResult(r) = &env.message else {
                panic!("expected chunk")
            };
            assert_eq!(r.seq, i as u64);
            assert_eq!(r.last, i + 1 == replies.len());
            actual.extend(STANDARD.decode(r.data.as_ref().unwrap()).unwrap());
        }
        assert_eq!(actual, bytes);
        std::fs::write(&file, vec![42; CAP + 1]).unwrap();
        error(&run(read((CAP + 1) as u64)).await, ErrorCode::Invalid);
        // The cap applies to requested length, not the underlying file size.
        success(&run(read(1)).await);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn error_codes_and_mkdir_semantics() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let file = root.join("file");
        std::fs::write(&file, b"unchanged").unwrap();
        let read = |p: &Path| {
            Message::FsRead(FsRead {
                path: path(p),
                offset: 0,
                length: 10,
            })
        };
        let list = |p: &Path| Message::FsList(FsList { path: path(p) });
        let mkdir = |p: &Path, parents| {
            Message::FsMkdir(FsMkdir {
                path: path(p),
                parents,
                unix_mode: None,
            })
        };
        error(&run(read(&root.join("missing"))).await, ErrorCode::NotFound);
        error(&run(read(root)).await, ErrorCode::Invalid);
        error(&run(list(&file)).await, ErrorCode::Internal);
        let nested = root.join("a/b");
        error(&run(mkdir(&nested, false)).await, ErrorCode::NotFound);
        assert!(!root.join("a").exists());
        success(&run(mkdir(&nested, true)).await);
        success(&run(mkdir(&nested, true)).await);
        error(&run(mkdir(&nested, false)).await, ErrorCode::Invalid);
        assert_eq!(std::fs::read(&file).unwrap(), b"unchanged");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let denied = root.join("denied");
            std::fs::create_dir(&denied).unwrap();
            std::fs::write(denied.join("file"), b"secret").unwrap();
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o0)).unwrap();
            let response = run(read(&denied.join("file"))).await;
            std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o700)).unwrap();
            if std::process::Command::new("id")
                .arg("-u")
                .output()
                .unwrap()
                .stdout
                == b"0\n"
            {
                eprintln!("skipping permission denied assertion: running as root");
            } else {
                error(&response, ErrorCode::Denied);
            }
        }
    })
    .await
    .unwrap();
}
