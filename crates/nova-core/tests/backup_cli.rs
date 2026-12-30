use std::{io::Write, process::{Command, Output, Stdio}};

fn run(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nova-core"))
        .args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}
fn ok(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout.clone()).unwrap()
}
#[test]
fn backup_round_trip_cli() {
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let state = state.to_str().unwrap();
    ok(&run(&["init", "--state-dir", state, "--name", "localhost"], ""));
    // init does not create secrets.key until the secrets service is first used.
    std::fs::write(std::path::Path::new(state).join("secrets.key"), [7u8; 32]).unwrap();
    let pass = "correct horse battery staple";
    let output = run(&["backup", "passphrase", "--state-dir", state], &format!("{pass}\n{pass}\n"));
    assert!(!ok(&output).contains(pass));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(pass));
    let output = ok(&run(&["backup", "now", "--state-dir", state], ""));
    let listing = ok(&run(&["backup", "list", "--state-dir", state], ""));
    let file = listing.split_whitespace().find(|word| word.ends_with(".novabackup")).unwrap();
    assert!(output.contains(file));
    let verify = run(&["backup", "verify", file, "--state-dir", state], &format!("{pass}\n"));
    assert!(!ok(&verify).contains(pass));
    let bad = run(&["backup", "verify", file, "--state-dir", state], "wrong\n");
    assert_eq!(bad.status.code(), Some(1));
    assert_eq!(bad.stderr, "Contraseña incorrecta.\n".as_bytes());
    assert!(!String::from_utf8_lossy(&bad.stdout).contains("wrong"));
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("wrong"));
    assert!(!std::fs::read_dir(std::path::Path::new(state).join("backups")).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".verify-")));
    let restored = temp.path().join("restored");
    let target = restored.to_str().unwrap();
    ok(&run(&["backup", "restore", file, "--state-dir", state, "--to", target], &format!("{pass}\n")));
    let db = rusqlite::Connection::open_with_flags(restored.join("core.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let _: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(std::fs::read(restored.join("secrets.key")).unwrap(), std::fs::read(std::path::Path::new(state).join("secrets.key")).unwrap());
    let again = run(&["backup", "restore", file, "--state-dir", state, "--to", target], &format!("{pass}\n"));
    assert_eq!(again.status.code(), Some(1));
    assert_eq!(again.stderr, "No se pudo restaurar la copia.\n".as_bytes());
    assert_eq!(std::fs::read(restored.join("secrets.key")).unwrap(), [7u8; 32]);
    let missing = run(&["backup", "verify", "missing", "--state-dir", state], &format!("{pass}\n"));
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(missing.stderr, "Copia no encontrada.\n".as_bytes());
    assert!(!String::from_utf8_lossy(&missing.stdout).contains(pass));
    assert!(!String::from_utf8_lossy(&missing.stderr).contains(pass));
}
