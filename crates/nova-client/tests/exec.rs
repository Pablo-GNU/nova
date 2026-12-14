#![cfg(unix)]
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

use nova_proto::{Envelope, ErrorCode, ExecCommand, ExecRequest, Message};
use std::{collections::BTreeMap, time::Duration};

fn request(command: ExecCommand) -> Envelope {
    Envelope::new(
        "exec",
        "node",
        None,
        Message::ExecRequest(ExecRequest {
            command,
            cwd: None,
            env: BTreeMap::new(),
            stdin: false,
            timeout_secs: None,
            max_output_bytes: None,
        }),
    )
}
fn handler() -> Handler {
    Handler::new("node")
}
#[tokio::test]
async fn argv_and_shell_exit_codes() {
    tokio::time::timeout(Duration::from_secs(20), async {
        for (command, code) in [
            (ExecCommand::Argv { program: "sh".into(), args: vec!["-c".into(), "exit 7".into()] }, 7),
            (ExecCommand::Shell { line: "exit 13".into() }, 13),
        ] {
            let response = handler().handle(request(command)).await;
            assert_eq!(response.len(), 1);
            assert_eq!(response[0].r#ref.as_deref(), Some("exec"));
            assert!(matches!(&response[0].message, Message::ExecResult(r) if r.exit_code == Some(code) && r.signal.is_none()));
        }
    }).await.unwrap();
}
#[tokio::test]
async fn unknown_and_invalid_limits_are_refused() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut r = request(ExecCommand::Unknown);
        if let Message::ExecRequest(req) = &mut r.message { req.timeout_secs = Some(0); }
        assert!(matches!(&handler().handle(r).await[0].message, Message::Error(e) if e.code == ErrorCode::Unsupported));
        let mut r = request(ExecCommand::Shell { line: "exit 0".into() });
        if let Message::ExecRequest(req) = &mut r.message { req.timeout_secs = Some(0); }
        assert!(matches!(&handler().handle(r).await[0].message, Message::Error(e) if e.code == ErrorCode::Invalid));
    }).await.unwrap();
}
