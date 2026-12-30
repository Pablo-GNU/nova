//! Durable human approval for creating or changing skills.
pub use crate::services::skills;
use crate::{daemon::secret_proposals::safe_text, storage::{Attention, Error, NewAuditEntry, Store}};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

const PREFIX: &str = "nova.skill.confirm:";
const TTL: i64 = 86400;
fn invalid(s: impl Into<String>) -> Error { Error::InvalidState(s.into()) }
pub fn is_proposal(s: &str) -> bool { s.starts_with(PREFIX) }
#[derive(Serialize, Deserialize)]
struct Payload { skill: skills::Skill, reason: String, baseline: Option<(skills::Skill, bool)> }
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> { v.get(key).and_then(Value::as_str).ok_or_else(|| invalid(format!("Falta {key}"))) }
fn baseline(dir: &Path, name: &str) -> Result<Option<(skills::Skill, bool)>, Error> { Ok(skills::get(dir,name).map_err(invalid)?.map(|i| (i.skill,i.enabled))) }
fn audit(store: &Store, actor: &str, action: &str, id: i64, now: i64) -> Result<(), Error> {
    store.append_audit(&NewAuditEntry { ts:now, actor:actor.into(), action:action.into(), target_node:None, params_json:json!({"attention_id":id}).to_string(), outcome:"ok".into() })?; Ok(())
}
fn marker() -> Result<String, Error> {
    let mut bytes=[0;16]; getrandom::fill(&mut bytes).map_err(|_| invalid("No se pudo generar identificador"))?;
    Ok(format!("{PREFIX}{}", bytes.iter().map(|b|format!("{b:02x}")).collect::<String>()))
}
fn describe(s: &skills::Skill) -> String { format!("Cuándo se usa: {}\n\nInstrucciones:\n{}",s.description,s.instructions) }

pub fn propose(store: &Store, dir: &Path, v: &Value, now: i64) -> Result<Value, Error> {
    store.transaction(|store| {
        let fields=["id","op","actor","name","description","instructions","reason"];
        if v.as_object().is_none_or(|o|o.keys().any(|k|!fields.contains(&k.as_str()))) { return Err(invalid("Campo de propuesta no permitido")); }
        let skill=skills::normalize(skills::Skill { name:required(v,"name")?.into(), description:required(v,"description")?.into(), instructions:required(v,"instructions")?.into() });
        skills::validate(&skill).map_err(invalid)?;
        let raw=required(v,"reason")?; let reason=raw.trim();
        if reason.is_empty() || reason.chars().count()>200 || !safe_text(raw) || reason.contains(['«','»']) { return Err(invalid("Motivo inválido")); }
        let all=skills::list(dir).map_err(invalid)?;
        if all.iter().any(|i| i.skill.name == skill.name && i.damaged) { return Err(invalid("Hay una skill dañada con ese nombre; bórrala antes en Ajustes")); }
        let previous=all.iter().find(|i|i.skill.name==skill.name).map(|i|(i.skill.clone(),i.enabled));
        if previous.as_ref().is_some_and(|(s,enabled)|*enabled && *s==skill) { return Err(invalid("Nova ya tiene esa skill igual")); }
        if previous.is_none() && all.len()>=50 { return Err(invalid("Hay demasiadas skills")); }
        let mut stmt=store.conn.prepare("SELECT p.payload_json FROM pending_skill_proposals p JOIN attention a ON a.id=p.attention_id WHERE a.resolved_at IS NULL AND p.expires_at>?1")?;
        let rows=stmt.query_map([now],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?; drop(stmt);
        for row in &rows { let p:Payload=serde_json::from_str(row).map_err(|_|invalid("Propuesta guardada inválida"))?; if p.skill.name==skill.name {return Err(invalid("Ya hay una propuesta pendiente para esa skill"));} }
        if rows.len()>=3 {return Err(invalid("Hay demasiadas propuestas pendientes"));}
        let title=if previous.is_some() {format!("Nova propone cambiar la skill «{}»",skill.name)} else {format!("Nova propone aprender «{}»",skill.name)};
        let detail=if let Some((old,enabled))=&previous {format!("Motivo según Nova: «{reason}»\n\nAntes{}\n{}\n\nDespués\n{}",if *enabled {""} else {" (desactivada)"},describe(old),describe(&skill))} else {format!("Motivo según Nova: «{reason}»\n\n{}",describe(&skill))};
        if detail.len()>nova_proto::MAX_ATTENTION_DETAIL_BYTES {return Err(invalid("La propuesta es demasiado grande"));}
        let payload=Payload {skill,reason:reason.into(),baseline:previous}; let marker=marker()?;
        let item=Attention {question:None,id:0,node:"core".into(),session:marker.clone(),kind:"needs_you".into(),title,cwd:marker.clone(),detail:Some(detail),question_id:Some(marker),options:Some(vec!["Permitir".into(),"Rechazar".into()]),since:now,created_at:now,updated_at:now,resolved_at:None,resolution:None};
        let (item,_)=store.upsert_attention(&item)?;
        store.conn.execute("INSERT INTO pending_skill_proposals(attention_id,payload_json,expires_at) VALUES(?1,?2,?3)",params![item.id,serde_json::to_string(&payload).map_err(|_|invalid("Propuesta inválida"))?,now.saturating_add(TTL)])?;
        audit(store,"mcp","skill.proposal_requested",item.id,now)?;
        Ok(json!({"message":"Pendiente de tu confirmación en la app","attention_id":item.id}))
    })
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome { Allowed, Rejected, Stale, Expired }
pub fn answer(store:&Store, dir:&Path, id:i64, value:&str, actor:&str, now:i64) -> Result<Outcome,Error> {
    if !actor.starts_with("control:") || actor.len()<=8 {return Err(invalid("Esta solicitud requiere confirmación humana"));}
    let accept=match value.trim().to_lowercase().as_str() {"permitir"=>true,"rechazar"=>false,_=>return Err(invalid("Responde Permitir o Rechazar"))};
    store.transaction(|store| {
        let item=store.get_attention(id)?; if item.resolved_at.is_some() || !is_proposal(&item.session) {return Err(invalid("Esta solicitud ya no está pendiente"));}
        let pending:Option<(String,i64)>=store.conn.query_row("SELECT payload_json,expires_at FROM pending_skill_proposals WHERE attention_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (data,expires)=pending.ok_or_else(||invalid("Esta solicitud ya no está pendiente"))?;
        let payload:Payload=serde_json::from_str(&data).map_err(|_|invalid("Propuesta guardada inválida"))?;
        let outcome=if now>=expires {Outcome::Expired} else if !accept {Outcome::Rejected} else { let current=baseline(dir,&payload.skill.name)?; if current != payload.baseline && current != Some((payload.skill.clone(),true)) {Outcome::Stale} else {Outcome::Allowed} };
        let resolution=match outcome {Outcome::Allowed=>"allowed",Outcome::Rejected=>"rejected",Outcome::Stale=>"stale",Outcome::Expired=>"expired"};
        store.resolve_attention(id,resolution,now)?; store.conn.execute("DELETE FROM pending_skill_proposals WHERE attention_id=?1",[id])?; audit(store,actor,&format!("skill.proposal_{resolution}"),id,now)?;
        if outcome==Outcome::Allowed {skills::install(dir,&payload.skill).map_err(invalid)?;}
        Ok(outcome)
    })
}
pub fn expire(store:&Store, now:i64) -> Result<Vec<i64>,Error> {
    store.transaction(|store| {
        let mut stmt=store.conn.prepare("SELECT p.attention_id FROM pending_skill_proposals p JOIN attention a ON a.id=p.attention_id WHERE p.expires_at<=?1 OR a.resolved_at IS NOT NULL")?;
        let ids=stmt.query_map([now],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?; drop(stmt);
        let mut expired=Vec::new(); for id in ids {let item=store.get_attention(id)?; store.conn.execute("DELETE FROM pending_skill_proposals WHERE attention_id=?1",[id])?; if item.resolved_at.is_none() {store.resolve_attention(id,"expired",now)?; audit(store,"core","skill.proposal_expired",id,now)?; expired.push(id);}} Ok(expired)
    })
}
