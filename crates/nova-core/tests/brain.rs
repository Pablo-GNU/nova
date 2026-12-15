use std::process::Command;

#[test]
fn brain_status_and_passthrough_without_setup() {
    let state = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_nova-core"))
            .args(["brain", "--state-dir"])
            .arg(state.path())
            .args(args)
            .output()
            .unwrap()
    };
    let status = run(&["status"]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains("not installed"));
    let passthrough = run(&["mcp", "list"]);
    assert_eq!(passthrough.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&passthrough.stderr).trim(),
        "brain is not set up; run nova-core brain setup"
    );
    assert!(passthrough.stdout.is_empty());
    let shell = run(&["shell"]);
    assert_eq!(shell.status.code(), Some(1));
    assert_eq!(shell.stderr, passthrough.stderr);
    let setup = run(&["setup"]);
    assert_eq!(setup.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&setup.stderr).contains("not implemented yet"));
}

#[cfg(unix)]
#[test]
fn launcher_receives_arguments_and_isolated_environment() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let state = tempfile::tempdir().unwrap();
    let brain = state.path().join("brain/root");
    let bin = brain.join(".gentle-shell/bin");
    fs::create_dir_all(&bin).unwrap();
    let launcher = bin.join("gentle-shell");
    fs::write(&launcher, "#!/bin/sh\nprintf '%s\\n' \"$@\" \"PATH=$PATH\" \"HOME=$HOME\" \"POLICY=$ENGRAM_STARTUP_POLICY\" \"DATA=$ENGRAM_DATA_DIR\" \"LEAK=${NOVA_TEST_SECRET-unset}\"\nexit 7\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nova-core"))
        .args(["brain", "--state-dir"])
        .arg(state.path())
        .args(["install", "npm:foo", "--force"])
        .env("NOVA_TEST_SECRET", "should-not-leak")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert!(out.stderr.is_empty());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!(
        "install\nnpm:foo\n--force\nPATH=/usr/bin:/bin\nHOME={}\nPOLICY=disabled\nDATA={}/.engram-brain\nLEAK=unset\n",
        brain.display(), brain.display()));
    for (input, expected) in [
        (vec!["shell", "--help"], "--help"),
        (vec!["status"], "--version\n--json"),
        (vec!["--version", "--json"], "--version\n--json"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_nova-core"))
            .args(["brain", "--state-dir"])
            .arg(state.path())
            .args(input)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert!(String::from_utf8_lossy(&output.stdout).starts_with(&format!("{expected}\n")));
    }
}
