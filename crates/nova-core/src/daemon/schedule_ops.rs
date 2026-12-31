//! Shared JSON operations for scheduled tasks.
use crate::{services::schedule::Schedule, storage::{Error, NewAuditEntry, ScheduledTask, Store}};
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde_json::{json, Value};
use tokio::sync::Notify;

pub(crate) fn default_voice(value: &mut Value, origin: Option<&crate::services::turn_origin::TurnOrigin>) {
    let Some(origin) = origin.filter(|o| o.spoken && !matches!(o.actor_id.as_str(), "schedule" | "unknown" | "operator")) else { return };
    if value.get("action") != Some(&json!("create")) { return; }
    let Some(root) = value.as_object_mut() else { return };
    let deliver = root.entry("deliver").or_insert_with(|| json!({}));
    let Some(deliver) = deliver.as_object_mut() else { return };
    if !deliver.contains_key("voice_targets") && !deliver.contains_key("voice_device") {
        deliver.insert("voice_targets".into(), json!([{"device": origin.actor_id}]));
    }
}

fn invalid(message: impl Into<String>) -> Error { Error::InvalidState(message.into()) }
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid(format!("El campo {key} es obligatorio")))
}
pub(crate) fn local_text(date: DateTime<Utc>) -> String {
    date.with_timezone(&crate::services::time_zone::current()).format("%d/%m/%Y %H:%M %Z").to_string()
}
fn task_json(t: &ScheduledTask) -> Result<Value, Error> {
    let schedule = Schedule::new(&t.cron).map_err(invalid)?;
    // The legacy `madrid` key contains the installation-local text.
    let next = t.next_run_at.and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0)).map(|d| json!({"iso":d.to_rfc3339(),"madrid":local_text(d),"time_zone":crate::services::time_zone::current().name()}));
    let mut value = json!({"id":t.id,"name":t.name,"instruction":t.instruction,"cron":t.cron,"enabled":t.enabled,"deliver":{"ntfy":t.deliver_ntfy,"voice_device":t.deliver_voice_device,"conversation":t.deliver_conversation},"created_at":t.created_at,"updated_at":t.updated_at,"last_run_at":t.last_run_at,"next_run_at":next,"describe_es":schedule.describe_es()});
    if !t.voice_targets.is_empty() { value["deliver"]["voice_targets"] = json!(t.voice_targets); }
    Ok(value)
}
pub(crate) fn validate_targets(store: &Store, targets: &[nova_proto::VoiceTarget]) -> Result<(), Error> {
    use nova_proto::VoiceTarget;
    use crate::storage::{NodeStatus, Role};
    if targets.len() > 16 { return Err(invalid("Demasiados destinos de voz")); }
    let groups = crate::services::voice_groups::list(store)?;
    for (i, target) in targets.iter().enumerate() {
        if targets[..i].contains(target) { return Err(invalid("Destino de voz duplicado")); }
        match target {
            VoiceTarget::Device(id) => match store.get_node(id) {
                Ok(node) if node.role == Role::Control && node.status != NodeStatus::Revoked => (),
                Ok(_) | Err(Error::NotFound { .. }) => return Err(invalid(format!("Dispositivo desconocido: {id}"))),
                Err(e) => return Err(e),
            },
            VoiceTarget::Group(id) if !groups.iter().any(|g| g.id == *id) => return Err(invalid(format!("Grupo desconocido: {id}"))),
            VoiceTarget::Group(_) => (),
        }
    }
    Ok(())
}
fn apply(store: &Store, t: &mut ScheduledTask, v: &Value) -> Result<(), Error> {
    for key in ["name", "instruction", "cron"] {
        if v.get(key).is_some() {
            let val = required(v, key)?.to_string();
            match key { "name" => t.name = val, "instruction" => t.instruction = val, _ => t.cron = val }
        }
    }
    if let Some(deliver) = v.get("deliver") {
        let d = deliver.as_object().ok_or_else(|| invalid("El campo deliver debe ser un objeto"))?;
        for (key, value) in d {
            match key.as_str() {
                "ntfy" => t.deliver_ntfy = value.as_bool().ok_or_else(|| invalid("ntfy debe ser booleano"))?,
                "conversation" => t.deliver_conversation = value.as_bool().ok_or_else(|| invalid("conversation debe ser booleano"))?,
                "voice_device" | "voice_targets" => (),
                _ => return Err(invalid(format!("Campo de entrega desconocido: {key}"))),
            }
        }
        if let Some(value) = d.get("voice_targets") {
            let targets = if value.is_null() { vec![] } else { serde_json::from_value(value.clone()).map_err(|_| invalid("voice_targets debe ser una lista de destinos válidos"))? };
            validate_targets(store, &targets)?;
            t.set_voice_targets(targets);
        } else if let Some(value) = d.get("voice_device") {
            let device = if value.is_null() { None } else { Some(value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid("voice_device debe ser un identificador válido"))?.to_owned()) };
            if device != t.deliver_voice_device {
                let targets = device.into_iter().map(nova_proto::VoiceTarget::Device).collect::<Vec<_>>();
                validate_targets(store, &targets)?;
                t.set_voice_targets(targets);
            }
        }
    }
    Schedule::new(&t.cron).map_err(invalid)?;
    Ok(())
}

/// Produce the control snapshot from the same operations used by operator and MCP.
pub fn control_snapshot(store: &Store, wake: &Notify, now: i64) -> Result<Vec<nova_proto::ScheduleTask>, Error> {
    let value = request(store, wake, &json!({"action":"list"}), "control", now);
    let tasks = value["tasks"].as_array().ok_or_else(|| invalid("No se pudo consultar la programación"))?;
    tasks.iter().map(|value| control_task(store, value)).collect()
}

pub fn control_task(store: &Store, value: &Value) -> Result<nova_proto::ScheduleTask, Error> {
    let mut value = value.clone();
    let id = required(&value, "id")?;
    let last = store.list_scheduled_runs(id, 1)?.into_iter().next();
    value["last_run"] = match last {
        Some(run) => json!({"status":run.status,"delayed":run.delayed,"finished_at":run.finished_at,"summary":run.output.or(run.error).map(|s| s.chars().take(300).collect::<String>())}),
        None => Value::Null,
    };
    serde_json::from_value(value).map_err(|e| invalid(format!("Tarea inválida: {e}")))
}
fn audit(store: &Store, actor: &str, action: &str, id: &str, now: i64) -> Result<(), Error> {
    store.append_audit(&NewAuditEntry { ts: now, actor: actor.into(), action: format!("schedule.{action}"), target_node: None, params_json: json!({"task_id":id}).to_string(), outcome: "ok".into() })?;
    Ok(())
}
const CONFIRM_PREFIX: &str = "nova.schedule.confirm:";
const CONFIRM_TTL: i64 = 24 * 60 * 60;

fn configuration(task: &ScheduledTask) -> Value {
    json!({"id":task.id,"name":task.name,"instruction":task.instruction,"cron":task.cron,"enabled":task.enabled,"ntfy":task.deliver_ntfy,"voice_device":task.deliver_voice_device,"voice_targets":task.voice_targets,"conversation":task.deliver_conversation})
}

fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect::<String>().split(' ').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

pub(super) fn delivery(store: &Store, task: &ScheduledTask) -> Result<String, Error> {
    use nova_proto::VoiceTarget;
    let groups = crate::services::voice_groups::list(store)?;
    let mut names = Vec::new();
    for target in &task.voice_targets {
        names.push(match target {
            VoiceTarget::Device(id) => clean(&store.get_node(id).map(|n| n.display_name).unwrap_or_else(|_| id.clone())),
            VoiceTarget::Group(id) => format!("el grupo {}", clean(groups.iter().find(|g| g.id == *id).map(|g| g.name.as_str()).unwrap_or(id))),
        });
    }
    let mut parts = Vec::new();
    if task.deliver_conversation { parts.push("en la conversación".to_owned()); }
    if !names.is_empty() {
        let last = names.pop().unwrap();
        let text = if names.is_empty() { last } else { format!("{} y {last}", names.join(", ")) };
        parts.push(format!("por voz en {text}"));
    }
    if task.deliver_ntfy { parts.push("por notificación".to_owned()); }
    if parts.is_empty() { return Ok("no avisará en ningún sitio; solo queda guardado".into()); }
    if task.voice_targets.is_empty() { parts.push("sin voz".into()); }
    Ok(parts.join(", "))
}

fn next_text(schedule: &Schedule, now: i64) -> Option<String> {
    let date = schedule.next_after(DateTime::from_timestamp(now, 0)?)?.with_timezone(&crate::services::time_zone::current());
    let days = ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"];
    let months = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];
    Some(format!("{} {} de {}, {:02}:{:02}", days[date.weekday().num_days_from_monday() as usize], date.day(), months[date.month0() as usize], date.hour(), date.minute()))
}

fn pending_change(store: &Store, v: &Value, action: &str, now: i64) -> Result<Value, Error> {
    let (mut task, baseline) = if action == "create" {
        (ScheduledTask { id: String::new(), name: required(v,"name")?.into(), instruction: required(v,"instruction")?.into(), cron: required(v,"cron")?.into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets: vec![], deliver_conversation:false, created_at:now, updated_at:now, last_run_at:None, next_run_at:None }, Value::Null)
    } else {
        let task = store.get_scheduled_task(required(v,"task_id")?)?;
        let baseline = configuration(&task);
        (task, baseline)
    };
    let before = task.clone();
    if matches!(action, "create" | "update") { apply(store, &mut task, v)?; }
    if action == "set_enabled" { task.enabled = v.get("enabled").and_then(Value::as_bool).ok_or_else(|| invalid("enabled debe ser booleano"))?; }
    let mut random = [0u8;16];
    getrandom::fill(&mut random).map_err(|e| invalid(format!("No se pudo generar identificador: {e}")))?;
    let change_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let marker = format!("{CONFIRM_PREFIX}{change_id}");
    let verb = match action { "create" => "crear", "update" => "cambiar", "delete" => "borrar", "set_enabled" if task.enabled => "activar", _ => "desactivar" };
    let title = format!("Nova quiere {verb} la tarea «{}»", clean(&if action == "update" { &before.name } else { &task.name }));
    let mut lines = Vec::new();
    if action == "create" {
        let schedule = Schedule::new(&task.cron).map_err(invalid)?;
        lines.push(format!("Cuándo: {}", schedule.approval_description()));
        if let Some(next) = next_text(&schedule, now) { lines.push(format!("Próxima vez: {next}")); }
        lines.push(format!("Avisará: {}", delivery(store, &task)?));
        if !task.enabled { lines.push("Estado: desactivada".into()); }
        lines.push(format!("Qué hará: {}", clean(&task.instruction)));
    } else if action == "update" {
        lines.push(format!("Tarea: {}", clean(&before.name)));
        if before.name != task.name { lines.push(format!("Nombre: antes {}, ahora {}", clean(&before.name), clean(&task.name))); }
        if before.cron != task.cron { lines.push(format!("Cuándo: antes {}, ahora {}", Schedule::new(&before.cron).map_err(invalid)?.approval_description(), Schedule::new(&task.cron).map_err(invalid)?.approval_description())); }
        if before.voice_targets != task.voice_targets || before.deliver_ntfy != task.deliver_ntfy || before.deliver_conversation != task.deliver_conversation { lines.push(format!("Avisará: antes {}, ahora {}", delivery(store, &before)?, delivery(store, &task)?)); }
        if !task.enabled { lines.push("Estado: desactivada".into()); }
        if before.instruction != task.instruction { lines.push(format!("Qué hará: {}", clean(&task.instruction))); }
    } else {
        lines.push(format!("Tarea: {}", clean(&task.name)));
        lines.push(match action { "delete" => "Se borrará la tarea.", "set_enabled" if task.enabled => "Se activará la tarea.", _ => "Se desactivará la tarea." }.into());
        let schedule = Schedule::new(&task.cron).map_err(invalid)?;
        lines.push(format!("Cuándo: {}", schedule.approval_description()));
        if action == "set_enabled" && task.enabled { if let Some(next) = next_text(&schedule, now) { lines.push(format!("Próxima vez: {next}")); } }
        lines.push(format!("Avisará: {}", delivery(store, &task)?));
        lines.push(format!("Qué hará: {}", clean(&task.instruction)));
    }
    let mut detail = lines.join("\n");
    const MARKER: &str = " (recortado)";
    let old_reserve = if action == "update" && before.instruction != task.instruction {
        "\nAntes: ".len() + clean(&before.instruction).len().min(MARKER.len())
    } else { 0 };
    if matches!(action, "create" | "update") && detail.len() + old_reserve > nova_proto::MAX_ATTENTION_DETAIL_BYTES {
        return Err(invalid("La instrucción es demasiado larga para poder aprobarla"));
    }
    if action == "update" && before.instruction != task.instruction {
        detail.push_str(&format!("\nAntes: {}", clean(&before.instruction)));
    }
    if detail.len() > nova_proto::MAX_ATTENTION_DETAIL_BYTES {
        let mut end = nova_proto::MAX_ATTENTION_DETAIL_BYTES - MARKER.len();
        while !detail.is_char_boundary(end) { end -= 1; }
        detail.truncate(end);
        detail.push_str(MARKER);
    }
    let item = crate::storage::Attention { question: None, id:0, node:"core".into(), session:marker.clone(), kind:"needs_you".into(), title, cwd:marker.clone(), detail:Some(detail), question_id:Some(marker), options:Some(vec!["Permitir".into(),"Rechazar".into()]), since:now, created_at:now, updated_at:now, resolved_at:None, resolution:None };
    let (item, _) = store.upsert_attention(&item)?;
    store.insert_pending_schedule_change(item.id, &json!({"request":v,"baseline":baseline}).to_string(), now.saturating_add(CONFIRM_TTL))?;
    audit(store, "mcp", "confirmation_requested", &change_id, now)?;
    Ok(json!({"message":"Pendiente de tu confirmación en la app", "attention_id":item.id}))
}

pub fn answer_confirmation(store: &Store, wake: &Notify, attention_id: i64, value: &str, actor: &str, now: i64) -> Result<(), Error> {
    let accept = match value.trim().to_lowercase().as_str() {
        "sí" | "si" | "permitir" | "acepto" | "hazlo" | "ok" | "yes" | "y" | "allow" | "accept" => true,
        "no" | "rechazar" | "deniego" | "n" | "deny" | "reject" => false,
        _ => return Err(invalid("Responde Permitir o Rechazar")),
    };
    if actor == "mcp" { return Err(invalid("Esta solicitud requiere confirmación humana")); }
    store.transaction(|store| {
        let item = store.get_attention(attention_id)?;
        if item.resolved_at.is_some() || !item.session.starts_with(CONFIRM_PREFIX) { return Err(invalid("Esta solicitud ya no está pendiente")); }
        let (payload, expires_at) = store.pending_schedule_change(attention_id)?.ok_or_else(|| invalid("Esta solicitud ya no está pendiente"))?;
        if now >= expires_at { return Err(invalid("Esta solicitud ha caducado")); }
        let payload: Value = serde_json::from_str(&payload).map_err(|e| invalid(format!("Cambio pendiente inválido: {e}")))?;
        let request = &payload["request"];
        if accept {
            if !payload["baseline"].is_null() {
                let current = store.get_scheduled_task(required(request, "task_id")?)?;
                if configuration(&current) != payload["baseline"] { return Err(invalid("La tarea cambió desde la solicitud")); }
            }
            let response = request_impl(store, &Notify::new(), request, "mcp", now, false);
            if response["ok"] != true { return Err(invalid(response["error"]["message"].as_str().unwrap_or("No se pudo aplicar el cambio"))); }
        }
        store.delete_pending_schedule_change(attention_id)?;
        store.resolve_attention(attention_id, if accept { "allowed" } else { "rejected" }, now)?;
        audit(store, actor, if accept { "confirmation_allowed" } else { "confirmation_rejected" }, &item.session, now)?;
        Ok(())
    })?;
    if accept { wake.notify_one(); }
    Ok(())
}

pub fn expire_confirmations(store: &Store, now: i64) -> Result<Vec<i64>, Error> {
    store.transaction(|store| {
        let mut expired = Vec::new();
        for item in store.list_attention(false)? {
            if !item.session.starts_with(CONFIRM_PREFIX) { continue; }
            if store.pending_schedule_change(item.id)?.is_some_and(|(_, expires)| now >= expires) {
                store.delete_pending_schedule_change(item.id)?;
                if item.resolved_at.is_none() {
                    store.resolve_attention(item.id, "expired", now)?;
                    audit(store, "core", "confirmation_expired", &item.session, now)?;
                    expired.push(item.id);
                }
            }
        }
        Ok(expired)
    })
}

#[cfg(test)]
mod registered_tests {
    use super::*;
    use crate::daemon::scheduler::MANUAL_RUNS;

    #[test]
    fn schedule_default_voice_respects_explicit_delivery_and_origin() {
        use crate::services::turn_origin::TurnOrigin;
        let spoken = TurnOrigin::new("phone", true).spoken(true);
        let written = TurnOrigin::new("phone", true);
        let mut value = json!({"action":"create"});
        default_voice(&mut value, Some(&spoken));
        assert_eq!(value, json!({"action":"create","deliver":{"voice_targets":[{"device":"phone"}]}}));
        let mut value = json!({"action":"create","deliver":{"ntfy":true}});
        default_voice(&mut value, Some(&spoken));
        assert_eq!(value, json!({"action":"create","deliver":{"ntfy":true,"voice_targets":[{"device":"phone"}]}}));
        for original in [
            json!({"action":"create","deliver":{"voice_targets":null}}),
            json!({"action":"create","deliver":{"voice_targets":[]}}),
            json!({"action":"create","deliver":{"voice_targets":[{"device":"other"}]}}),
            json!({"action":"create","deliver":{"voice_device":null}}),
            json!({"action":"create","deliver":{"voice_device":"other"}}),
            json!({"action":"update"}),
            json!({"action":"create","deliver":null}),
        ] {
            let mut value = original.clone();
            default_voice(&mut value, Some(&spoken));
            assert_eq!(value, original);
        }
        for origin in [None, Some(&written), Some(&TurnOrigin::new("schedule", true).spoken(true)),
            Some(&TurnOrigin::new("unknown", true).spoken(true)), Some(&TurnOrigin::new("operator", true).spoken(true))] {
            let mut value = json!({"action":"create"});
            default_voice(&mut value, origin);
            assert_eq!(value, json!({"action":"create"}));
        }
    }

    #[test]
    fn schedule_registered_before_request_and_cleanup() {
        let task = "test-f095e14a-order";
        let v = json!({"action":"run_now","task_id":task});
        let result = registered_request(&v, Some("control-a"), || {
            assert_eq!(MANUAL_RUNS.take(task), Some(Some("control-a".into())));
            json!({"ok":true})
        });
        assert_eq!(result["ok"], true);
        assert_eq!(MANUAL_RUNS.take(task), None);
        let task = "test-e6cd41b0-pending";
        let v = json!({"action":"run_now","task_id":task});
        registered_request(&v, None, || json!({"ok":true,"attention_id":123}));
        assert_eq!(MANUAL_RUNS.take(task), None);
    }

    #[test]
    fn schedule_registered_rejections_preserve_previous_requester() {
        let store = Store::open_in_memory().unwrap();
        let wake = Notify::new();
        let mut task = ScheduledTask { id:"test-4af671dc-disabled".into(), name:"test".into(), instruction:"test".into(), cron:"* * * * *".into(), enabled:false, deliver_ntfy:false, deliver_voice_device:None, voice_targets: vec![], deliver_conversation:false, created_at:1, updated_at:1, last_run_at:None, next_run_at:None };
        store.create_scheduled_task(&task).unwrap();
        for id in [&*task.id, "test-1fd82c9a-missing"] {
            let v = json!({"action":"run_now","task_id":id});
            assert_eq!(run_now_registered(&store, &wake, &v, "control:a", 100, Some("new"))["ok"], false);
            assert_eq!(MANUAL_RUNS.take(id), None);
            MANUAL_RUNS.add(id, Some("old"));
            assert_eq!(run_now_registered(&store, &wake, &v, "control:a", 100, Some("new"))["ok"], false);
            assert_eq!(MANUAL_RUNS.take(id), Some(Some("old".into())));
        }
        task.enabled = true;
        store.update_scheduled_task(&task).unwrap();
        store.insert_scheduled_run(&crate::storage::ScheduledRun { id:"test-aed73b81-run".into(), task_id:task.id.clone(), due_at:100, started_at:100, finished_at:None, status:"running".into(), delayed:false, output:None, error:None }).unwrap();
        let v = json!({"action":"run_now","task_id":task.id});
        MANUAL_RUNS.add(&task.id, Some("old"));
        assert_eq!(run_now_registered(&store, &wake, &v, "control:a", 100, Some("new"))["ok"], false);
        assert_eq!(MANUAL_RUNS.take(&task.id), Some(Some("old".into())));
    }
}

fn registered_request(v: &Value, requester: Option<&str>, call: impl FnOnce() -> Value) -> Value {
    let Some(task) = (v["action"] == "run_now").then(|| v["task_id"].as_str()).flatten() else { return call() };
    let _guard = super::scheduler::MANUAL_REGISTRATION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let token = super::scheduler::MANUAL_RUNS.add(task, requester);
    let response = call();
    if response["ok"] != true || response.get("attention_id").is_some_and(|id| !id.is_null()) {
        super::scheduler::MANUAL_RUNS.rollback(token);
    }
    response
}

pub(crate) fn run_now_registered(store: &Store, wake: &Notify, v: &Value, actor: &str, now: i64, requester: Option<&str>) -> Value {
    registered_request(v, requester, || request(store, wake, v, actor, now))
}

pub fn request(store: &Store, wake: &Notify, v: &Value, actor: &str, now: i64) -> Value {
    request_impl(store, wake, v, actor, now, true)
}

fn request_impl(store: &Store, wake: &Notify, v: &Value, actor: &str, now: i64, defer: bool) -> Value {
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let action = v.get("action").and_then(Value::as_str).unwrap_or("");
    let result = store.transaction(|store| -> Result<Value, Error> {
        if defer && actor == "mcp" && matches!(action, "create" | "update" | "delete" | "set_enabled") {
            return pending_change(store, v, action, now);
        }
        match action {
            "list" => Ok(json!({"tasks":store.list_scheduled_tasks()?.iter().map(task_json).collect::<Result<Vec<_>, _>>()?})),
            "get" => Ok(json!({"task":task_json(&store.get_scheduled_task(required(v,"task_id")?)?)?})),
            "runs" => {
                let id = required(v,"task_id")?; store.get_scheduled_task(id)?;
                let limit = match v.get("limit") { None => 20, Some(x) => x.as_u64().filter(|n| (1..=100).contains(n)).ok_or_else(|| invalid("El límite debe estar entre 1 y 100"))? as usize };
                let runs: Vec<Value> = store.list_scheduled_runs(id, limit)?.iter().map(|r| json!({"id":r.id,"task_id":r.task_id,"due_at":r.due_at,"started_at":r.started_at,"finished_at":r.finished_at,"status":r.status,"delayed":r.delayed,"output":r.output,"error":r.error})).collect();
                Ok(json!({"runs":runs}))
            }
            "create" => {
                let mut bytes = [0u8;16]; getrandom::fill(&mut bytes).map_err(|e| invalid(format!("No se pudo generar identificador: {e}")))?;
                let mut task = ScheduledTask { id: bytes.iter().map(|b| format!("{b:02x}")).collect(), name: required(v,"name")?.into(), instruction: required(v,"instruction")?.into(), cron: required(v,"cron")?.into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, voice_targets: vec![], deliver_conversation:false, created_at:now, updated_at:now, last_run_at:None, next_run_at:None };
                apply(store, &mut task,v)?;
                if actor.starts_with("control:") { if let Some(enabled) = v.get("enabled") { task.enabled = enabled.as_bool().ok_or_else(|| invalid("enabled debe ser booleano"))?; } }
                task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None };
                store.create_scheduled_task(&task)?; audit(store,actor,action,&task.id,now)?;
                Ok(json!({"task":task_json(&task)?}))
            }
            "update" | "set_enabled" | "run_now" | "delete" => {
                let id = required(v,"task_id")?; let mut task = store.get_scheduled_task(id)?;
                if action == "delete" { store.delete_scheduled_task(id)?; audit(store,actor,action,id,now)?; return Ok(json!({"deleted":true})); }
                if action == "update" {
                    let old_cron = task.cron.clone(); let old_enabled = task.enabled; apply(store, &mut task,v)?;
                    if actor.starts_with("control:") { if let Some(enabled) = v.get("enabled") { task.enabled = enabled.as_bool().ok_or_else(|| invalid("enabled debe ser booleano"))?; } }
                    if task.cron != old_cron || task.enabled != old_enabled { task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None }; }
                } else if action == "set_enabled" {
                    task.enabled = v.get("enabled").and_then(Value::as_bool).ok_or_else(|| invalid("enabled debe ser booleano"))?;
                    task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None };
                } else {
                    if !task.enabled { return Err(invalid("La tarea está desactivada")); }
                    if store.has_running_run(id)? { return Err(invalid("La tarea ya se está ejecutando")); }
                    task.next_run_at = Some(now);
                }
                task.updated_at = now; store.update_scheduled_task(&task)?;
                if matches!(action,"update" | "set_enabled" | "run_now") { audit(store,actor,action,id,now)?; }
                Ok(json!({"task":task_json(&task)?}))
            }
            _ => Err(invalid("Acción de programación desconocida")),
        }
    });
    match result { Ok(mut data) => { if matches!(action,"create"|"update"|"set_enabled"|"run_now"|"delete") { wake.notify_one(); } data["id"] = id; data["ok"] = json!(true); data }, Err(e) => { let (code,message) = match e { Error::InvalidState(message) => ("invalid",message), Error::NotFound { .. } => ("not_found","Tarea no encontrada".into()), _ => ("internal","Error de almacenamiento".into()) }; json!({"id":id,"ok":false,"error":{"code":code,"message":message}}) } }
}
