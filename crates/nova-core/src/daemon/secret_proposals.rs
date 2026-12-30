//! Durable proposals for granting a named secret to a remote destination.
use crate::{
    services::{
        mcp_store::{self, McpInput, McpStore},
        secret_store::{parse_references, Destination, Part, SecretStore},
    },
    storage::{Attention, Error, NewAuditEntry, Store},
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const PREFIX: &str = "nova.secret.confirm:";
const TTL: i64 = 86400;
fn invalid(s: impl Into<String>) -> Error {
    Error::InvalidState(s.into())
}
pub fn is_proposal(s: &str) -> bool {
    s.starts_with(PREFIX)
}
#[derive(Serialize, Deserialize)]
struct Baseline {
    name: String,
    id: String,
    destinations: Vec<Destination>,
}
#[derive(Serialize, Deserialize)]
struct Payload {
    kind: String,
    name: Option<String>,
    server_id: Option<String>,
    url: Option<String>,
    headers: BTreeMap<String, String>,
    destination: Destination,
    purpose: String,
    secrets: Vec<Baseline>,
}
pub(crate) fn safe_text(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || (c.is_whitespace() && c != ' ') || matches!(c, '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{1bca0}'..='\u{1bca3}' | '\u{e0000}'..='\u{e0fff}'))
}
pub(crate) fn printable(s: &str) -> bool {
    !s.starts_with(' ') && !s.ends_with(' ') && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
}
fn lookup(
    vault: &SecretStore<'_>,
    name: &str,
) -> Result<Option<crate::services::secret_store::SecretInfo>, Error> {
    match vault.get(name) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e == "Secreto no encontrado" => Ok(None),
        Err(e) => Err(invalid(e)),
    }
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Falta {key}")))
}
fn random_id() -> Result<String, Error> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|_| invalid("No se pudo generar identificador"))?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}
fn server_input(p: &Payload, now: i64) -> McpInput {
    McpInput {
        id: p.server_id.clone().unwrap_or_default(),
        name: p.name.clone().unwrap_or_default(),
        kind: "remote".into(),
        description: String::new(),
        enabled: true,
        command: None,
        args: vec![],
        url: p.url.clone(),
        env: BTreeMap::new(),
        headers: p
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Some(v.clone())))
            .collect(),
        network: true,
        binds: vec![],
        created_at: now,
        updated_at: now,
    }
}
fn name_free(store: &Store, dir: &Path, name: &str) -> Result<bool, Error> {
    Ok(!McpStore::new(store, dir)
        .list()
        .map_err(invalid)?
        .iter()
        .any(|s| {
            s.name.to_ascii_lowercase().replace('_', "-")
                == name.to_ascii_lowercase().replace('_', "-")
        }))
}
fn audit(store: &Store, actor: &str, action: &str, id: i64, now: i64) -> Result<(), Error> {
    store.append_audit(&NewAuditEntry {
        ts: now,
        actor: actor.into(),
        action: action.into(),
        target_node: None,
        params_json: json!({"attention_id":id}).to_string(),
        outcome: "ok".into(),
    })?;
    Ok(())
}

pub fn propose(store: &Store, dir: &Path, v: &Value, now: i64) -> Result<Value, Error> {
    store.transaction(|store| {
        let kind=required(v,"kind")?;
        let fields=match kind { "mcp"=>["id","op","actor","kind","name","url","headers","purpose"].as_slice(), "destination"=>["id","op","actor","kind","secret","destination","purpose"].as_slice(), _=>return Err(invalid("Tipo de propuesta inválido")) };
        if v.as_object().is_none_or(|o|o.keys().any(|k|!fields.contains(&k.as_str()))) { return Err(invalid("Campo de propuesta no permitido")); }
        let raw_purpose=required(v,"purpose")?;
        let purpose=raw_purpose.trim();
        if purpose.is_empty() || purpose.chars().count()>200 || !safe_text(raw_purpose) || purpose.contains(['«','»']) { return Err(invalid("Motivo inválido")); }
        let vault=SecretStore::new(store,dir);
        let (name, server_id, url, headers, destination, names) = if kind=="mcp" {
            let raw_name=required(v,"name")?;
            let name=raw_name.trim();
            if name.is_empty() || name.chars().count()>60 || !safe_text(raw_name) || !name_free(store,dir,name)? { return Err(invalid("Nombre de servidor inválido o ya utilizado")); }
            let raw=required(v,"url")?;
            if raw.len()>500 || !printable(raw) || !mcp_store::valid_remote_url(raw) { return Err(invalid("URL remota inválida")); }
            let dest=Destination::of_url(raw).map_err(invalid)?;
            let rest=raw.split_once("://").map(|(_,rest)|rest).ok_or_else(||invalid("URL remota inválida"))?;
            let suffix=rest.find(['/', '?', '#']).map(|i|&rest[i..]).unwrap_or("/");
            let origin=dest.to_string();
            let origin=if origin.starts_with("https://") { origin.strip_suffix(":443").unwrap_or(&origin) } else { origin.strip_suffix(":80").unwrap_or(&origin) };
            let canonical=format!("{origin}{suffix}");
            if canonical.len()>500 { return Err(invalid("URL remota inválida")); }
            let obj=v.get("headers").and_then(Value::as_object).ok_or_else(||invalid("Cabeceras inválidas"))?;
            if obj.len()>8 { return Err(invalid("Demasiadas cabeceras")); }
            let mut headers=BTreeMap::new(); let mut names=BTreeSet::new();
            for (key,value) in obj { let value=value.as_str().ok_or_else(||invalid("Cabecera inválida"))?; if !printable(value) || hyper::header::HeaderName::from_bytes(key.as_bytes()).is_err() { return Err(invalid("Cabecera inválida")); } if value.len()>200 { return Err(invalid("Cabecera demasiado larga")); } let refs:Vec<_>=parse_references(value).map_err(invalid)?.into_iter().filter_map(|p|if let Part::Reference(n)=p {Some(n.to_owned())} else {None}).collect(); if refs.is_empty() {return Err(invalid("Cada cabecera debe referir un secreto"));} names.extend(refs); headers.insert(key.clone(),value.to_owned()); }
            (Some(name.to_owned()),Some(random_id()?),Some(canonical),headers,dest,names)
        } else {
            let name=required(v,"secret")?; let dest=Destination::parse(required(v,"destination")?).map_err(invalid)?;
            (None,None,None,BTreeMap::new(),dest,BTreeSet::from([name.to_owned()]))
        };
        let mut secrets=Vec::new();
        for name in names { let info=lookup(&vault,&name)?.ok_or_else(||invalid(format!("El secreto {name} no existe")))?; if kind=="destination" && info.destinations.contains(&destination) {return Err(invalid("El destino ya está aprobado"));} if !info.destinations.contains(&destination) && info.destinations.len()>=16 {return Err(invalid("Demasiados destinos"));} secrets.push(Baseline{name,id:info.id,destinations:info.destinations}); }
        let payload=Payload{kind:kind.into(),name,server_id,url,headers,destination,purpose:purpose.into(),secrets};
        if kind=="mcp" {mcp_store::validate(&server_input(&payload,now),dir).map_err(invalid)?;}
        let open:i64=store.conn.query_row("SELECT count(*) FROM pending_secret_proposals p JOIN attention a ON a.id=p.attention_id WHERE a.resolved_at IS NULL AND p.expires_at>?1",[now],|r|r.get(0))?;
        if open>=3 {return Err(invalid("Hay demasiadas propuestas pendientes"));}
        let marker=format!("{PREFIX}{}",random_id()?);
        let title=if kind=="mcp" {format!("Nova solicita crear el servidor MCP «{}»",payload.name.as_deref().unwrap_or(""))} else {format!("Nova solicita aprobar un destino para {}",payload.secrets[0].name)};
        let mut lines=Vec::new();
        if let Some(name)=&payload.name {lines.push(format!("Servidor: {name}"));}
        if let Some(url)=&payload.url {lines.push(format!("URL: {url}"));}
        for (key,value) in &payload.headers {lines.push(format!("Cabecera {key}: {value}"));}
        for secret in &payload.secrets {if !secret.destinations.contains(&payload.destination) {lines.push(format!("Secreto {}: {}",secret.name,payload.destination));}}
        lines.push(format!("Motivo según Nova: «{}»",payload.purpose));
        let item=Attention{ question: None,id:0,node:"core".into(),session:marker.clone(),kind:"needs_you".into(),title,cwd:marker.clone(),detail:Some(lines.join("\n")),question_id:Some(marker),options:Some(vec!["Permitir".into(),"Rechazar".into()]),since:now,created_at:now,updated_at:now,resolved_at:None,resolution:None};
        let (item,_)=store.upsert_attention(&item)?;
        store.conn.execute("INSERT INTO pending_secret_proposals(attention_id,payload_json,expires_at) VALUES(?1,?2,?3)",params![item.id,serde_json::to_string(&payload).map_err(|_|invalid("Propuesta inválida"))?,now.saturating_add(TTL)])?;
        audit(store,"mcp","secret.proposal_requested",item.id,now)?;
        Ok(json!({"message":"Pendiente de tu confirmación en la app","attention_id":item.id}))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Allowed,
    Rejected,
    Stale,
    Expired,
}
pub fn answer(
    store: &Store,
    dir: &Path,
    id: i64,
    value: &str,
    actor: &str,
    now: i64,
) -> Result<Outcome, Error> {
    if !actor.starts_with("control:") || actor.len() <= "control:".len() {
        return Err(invalid("Esta solicitud requiere confirmación humana"));
    }
    let accept = match value.trim().to_lowercase().as_str() {
        "permitir" => true,
        "rechazar" => false,
        _ => return Err(invalid("Responde Permitir o Rechazar")),
    };
    store.transaction(|store| {
        let item=store.get_attention(id)?;
        if item.resolved_at.is_some() || !is_proposal(&item.session) {return Err(invalid("Esta solicitud ya no está pendiente"));}
        let pending:Option<(String,i64)>=store.conn.query_row("SELECT payload_json,expires_at FROM pending_secret_proposals WHERE attention_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (data,expires)=pending.ok_or_else(||invalid("Esta solicitud ya no está pendiente"))?;
        let payload:Payload=serde_json::from_str(&data).map_err(|_|invalid("Propuesta guardada inválida"))?;
        let vault=SecretStore::new(store,dir);
        let stale=if accept && now<expires {
            let mut changed=false;
            for previous in &payload.secrets { match lookup(&vault,&previous.name)? { Some(current) if current.id==previous.id && current.destinations==previous.destinations=>{}, _=>changed=true } }
            if let Some(name)=&payload.name {changed |= !name_free(store,dir,name)?;}
            changed
        } else {false};
        let outcome=if now>=expires {Outcome::Expired} else if !accept {Outcome::Rejected} else if stale {Outcome::Stale} else {
            for secret in &payload.secrets { let mut dest=secret.destinations.clone(); if !dest.contains(&payload.destination) {dest.push(payload.destination.clone()); vault.update(&secret.name,None,Some(dest),actor,now).map_err(invalid)?;} }
            if payload.kind=="mcp" {McpStore::new(store,dir).create(&server_input(&payload,now)).map_err(invalid)?;}
            Outcome::Allowed
        };
        let resolution=match outcome {Outcome::Allowed=>"allowed",Outcome::Rejected=>"rejected",Outcome::Stale=>"stale",Outcome::Expired=>"expired"};
        store.resolve_attention(id,resolution,now)?;
        store.conn.execute("DELETE FROM pending_secret_proposals WHERE attention_id=?1",[id])?;
        audit(store,actor,&format!("secret.proposal_{resolution}"),id,now)?;
        Ok(outcome)
    })
}

pub fn expire(store: &Store, now: i64) -> Result<Vec<i64>, Error> {
    store.transaction(|store| {
        let mut stmt=store.conn.prepare("SELECT p.attention_id FROM pending_secret_proposals p JOIN attention a ON a.id=p.attention_id WHERE p.expires_at<=?1 OR a.resolved_at IS NOT NULL")?;
        let ids=stmt.query_map([now],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?; drop(stmt);
        let mut expired=Vec::new();
        for id in ids { let item=store.get_attention(id)?; store.conn.execute("DELETE FROM pending_secret_proposals WHERE attention_id=?1",[id])?; if item.resolved_at.is_none() {store.resolve_attention(id,"expired",now)?; audit(store,"core","secret.proposal_expired",id,now)?; expired.push(id);} }
        Ok(expired)
    })
}
