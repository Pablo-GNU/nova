//! Public-API tests for the core runtime bookkeeping (design §6.3, §7).

use nova_core::runtime::*;
use nova_core::storage::*;
use nova_proto::ErrorCode;

fn node(id: &str, parent: Option<&str>, role: Role, status: NodeStatus) -> Node {
    Node {
        id: id.into(),
        display_name: id.into(),
        parent_id: parent.map(Into::into),
        os: "linux".into(),
        user: "u".into(),
        host: "h".into(),
        fingerprint: format!("fp-{id}"),
        role,
        status,
        bound_at: 1,
        last_seen: None,
        client_version: None,
        inventory_json: None,
    }
}

fn store() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.insert_node(&node("win-desktop", None, Role::Node, NodeStatus::Offline))
        .unwrap();
    s.insert_node(&node(
        "win-desktop/wsl",
        Some("win-desktop"),
        Role::Node,
        NodeStatus::Offline,
    ))
    .unwrap();
    s.insert_node(&node("ctl", None, Role::Control, NodeStatus::Offline))
        .unwrap();
    s.insert_node(&node("gone", None, Role::Node, NodeStatus::Revoked))
        .unwrap();
    s
}

fn req(task: &str, node: &str, ttl: Option<i64>) -> DispatchRequest {
    DispatchRequest {
        task_id: task.into(),
        node_id: node.into(),
        kind: "exec.run".into(),
        request_json: "{}".into(),
        queue_ttl_secs: ttl,
    }
}

fn actions(s: &Store) -> Vec<(String, Option<String>)> {
    s.list_audit()
        .unwrap()
        .into_iter()
        .map(|e| (e.action, e.target_node))
        .collect()
}

#[test]
fn online_offline_persisted_and_audited() {
    let s = store();
    let rt = Runtime::new(&s);
    let r = rt.node_online("win-desktop", 100).unwrap();
    assert!(r.transitioned);
    let n = s.get_node("win-desktop").unwrap();
    assert_eq!((n.status, n.last_seen), (NodeStatus::Online, Some(100)));
    // repeat hello: last_seen moves, no new audit entry
    let r = rt.node_online("win-desktop", 110).unwrap();
    assert!(!r.transitioned);
    assert_eq!(s.get_node("win-desktop").unwrap().last_seen, Some(110));
    assert_eq!(
        actions(&s),
        vec![("node.online".into(), Some("win-desktop".into()))]
    );

    let changed = rt.node_offline("win-desktop", "heartbeat", 120).unwrap();
    assert_eq!(changed, vec!["win-desktop".to_string()]);
    let n = s.get_node("win-desktop").unwrap();
    assert_eq!((n.status, n.last_seen), (NodeStatus::Offline, Some(120)));
    assert!(rt.node_offline("win-desktop", "again", 130).unwrap().is_empty());
    let a = s.list_audit().unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(a[1].action, "node.offline");
    assert_eq!(a[1].actor, "core");
    assert!(a[1].params_json.contains("heartbeat"));
    assert_eq!(s.verify_chain().unwrap(), ChainStatus::Valid { entries: 2 });
}

#[test]
fn revoked_or_unknown_cannot_go_online() {
    let s = store();
    let rt = Runtime::new(&s);
    assert!(rt.node_online("gone", 5).is_err());
    assert!(rt.node_online("nobody", 5).is_err());
    assert_eq!(s.get_node("gone").unwrap().status, NodeStatus::Revoked);
    assert!(s.list_audit().unwrap().is_empty());
    // disconnect of a revoked node leaves it revoked
    assert!(rt.node_offline("gone", "x", 6).unwrap().is_empty());
    assert_eq!(s.get_node("gone").unwrap().status, NodeStatus::Revoked);
}

#[test]
fn parent_offline_takes_children_offline() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.node_online("win-desktop", 1).unwrap();
    rt.node_online("win-desktop/wsl", 2).unwrap();
    let changed = rt.node_offline("win-desktop", "eof", 3).unwrap();
    assert_eq!(changed, vec!["win-desktop".to_string(), "win-desktop/wsl".to_string()]);
    assert_eq!(s.get_node("win-desktop/wsl").unwrap().status, NodeStatus::Offline);
    // child offline does not touch the parent
    rt.node_online("win-desktop", 4).unwrap();
    rt.node_online("win-desktop/wsl", 4).unwrap();
    assert_eq!(
        rt.node_offline("win-desktop/wsl", "pipe eof", 5).unwrap(),
        vec!["win-desktop/wsl".to_string()]
    );
    assert_eq!(s.get_node("win-desktop").unwrap().status, NodeStatus::Online);
}

#[test]
fn core_restart_marks_everything_offline() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.node_online("win-desktop", 1).unwrap();
    rt.node_online("ctl", 1).unwrap();
    let changed = rt.reset_all_offline(50).unwrap();
    assert_eq!(changed, vec!["ctl".to_string(), "win-desktop".to_string()]);
    assert_eq!(s.get_node("win-desktop").unwrap().status, NodeStatus::Offline);
    assert_eq!(s.get_node("gone").unwrap().status, NodeStatus::Revoked);
}

#[test]
fn online_node_delivers_now_and_records_running_task() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.node_online("win-desktop", 10).unwrap();
    match rt.dispatch(req("t1", "win-desktop", None), 20).unwrap() {
        Dispatch::Deliver(t) => {
            assert_eq!(
                (t.id.as_str(), t.state, t.started_at),
                ("t1", TaskState::Running, Some(20))
            );
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(s.get_task("t1").unwrap().state, TaskState::Running);
}

#[test]
fn offline_not_queued_is_rejected_and_stores_nothing() {
    let s = store();
    let rt = Runtime::new(&s);
    match rt.dispatch(req("t1", "win-desktop", None), 20).unwrap() {
        Dispatch::Rejected { code, message } => {
            assert_eq!(code, ErrorCode::Offline);
            assert!(message.contains("win-desktop"));
        }
        o => panic!("{o:?}"),
    }
    assert!(s.get_task("t1").is_err());
    assert!(s.list_queued("win-desktop", 20).unwrap().is_empty());
}

#[test]
fn offline_with_queue_stores_task_with_ttl() {
    let s = store();
    let rt = Runtime::new(&s);
    let t = match rt.dispatch(req("t1", "win-desktop", Some(600)), 20).unwrap() {
        Dispatch::Queued(t) => t,
        o => panic!("{o:?}"),
    };
    assert_eq!(
        (t.state, t.ttl_secs, t.created_at),
        (TaskState::Queued, Some(600), 20)
    );
    assert_eq!(s.get_task("t1").unwrap(), t);
    assert!(actions(&s).contains(&("task.queued".into(), Some("win-desktop".into()))));
}

#[test]
fn queue_ttl_must_be_positive() {
    let s = store();
    let rt = Runtime::new(&s);
    for ttl in [0, -5] {
        match rt.dispatch(req("t1", "win-desktop", Some(ttl)), 20).unwrap() {
            Dispatch::Rejected { code, .. } => assert_eq!(code, ErrorCode::Invalid),
            o => panic!("{o:?}"),
        }
    }
    assert!(s.get_task("t1").is_err());
}

#[test]
fn revoked_control_and_unknown_are_never_targets() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.node_online("ctl", 1).unwrap();
    for (n, ttl) in [
        ("gone", None),
        ("gone", Some(60)),
        ("ctl", None),
        ("ctl", Some(60)),
        ("nobody", None),
    ] {
        match rt.dispatch(req("t1", n, ttl), 20).unwrap() {
            Dispatch::Rejected { code, .. } => assert_eq!(code, ErrorCode::NotFound, "{n}"),
            o => panic!("{o:?}"),
        }
        assert!(s.get_task("t1").is_err());
    }
}

#[test]
fn reconnect_before_ttl_delivers_in_order_and_starts() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.dispatch(req("a", "win-desktop", Some(600)), 10).unwrap();
    rt.dispatch(req("b", "win-desktop", Some(600)), 11).unwrap();
    rt.dispatch(req("other", "win-desktop/wsl", Some(600)), 12)
        .unwrap();
    let r = rt.node_online("win-desktop", 100).unwrap();
    let ids: Vec<_> = r.deliver.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert!(r
        .deliver
        .iter()
        .all(|t| t.state == TaskState::Running && t.started_at == Some(100)));
    assert!(r.expired.is_empty());
    assert_eq!(s.get_task("other").unwrap().state, TaskState::Queued);
    // second reconnect delivers nothing again
    rt.node_offline("win-desktop", "x", 101).unwrap();
    assert!(rt.node_online("win-desktop", 102).unwrap().deliver.is_empty());
}

#[test]
fn reconnect_after_ttl_expires_audits_and_never_delivers() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.dispatch(req("old", "win-desktop", Some(50)), 10).unwrap(); // expires at 60
    rt.dispatch(req("fresh", "win-desktop", Some(600)), 20).unwrap();
    let r = rt.node_online("win-desktop", 60).unwrap(); // boundary: created+ttl <= now
    assert_eq!(
        r.deliver.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["fresh"]
    );
    assert_eq!(
        r.expired.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["old"]
    );
    let old = s.get_task("old").unwrap();
    assert_eq!((old.state, old.finished_at), (TaskState::Expired, Some(60)));
    let exp: Vec<_> = s
        .list_audit()
        .unwrap()
        .into_iter()
        .filter(|e| e.action == "task.expired")
        .collect();
    assert_eq!(exp.len(), 1);
    assert_eq!(exp[0].target_node.as_deref(), Some("win-desktop"));
    assert!(exp[0].params_json.contains("old"));
}

#[test]
fn sweep_expires_exactly_at_boundary() {
    let s = store();
    let rt = Runtime::new(&s);
    rt.dispatch(req("a", "win-desktop", Some(100)), 10).unwrap(); // 110
    rt.dispatch(req("b", "win-desktop/wsl", Some(100)), 10).unwrap();
    rt.dispatch(req("c", "win-desktop", None), 10)
        .unwrap_err_or_rejected();
    assert!(rt.sweep(109).unwrap().is_empty());
    assert_eq!(s.get_task("a").unwrap().state, TaskState::Queued);
    let out = rt.sweep(110).unwrap();
    let mut ids: Vec<_> = out.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(s.get_task("a").unwrap().state, TaskState::Expired);
    assert!(rt.sweep(500).unwrap().is_empty());
    assert_eq!(
        s.list_audit()
            .unwrap()
            .iter()
            .filter(|e| e.action == "task.expired")
            .count(),
        2
    );
}

trait Ignore {
    fn unwrap_err_or_rejected(self);
}
impl Ignore for nova_core::storage::Result<Dispatch> {
    fn unwrap_err_or_rejected(self) {
        assert!(matches!(self.unwrap(), Dispatch::Rejected { .. }));
    }
}
