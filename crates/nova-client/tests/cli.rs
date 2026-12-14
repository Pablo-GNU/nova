use nova_pair::{App, ClientInfo, PairingClient};
use std::process::Command;

const UNINITIALIZED: &str =
    "uninitialized: no identity yet (created by the first `nova-client run`)";

fn command(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nova-client"))
        .arg("--state-dir")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn empty_state_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let status = command(dir.path(), &["status"]);
    assert!(status.status.success());
    assert_eq!(
        String::from_utf8_lossy(&status.stdout).trim(),
        UNINITIALIZED
    );
    assert!(status.stderr.is_empty());
    let fingerprint = command(dir.path(), &["fingerprint"]);
    assert_eq!(fingerprint.status.code(), Some(1));
    assert!(fingerprint.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&fingerprint.stderr).trim(),
        UNINITIALIZED
    );
    let reset = command(dir.path(), &["reset", "--yes"]);
    assert!(reset.status.success());
    assert_eq!(reset.stdout, b"not bound; nothing to reset\n");
    assert!(reset.stderr.is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn run_unpaired_reports_pairing_required() {
    let dir = tempfile::tempdir().unwrap();
    let output = command(dir.path(), &["run"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"not paired: pairing mode is not yet available; on core use `nova node add <address>`, and check `nova-client status`\n"
    );
}

#[test]
fn existing_identity_is_reported_even_when_locked() {
    let dir = tempfile::tempdir().unwrap();
    let client = PairingClient::open(
        dir.path(),
        App::Client,
        ClientInfo {
            name: "test".into(),
            os: "test".into(),
            user: "test".into(),
        },
    )
    .unwrap();
    let fp = client.fingerprint();
    let status = command(dir.path(), &["status"]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("unpaired"));
    assert!(text.contains(&fp));
    let fingerprint = command(dir.path(), &["fingerprint"]);
    assert!(fingerprint.status.success());
    assert_eq!(fingerprint.stdout, format!("{fp}\n").as_bytes());
    assert_eq!(fp.len(), 96);
    assert!(fp
        .bytes()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    drop(client);
    let reset = command(dir.path(), &["reset", "--yes"]);
    assert!(reset.status.success());
    assert_eq!(reset.stdout, b"not bound; nothing to reset\n");
    assert_eq!(
        command(dir.path(), &["fingerprint"]).stdout,
        format!("{fp}\n").as_bytes()
    );
}

#[test]
fn help_and_unknown_command() {
    let dir = tempfile::tempdir().unwrap();
    let help = command(dir.path(), &["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for word in [
        "status",
        "fingerprint",
        "reset",
        "run",
        "not yet implemented",
    ] {
        assert!(help.contains(word), "{word}: {help}");
    }
    let unknown = command(dir.path(), &["no-such-command"]);
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("Usage:"));
}
