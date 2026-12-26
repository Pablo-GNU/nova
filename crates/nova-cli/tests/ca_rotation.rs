#![cfg(unix)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Output},
};

fn run(response: Value) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join("operator.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&socket).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["op"], "node.list");
        writeln!(socket, "{response}").unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(tmp.path()).args(["node", "list"]).output().unwrap();
    server.join().unwrap();
    output
}

#[test]
fn node_list_shows_optional_rotation_without_changing_old_output() {
    let old = run(json!({"id": 1, "ok": true, "nodes": []}));
    assert_eq!(old.status.code(), Some(0));
    assert_eq!(old.stdout, b"no nodes\n");
    assert!(old.stderr.is_empty());
    for (phase, expected) in [("preparing", "preparando"), ("distributing", "repartiendo"),
        ("switched", "cambiado")]
    {
        let out = run(json!({"id": 1, "ok": true, "nodes": [], "rotation": {
            "phase": phase, "confirmed": 1,
            "missing": [{"name": "Maple", "reason": "pending"},
                {"name": "Magnet", "reason": "unsupported"}]
        }}));
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), format!(
            "no nodes\n\nCertificado principal: {expected}\nConfirmados: 1\n\
             Maple: pendiente de conectarse\nMagnet: necesita actualizar Nova\n"
        ));
    }
}
