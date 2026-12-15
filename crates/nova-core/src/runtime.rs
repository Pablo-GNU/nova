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
    actor: &'a str,
}

impl<'a> Runtime<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            store,
            actor: ACTOR,
        }
    }

    pub(crate) fn for_actor(store: &'a Store, actor: &'a str) -> Self {
        Self { store, actor }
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
            actor: self.actor.into(),
            action: action.into(),
            target_node: Some(node.into()),
            params_json: params,
            outcome: outcome.into(),
        })?;
        Ok(())
    }

    /// The node completed `hello`: mark it online, record `last_seen`, audit the
    /// transition, expire overdue queued tasks (audited) and start the node's valid
    /// queued tasks. All of it is one transaction. A revoked or unknown node is
    /// refused with an error and nothing changes; so is a child whose ancestors are
    /// not all online (it is reachable only through them). The offline -> online
    /// change is a conditional update: of several concurrent hellos exactly one gets
    /// `transitioned: true` and audits. Controls may be online (presence) but never
    /// receive tasks.
    pub fn node_online(&self, id: &str, now: i64) -> Result<Reconnect> {
        self.store.transaction(|st| {
            let transitioned = self.mark_online(id, now)?;
            let expired = self.sweep(now)?;
            let mut deliver = Vec::new();
            match st.exec_target(id) {
                Ok(_) => {
                    for t in st.list_queued(id, now)? {
                        st.start_task(&t.id, now)?;
                        deliver.push(st.get_task(&t.id)?);
                        self.audit(now, "task.dequeued", id, task_params(&t), "ok")?;
                    }
                }
                // A control: presence only, never a target.
                Err(Error::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
            Ok(Reconnect {
                transitioned,
                deliver,
                expired,
            })
        })
    }

    // Presence without dequeueing: relayed child request routing is not available yet.
    pub(crate) fn mark_online(&self, id: &str, now: i64) -> Result<bool> {
        self.store.transaction(|st| {
            let node = st.get_node(id)?;
            if node.status == NodeStatus::Revoked {
                return Err(Error::InvalidState(format!("node {id} is revoked")));
            }
            if let Some(parent) = self.offline_ancestor(&node)? {
                return Err(Error::InvalidState(format!(
                    "node {id} cannot be online: ancestor {parent} is not online"
                )));
            }
            let transitioned =
                st.transition_node_status(id, NodeStatus::Offline, NodeStatus::Online)?;
            if transitioned {
                self.audit(now, "node.online", id, "{}".into(), "ok")?;
            }
            st.touch_node(id, now)?;
            Ok(transitioned)
        })
    }

    /// First ancestor of `node` that is not online, if any. A missing parent row is
    /// an error (the foreign key makes it impossible in a healthy database).
    fn offline_ancestor(&self, node: &Node) -> Result<Option<String>> {
        let mut seen = vec![node.id.clone()];
        let mut next = node.parent_id.clone();
        while let Some(pid) = next {
            if seen.contains(&pid) {
                return Err(Error::Corrupt(format!("parent cycle at node {pid}")));
            }
            let p = self.store.get_node(&pid)?;
            if p.status != NodeStatus::Online {
                return Ok(Some(pid));
            }
            seen.push(pid);
            next = p.parent_id;
        }
        Ok(None)
    }

    /// The session ended (Offline event, EOF, missed heartbeats). Marks the node and
    /// its online descendants offline (parent first), records `last_seen`, audits each
    /// transition with `reason`, and returns the ids that changed, all in one
    /// transaction. Unknown nodes are an error; a revoked node stays revoked and
    /// nothing changes.
    ///
    /// Running tasks are left running: the protocol has no delivery acknowledgement
    /// (§6.2), so a task started in this connection may already be executing on the
    /// client, which keeps running it and replays its output after reconnect (§6.3).
    /// When a send fails the caller recovers the task with
    /// [`Runtime::requeue_undelivered`].
    pub fn node_offline(&self, id: &str, reason: &str, now: i64) -> Result<Vec<String>> {
        self.store.transaction(|st| {
            st.get_node(id)?;
            let all = st.list_nodes()?;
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
                let n = st.get_node(&nid)?;
                if n.status == NodeStatus::Online {
                    self.set_offline(&n, reason, now)?;
                    changed.push(nid);
                }
            }
            Ok(changed)
        })
    }

    /// Core start (§6.3): every online node becomes offline until its `hello`
    /// (one transaction). Returns the ids changed, ordered by id.
    pub fn reset_all_offline(&self, now: i64) -> Result<Vec<String>> {
        self.store.transaction(|st| {
            let mut changed = Vec::new();
            for n in st.list_nodes()? {
                if n.status == NodeStatus::Online {
                    self.set_offline(&n, "core restart", now)?;
                    changed.push(n.id);
                }
            }
            Ok(changed)
        })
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

    /// Decides what to do with a request (design §6.3, D11), in one transaction. A
    /// revoked, control or unknown target is `Rejected(NotFound)` (see
    /// [`Store::exec_target`]); a supplied TTL <= 0 is `Rejected(Invalid)` whether the
    /// node is online or not, and nothing is stored. A node counts as online only if it
    /// and every ancestor are online; then the task is delivered now. Otherwise it is
    /// rejected with `offline` unless the operator opted in to a queue. Storage errors
    /// other than "not a target" are returned as `Err`.
    pub fn dispatch(&self, r: DispatchRequest, now: i64) -> Result<Dispatch> {
        self.store.transaction(|st| {
            let node = match st.exec_target(&r.node_id) {
                Ok(n) => n,
                Err(Error::NotFound { .. }) => {
                    return Ok(Dispatch::Rejected {
                        code: ErrorCode::NotFound,
                        message: format!("node not found: {}", r.node_id),
                    })
                }
                Err(e) => return Err(e),
            };
            let mut ancestor = node.parent_id.clone();
            let mut seen = vec![node.id.clone()];
            while let Some(id) = ancestor {
                if seen.contains(&id) {
                    return Err(Error::Corrupt(format!("parent cycle at node {id}")));
                }
                seen.push(id.clone());
                match st.exec_target(&id) {
                    Ok(parent) => ancestor = parent.parent_id,
                    Err(Error::NotFound { .. }) => {
                        return Ok(Dispatch::Rejected {
                            code: ErrorCode::NotFound,
                            message: format!("node not found: {}", r.node_id),
                        });
                    }
                    Err(error) => return Err(error),
                }
            }
            if let Some(ttl) = r.queue_ttl_secs.filter(|t| *t <= 0) {
                return Ok(Dispatch::Rejected {
                    code: ErrorCode::Invalid,
                    message: format!("ttl must be positive, got {ttl}"),
                });
            }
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
            let reachable =
                node.status == NodeStatus::Online && self.offline_ancestor(&node)?.is_none();
            if reachable {
                task.state = TaskState::Running;
                task.started_at = Some(now);
                // Keep the validated opt-in so a failed send can requeue it.
                task.ttl_secs = r.queue_ttl_secs;
                st.insert_task(&task)?;
                if self.actor != ACTOR {
                    self.audit(now, "task.dispatched", &node.id, task_params(&task), "ok")?;
                }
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
                Some(ttl) => {
                    task.ttl_secs = Some(ttl);
                    st.insert_task(&task)?;
                    self.audit(now, "task.queued", &node.id, task_params(&task), "ok")?;
                    Ok(Dispatch::Queued(task))
                }
            }
        })
    }

    /// Recovery for tasks that `dispatch`/`node_online` marked `running` but whose
    /// send to `node` failed. Call it after the failed send (and after
    /// [`Runtime::node_offline`] when the link is gone), in one transaction. Per
    /// task (§6.3, D11):
    ///
    /// - the operator opted in to queueing (`ttl` set), the TTL has not elapsed and the
    ///   node is not reachable (it or an ancestor is not online, as in `dispatch`): back to `queued` (audited `task.requeued`), delivered on
    ///   the next `hello`;
    /// - otherwise `failed` (audited `task.undelivered`, outcome `failed`): an
    ///   interactive task must not run hours later, and requeueing on an online node
    ///   would strand the task until its next hello.
    ///
    /// Tasks no longer `running` are skipped (already finished or recovered). An
    /// unknown task or one that belongs to another node is an error and nothing
    /// changes. Returns the tasks it changed, in the given order, as now stored.
    pub fn requeue_undelivered(
        &self,
        node_id: &str,
        task_ids: &[String],
        now: i64,
    ) -> Result<Vec<Task>> {
        self.store.transaction(|st| {
            let mut out = Vec::new();
            for id in task_ids {
                let t = st.get_task(id)?;
                if t.node_id != node_id {
                    return Err(Error::InvalidState(format!(
                        "task {id} belongs to node {}, not {node_id}",
                        t.node_id
                    )));
                }
                if t.state != TaskState::Running {
                    continue;
                }
                let node = st.get_node(node_id)?;
                let reachable =
                    node.status == NodeStatus::Online && self.offline_ancestor(&node)?.is_none();
                let can_requeue = node.status != NodeStatus::Revoked
                    && !reachable
                    && t.ttl_secs.is_some_and(|ttl| t.created_at + ttl > now);
                if can_requeue {
                    st.requeue_task(id, now)?;
                    self.audit(now, "task.requeued", node_id, task_params(&t), "ok")?;
                } else {
                    st.finish_task(id, TaskState::Failed, now, None)?;
                    self.audit(now, "task.undelivered", node_id, task_params(&t), "failed")?;
                }
                out.push(st.get_task(id)?);
            }
            Ok(out)
        })
    }

    /// Expires every queued task with `created_at + ttl <= now` (all nodes), audits
    /// each, and returns them (oldest first), in one transaction. Call periodically
    /// and on reconnect.
    pub fn sweep(&self, now: i64) -> Result<Vec<Task>> {
        self.store.transaction(|st| {
            let expired = st.take_expired(now)?;
            for t in &expired {
                self.audit(now, "task.expired", &t.node_id, task_params(t), "expired")?;
            }
            Ok(expired)
        })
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
