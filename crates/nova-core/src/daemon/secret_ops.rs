//! Control-only secret management.
use std::path::Path;
use crate::{secret_store::{Destination, SecretInfo, SecretStore, valid_name}, storage::{McpStore, Store}};
use nova_proto::{ControlSecretResult, Message, ScheduleError, SecretEntry};

fn failure(code: &str, message: impl Into<String>) -> ControlSecretResult {
    ControlSecretResult { ok: false, secrets: None, secret: None, error: Some(ScheduleError { code:code.into(), message:message.into() }) }
}

fn entry(info: SecretInfo, mcp: &McpStore<'_>) -> Result<SecretEntry, String> {
    let used_by = mcp.secret_users(&info.name)?;
    Ok(SecretEntry { name:info.name, destinations:info.destinations.into_iter().map(|d| d.to_string()).collect(), created_at:info.created_at, updated_at:info.updated_at, last_used_at:info.last_used_at, used_by })
}

fn safe_error(error: &str) -> (&'static str, String) {
    if matches!(error, "Nombre de secreto inválido" | "Valor de secreto inválido" | "Destino inválido" | "Demasiados destinos" | "Ya existe un secreto con ese nombre" | "Secreto no encontrado" | "El valor es obligatorio al crear un secreto") {
        return ("invalid", error.into());
    }
    if let Some((name, users)) = error.strip_prefix("El secreto ").and_then(|s| s.split_once(" está en uso por: ")) {
        if valid_name(name) && !users.is_empty() && users.split(", ").all(|name| !name.is_empty() && name.len() <= 40 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')) {
            return ("invalid", error.into());
        }
    }
    ("internal", "Error de almacenamiento".into())
}

pub(crate) fn operation_name(message: &Message) -> &'static str {
    match message { Message::ControlSecretList(_) => "list", Message::ControlSecretUpsert(_) => "save", Message::ControlSecretDelete(_) => "delete", _ => "unknown" }
}

pub(crate) fn error_category(error: &str) -> Option<&'static str> {
    Some(match error {
        "Falta la clave de cifrado; las contraseñas guardadas no se pueden leer" => "key missing",
        "Clave ilegible" | "No se pueden verificar los permisos de la clave" | "La clave tiene permisos inseguros o no es un archivo normal" | "La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas" => "key unreadable or invalid",
        "Secreto inválido" | "No se pudo descifrar el secreto" => "stored value cannot be opened",
        "Error leyendo secretos" | "Error guardando secreto" | "Error eliminando secreto" | "Error registrando auditoría" | "Error en transacción de secretos" | "Error de almacenamiento" => "database",
        _ => return None,
    })
}

pub(crate) fn log_error(message: &Message, error: &str) {
    eprintln!("secret vault: {}: {}", operation_name(message), error_category(error).unwrap_or("generic"));
}

/// Execute a control request; returned views contain neither identifiers nor values.
pub fn request(store: &Store, dir: &Path, actor: &str, message: &Message, now: i64) -> ControlSecretResult {
    let vault = SecretStore::new(store, dir);
    let mcp = McpStore::new(store, dir);
    let mut result = ControlSecretResult { ok:true, secrets:None, secret:None, error:None };
    let operation = || -> Result<ControlSecretResult, String> {
        match message {
            Message::ControlSecretList(_) => result.secrets = Some(vault.list()?.into_iter().map(|s| entry(s, &mcp)).collect::<Result<_,_>>()?),
            Message::ControlSecretUpsert(v) => {
                if v.destinations.len() > nova_proto::MAX_SECRET_DESTINATIONS { return Err("Demasiados destinos".into()); }
                if v.destinations.iter().any(|d| d.len() > nova_proto::MAX_SECRET_DESTINATION_BYTES) { return Err("Destino inválido".into()); }
                let destinations = v.destinations.iter().map(|d| Destination::parse(d)).collect::<Result<Vec<_>,_>>()?;
                let info = if v.create {
                    vault.create(&v.name, v.value.as_deref().ok_or("El valor es obligatorio al crear un secreto")?, destinations, actor, now)?
                } else {
                    vault.update(&v.name, v.value.as_deref(), Some(destinations), actor, now)?
                };
                result.secret = Some(entry(info, &mcp)?);
            },
            Message::ControlSecretDelete(v) => vault.delete(&v.name, actor, now)?,
            _ => return Err("Operación desconocida".into()),
        }
        Ok(result)
    };
    let outcome = if matches!(message, Message::ControlSecretList(_)) {
        operation()
    } else {
        store.transaction(|_| operation().map_err(crate::storage::Error::InvalidState)).map_err(|error| match error {
            crate::storage::Error::InvalidState(message) => message,
            _ => "Error de almacenamiento".into(),
        })
    };
    match outcome { Ok(result) => result, Err(error) => { let (code, reply) = safe_error(&error); if code == "internal" { log_error(message, &error); } failure(code, reply) } }
}

pub(crate) fn remote_resolvability(store: &Store, dir: &Path, name: &str) -> Result<Vec<(String, bool)>, String> {
    let mcp = McpStore::new(store, dir);
    Ok(mcp.list()?.into_iter().filter(|s| s.enabled && s.kind == "remote" && s.env.iter().chain(&s.headers).any(|field| field.refs.iter().any(|r| r == name)))
        .map(|s| { let resolves = mcp.resolved(&s.id).is_ok(); (s.id, resolves) }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::*;
    use crate::storage::{McpInput, McpStore};
    use std::collections::BTreeMap;

    fn upsert(create: bool, name: &str, value: Option<&str>, destinations: &[&str]) -> Message {
        Message::ControlSecretUpsert(ControlSecretUpsert { create, name:name.into(), value:value.map(str::to_owned), destinations:destinations.iter().map(|s| (*s).into()).collect() })
    }
    fn remote() -> McpInput {
        McpInput { id:"one".into(), name:"server".into(), kind:"remote".into(), description:String::new(), enabled:true, command:None, args:vec![], url:Some("https://example.com/mcp".into()), env:BTreeMap::new(), headers:BTreeMap::from([("Authorization".into(),Some("Bearer ${secret:TOKEN}".into()))]), network:true, binds:vec![], created_at:1, updated_at:1 }
    }
    #[test]
    fn sorted_views_and_safe_errors() {
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap();
        for name in ["ZED", "ALPHA"] { assert!(request(&db,dir.path(),"control:test",&upsert(true,name,Some("hidden-value"),&[]),1).ok); }
        let result=request(&db,dir.path(),"control:test",&Message::ControlSecretList(ControlSecretList {}),2);
        assert_eq!(result.secrets.unwrap().into_iter().map(|s|s.name).collect::<Vec<_>>(),["ALPHA","ZED"]);
        let (code,message)=safe_error("sqlite error containing hidden-value");
        assert_eq!((code,message.as_str()),("internal","Error de almacenamiento"));
        assert!(!format!("{:?}",db.list_audit().unwrap()).contains("hidden-value"));
    }

    #[test]
    fn unknown_category_is_absent() {
        assert_eq!(error_category("unknown validation error"), None);
        assert_eq!(error_category("Clave ilegible"), Some("key unreadable or invalid"));
    }

    #[test]
    fn categories_are_fixed_and_value_free() {
        for (error, category) in [
            ("Falta la clave de cifrado; las contraseñas guardadas no se pueden leer", "key missing"),
            ("Clave ilegible", "key unreadable or invalid"),
            ("La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas", "key unreadable or invalid"),
            ("No se pudo descifrar el secreto", "stored value cannot be opened"),
            ("Error guardando secreto", "database"),
            ("unexpected fake-private-value", "generic"),
        ] {
            let line = format!("secret vault: save: {}", error_category(error).unwrap_or("generic"));
            assert_eq!(line, format!("secret vault: save: {category}"));
            assert!(!line.contains("fake-private-value"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn missing_key_request_logs_safe_category() {
        if std::env::var_os("NOVA_SECRET_LOG_TEST_CHILD").is_some() {
            let dir = tempfile::tempdir().unwrap();
            let db = Store::open_in_memory().unwrap();
            assert!(request(&db, dir.path(), "test", &upsert(true, "TOKEN", Some("fake-private-value"), &[]), 1).ok);
            std::fs::rename(dir.path().join("secrets.key"), dir.path().join("saved.key")).unwrap();
            let result = request(&db, dir.path(), "test", &upsert(false, "TOKEN", Some("fake-private-value"), &[]), 2);
            let error = result.error.unwrap();
            assert_eq!((error.code.as_str(), error.message.as_str()), ("internal", "Error de almacenamiento"));
            assert!(!dir.path().join("secrets.key").exists());
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon::secret_ops::tests::missing_key_request_logs_safe_category", "--nocapture"])
            .env("NOVA_SECRET_LOG_TEST_CHILD", "1").output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr, "secret vault: save: key missing\n");
        assert!(!stderr.contains("fake-private-value"));
    }

    #[test]
    fn remote_resolution_changes_only_for_affected_enabled_servers() {
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap();
        let vault=crate::secret_store::SecretStore::new(&db,dir.path());
        vault.create("TOKEN", "old", vec![Destination::parse("https://example.com").unwrap()], "actor", 1).unwrap();
        let mcp=McpStore::new(&db,dir.path()); mcp.create(&remote()).unwrap();
        assert_eq!(remote_resolvability(&db,dir.path(),"TOKEN").unwrap(), [("one".into(), true)]);
        vault.update("TOKEN",Some("new"),None,"actor",2).unwrap();
        assert_eq!(remote_resolvability(&db,dir.path(),"TOKEN").unwrap(), [("one".into(), true)]);
        vault.update("TOKEN",None,Some(vec![]),"actor",3).unwrap();
        assert_eq!(remote_resolvability(&db,dir.path(),"TOKEN").unwrap(), [("one".into(), false)]);
        assert!(remote_resolvability(&db,dir.path(),"OTHER").unwrap().is_empty());
        let mut disabled=remote(); disabled.enabled=false; disabled.headers.clear(); mcp.update(&disabled).unwrap();
        assert!(remote_resolvability(&db,dir.path(),"TOKEN").unwrap().is_empty());
    }

    #[test]
    fn crud_validation_privacy_references_and_audit() {
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap();
        let run=|m:&Message| request(&db,dir.path(),"control:tablet",m,123);
        assert!(!run(&upsert(true,"TOKEN",None,&[])).ok);
        let created=run(&upsert(true,"TOKEN",Some("private-value"),&["https://EXAMPLE.com"]));
        assert!(created.ok, "{:?}", created.error);
        assert_eq!(created.secret.unwrap().destinations, ["https://example.com:443"]);
        let count=db.list_audit().unwrap().len();
        for bad in [upsert(true,"TOKEN",Some("another-secret"),&[]), upsert(false,"MISSING",None,&[]), upsert(true,"BAD",Some("value"),&["http://example.com"]), upsert(true,"BAD",Some("value"),&["https://example.com";17])] { let r=run(&bad); assert!(!r.ok); assert_eq!(r.error.unwrap().code,"invalid"); }
        assert_eq!(db.list_audit().unwrap().len(),count);
        let replaced=run(&upsert(false,"TOKEN",None,&["https://example.com"])); assert!(replaced.ok);
        assert_eq!(crate::secret_store::SecretStore::new(&db,dir.path()).open("TOKEN").unwrap().1.expose(),"private-value");
        McpStore::new(&db,dir.path()).create(&remote()).unwrap();
        let listed=run(&Message::ControlSecretList(ControlSecretList {})); assert!(listed.ok);
        assert_eq!(listed.secrets.as_ref().unwrap()[0].used_by,["server"]);
        let delete=Message::ControlSecretDelete(ControlSecretDelete{name:"TOKEN".into()});
        let failed=run(&delete); assert!(!failed.ok); assert!(failed.error.unwrap().message.contains("server"));
        assert!(!serde_json::to_string(&listed).unwrap().contains("private-value"));
        McpStore::new(&db,dir.path()).delete("one").unwrap(); assert!(run(&delete).ok);
        assert!(run(&Message::ControlSecretList(ControlSecretList {})).secrets.unwrap().is_empty());
        let audit=db.list_audit().unwrap(); assert!(audit.iter().filter(|a|a.action.starts_with("secret.")).all(|a|a.actor=="control:tablet")); assert!(!format!("{audit:?}").contains("private-value"));
    }
}
