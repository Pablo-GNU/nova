//! Core-side runtime bookkeeping (design §6.3, §7): node presence, the dispatch
//! decision (deliver / reject offline / queue) and the TTL queue.
//!
//! Pure bookkeeping over [`Store`]: no sockets, no timers, no execution. Every
//! function takes `now` (UTC Unix seconds), so tests need no clock.
//!
//! Child nodes (design §2): a child such as `win-desktop/wsl` is an ordinary node row
//! whose `parent_id` is its parent. It is reachable only through its parent, so
//! taking a parent offline also takes its descendants offline; a parent coming
//! online does not bring children online (each child reports its own hello).

use crate::storage::{Error, NewAuditEntry, Node, NodeStatus, Result, Store, Task, TaskState};
use nova_proto::ErrorCode;

const ACTOR: &str = "core";

/// A request to run something on a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRequest {
    /// Task id (ULID), chosen by the caller.
    pub task_id: String,
    pub node_id: String,
    /// `exec.run`, `fs.read`, ...
    pub kind: String,
    pub request_json: String,
    /// `Some(ttl)`: the operator opted in to queueing (`nova exec --queue --ttl`).
    pub queue_ttl_secs: Option<i64>,
}

/// What the caller must do with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// Node online: send it now. The task row is already `running`.
    Deliver(Task),
    /// Node offline and queueing opted in: stored as `queued`.
    Queued(Task),
    /// Answer the requester with `error {code, message}`; nothing was stored.
    Rejected { code: ErrorCode, message: String },
}

/// Result of a node coming online.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconnect {
    /// False when the node was already online (only `last_seen` moved).
    pub transitioned: bool,
    /// Still-valid queued tasks, oldest first, already marked `running`.
    pub deliver: Vec<Task>,
    /// Tasks (any node) whose TTL elapsed, now `expired`; never to be delivered.
    pub expired: Vec<Task>,
}

pub struct Runtime<'a> {
    store: &'a Store,
}

impl<'a> Runtime<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    fn audit(
        &self,
        ts: i64,
        action: &str,
        node: &str,
        params: String,
        outcome: &str,
    ) -> Result<()> {
        self.store.append_audit(&NewAuditEntry {
            ts,
            actor: ACTOR.into(),
            action: action.into(),
            target_node: Some(node.into()),
            params_json: params,
            outcome: outcome.into(),
        })?;
        Ok(())
    }

    /// The node completed `hello`: mark it online, record `last_seen`, audit the
    /// transition, expire overdue queued tasks (audited) and start the node's valid
    /// queued tasks. A revoked or unknown node is refused with an error and nothing
    /// changes. Controls may be online (presence) but never receive tasks.
    pub fn node_online(&self, id: &str, now: i64) -> Result<Reconnect> {
        let node = self.store.get_node(id)?;
        if node.status == NodeStatus::Revoked {
            return Err(Error::InvalidState(format!("node {id} is revoked")));
        }
        let transitioned = node.status != NodeStatus::Online;
        if transitioned {
            self.store.set_node_status(id, NodeStatus::Online)?;
            self.audit(now, "node.online", id, "{}".into(), "ok")?;
        }
        self.store.touch_node(id, now)?;
        let expired = self.sweep(now)?;
        let mut deliver = Vec::new();
        if self.store.exec_target(id).is_ok() {
            for t in self.store.list_queued(id, now)? {
                match self.store.start_task(&t.id, now) {
                    Ok(()) => {
                        deliver.push(self.store.get_task(&t.id)?);
                        self.audit(now, "task.dequeued", id, task_params(&t), "ok")?;
                    }
                    // Lost a race (cancelled/expired meanwhile): skip, never deliver.
                    Err(Error::InvalidState(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(Reconnect {
            transitioned,
            deliver,
            expired,
        })
    }

    /// The session ended (Offline event, EOF, missed heartbeats). Marks the node and
    /// its online descendants offline (parent first), records `last_seen`, audits each
    /// transition with `reason`, and returns the ids that changed. Unknown nodes are
    /// an error; a revoked node stays revoked and nothing changes.
    pub fn node_offline(&self, id: &str, reason: &str, now: i64) -> Result<Vec<String>> {
        self.store.get_node(id)?;
        let all = self.store.list_nodes()?;
        let mut order = vec![id.to_string()];
        let mut i = 0;
        while i < order.len() {
            let cur = order[i].clone();
            for n in all
                .iter()
                .filter(|n| n.parent_id.as_deref() == Some(cur.as_str()))
            {
                if !order.contains(&n.id) {
                    order.push(n.id.clone());
                }
            }
            i += 1;
        }
        let mut changed = Vec::new();
        for nid in order {
            let n = self.store.get_node(&nid)?;
            if n.status == NodeStatus::Online {
                self.set_offline(&n, reason, now)?;
                changed.push(nid);
            }
        }
        Ok(changed)
    }

    /// Core start (§6.3): every online node becomes offline until its `hello`.
    /// Returns the ids changed, ordered by id.
    pub fn reset_all_offline(&self, now: i64) -> Result<Vec<String>> {
        let mut changed = Vec::new();
        for n in self.store.list_nodes()? {
            if n.status == NodeStatus::Online {
                self.set_offline(&n, "core restart", now)?;
                changed.push(n.id);
            }
        }
        Ok(changed)
    }

    fn set_offline(&self, n: &Node, reason: &str, now: i64) -> Result<()> {
        self.store.set_node_status(&n.id, NodeStatus::Offline)?;
        self.store.touch_node(&n.id, now)?;
        self.audit(
            now,
            "node.offline",
            &n.id,
            json_obj(&[("reason", reason)]),
            "ok",
        )
    }

    /// Decides what to do with a request (design §6.3, D11). A revoked, control or
    /// unknown target is `Rejected(NotFound)` (see [`Store::exec_target`]); an online
    /// one is delivered now; an offline one is rejected with `offline` unless the
    /// operator opted in to a queue with a positive TTL.
    pub fn dispatch(&self, r: DispatchRequest, now: i64) -> Result<Dispatch> {
        let node = match self.store.exec_target(&r.node_id) {
            Ok(n) => n,
            Err(Error::NotFound { .. }) => {
                return Ok(Dispatch::Rejected {
                    code: ErrorCode::NotFound,
                    message: format!("node not found: {}", r.node_id),
                })
            }
            Err(e) => return Err(e),
        };
        let mut task = Task {
            id: r.task_id,
            node_id: node.id.clone(),
            kind: r.kind,
            request_json: r.request_json,
            state: TaskState::Queued,
            created_at: now,
            started_at: None,
            finished_at: None,
            exit_code: None,
            ttl_secs: None,
        };
        if node.status == NodeStatus::Online {
            task.state = TaskState::Running;
            task.started_at = Some(now);
            self.store.insert_task(&task)?;
            return Ok(Dispatch::Deliver(task));
        }
        match r.queue_ttl_secs {
            None => {
                let message = format!("node {} is offline", node.id);
                self.audit(
                    now,
                    "task.rejected",
                    &node.id,
                    json_obj(&[("kind", &task.kind), ("task", &task.id)]),
                    "offline",
                )?;
                Ok(Dispatch::Rejected {
                    code: ErrorCode::Offline,
                    message,
                })
            }
            Some(ttl) if ttl <= 0 => Ok(Dispatch::Rejected {
                code: ErrorCode::Invalid,
                message: format!("ttl must be positive, got {ttl}"),
            }),
            Some(ttl) => {
                task.ttl_secs = Some(ttl);
                self.store.insert_task(&task)?;
                self.audit(now, "task.queued", &node.id, task_params(&task), "ok")?;
                Ok(Dispatch::Queued(task))
            }
        }
    }

    /// Expires every queued task with `created_at + ttl <= now` (all nodes), audits
    /// each, and returns them (oldest first). Call periodically and on reconnect.
    pub fn sweep(&self, now: i64) -> Result<Vec<Task>> {
        let expired = self.store.take_expired(now)?;
        for t in &expired {
            self.audit(now, "task.expired", &t.node_id, task_params(t), "expired")?;
        }
        Ok(expired)
    }
}

fn json_obj(kv: &[(&str, &str)]) -> String {
    let body: Vec<String> = kv
        .iter()
        .map(|(k, v)| format!("{}:{}", json_str(k), json_str(v)))
        .collect();
    format!("{{{}}}", body.join(","))
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn task_params(t: &Task) -> String {
    let ttl = t
        .ttl_secs
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".into());
    format!(
        "{{\"task\":{},\"kind\":{},\"ttl\":{}}}",
        json_str(&t.id),
        json_str(&t.kind),
        ttl
    )
}
