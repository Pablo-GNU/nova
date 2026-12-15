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

// ---- T4b regression tests (verifier) ----

#[test]
fn online_rejects_nonpositive_ttl() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    for ttl in [0, -1] {
        assert_eq!(
            r.dispatch(req("t", "win-desktop", Some(ttl)), 2).unwrap(),
            Dispatch::Rejected {
                code: ErrorCode::Invalid,
                message: format!("ttl must be positive, got {ttl}")
            }
        );
        assert!(s.get_task("t").is_err());
    }
}

#[test]
fn late_child_hello_cannot_restore_reachability() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    r.node_offline("win-desktop", "EOF", 2).unwrap();
    let _ = r.node_online("win-desktop/wsl", 3);
    assert!(matches!(
        r.dispatch(req("t", "win-desktop/wsl", None), 4).unwrap(),
        Dispatch::Rejected {
            code: ErrorCode::Offline,
            ..
        }
    ));
}

fn pair() -> (tempfile::TempDir, Store, Store) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("db");
    let a = Store::open(&p).unwrap();
    for n in store().list_nodes().unwrap() {
        a.insert_node(&n).unwrap();
    }
    (d, a, Store::open(p).unwrap())
}

#[test]
fn failed_dequeue_audit_rolls_back() {
    let (d, a, b) = pair();
    let r = Runtime::new(&a);
    r.dispatch(req("t", "win-desktop", Some(10)), 1).unwrap();
    rusqlite::Connection::open(d.path().join("db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON audit_log
         WHEN NEW.action='task.dequeued'
         BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
        )
        .unwrap();
    assert!(r.node_online("win-desktop", 2).is_err());
    assert_eq!(b.get_task("t").unwrap().state, TaskState::Queued);
    assert_eq!(b.get_node("win-desktop").unwrap().status, NodeStatus::Offline);
    assert_eq!(actions(&b).len(), 1);
}

#[test]
fn concurrent_hello_audits_once() {
    let (_d, a, mut b) = pair();
    let r = Runtime::new(&a);
    for i in 0..20 {
        let t = i * 10 + 1;
        r.dispatch(req(&format!("old{i}"), "win-desktop", Some(1)), t)
            .unwrap();
        r.dispatch(req(&format!("new{i}"), "win-desktop", Some(2)), t)
            .unwrap();
        let gate = std::sync::Barrier::new(2);
        let (x, y) = std::thread::scope(|s| {
            let db = &mut b;
            let g = &gate;
            let h = s.spawn(move || {
                g.wait();
                Runtime::new(db).node_online("win-desktop", t + 1).unwrap()
            });
            gate.wait();
            (r.node_online("win-desktop", t + 1).unwrap(), h.join().unwrap())
        });
        assert_ne!(x.transitioned, y.transitioned);
        assert_eq!(x.expired.len() + y.expired.len(), 1);
        assert_eq!(
            x.deliver
                .into_iter()
                .chain(y.deliver)
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            [format!("new{i}")]
        );
        r.node_offline("win-desktop", "EOF", t + 2).unwrap();
    }
    assert_eq!(
        actions(&a).iter().filter(|e| e.0 == "node.online").count(),
        20
    );
}

#[test]
fn concurrent_dispatch_reconnect_never_strands_tasks() {
    let (_d, a, mut b) = pair();
    let r = Runtime::new(&a);
    for i in 0..30 {
        let t = 10 * i + 1;
        let id = format!("live{i}");
        let old = format!("old{i}");
        r.dispatch(req(&old, "win-desktop", Some(1)), t).unwrap();
        let gate = std::sync::Barrier::new(2);
        let (x, y) = std::thread::scope(|s| {
            let db = &mut b;
            let g = &gate;
            let v = &id;
            let h = s.spawn(move || {
                let q = Runtime::new(db);
                g.wait();
                let y = q.dispatch(req(v, "win-desktop", Some(10)), t + 1).unwrap();
                q.sweep(t + 1).unwrap();
                y
            });
            gate.wait();
            (r.node_online("win-desktop", t + 1).unwrap(), h.join().unwrap())
        });
        assert!(x.deliver.iter().all(|v| v.id == id));
        assert_eq!(a.get_task(&old).unwrap().state, TaskState::Expired);
        assert_eq!(
            x.deliver.len() + usize::from(matches!(y, Dispatch::Deliver(_))),
            1
        );
        assert_eq!(a.get_task(&id).unwrap().state, TaskState::Running);
        r.node_offline("win-desktop", "EOF", t + 2).unwrap();
    }
}

// ---- T4b additional tests ----

#[test]
fn child_hello_refused_while_parent_offline_changes_nothing() {
    let s = store();
    let r = Runtime::new(&s);
    assert!(r.node_online("win-desktop/wsl", 3).is_err());
    let n = s.get_node("win-desktop/wsl").unwrap();
    assert_eq!((n.status, n.last_seen), (NodeStatus::Offline, None));
    assert!(s.list_audit().unwrap().is_empty());
    r.node_online("win-desktop", 4).unwrap();
    assert!(r.node_online("win-desktop/wsl", 5).unwrap().transitioned);
}

#[test]
fn child_of_revoked_parent_is_not_a_target_even_with_queue() {
    let s = store();
    s.set_node_status("win-desktop", NodeStatus::Revoked).unwrap();
    let before = s.list_audit().unwrap().len();
    for (id, ttl) in [("interactive", None), ("queued", Some(60))] {
        assert_eq!(
            Runtime::new(&s)
                .dispatch(req(id, "win-desktop/wsl", ttl), 3)
                .unwrap(),
            Dispatch::Rejected {
                code: ErrorCode::NotFound,
                message: "node not found: win-desktop/wsl".into()
            }
        );
        assert!(s.get_task(id).is_err());
    }
    assert_eq!(s.list_audit().unwrap().len(), before);
}

#[test]
fn child_is_target_only_while_all_ancestors_online() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    r.node_online("win-desktop/wsl", 2).unwrap();
    // simulate a stale row: child online while parent offline
    s.set_node_status("win-desktop", NodeStatus::Offline).unwrap();
    assert!(matches!(
        r.dispatch(req("t", "win-desktop/wsl", None), 3).unwrap(),
        Dispatch::Rejected {
            code: ErrorCode::Offline,
            ..
        }
    ));
    assert!(s.get_task("t").is_err());
    // with queueing it is queued, not delivered
    assert!(matches!(
        r.dispatch(req("q", "win-desktop/wsl", Some(60)), 3).unwrap(),
        Dispatch::Queued(_)
    ));
}

#[test]
fn ttl_validated_before_presence_online_and_offline() {
    let s = store();
    let r = Runtime::new(&s);
    for ttl in [0, -1] {
        let want = Dispatch::Rejected {
            code: ErrorCode::Invalid,
            message: format!("ttl must be positive, got {ttl}"),
        };
        assert_eq!(r.dispatch(req("t", "win-desktop", Some(ttl)), 2).unwrap(), want);
    }
    assert!(s.list_audit().unwrap().is_empty());
}

#[test]
fn storage_error_during_hello_propagates_and_rolls_back() {
    let (d, a, _b) = pair();
    let r = Runtime::new(&a);
    r.dispatch(req("t", "win-desktop", Some(10)), 1).unwrap();
    rusqlite::Connection::open(d.path().join("db"))
        .unwrap()
        .execute_batch("DROP TABLE tasks;")
        .unwrap_or_default();
    assert!(r.node_online("win-desktop", 2).is_err());
    assert_eq!(a.get_node("win-desktop").unwrap().status, NodeStatus::Offline);
}

#[test]
fn rollback_of_dispatch_and_offline_and_sweep_and_reset() {
    let (d, a, b) = pair();
    let r = Runtime::new(&a);
    r.node_online("win-desktop", 1).unwrap();
    r.dispatch(req("q", "win-desktop/wsl", Some(1)), 1).unwrap();
    rusqlite::Connection::open(d.path().join("db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON audit_log
         WHEN NEW.action IN ('node.offline','task.expired','task.queued','task.rejected')
         BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
        )
        .unwrap();
    let before = actions(&b).len();
    // node_offline: audit fails -> node stays online
    assert!(r.node_offline("win-desktop", "x", 5).is_err());
    assert_eq!(b.get_node("win-desktop").unwrap().status, NodeStatus::Online);
    assert!(r.reset_all_offline(5).is_err());
    assert_eq!(b.get_node("win-desktop").unwrap().status, NodeStatus::Online);
    // sweep: audit fails -> task stays queued
    assert!(r.sweep(100).is_err());
    assert_eq!(b.get_task("q").unwrap().state, TaskState::Queued);
    // dispatch queued branch: insert rolled back
    assert!(r.dispatch(req("n", "win-desktop/wsl", Some(5)), 6).is_err());
    assert!(b.get_task("n").is_err());
    // dispatch rejected branch audit failure
    assert!(r.dispatch(req("m", "win-desktop/wsl", None), 6).is_err());
    assert_eq!(actions(&b).len(), before);
}

#[test]
fn requeue_undelivered_opted_in_goes_back_to_queue() {
    let s = store();
    let r = Runtime::new(&s);
    r.dispatch(req("q", "win-desktop", Some(100)), 10).unwrap();
    let got = r.node_online("win-desktop", 20).unwrap();
    assert_eq!(got.deliver.len(), 1);
    r.node_offline("win-desktop", "send failed", 21).unwrap();
    let out = r
        .requeue_undelivered("win-desktop", &["q".to_string()], 22)
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].state, TaskState::Queued);
    let t = s.get_task("q").unwrap();
    assert_eq!((t.state, t.started_at), (TaskState::Queued, None));
    assert!(actions(&s).contains(&("task.requeued".into(), Some("win-desktop".into()))));
    // delivered again on the next hello
    let again = r.node_online("win-desktop", 30).unwrap();
    assert_eq!(
        again
            .deliver
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["q"]
    );
}

#[test]
fn requeue_undelivered_interactive_or_expired_is_failed_never_run_later() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    assert!(matches!(
        r.dispatch(req("i", "win-desktop", None), 2).unwrap(),
        Dispatch::Deliver(_)
    ));
    r.dispatch(req("e", "win-desktop/wsl", Some(5)), 2).unwrap();
    r.node_online("win-desktop/wsl", 3).unwrap(); // delivers e
    r.node_offline("win-desktop", "eof", 10).unwrap();
    let out = r
        .requeue_undelivered("win-desktop", &["i".to_string()], 11)
        .unwrap();
    assert_eq!(out[0].state, TaskState::Failed);
    assert_eq!(s.get_task("i").unwrap().state, TaskState::Failed);
    assert!(actions(&s).contains(&("task.undelivered".into(), Some("win-desktop".into()))));
    // opted-in but TTL already elapsed: failed
    let out = r
        .requeue_undelivered("win-desktop/wsl", &["e".to_string()], 11)
        .unwrap();
    assert_eq!(out[0].state, TaskState::Failed);
}

#[test]
fn requeue_undelivered_on_online_node_fails_instead_of_stranding() {
    let s = store();
    let r = Runtime::new(&s);
    r.dispatch(req("q", "win-desktop", Some(100)), 1).unwrap();
    r.node_online("win-desktop", 2).unwrap(); // q running
    let out = r
        .requeue_undelivered("win-desktop", &["q".to_string()], 3)
        .unwrap();
    assert_eq!(out[0].state, TaskState::Failed);
    assert!(s.list_queued("win-desktop", 3).unwrap().is_empty());
}

#[test]
fn requeue_undelivered_skips_non_running_and_rejects_foreign_or_unknown() {
    let s = store();
    let r = Runtime::new(&s);
    r.dispatch(req("q", "win-desktop", Some(100)), 10).unwrap(); // queued
    let out = r
        .requeue_undelivered("win-desktop", &["q".to_string()], 11)
        .unwrap();
    assert!(out.is_empty());
    assert_eq!(s.get_task("q").unwrap().state, TaskState::Queued);
    assert!(r
        .requeue_undelivered("win-desktop/wsl", &["q".to_string()], 11)
        .is_err());
    assert!(r
        .requeue_undelivered("win-desktop", &["nope".to_string()], 11)
        .is_err());
    assert_eq!(s.get_task("q").unwrap().state, TaskState::Queued);
}

#[test]
fn offline_does_not_requeue_running_tasks() {
    // No delivery acknowledgement exists in the protocol (§6.2): a running task may
    // have started on the client and keeps running locally (§6.3), so node_offline
    // leaves it running.
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    r.dispatch(req("r", "win-desktop", None), 2).unwrap();
    r.node_offline("win-desktop", "eof", 3).unwrap();
    assert_eq!(s.get_task("r").unwrap().state, TaskState::Running);
}

#[test]
fn online_opt_in_survives_failed_delivery() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    r.dispatch(req("t", "win-desktop", Some(60)), 2).unwrap();
    r.node_offline("win-desktop", "send failed", 3).unwrap();
    let recovered = r.requeue_undelivered("win-desktop", &["t".into()], 4).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].state, TaskState::Queued);
    assert_eq!(recovered[0].ttl_secs, Some(60));
    assert_eq!(recovered[0].created_at, 2);
    assert_eq!(recovered[0].started_at, None);
    let reconnect = r.node_online("win-desktop", 5).unwrap();
    assert_eq!(reconnect.deliver.len(), 1);
    assert_eq!(reconnect.deliver[0].id, "t");
}

#[test]
fn requeue_uses_dispatch_reachability_for_stale_online_child() {
    let s = store();
    let r = Runtime::new(&s);
    r.node_online("win-desktop", 1).unwrap();
    r.node_online("win-desktop/wsl", 2).unwrap();
    assert!(matches!(
        r.dispatch(req("t", "win-desktop/wsl", Some(60)), 3).unwrap(),
        Dispatch::Deliver(_)
    ));
    // stale row: child still online, parent offline (child is unreachable)
    s.set_node_status("win-desktop", NodeStatus::Offline).unwrap();
    assert_eq!(s.get_node("win-desktop/wsl").unwrap().status, NodeStatus::Online);
    let out = r
        .requeue_undelivered("win-desktop/wsl", &["t".into()], 4)
        .unwrap();
    assert_eq!(out[0].state, TaskState::Queued);
    assert_eq!(out[0].created_at, 3);
}

#[test]
fn sqlite_rollback_prevents_direct_autocommit() {
    let (d, a, b) = pair();
    rusqlite::Connection::open(d.path().join("db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop BEFORE INSERT ON audit_log
             BEGIN SELECT RAISE(ROLLBACK,'stop'); END;",
        )
        .unwrap();

    let result = a.transaction(|s| {
        assert!(Runtime::new(s).node_online("win-desktop", 1).is_err());
        s.set_node_status("win-desktop", NodeStatus::Online)?;
        Ok(())
    });

    assert!(result.is_err());
    assert!(actions(&b).is_empty());
    assert_eq!(b.get_node("win-desktop").unwrap().status, NodeStatus::Offline);
}
