use std::{collections::BTreeMap, process::Command};
use nova_core::storage::{McpInput, McpStore, Store, SCHEMA_VERSION};

fn binary() -> std::path::PathBuf {
    std::env::var_os("NOVA_TEST_CORE_BIN").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_BIN_EXE_nova-core")))
}

fn input() -> McpInput {
    McpInput { id: "one".into(), name: "example".into(), kind: "local".into(), description: "example".into(), enabled: true, command: Some("/usr/bin/env".into()), args: vec![], url: None, env: BTreeMap::from([("MCP_SECRET".into(), Some("sandbox-secret".into()))]), headers: BTreeMap::new(), network: true, binds: vec![], created_at: 1, updated_at: 1 }
}

#[test]
fn launcher_isolates_environment_and_home() {
    if !std::path::Path::new("/usr/bin/bwrap").is_file() { eprintln!("skipping launcher: /usr/bin/bwrap unavailable"); return; }
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("core.db")).unwrap();
    McpStore::new(&db, dir.path()).create(&input()).unwrap();
    std::fs::create_dir_all(dir.path().join("mcp/one")).unwrap();
    std::fs::write(dir.path().join("mcp/one/proof"), "data-directory-proof").unwrap();
    let output = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(dir.path()).args(["--server", "one"]).env("FOO_PARENT", "parent-value").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Operation not permitted") || stderr.contains("No permissions to create new namespace") { eprintln!("skipping launcher: bubblewrap unavailable unprivileged: {stderr}"); return; }
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("MCP_SECRET=sandbox-secret\n"));
    assert!(stdout.contains("HOME=/home/mcp\n"));
    assert!(!stdout.contains("FOO_PARENT="));
    assert!(dir.path().join("mcp/one").is_dir());
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(dir.path().join("mcp/one")).unwrap().permissions().mode() & 0o777, 0o700); }
    let mut server = input(); server.command = Some("/usr/bin/cat".into()); server.args = vec!["/home/mcp/proof".into()]; server.env.clear();
    McpStore::new(&db, dir.path()).update(&server).unwrap();
    let proof = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(dir.path()).args(["--server", "one"]).output().unwrap();
    assert!(proof.status.success(), "{}", String::from_utf8_lossy(&proof.stderr));
    assert_eq!(proof.stdout, b"data-directory-proof");
}

#[cfg(unix)]
#[test]
fn launcher_rejects_bind_replaced_with_state_symlink() {
    use nova_core::storage::Bind;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let bind = dir.path().join("bind");
    std::fs::create_dir(&state).unwrap();
    std::fs::create_dir(&bind).unwrap();
    let db = Store::open(state.join("core.db")).unwrap();
    let store = McpStore::new(&db, &state);
    let mut server = input();
    server.binds.push(Bind { path: bind.to_str().unwrap().into(), writable: false });
    store.create(&server).unwrap();
    std::fs::rename(&bind, dir.path().join("original-bind")).unwrap();
    symlink(&state, &bind).unwrap();

    let output = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(&state).args(["--server", "one"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(String::from_utf8_lossy(&output.stderr), "Esa carpeta contiene el estado del core\n");
    assert!(!state.join("mcp").exists());
    assert_eq!(store.get("one").unwrap().binds, server.binds);
}

#[test]
fn launcher_rejects_disabled_or_remote_server() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("core.db")).unwrap();
    let store = McpStore::new(&db, dir.path());
    let mut server = input(); server.enabled = false; store.create(&server).unwrap();
    let output = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(dir.path()).args(["--server", "one"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "Servidor MCP no está habilitado o no es local\n");
    assert!(output.stdout.is_empty());
    assert!(!dir.path().join("mcp/one").exists());
    server.enabled = true; server.kind = "remote".into(); server.command = None; server.url = Some("https://example.com".into());
    store.update(&server).unwrap();
    let output = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(dir.path()).args(["--server", "one"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "Servidor MCP no está habilitado o no es local\n");
    assert!(output.stdout.is_empty()); assert!(!dir.path().join("mcp/one").exists());
}

#[test]
fn read_only_store_rejects_missing_and_other_schema_versions_without_changes() {
    let dir = tempfile::tempdir().unwrap(); let path = dir.path().join("core.db");
    assert!(Store::open_read_only(&path).is_err()); assert!(!path.exists());
    let db = Store::open(&path).unwrap();
    let store = McpStore::new(&db, dir.path()); store.create(&input()).unwrap();
    let read = Store::open_read_only(&path).unwrap();
    assert_eq!(McpStore::new(&read, dir.path()).list().unwrap().len(), 1);
    assert!(McpStore::new(&read, dir.path()).delete("one").is_err());
    assert_eq!(store.list().unwrap().len(), 1);
    drop(read); drop(db);
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute("DROP TABLE pending_secret_proposals", []).unwrap();
    for version in [SCHEMA_VERSION - 1, SCHEMA_VERSION + 1] {
        raw.pragma_update(None, "user_version", version).unwrap();
        assert!(Store::open_read_only(&path).is_err());
        let actual: u32 = raw.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap(); assert_eq!(actual, version);
    }
}

#[test]
fn missing_bwrap_has_requested_diagnostic() {
    if std::path::Path::new("/usr/bin/bwrap").exists() { return; }
    let dir = tempfile::tempdir().unwrap(); let db = Store::open(dir.path().join("core.db")).unwrap();
    McpStore::new(&db, dir.path()).create(&input()).unwrap();
    let output = Command::new(binary()).args(["mcp-run", "--state-dir"]).arg(dir.path()).args(["--server", "one"]).output().unwrap();
    assert_eq!(output.status.code(), Some(125)); assert!(output.stdout.is_empty()); assert_eq!(String::from_utf8_lossy(&output.stderr), "bwrap no está instalado\n");
}
