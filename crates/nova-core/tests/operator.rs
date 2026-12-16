#![cfg(unix)]
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    storage::{App, Node, NodeStatus, PendingNode, PendingSource, Role, Store},
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    time::Duration,
};

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_audit_uses_operator_actor() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        for (request, actor) in [
            (serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"],"actor":"mcp"}), "mcp"),
            (serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"],"actor":"script-x"}), "script-x"),
            (serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"]}), "operator"),
            (serde_json::json!({"id":1,"op":"fs","action":"stat","node":"alpha","path":"/","actor":"mcp"}), "mcp"),
            (serde_json::json!({"id":1,"op":"inventory","node":"alpha","refresh":true,"actor":"mcp"}), "mcp"),
        ] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["error"]["code"], "offline");
            assert_eq!(store.list_audit().unwrap().last().unwrap().actor, actor);
        }
        let before = store.list_audit().unwrap().len();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"exec","node":"alpha","argv":["true"],"actor":123})).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "invalid");
        assert_eq!(store.list_audit().unwrap().len(), before);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn attention_operator_socket() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap(); let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        let item = nova_core::storage::Attention { id: 0, node: "n".into(), session: "s".into(), kind: "needs_you".into(), title: "title".into(), cwd: "/".into(), detail: Some("private detail".into()), question_id: None, since: 1, created_at: 1, updated_at: 1, resolved_at: None, resolution: None };
        let (one, _) = store.upsert_attention(&item).unwrap();
        let mut second = item.clone(); second.kind = "failed".into();
        let (two, _) = store.upsert_attention(&second).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let request = |value: serde_json::Value| -> serde_json::Value {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap(); stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap(); writeln!(stream, "{value}").unwrap(); let mut line = String::new(); BufReader::new(stream).read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
        };
        let list = request(serde_json::json!({"id":99,"op":"attention","action":"list"}));
        assert_eq!(list["counts"], serde_json::json!({"needs_you":1,"failed":1,"finished":0,"notice":0,"attention":2})); assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let audit_before = store.list_audit().unwrap().len();
        let missing = request(serde_json::json!({"id":one.id,"op":"attention","action":"resolve"}));
        assert_eq!(missing["id"], one.id); assert_eq!(missing["error"]["code"], "invalid");
        assert_eq!(store.list_attention(true).unwrap().len(), 2); assert_eq!(store.list_audit().unwrap().len(), audit_before);
        let resolved = request(serde_json::json!({"id":"correlation","op":"attention","action":"resolve","attention_id":one.id,"note":"private note","actor":"mcp"}));
        assert_eq!(resolved["id"], "correlation"); assert_eq!(resolved["ok"], true);
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"resolve","attention_id":one.id}))["error"]["code"], "invalid");
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"dismiss","attention_id":999}))["error"]["code"], "not_found");
        assert_eq!(request(serde_json::json!({"id":99,"op":"attention","action":"dismiss","attention_id":two.id}))["ok"], true);
        let list = request(serde_json::json!({"id":99,"op":"attention","action":"list","all":true})); assert_eq!(list["items"].as_array().unwrap().len(), 2); assert_eq!(list["counts"]["attention"], 0);
        let audit = store.list_audit().unwrap(); let entry = audit.iter().find(|a| a.actor == "mcp" && a.action == "attention.resolve").unwrap(); assert!(!entry.params_json.contains("private"));
        server.shutdown().await;
    }).await.unwrap();
}

#[test]
fn operator_op_wire_roundtrip() {
    use nova_core::daemon::operator::Op;
    for (op, wire) in [
        (Op::NodeList, "node.list"),
        (Op::NodeAdd, "node.add"),
        (Op::NodeApprove, "node.approve"),
        (Op::NodeRevoke, "node.revoke"),
        (Op::Exec, "exec"),
        (Op::Fs, "fs"),
        (Op::Inventory, "inventory"),
    ] {
        assert_eq!(serde_json::to_value(op).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<Op>(serde_json::json!(wire)).unwrap(),
            op
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn child_approval_and_listing() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let old = tmp.path().join("v2.db");
        let db = rusqlite::Connection::open(&old).unwrap();
        db.execute_batch(include_str!("fixtures/schema-v2.sql")).unwrap();
        db.pragma_update(None, "user_version", 2).unwrap();
        db.execute_batch(r#"INSERT INTO pending_nodes (id,name,address,pairing_endpoint,os,user,fingerprint,source,first_seen,expires_at,parent_id) VALUES ('parent/wsl','WSL','via parent','{"hostname":"wsl"}','linux','user','child:parent/wsl','relayed',1,9223372036854775807,'parent');"#).unwrap();
        drop(db);
        std::fs::copy(&old, dir.join("core.db")).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "parent".into(), display_name: "Parent".into(), parent_id: None, os: "windows".into(), user: "u".into(), host: "host".into(), fingerprint: "fp".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        store.upsert_pending_child("parent/other", "parent", "WSL", "linux", "user", 1, i64::MAX).unwrap();
        let inventory = r#"{"hostname":"wsl"}"#;
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = |value: serde_json::Value| -> serde_json::Value {
            writeln!(stream, "{value}").unwrap();
            let mut line = String::new(); reader.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let pending = request(serde_json::json!({"id":1,"op":"node.list","pending":true}));
        assert_eq!(pending["pending"][0]["parent"], "parent");
        let child = pending["pending"].as_array().unwrap().iter().find(|n| n["id"] == "parent/wsl").unwrap();
        assert_eq!(child["address"], "via parent");
        assert!(child.get("pairing_endpoint").is_none());
        let before = store.list_audit().unwrap().len();
        let refused = request(serde_json::json!({"id":2,"op":"node.approve","node_id":"parent/wsl","fingerprint":"abc"}));
        assert_eq!(refused["error"], serde_json::json!({"code":"invalid","message":"children are approved through their parent; no fingerprint"}));
        assert!(store.get_node("parent/wsl").is_err());
        assert!(store.get_pending("parent/wsl").is_ok());
        assert_eq!(store.list_audit().unwrap().len(), before);
        let approved = request(serde_json::json!({"id":3,"op":"node.approve","node_id":"parent/wsl"}));
        assert_eq!(approved["node"], serde_json::json!({"id":"parent/wsl","role":"node"}));
        let node = store.get_node("parent/wsl").unwrap();
        assert_eq!(node.parent_id.as_deref(), Some("parent"));
        assert_eq!(node.inventory_json.as_deref(), Some(inventory));
        assert_eq!((node.display_name.as_str(), node.os.as_str(), node.user.as_str(), node.status), ("WSL", "linux", "user", NodeStatus::Offline));
        assert!(store.get_pending("parent/wsl").is_err());
        assert!(store.list_certificates("parent/wsl").unwrap().is_empty());
        let audit = store.list_audit().unwrap();
        assert_eq!(audit.len(), before + 1);
        assert_eq!(audit.last().unwrap().action, "node.approve");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&audit.last().unwrap().params_json).unwrap(), serde_json::json!({"parent":"parent"}));
        let list = request(serde_json::json!({"id":4,"op":"node.list"}));
        assert!(list["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "parent/wsl" && n["parent"] == "parent"));
        store.set_node_status("parent", NodeStatus::Revoked).unwrap();
        let before = store.list_audit().unwrap().len();
        let refused = request(serde_json::json!({"id":5,"op":"node.approve","node_id":"parent/other"}));
        assert_eq!(refused["error"]["code"], "conflict");
        assert!(store.get_pending("parent/other").is_ok());
        assert!(store.get_node("parent/other").is_err());
        assert_eq!(store.list_audit().unwrap().len(), before);
        let normal = request(serde_json::json!({"id":6,"op":"node.approve","node_id":"normal"}));
        assert_eq!(normal["error"], serde_json::json!({"code":"invalid","message":"missing node_id or fingerprint"}));
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_parent_revokes_children_but_child_revoke_is_local() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        for (id, parent) in [
            ("parent", None),
            ("parent/a", Some("parent")),
            ("parent/b", Some("parent")),
        ] {
            store
                .insert_node(&Node {
                    id: id.into(),
                    display_name: id.into(),
                    parent_id: parent.map(str::to_string),
                    os: "linux".into(),
                    user: "user".into(),
                    host: "host".into(),
                    fingerprint: id.into(),
                    role: Role::Node,
                    status: NodeStatus::Offline,
                    bound_at: 1,
                    last_seen: None,
                    client_version: None,
                    inventory_json: None,
                })
                .unwrap();
        }
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        for id in ["parent/a", "parent"] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            writeln!(
                stream,
                "{}",
                serde_json::json!({"id":1,"op":"node.revoke","node_id":id})
            )
            .unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["ok"], true, "{response}");
            if id == "parent/a" {
                assert_eq!(
                    store.get_node("parent").unwrap().status,
                    NodeStatus::Offline
                );
                assert_eq!(
                    store.get_node("parent/b").unwrap().status,
                    NodeStatus::Offline
                );
            }
        }
        assert_eq!(
            store.get_node("parent/b").unwrap().status,
            NodeStatus::Revoked
        );
        assert!(store
            .list_audit()
            .unwrap()
            .iter()
            .any(|a| a.action == "node.revoke" && a.target_node.as_deref() == Some("parent/b")));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn store_errors_include_cause() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
        db.execute_batch("ALTER TABLE nodes RENAME TO nodes_unavailable")
            .unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        writeln!(stream, "{}", serde_json::json!({"id":1,"op":"node.list"})).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["error"]["code"], "internal");
        assert!(response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no such table: nodes"));
        server.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_offline_unknown_and_queue() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"exec","node":"missing","argv":["true"]}), serde_json::json!({"id":1,"ok":false,"error":{"code":"not_found","message":"node not found: missing"}})),
            (serde_json::json!({"id":2,"op":"exec","node":"alpha","argv":["true"]}), serde_json::json!({"id":2,"ok":false,"error":{"code":"offline","message":"node alpha is offline"}})),
            (serde_json::json!({"id":3,"op":"exec","node":"alpha","argv":["true"],"queue_ttl_secs":60}), serde_json::json!({"id":3,"event":"queued"})),
        ] {
            let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_inventory_and_missing_nodes() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        for id in ["alpha", "empty"] {
            store.insert_node(&Node { id: id.into(), display_name: id.into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: id.into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: None }).unwrap();
        }
        let inventory = serde_json::json!({"hostname":"host","os":"linux","extra":"retained"});
        store.set_node_inventory("alpha", &inventory.to_string(), 42).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"inventory","node":"alpha"}), serde_json::json!({"id":1,"ok":true,"inventory":inventory,"updated_at":42})),
            (serde_json::json!({"id":2,"op":"inventory","node":"missing"}), serde_json::json!({"id":2,"ok":false,"error":{"code":"not_found","message":"unknown node missing"}})),
            (serde_json::json!({"id":3,"op":"inventory","node":"empty"}), serde_json::json!({"id":3,"ok":false,"error":{"code":"not_found","message":"no inventory for empty"}})),
            (serde_json::json!({"id":4,"op":"inventory","node":"alpha","refresh":true}), serde_json::json!({"id":4,"ok":false,"error":{"code":"offline","message":"node alpha is offline"}})),
        ] {
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn insecure_state_directory_is_rejected() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = match serve::start(Config {
            state_dir: dir,
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        {
            Ok(server) => {
                server.shutdown().await;
                panic!("insecure directory accepted")
            }
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("state directory must be private"),
            "{error}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_request_is_rejected_and_closed() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let mut stream = UnixStream::connect(dir.join("operator.sock")).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(stream, "{}", "x".repeat(65537)).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), serde_json::json!({"id":null,"ok":false,"error":{"code":"invalid","message":"request too large"}}));
        line.clear();
        assert_eq!(reader.read_line(&mut line).unwrap(), 0);
        server.shutdown().await;
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_lists_nodes_and_rejects_unknown_operations() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&Node { id: "alpha".into(), display_name: "Alpha".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: Some(42), client_version: None, inventory_json: None }).unwrap();
        store.insert_node(&Node { id: "zeta".into(), display_name: "Zeta".into(), parent_id: None, os: "linux".into(), user: "user".into(), host: "host".into(), fingerprint: "fingerprint2".into(), role: Role::Node, status: NodeStatus::Offline, bound_at: 1, last_seen: None, client_version: None, inventory_json: Some(r#"{"os":"linux","os_version":"6.8"}"#.into()) }).unwrap();
        store.insert_pending(&PendingNode { parent_id: None, id: "beta".into(), name: "Beta".into(), address: "host".into(), pairing_endpoint: "host:123".into(), inventory_json: None, os: "linux".into(), user: "user".into(), fingerprint: "fp".into(), app: App::Client, role: None, source: PendingSource::Manual, first_seen: 1, expires_at: i64::MAX }, 1).unwrap();
        let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
        let path = dir.join("operator.sock");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let mut stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for (request, expected) in [
            (serde_json::json!({"id":1,"op":"node.list","pending":false}), serde_json::json!({"id":1,"ok":true,"nodes":[{"id":"alpha","parent":null,"role":"node","status":"offline","last_seen":42,"os":null},{"id":"zeta","parent":null,"role":"node","status":"offline","last_seen":null,"os":"linux 6.8"}]})),
            (serde_json::json!({"id":2,"op":"node.list","pending":true}), serde_json::json!({"id":2,"ok":true,"pending":[{"id":"beta","parent":null,"name":"Beta","address":"host","os":"linux","user":"user","fingerprint":"fp","app":"client","expires_at":i64::MAX}]})),
            (serde_json::json!({"id":3,"op":"unknown"}), serde_json::json!({"id":3,"ok":false,"error":{"code":"unsupported","message":"unsupported operation"}})),
        ] {
            writeln!(stream, "{request}").unwrap();
            let mut line = String::new(); reader.read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), expected);
        }
        server.shutdown().await;
    }).await.unwrap();
}
