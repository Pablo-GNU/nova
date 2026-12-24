use std::{fmt, net::{Ipv4Addr, Ipv6Addr}, path::Path};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use crate::storage::{Error, NewAuditEntry, Store};
use super::secrets::Secrets;

pub fn valid_name(name: &str) -> bool {
    let mut b=name.bytes();
    name.len() <= 64 && matches!(b.next(),Some(b'A'..=b'Z')) && b.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Part<'a> { Text(&'a str), Reference(&'a str) }

pub(crate) fn parse_references(mut text: &str) -> Result<Vec<Part<'_>>, String> {
    let mut parts = Vec::new();
    while let Some(start) = text.find("${") {
        if start != 0 { parts.push(Part::Text(&text[..start])); }
        let reference = &text[start + 2..];
        let end = reference.find('}').ok_or("No se permiten expansiones (${…} o !comando)")?;
        let name = reference[..end].strip_prefix("secret:").ok_or("No se permiten expansiones (${…} o !comando)")?;
        if !valid_name(name) { return Err("No se permiten expansiones (${…} o !comando)".into()); }
        parts.push(Part::Reference(name));
        text = &reference[end + 1..];
    }
    if !text.is_empty() { parts.push(Part::Text(text)); }
    Ok(parts)
}

#[cfg(test)]
mod reference_parser_tests {
    use super::{parse_references, Part};

    #[test]
    fn parses_only_exact_secret_references() {
        assert_eq!(parse_references("").unwrap(), vec![]);
        assert_eq!(parse_references("plain").unwrap(), vec![Part::Text("plain")]);
        assert_eq!(parse_references("a${secret:X}-${secret:Y}z").unwrap(), vec![Part::Text("a"), Part::Reference("X"), Part::Text("-"), Part::Reference("Y"), Part::Text("z")]);
        for invalid in ["${", "${secret:X", "${X}", "${secret:}", "${secret:lower}", "${secret:X-Y}", "${secret:${secret:X}}"] {
            assert!(parse_references(invalid).is_err(), "{invalid}");
        }
        assert!(parse_references(&format!("${{secret:A{}}}", "_".repeat(64))).is_err());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Destination(String);
impl fmt::Display for Destination { fn fmt(&self, f:&mut fmt::Formatter<'_>)->fmt::Result { self.0.fmt(f) } }
impl Serialize for Destination { fn serialize<S:Serializer>(&self,s:S)->Result<S::Ok,S::Error> { s.serialize_str(&self.0) } }
impl<'de> Deserialize<'de> for Destination { fn deserialize<D:Deserializer<'de>>(d:D)->Result<Self,D::Error> { Self::parse(&String::deserialize(d)?).map_err(serde::de::Error::custom) } }
impl Destination {
    pub fn parse(input:&str)->Result<Self,String> { Self::parse_inner(input,false) }
    pub fn of_url(input:&str)->Result<Self,String> { Self::parse_inner(input,true) }
    fn parse_inner(input:&str, full:bool)->Result<Self,String> {
        let invalid=|| "Destino inválido".to_string();
        if input.chars().any(|c|c.is_whitespace() || c.is_control() || c=='\\') { return Err(invalid()); }
        let (scheme,rest)=input.split_once("://").ok_or_else(invalid)?;
        let scheme=scheme.to_ascii_lowercase();
        if scheme != "https" && scheme != "http" { return Err(invalid()); }
        let end=rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority=&rest[..end]; let suffix=&rest[end..];
        if (!full && !suffix.is_empty() && suffix != "/") || authority.contains('@') { return Err(invalid()); }
        let (host,port,loopback)=if let Some(rest)=authority.strip_prefix('[') {
            let (h,tail)=rest.split_once(']').ok_or_else(invalid)?;
            let ip=h.parse::<Ipv6Addr>().map_err(|_|invalid())?;
            let p=if tail.is_empty() {None} else {Some(tail.strip_prefix(':').ok_or_else(invalid)?)};
            (format!("[{ip}]"),p,ip.is_loopback())
        } else {
            let (h,p)=authority.split_once(':').map_or((authority,None),|(h,p)|(h,Some(p)));
            if h.is_empty() || h.ends_with('.') || !h.is_ascii() || h.split('.').any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-') || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c==b'-')) { return Err(invalid()); }
            let h=h.to_ascii_lowercase(); let last=h.rsplit('.').next().unwrap_or("");
            let numeric=last.bytes().all(|c| c.is_ascii_digit()) || last.starts_with("0x");
            let ip=if numeric { Some(h.parse::<Ipv4Addr>().map_err(|_|invalid())?) } else {None};
            let local=h=="localhost" || ip.is_some_and(|ip|ip.octets()[0]==127);
            (h,p,local)
        };
        let port=match port { None=>if scheme=="https" {443} else {80}, Some(p)=> { if p.is_empty() || !p.bytes().all(|b|b.is_ascii_digit()) { return Err(invalid()); } let n=p.parse::<u16>().map_err(|_|invalid())?; if n==0 {return Err(invalid());} n } };
        if scheme=="http" && !loopback { return Err(invalid()); }
        Ok(Self(format!("{scheme}://{host}:{port}")))
    }
}

pub(crate) fn safe_reference_error(error:&str)->String {
    if matches!(error,
        "Falta la clave de cifrado; las contraseñas guardadas no se pueden leer" |
        "No se pueden verificar los permisos de la clave" |
        "La clave tiene permisos inseguros o no es un archivo normal" |
        "La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas" |
        "Secreto inválido" | "No se pudo descifrar el secreto" | "Referencias guardadas inválidas") {
        return error.to_owned();
    }
    if let Some(name)=error.strip_prefix("Valor no válido para la cabecera ") {
        if hyper::header::HeaderName::from_bytes(name.as_bytes()).is_ok() { return error.to_owned(); }
    }
    if let Some(rest)=error.strip_prefix("El secreto ") {
        if let Some(name)=rest.strip_suffix(" no existe") {
            if valid_name(name) { return error.to_owned(); }
        }
        if let Some((name,destination))=rest.split_once(" no está aprobado para ") {
            if valid_name(name) && Destination::parse(destination).is_ok_and(|value|value.to_string()==destination) { return error.to_owned(); }
        }
    }
    "Error al resolver el servidor MCP".into()
}

#[cfg(test)]
mod safe_reference_error_tests {
    use super::safe_reference_error;
    #[test]
    fn preserves_only_safe_diagnostics() {
        for error in ["Falta la clave de cifrado; las contraseñas guardadas no se pueden leer", "La clave tiene permisos inseguros o no es un archivo normal", "La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas", "Secreto inválido", "No se pudo descifrar el secreto", "Referencias guardadas inválidas", "Valor no válido para la cabecera Authorization", "El secreto TOKEN no existe", "El secreto TOKEN no está aprobado para https://example.com:443"] {
            assert_eq!(safe_reference_error(error),error);
        }
        for error in ["Error abriendo clave: private", "Valor no válido para la cabecera bad name", "Valor no válido para la cabecera ", "Secreto inválido private", "El secreto TOKEN no existe private"] { assert_eq!(safe_reference_error(error),"Error al resolver el servidor MCP"); }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SecretInfo { pub id:String, pub name:String, pub destinations:Vec<Destination>, pub created_at:i64, pub updated_at:i64, pub last_used_at:Option<i64> }
pub struct SecretValue(String);
impl SecretValue { pub fn expose(&self)->&str { &self.0 } }
impl fmt::Debug for SecretValue { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("SecretValue([REDACTED])") } }

pub struct SecretStore<'a> { store:&'a Store, dir:&'a Path }
impl<'a> SecretStore<'a> {
    pub fn new(store:&'a Store,dir:&'a Path)->Self { Self {store,dir} }
    fn raw(&self,name:&str)->Result<(SecretInfo,String),String> {
        check_name(name)?;
        let row=self.store.conn.query_row("SELECT id,name,sealed,destinations_json,created_at,updated_at,last_used_at FROM secrets WHERE name=?1",[name],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,Option<i64>>(6)?))).optional().map_err(|_|"Error leyendo secretos")?.ok_or("Secreto no encontrado")?;
        let destinations=serde_json::from_str(&row.3).map_err(|_|"Destinos guardados inválidos")?;
        Ok((SecretInfo{id:row.0,name:row.1,destinations,created_at:row.4,updated_at:row.5,last_used_at:row.6},row.2))
    }
    pub fn get(&self,name:&str)->Result<SecretInfo,String> { Ok(self.raw(name)?.0) }
    pub fn list(&self)->Result<Vec<SecretInfo>,String> {
        let mut stmt=self.store.conn.prepare("SELECT name FROM secrets ORDER BY name").map_err(|_|"Error leyendo secretos")?;
        let names=stmt.query_map([],|r|r.get::<_,String>(0)).map_err(|_|"Error leyendo secretos")?.collect::<rusqlite::Result<Vec<_>>>().map_err(|_|"Error leyendo secretos")?;
        names.iter().map(|n|self.get(n)).collect()
    }
    pub fn open(&self,name:&str)->Result<(SecretInfo,SecretValue),String> {
        let (info,sealed)=self.raw(name)?;
        let bytes=Secrets::load_for_vault(self.dir,self.store)?.open(&sealed,&aad(&info.id))?;
        Ok((info,SecretValue(String::from_utf8(bytes).map_err(|_|"Secreto inválido")?)))
    }
    pub fn create(&self,name:&str,value:&str,destinations:Vec<Destination>,actor:&str,now:i64)->Result<SecretInfo,String> {
        check_name(name)?; check_value(value)?; let destinations=normalize(destinations)?;
        self.tx(|| {
            if self.raw(name).is_ok() {return Err("Ya existe un secreto con ese nombre".into());}
            let mut random=[0u8;16]; getrandom::fill(&mut random).map_err(|_|"Error generando identificador")?;
            let id=random.iter().map(|b|format!("{b:02x}")).collect::<String>();
            let sealed=Secrets::load_for_vault(self.dir,self.store)?.seal(value.as_bytes(),&aad(&id))?;
            let json=serde_json::to_string(&destinations).map_err(|_|"Destinos inválidos")?;
            self.store.conn.execute("INSERT INTO secrets(id,name,sealed,destinations_json,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![id,name,sealed,json,now]).map_err(|_|"Error guardando secreto")?;
            self.audit("secret.create",name,&destinations,None,actor,now)?; self.get(name)
        })
    }
    pub fn update(&self,name:&str,value:Option<&str>,destinations:Option<Vec<Destination>>,actor:&str,now:i64)->Result<SecretInfo,String> {
        check_name(name)?; if let Some(v)=value {check_value(v)?;} let destinations=destinations.map(normalize).transpose()?;
        self.tx(|| {
            let (info,old)=self.raw(name)?; let dest=destinations.unwrap_or(info.destinations);
            let sealed=if let Some(value)=value { Secrets::load_for_vault(self.dir,self.store)?.seal(value.as_bytes(),&aad(&info.id))? } else {old};
            let json=serde_json::to_string(&dest).map_err(|_|"Destinos inválidos")?;
            self.store.conn.execute("UPDATE secrets SET sealed=?2,destinations_json=?3,updated_at=?4 WHERE name=?1",params![name,sealed,json,now]).map_err(|_|"Error guardando secreto")?;
            self.audit("secret.update",name,&dest,Some(value.is_some()),actor,now)?; self.get(name)
        })
    }
    pub fn delete(&self,name:&str,actor:&str,now:i64)->Result<(),String> {
        check_name(name)?; self.tx(|| {
            let info=self.get(name)?;
            let users=super::mcp_store::McpStore::new(self.store,self.dir).secret_users(name)?;
            if !users.is_empty() { return Err(format!("El secreto {name} está en uso por: {}",users.join(", "))); }
            self.store.conn.execute("DELETE FROM secrets WHERE name=?1",[name]).map_err(|_|"Error eliminando secreto")?;
            self.audit("secret.delete",name,&info.destinations,None,actor,now)
        })
    }
    pub fn mark_used(&self,name:&str,now:i64)->Result<(),String> {
        check_name(name)?; self.store.guard_write().map_err(|e|e.to_string())?;
        let changed=self.store.conn.execute("UPDATE secrets SET last_used_at=?2 WHERE name=?1 AND (last_used_at IS NULL OR last_used_at > ?2 OR ?2 - last_used_at >= 60)",params![name,now]).map_err(|_|"Error actualizando uso")?;
        if changed==0 { self.get(name)?; } Ok(())
    }
    fn tx<T>(&self,f:impl FnOnce()->Result<T,String>)->Result<T,String> {
        self.store.guard_write().map_err(|e|e.to_string())?;
        self.store.transaction(|_|f().map_err(Error::InvalidState)).map_err(|e|match e {Error::InvalidState(s)=>s,_=>"Error en transacción de secretos".into()})
    }
    fn audit(&self,action:&str,name:&str,destinations:&[Destination],changed:Option<bool>,actor:&str,now:i64)->Result<(),String> {
        let mut data=serde_json::json!({"name":name,"destinations":destinations});
        if let Some(changed)=changed {data["value_changed"]=changed.into();}
        self.store.append_audit(&NewAuditEntry {ts:now,actor:actor.into(),action:action.into(),target_node:None,params_json:data.to_string(),outcome:"ok".into()}).map_err(|_|"Error registrando auditoría".to_string())?; Ok(())
    }
}
fn aad(id:&str)->Vec<u8> { format!("nova-vault-v1|{}:{id}",id.len()).into_bytes() }
fn check_name(name:&str)->Result<(),String> { if valid_name(name) {Ok(())} else {Err("Nombre de secreto inválido".into())} }
fn check_value(value:&str)->Result<(),String> { if value.is_empty() || value.len()>16384 || value.bytes().any(|c|matches!(c,0|b'\r'|b'\n')) {Err("Valor de secreto inválido".into())} else {Ok(())} }
fn normalize(mut destinations:Vec<Destination>)->Result<Vec<Destination>,String> { destinations.sort(); destinations.dedup(); if destinations.len()>16 {Err("Demasiados destinos".into())} else {Ok(destinations)} }
