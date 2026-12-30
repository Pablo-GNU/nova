//! Shared JSON operations for scheduled tasks.
use crate::{services::schedule::Schedule, storage::{Error, NewAuditEntry, ScheduledTask, Store}};
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde_json::{json, Value};
use tokio::sync::Notify;

fn invalid(message: impl Into<String>) -> Error { Error::InvalidState(message.into()) }
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid(format!("El campo {key} es obligatorio")))
}
fn task_json(t: &ScheduledTask) -> Result<Value, Error> {
    let schedule = Schedule::new(&t.cron).map_err(invalid)?;
    let next = t.next_run_at.and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0)).map(|d| json!({"iso":d.to_rfc3339(),"madrid":d.with_timezone(&chrono_tz::Europe::Madrid).format("%d/%m/%Y %H:%M %Z").to_string()}));
    Ok(json!({"id":t.id,"name":t.name,"instruction":t.instruction,"cron":t.cron,"enabled":t.enabled,"deliver":{"ntfy":t.deliver_ntfy,"voice_device":t.deliver_voice_device,"conversation":t.deliver_conversation},"created_at":t.created_at,"updated_at":t.updated_at,"last_run_at":t.last_run_at,"next_run_at":next,"describe_es":schedule.describe_es()}))
}
fn apply(t: &mut ScheduledTask, v: &Value) -> Result<(), Error> {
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
                "voice_device" => t.deliver_voice_device = if value.is_null() { None } else { Some(value.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid("voice_device debe ser un identificador válido"))?.to_owned()) },
                _ => return Err(invalid(format!("Campo de entrega desconocido: {key}"))),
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
    json!({"id":task.id,"name":task.name,"instruction":task.instruction,"cron":task.cron,"enabled":task.enabled,"ntfy":task.deliver_ntfy,"voice_device":task.deliver_voice_device,"conversation":task.deliver_conversation})
}

fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect::<String>().split(' ').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

fn delivery(task: &ScheduledTask) -> String {
    let mut parts = Vec::new();
    if task.deliver_conversation { parts.push("en la conversación".to_owned()); }
    if let Some(device) = &task.deliver_voice_device { parts.push(format!("por voz en {}", clean(device))); }
    if task.deliver_ntfy { parts.push("por notificación".to_owned()); }
    if parts.is_empty() { return "no avisará".into(); }
    if task.deliver_voice_device.is_none() { parts.push("sin voz".into()); }
    parts.join(", ")
}

fn next_text(schedule: &Schedule, now: i64) -> Option<String> {
    let date = schedule.next_after(DateTime::from_timestamp(now, 0)?)?.with_timezone(&chrono_tz::Europe::Madrid);
    let days = ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"];
    let months = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];
    Some(format!("{} {} de {}, {:02}:{:02}", days[date.weekday().num_days_from_monday() as usize], date.day(), months[date.month0() as usize], date.hour(), date.minute()))
}

fn pending_change(store: &Store, v: &Value, action: &str, now: i64) -> Result<Value, Error> {
    let (mut task, baseline) = if action == "create" {
        (ScheduledTask { id: String::new(), name: required(v,"name")?.into(), instruction: required(v,"instruction")?.into(), cron: required(v,"cron")?.into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, deliver_conversation:false, created_at:now, updated_at:now, last_run_at:None, next_run_at:None }, Value::Null)
    } else {
        let task = store.get_scheduled_task(required(v,"task_id")?)?;
        let baseline = configuration(&task);
        (task, baseline)
    };
    let before = task.clone();
    if matches!(action, "create" | "update") { apply(&mut task, v)?; }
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
        lines.push(format!("Avisará: {}", delivery(&task)));
        if !task.enabled { lines.push("Estado: desactivada".into()); }
        lines.push(format!("Qué hará: {}", clean(&task.instruction)));
    } else if action == "update" {
        lines.push(format!("Tarea: {}", clean(&before.name)));
        if before.name != task.name { lines.push(format!("Nombre: antes {}, ahora {}", clean(&before.name), clean(&task.name))); }
        if before.cron != task.cron { lines.push(format!("Cuándo: antes {}, ahora {}", Schedule::new(&before.cron).map_err(invalid)?.approval_description(), Schedule::new(&task.cron).map_err(invalid)?.approval_description())); }
        if delivery(&before) != delivery(&task) { lines.push(format!("Avisará: antes {}, ahora {}", delivery(&before), delivery(&task))); }
        if !task.enabled { lines.push("Estado: desactivada".into()); }
        if before.instruction != task.instruction { lines.push(format!("Qué hará: antes {}, ahora {}", clean(&before.instruction), clean(&task.instruction))); }
    } else {
        lines.push(format!("Tarea: {}", clean(&task.name)));
        lines.push(match action { "delete" => "Se borrará la tarea.", "set_enabled" if task.enabled => "Se activará la tarea.", _ => "Se desactivará la tarea." }.into());
    }
    let mut detail = lines.join("\n");
    const MARKER: &str = " (recortado)";
    if detail.len() > nova_proto::MAX_ATTENTION_DETAIL_BYTES {
        let mut end = nova_proto::MAX_ATTENTION_DETAIL_BYTES - MARKER.len();
        while !detail.is_char_boundary(end) { end -= 1; }
        detail.truncate(end);
        detail.push_str(MARKER);
    }
    let item = crate::storage::Attention { id:0, node:"core".into(), session:marker.clone(), kind:"needs_you".into(), title, cwd:marker.clone(), detail:Some(detail), question_id:Some(marker), options:Some(vec!["Permitir".into(),"Rechazar".into()]), since:now, created_at:now, updated_at:now, resolved_at:None, resolution:None };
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
                let mut task = ScheduledTask { id: bytes.iter().map(|b| format!("{b:02x}")).collect(), name: required(v,"name")?.into(), instruction: required(v,"instruction")?.into(), cron: required(v,"cron")?.into(), enabled:true, deliver_ntfy:false, deliver_voice_device:None, deliver_conversation:false, created_at:now, updated_at:now, last_run_at:None, next_run_at:None };
                apply(&mut task,v)?;
                if actor.starts_with("control:") { if let Some(enabled) = v.get("enabled") { task.enabled = enabled.as_bool().ok_or_else(|| invalid("enabled debe ser booleano"))?; } }
                task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None };
                store.create_scheduled_task(&task)?; audit(store,actor,action,&task.id,now)?;
                Ok(json!({"task":task_json(&task)?}))
            }
            "update" | "set_enabled" | "run_now" | "delete" => {
                let id = required(v,"task_id")?; let mut task = store.get_scheduled_task(id)?;
                if action == "delete" { store.delete_scheduled_task(id)?; audit(store,actor,action,id,now)?; return Ok(json!({"deleted":true})); }
                if action == "update" {
                    let old_cron = task.cron.clone(); let old_enabled = task.enabled; apply(&mut task,v)?;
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
