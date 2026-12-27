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

#[tokio::test(flavor = "multi_thread")]
async fn real_core_socket_renders_rotation() {
    use nova_core::{
        daemon::{init, serve::{self, Config}},
        storage::{Node, NodeStatus, Role, Store},
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("core");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap().as_secs() as i64;
    init::init(&dir, &["127.0.0.1".into()], now).unwrap();
    let current = nova_pki::Ca::load(&dir.join("ca")).unwrap();
    let next = nova_pki::Ca::generate_next(now + 60, &current).unwrap();
    next.save_next(&dir.join("ca")).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    for (id, name, role) in [("maple", "Maple", Role::Node), ("magnet", "Magnet", Role::Control)] {
        store.insert_node(&Node {
            id: id.into(), display_name: name.into(), parent_id: None, os: "linux".into(),
            user: "user".into(), host: "host".into(), fingerprint: id.into(), role,
            status: NodeStatus::Offline, bound_at: now, last_seen: None, client_version: None,
            inventory_json: None,
        }).unwrap();
    }
    store.confirm_trust("maple", &nova_pki::sha384_hex(next.cert_der()), now).unwrap();
    store.set_setting("ca.rotation.protocol.magnet", "16").unwrap();
    let server = serve::start(Config {
        state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap(),
    }).await.unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir").arg(&dir).args(["node", "list"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Certificado principal: repartiendo\nConfirmados: 1\n\
        Magnet: necesita actualizar Nova\n"), "{text}");
    server.shutdown().await;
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
