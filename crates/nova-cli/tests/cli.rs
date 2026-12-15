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
        store
            .insert_pending(
                &PendingNode {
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
                "ID\tROLE\tSTATUS\tLAST SEEN\nalpha\tnode\toffline\t42\n",
            ),
            (
                vec!["--pending"],
                "ID\tNAME\tADDRESS\tOS\tUSER\tFINGERPRINT\nbeta\tBeta\thost\tlinux\tuser\tfp\n",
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
