#![cfg(unix)]
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{App, Node, NodeStatus, PendingNode, PendingSource, Role, Store},
};
use std::{process::Command, time::Duration};

#[tokio::test(flavor = "multi_thread")]
async fn approvals_cli_home_assistant_and_devices() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    store.insert_node(&Node { id:"phone".into(), display_name:"Phone".into(), parent_id:None, os:"android".into(), user:"u".into(), host:"h".into(), fingerprint:"fingerprint".into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let run = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(args).output().unwrap();
    for (args, expected) in [(vec!["approvals", "home-assistant", "https://EXAMPLE.com"], "https://example.com:443\n"), (vec!["approvals", "home-assistant"], "https://example.com:443\n"), (vec!["approvals", "home-assistant", "off"], "off\n"), (vec!["approvals", "home-assistant"], "off\n")] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(output.stderr.is_empty());
    }
    let output = run(&["approvals", "devices"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"phone\tPhone\tallow\n");
    assert_eq!(run(&["approvals", "deny", "phone"]).stdout, b"phone: deny\n");
    assert_eq!(run(&["approvals", "devices"]).stdout, b"phone\tPhone\tdeny\n");
    assert_eq!(run(&["approvals", "allow", "phone"]).stdout, b"phone: allow\n");
    let invalid = run(&["approvals", "home-assistant", "https://example.com/path"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn style_cli_get_set_and_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let run = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(args).output().unwrap();
    for (args, expected) in [(vec!["style"], "pablo\n"), (vec!["style", "set", "gentleman"], "gentleman\n"), (vec!["style"], "gentleman\n")] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, expected.as_bytes());
        assert!(output.stderr.is_empty());
    }
    let invalid = run(&["style", "set", "invalid"]);
    assert!(!invalid.status.success()); assert!(invalid.stdout.is_empty());
    assert_eq!(Store::open(dir.join("core.db")).unwrap().get_setting("style.avatar").unwrap().as_deref(), Some("gentleman"));
    server.shutdown().await;
}

#[test]
fn missing_socket_has_clear_error() {
    let tmp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_nova"))
        .arg("--state-dir")
        .arg(tmp.path())
        .args(["node", "list"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "core is not running (no operator socket at {})\n",
            tmp.path().join("operator.sock").display()
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_fields_are_safe_for_terminal() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_pending(&PendingNode { parent_id: None, id: "beta".into(), name: "\x1b[31mevil\nrow".into(), address: "host".into(), pairing_endpoint: "host:123".into(), os: "linux".into(), user: "user".into(), fingerprint: "fp".into(), app: App::Client, role: None, source: PendingSource::Manual, first_seen: 1, expires_at: i64::MAX, inventory_json: None }, 1).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(["node", "list", "--pending"]).output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\nbeta\t�[31mevil�row\thost\tlinux\tuser\t<invalid>\n");
        server.shutdown().await;
    }).await.unwrap();
}

struct Noop;
impl nova_pair::Announcer for Noop {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> {
        Ok(())
    }
    fn withdraw(&self) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn add_and_approve_output() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let client = nova_pair::PairingClient::open(&tmp.path().join("client"), nova_pair::App::Client, nova_pair::ClientInfo { name: "Desk".into(), os: "linux".into(), user: "user".into() }).unwrap();
        let listener = client.start(std::sync::Arc::new(Noop), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let run = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_nova")).arg("--state-dir").arg(&dir).args(args).output().unwrap();
        let out = run(&["node", "add", &listener.endpoint.to_string()]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\ndesk\tDesk\t127.0.0.1\tlinux\tuser\t{}\n", client.fingerprint()));
        assert!(out.stderr.is_empty());
        let out = run(&["node", "approve", "desk", "--fingerprint", &client.fingerprint()]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout, b"approved desk as node\n");
        assert!(out.stderr.is_empty());
        listener.wait().await;
        assert_eq!(client.state(), nova_pair::State::Bound);
        let out = run(&["node", "revoke", "desk"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.stdout, b"revoked desk\n");
        assert!(out.stderr.is_empty());
        let out = run(&["node", "revoke", "missing"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr, b"not_found: unknown node missing\n");
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_approved_and_pending() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store
            .insert_node(&Node {
                id: "alpha".into(),
                display_name: "Alpha".into(),
                parent_id: None,
                os: "linux".into(),
                user: "user".into(),
                host: "host".into(),
                fingerprint: "fingerprint".into(),
                role: Role::Node,
                status: NodeStatus::Offline,
                bound_at: 1,
                last_seen: Some(42),
                client_version: None,
                inventory_json: None,
            })
            .unwrap();
        let mut unseen = store.get_node("alpha").unwrap();
        unseen.id = "omega".into();
        unseen.fingerprint = "other".into();
        unseen.last_seen = None;
        store.insert_node(&unseen).unwrap();
        store
            .insert_pending(
                &PendingNode { parent_id: None,
                    id: "beta".into(),
                    name: "Beta".into(),
                    address: "host".into(),
                    pairing_endpoint: "host:123".into(),
                    os: "linux".into(),
                    user: "user".into(),
                    fingerprint: "fp".into(),
                    app: App::Client,
                    role: None,
                    source: PendingSource::Manual,
                    first_seen: 1,
                    expires_at: i64::MAX,
                    inventory_json: None,
                },
                1,
            )
            .unwrap();
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        for (extra, expected) in [
            (
                vec![],
                "ID\tPARENT\tROLE\tSTATUS\tLAST SEEN\nalpha\t-\tnode\toffline\t1970-01-01 00:00:42\nomega\t-\tnode\toffline\tnever\n",
            ),
            (
                vec!["--pending"],
                "ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\nbeta\tBeta\thost\tlinux\tuser\t<invalid>\n",
            ),
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_nova"))
                .arg("--state-dir")
                .arg(&dir)
                .args(["node", "list"])
                .args(extra)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, expected.as_bytes());
            assert!(output.stderr.is_empty());
        }
        server.shutdown().await;
    })
    .await
    .unwrap();
}
