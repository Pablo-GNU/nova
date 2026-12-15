#![cfg(unix)]
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{
    decode_line, encode_line, Envelope, ExecCommand, ExecRequest, Message, StreamKind,
};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn stdio_inventory_exec_errors_and_eof() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["run", "--stdio"])
            .env_remove("HOME")
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = decode_line(&lines.next_line().await.unwrap().expect("inventory")).unwrap();
        assert!(matches!(first.message, Message::InventoryReport(_)));
        input.write_all(b"not json\n").await.unwrap();
        let err = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(err.r#ref.is_none());
        assert!(matches!(err.message, Message::Error(e) if e.r#ref.is_none()));
        let oversized = vec![b'x'; nova_link::Limits::default().max_envelope_bytes + 1];
        input.write_all(&oversized).await.unwrap();
        input.write_all(b"\n").await.unwrap();
        let err = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(err.r#ref.is_none());
        assert!(matches!(err.message, Message::Error(e) if e.r#ref.is_none()));
        let list = Envelope::new(
            "list",
            "wsl",
            None,
            Message::FsList(nova_proto::FsList { path: ".".into() }),
        );
        input
            .write_all(encode_line(&list).unwrap().as_bytes())
            .await
            .unwrap();
        let response = decode_line(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response.r#ref.as_deref(), Some("list"));
        assert!(matches!(response.message, Message::FsResult(_)));
        let request = Envelope::new(
            "exec",
            "wsl",
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Argv {
                    program: "sh".into(),
                    args: vec!["-c".into(), "echo hi; exit 3".into()],
                },
                cwd: None,
                env: BTreeMap::new(),
                stdin: false,
                timeout_secs: None,
                max_output_bytes: None,
            }),
        );
        input
            .write_all(encode_line(&request).unwrap().as_bytes())
            .await
            .unwrap();
        let mut output = Vec::new();
        loop {
            let response =
                decode_line(&lines.next_line().await.unwrap().expect("response")).unwrap();
            assert_eq!(response.r#ref.as_deref(), Some("exec"));
            match response.message {
                Message::ExecStream(s) if s.stream == StreamKind::Stdout => {
                    output.extend(STANDARD.decode(s.chunk).unwrap())
                }
                Message::ExecResult(r) => {
                    assert_eq!(r.exit_code, Some(3));
                    break;
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert_eq!(output, b"hi\n");
        drop(input);
        assert!(child.wait().await.unwrap().success());
        while let Some(line) = lines.next_line().await.unwrap() {
            decode_line(&line).unwrap();
        }
    })
    .await
    .unwrap();
}
