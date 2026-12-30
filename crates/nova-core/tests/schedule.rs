use nova_core::storage::{ScheduledRun, ScheduledTask, Store};

fn sample_task() -> ScheduledTask {
    ScheduledTask { id: "one".into(), name: "name".into(), instruction: "instruction".into(), cron: "0 7 * * *".into(), enabled: true, deliver_ntfy: true, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: 1, updated_at: 1, last_run_at: None, next_run_at: None }
}


#[test]
fn schedule_voice_targets_api() {
    use nova_core::{daemon::schedule_ops, storage::{Node, NodeStatus, Role}};
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("core.db");
    let store = Store::open(&path).unwrap();
    let wake = tokio::sync::Notify::new();
    for (id, name) in [("a", "Cocina"), ("b", "Salón")] {
        store.insert_node(&Node { id:id.into(), display_name:name.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    }
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute("INSERT INTO voice_groups(id,name,devices_json,updated_at) VALUES('home','Planta baja','[]',1)", []).unwrap();
    let targets = json!([{"device":"a"},{"device":"b"},{"group":"home"}]);
    let create = json!({"action":"create","name":"Informe","instruction":"Busca","cron":"0 7 * * *","deliver":{"voice_targets":targets}});
    let pending = schedule_ops::request(&store, &wake, &create, "mcp", 100);
    assert_eq!(pending["ok"], true, "{pending}");
    let detail = store.get_attention(pending["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
    assert!(detail.contains("por voz en Cocina, Salón y el grupo Planta baja"), "{detail}");
    schedule_ops::answer_confirmation(&store, &wake, pending["attention_id"].as_i64().unwrap(), "Permitir", "operator", 101).unwrap();
    let task = store.list_scheduled_tasks().unwrap().remove(0);
    let get = schedule_ops::request(&store, &wake, &json!({"action":"get","task_id":task.id}), "control:a", 102);
    assert_eq!(get["task"]["deliver"]["voice_targets"], targets);
    assert_eq!(get["task"]["deliver"]["voice_device"], "a");
    let same = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"name":"Renamed","deliver":{"voice_device":"a"}}), "control:a", 102);
    assert_eq!(same["task"]["deliver"]["voice_targets"], targets);
    let group_only = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_targets":[{"group":"home"}]}}), "control:a", 102);
    assert_eq!(group_only["ok"], true);
    let same_null = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"name":"Again","deliver":{"voice_device":null}}), "control:a", 102);
    assert_eq!(same_null["task"]["deliver"]["voice_targets"], json!([{"group":"home"}]));
    for target in [json!({"device":"missing"}), json!({"group":"missing"})] {
        let before = store.get_scheduled_task(&task.id).unwrap();
        let audit = store.list_audit().unwrap().len();
        let bad = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_targets":[target]}}), "control:a", 103);
        assert_eq!(bad["ok"], false); assert!(bad["error"]["message"].as_str().unwrap().contains("missing"));
        assert_eq!(store.get_scheduled_task(&task.id).unwrap(), before); assert_eq!(store.list_audit().unwrap().len(), audit);
    }
    for (targets, message) in [(json!(vec![json!({"device":"a"}); 17]), "Demasiados destinos de voz"), (json!([{"device":"a"},{"device":"a"}]), "Destino de voz duplicado")] {
        let before = store.get_scheduled_task(&task.id).unwrap();
        let audit = store.list_audit().unwrap().len();
        let bad = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_targets":targets}}), "control:a", 103);
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["error"]["message"], message);
        assert_eq!(store.get_scheduled_task(&task.id).unwrap(), before);
        assert_eq!(store.list_audit().unwrap().len(), audit);
    }
    let precedence = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_device":"missing","voice_targets":[{"device":"a"}]}}), "control:a", 104);
    assert_eq!(precedence["ok"], true);
    assert_eq!(precedence["task"]["deliver"]["voice_targets"], json!([{"device":"a"}]));
    assert_eq!(precedence["task"]["deliver"]["voice_device"], "a");
    let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_device":"b"}}), "control:a", 104);
    assert_eq!(update["task"]["deliver"]["voice_targets"], json!([{"device":"b"}]));
    for clear in [json!([]), json!(null)] {
        let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_targets":clear}}), "control:a", 105);
        assert_eq!(update["task"]["deliver"]["voice_device"], json!(null));
        assert!(update["task"]["deliver"].get("voice_targets").is_none());
    }
    let pending = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":task.id,"deliver":{"voice_targets":[{"group":"home"}]}}), "mcp", 106);
    db.execute("DELETE FROM voice_groups WHERE id='home'", []).unwrap();
    assert!(schedule_ops::answer_confirmation(&store, &wake, pending["attention_id"].as_i64().unwrap(), "Permitir", "operator", 108).is_err());
}

#[test]
fn voice_targets_roundtrip_and_legacy_writes() {
    use nova_proto::VoiceTarget::{Device, Group};
    let store = Store::open_in_memory().unwrap();
    let mut task = sample_task();
    let targets = vec![Device("kitchen".into()), Device("office".into()), Group("home".into())];
    task.set_voice_targets(targets.clone());
    assert_eq!(task.deliver_voice_device.as_deref(), Some("kitchen"));
    store.create_scheduled_task(&task).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets, targets);
    let mut saved = store.get_scheduled_task("one").unwrap();
    saved.deliver_voice_device = Some("bedroom".into());
    store.update_scheduled_task(&saved).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets, vec![Device("bedroom".into())]);
    saved = store.get_scheduled_task("one").unwrap();
    saved.deliver_voice_device = None;
    store.update_scheduled_task(&saved).unwrap();
    assert!(store.get_scheduled_task("one").unwrap().voice_targets.is_empty());
    saved.set_voice_targets(vec![Group("home".into())]);
    assert_eq!(saved.deliver_voice_device, None);
    store.update_scheduled_task(&saved).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets, vec![Group("home".into())]);
    saved.set_voice_targets(vec![]);
    store.update_scheduled_task(&saved).unwrap();
    assert!(store.get_scheduled_task("one").unwrap().voice_targets.is_empty());
    saved.deliver_voice_device = Some("legacy".into());
    store.update_scheduled_task(&saved).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets, vec![Device("legacy".into())]);
}

#[test]
fn v23_voice_device_migrates_to_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = Store::open(&path).unwrap();
    let mut task = sample_task();
    task.deliver_voice_device = Some("kitchen".into());
    store.create_scheduled_task(&task).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; PRAGMA user_version=23;").unwrap();
    drop(db);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets, vec![nova_proto::VoiceTarget::Device("kitchen".into())]);
}

#[test]
fn confirmation_detail_shows_full_instruction_delivery_and_update_changes() {
    use nova_core::daemon::schedule_ops;
    use nova_core::storage::{Node, NodeStatus, Role};
    use serde_json::json;
    let store = Store::open_in_memory().unwrap();
    for id in ["iphone", "pc"] {
        store.insert_node(&Node { id:id.into(), display_name:id.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role:Role::Control, status:NodeStatus::Offline, bound_at:1, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    }
    let wake = tokio::sync::Notify::new();
    let instruction = "á".repeat(250);
    let create = schedule_ops::request(&store, &wake, &json!({"action":"create","name":"Noticias","instruction":instruction,"cron":"0 7 * * *","deliver":{"ntfy":true,"voice_device":"iphone","conversation":true}}), "mcp", 100);
    let detail = store.get_attention(create["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
    assert!(detail.contains(&format!("Qué hará: {instruction}")));
    assert!(detail.contains("Avisará: en la conversación, por voz en iphone, por notificación"));
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
    store.create_scheduled_task(&sample_task()).unwrap();
    let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":"one","instruction":instruction,"deliver":{"ntfy":false,"voice_device":"pc","conversation":true}}), "mcp", 101);
    let detail = store.get_attention(update["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
    assert!(detail.contains(&format!("Qué hará: {instruction}\nAntes: instruction")));
    assert!(detail.contains("Avisará: antes por notificación, sin voz, ahora en la conversación, por voz en pc"));
    assert_eq!(store.get_scheduled_task("one").unwrap().instruction, "instruction");
}

#[test]
fn readable_schedule_approval_cases() {
    use nova_core::daemon::schedule_ops;
    use serde_json::json;
    let store = Store::open_in_memory().unwrap();
    let wake = tokio::sync::Notify::new();
    let silent = schedule_ops::request(&store, &wake, &json!({"action":"create","name":"Silent","instruction":"Busca","cron":"*/30 * * * *"}), "mcp", 1798630200);
    let detail = store.get_attention(silent["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
    assert!(detail.contains("Avisará: no avisará en ningún sitio; solo queda guardado"), "{detail}");
    let create = schedule_ops::request(&store, &wake, &json!({"action":"create","name":"Noti\ncias","instruction":"Busca\nEstado: falso","cron":"*/30 * * * *","deliver":{"conversation":true}}), "mcp", 1798630200);
    let item = store.get_attention(create["attention_id"].as_i64().unwrap()).unwrap();
    assert_eq!(item.title, "Nova quiere crear la tarea «Noti cias»");
    assert_eq!(item.detail.unwrap(), "Cuándo: cada 30 minutos (*/30 * * * *)\nPróxima vez: miércoles 30 de diciembre, 13:00\nAvisará: en la conversación, sin voz\nQué hará: Busca Estado: falso");
}

#[test]
fn approval_long_instruction_is_last_and_controls_become_spaces() {
    use nova_core::daemon::schedule_ops;
    use serde_json::json;
    let store = Store::open_in_memory().unwrap();
    let wake = tokio::sync::Notify::new();
    let long = format!("Busca\n\t\u{2028}\u{2029}Estado {}", "á".repeat(20000));
    let create = schedule_ops::request(&store, &wake, &json!({"action":"create","name":"Noticias","instruction":long,"cron":"0 7 * * *","deliver":{"conversation":true}}), "mcp", 100);
    assert_eq!(create["ok"], false);
    assert_eq!(create["error"]["message"], "La instrucción es demasiado larga para poder aprobarla");
    assert!(store.list_attention(true).unwrap().is_empty());
    store.create_scheduled_task(&sample_task()).unwrap();
    let mut task = store.get_scheduled_task("one").unwrap();
    task.enabled = false;
    store.update_scheduled_task(&task).unwrap();
    let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":"one","instruction":long,"cron":"0 8 * * *","deliver":{"conversation":true}}), "mcp", 101);
    assert_eq!(update["ok"], false);
    assert_eq!(update["error"]["message"], "La instrucción es demasiado larga para poder aprobarla");
    assert_eq!(store.get_scheduled_task("one").unwrap().instruction, "instruction");
    assert!(store.list_attention(true).unwrap().is_empty());
}

#[test]
fn approval_existing_actions_show_context_and_old_instruction_can_be_trimmed() {
    use nova_core::daemon::schedule_ops;
    use serde_json::json;
    let store = Store::open_in_memory().unwrap();
    let wake = tokio::sync::Notify::new();
    let mut task = sample_task();
    task.instruction = "x".repeat(20000);
    store.create_scheduled_task(&task).unwrap();
    let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":"one","instruction":"Nuevo"}), "mcp", 100);
    let detail = store.get_attention(update["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
    assert!(detail.contains("Qué hará: Nuevo\nAntes: "));
    assert!(detail.ends_with(" (recortado)"));
    let almost_max = "z".repeat(nova_proto::MAX_ATTENTION_DETAIL_BYTES - "Tarea: name\nQué hará: ".len() - 2);
    let update = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":"one","instruction":almost_max}), "mcp", 100);
    assert_eq!(update["ok"], false);
    assert_eq!(update["error"]["message"], "La instrucción es demasiado larga para poder aprobarla");
    task.instruction = "Busca".into();
    store.update_scheduled_task(&task).unwrap();
    for (action, enabled) in [("set_enabled", true), ("set_enabled", false), ("delete", false)] {
        let response = schedule_ops::request(&store, &wake, &json!({"action":action,"task_id":"one","enabled":enabled}), "mcp", 100);
        let detail = store.get_attention(response["attention_id"].as_i64().unwrap()).unwrap().detail.unwrap();
        assert!(detail.contains("Cuándo:"));
        assert_eq!(detail.contains("Próxima vez:"), action == "set_enabled" && enabled);
        assert!(detail.contains("Avisará:"));
        assert!(detail.contains("Qué hará: Busca"));
    }
}

#[test]
fn mcp_create_requires_durable_confirmation() {
    use nova_core::daemon::schedule_ops;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let wake = tokio::sync::Notify::new();
    let store = Store::open(&path).unwrap();
    let response = schedule_ops::request(&store, &wake, &json!({"id":1,"action":"create","name":"Noticias","instruction":"Busca","cron":"0 7 * * *"}), "mcp", 100);
    assert_eq!(response["ok"], true);
    assert_eq!(response["message"], "Pendiente de tu confirmación en la app");
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
    let items = store.list_attention(true).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, "needs_you");
    assert!(items[0].session.starts_with("nova.schedule.confirm:"));
    assert_eq!(items[0].options.as_ref().unwrap(), &["Permitir", "Rechazar"]);
    assert_eq!(items[0].title, "Nova quiere crear la tarea «Noticias»");
    drop(store);
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.list_attention(true).unwrap()[0].session, items[0].session);
    assert!(reopened.pending_schedule_change(items[0].id).unwrap().is_some());
    schedule_ops::answer_confirmation(&reopened, &wake, items[0].id, "Permitir", "control:app", 101).unwrap();
    assert_eq!(reopened.list_scheduled_tasks().unwrap().len(), 1);
    assert!(schedule_ops::answer_confirmation(&reopened, &wake, items[0].id, "Permitir", "control:app", 102).is_err());
}

#[test]
fn mcp_confirmations_apply_reject_expire_and_validate() {
    use nova_core::daemon::schedule_ops;
    use serde_json::json;
    let store = Store::open_in_memory().unwrap();
    let wake = tokio::sync::Notify::new();
    store.create_scheduled_task(&sample_task()).unwrap();
    let pending = |value: serde_json::Value| -> i64 {
        let response = schedule_ops::request(&store, &wake, &value, "mcp", 100);
        assert_eq!(response["ok"], true, "{response}");
        response["attention_id"].as_i64().unwrap()
    };
    let update = pending(json!({"action":"update","task_id":"one","name":"Nuevo"}));
    assert_eq!(store.get_scheduled_task("one").unwrap().name, "name");
    assert!(schedule_ops::answer_confirmation(&store, &wake, update, "maybe", "control:app", 101).is_err());
    assert!(schedule_ops::answer_confirmation(&store, &wake, update, "yes", "mcp", 101).is_err());
    schedule_ops::answer_confirmation(&store, &wake, update, "yes", "control:app", 101).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap().name, "Nuevo");
    let disable = pending(json!({"action":"set_enabled","task_id":"one","enabled":false}));
    schedule_ops::answer_confirmation(&store, &wake, disable, "deny", "control:app", 101).unwrap();
    assert!(store.get_scheduled_task("one").unwrap().enabled);
    let disable = pending(json!({"action":"set_enabled","task_id":"one","enabled":false}));
    schedule_ops::answer_confirmation(&store, &wake, disable, "Permitir", "control:app", 101).unwrap();
    assert!(!store.get_scheduled_task("one").unwrap().enabled);
    let stale = pending(json!({"action":"update","task_id":"one","name":"stale"}));
    let mut changed = store.get_scheduled_task("one").unwrap();
    changed.name = "human edit".into();
    store.update_scheduled_task(&changed).unwrap();
    assert!(schedule_ops::answer_confirmation(&store, &wake, stale, "Permitir", "control:app", 101).is_err());
    assert_eq!(store.get_scheduled_task("one").unwrap().name, "human edit");
    schedule_ops::answer_confirmation(&store, &wake, stale, "Rechazar", "control:app", 101).unwrap();
    let invalid = schedule_ops::request(&store, &wake, &json!({"action":"update","task_id":"one","cron":"bad"}), "mcp", 100);
    assert_eq!(invalid["ok"], false);
    assert_eq!(store.get_scheduled_task("one").unwrap().name, "human edit");
    let delete = pending(json!({"action":"delete","task_id":"one"}));
    assert!(schedule_ops::answer_confirmation(&store, &wake, delete, "allow", "control:app", 100 + 86400).is_err());
    assert_eq!(schedule_ops::expire_confirmations(&store, 100 + 86400).unwrap(), vec![delete]);
    assert!(store.get_scheduled_task("one").is_ok());
    let delete = pending(json!({"action":"delete","task_id":"one"}));
    schedule_ops::answer_confirmation(&store, &wake, delete, "sí", "control:app", 101).unwrap();
    assert!(store.get_scheduled_task("one").is_err());
    let audit = store.list_audit().unwrap();
    for action in ["schedule.confirmation_allowed", "schedule.confirmation_rejected", "schedule.confirmation_expired", "schedule.update", "schedule.delete"] { assert!(audit.iter().any(|e| e.action == action), "{action}"); }
}

#[test]
fn create_valid_schedule_and_reject_invalid_cron() {
    let store = Store::open_in_memory().unwrap();
    let mut task = sample_task();
    store.create_scheduled_task(&task).unwrap();
    task.id = "invalid".into();
    task.cron = "nope".into();
    assert!(store.create_scheduled_task(&task).is_err());
    assert_eq!(store.list_scheduled_tasks().unwrap(), vec![sample_task()]);
}

#[test]
fn task_crud_and_invalid_update() {
    let store = Store::open_in_memory().unwrap();
    let mut task = sample_task();
    store.create_scheduled_task(&task).unwrap();
    assert_eq!(store.get_scheduled_task("one").unwrap(), task);
    task.name = "changed".into();
    store.update_scheduled_task(&task).unwrap();
    let mut invalid = task.clone();
    invalid.cron = "nope".into();
    assert!(store.update_scheduled_task(&invalid).is_err());
    assert_eq!(store.list_scheduled_tasks().unwrap(), vec![task]);
    store.delete_scheduled_task("one").unwrap();
    assert!(store.get_scheduled_task("one").is_err());
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
}

#[test]
fn running_query_tracks_only_active_runs_for_the_task() {
    let store = Store::open_in_memory().unwrap();
    store.create_scheduled_task(&sample_task()).unwrap();
    let mut other = sample_task();
    other.id = "two".into();
    store.create_scheduled_task(&other).unwrap();
    assert!(!store.has_running_run("one").unwrap());
    let run = ScheduledRun { id: "run".into(), task_id: "one".into(), due_at: 1, started_at: 1, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.insert_scheduled_run(&run).unwrap();
    assert!(store.has_running_run("one").unwrap());
    assert!(!store.has_running_run("two").unwrap());
    store.finish_scheduled_run("run", 2, "ok", None, None).unwrap();
    assert!(!store.has_running_run("one").unwrap());
}

#[test]
fn run_history_is_bounded_sorted_and_pruned() {
    let store = Store::open_in_memory().unwrap();
    store.create_scheduled_task(&sample_task()).unwrap();
    for (id, started) in [("old", 1), ("new", 2)] {
        let run = ScheduledRun { id: id.into(), task_id: "one".into(), due_at: started, started_at: started, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
        store.insert_scheduled_run(&run).unwrap();
        store.finish_scheduled_run(id, started + 1, "ok", Some(&"é".repeat(9000)), None).unwrap();
    }
    let runs = store.list_scheduled_runs("one", 1).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "new");
    assert!(runs[0].output.as_ref().unwrap().len() <= 16 * 1024);
    assert_eq!(store.prune_scheduled_runs(90 * 86400 + 2).unwrap(), 1);
    assert_eq!(store.list_scheduled_runs("one", 5).unwrap().len(), 1);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn operator_schedule_crud_and_validation() {
    use std::{io::{BufRead, BufReader, Write}, os::unix::net::UnixStream, time::Duration};
    use nova_core::daemon::{init, serve::{self, Config}};
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let request = |v: serde_json::Value| -> serde_json::Value {
        let mut s = UnixStream::connect(dir.join("operator.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(s, "{v}").unwrap();
        let mut line = String::new(); BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let before = store.list_audit().unwrap().len();
    let invalid = request(json!({"id":1,"op":"schedule","action":"create","name":"Noticias","instruction":"Busca","cron":"bad"}));
    assert_eq!(invalid["ok"], false);
    assert!(invalid["error"]["message"].as_str().unwrap().contains("Expresión cron no válida"));
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
    assert_eq!(store.list_audit().unwrap().len(), before);
    let created = request(json!({"id":2,"op":"schedule","action":"create","name":"Noticias","instruction":"Busca","cron":"0 7 * * *","actor":"operator"}));
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(created["task"]["describe_es"], "todos los días a las 07:00");
    assert!(created["task"]["next_run_at"]["iso"].is_string());
    assert!(created["task"]["next_run_at"]["madrid"].is_string());
    let id = created["task"]["id"].as_str().unwrap();
    assert_eq!(request(json!({"id":3,"op":"schedule","action":"list"}))["tasks"][0]["id"], id);
    assert_eq!(request(json!({"id":4,"op":"schedule","action":"get","task_id":id}))["task"]["id"], id);
    assert_eq!(request(json!({"id":5,"op":"schedule","action":"update","task_id":id,"name":"Nuevo"}))["task"]["name"], "Nuevo");
    assert_eq!(request(json!({"id":6,"op":"schedule","action":"set_enabled","task_id":id,"enabled":false}))["task"]["enabled"], false);
    assert_eq!(request(json!({"id":7,"op":"schedule","action":"set_enabled","task_id":id,"enabled":true}))["task"]["enabled"], true);
    assert_eq!(request(json!({"id":8,"op":"schedule","action":"runs","task_id":id,"limit":10}))["runs"], json!([]));
    let now = chrono::Utc::now().timestamp();
    let active = ScheduledRun { id: "active-test".into(), task_id: id.into(), due_at: now, started_at: now, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.insert_scheduled_run(&active).unwrap();
    let before_task = store.get_scheduled_task(id).unwrap();
    let before_audit = store.list_audit().unwrap().len();
    let busy = request(json!({"id":9,"op":"schedule","action":"run_now","task_id":id}));
    assert_eq!(busy["error"]["message"], "La tarea ya se está ejecutando");
    assert_eq!(store.get_scheduled_task(id).unwrap(), before_task);
    assert_eq!(store.list_audit().unwrap().len(), before_audit);
    store.finish_scheduled_run("active-test", now, "ok", None, None).unwrap();
    assert_eq!(request(json!({"id":10,"op":"schedule","action":"run_now","task_id":id,"actor":"mcp"}))["ok"], true);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.list_scheduled_runs(id, 10).unwrap().len() >= 2 { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("scheduler did not wake");
    assert!(store.list_audit().unwrap().iter().any(|entry| entry.actor == "mcp" && entry.action == "schedule.run_now"));
    assert_eq!(request(json!({"id":11,"op":"schedule","action":"delete","task_id":id}))["ok"], true);
    assert!(store.list_scheduled_tasks().unwrap().is_empty());
    let audit = store.list_audit().unwrap();
    assert!(audit.iter().any(|entry| entry.actor == "operator" && entry.action == "schedule.create"));
    assert!(audit.iter().any(|entry| entry.action == "schedule.update"));
    assert_eq!(audit.iter().filter(|entry| entry.action == "schedule.set_enabled" && entry.actor == "operator").count(), 2);
    assert!(audit.iter().any(|entry| entry.action == "schedule.delete"));
    server.shutdown().await;
}

struct MarkerExecutor { answer: &'static str, delivered: std::sync::Mutex<Vec<String>> }
impl nova_core::daemon::scheduler::Executor for MarkerExecutor {
    fn run(&self, _: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { Ok(self.answer.into()) })
    }
    fn deliver(&self, _: &ScheduledTask, _: &str, text: &str) -> Option<String> {
        self.delivered.lock().unwrap().push(text.into());
        None
    }
}

#[tokio::test]
async fn scheduler_silences_marker_and_delivers_content() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    for (answer, expected, delivered) in [(" `\"sin_novedades.\"` ", "Sin novedades", None), ("SIN_NOVEDADES\nHay noticias", "Hay noticias", Some("Hay noticias"))] {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut task = sample_task();
        task.next_run_at = Some(1_700_000_100);
        store.lock().unwrap().create_scheduled_task(&task).unwrap();
        let executor = Arc::new(MarkerExecutor { answer, delivered: Mutex::new(Vec::new()) });
        Scheduler { store: store.clone(), executor: executor.clone() }.tick(1_700_000_100, false).await.unwrap();
        let guard = store.lock().unwrap();
        let run = guard.list_scheduled_runs("one", 1).unwrap().remove(0);
        assert_eq!(run.status, "ok");
        assert_eq!(run.output.as_deref(), Some(expected));
        assert_eq!(executor.delivered.lock().unwrap().as_slice(), delivered.into_iter().collect::<Vec<_>>());
        if delivered.is_none() { assert!(guard.list_attention(true).unwrap().is_empty()); }
    }
}

struct FakeExecutor;
impl nova_core::daemon::scheduler::Executor for FakeExecutor {
    fn run(&self, task: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { if task.name == "fail" { Err("failure".into()) } else { Ok("done".into()) } })
    }
}

#[tokio::test]
async fn scheduler_executes_due_tasks_and_records_outcome() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "ok");
    assert_eq!(runs[0].output.as_deref(), Some("done"));
    assert!(!runs[0].delayed);
    let task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    assert_eq!(task.last_run_at, Some(1_700_000_100));
    assert!(task.next_run_at.unwrap() > 1_700_000_100);
}

#[tokio::test]
async fn scheduled_ntfy_attention_tracks_latest_run() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let guard = store.lock().unwrap();
    let run = guard.list_scheduled_runs("one", 1).unwrap().remove(0);
    let items = guard.list_attention(true).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].session, format!("nova.schedule:{}", run.id));
    assert_eq!(items[0].kind, "finished");
    assert_eq!(items[0].detail.as_deref(), Some("done"));
    drop(guard);
    let mut task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    task.name = "fail".into();
    task.next_run_at = Some(1_700_000_200);
    store.lock().unwrap().update_scheduled_task(&task).unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    let guard = store.lock().unwrap();
    let items = guard.list_attention(true).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, "failed");
    assert_eq!(items[0].detail.as_deref(), Some("failure"));
    assert_eq!(guard.list_attention(false).unwrap().len(), 2);
}

#[tokio::test]
async fn disconnected_voice_is_recorded_without_losing_outcome() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.deliver_ntfy = false;
    task.deliver_voice_device = Some("missing".into());
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let guard = store.lock().unwrap();
    let run = guard.list_scheduled_runs("one", 1).unwrap().remove(0);
    assert_eq!(run.status, "ok");
    assert_eq!(run.output.as_deref(), Some("done"));
    assert_eq!(run.error.as_deref(), Some("voice: dispositivo no conectado"));
}

#[tokio::test]
async fn scheduler_pass_runs_two_due_tasks_once() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    task.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    scheduler.tick(1_700_000_100, false).await.unwrap();
    for id in ["one", "two"] {
        let runs = store.lock().unwrap().list_scheduled_runs(id, 10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "ok");
        assert_eq!(runs[0].output.as_deref(), Some("done"));
    }
}

#[tokio::test]
async fn scheduler_startup_runs_one_missed_occurrence_delayed() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_300, true).await.unwrap();
    scheduler.tick(1_700_000_300, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].delayed);
    assert_eq!(runs[0].status, "ok");
}

#[tokio::test]
async fn scheduler_records_failures_and_skips_overlapping_execution() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.name = "fail".into();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs[0].status, "failed");
    assert_eq!(runs[0].error.as_deref(), Some("failure"));
    let mut task = store.lock().unwrap().get_scheduled_task("one").unwrap();
    task.next_run_at = Some(1_700_000_200);
    store.lock().unwrap().update_scheduled_task(&task).unwrap();
    let active = ScheduledRun { id: "active".into(), task_id: "one".into(), due_at: 1_700_000_101, started_at: 1_700_000_101, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.lock().unwrap().insert_scheduled_run(&active).unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    scheduler.tick(1_700_000_200, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].status, "skipped");
    assert_eq!(runs[1], active);
}

#[tokio::test]
async fn startup_recovers_interrupted_run_and_catches_up() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let active = ScheduledRun { id: "interrupted".into(), task_id: "one".into(), due_at: 1_700_000_040, started_at: 1_700_000_040, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
    store.lock().unwrap().insert_scheduled_run(&active).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(1_700_000_300, true).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].status, "ok");
    assert!(runs[0].delayed);
    assert_eq!(runs[1].status, "failed");
    assert_eq!(runs[1].error.as_deref(), Some("ejecución interrumpida por reinicio"));
    assert!(runs[1].finished_at.is_some());
}

#[tokio::test]
async fn startup_recovers_all_running_rows_without_changing_finished_history() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.enabled = false;
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let mut other = task.clone();
    other.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&other).unwrap();
    for (id, task_id, started) in [("active-old", "one", 1), ("finished", "one", 2), ("active-new", "one", 3), ("other", "two", 4)] {
        let run = ScheduledRun { id: id.into(), task_id: task_id.into(), due_at: started, started_at: started, finished_at: None, status: "running".into(), delayed: false, output: None, error: None };
        store.lock().unwrap().insert_scheduled_run(&run).unwrap();
    }
    store.lock().unwrap().finish_scheduled_run("finished", 5, "ok", Some("kept"), None).unwrap();
    let before = store.lock().unwrap().list_scheduled_runs("one", 10).unwrap().into_iter().find(|run| run.id == "finished").unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(FakeExecutor) };
    scheduler.tick(100, true).await.unwrap();
    let guard = store.lock().unwrap();
    let runs = guard.list_scheduled_runs("one", 10).unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(*runs.iter().find(|run| run.id == "finished").unwrap(), before);
    for run in runs.iter().filter(|run| run.id != "finished").chain(guard.list_scheduled_runs("two", 10).unwrap().iter()) {
        assert_eq!(run.status, "failed");
        assert_eq!(run.finished_at, Some(100));
        assert_eq!(run.error.as_deref(), Some("ejecución interrumpida por reinicio"));
    }
}

struct DeletingExecutor { store: std::sync::Arc<std::sync::Mutex<Store>> }
impl nova_core::daemon::scheduler::Executor for DeletingExecutor {
    fn run(&self, task: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move {
            if task.id == "one" {
                self.store.lock().unwrap().delete_scheduled_task(&task.id).unwrap();
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Ok("done".into())
        })
    }
}

#[tokio::test]
async fn scheduler_drains_other_execution_after_finish_error() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.deliver_ntfy = false;
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    task.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let scheduler = Scheduler { store: store.clone(), executor: Arc::new(DeletingExecutor { store: store.clone() }) };
    scheduler.tick(1_700_000_100, false).await.unwrap();
    let guard = store.lock().unwrap();
    assert!(guard.get_scheduled_task("one").is_err());
    let runs = guard.list_scheduled_runs("two", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "ok");
    assert_eq!(runs[0].output.as_deref(), Some("done"));
}

struct BlockingExecutor { started: std::sync::Arc<tokio::sync::Notify>, release: std::sync::Arc<tokio::sync::Notify> }
impl nova_core::daemon::scheduler::Executor for BlockingExecutor {
    fn run(&self, task: ScheduledTask) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { if task.id == "one" { self.started.notify_one(); self.release.notified().await; } Ok("done".into()) })
    }
}

#[tokio::test]
async fn startup_catches_up_other_tasks_while_one_is_running() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.cron = "* * * * *".into();
    task.created_at = 1_700_000_000;
    task.next_run_at = Some(1_700_000_040);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    task.id = "two".into();
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let scheduler = Arc::new(Scheduler { store: store.clone(), executor: Arc::new(BlockingExecutor { started: started.clone(), release: release.clone() }) });
    let worker = { let scheduler = scheduler.clone(); tokio::spawn(async move { scheduler.tick(1_700_000_300, true).await.unwrap() }) };
    started.notified().await;
    scheduler.tick(1_700_000_301, false).await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("two", 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(runs[0].delayed);
    release.notify_one();
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn scheduler_records_completion_after_execution_time() {
    use std::sync::{Arc, Mutex};
    use nova_core::daemon::scheduler::Scheduler;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut task = sample_task();
    task.next_run_at = Some(1_700_000_100);
    store.lock().unwrap().create_scheduled_task(&task).unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let scheduler = Arc::new(Scheduler { store: store.clone(), executor: Arc::new(BlockingExecutor { started: started.clone(), release: release.clone() }) });
    let worker = { let scheduler = scheduler.clone(); tokio::spawn(async move { scheduler.tick(1_700_000_100, false).await.unwrap() }) };
    started.notified().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    release.notify_one();
    worker.await.unwrap();
    let runs = store.lock().unwrap().list_scheduled_runs("one", 1).unwrap();
    assert_eq!(runs[0].started_at, 1_700_000_100);
    assert_eq!(runs[0].finished_at, Some(1_700_000_110));
}

#[test]
fn scheduled_tables_are_created_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = Store::open(&path).unwrap();
    assert!(store.schema_version().unwrap() >= 8);
    drop(store);
    Store::open(&path).unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    for table in ["tasks", "scheduled_tasks", "scheduled_runs"] {
        let count: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [table], |row| row.get(0)).unwrap();
        assert_eq!(count, 1, "missing table {table}");
    }
}
