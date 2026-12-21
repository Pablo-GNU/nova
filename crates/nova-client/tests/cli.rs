use nova_pair::{App, ClientInfo, PairingClient};
use std::process::Command;

const UNINITIALIZED: &str =
    "uninitialized: no identity yet (created by the first `nova-client run`)";

fn command(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nova-client"))
        .env("HOME", dir)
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

#[tokio::test]
async fn run_prints_manual_pairing_instructions() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
            .arg("--state-dir")
            .arg(dir.path())
            .arg("run")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        let status = PairingClient::inspect(dir.path(), App::Client).unwrap();
        let prefix = "pairing: on core run `nova node add ";
        let (endpoint, suffix) = line
            .strip_prefix(prefix)
            .unwrap()
            .split_once("` then `nova node approve <id> --fingerprint ")
            .unwrap();
        let endpoint: std::net::SocketAddr = endpoint.parse().unwrap();
        assert_eq!(endpoint.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert_ne!(endpoint.port(), 0);
        assert_eq!(suffix, format!("{}`\n", status.fingerprint));
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn pairing_name_uses_hostname_and_override() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        for (extra, expected) in [
            (vec![], hostname.trim()),
            (vec!["--name", "custom-node"], "custom-node"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
                .arg("--state-dir")
                .arg(dir.path())
                .args(["run", "--pair-listen", "127.0.0.1:0"])
                .args(extra)
                .env("HOSTNAME", "wrong-environment-host")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .await
                .unwrap();
            let endpoint = line
                .strip_prefix("pairing: on core run `nova node add ")
                .unwrap()
                .split_once('`')
                .unwrap()
                .0;
            let contact = nova_pair::connect(endpoint, None).await.unwrap();
            assert_eq!(contact.hello.name, expected);
            child.kill().await.unwrap();
            child.wait().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn blank_name_is_rejected_by_clap() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
            .arg("--state-dir")
            .arg(dir.path())
            .args(["run", "--name", "  "])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("name must not be empty"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn invalid_child_name_is_rejected_before_pairing() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
            .arg("--state-dir")
            .arg(dir.path())
            .args(["run", "--child", "BAD/name", "--child-cmd", "unused"])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid --child name:"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    })
    .await
    .unwrap();
}

#[test]
fn run_help_describes_child_relay_options() {
    let dir = tempfile::tempdir().unwrap();
    let output = command(dir.path(), &["run", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for option in ["--child", "--child-cmd", "--child-arg"] {
        assert!(help.contains(option), "missing {option}: {help}");
    }
    assert!(output.stderr.is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn child_configuration_waits_for_pairing() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
            .arg("--state-dir")
            .arg(dir.path())
            .args([
                "run",
                "--pair-listen",
                "127.0.0.1:0",
                "--child",
                "wsl",
                "--child-cmd",
                "no-such-child",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        assert!(line.starts_with("pairing: on core run"), "{line:?}");
        process.kill().await.unwrap();
        process.wait().await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn run_help_describes_pairing_listener() {
    let dir = tempfile::tempdir().unwrap();
    let output = command(dir.path(), &["run", "--help"]);
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--pair-listen"));
    assert!(help.contains("127.0.0.1:0"));
    assert!(help.contains("LAN pairing needs an explicit address"));
    assert!(output.stderr.is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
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

struct NoopAnnouncer;
impl nova_pair::Announcer for NoopAnnouncer {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> {
        Ok(())
    }
    fn withdraw(&self) {}
}

#[tokio::test]
async fn bound_reset_confirmation_and_rotation() {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        use std::io::Write;
        use std::process::Stdio;
        use std::sync::Arc;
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
        let old_fp = client.fingerprint();
        let listener = client
            .start(Arc::new(NoopAnnouncer), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None)
            .await
            .unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca
            .issue_client(&csr, "node", App::Client.role(), now)
            .unwrap();
        let bundle = nova_pair::Bundle {
            node_id: "node".into(),
            role: "node".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["127.0.0.1:7443".into()],
            ca_cert: nova_pair::hex(ca.cert_der()),
            client_cert: nova_pair::hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        listener.wait().await;
        drop(client);
        let before = command(dir.path(), &["status"]);
        assert!(before.status.success());
        assert!(String::from_utf8_lossy(&before.stdout).contains("state: bound"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .env("HOME", dir.path())
            .arg("--state-dir")
            .arg(dir.path())
            .arg("reset")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"n\n").unwrap();
        let cancelled = child.wait_with_output().unwrap();
        assert!(cancelled.status.success());
        assert_eq!(cancelled.stdout, b"reset cancelled\n");
        assert_eq!(
            cancelled.stderr,
            b"Forget the pinned core and rotate the identity? [y/N] "
        );
        let after = command(dir.path(), &["status"]);
        assert!(after.status.success());
        assert_eq!(after.stdout, before.stdout);
        assert!(after.stderr.is_empty());
        let reset = command(dir.path(), &["reset", "--yes"]);
        assert!(reset.status.success());
        assert!(reset.stderr.is_empty());
        let output = String::from_utf8(reset.stdout).unwrap();
        let new_fp = output
            .strip_prefix("reset; new fingerprint: ")
            .unwrap()
            .strip_suffix('\n')
            .unwrap();
        assert_eq!(new_fp.len(), 96);
        assert_ne!(new_fp, old_fp);
        let status = command(dir.path(), &["status"]);
        assert!(status.status.success());
        assert!(status.stderr.is_empty());
        assert_eq!(
            status.stdout,
            format!("state: unpaired\nfingerprint: {new_fp}\n").as_bytes()
        );
    })
    .await
    .unwrap();
}

#[test]
fn reset_recovers_missing_or_corrupt_identity() {
    for corrupt in [false, true] {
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
        drop(client);
        std::fs::write(dir.path().join("bound.json"), b"damaged pin").unwrap();
        if corrupt {
            std::fs::write(dir.path().join("identity.pem"), b"damaged identity").unwrap();
        } else {
            std::fs::remove_file(dir.path().join("identity.pem")).unwrap();
        }
        let reset = command(dir.path(), &["reset"]);
        assert_eq!(reset.status.code(), Some(0), "{:?}", reset);
        assert!(reset.stderr.is_empty());
        let status = command(dir.path(), &["status"]);
        assert_eq!(status.status.code(), Some(0));
        assert!(
            String::from_utf8_lossy(&status.stdout).starts_with("state: unpaired\nfingerprint: ")
        );
        assert!(status.stderr.is_empty());
        assert!(!dir.path().join("bound.json").exists());
    }
}

#[test]
fn reset_refuses_damaged_pin_with_loadable_identity() {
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
    let fingerprint = client.fingerprint();
    drop(client);
    std::fs::write(dir.path().join("bound.json"), b"damaged pin").unwrap();
    let output = command(dir.path(), &["reset"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    assert_eq!(
        std::fs::read(dir.path().join("bound.json")).unwrap(),
        b"damaged pin"
    );
    std::fs::remove_file(dir.path().join("bound.json")).unwrap();
    assert_eq!(
        command(dir.path(), &["fingerprint"]).stdout,
        format!("{fingerprint}\n").as_bytes()
    );
}

#[tokio::test]
async fn reset_refuses_wrong_app_even_with_yes() {
    use std::sync::Arc;
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(
            dir.path(),
            App::Control,
            ClientInfo {
                name: "test".into(),
                os: "test".into(),
                user: "test".into(),
            },
        )
        .unwrap();
        let fingerprint = client.fingerprint();
        let listener = client
            .start(Arc::new(NoopAnnouncer), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None)
            .await
            .unwrap();
        let cert = ca
            .issue_client(
                &contact.fetch_csr().await.unwrap(),
                "control",
                App::Control.role(),
                now,
            )
            .unwrap();
        let bundle = nova_pair::Bundle {
            node_id: "control".into(),
            role: "control".into(),
            nonce: contact.hello.nonce.clone(),
            core_addrs: vec!["127.0.0.1:7443".into()],
            ca_cert: nova_pair::hex(ca.cert_der()),
            client_cert: nova_pair::hex(&cert.der),
        };
        contact
            .send_bundle(&bundle.sign(&ca).unwrap())
            .await
            .unwrap();
        listener.wait().await;
        drop(client);
        let pin = std::fs::read(dir.path().join("bound.json")).unwrap();
        for args in [&["reset"][..], &["reset", "--yes"][..]] {
            let output = command(dir.path(), args);
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
            assert_eq!(std::fs::read(dir.path().join("bound.json")).unwrap(), pin);
            assert_eq!(
                PairingClient::inspect(dir.path(), App::Control)
                    .unwrap()
                    .fingerprint,
                fingerprint
            );
        }
    })
    .await
    .unwrap();
}

#[test]
fn help_and_unknown_command() {
    let dir = tempfile::tempdir().unwrap();
    let help = command(dir.path(), &["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for word in ["status", "fingerprint", "reset", "run"] {
        assert!(help.contains(word), "{word}: {help}");
    }
    let unknown = command(dir.path(), &["no-such-command"]);
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("Usage:"));
}

#[test]
fn child_options_require_each_other() {
    let dir = tempfile::tempdir().unwrap();
    for (args, required) in [
        (vec!["run", "--child", "wsl"], "--child-cmd"),
        (vec!["run", "--child-cmd", "wsl.exe"], "--child"),
    ] {
        let output = command(dir.path(), &args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(required));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
