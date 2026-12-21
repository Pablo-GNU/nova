//! Shared JSON operations for scheduled tasks.
use crate::{services::schedule::Schedule, storage::{Error, NewAuditEntry, ScheduledTask, Store}};
use chrono::{DateTime, Utc};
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
fn audit(store: &Store, actor: &str, action: &str, id: &str, now: i64) -> Result<(), Error> {
    store.append_audit(&NewAuditEntry { ts: now, actor: actor.into(), action: format!("schedule.{action}"), target_node: None, params_json: json!({"task_id":id}).to_string(), outcome: "ok".into() })?;
    Ok(())
}
pub fn request(store: &Store, wake: &Notify, v: &Value, actor: &str, now: i64) -> Value {
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let action = v.get("action").and_then(Value::as_str).unwrap_or("");
    let result = store.transaction(|store| -> Result<Value, Error> {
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
                task.next_run_at = Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp());
                store.create_scheduled_task(&task)?; audit(store,actor,action,&task.id,now)?;
                Ok(json!({"task":task_json(&task)?}))
            }
            "update" | "set_enabled" | "run_now" | "delete" => {
                let id = required(v,"task_id")?; let mut task = store.get_scheduled_task(id)?;
                if action == "delete" { store.delete_scheduled_task(id)?; audit(store,actor,action,id,now)?; return Ok(json!({"deleted":true})); }
                if action == "update" {
                    let old_cron = task.cron.clone(); apply(&mut task,v)?;
                    if task.cron != old_cron { task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None }; }
                } else if action == "set_enabled" {
                    task.enabled = v.get("enabled").and_then(Value::as_bool).ok_or_else(|| invalid("enabled debe ser booleano"))?;
                    task.next_run_at = if task.enabled { Schedule::new(&task.cron).map_err(invalid)?.next_after(DateTime::from_timestamp(now,0).ok_or_else(|| invalid("Fecha inválida"))?).map(|d|d.timestamp()) } else { None };
                } else {
                    if !task.enabled { return Err(invalid("La tarea está desactivada")); }
                    if store.list_scheduled_runs(id, usize::MAX)?.iter().any(|r| r.status == "running") { return Err(invalid("La tarea ya se está ejecutando")); }
                    task.next_run_at = Some(now);
                }
                task.updated_at = now; store.update_scheduled_task(&task)?;
                if matches!(action,"update" | "run_now") { audit(store,actor,action,id,now)?; }
                Ok(json!({"task":task_json(&task)?}))
            }
            _ => Err(invalid("Acción de programación desconocida")),
        }
    });
    match result { Ok(mut data) => { if matches!(action,"create"|"update"|"set_enabled"|"run_now"|"delete") { wake.notify_one(); } data["id"] = id; data["ok"] = json!(true); data }, Err(e) => { let (code,message) = match e { Error::InvalidState(message) => ("invalid",message), Error::NotFound { .. } => ("not_found","Tarea no encontrada".into()), _ => ("internal","Error de almacenamiento".into()) }; json!({"id":id,"ok":false,"error":{"code":code,"message":message}}) } }
}
