use super::{Actor, ServiceError};
use crate::{
    daemon::serve::{audit_attention, now, Shared},
    storage,
};
use serde_json::Value;

pub(crate) const DESKTOP_REQUEST_MARKER: &str = "nova.desktop.request.v1";

/// Desktop requests do not survive a core restart. Resolve their durable notices
/// before the publisher or control clients can observe them as still pending.
pub(crate) fn resolve_stale_desktop(store: &storage::Store, at: i64) -> storage::Result<()> {
    store.transaction(|store| {
        for item in store.list_attention(true)? {
            let legacy = item.cwd.is_empty() && item.title == "Control remoto solicitado"
                && item.session.strip_prefix("nova.desktop:").is_some_and(|id| id.parse::<u64>().is_ok());
            if item.kind == "needs_you"
                && (item.cwd == DESKTOP_REQUEST_MARKER || (legacy && item.question_id.is_none())) {
                let item = store.resolve_attention(item.id, "expired", at)?;
                audit_attention(store, &item, "core", "attention.resolve", None, at)?;
            }
        }
        Ok(())
    })
}

fn lock_error() -> ServiceError {
    ServiceError {
        code: "internal".into(),
        message: "store unavailable".into(),
    }
}

fn counts(open: &[storage::Attention]) -> nova_proto::ControlAttentionCounts {
    let count = |kind: &str| open.iter().filter(|item| item.kind == kind).count() as u64;
    let needs_you = count("needs_you");
    let failed = count("failed");
    nova_proto::ControlAttentionCounts {
        needs_you,
        failed,
        finished: count("finished"),
        notice: count("notice"),
        attention: needs_you + failed,
    }
}

pub(crate) fn visible(kind: &str) -> bool {
    matches!(kind, "needs_you" | "finished" | "failed")
}

fn control_counts(open: &[storage::Attention]) -> nova_proto::ControlAttentionCounts {
    let count = |kind: &str| open.iter().filter(|item| visible(&item.kind) && item.kind == kind).count() as u64;
    let needs_you = count("needs_you");
    let finished = count("finished");
    let failed = count("failed");
    // Notices remain in the operator queue but are not control notifications.
    nova_proto::ControlAttentionCounts { needs_you, failed, finished, notice: 0, attention: needs_you + finished + failed }
}

pub(crate) fn broadcast_change(
    store: &storage::Store,
    sender: &tokio::sync::broadcast::Sender<nova_proto::ControlAttentionChanged>,
    item: Option<&storage::Attention>,
    resolved_ids: Vec<i64>,
) {
    let result = (|| -> Result<_, Box<dyn std::error::Error>> {
        let open = store.list_attention(true)?;
        let item = item.filter(|item| visible(&item.kind))
            .map(|item| serde_json::from_value(serde_json::to_value(item)?))
            .transpose()?;
        Ok(nova_proto::ControlAttentionChanged {
            counts: control_counts(&open),
            item,
            resolved_ids,
        })
    })();
    match result {
        Ok(change) => {
            let _ = sender.send(change);
        }
        Err(error) => eprintln!("attention broadcast: {error}"),
    }
}

pub fn list(shared: &Shared, all: bool) -> Result<Value, ServiceError> {
    let guard = shared.lock().map_err(|_| lock_error())?;
    let open = guard.0.list_attention(true)?;
    let counts = counts(&open);
    let items = if all {
        guard.0.list_attention(false)?
    } else {
        open
    };
    Ok(serde_json::json!({"items":items,"counts":counts}))
}

pub fn control_list(shared: &Shared, all: bool) -> Result<Value, ServiceError> {
    let guard = shared.lock().map_err(|_| lock_error())?;
    let open = guard.0.list_attention(true)?;
    let counts = control_counts(&open);
    let items: Vec<_> = if all { guard.0.list_attention(false)? } else { open };
    let items: Vec<_> = items.into_iter().filter(|item| visible(&item.kind)).collect();
    Ok(serde_json::json!({"items":items,"counts":counts}))
}

#[derive(Debug, PartialEq)]
struct Resolved { values: Option<Vec<String>>, value: Option<String> }

fn resolve_answer(question: Option<&nova_proto::QuestionInfo>, options: &[String], value: &str, values: Option<Vec<String>>) -> Option<Resolved> {
    let text = value.trim();
    match (question, values) {
        (Some(q), values) if q.multi => {
            let values = match values {
                Some(v) => { if !text.is_empty() && !q.free_text { return None; } v }
                None if options.iter().any(|v| v == value) => vec![value.to_string()],
                None if q.free_text && !text.is_empty() => vec![],
                None => return None,
            };
            let text = if options.iter().any(|v| v == value) && values.len() == 1 && values[0] == value { "" } else { text };
            let unique: std::collections::HashSet<_> = values.iter().collect();
            if unique.len() != values.len() || values.iter().any(|v| !options.contains(v)) || (values.is_empty() && text.is_empty()) { return None; }
            Some(Resolved { values: Some(values), value: (!text.is_empty()).then(|| text.to_string()) })
        }
        (Some(q), Some(v)) => {
            let selected = match v.as_slice() {
                [one] if text.is_empty() && options.contains(one) => one.as_str(),
                [] if !text.is_empty() && (q.free_text || options.iter().any(|v| v == value)) => value,
                _ => return None,
            };
            Some(Resolved { values: None, value: Some(selected.to_string()) })
        }
        (None, Some(_)) => None,
        (Some(q), None) if !q.free_text && !options.iter().any(|v| v == value) => None,
        (_, None) => Some(Resolved { values: None, value: Some(value.to_string()) }),
    }
}

fn answer_args(session: &str, id: &str, question: Option<&nova_proto::QuestionInfo>, options: &[String], value: &str, values: Option<Vec<String>>, following: &[nova_proto::QuestionAnswer]) -> Option<Value> {
    let resolved = resolve_answer(question, options, value, values)?;
    let mut args = serde_json::json!({"session":session,"question":id});
    if let Some(values) = resolved.values { args["values"] = serde_json::json!(values); }
    if let Some(value) = resolved.value { args["value"] = serde_json::json!(value); }
    if !following.is_empty() {
        let questions = &question?.following;
        if questions.len() != following.len() { return None; }
        let mut answers = Vec::with_capacity(following.len());
        for (q, a) in questions.iter().zip(following) {
            let r = resolve_answer(Some(&q.question), &q.options, &a.value, Some(a.values.clone()))?;
            let values = r.values.or_else(|| r.value.clone().filter(|v| q.options.contains(v)).map(|v| vec![v])).unwrap_or_default();
            let text = r.value.filter(|v| !q.options.contains(v)).unwrap_or_default();
            answers.push(serde_json::json!({"values":values,"value":text}));
        }
        args["following"] = serde_json::json!(answers);
    }
    Some(args)
}

pub async fn answer(shared: &Shared, actor: &Actor, id: i64, value: String, values: Option<Vec<String>>, following: Vec<nova_proto::QuestionAnswer>) -> Result<(), ServiceError> {
    static ANSWERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(usize, i64), std::sync::Weak<tokio::sync::Mutex<()>>>>> = std::sync::OnceLock::new();
    let answer_lock = {
        let mut locks = ANSWERS.get_or_init(Default::default).lock().map_err(|_| lock_error())?;
        locks.retain(|_, lock| lock.strong_count() > 0);
        let key = (std::sync::Arc::as_ptr(shared) as usize, id);
        if let Some(lock) = locks.get(&key).and_then(std::sync::Weak::upgrade) {
            lock
        } else {
            let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(key, std::sync::Arc::downgrade(&lock));
            lock
        }
    };
    let _answer_guard = answer_lock.lock().await;
    let item = {
        let guard = shared.lock().map_err(|_| lock_error())?;
        if let Actor::Control(node_id) = actor {
            super::approvals::refuse_unless_approver(&guard.0, node_id)?;
        }
        let item = guard.0.get_attention(id)?;
        if item.resolved_at.is_some() || item.kind != "needs_you" {
            return Err(ServiceError { code: "invalid".into(), message: "attention item is not pending".into() });
        }
        item
    };
    if crate::daemon::secret_proposals::is_proposal(&item.session) || crate::daemon::skill_proposals::is_proposal(&item.session) { return Err(ServiceError { code:"invalid".into(), message:"Esta solicitud requiere confirmación en Control".into() }); }
    let question = item.question_id.as_deref().ok_or_else(|| ServiceError { code: "invalid".into(), message: "pending question is unavailable; read the session".into() })?;
    let args = answer_args(&item.session, question, item.question.as_ref(), &item.options.clone().unwrap_or_default(), &value, values, &following).ok_or_else(|| ServiceError { code: "invalid".into(), message: "Respuesta no válida para esta pregunta".into() })?;
    let read = super::sessions::request(shared, actor, &item.node, "read", &serde_json::json!({"session":item.session})).await?;
    if read["state"] != "waiting" || !read["questions"].as_array().is_some_and(|questions| questions.iter().any(|q| q["id"] == question)) {
        return Err(ServiceError { code: "invalid".into(), message: "that question was answered or replaced; read the session".into() });
    }
    let result = super::sessions::request(shared, actor, &item.node, "answer_verified", &args).await?;
    if result["ok"] != true {
        return Err(ServiceError { code: "invalid".into(), message: "session answer unconfirmed".into() });
    }
    if let Err(error) = update(shared, actor, id, "resolved", None) {
        let cleared = error.code == "invalid" && shared.lock().map_err(|_| lock_error())?.0.get_attention(id)
            .is_ok_and(|item| item.resolved_at.is_some() && item.resolution.as_deref() == Some("cleared"));
        if !cleared { return Err(error); }
    }
    Ok(())
}

// The operator protocol also needs the atomically returned item and accepts a note on dismiss.
pub(crate) fn update(
    shared: &Shared,
    actor: &Actor,
    attention_id: i64,
    resolution: &str,
    note: Option<&str>,
) -> Result<storage::Attention, ServiceError> {
    let guard = shared.lock().map_err(|_| lock_error())?;
    let existing = guard.0.get_attention(attention_id)?;
    if existing.kind == "needs_you" {
        match actor {
            Actor::Core | Actor::Operator => (),
            Actor::Control(id) => super::approvals::refuse_unless_approver(&guard.0, id)?,
            // Legacy MCP acknowledgement of a non-question is not an answer.
            Actor::Mcp if resolution == "resolved" && existing.question_id.is_none() && existing.options.is_none() && !existing.session.starts_with("nova.") => (),
            Actor::Mcp => return Err(ServiceError { code: "forbidden".into(), message: "Apruébalo en el móvil o en el PC".into() }),
        }
    }
    let at = now();
    if existing.kind == "needs_you" && existing.session.starts_with(crate::daemon::pending_actions::PREFIX) {
        crate::daemon::pending_actions::decide(&guard.0, attention_id, "rechazar", &actor.as_audit(), at)?;
        let item = guard.0.get_attention(attention_id)?;
        broadcast_change(&guard.0, &guard.8, None, vec![attention_id]);
        return Ok(item);
    }
    let item = guard.0.transaction(|store| {
        let item = store.resolve_attention(attention_id, resolution, at)?;
        if crate::daemon::secret_proposals::is_proposal(&item.session) {
            store.conn.execute("DELETE FROM pending_secret_proposals WHERE attention_id=?1", [attention_id])?;
        }
        if crate::daemon::skill_proposals::is_proposal(&item.session) {
            store.conn.execute("DELETE FROM pending_skill_proposals WHERE attention_id=?1", [attention_id])?;
        }
        audit_attention(
            store,
            &item,
            &actor.as_audit(),
            "attention.resolve",
            note,
            at,
        )?;
        Ok(item)
    })?;
    broadcast_change(&guard.0, &guard.8, Some(&item), vec![item.id]);
    Ok(item)
}

#[cfg_attr(not(test), allow(dead_code))] // T4 control transport will call this entry point.
pub fn resolve(
    shared: &Shared,
    actor: &Actor,
    attention_id: i64,
    note: Option<String>,
) -> Result<(), ServiceError> {
    update(shared, actor, attention_id, "resolved", note.as_deref()).map(|_| ())
}

#[cfg_attr(not(test), allow(dead_code))] // T4 control transport will call this entry point.
pub fn dismiss(
    shared: &Shared,
    actor: &Actor,
    attention_id: i64,
    note: Option<String>,
) -> Result<(), ServiceError> {
    update(shared, actor, attention_id, "dismissed", note.as_deref()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::{HashMap, HashSet},
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[test]
    fn answer_resolution_rules() {
        let options = vec!["A".to_string(), "B".to_string()];
        let multi = nova_proto::QuestionInfo { multi: true, free_text: true, ..Default::default() };
        let strict_multi = nova_proto::QuestionInfo { free_text: false, ..multi.clone() };
        let single = nova_proto::QuestionInfo { free_text: true, ..Default::default() };
        let strict_single = nova_proto::QuestionInfo::default();
        let v = |items: &[&str]| Some(items.iter().map(|s| s.to_string()).collect());
        let expected = |values: Option<Vec<String>>, value: Option<&str>| Some(Resolved { values, value: value.map(str::to_string) });
        let cases = [
            (Some(&multi), "", v(&["A", "B"]), expected(v(&["A", "B"]), None)),
            (Some(&multi), "A", None, expected(v(&["A"]), None)),
            (Some(&multi), "other", None, expected(v(&[]), Some("other"))),
            (Some(&strict_multi), "other", None, None),
            (Some(&multi), "", v(&[]), None),
            (Some(&multi), "", v(&["X"]), None),
            (Some(&multi), "", v(&["A", "A"]), None),
            (Some(&single), "", v(&["A"]), expected(None, Some("A"))),
            (Some(&single), "", v(&["A", "B"]), None),
            (Some(&single), "other", v(&[]), expected(None, Some("other"))),
            (Some(&strict_single), "other", v(&[]), None),
            (Some(&strict_single), "other", None, None),
            (None, "other", None, expected(None, Some("other"))),
            (None, "", v(&["A"]), None),
        ];
        for (question, value, values, expected) in cases {
            assert_eq!(resolve_answer(question, &options, value, values), expected, "value={value}");
        }
    }

    #[test]
    fn questionnaire_arguments_and_refusals() {
        let single = nova_proto::QuestionInfo::default();
        let multi = nova_proto::QuestionInfo { multi: true, free_text: true, ..Default::default() };
        let options = vec!["A".into(), "B".into()];
        let question = nova_proto::QuestionInfo { following: vec![
            nova_proto::FollowingQuestion { options: options.clone(), question: multi },
            nova_proto::FollowingQuestion { options: options.clone(), question: single },
        ], ..Default::default() };
        let answers = vec![nova_proto::QuestionAnswer { values: vec!["A".into()], value: "extra".into() }, nova_proto::QuestionAnswer { values: vec!["B".into()], value: String::new() }];
        let args = answer_args("session", "id", Some(&question), &options, "A", None, &answers).unwrap();
        assert_eq!(args, serde_json::json!({"session":"session","question":"id","value":"A","following":[{"values":["A"],"value":"extra"},{"values":["B"],"value":""}]}));
        assert!(answer_args("session", "id", Some(&question), &options, "A", None, &answers[..1]).is_none());
        let mut bad = answers.clone(); bad[1].values = vec!["X".into()];
        assert!(answer_args("session", "id", Some(&question), &options, "A", None, &bad).is_none());
        assert!(answer_args("session", "id", None, &options, "A", None, &answers).is_none());
    }

    fn shared() -> Shared {
        Arc::new(Mutex::new((
            storage::Store::open_in_memory().unwrap(),
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            Duration::from_secs(1),
            HashMap::new(),
            Duration::from_secs(1),
            HashMap::new(),
            tokio::sync::broadcast::channel(64).0,
            tokio::sync::mpsc::channel(256).0,
        )))
    }

    fn insert(shared: &Shared, kind: &str) -> i64 {
        let item = storage::Attention { question: None,
            id: 0,
            node: "n".into(),
            session: "s".into(),
            kind: kind.into(),
            title: "title".into(),
            cwd: "/".into(),
            detail: Some("private".into()),
            question_id: None,
            options: None,
            since: 1,
            created_at: 1,
            updated_at: 1,
            resolved_at: None,
            resolution: None,
        };
        shared
            .lock()
            .unwrap()
            .0
            .upsert_attention(&item)
            .unwrap()
            .0
            .id
    }

    #[tokio::test]
    async fn approvals_attention_answer_refuses_unapproved_without_resolving() {
        let shared = shared();
        let id = insert(&shared, "needs_you");
        for control in ["terminal", "revoked", "unknown"] {
            let error = answer(&shared, &Actor::Control(control.into()), id, "Permitir".into(), None, vec![]).await.unwrap_err();
            assert_eq!(error.message, "Apruébalo en el móvil o en el PC");
            assert!(shared.lock().unwrap().0.get_attention(id).unwrap().resolved_at.is_none());
        }
    }

    #[test]
    fn approvals_attention_dismiss_refuses_unapproved_question() {
        let shared = shared();
        let id = insert(&shared, "needs_you");
        for actor in [Actor::Control("terminal".into()), Actor::Mcp] {
            let error = dismiss(&shared, &actor, id, None).unwrap_err();
            assert_eq!(error.message, "Apruébalo en el móvil o en el PC");
            assert!(shared.lock().unwrap().0.get_attention(id).unwrap().resolved_at.is_none());
        }
        let notice = insert(&shared, "finished");
        dismiss(&shared, &Actor::Control("terminal".into()), notice, None).unwrap();
    }

    #[test]
    fn list_counts_open_items_even_when_all_requested() {
        let shared = shared();
        let id = insert(&shared, "needs_you");
        for kind in ["failed", "finished", "notice"] {
            insert(&shared, kind);
        }
        assert_eq!(
            list(&shared, false).unwrap()["counts"],
            serde_json::json!({"needs_you":1,"failed":1,"finished":1,"notice":1,"attention":2})
        );
        resolve(&shared, &Actor::Operator, id, None).unwrap();
        let all = list(&shared, true).unwrap();
        assert_eq!(all["items"].as_array().unwrap().len(), 4);
        assert_eq!(
            all["counts"],
            serde_json::json!({"needs_you":0,"failed":1,"finished":1,"notice":1,"attention":1})
        );
        assert_eq!(
            list(&shared, false).unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn resolve_records_control_actor_and_note() {
        let shared = shared();
        {
            let guard = shared.lock().unwrap();
            guard.0.insert_node(&storage::Node { id:"win-desktop-control".into(), display_name:"control".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"fingerprint".into(), role:storage::Role::Control, status:storage::NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
            guard.0.set_setting("approvals.device.win-desktop-control", "1").unwrap();
        }
        let id = insert(&shared, "needs_you");
        resolve(
            &shared,
            &Actor::Control("win-desktop-control".into()),
            id,
            Some("private note".into()),
        )
        .unwrap();
        let guard = shared.lock().unwrap();
        assert_eq!(
            guard.0.get_attention(id).unwrap().resolution.as_deref(),
            Some("resolved")
        );
        let audit = guard.0.list_audit().unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].actor, "control:win-desktop-control");
        assert_eq!(audit[0].action, "attention.resolve");
        assert!(!audit[0].params_json.contains("private"));
    }

    #[test]
    fn pending_action_outcome_notices_can_be_dismissed_or_resolved() {
        for recovered in [false, true] {
            for actor in [Actor::Control("approved".into()), Actor::Control("terminal".into()), Actor::Operator] {
              for resolution in ["dismissed", "resolved"] {
                let shared = shared();
                let id = insert(&shared, "needs_you");
                {
                    let guard = shared.lock().unwrap();
                    guard.0.insert_node(&storage::Node { id:"approved".into(), display_name:"control".into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:"fingerprint".into(), role:storage::Role::Control, status:storage::NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
                    guard.0.set_setting("approvals.device.approved", "1").unwrap();
                    guard.0.insert_pending_action(id, "{}", "summary", 1, 100).unwrap();
                    guard.0.claim_pending_action(id).unwrap();
                    guard.0.resolve_attention(id, "allowed", 2).unwrap();
                    if recovered { crate::daemon::pending_actions::recover(&guard.0, 3).unwrap(); }
                    else { crate::daemon::pending_actions::finish(&guard.0, id, "summary", &crate::daemon::pending_actions::Outcome::Status(200), 3).unwrap(); }
                }
                let notice = shared.lock().unwrap().0.list_attention(true).unwrap().into_iter().find(|item| item.kind == "notice").unwrap();
                assert_eq!(notice.title, if recovered { "No se sabe si se completó: summary" } else { "Hecho: summary" });
                update(&shared, &actor, notice.id, resolution, None).unwrap();
                assert_eq!(shared.lock().unwrap().0.get_attention(notice.id).unwrap().resolution.as_deref(), Some(resolution));
              }
            }
        }
    }

    #[test]
    fn dismiss_records_resolution() {
        let shared = shared();
        let id = insert(&shared, "failed");
        dismiss(&shared, &Actor::Mcp, id, None).unwrap();
        let guard = shared.lock().unwrap();
        assert_eq!(
            guard.0.get_attention(id).unwrap().resolution.as_deref(),
            Some("dismissed")
        );
        assert_eq!(guard.0.list_audit().unwrap()[0].actor, "mcp");
    }

    #[test]
    fn not_found_does_not_audit() {
        let shared = shared();
        assert_eq!(
            dismiss(&shared, &Actor::Operator, 999, None)
                .unwrap_err()
                .code,
            "not_found"
        );
        assert!(shared.lock().unwrap().0.list_audit().unwrap().is_empty());
    }

    #[test]
    fn resolving_twice_is_invalid_and_does_not_audit_again() {
        let shared = shared();
        let id = insert(&shared, "needs_you");
        resolve(&shared, &Actor::Operator, id, None).unwrap();
        assert_eq!(
            resolve(&shared, &Actor::Operator, id, None)
                .unwrap_err()
                .code,
            "invalid"
        );
        assert_eq!(shared.lock().unwrap().0.list_audit().unwrap().len(), 1);
    }
}
