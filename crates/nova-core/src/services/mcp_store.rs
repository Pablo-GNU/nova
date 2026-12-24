use std::{collections::BTreeMap, path::{Path, PathBuf, Component}};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use crate::storage::{Error, Store};
use super::secrets::Secrets;
use super::secret_store::{parse_references, valid_name, Destination, Part, SecretInfo, SecretStore};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bind { pub path: String, pub writable: bool }
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretView { pub name: String, pub has_value: bool, #[serde(default, skip_serializing_if = "Vec::is_empty")] pub refs: Vec<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpServer {
    pub id:String, pub name:String, pub kind:String, pub description:String, pub enabled:bool,
    pub command:Option<String>, pub args:Vec<String>, pub url:Option<String>,
    pub env:Vec<SecretView>, pub headers:Vec<SecretView>, pub network:bool, pub binds:Vec<Bind>,
    pub created_at:i64, pub updated_at:i64,
}
impl McpServer {
    pub fn validate_binds_for_launch(&self, state_dir: &Path) -> Result<(), String> {
        validate_binds(&self.binds, state_dir)
    }
}
#[derive(Clone, Deserialize)]
pub struct McpInput {
    pub id:String, pub name:String, pub kind:String, pub description:String, pub enabled:bool,
    pub command:Option<String>, pub args:Vec<String>, pub url:Option<String>,
    pub env:BTreeMap<String, Option<String>>, pub headers:BTreeMap<String, Option<String>>,
    pub network:bool, pub binds:Vec<Bind>, pub created_at:i64, pub updated_at:i64,
}
pub struct ResolvedMcp { pub server:McpServer, pub env:BTreeMap<String,String>, pub headers:BTreeMap<String,String>, pub secret_values:Vec<String>, pub used_secrets:Vec<String> }
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Sealed { sealed:String, #[serde(default, skip_serializing_if = "Vec::is_empty")] refs:Vec<String> }
type SealedMap = BTreeMap<String, Sealed>;
pub struct McpStore<'a> { store:&'a Store, dir:&'a Path }
impl<'a> McpStore<'a> {
    pub fn new(store:&'a Store, dir:&'a Path) -> Self { Self { store, dir } }
    fn raw(&self, id:&str) -> Result<(McpServer, SealedMap, SealedMap), String> {
        let values = self.store.conn.query_row("SELECT id,name,kind,description,enabled,command,args_json,url,env_json,headers_json,network,binds_json,created_at,updated_at FROM mcp_servers WHERE id=?1", [id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,bool>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,String>(6)?,r.get::<_,Option<String>>(7)?,r.get::<_,String>(8)?,r.get::<_,String>(9)?,r.get::<_,bool>(10)?,r.get::<_,String>(11)?,r.get::<_,i64>(12)?,r.get::<_,i64>(13)?))).optional().map_err(|e| e.to_string())?.ok_or("Servidor MCP no encontrado")?;
        let env:SealedMap=serde_json::from_str(&values.8).map_err(|e| e.to_string())?;
        let headers:SealedMap=serde_json::from_str(&values.9).map_err(|e| e.to_string())?;
        let view=|m:&SealedMap| m.iter().map(|(name,value)| SecretView { name:name.clone(), has_value:true, refs:value.refs.clone() }).collect();
        let server=McpServer { id:values.0,name:values.1,kind:values.2,description:values.3,enabled:values.4,command:values.5,args:serde_json::from_str(&values.6).map_err(|e| e.to_string())?,url:values.7,env:view(&env),headers:view(&headers),network:values.10,binds:serde_json::from_str(&values.11).map_err(|e| e.to_string())?,created_at:values.12,updated_at:values.13 };
        Ok((server,env,headers))
    }
    pub fn get(&self,id:&str)->Result<McpServer,String> { Ok(self.raw(id)?.0) }
    pub fn validate_sandbox(&self, server: &McpServer) -> Result<(), String> {
        if server.id.is_empty() || !server.id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') { return Err("ID de servidor inválido".into()); }
        server.validate_binds_for_launch(self.dir)
    }
    pub fn list(&self)->Result<Vec<McpServer>,String> {
        let mut stmt=self.store.conn.prepare("SELECT id FROM mcp_servers ORDER BY id").map_err(|e| e.to_string())?;
        let ids=stmt.query_map([],|r| r.get::<_,String>(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
        ids.iter().map(|id|self.get(id)).collect()
    }
    pub fn secret_users(&self,name:&str)->Result<Vec<String>,String> {
        let mut stmt=self.store.conn.prepare("SELECT id FROM mcp_servers ORDER BY id").map_err(|_|"Error leyendo servidores MCP")?;
        let ids=stmt.query_map([],|r|r.get::<_,String>(0)).map_err(|_|"Error leyendo servidores MCP")?.collect::<rusqlite::Result<Vec<_>>>().map_err(|_|"Error leyendo servidores MCP")?;
        let mut users=Vec::new();
        for id in ids {
            let (server,env,headers)=self.raw(&id).map_err(|_|"Error leyendo servidores MCP")?;
            if env.values().chain(headers.values()).any(|entry|entry.refs.iter().any(|reference|reference==name)) { users.push(server.name); }
        }
        users.sort(); Ok(users)
    }
    pub fn create(&self,input:&McpInput)->Result<McpServer,String> { self.save(input,false) }
    pub fn update(&self,input:&McpInput)->Result<McpServer,String> { self.save(input,true) }
    fn save(&self,i:&McpInput,update:bool)->Result<McpServer,String> {
        validate(i,self.dir)?;
        self.store.guard_write().map_err(|e| e.to_string())?;
        self.store.transaction(|_| self.save_validated(i,update).map_err(Error::InvalidState)).map_err(|e| match e { Error::InvalidState(s)=>s, _=>"Error en transacción MCP".into() })
    }
    fn save_validated(&self,i:&McpInput,update:bool)->Result<McpServer,String> {
        let (old_env,old_headers)=if update { let (_,e,h)=self.raw(&i.id)?; (e,h) } else { (SealedMap::new(),SealedMap::new()) };
        let changes=i.env.values().chain(i.headers.values()).any(|v| matches!(v,Some(s) if !s.is_empty()));
        let secrets=if changes { Some(Secrets::load_for_store(self.dir,self.store)?) } else { None };
        let env=merge(&i.id,"env",&i.env,old_env,secrets.as_ref())?;
        let headers=merge(&i.id,"header",&i.headers,old_headers,secrets.as_ref())?;
        self.check_refs(&i.kind,i.url.as_deref(),&env,&headers,i.enabled)?;
        let args=serde_json::to_string(&i.args).map_err(|e| e.to_string())?;
        let env=serde_json::to_string(&env).map_err(|e| e.to_string())?;
        let headers=serde_json::to_string(&headers).map_err(|e| e.to_string())?;
        let binds=serde_json::to_string(&i.binds).map_err(|e| e.to_string())?;
        let sql=if update { "UPDATE mcp_servers SET name=?2,kind=?3,description=?4,enabled=?5,command=?6,args_json=?7,url=?8,env_json=?9,headers_json=?10,network=?11,binds_json=?12,updated_at=?14 WHERE id=?1 AND ?13 IS NOT NULL" } else { "INSERT INTO mcp_servers(id,name,kind,description,enabled,command,args_json,url,env_json,headers_json,network,binds_json,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)" };
        self.store.conn.execute(sql,params![i.id,i.name,i.kind,i.description,i.enabled,i.command,args,i.url,env,headers,i.network,binds,i.created_at,i.updated_at]).map_err(|e| { let msg=e.to_string(); if msg.contains("mcp_servers_normalized_name") || msg.contains("mcp_servers.name") { "Ya existe un servidor con ese nombre".into() } else { msg } })?;
        self.get(&i.id)
    }
    fn check_refs(&self,kind:&str,url:Option<&str>,env:&SealedMap,headers:&SealedMap,check_destination:bool)->Result<(),String> {
        let vault=SecretStore::new(self.store,self.dir);
        let names=env.values().chain(headers.values()).flat_map(|v|v.refs.iter());
        for name in names {
            if !valid_name(name) { return Err("Referencias guardadas inválidas".into()); }
            let info=vault.get(name).map_err(|e| if e == "Secreto no encontrado" { format!("El secreto {name} no existe") } else { e })?;
            if check_destination { check_approval(kind,url,name,&info)?; }
        }
        Ok(())
    }
    pub fn delete(&self,id:&str)->Result<(),String> { self.store.guard_write().map_err(|e|e.to_string())?; if self.store.conn.execute("DELETE FROM mcp_servers WHERE id=?1",[id]).map_err(|e|e.to_string())? == 0 { return Err("Servidor MCP no encontrado".into()); } Ok(()) }
    pub fn resolved(&self,id:&str)->Result<ResolvedMcp,String> {
        self.resolve_snapshot(id, self.raw(id)?, true)
    }
    fn resolve_snapshot(&self,id:&str,(server,mut env,mut headers):(McpServer,SealedMap,SealedMap),retry:bool)->Result<ResolvedMcp,String> {
        if env.is_empty() && headers.is_empty() { return Ok(ResolvedMcp { server,env:BTreeMap::new(),headers:BTreeMap::new(),secret_values:Vec::new(),used_secrets:Vec::new() }); }
        self.check_refs(&server.kind,server.url.as_deref(),&env,&headers,true)?;
        let vault=SecretStore::new(self.store,self.dir);
        let mut opened:BTreeMap<String,String>=BTreeMap::new();
        let secrets=Secrets::load_for_store(self.dir,self.store)?;
        let original_env=serde_json::to_string(&env).map_err(|e|e.to_string())?;
        let original_headers=serde_json::to_string(&headers).map_err(|e|e.to_string())?;
        let mut migrated=false;
        let mut open=|field:&str, map:&mut SealedMap| -> Result<BTreeMap<String,String>,String> {
            map.iter_mut().map(|(key,value)| {
                let aad=secret_aad(id,field,key);
                let bytes=match secrets.open(&value.sealed,aad.as_bytes()) {
                    Ok(bytes)=>bytes,
                    Err(_) => {
                        let bytes=secrets.open(&value.sealed,format!("{id}:{field}:{key}").as_bytes())?;
                        if let Ok(sealed)=secrets.seal(&bytes,aad.as_bytes()) { value.sealed=sealed; migrated=true; } bytes
                    }
                };
                let text=String::from_utf8(bytes).map_err(|_|"Secreto inválido")?;
                if value.refs.is_empty() { return Ok((key.clone(),text)); }
                let parts=parse_references(&text).map_err(|_|"Referencias guardadas inválidas")?;
                if reference_names(&text).map_err(|_|"Referencias guardadas inválidas")? != value.refs { return Err("Referencias guardadas inválidas".into()); }
                let mut expanded=String::new();
                for part in parts {
                    match part {
                        Part::Text(text)=>expanded.push_str(text),
                        Part::Reference(name)=> {
                            if !opened.contains_key(name) {
                                let (info,secret)=vault.open(name)?;
                                check_approval(&server.kind,server.url.as_deref(),name,&info)?;
                                opened.insert(name.to_string(),secret.expose().to_string());
                            }
                            expanded.push_str(&opened[name]);
                        }
                    }
                }
                if field == "header" && hyper::header::HeaderValue::from_str(&expanded).is_err() { return Err(format!("Valor no válido para la cabecera {key}")); }
                Ok((key.clone(),expanded))
            }).collect()
        };
        let resolved_env=open("env",&mut env)?; let resolved_headers=open("header",&mut headers)?;
        let (used_secrets,secret_values):(Vec<_>,Vec<_>)=opened.into_iter().unzip();
        if migrated && self.store.guard_write().is_ok() {
            let current:Option<(String,String)>=self.store.conn.query_row("SELECT env_json,headers_json FROM mcp_servers WHERE id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|"Error leyendo servidores MCP")?;
            let (old_env,old_headers)=current.ok_or("Servidor MCP no encontrado")?;
            let current_env:SealedMap=serde_json::from_str(&old_env).map_err(|_|"Error leyendo servidores MCP")?;
            let current_headers:SealedMap=serde_json::from_str(&old_headers).map_err(|_|"Error leyendo servidores MCP")?;
            if serde_json::to_string(&current_env).map_err(|_|"Error leyendo servidores MCP")? != original_env || serde_json::to_string(&current_headers).map_err(|_|"Error leyendo servidores MCP")? != original_headers {
                if retry { return self.resolve_snapshot(id,self.raw(id)?,false); }
                return Err("El servidor MCP cambió durante la resolución".into());
            }
            if let (Ok(new_env),Ok(new_headers))=(serde_json::to_string(&env),serde_json::to_string(&headers)) {
                let changed=match self.store.conn.execute("UPDATE mcp_servers SET env_json=?1,headers_json=?2 WHERE id=?3 AND env_json=?4 AND headers_json=?5",params![new_env,new_headers,id,old_env,old_headers]) {
                    Ok(changed)=>changed,
                    Err(rusqlite::Error::SqliteFailure(error,_)) if error.code == rusqlite::ErrorCode::ReadOnly => return Ok(ResolvedMcp { server, env:resolved_env,headers:resolved_headers,secret_values,used_secrets }),
                    Err(error)=>return Err(error.to_string()),
                };
                if changed == 0 {
                    if retry { return self.resolve_snapshot(id, self.raw(id)?, false); }
                    return Err("El servidor MCP cambió durante la resolución".into());
                }
            }
        }
        Ok(ResolvedMcp { server, env:resolved_env,headers:resolved_headers,secret_values,used_secrets })
    }
}
#[cfg(test)]
mod migration_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};

    #[test]
    fn stale_migration_snapshot_resolves_current_values_or_not_found() {
        let dir=tempfile::tempdir().unwrap();
        let db=Store::open_in_memory().unwrap();
        let store=McpStore::new(&db,dir.path());
        let mut input=McpInput { id:"one".into(),name:"one".into(),kind:"local".into(),description:String::new(),enabled:true,command:Some("tool".into()),args:vec![],url:None,env:BTreeMap::from([("TOKEN".into(),Some("old".into()))]),headers:BTreeMap::new(),network:true,binds:vec![],created_at:1,updated_at:1 };
        store.create(&input).unwrap();
        let key=std::fs::read(dir.path().join("secrets.key")).unwrap();
        let cipher=ChaCha20Poly1305::new_from_slice(&key).unwrap();
        let nonce=[0u8;12]; let mut sealed=nonce.to_vec();
        sealed.extend(cipher.encrypt(&Nonce::from(nonce),Payload { msg:b"old",aad:b"one:env:TOKEN" }).unwrap());
        let legacy=serde_json::json!({"TOKEN":{"sealed":STANDARD.encode(sealed)}}).to_string();
        db.conn.execute("UPDATE mcp_servers SET env_json=?1 WHERE id='one'",[&legacy]).unwrap();
        let stale=store.raw("one").unwrap();
        input.env.insert("TOKEN".into(),Some("new".into())); store.update(&input).unwrap();
        assert_eq!(store.resolve_snapshot("one",stale,true).unwrap().env["TOKEN"],"new");
        db.conn.execute("UPDATE mcp_servers SET env_json=?1 WHERE id='one'",[&legacy]).unwrap();
        let stale=store.raw("one").unwrap(); store.delete("one").unwrap();
        assert!(matches!(store.resolve_snapshot("one",stale,true),Err(e) if e == "Servidor MCP no encontrado"));
    }
}
fn check_approval(kind:&str,url:Option<&str>,name:&str,info:&SecretInfo)->Result<(),String> {
    if kind == "remote" {
        let destination=Destination::of_url(url.ok_or("Destino inválido")?)?;
        if !info.destinations.contains(&destination) { return Err(format!("El secreto {name} no está aprobado para {destination}")); }
    }
    Ok(())
}
fn secret_aad(id:&str,field:&str,key:&str)->String { format!("{}:{id}|{}:{field}|{}:{key}",id.len(),field.len(),key.len()) }
fn reference_names(value:&str)->Result<Vec<String>,String> {
    let mut names:Vec<_>=parse_references(value)?.into_iter().filter_map(|part| match part { Part::Reference(name)=>Some(name.to_string()), Part::Text(_)=>None }).collect();
    names.sort(); names.dedup(); Ok(names)
}
fn merge(id:&str,field:&str,inputs:&BTreeMap<String,Option<String>>,mut old:SealedMap,secrets:Option<&Secrets>)->Result<SealedMap,String> {
    for (name,value) in inputs { match value { None=>{}, Some(value) if value.is_empty()=>{old.remove(name);}, Some(value)=>{ let refs=reference_names(value)?; let aad=secret_aad(id,field,name); let sealed=secrets.ok_or("Falta la clave")?.seal(value.as_bytes(),aad.as_bytes())?; old.insert(name.clone(),Sealed { sealed, refs }); } } } Ok(old)
}
fn normalized_path(path:&Path)->Result<PathBuf,String> {
    let mut p=PathBuf::new();
    for c in path.components() { match c { Component::RootDir=>p.push("/"), Component::Normal(x)=>{p.push(x); if p.exists() { p=std::fs::canonicalize(&p).map_err(|_|"Ruta de carpeta inválida")?; }}, Component::ParentDir=>{p.pop();}, _=>{} } } Ok(p)
}
pub(crate) fn valid_remote_url(url:&str)->bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') { return false; }
    let (secure, rest)=if let Some(s)=url.strip_prefix("https://") {(true,s)} else if let Some(s)=url.strip_prefix("http://") {(false,s)} else {return false};
    let authority=rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') { return false; }
    let (host, port)=if let Some(rest)=authority.strip_prefix('[') {
        let Some((host,tail))=rest.split_once(']') else {return false};
        if host.parse::<std::net::Ipv6Addr>().is_err() {return false;}
        let port=if tail.is_empty() {None} else if let Some(port)=tail.strip_prefix(':') {Some(port)} else {return false};
        (host,port)
    } else {
        let (host,port)=authority.split_once(':').map_or((authority,None),|(h,p)|(h,Some(p)));
        if host.is_empty() || !host.bytes().all(|c|c.is_ascii_alphanumeric() || c==b'-' || c==b'.') {return false;}
        (host,port)
    };
    if let Some(port)=port { if port.is_empty() || !port.bytes().all(|c|c.is_ascii_digit()) || port.parse::<u16>().is_err() {return false;} }
    secure || host.eq_ignore_ascii_case("localhost")
}
pub(crate) fn validate(i:&McpInput,dir:&Path)->Result<(),String> {
    if i.id.is_empty() || i.id.len()>64 || !i.id.bytes().all(|c|c.is_ascii_alphanumeric() || c==b'-' || c==b'_') { return Err("Identificador inválido".into()); }
    if i.args.iter().map(String::as_str).chain(i.env.values().chain(i.headers.values()).filter_map(|x|x.as_deref())).chain(i.command.as_deref()).chain(i.url.as_deref()).any(|v|v.chars().any(char::is_control)) { return Err("No se permiten caracteres de control".into()); }
    for key in i.headers.keys() {
        let token=!key.is_empty() && key.bytes().all(|c|c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c));
        let reserved=["host","content-length","content-type","accept","connection","transfer-encoding","mcp-session-id"].iter().any(|name|key.eq_ignore_ascii_case(name));
        if !token || reserved { return Err(format!("Cabecera no permitida: {key}")); }
    }
    if i.name.is_empty() || i.name.len()>40 || !i.name.bytes().all(|c|c.is_ascii_alphanumeric() || c==b'-' || c==b'_') { return Err("Nombre inválido: usa letras, números, - o _".into()); }
    if ["nova","engram","nova-desktop"].contains(&i.name.to_ascii_lowercase().replace('_',"-").as_str()) { return Err("Ese nombre está reservado".into()); }
    match i.kind.as_str() {
        "local" => { let cmd=i.command.as_deref().unwrap_or(""); if cmd.is_empty() || cmd.chars().any(char::is_whitespace) || (!Path::new(cmd).is_absolute() && cmd.contains('/')) || i.url.is_some() { return Err("Comando local inválido".into()); } },
        "remote" => { if i.command.is_some() || !valid_remote_url(i.url.as_deref().unwrap_or("")) { return Err("URL remota inválida".into()); } },
        _=>return Err("Tipo de servidor inválido".into()),
    }
    for key in i.env.keys() { let mut b=key.bytes(); if !matches!(b.next(),Some(b'A'..=b'Z' | b'_')) || !b.all(|c|c.is_ascii_uppercase() || c.is_ascii_digit() || c==b'_') {return Err("Nombre de variable inválido".into());} }
    if i.args.iter().map(String::as_str).any(|v|v.contains("${") || v.starts_with('!')) || i.command.as_deref().into_iter().chain(i.url.as_deref()).any(|v|v.contains("${")) { return Err("No se permiten expansiones (${…} o !comando)".into()); }
    for value in i.env.values().chain(i.headers.values()).filter_map(|x|x.as_deref()) {
        if value.starts_with('!') { return Err("No se permiten expansiones (${…} o !comando)".into()); }
        parse_references(value)?;
    }
    validate_binds(&i.binds, dir)
}
fn validate_binds(binds: &[Bind], dir: &Path) -> Result<(), String> {
    let state=normalized_path(dir)?;
    for bind in binds {
        let path=Path::new(&bind.path);
        if !path.is_absolute() { return Err("Ruta de carpeta inválida".into()); }
        let path=normalized_path(path)?;
        if state.starts_with(&path) { return Err("Esa carpeta contiene el estado del core".into()); }
        if path.starts_with(&state) { return Err("Ruta de carpeta inválida".into()); }
    }
    Ok(())
}
