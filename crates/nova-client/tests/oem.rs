use nova_client::oem::Decoder;

#[cfg(unix)]
#[tokio::test]
async fn non_windows_exec_preserves_raw_output() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use nova_client::Handler;
    use nova_proto::{Envelope, ExecCommand, ExecRequest, Message, StreamKind};
    use std::collections::BTreeMap;
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let handler = Handler::new("node", tx);
    handler
        .handle(Envelope::new(
            "id",
            "node",
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Shell {
                    line: "printf '\\377'".into(),
                },
                cwd: None,
                env: BTreeMap::new(),
                stdin: false,
                timeout_secs: None,
                max_output_bytes: None,
            }),
        ))
        .await;
    let mut output = Vec::new();
    loop {
        match rx.recv().await.unwrap().message {
            Message::ExecStream(s) if s.stream == StreamKind::Stdout => {
                output.extend(STANDARD.decode(s.chunk).unwrap())
            }
            Message::ExecResult(r) => {
                assert_eq!(r.exit_code, Some(0));
                break;
            }
            Message::Error(e) => panic!("unexpected error: {e:?}"),
            _ => {}
        }
    }
    assert_eq!(output, [0xff]);
}

#[test]
fn cp850_decodes_spanish_output() {
    let mut decoder = Decoder::new(850);
    assert_eq!(decoder.decode(b"Versi\xa2n"), "Versión".as_bytes());
}

#[test]
fn utf8_and_split_sequences_are_preserved() {
    let mut decoder = Decoder::new(850);
    assert_eq!(decoder.decode("hola ó".as_bytes()), "hola ó".as_bytes());
    assert_eq!(decoder.decode(b"Versi\xc3"), b"Versi");
    assert_eq!(decoder.decode(b"\xb3n"), "ón".as_bytes());
    assert!(decoder.finish().is_empty());
}

#[test]
fn invalid_input_switches_permanently() {
    let mut decoder = Decoder::new(850);
    assert_eq!(decoder.decode(b"\xa2"), "ó".as_bytes());
    assert_eq!(decoder.decode(b"\xc3\xb3"), "├│".as_bytes());
}

#[test]
fn unknown_codepage_passes_bytes_through() {
    let mut decoder = Decoder::new(99999);
    assert_eq!(decoder.decode(b"\xa2\xc3\xb3"), b"\xa2\xc3\xb3");
    assert_eq!(decoder.decode(b"\xff"), b"\xff");
}

#[test]
fn incomplete_sequence_at_eof_is_not_lost() {
    let mut decoder = Decoder::new(850);
    assert_eq!(decoder.decode(b"x\xc3"), b"x");
    assert_eq!(decoder.finish(), "├".as_bytes());
}

#[test]
fn supported_codepages_decode_distinct_characters() {
    for (cp, byte, expected) in [
        (437, 0x9b, "¢"),
        (850, 0x9b, "ø"),
        (852, 0x9b, "Ť"),
        (858, 0xd5, "€"),
    ] {
        assert_eq!(
            Decoder::new(cp).decode(&[byte, b'!']),
            format!("{expected}!").as_bytes()
        );
    }
}
