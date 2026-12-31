//! Local operator protocol: one JSON request and response per line.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    #[serde(rename = "node.list")]
    NodeList,
    VoiceDevices,
    #[serde(rename = "node.add")]
    NodeAdd,
    #[serde(rename = "node.approve")]
    NodeApprove,
    #[serde(rename = "node.revoke")]
    NodeRevoke,
    Exec,
    Fs,
    Desktop,
    Schedule,
    Approvals,
    #[serde(rename = "pwa.code")]
    PwaCode,
    #[serde(rename = "weather.get")]
    WeatherGet,
    #[serde(rename = "quiet.get")]
    QuietGet,
    #[serde(rename = "quiet.set")]
    QuietSet,
    #[serde(rename = "quiet.schedule_save")]
    QuietScheduleSave,
    #[serde(rename = "quiet.schedule_remove")]
    QuietScheduleRemove,
    #[serde(rename = "style.get")]
    StyleGet,
    #[serde(rename = "style.set")]
    StyleSet,
    Email,
    File,
    Inventory,
    Session,
    Attention,
    #[serde(rename = "brain.ask")]
    BrainAsk,
    #[serde(rename = "mcp.run")]
    McpRun,
    #[serde(rename = "secret.list")]
    SecretList,
    #[serde(rename = "secret.propose")]
    SecretPropose,
    #[serde(rename = "skill.propose")]
    SkillPropose,
    #[serde(rename = "skill.list")]
    SkillList,
    #[serde(rename = "backup.status")]
    BackupStatus,
    #[serde(rename = "http.request")]
    HttpRequest,
    #[serde(rename = "speech")]
    Speech,
    #[serde(rename = "web.status")]
    WebStatus,
    #[serde(rename = "web.password")]
    WebPassword,
}

fn secret_storage_log(op: Option<Op>, error: &crate::storage::Error) -> Option<String> {
    let category = match error {
        crate::storage::Error::InvalidState(message) => super::secret_ops::error_category(message)?,
        _ => "database",
    };
    let operation = match op { Some(Op::SecretList) => "list", Some(Op::SecretPropose) => "propose", _ => return None };
    Some(format!("secret vault: {operation}: {category}"))
}

#[cfg(test)]
mod secret_log_tests {
    use super::*;

    #[test]
    fn storage_logs_are_fixed_and_validation_errors_are_not_logged() {
        let database = crate::storage::Error::Sqlite(rusqlite::Error::InvalidQuery);
        assert_eq!(secret_storage_log(Some(Op::SecretList), &database).as_deref(), Some("secret vault: list: database"));
        assert_eq!(secret_storage_log(Some(Op::SecretPropose), &database).as_deref(), Some("secret vault: propose: database"));
        let storage = crate::storage::Error::InvalidState("Error de almacenamiento".into());
        assert_eq!(secret_storage_log(Some(Op::SecretList), &storage).as_deref(), Some("secret vault: list: database"));
        let key = crate::storage::Error::InvalidState("Falta la clave de cifrado; las contraseñas guardadas no se pueden leer".into());
        assert_eq!(secret_storage_log(Some(Op::SecretPropose), &key).as_deref(), Some("secret vault: propose: key missing"));
        let validation = crate::storage::Error::InvalidState("El secreto TOKEN no existe".into());
        assert_eq!(secret_storage_log(Some(Op::SecretPropose), &validation), None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OperatorRole {
    Node,
    Control,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: Value,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default)]
    pub pending: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub role: String,
    pub status: String,
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub os: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct PendingNode {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub name: String,
    pub address: String,
    pub os: String,
    pub user: String,
    pub fingerprint: String,
    pub app: String,
    pub expires_at: i64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ApprovedNode {
    pub id: String,
    pub role: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct OperatorError {
    pub code: String,
    pub message: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub id: Value,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<Node>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Vec<PendingNode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_node: Option<PendingNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<ApprovedNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<OperatorError>,
}

#[cfg(unix)]
pub(crate) trait PwaCodes: Send + Sync {
    fn create(&self) -> Option<String>;
    fn cancel(&self);
    fn remaining(&self) -> Option<std::time::Duration>;
    fn origin(&self) -> &str;
}

#[cfg(unix)]
pub(super) mod server {
    use crate::daemon::desktop_ops::{desktop_request, DesktopState};
    use super::*;
    use crate::{
        daemon::serve::{dispatch, now, Shared},
        pairing::{Pairing, PairingConfig, PairingError},
        runtime::{Dispatch, DispatchRequest},
        storage::{self, NodeStatus, Role, Store},
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use nova_proto::{
        Envelope, ExecCommand, ExecRequest, FsList, FsRead, FsStat, FsWrite, InventoryRequest,
        Message, StreamKind, WriteMode,
    };
    use std::sync::{Arc, Mutex};

    const MAX_REQUEST_BYTES: usize = 65_536;
    const REQUEST_READ_LIMIT: u64 = MAX_REQUEST_BYTES as u64 + 2;

    #[derive(Deserialize)]
    struct OperatorExec {
        id: Value,
        node: Option<String>,
        argv: Option<Vec<String>>,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
        queue_ttl_secs: Option<i64>,
        actor: Option<String>,
    }

    pub(crate) struct PairingState {
        pub pwa: Mutex<Option<Arc<dyn PwaCodes>>>,
        pub store: Mutex<Store>,
        pub ca: nova_pki::Ca,
        pub state_dir: Option<std::path::PathBuf>,
        pub presented: Option<Arc<Mutex<Vec<u8>>>>,
        pub config: PairingConfig,
        pub cert_expiry_wake: Arc<tokio::sync::Notify>,
        pub slot: Mutex<Option<PairSlot>>,
        pub approving: Arc<Mutex<std::collections::HashSet<String>>>,
    }

    pub(crate) struct ApprovalGuard {
        approving: Arc<Mutex<std::collections::HashSet<String>>>,
        id: String,
    }

    impl Drop for ApprovalGuard {
        fn drop(&mut self) {
            self.approving.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        }
    }

    pub(crate) struct PairSlot {
        pub owner: Option<[u8; 32]>,
        pub request: String,
        pub pending: Option<storage::PendingNode>,
        pub created: bool,
        pub busy: bool,
        pub committing: bool,
        pub user: String,
        pub peer: std::net::IpAddr,
        pub cancel: tokio::sync::watch::Sender<bool>,
        pub probe_task: Option<tokio::task::AbortHandle>,
        pub active: Arc<Mutex<bool>>,
    }

    pub(crate) enum IssuerError { Changing, Unreadable }
    pub(crate) struct Issuer {
        ca: nova_pki::Ca,
        dir: std::path::PathBuf,
        leaf: Vec<u8>,
    }

    impl PairingState {
        pub(crate) fn begin_approval(&self, id: &str) -> Option<ApprovalGuard> {
            let mut approving = self.approving.lock().unwrap_or_else(|e| e.into_inner());
            if !approving.insert(id.to_owned()) { return None; }
            Some(ApprovalGuard { approving: self.approving.clone(), id: id.to_owned() })
        }

        /// The CA that signs a pairing approved now: the one that core presents.
        pub(crate) fn issuer(&self, at: i64) -> Result<Option<Issuer>, IssuerError> {
            let (Some(dir), Some(presented)) = (&self.state_dir, &self.presented) else {
                return Ok(None);
            };
            let leaf = presented.lock().map_err(|_| IssuerError::Unreadable)?.clone();
            match super::super::server_cert::issuing_ca(dir, &leaf, at) {
                Ok((guard, ca)) => {
                    drop(guard);
                    Ok(Some(Issuer { ca, dir: dir.clone(), leaf }))
                }
                Err(super::super::init::Error::RenewalBusy
                    | super::super::init::Error::ReloadPending) => Err(IssuerError::Changing),
                Err(error) => {
                    eprintln!("pairing issuer failed ({}): {error}",
                        super::super::serve::error_kind(&error));
                    Err(IssuerError::Unreadable)
                }
            }
        }

        /// Pairing bound to that issuer, or to the current CA when there is none (tests).
        pub(crate) fn pairing_with<'a>(&'a self, issuer: Option<&'a Issuer>) -> Pairing<'a> {
            let ca = issuer.map_or(&self.ca, |issuer| &issuer.ca);
            let mut pairing = Pairing::new(&self.store, ca, self.config.clone());
            if let Some(issuer) = issuer {
                pairing = pairing.with_server_guard(issuer.dir.clone(), issuer.leaf.clone());
            }
            pairing
        }

        pub(crate) fn pairing(&self) -> Pairing<'_> {
            Pairing::new(&self.store, &self.ca, self.config.clone())
        }
    }

    use std::{
        io,
        os::unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, PermissionsExt},
        },
        path::Path,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{UnixListener, UnixStream},
        sync::watch,
    };

    pub(crate) async fn bind(path: &Path) -> io::Result<UnixListener> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const MAX_PATH: usize = 108 - 1;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        const MAX_PATH: usize = 104 - 1;
        if path.as_os_str().as_bytes().len() > MAX_PATH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "operator socket path too long: {} (max {MAX_PATH} bytes)",
                    path.display()
                ),
            ));
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => match UnixStream::connect(path).await {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "operator socket is in use",
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)?
                }
                Err(e) => return Err(e),
            },
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "operator path is not a socket",
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    fn same_uid(peer: u32, current: u32) -> bool {
        peer == current
    }

    #[cfg(test)]
    #[test]
    fn uid_comparison() {
        assert!(same_uid(42, 42));
        assert!(!same_uid(43, 42));
    }

    fn record_local_secret_usage(store:&crate::storage::Store,dir:&Path,server:&crate::storage::McpServer) {
        let vault=crate::services::secret_store::SecretStore::new(store,dir);
        let names:std::collections::BTreeSet<_>=server.env.iter().flat_map(|entry|entry.refs.iter()).collect();
        for name in names { if vault.mark_used(name,super::super::serve::now()).is_err() { eprintln!("mcp: no se pudo registrar el uso del secreto"); } }
    }

    fn local_secret_values(store:&crate::storage::Store,dir:&Path,server:&crate::storage::McpServer) -> Result<Vec<Vec<u8>>,String> {
        let vault=crate::services::secret_store::SecretStore::new(store,dir);
        let names:std::collections::BTreeSet<_>=server.env.iter().flat_map(|entry|entry.refs.iter()).collect();
        names.into_iter().map(|name| Ok(vault.open(name)?.1.expose().as_bytes().to_vec())).collect()
    }

    enum LocalSecretFailure { LockUnavailable, SecretUnreadable }

    fn local_secret_failure_log(server: &str, error: LocalSecretFailure) -> String {
        let category = match error {
            LocalSecretFailure::LockUnavailable => "lock unavailable",
            LocalSecretFailure::SecretUnreadable => "secret missing or unreadable",
        };
        format!("mcp relay: server {server}: {category}")
    }

    #[cfg(test)]
    #[test]
    fn local_launch_records_referenced_secret_use() {
        use crate::{services::secret_store::SecretStore,storage::{McpInput,McpStore,Store}};
        use std::collections::BTreeMap;
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); vault.create("TOKEN","private-value",vec![],"test",1).unwrap();
        let input=McpInput { id:"one".into(),name:"one".into(),kind:"local".into(),description:String::new(),enabled:true,command:Some("tool".into()),args:vec![],url:None,env:BTreeMap::from([("TOKEN".into(),Some("${secret:TOKEN}".into()))]),headers:BTreeMap::new(),network:true,binds:vec![],created_at:1,updated_at:1 };
        let server=McpStore::new(&db,dir.path()).create(&input).unwrap(); record_local_secret_usage(&db,dir.path(),&server); let first=vault.get("TOKEN").unwrap().last_used_at.expect("usage timestamp"); record_local_secret_usage(&db,dir.path(),&server); assert_eq!(vault.get("TOKEN").unwrap().last_used_at,Some(first));
    }

    #[cfg(test)]
    #[test]
    fn local_secret_values_deduplicate_and_report_missing() {
        use crate::{services::secret_store::SecretStore,storage::{McpInput,McpStore,Store}};
        use std::collections::BTreeMap;
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap();
        SecretStore::new(&db,dir.path()).create("TOKEN","private-value",vec![],"test",1).unwrap();
        let input=McpInput { id:"one".into(),name:"one".into(),kind:"local".into(),description:String::new(),enabled:true,command:Some("tool".into()),args:vec![],url:None,env:BTreeMap::from([("A".into(),Some("${secret:TOKEN}".into())),("B".into(),Some("${secret:TOKEN}".into()))]),headers:BTreeMap::new(),network:true,binds:vec![],created_at:1,updated_at:1 };
        let mut server=McpStore::new(&db,dir.path()).create(&input).unwrap();
        assert_eq!(local_secret_values(&db,dir.path(),&server).unwrap(),vec![b"private-value".to_vec()]);
        for entry in &mut server.env { entry.refs.clear(); }
        assert!(local_secret_values(&db,dir.path(),&server).unwrap().is_empty());
        server.env[0].refs.push("MISSING".into());
        assert!(local_secret_values(&db,dir.path(),&server).is_err());
    }

    #[cfg(test)]
    #[test]
    fn local_secret_failure_logs_only_server_and_category() {
        assert_eq!(local_secret_failure_log("server-1", LocalSecretFailure::LockUnavailable), "mcp relay: server server-1: lock unavailable");
        assert_eq!(local_secret_failure_log("server-1", LocalSecretFailure::SecretUnreadable), "mcp relay: server server-1: secret missing or unreadable");
    }

    #[derive(Clone, Copy)]
    pub(crate) enum Access { Full, Brain }

    fn brain_allowed(op: Option<Op>, value: &Value) -> bool {
        let action = value["action"].as_str();
        match op {
            Some(Op::NodeList | Op::VoiceDevices | Op::Inventory | Op::McpRun | Op::SecretList | Op::SecretPropose | Op::SkillList | Op::SkillPropose | Op::BackupStatus | Op::HttpRequest | Op::StyleGet | Op::StyleSet | Op::QuietGet | Op::WeatherGet) => true,
            Some(Op::QuietSet | Op::QuietScheduleSave | Op::QuietScheduleRemove) => true,
            Some(Op::Fs) => matches!(action, Some("list" | "stat" | "read")),
            Some(Op::Session) => matches!(action, Some("list" | "read" | "open" | "send" | "answer" | "close")),
            Some(Op::Attention) => matches!(action, Some("list" | "resolve" | "dismiss")),
            Some(Op::Schedule) => matches!(action, Some("list" | "create" | "update" | "delete" | "set_enabled" | "run_now" | "runs")),
            Some(Op::Email) => matches!(action, Some("accounts_list" | "search" | "read" | "delete" | "send_request" | "reply_request")),
            Some(Op::File) => matches!(action, Some("send" | "fetch")),
            Some(Op::Desktop) => match action {
                Some("open" | "wait" | "close") => true,
                Some("act") => matches!(value["request"]["type"].as_str(), Some("desktop.screenshot" | "desktop.pointer.move" | "desktop.pointer.click" | "desktop.pointer.scroll" | "desktop.key" | "desktop.type" | "desktop.launch" | "desktop.exec")),
                _ => false,
            },
            Some(Op::NodeAdd | Op::NodeApprove | Op::NodeRevoke | Op::Exec | Op::BrainAsk
                | Op::Speech | Op::Approvals | Op::PwaCode | Op::WebStatus | Op::WebPassword)
                | None => false,
        }
    }

    pub(crate) async fn connection(
        stream: UnixStream,
        access: Access,
        shared: Shared,
        pairing: Arc<PairingState>,
        mut shutdown: watch::Receiver<bool>,
        brain: watch::Receiver<Option<crate::brain::client::BrainClient>>,
        brain_status: watch::Receiver<crate::brain::supervisor::BrainStatus>,
        brain_override: Arc<Mutex<Option<crate::brain::client::BrainClient>>>,
        speech: Arc<crate::services::speech::SpeechService>,
        desktop: Arc<Mutex<DesktopState>>,
        schedule_wake: Arc<tokio::sync::Notify>,
        state_dir: std::path::PathBuf,
        brain_token: String,
        mcp_relays: Arc<tokio::sync::Semaphore>,
        http_requests: Arc<tokio::sync::Semaphore>,
        http_replies: Arc<tokio::sync::Semaphore>,
        running_turn: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
        admin_status: crate::daemon::web::AdminStatus,
    ) {
        match stream.peer_cred() {
            Ok(cred) if same_uid(cred.uid(), rustix::process::geteuid().as_raw()) => {}
            Ok(cred) => {
                eprintln!("operator: refused uid {}", cred.uid());
                return;
            }
            Err(error) => {
                eprintln!("operator: peer credentials: {error}");
                return;
            }
        }
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        loop {
            let mut line = Vec::new();
            let mut limited = (&mut reader).take(REQUEST_READ_LIMIT);
            let read = tokio::select! { _ = shutdown.changed() => break, result = limited.read_until(b'\n', &mut line) => match result { Ok(n) => n, Err(_) => break } };
            if read == 0 {
                break;
            }
            let too_large =
                line.len() - usize::from(line.last() == Some(&b'\n')) > MAX_REQUEST_BYTES;
            if !too_large {
                let parsed = serde_json::from_slice::<Value>(&line);
                if matches!(access, Access::Brain) && parsed.is_err() {
                    let _ = write_json(&mut writer, &serde_json::json!({"id":null,"ok":false,"error":{"code":"invalid","message":"invalid JSON request"}})).await;
                    break;
                }
                if let Ok(mut value) = parsed {
                    let op = value.get("op").and_then(|op| serde_json::from_value::<Op>(op.clone()).ok());
                    let mut brain_origin = None;
                    if matches!(access, Access::Brain) {
                        if !brain_allowed(op, &value) {
                            let _ = write_json(&mut writer, &serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"forbidden","message":"operation not allowed on brain socket"}})).await;
                            break;
                        }
                        let client = brain_override.lock().unwrap_or_else(|e| e.into_inner())
                            .clone().or_else(|| brain.borrow().clone());
                        let origin = crate::services::approvals::effective_origin(
                            client.as_ref(), &shared,
                        );
                        let op_name = value.get("op").and_then(Value::as_str).unwrap_or("");
                        let action = value.get("action").and_then(Value::as_str);
                        let decision = crate::services::turn_origin::brain_operation_decision(
                            op_name, action, origin.trusted, origin.running,
                        );
                        if decision == crate::services::turn_origin::BrainDecision::Hold {
                            if matches!(op_name, "email" | "file") {
                                use super::super::email_ops::operator_forbidden;
                                if let Some(mut response) = operator_forbidden(&value, &brain_token)
                                {
                                    if op_name == "file" {
                                        response["error"]["message"] = serde_json::json!(
                                            "Los archivos solo están disponibles para Nova");
                                    }
                                    let _ = write_json(&mut writer, &response).await;
                                    break;
                                }
                            }
                            let digest = if op_name == "file" && action == Some("send") {
                                let path = match super::super::file_ops::parse_file(&value) {
                                    Ok(args) => args.path.to_owned(),
                                    Err(message) => {
                                        let response = serde_json::json!({"id":value.get("id"),
                                            "ok":false,"error":{
                                                "code":"failed","message":message}});
                                        let _ = write_json(&mut writer, &response).await;
                                        break;
                                    }
                                };
                                let work = state_dir.join("brain/root/work");
                                let result = tokio::task::spawn_blocking(move || {
                                    let path = work.join(path);
                                    crate::services::file_store::work_file_digest(&work, &path)
                                }).await;
                                match result {
                                    Ok(Ok(digest)) => Some(digest),
                                    result => {
                                        let message = match result {
                                            Ok(Err(message)) => message,
                                            _ => "No se pudo leer el archivo".into(),
                                        };
                                        let response = serde_json::json!({"id":value.get("id"),
                                            "ok":false,"error":{
                                                "code":"failed","message":message}});
                                        let _ = write_json(&mut writer, &response).await;
                                        break;
                                    }
                                }
                            } else { None };
                            let asked = crate::services::turn_origin::asked_line(&shared, &origin);
                            let result = shared.lock().map_err(|_| "Almacenamiento no disponible".to_owned())
                                .and_then(|guard| {
                                    let id = match op_name {
                                        "email" => super::super::pending_actions::hold_email(
                                            &guard.0, &state_dir, &value, &asked, now(),
                                        )?,
                                        "session" => super::super::pending_actions::hold_session(
                                            &guard.0, &state_dir, &value, &asked, now(),
                                        )?,
                                        "schedule" => {
                                            super::super::pending_actions::hold_schedule_run(
                                                &guard.0, &state_dir, &value, &asked,
                                                Some(origin.actor_id.as_str()).filter(|id| !matches!(*id, "schedule" | "unknown" | "operator")), now(),
                                            )?
                                        }
                                        "file" => super::super::pending_actions::hold_file(
                                            &guard.0, &state_dir, &value, &asked, now(), digest,
                                        )?,
                                        _ => return Err("Solicitud inválida".into()),
                                    };
                                    if let Ok(item) = guard.0.get_attention(id) {
                                        crate::services::attention::broadcast_change(
                                            &guard.0, &guard.8, Some(&item), vec![],
                                        );
                                    }
                                    Ok(id)
                                });
                            let reply = match result {
                                Ok(_) => serde_json::json!({"id":value.get("id"),"ok":true,
                                    "pending_approval":true,"message":"Pendiente de tu aprobación en el móvil o en el PC. Todavía no se ha hecho."}),
                                Err(message) => serde_json::json!({"id":value.get("id"),"ok":false,
                                    "error":{"code":"failed","message":message}}),
                            };
                            let _ = write_json(&mut writer, &reply).await;
                            break;
                        }
                        if decision == crate::services::turn_origin::BrainDecision::Refuse {
                            if let Ok(guard) = shared.lock() {
                                let audit = crate::storage::NewAuditEntry { ts: super::super::serve::now(), actor: "mcp".into(), action: "action.refused".into(), target_node: None, params_json: serde_json::json!({"op":op_name,"action":action,"origin":origin.actor_id}).to_string(), outcome: "denied".into() };
                                if guard.0.append_audit(&audit).is_err() { eprintln!("brain socket: could not audit refused action"); }
                            } else { eprintln!("brain socket: could not audit refused action"); }
                            let _ = write_json(&mut writer, &serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"forbidden","message":crate::services::turn_origin::REFUSAL}})).await;
                            break;
                        }
                        brain_origin = Some(origin.clone());
                        // MCP is the existing audit identity for the brain's tools.
                        value["actor"] = serde_json::json!("mcp");
                        if op == Some(Op::Desktop) && value["action"] == "open" {
                            let label = value["controller"].as_str().unwrap_or("nova");
                            let label = label.strip_prefix("nova — ").unwrap_or(label);
                            value["controller"] = serde_json::json!(format!("nova — {label}"));
                        }
                        line = serde_json::to_vec(&value).expect("serialize checked JSON value");
                    }
                    if !matches!(op, Some(Op::Email | Op::File)) && value
                        .get("actor")
                        .is_some_and(|actor| !matches!(actor.as_str(), Some("operator" | "mcp")))
                    {
                        let _ = write_json(&mut writer, &serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"invalid","message":"invalid actor"}})).await;
                        break;
                    }
                    if matches!(op, Some(Op::WebStatus | Op::WebPassword)) {
                        let id = value.get("id").cloned().unwrap_or(Value::Null);
                        use crate::services::web_auth::{self, CredentialError};
                        let response = if value["actor"] == "mcp" {
                            serde_json::json!({"id":id,"ok":false,"error":{
                                "code":"forbidden","message":"Operación no permitida"}})
                        } else if op == Some(Op::WebStatus) {
                            match shared.lock().map_err(|_| CredentialError::Storage)
                                .and_then(|guard| web_auth::credentials(&guard.0)) {
                                Ok(credentials) => {
                                    let bound = *admin_status.bound.borrow();
                                    let address = bound.or(admin_status.configured)
                                        .map(|value| value.to_string());
                                    let fingerprint = admin_status.fingerprint.borrow().clone();
                                    let reason = if bound.is_some() {
                                        None
                                    } else if let Some(error) = admin_status.config_error {
                                        Some(error)
                                    } else if credentials.is_none() {
                                        Some("sin contraseña")
                                    } else if admin_status.configured.is_none() {
                                        Some("dirección no configurada")
                                    } else {
                                        Some(*admin_status.reason.borrow())
                                    };
                                    serde_json::json!({"id":id,"ok":true,
                                        "configured":credentials.is_some(),
                                        "user":credentials.map(|c| c.user),
                                        "listening":bound.is_some(), "address":address,
                                        "fingerprint":fingerprint,"reason":reason})
                                },
                                Err(_) => serde_json::json!({"id":id,"ok":false,"error":{
                                    "code":"internal","message":"Almacenamiento no disponible"}}),
                            }
                        } else {
                            let user = value["user"].as_str().unwrap_or("").to_owned();
                            let password = value["password"].as_str().unwrap_or("").to_owned();
                            let hash_user = user.clone();
                            let hook = admin_status.password_hash_hook.lock().ok()
                                .and_then(|hook| hook.clone());
                            let prepared = tokio::task::spawn_blocking(move || {
                                web_auth::prepare_credentials_with_hook(
                                    &hash_user, &password, hook.as_deref(),
                                )
                            }).await.unwrap_or(Err(CredentialError::Storage));
                            let result = prepared.and_then(|prepared| {
                                let guard = shared.lock().map_err(|_| CredentialError::Storage)?;
                                web_auth::save_credentials(&guard.0, prepared)?;
                                let audit = crate::storage::NewAuditEntry {
                                    ts: now(), actor: "operator".into(),
                                    action: "web.password".into(), target_node: None,
                                    params_json: serde_json::json!({"user":user}).to_string(),
                                    outcome: "ok".into(),
                                };
                                if guard.0.append_audit(&audit).is_err() {
                                    eprintln!("web: no se pudo registrar la auditoría");
                                }
                                Ok(())
                            });
                            match result {
                                Ok(()) => serde_json::json!({"id":id,"ok":true}),
                                Err(error) => {
                                    let (code, message) = match error {
                                        CredentialError::InvalidUser => ("invalid", "Usuario inválido"),
                                        CredentialError::InvalidPassword => ("invalid", "La contraseña debe tener entre 10 y 256 caracteres"),
                                        CredentialError::Storage => ("internal", "Almacenamiento no disponible"),
                                    };
                                    serde_json::json!({"id":id,"ok":false,"error":{
                                        "code":code,"message":message}})
                                }
                            }
                        };
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::McpRun) {
                        let id = value.get("id").cloned().unwrap_or(Value::Null);
                        let server = value.get("server").and_then(Value::as_str).unwrap_or("");
                        let server_view = shared.lock().ok().and_then(|guard| crate::storage::McpStore::new(&guard.0, &state_dir).get(server).ok()).filter(|s| s.enabled && s.kind == "local" && !s.id.is_empty() && s.id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
                        let Some(server_view)=server_view else {
                            let _ = write_json(&mut writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"Servidor MCP desconocido, deshabilitado o no local"}})).await;
                            break;
                        };
                        let Ok(_permit) = mcp_relays.try_acquire() else {
                            let _ = write_json(&mut writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"busy","message":"Demasiados servidores MCP activos"}})).await;
                            break;
                        };
                        if !std::path::Path::new("/usr/bin/bwrap").is_file() {
                            eprintln!("mcp relay: server {}: sandbox unavailable", server_view.id);
                            let _ = write_json(&mut writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"bwrap no está instalado"}})).await;
                            break;
                        }
                        let executable = std::env::current_exe();
                        let args = super::super::mcp_ops::local_args(&state_dir, server);
                        match (executable, args) {
                            (Ok(executable), Ok(args)) => {
                                let secrets = shared.lock().map_err(|_| LocalSecretFailure::LockUnavailable).and_then(|guard| {
                                    let secrets=local_secret_values(&guard.0,&state_dir,&server_view).map_err(|_| LocalSecretFailure::SecretUnreadable)?;
                                    record_local_secret_usage(&guard.0,&state_dir,&server_view);
                                    Ok(secrets)
                                });
                                let secrets = match secrets {
                                    Ok(secrets) => secrets,
                                    Err(error) => {
                                        eprintln!("{}", local_secret_failure_log(&server_view.id, error));
                                        let _ = write_json(&mut writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"No se pudo iniciar el servidor MCP"}})).await;
                                        break;
                                    }
                                };
                                let watch = brain.clone(); let client_override = brain_override.clone();
                                let trust_shared = shared.clone();
                                let trusted = Arc::new(move || {
                                    if matches!(access, Access::Full) { return true; }
                                    let client = client_override.lock()
                                        .unwrap_or_else(|e| e.into_inner()).clone()
                                        .or_else(|| watch.borrow().clone());
                                    crate::services::approvals::effective_origin(
                                        client.as_ref(), &trust_shared,
                                    ).trusted
                                });
                                let audit_shared = shared.clone();
                                let audit = Arc::new(move |name: Option<&str>| super::super::serve::audit_mcp_blocked(&audit_shared, name));
                                match super::super::mcp_relay::relay_filtered(&executable, &args, &mut reader, &mut writer, shutdown.clone(), &id, trusted, audit, secrets).await {
                                    Ok(result) => super::super::mcp_relay::log_result(&server_view.id, &result),
                                    Err(_) => eprintln!("mcp relay: server {}: spawn failed", server_view.id),
                                }
                            }
                            _ => { eprintln!("mcp relay: server {}: spawn failed", server_view.id); let _ = write_json(&mut writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"No se pudo iniciar el servidor MCP"}})).await; }
                        }
                        break;
                    }
                    if op == Some(Op::Speech) {
                        speech_request(value, &speech, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::BrainAsk) {
                        let client = brain_override
                            .lock()
                            .unwrap()
                            .clone()
                            .or_else(|| brain.borrow().clone());
                        let status = *brain_status.borrow();
                        brain_ask(value, &shared, &mut writer, &mut shutdown, client, status).await;
                        break;
                    }
                    if op == Some(Op::File) {
                        if let Some(mut response) = super::super::email_ops::operator_forbidden(&value, &brain_token) {
                            response["error"]["message"] = serde_json::json!("Los archivos solo están disponibles para Nova");
                            let _ = write_json(&mut writer, &response).await;
                        } else {
                            let response = super::super::file_ops::operator_send(&shared, &state_dir, &value).await;
                            let _ = write_json(&mut writer, &response).await;
                        }
                        break;
                    }
                    if op == Some(Op::Email) {
                        if let Some(response) = super::super::email_ops::operator_forbidden(&value, &brain_token) {
                            let _ = write_json(&mut writer, &response).await;
                            break;
                        }
                        let dir = state_dir.clone();
                        let token = brain_token.clone();
                        let request = value.clone();
                        let handle = tokio::runtime::Handle::current();
                        let response = tokio::task::spawn_blocking(move || {
                            let store = match Store::open(dir.join("core.db")) {
                                Ok(store) => store,
                                Err(_) => return serde_json::json!({"id":request.get("id"),"ok":false,"error":{"code":"internal","message":"Almacenamiento no disponible"}}),
                            };
                            handle.block_on(super::super::email_ops::operator_request(&store, &dir, &super::super::email_ops::NetworkFactory, &request, &token, now()))
                        }).await.unwrap_or_else(|_| serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"internal","message":"Operación de correo fallida"}}));
                        if let Some(id) = response["attention_id"].as_i64() {
                            if let Ok(guard) = shared.lock() {
                                if let Ok(item) = guard.0.get_attention(id) { crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]); }
                            }
                        }
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::HttpRequest) {
                        http_request(value, &shared, &state_dir, &http_requests, &http_replies, &mut reader, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::BackupStatus) {
                        let id = value.get("id").cloned().unwrap_or(Value::Null);
                        let dir = state_dir.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            let manager = crate::services::backup::manager::Manager::new(dir);
                            let status = manager.status();
                            let copies = manager.list().map_err(|_| ())?;
                            let failure = status.last_failure.as_ref().filter(|failure| status.last_ok.as_ref().is_none_or(|ok| failure.at > ok.at));
                            let incomplete = status.last_ok.as_ref().is_some_and(|ok| ok.warnings.iter().any(|w| w.starts_with("incomplete:") || w == "memory_busy" || w == "memory_unreadable"));
                            let tz = crate::services::time_zone::current();
                            let local_time = |ts| chrono::DateTime::from_timestamp(ts, 0).map(|date| serde_json::json!({"unix":ts,"local":date.with_timezone(&tz).format("%d/%m/%Y %H:%M %Z").to_string()}));
                            Ok::<_, ()>(serde_json::json!({"time_zone":tz.name(), "configured": manager.configured(), "last_ok_at": status.last_ok.as_ref().and_then(|ok| local_time(ok.at)), "last_error_at": failure.and_then(|f| local_time(f.at)), "last_error": failure.map(|_| "No se pudo hacer la copia de seguridad."), "incomplete": incomplete, "copies": copies.len(), "total_bytes": copies.iter().fold(0u64, |sum, item| sum.saturating_add(item.bytes))}))
                        }).await;
                        let response = match result {
                            Ok(Ok(mut data)) => { data["id"] = id; data["ok"] = serde_json::json!(true); data },
                            _ => serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"No se pudo consultar el estado de las copias."}}),
                        };
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if matches!(op, Some(Op::SecretList | Op::SecretPropose | Op::SkillList | Op::SkillPropose)) {
                        let id=value.get("id").cloned().unwrap_or(Value::Null);
                        let result=shared.lock().map_err(|_|crate::storage::Error::InvalidState("Almacenamiento no disponible".into())).and_then(|guard| {
                            let result=if op==Some(Op::SkillPropose) { super::super::skill_proposals::propose(&guard.0,&state_dir,&value,now()) } else if op==Some(Op::SkillList) {
                                crate::services::skills::list(&state_dir).map_err(crate::storage::Error::InvalidState).map(|items| {
                                    let name=value.get("name").and_then(Value::as_str);
                                    let skills: Vec<_> = items.into_iter().filter(|item| name.is_none_or(|name| item.skill.name == name)).map(|item| {
                                        let mut skill=serde_json::json!({"name":item.skill.name,"description":item.skill.description,"enabled":item.enabled});
                                        if name.is_some() { skill["instructions"]=serde_json::json!(item.skill.instructions); }
                                        skill
                                    }).collect();
                                    serde_json::json!({"skills":skills})
                                })
                            } else if op==Some(Op::SecretPropose) { super::super::secret_proposals::propose(&guard.0,&state_dir,&value,now()) } else {
                                let vault=crate::secret_store::SecretStore::new(&guard.0,&state_dir);
                                let mcp=crate::storage::McpStore::new(&guard.0,&state_dir);
                                vault.list().map_err(crate::storage::Error::InvalidState).and_then(|secrets| secrets.into_iter().map(|s| Ok(serde_json::json!({"name":s.name,"destinations":s.destinations,"servers":mcp.secret_users(&s.name).map_err(crate::storage::Error::InvalidState)?,"last_used_at":s.last_used_at}))).collect::<Result<Vec<_>,crate::storage::Error>>()).map(|secrets|serde_json::json!({"secrets":secrets}))
                            };
                            if let Ok(data)=&result {if let Some(id)=data["attention_id"].as_i64() {if let Ok(item)=guard.0.get_attention(id) {crate::services::attention::broadcast_change(&guard.0,&guard.8,Some(&item),vec![]);}}}
                            result
                        });
                        let response=match result {Ok(mut data)=>{data["id"]=id;data["ok"]=serde_json::json!(true);data},Err(error)=>{if let Some(line)=secret_storage_log(op,&error) {eprintln!("{line}");} let message=match error {crate::storage::Error::InvalidState(s)=>s,_=>"Error de almacenamiento".into()};serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":message}})}};
                        let _=write_json(&mut writer,&response).await;
                        break;
                    }
                    if op == Some(Op::PwaCode) {
                        let result = pwa_code_request(&value, &shared, &pairing);
                        let _ = write_json(&mut writer, &result).await;
                        break;
                    }
                    if op == Some(Op::Approvals) {
                        let result = approvals_request(&value, &shared, &desktop);
                        let _ = write_json(&mut writer, &result).await;
                        break;
                    }
                    if op == Some(Op::WeatherGet) {
                        let response = weather_get(&value, &state_dir).await;
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::VoiceDevices) {
                        let response = voice_devices(&value, &shared);
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::QuietGet) {
                        let response = quiet_get(&value, &shared);
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if matches!(op, Some(
                        Op::QuietSet | Op::QuietScheduleSave | Op::QuietScheduleRemove
                    )) {
                        let response = quiet_change(&value, &shared, op.unwrap(), brain_origin.as_ref());
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if matches!(op, Some(Op::StyleGet | Op::StyleSet)) {
                        let result = if op == Some(Op::StyleGet) {
                            Ok(super::super::serve::style_get(&shared))
                        } else {
                            let avatar = match value["avatar"].as_str() {
                                Some("pablo") => nova_proto::StyleAvatar::Pablo,
                                Some("gentleman") => nova_proto::StyleAvatar::Gentleman,
                                _ => nova_proto::StyleAvatar::Unknown,
                            };
                            super::super::serve::style_set(&shared, avatar, value["actor"].as_str().unwrap_or("operator"))
                        };
                        let response = match result {
                            Ok(avatar) => serde_json::json!({"id":value.get("id"),"ok":true,"avatar":avatar}),
                            Err(error) => serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":error.code,"message":error.message}}),
                        };
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::Schedule) {
                        super::super::schedule_ops::default_voice(&mut value, brain_origin.as_ref());
                        let response = match shared.lock() {
                            Ok(guard) => {
                                let requester = brain_origin.as_ref().map(|origin| origin.actor_id.as_str()).filter(|id| !matches!(*id, "schedule" | "unknown"));
                                let response = super::super::schedule_ops::run_now_registered(&guard.0, &schedule_wake, &value, value.get("actor").and_then(Value::as_str).unwrap_or("operator"), now(), requester);
                                if let Some(id) = response["attention_id"].as_i64() {
                                    if let Ok(item) = guard.0.get_attention(id) { crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]); }
                                }
                                response
                            },
                            Err(_) => serde_json::json!({"id":value.get("id"),"ok":false,"error":{"code":"internal","message":"Almacenamiento no disponible"}}),
                        };
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::Attention) {
                        let response = attention_request(&value, &shared);
                        let _ = write_json(&mut writer, &response).await;
                        break;
                    }
                    if op == Some(Op::Session) {
                        session_request(value, &shared, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::Fs) {
                        fs_request(value, &shared, &mut writer, &mut shutdown).await;
                        break;
                    }
                    if op == Some(Op::Desktop) {
                        desktop_request(
                            value, brain_origin.as_ref(), &shared, &desktop, &mut writer,
                            &mut shutdown, running_turn.as_ref(),
                        ).await;
                        break;
                    }
                    if op == Some(Op::Exec) {
                        match serde_json::from_value::<OperatorExec>(value) {
                            Ok(request) => exec(request, &shared, &mut writer, &mut shutdown).await,
                            Err(error) => {
                                let _ = write_json(&mut writer, &serde_json::json!({"id":null,"ok":false,"error":{"code":"invalid","message":error.to_string()}})).await;
                            }
                        }
                        break;
                    }
                }
            }
            let response = if too_large {
                failure(Value::Null, "invalid", "request too large")
            } else {
                match serde_json::from_slice::<Request>(&line) {
                    Ok(request) => {
                        tokio::select! { _ = shutdown.changed() => break, response = respond(request, &shared, &pairing, &desktop) => response }
                    }
                    Err(e) => failure(Value::Null, "invalid", &e.to_string()),
                }
            };
            let mut json = match serde_json::to_vec(&response) {
                Ok(json) => json,
                Err(_) => break,
            };
            json.push(b'\n');
            tokio::select! { _ = shutdown.changed() => break, result = writer.write_all(&json) => if result.is_err() { break } }
            if too_large {
                break;
            }
        }
    }
    pub(crate) async fn write_json(
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        value: &Value,
    ) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        writer.write_all(&bytes).await
    }

    #[cfg(test)]
    #[test]
    fn http_poisoned_store_returns_safe_error() {
        const CHILD: &str = "NOVA_HTTP_POISON_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let shared: Shared = Arc::new(Mutex::new((Store::open_in_memory().unwrap(), Default::default(), Default::default(), Default::default(), std::time::Duration::from_secs(1), Default::default(), std::time::Duration::from_secs(1), Default::default(), tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)));
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _guard = shared.lock().unwrap(); panic!("poison test"); }));
                let (server, client) = UnixStream::pair().unwrap();
                let (read, mut write) = server.into_split();
                let mut read = BufReader::new(read);
                let (_tx, mut shutdown) = watch::channel(false);
                let permits = Arc::new(tokio::sync::Semaphore::new(1));
                let replies = Arc::new(tokio::sync::Semaphore::new(1));
                let request = serde_json::json!({"id":1,"op":"http.request","method":"GET","url":"https://localhost/","headers":{"Authorization":"${secret:TOKEN}"}});
                http_request(request, &shared, Path::new("/"), &permits, &replies, &mut read, &mut write, &mut shutdown).await;
                let mut line = String::new();
                BufReader::new(client).read_line(&mut line).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), serde_json::json!({"id":1,"ok":false,"error":{"code":"failed","message":"Almacenamiento no disponible"}}));
                assert_eq!(permits.available_permits(), 1);
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "daemon::operator::server::http_poisoned_store_returns_safe_error", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().filter(|line| *line == "secret vault: http: store unavailable").count(), 1);
    }

    async fn http_request(value: Value, shared: &Shared, dir: &Path, permits: &Arc<tokio::sync::Semaphore>, replies: &Arc<tokio::sync::Semaphore>, reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>, writer: &mut tokio::net::unix::OwnedWriteHalf, shutdown: &mut watch::Receiver<bool>) {
        use super::super::http_request::{self, Refused, Failure};
        let id=value.get("id").cloned().unwrap_or(Value::Null);
        let fail=|code:&str,message:&str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        async fn write_http_reply(writer: &mut tokio::net::unix::OwnedWriteHalf, value: &Value, shutdown: &mut watch::Receiver<bool>) {
            let reason = if *shutdown.borrow() { Some("shutdown") } else {
                tokio::select! { biased;
                    _ = shutdown.changed() => Some("shutdown"),
                    _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => Some("timeout"),
                    result = write_json(writer, value) => if result.is_err() { Some("write error") } else { None },
                }
            };
            if let Some(reason) = reason { eprintln!("secret http: reply abandoned: {reason}"); }
        }
        let request=match http_request::parse(&value) { Ok(r)=>r,Err(e)=>{let _=write_http_reply(writer,&fail("invalid",&e),shutdown).await;return;} };
        let actor=value["actor"].as_str().unwrap_or("operator");
        if actor != "operator" {
            use crate::services::action_policy::{classify_http, Decision};
            let verdict = shared.lock().map_err(|_| ()).and_then(|guard| {
                let origin = guard.0.get_setting("approvals.home_assistant").map_err(|_| ())?;
                let headers: Vec<&str> = request.headers.iter().map(|(name, _)| name.as_str()).collect();
                Ok(classify_http(request.method.as_str(), &request.url, request.body.as_deref().map(str::as_bytes), origin.as_deref(), &headers))
            });
            let held = match verdict {
                Err(()) => Err(String::new()),
                Ok(verdict) => {
                    let check_failed = if verdict.checks.is_empty() { false } else {
                        match permits.try_acquire() {
                            Ok(_permit) => !http_request::safe_cover_classes(shared, dir, &request).await,
                            Err(_) => true,
                        }
                    };
                    if verdict.decision == Decision::Hold || check_failed {
                        shared.lock().map_err(|_| String::new()).and_then(|guard| {
                            let id = super::super::pending_actions::hold(&guard.0, dir, &value, &verdict.summary, now())?;
                            if let Ok(item) = guard.0.get_attention(id) { crate::services::attention::broadcast_change(&guard.0, &guard.8, Some(&item), vec![]); }
                            Ok(Some(id))
                        })
                    } else { Ok(None) }
                }
            };
            match held {
                Ok(Some(_)) => {
                    let reply = serde_json::json!({"id":id,"ok":true,"pending_approval":true,"message":"Pendiente de tu aprobación en el móvil o en el PC. Todavía no se ha hecho."});
                    let _ = write_http_reply(writer, &reply, shutdown).await;
                    return;
                }
                Err(error) => {
                    let message = if error == super::super::pending_actions::CLEAR_SECRET { super::super::pending_actions::CLEAR_SECRET }
                    else if error == super::super::pending_actions::VAULT_UNREADABLE {
                        super::super::pending_actions::VAULT_UNREADABLE
                    }
                    else if error == super::super::pending_actions::QUEUE_FULL { super::super::pending_actions::QUEUE_FULL }
                    else { eprintln!("pending action: could not store approval request"); "No se pudo guardar la solicitud de aprobación" };
                    let _ = write_http_reply(writer, &fail("failed", message), shutdown).await; return;
                }
                Ok(None) => {}
            }
        }
        let audit=|outcome:&str, used:bool| http_request::audit(shared, dir, &request, actor, outcome, used);
        let Ok(_reply_permit)=replies.try_acquire() else {audit("error",false);let _=write_http_reply(writer,&fail("busy","Demasiadas peticiones en curso"),shutdown).await;return;};
        let Ok(permit)=permits.try_acquire() else {audit("error",false);let _=write_http_reply(writer,&fail("busy","Demasiadas peticiones en curso"),shutdown).await;return;};
        let resolved=shared.lock().ok().map(|guard| http_request::resolve(&guard.0,dir,&request));
        let resolved=match resolved {None=>{drop(permit);audit("error",false);eprintln!("secret vault: http: store unavailable");let _=write_http_reply(writer,&fail("failed","Almacenamiento no disponible"),shutdown).await;return;},Some(Ok(r))=>r,Some(Err(Refused::Denied(message)))=>{drop(permit);audit("denied",false);let _=write_http_reply(writer,&fail("denied",&message),shutdown).await;return;},Some(Err(Refused::Internal(message)))=>{drop(permit);audit("error",false);eprintln!("secret vault: http: {}", super::super::secret_ops::error_category(&message).unwrap_or("generic"));let _=write_http_reply(writer,&fail("failed","No se pudo abrir el secreto"),shutdown).await;return;}};
        let disconnect=async {let mut byte=[0u8;1024];loop {match reader.read(&mut byte).await {Ok(0)|Err(_)=>break,Ok(_)=>{}}}};
        let sent = std::sync::atomic::AtomicBool::new(false);
        let result=tokio::select! { biased; _=shutdown.changed()=>None, _=disconnect=>None, result=http_request::execute(&request,resolved,&sent)=>Some(result) };
        drop(permit);
        match result {
            None=>audit("cancelled",sent.load(std::sync::atomic::Ordering::Relaxed)),
            Some(Ok(reply))=>{audit(&reply.status.to_string(),true);let _=write_http_reply(writer,&serde_json::json!({"id":id,"ok":true,"status":reply.status,"headers":reply.headers,"body":reply.body,"encoding":reply.encoding,"truncated":reply.truncated}),shutdown).await;},
            Some(Err(error))=>{let used=!matches!(error,Failure::Connect(_)|Failure::Timeout{sent:false});let outcome=match &error {Failure::Timeout{..}=>"timeout".to_owned(),Failure::Encoding(status)=>status.to_string(),_=>"error".to_owned()};audit(&outcome,used);let _=write_http_reply(writer,&fail("failed",&error.message()),shutdown).await;}
        }
    }

    #[cfg(test)]
    #[test]
    fn weather_operation_is_allowed() {
        let op = serde_json::from_value::<Op>(serde_json::json!("weather.get")).unwrap();
        assert!(brain_allowed(Some(op), &serde_json::json!({})));
    }

    fn weather_parameters(request: &Value, state: &Path) -> Result<Option<(String, u8)>, crate::services::weather::WeatherError> {
        use crate::services::weather::WeatherError;
        let obj = request.as_object().ok_or(WeatherError::Invalid)?;
        if obj.keys().any(|key| !matches!(key.as_str(), "id" | "op" | "actor" | "place" | "days")) { return Err(WeatherError::Invalid); }
        let days = match obj.get("days") {
            None => 2,
            Some(value) => value.as_u64().filter(|n| (1..=7).contains(n)).ok_or(WeatherError::Invalid)? as u8,
        };
        let place = match obj.get("place") {
            Some(value) => Some(value.as_str().ok_or(WeatherError::Invalid)?.to_owned()),
            None => crate::services::settings::get_location(state).map_err(|_| WeatherError::Unavailable)?,
        };
        Ok(place.map(|place| (place, days)))
    }

    async fn weather_get(request: &Value, state: &Path) -> Value {
        use crate::services::weather::{Weather, WeatherError};
        static WEATHER: std::sync::OnceLock<Result<Weather, WeatherError>> = std::sync::OnceLock::new();
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let result = match weather_parameters(request, state) {
            Ok(None) => return serde_json::json!({"id":id,"ok":true,"needs_place":true}),
            Ok(Some((place, days))) => match WEATHER.get_or_init(Weather::new) {
                Ok(weather) => weather.report(&place, days).await,
                Err(_) => Err(WeatherError::Unavailable),
            },
            Err(error) => Err(error),
        };
        match result {
            Ok(report) => serde_json::json!({"id":id,"ok":true,"result":report}),
            Err(error) => {
                let code = match error { WeatherError::Invalid => "invalid", WeatherError::NotFound => "not_found", WeatherError::Unavailable => "unavailable" };
                serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":error.to_string()}})
            }
        }
    }

    #[cfg(test)]
    #[tokio::test]
    async fn weather_parameters_and_needs_place() {
        let dir = tempfile::tempdir().unwrap();
        let request = serde_json::json!({"id":1,"op":"weather.get"});
        assert_eq!(weather_get(&request, dir.path()).await, serde_json::json!({"id":1,"ok":true,"needs_place":true}));
        for days in [serde_json::json!(0), serde_json::json!(8), serde_json::json!(1.5)] {
            let response = weather_get(&serde_json::json!({"id":1,"op":"weather.get","days":days}), dir.path()).await;
            assert_eq!(response, serde_json::json!({"id":1,"ok":false,"error":{"code":"invalid","message":"invalid weather request"}}));
        }
        crate::services::settings::set_location(dir.path(), "Villa Ejemplo").unwrap();
        assert_eq!(weather_parameters(&request, dir.path()).unwrap(), Some(("Villa Ejemplo".into(), 2)));
        assert_eq!(weather_parameters(&serde_json::json!({"place":"Villa Ejemplo","days":7}), dir.path()).unwrap(), Some(("Villa Ejemplo".into(), 7)));
    }

    fn voice_devices(request: &Value, shared: &Shared) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        match shared.lock().ok().and_then(|guard| super::super::voice_ops::snapshot(&guard).ok()) {
            Some(snapshot) => serde_json::json!({"id":id,"ok":true,"devices":snapshot.devices,"groups":snapshot.groups}),
            None => serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"store unavailable"}}),
        }
    }

    #[test]
    fn voice_devices_returns_stored_group() {
        let store = Store::open_in_memory().unwrap();
        let group = crate::services::voice_groups::put(&store, None, "Kitchen", &[], "operator", 1).unwrap();
        let shared: Shared = Arc::new(Mutex::new((store, Default::default(), Default::default(), Default::default(),
            std::time::Duration::from_secs(1), Default::default(), std::time::Duration::from_secs(1), Default::default(),
            tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)));
        let op = serde_json::from_value::<Op>(serde_json::json!("voice_devices")).unwrap();
        assert!(brain_allowed(Some(op), &serde_json::json!({})));
        let response = voice_devices(&serde_json::json!({"id":1}), &shared);
        assert_eq!(response["ok"], true);
        assert_eq!(response["groups"][0]["id"], group.id);
        assert_eq!(response["groups"][0]["name"], "Kitchen");
    }

    fn quiet_get(request: &Value, shared: &Shared) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let invalid = || serde_json::json!({"id":id,"ok":false,
            "error":{"code":"invalid","message":"invalid quiet request"}});
        if request.as_object().is_none_or(|obj| {
            obj.keys().any(|key| !matches!(key.as_str(), "id" | "op" | "actor"))
        }) {
            return invalid();
        }
        quiet_response(id, quiet_state(shared))
    }

    fn quiet_response(id: Value, result: Result<Value, crate::services::ServiceError>) -> Value {
        match result {
            Ok(quiet) => serde_json::json!({"id":id,"ok":true,"quiet":quiet}),
            Err(error) => serde_json::json!({"id":id,"ok":false,
                "error":{"code":error.code,"message":error.message}}),
        }
    }

    fn quiet_state(shared: &Shared) -> Result<Value, crate::services::ServiceError> {
        use crate::daemon::quiet_ops;
        use crate::services::quiet::{self, Kind, Source, Target};
        (|| -> Result<Value, crate::services::ServiceError> {
            let guard = shared.lock().map_err(|_| crate::services::ServiceError {
                code: "internal".into(), message: "Almacenamiento no disponible".into(),
            })?;
            let (revision, config) = quiet_ops::load(&guard.0)?;
            let target = |target: &Target| -> String {
                match target {
                    Target::All => "all".into(),
                    Target::Kind(Kind::Terminal) => "terminals".into(),
                    Target::Kind(Kind::Desktop) => "computers".into(),
                    Target::Kind(Kind::Phone) => "phones".into(),
                    Target::Device(id) => id.clone(),
                }
            };
            let schedules: Vec<Value> = config.schedules.iter().map(|s| serde_json::json!({
                "id":s.id,"name":s.name,"days":s.days,"start":s.start,"end":s.end,
                "targets":s.devices.iter().map(&target).collect::<Vec<_>>(),"enabled":s.enabled
            })).collect();
            let manual: Vec<Value> = config.manual.iter().map(|r| {
                serde_json::json!({"target":target(&r.target),"on":r.on})
            }).collect();
            let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
            let devices: Vec<Value> = guard.0.list_nodes()?.into_iter().filter_map(|node| {
                let kind = quiet_ops::kind_of(&node)?;
                let status = quiet::status(&config, &node.id, kind, now);
                let (source, schedule) = match status.source {
                    Source::Manual => ("manual", None),
                    Source::Schedule(name) => ("schedule", Some(name)),
                    Source::None => ("none", None),
                };
                let kind = match kind {
                    Kind::Terminal => "terminal", Kind::Desktop => "computer", Kind::Phone => "phone",
                };
                Some(serde_json::json!({"id":node.id,"name":node.display_name,"kind":kind,
                    "active":status.active,"source":source,"schedule":schedule,
                    "until":status.until.map(|time| time.to_rfc3339())}))
            }).collect();
            Ok(serde_json::json!({"revision":revision,"tz":"Europe/Madrid",
                "schedules":schedules,"manual":manual,"devices":devices}))
        })()
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct QuietSetRequest {
        id: Value,
        op: String,
        actor: Option<String>,
        targets: Vec<String>,
        on: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct QuietScheduleInput {
        id: String,
        name: String,
        days: Vec<u8>,
        start: String,
        end: String,
        targets: Vec<String>,
        enabled: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct QuietSaveRequest {
        id: Value,
        op: String,
        actor: Option<String>,
        schedule: QuietScheduleInput,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct QuietRemoveRequest {
        id: Value,
        op: String,
        actor: Option<String>,
        schedule_id: String,
    }

    fn quiet_change(
        request: &Value,
        shared: &Shared,
        op: Op,
        origin: Option<&crate::services::turn_origin::TurnOrigin>,
    ) -> Value {
        use crate::daemon::quiet_ops;
        use crate::services::{quiet::QuietSchedule, ServiceError};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let invalid = || ServiceError {
            code: "invalid".into(), message: "invalid quiet request".into(),
        };
        let actor = |supplied: Option<String>| {
            origin.map(|o| o.actor_id.clone()).or(supplied).unwrap_or_else(|| "operator".into())
        };
        let result = (|| -> Result<(), ServiceError> {
            let mut guard = shared.lock().map_err(|_| ServiceError {
                code: "internal".into(), message: "Almacenamiento no disponible".into(),
            })?;
            let time = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
            let result = match op {
                Op::QuietSet => {
                    let r: QuietSetRequest = serde_json::from_value(request.clone())
                        .map_err(|_| invalid())?;
                    let _ = (r.id, r.op);
                    let targets: Vec<_> = r.targets.iter().map(|t| quiet_ops::parse_target(t))
                        .collect();
                    quiet_ops::set_manual(&guard.0, &targets, r.on, &actor(r.actor), time)
                }
                Op::QuietScheduleSave => {
                    let r: QuietSaveRequest = serde_json::from_value(request.clone())
                        .map_err(|_| invalid())?;
                    let _ = (r.id, r.op);
                    let s = r.schedule;
                    let schedule = QuietSchedule {
                        id: s.id, name: s.name, days: s.days, start: s.start, end: s.end,
                        devices: s.targets.iter().map(|t| quiet_ops::parse_target(t)).collect(),
                        enabled: s.enabled,
                    };
                    quiet_ops::save_schedule(&guard.0, schedule, &actor(r.actor), time).map(|_| ())
                }
                Op::QuietScheduleRemove => {
                    let r: QuietRemoveRequest = serde_json::from_value(request.clone())
                        .map_err(|_| invalid())?;
                    let _ = (r.id, r.op);
                    quiet_ops::remove_schedule(&guard.0, &r.schedule_id, &actor(r.actor), time)
                }
                _ => Err(invalid()),
            };
            if result.is_ok() {
                quiet_ops::notify_change();
                quiet_ops::broadcast(&mut guard, time);
            }
            result
        })();
        quiet_response(id, result.and_then(|_| quiet_state(shared)))
    }

    #[cfg(test)]
    #[tokio::test]
    async fn desktop_poison_does_not_prevent_approval_deny_or_node_revoke() {
        let store = Store::open_in_memory().unwrap();
        store.insert_node(&storage::Node {
            id: "phone".into(), display_name: "phone".into(), parent_id: None,
            os: "linux".into(), user: "u".into(), host: "h".into(), fingerprint: "f".into(),
            role: Role::Control, status: NodeStatus::Online, bound_at: 0, last_seen: None,
            client_version: None, inventory_json: None,
        }).unwrap();
        store.set_setting("approvals.device.phone", "1").unwrap();
        let shared: Shared = Arc::new(Mutex::new((store, Default::default(), Default::default(),
            Default::default(), std::time::Duration::from_secs(1), Default::default(),
            std::time::Duration::from_secs(1), Default::default(),
            tokio::sync::broadcast::channel(4).0, tokio::sync::mpsc::channel(4).0)));
        let desktop = Arc::new(Mutex::new(DesktopState::default()));
        let poison = desktop.clone();
        let _ = std::thread::spawn(move || { let _guard = poison.lock().unwrap(); panic!("poison"); }).join();
        let response = approvals_request(&serde_json::json!({"action":"deny","node":"phone"}),
            &shared, &desktop);
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(shared.lock().unwrap().0.get_setting("approvals.device.phone").unwrap().as_deref(), Some("0"));
        let pairing = PairingState {
            pwa: Default::default(),
            store: Mutex::new(Store::open_in_memory().unwrap()),
            ca: nova_pki::Ca::generate(now()).unwrap(),
            state_dir: None,
            presented: None,
            config: PairingConfig::new(Vec::new()),
            cert_expiry_wake: Arc::new(tokio::sync::Notify::new()),
            slot: Mutex::new(None),
            approving: Arc::new(Mutex::new(std::collections::HashSet::new())),
        };
        let request = serde_json::from_value(serde_json::json!({"id":1,"op":"node.revoke",
            "node_id":"phone"})).unwrap();
        let response = respond(request, &shared, &pairing, &desktop).await;
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(shared.lock().unwrap().0.get_node("phone").unwrap().status, NodeStatus::Revoked);
    }

    fn pwa_code_request(request: &Value, shared: &Shared, pairing: &PairingState) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let fail = |code: &str, message: &str| {
            serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})
        };
        if request["actor"].as_str().unwrap_or("operator") != "operator" {
            return fail("forbidden", "Solo el operador puede crear un código de vinculación.");
        }
        let result = create_pwa_code(pairing, || {
            let audit = storage::NewAuditEntry {
                ts: now(), actor: "operator".into(), action: "pwa.code".into(),
                target_node: None, params_json: "{}".into(), outcome: "ok".into(),
            };
            shared.lock().map(|guard| guard.0.append_audit(&audit).is_ok()).unwrap_or(false)
        });
        match result {
            Ok((code, origin)) => serde_json::json!({"id":id,"ok":true,"code":code,
                "expires_in":600,"origin":origin}),
            Err((kind, message)) => fail(kind, message),
        }
    }

    pub(crate) fn create_pwa_code(pairing: &PairingState, audit: impl FnOnce() -> bool)
        -> Result<(String, String), (&'static str, &'static str)> {
        let slot = pairing.pwa.lock().unwrap_or_else(|error| error.into_inner());
        let pwa = slot.as_ref().ok_or(("unavailable", "La PWA no está activada en este Nova."))?;
        let code = pwa.create().ok_or(("internal", "No se pudo crear el código de vinculación."))?;
        if !audit() {
            pwa.cancel();
            return Err(("internal", "No se pudo registrar la auditoría."));
        }
        Ok((code, pwa.origin().to_owned()))
    }

    fn approvals_request(request: &Value, shared: &Shared, desktop: &Arc<Mutex<DesktopState>>) -> Value {
        use crate::services::secret_store::Destination;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let fail = |code: &str, message: &str| serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}});
        if request["actor"].as_str().unwrap_or("operator") != "operator" { return fail("forbidden", "Solo el operador puede cambiar las aprobaciones"); }
        let action = request["action"].as_str().unwrap_or("");
        let mut desktop_guard = if action == "deny" {
            Some(desktop.lock().unwrap_or_else(|error| error.into_inner()))
        } else { None };
        let guard = match shared.lock() { Ok(guard) => guard, Err(_) => return fail("internal", "Almacenamiento no disponible") };
        let result = guard.0.transaction(|store| -> storage::Result<Value> {
            match action {
                "devices" => {
                    let devices: Vec<Value> = store.list_nodes_by_role(Role::Control)?.iter().map(|node| serde_json::json!({"id":node.id,"name":node.display_name,"approved":crate::services::approvals::may_approve(store, &node.id)})).collect();
                    Ok(serde_json::json!({"devices":devices}))
                }
                "allow" | "deny" => {
                    let node = request["node"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| storage::Error::InvalidState("Falta el dispositivo".into()))?;
                    let device = store.get_node(node)?;
                    if device.role != Role::Control || device.status == NodeStatus::Revoked || (action == "allow" && device.os.eq_ignore_ascii_case("esp32")) { return Err(storage::Error::InvalidState("Dispositivo no disponible".into())); }
                    store.set_setting(&format!("approvals.device.{node}"), if action == "allow" { "1" } else { "0" })?;
                    store.append_audit(&storage::NewAuditEntry { ts:now(), actor:"operator".into(), action:format!("approvals.{action}"), target_node:Some(node.into()), params_json:"{}".into(), outcome:"ok".into() })?;
                    Ok(serde_json::json!({"node":node,"approved":action == "allow"}))
                }
                "home_assistant" => {
                    if let Some(origin) = request.get("origin") {
                        let origin = origin.as_str().ok_or_else(|| storage::Error::InvalidState("Destino inválido".into()))?;
                        let origin = if origin == "off" { String::new() } else { Destination::parse(origin).map_err(storage::Error::InvalidState)?.to_string() };
                        store.set_setting("approvals.home_assistant", &origin)?;
                        store.append_audit(&storage::NewAuditEntry { ts:now(), actor:"operator".into(), action:"approvals.home_assistant".into(), target_node:None, params_json:serde_json::json!({"origin":origin}).to_string(), outcome:"ok".into() })?;
                    }
                    let origin = store.get_setting("approvals.home_assistant")?.filter(|s| !s.is_empty());
                    Ok(serde_json::json!({"origin":origin}))
                }
                _ => Err(storage::Error::InvalidState("Acción desconocida".into())),
            }
        });
        drop(guard);
        if result.is_ok() && action == "deny" {
            if let (Some(state), Some(node)) = (desktop_guard.as_mut(), request["node"].as_str()) {
                state.revoke_device_permissions(node);
            }
        }
        match result {
            Ok(mut value) => { value["id"] = id; value["ok"] = true.into(); value }
            Err(storage::Error::InvalidState(message)) => fail("invalid", &message),
            Err(storage::Error::NotFound { .. }) => fail("not_found", "Dispositivo no encontrado"),
            Err(_) => fail("internal", "Error de almacenamiento"),
        }
    }

    fn attention_request(request: &Value, shared: &Shared) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        use crate::services::{attention, Actor, ServiceError};
        if shared.lock().is_err() {
            return serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"store unavailable"}});
        }
        let action = request["action"].as_str().unwrap_or("");
        let result: Result<Value, ServiceError> = (|| match action {
            "list" => {
                let all = match request.get("all") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| storage::Error::InvalidState("invalid all".into()))?,
                };
                let result = attention::list(shared, all)?;
                Ok(serde_json::json!({"id":id,"ok":true,"items":result["items"],"counts":result["counts"]}))
            }
            "resolve" | "dismiss" => {
                let item_id = request
                    .get("attention_id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| storage::Error::InvalidState("missing attention id".into()))?;
                let note = match request.get("note") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_str()
                            .ok_or_else(|| storage::Error::InvalidState("invalid note".into()))?,
                    ),
                };
                let actor = Actor::from_operator(request["actor"].as_str());
                let resolution = if action == "resolve" {
                    "resolved"
                } else {
                    "dismissed"
                };
                let item = attention::update(shared, &actor, item_id, resolution, note)?;
                Ok(serde_json::json!({"id":id,"ok":true,"item":item}))
            }
            _ => Err(storage::Error::InvalidState("invalid attention action".into()).into()),
        })();
        match result {
            Ok(value) => value,
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
            }
        }
    }

    fn read_speech_wav(path: &str) -> Result<crate::services::speech::Pcm, crate::services::ServiceError> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        let invalid = || crate::services::ServiceError { code: "invalid".into(), message: "invalid or oversized WAV (expected PCM16 mono 8–48 kHz, at most 30 seconds)".into() };
        const LIMIT: u64 = 3_000_000;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path).map_err(|_| invalid())?;
        let metadata = file.metadata().map_err(|_| invalid())?;
        if !metadata.is_file() || metadata.len() > LIMIT { return Err(invalid()); }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| invalid())?;
        if bytes.len() > LIMIT as usize || bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" { return Err(invalid()); }
        let riff_len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        if riff_len.checked_add(8) != Some(bytes.len()) { return Err(invalid()); }
        let mut pos = 12usize;
        let mut rate = None;
        let mut data = None;
        while pos < bytes.len() {
            if bytes.len() - pos < 8 { return Err(invalid()); }
            let kind = &bytes[pos..pos+4];
            let len = u32::from_le_bytes(bytes[pos+4..pos+8].try_into().unwrap()) as usize;
            let start = pos + 8;
            let end = start.checked_add(len).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
            if kind == b"fmt " {
                if rate.is_some() || len < 16 { return Err(invalid()); }
                let f = &bytes[start..end];
                let r = u32::from_le_bytes(f[4..8].try_into().unwrap());
                if u16::from_le_bytes([f[0], f[1]]) != 1 || u16::from_le_bytes([f[2], f[3]]) != 1 || !(8000..=48000).contains(&r) || u16::from_le_bytes([f[12], f[13]]) != 2 || u16::from_le_bytes([f[14], f[15]]) != 16 { return Err(invalid()); }
                rate = Some(r);
            } else if kind == b"data" {
                if data.is_some() || len % 2 != 0 { return Err(invalid()); }
                data = Some(&bytes[start..end]);
            }
            pos = end.checked_add(len % 2).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
        }
        let rate = rate.ok_or_else(invalid)?;
        let data = data.ok_or_else(invalid)?;
        if data.len() > rate as usize * 30 * 2 { return Err(invalid()); }
        let samples: Vec<i16> = data.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect();
        Ok(crate::services::speech::Pcm { rate: 16000, samples: crate::services::speech::resample::resample_s16(&samples, rate, 16000) })
    }

    async fn speech_request(
        request: Value,
        speech: &crate::services::speech::SpeechService,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        use crate::services::ServiceError;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let invalid = |message: &str| ServiceError { code: "invalid".into(), message: message.into() };
        let operation = async {
            let language = match request.get("language") { None | Some(Value::Null) => None, Some(Value::String(s)) if s == "es" || s == "en" => Some(s.as_str()), _ => return Err(invalid("invalid language")) };
            match request["action"].as_str() {
                Some("stt") => {
                    let path = request["path"].as_str().ok_or_else(|| invalid("missing path"))?;
                    let pcm = read_speech_wav(path)?;
                    let text = speech.stt.transcribe(&pcm, language).await?.text;
                    Ok(vec![serde_json::json!({"id":id,"event":"transcript","text":text})])
                }
                Some("tts") => {
                    let text = request["text"].as_str().ok_or_else(|| invalid("missing text"))?;
                    let voice = match request.get("voice") { None | Some(Value::Null) => None, Some(Value::String(s)) => Some(s.as_str()), _ => return Err(invalid("invalid voice")) };
                    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                    let synthesize = speech.tts.synthesize_stream(text, language, voice, tx);
                    tokio::pin!(synthesize);
                    let mut result = None;
                    loop {
                        tokio::select! {
                            biased;
                            chunk = rx.recv() => match chunk {
                                Some(pcm) => {
                                    if pcm.samples.is_empty() {
                                        write_json(writer, &serde_json::json!({"id":id,"event":"audio","rate":pcm.rate,"data":""})).await.map_err(|e| invalid(&e.to_string()))?;
                                    }
                                    for chunk in pcm.samples.chunks(1152) {
                                        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                                        write_json(writer, &serde_json::json!({"id":id,"event":"audio","rate":pcm.rate,"data":STANDARD.encode(bytes)})).await.map_err(|e| invalid(&e.to_string()))?;
                                    }
                                }
                                None => break,
                            },
                            done = &mut synthesize, if result.is_none() => { result = Some(done); }
                        }
                    }
                    result.expect("producer must finish before channel closes")?;
                    Ok(Vec::new())
                }
                _ => Err(invalid("invalid speech action")),
            }
        };
        let result = tokio::select! { _ = shutdown.changed() => return, result = operation => result };
        match result {
            Ok(events) => {
                for event in events { if write_json(writer, &event).await.is_err() { return; } }
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":true,"event":"done"})).await;
            }
            Err(error) => {
                eprintln!("operator speech id={} action={:?} code={}", id, request["action"].as_str().unwrap_or("<invalid>"), error.code);
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})).await;
            }
        }
    }

    #[test]
    fn speech_action_log_escapes_newlines() {
        const CHILD: &str = "NOVA_SPEECH_ACTION_LOG_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let (stream, _peer) = UnixStream::pair().unwrap();
                let (_, mut writer) = stream.into_split();
                let (_tx, mut shutdown) = watch::channel(false);
                let speech = crate::services::speech::SpeechService::new(Default::default());
                speech_request(serde_json::json!({"id":1,"action":"bad\nforged"}), &speech, &mut writer, &mut shutdown).await;
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon::operator::server::speech_action_log_escapes_newlines", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "operator speech id=1 action=\"bad\\nforged\" code=invalid\n");
    }

    async fn brain_ask(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
        client: Option<crate::brain::client::BrainClient>,
        status: crate::brain::supervisor::BrainStatus,
    ) {
        use crate::services::{
            brain::{self, BrainEvent},
            Actor,
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let message = request["message"].as_str().unwrap_or("");
        let timeout = request
            .get("timeout_secs")
            .map(|value| value.as_u64().unwrap_or(0));
        let actor = Actor::from_operator(request["actor"].as_str());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let ask = brain::ask(shared, client, status, &actor, message, timeout, tx, cancel_rx);
        tokio::pin!(ask);
        let mut cancel = Some(cancel_tx);
        let result = loop {
            tokio::select! {
                biased;
                _ = shutdown.changed(), if cancel.is_some() => { let _ = cancel.take().unwrap().send(()); }
                Some(event) = rx.recv(), if cancel.is_some() => {
                    let event = match event {
                        BrainEvent::Tool { name } => serde_json::json!({"id":id,"event":"tool","name":name}),
                        BrainEvent::Text { delta } => serde_json::json!({"id":id,"event":"text","delta":delta}),
                    };
                    if write_json(writer, &event).await.is_err() { let _ = cancel.take().unwrap().send(()); }
                }
                result = &mut ask => break result,
            }
        };
        while let Ok(event) = rx.try_recv() {
            let event = match event {
                BrainEvent::Tool { name } => {
                    serde_json::json!({"id":id,"event":"tool","name":name})
                }
                BrainEvent::Text { delta } => {
                    serde_json::json!({"id":id,"event":"text","delta":delta})
                }
            };
            let _ = write_json(writer, &event).await;
        }
        let response = match result {
            Ok(answer) => {
                serde_json::json!({"id":id,"ok":true,"event":"answer","text":answer.text,"aborted":answer.aborted})
            }
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
            }
        };
        let _ = write_json(writer, &response).await;
    }

    async fn session_request(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        use crate::services::{sessions, Actor};
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let node = request["node"].as_str().unwrap_or("");
        let action = request["action"].as_str().unwrap_or("");
        let actor = Actor::from_operator(request["actor"].as_str());
        let result = tokio::select! {
            _ = shutdown.changed() => return,
            result = sessions::request(shared, &actor, node, action, &request) => result,
        };
        let response = match result {
            Ok(value) => serde_json::json!({"id":id,"ok":true,"result":value}),
            Err(error) => {
                serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
            }
        };
        let _ = write_json(writer, &response).await;
    }

    async fn fs_request(
        request: Value,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let (Some(node), Some(path)) = (request["node"].as_str(), request["path"].as_str()) else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing node or path"}})).await;
            return;
        };
        let message = match request["action"].as_str() {
            Some("list") => Message::FsList(FsList { path: path.into() }),
            Some("stat") => Message::FsStat(FsStat { path: path.into() }),
            Some("read") => {
                let (Some(offset), Some(length)) =
                    (request["offset"].as_u64(), request["length"].as_u64())
                else {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing or invalid offset or length"}})).await;
                    return;
                };
                Message::FsRead(FsRead {
                    path: path.into(),
                    offset,
                    length,
                })
            }
            Some("write") => {
                let (Some(transfer), Some(seq), Some(data), Some(last)) = (
                    request["transfer"].as_str().filter(|s| !s.is_empty()),
                    request["seq"].as_u64(),
                    request["data_base64"].as_str(),
                    request["last"].as_bool(),
                ) else {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing or invalid write fields"}})).await;
                    return;
                };
                let write_mode = match request["write_mode"].as_str() {
                    Some("create") => WriteMode::Create,
                    Some("overwrite") => WriteMode::Overwrite,
                    _ => {
                        let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"invalid write mode"}})).await;
                        return;
                    }
                };
                Message::FsWrite(FsWrite {
                    path: path.into(),
                    data: data.into(),
                    seq,
                    last,
                    transfer: (seq != 0).then(|| transfer.to_owned()),
                    unix_mode: None,
                    write_mode,
                })
            }
            _ => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"unsupported","message":"unsupported fs action"}})).await;
                return;
            }
        };
        let kind = message.type_name().to_owned();
        // The node identifies a transfer by the first (seq 0) envelope's id.
        let first_transfer = match &message {
            Message::FsWrite(write) if write.seq == 0 => request["transfer"].as_str(),
            _ => None,
        };
        let task_id = if let Some(transfer) = first_transfer {
            transfer.to_owned()
        } else {
            let mut random = [0u8; 16];
            if getrandom::fill(&mut random).is_err() {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"task id generation failed"}})).await;
                return;
            }
            random.iter().map(|b| format!("{b:02x}")).collect()
        };
        let mut envelope = Envelope::new(task_id.clone(), node.to_owned(), None, message);
        if matches!(&envelope.message, Message::FsWrite(write) if crate::daemon::is_chunked(write))
        {
            envelope.crit = Some(vec!["last".into(), "transfer".into()]);
        }
        let result = dispatch(
            shared,
            DispatchRequest {
                task_id,
                node_id: node.into(),
                kind,
                request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
                queue_ttl_secs: None,
            },
            envelope,
            request["actor"].as_str().unwrap_or("operator"),
        )
        .await;
        let mut subscriber = match result {
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await;
                    return;
                }
                _ => result.subscriber,
            },
            Err(error) => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error.to_string()}})).await;
                return;
            }
        };
        let Some(subscriber) = &mut subscriber else {
            return;
        };
        let mut entries = Vec::new();
        let mut read_data = Vec::new();
        let mut read_seq = 0u64;
        let response = loop {
            let message = tokio::select! {
                _ = shutdown.changed() => return,
                message = subscriber.recv() => message,
            };
            match message.map(|e| e.message) {
                Some(Message::FsStatResult(stat)) if request["action"] == "stat" => {
                    break serde_json::json!({"id":id,"ok":true,"stat":stat});
                }
                Some(Message::FsResult(result)) if request["action"] == "read" => {
                    let chunk = result
                        .data
                        .as_deref()
                        .and_then(|data| STANDARD.decode(data).ok());
                    let Some(chunk) = chunk.filter(|chunk| {
                        result.seq == read_seq
                            && (read_data.len() as u64).saturating_add(chunk.len() as u64)
                                <= request["length"].as_u64().unwrap_or(0)
                    }) else {
                        break serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"invalid read result"}});
                    };
                    read_data.extend(chunk);
                    read_seq += 1;
                    if result.last {
                        break serde_json::json!({"id":id,"ok":true,"data_base64":STANDARD.encode(&read_data)});
                    }
                }
                Some(Message::FsResult(result)) if result.last && request["action"] == "write" => {
                    break serde_json::json!({"id":id,"ok":true,"seq":result.seq,"last":result.last});
                }
                Some(Message::FsResult(result)) if request["action"] == "list" => {
                    entries.extend(result.entries.unwrap_or_default().into_iter().map(|e| serde_json::json!({"name":e.name,"kind":e.kind,"size":e.size,"mtime":e.mtime_ms})));
                    if result.last {
                        break serde_json::json!({"id":id,"ok":true,"entries":entries});
                    }
                }
                Some(Message::Error(error)) => {
                    break serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}})
                }
                None => {
                    break serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"subscriber closed without result"}})
                }
                _ => continue,
            }
        };
        let _ = write_json(writer, &response).await;
    }

    async fn exec(
        request: OperatorExec,
        shared: &Shared,
        writer: &mut tokio::net::unix::OwnedWriteHalf,
        shutdown: &mut watch::Receiver<bool>,
    ) {
        let id = request.id;
        let Some(node) = request.node else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing node"}})).await;
            return;
        };
        let Some(mut argv) = request.argv.filter(|a| !a.is_empty()) else {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":"missing argv"}})).await;
            return;
        };
        let mut random = [0u8; 16];
        if getrandom::fill(&mut random).is_err() {
            let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"task id generation failed"}})).await;
            return;
        }
        let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let envelope = Envelope::new(
            task_id.clone(),
            node.clone(),
            None,
            Message::ExecRequest(ExecRequest {
                command: ExecCommand::Argv {
                    program: argv.remove(0),
                    args: argv,
                },
                cwd: request.cwd,
                env: Default::default(),
                stdin: false,
                timeout_secs: request.timeout_secs,
                max_output_bytes: None,
            }),
        );
        let dispatch_request = DispatchRequest {
            task_id,
            node_id: node,
            kind: "exec.request".into(),
            request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
            queue_ttl_secs: request.queue_ttl_secs,
        };
        let result = dispatch(
            shared,
            dispatch_request,
            envelope,
            request.actor.as_deref().unwrap_or("operator"),
        )
        .await;
        let (event, mut subscriber) = match result {
            Ok(result) => match result.outcome {
                Dispatch::Rejected { code, message } => {
                    let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":code,"message":message}})).await;
                    return;
                }
                Dispatch::Deliver(_) => ("accepted", result.subscriber),
                Dispatch::Queued(_) => ("queued", result.subscriber),
            },
            Err(error) => {
                let _ = write_json(writer, &serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":error.to_string()}})).await;
                return;
            }
        };
        if write_json(writer, &serde_json::json!({"id":id,"event":event}))
            .await
            .is_err()
        {
            return;
        }
        let Some(subscriber) = &mut subscriber else {
            return;
        };
        loop {
            let message = tokio::select! {
                _ = shutdown.changed() => return,
                message = subscriber.recv() => message,
            };
            let (response, terminal) = match message.map(|e| e.message) {
                Some(Message::ExecStream(stream)) => {
                    let name = match stream.stream {
                        StreamKind::Stdout => "stdout",
                        StreamKind::Stderr => "stderr",
                        StreamKind::Unknown => continue,
                    };
                    match STANDARD.decode(stream.chunk) {
                        Ok(bytes) => (
                            serde_json::json!({"id":id,"event":name,"data":String::from_utf8_lossy(&bytes)}),
                            false,
                        ),
                        Err(error) => (
                            serde_json::json!({"id":id,"ok":false,"error":{"code":"invalid","message":error.to_string()}}),
                            true,
                        ),
                    }
                }
                Some(Message::ExecResult(result)) => (
                    serde_json::json!({"id":id,"ok":true,"event":"exit","code":result.exit_code,"timed_out":result.timed_out,"cancelled":result.cancelled}),
                    true,
                ),
                Some(Message::Error(error)) => (
                    serde_json::json!({"id":id,"ok":false,"error":{"code":error.code,"message":error.message}}),
                    true,
                ),
                None => (
                    serde_json::json!({"id":id,"ok":false,"error":{"code":"internal","message":"subscriber closed without result"}}),
                    true,
                ),
                _ => continue,
            };
            if write_json(writer, &response).await.is_err() || terminal {
                return;
            }
        }
    }

    fn pending_node(n: crate::storage::PendingNode) -> PendingNode {
        PendingNode {
            id: n.id,
            parent: n.parent_id,
            name: n.name,
            address: n.address,
            os: n.os,
            user: n.user,
            fingerprint: n.fingerprint,
            app: n.app.as_str().into(),
            expires_at: n.expires_at,
        }
    }
    fn failure(id: Value, code: &str, message: &str) -> Response {
        Response {
            id,
            ok: false,
            nodes: None,
            rotation: None,
            pending: None,
            pending_node: None,
            node: None,
            inventory: None,
            updated_at: None,
            error: Some(OperatorError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
    pub(crate) fn revoke_device(
        shared: &Shared,
        state: &PairingState,
        desktop: &Arc<Mutex<DesktopState>>,
        node_id: &str,
        web: Option<(&str, std::net::IpAddr, &str)>,
    ) -> storage::Result<bool> {
        let mut desktop_guard = desktop.lock().unwrap_or_else(|error| error.into_inner());
        let mut guard = shared.lock().map_err(|_| {
            storage::Error::InvalidState("store unavailable".into())
        })?;
        let result = guard.0.transaction(|store| {
            let node = store.get_node(node_id)?;
            if let Some((_, _, name)) = web {
                if node.display_name != name {
                    return Err(storage::Error::InvalidState("name mismatch".into()));
                }
                if node.status == NodeStatus::Revoked {
                    return Ok(None);
                }
            }
            let mut failed = Vec::new();
            let at = now();
            let mut ids = vec![node_id.to_owned()];
            ids.extend(store.list_nodes()?.into_iter().filter_map(|node| {
                (node.parent_id.as_deref() == Some(node_id)).then_some(node.id)
            }));
            for id in &ids {
                for cert in store.list_certificates(id)? {
                    if cert.revoked_at.is_none() {
                        store.revoke_certificate(&cert.serial, at, "operator")?;
                    }
                }
                store.set_node_status(id, NodeStatus::Revoked)?;
                if store.get_node(id)?.parent_id.is_some() {
                    let tasks = store.running_interactive_task_ids(id)?;
                    crate::runtime::Runtime::new(store).requeue_undelivered(id, &tasks, at)?;
                    failed.extend(tasks);
                }
                if web.is_none() || id != node_id {
                    let actor = web.map_or_else(|| "operator".to_owned(),
                        |(user, _, _)| format!("web:{user}"));
                    store.append_audit(&storage::NewAuditEntry {
                        ts: at, actor, action: "node.revoke".into(),
                        target_node: Some(id.clone()), params_json: "{}".into(),
                        outcome: "ok".into(),
                    })?;
                }
            }
            if let Some((user, peer, _)) = web {
                store.append_audit(&storage::NewAuditEntry {
                    ts: at, actor: format!("web:{user}"), action: "web.revoke".into(),
                    target_node: Some(node_id.to_owned()),
                    params_json: serde_json::json!({"address":peer.to_string()}).to_string(),
                    outcome: "ok".into(),
                })?;
            }
            Ok(Some((failed, ids)))
        })?;
        let Some((failed, ids)) = result else { return Ok(false) };
        for id in &ids {
            if let Err(error) = crate::services::voice_groups::forget_device(&guard.0, id, now()) {
                eprintln!("operator: voice cleanup for {id}: {error}");
            }
        }
        state.cert_expiry_wake.notify_one();
        for task in failed {
            crate::daemon::serve::close_subscriber(&mut guard.2, &task, "node revoked");
        }
        if let Some(session) = guard.1.get(node_id) {
            session.revoked.notify_one();
        }
        if let Some(control) = guard.7.get(node_id) {
            control.revoked.notify_one();
        }
        drop(guard);
        for id in ids {
            desktop_guard.revoke_device_permissions(&id);
        }
        Ok(true)
    }

    async fn respond(request: Request, shared: &Shared, state: &PairingState, desktop: &Arc<Mutex<DesktopState>>) -> Response {
        let op = serde_json::from_value::<Op>(Value::String(request.op.clone())).ok();
        if matches!(op, Some(Op::NodeAdd | Op::NodeApprove)) {
            let id = request.id;
            let mut response = Response {
                id: id.clone(),
                ok: true,
                nodes: None,
                rotation: None,
                pending: None,
                pending_node: None,
                node: None,
                inventory: None,
                updated_at: None,
                error: None,
            };
            let result = if op == Some(Op::NodeAdd) {
                let Some(address) = request.address else {
                    return failure(id, "invalid", "missing address");
                };
                let pairing = state.pairing();
                pairing.add(&address, now()).await.map(|p| {
                    response.pending_node = Some(pending_node(p));
                })
            } else {
                let Some(node_id) = request.node_id else {
                    return failure(id, "invalid", "missing node_id or fingerprint");
                };
                let child = match shared.lock() {
                    Ok(guard) => guard
                        .0
                        .transaction(|store| {
                            let pending = match store.get_pending(&node_id) {
                                Ok(p) if p.parent_id.is_some() => p,
                                Ok(_) | Err(storage::Error::NotFound { .. }) => return Ok(None),
                                Err(e) => return Err(e),
                            };
                            if request.fingerprint.is_some() {
                                return Err(storage::Error::InvalidState(
                                    "children are approved through their parent; no fingerprint"
                                        .into(),
                                ));
                            }
                            if request.role.as_deref().is_some_and(|role| {
                                serde_json::from_value::<OperatorRole>(Value::String(role.into()))
                                    .ok()
                                    != Some(OperatorRole::Node)
                            }) {
                                return Err(storage::Error::InvalidState(
                                    "child role must be node".into(),
                                ));
                            }
                            let parent = pending.parent_id.as_ref().expect("child parent");
                            if pending.expires_at <= now() {
                                return Err(storage::Error::Constraint(
                                    "pending child expired".into(),
                                ));
                            }
                            match store.exec_target(parent) {
                                Ok(_) => {}
                                Err(storage::Error::NotFound { .. }) => {
                                    return Err(storage::Error::Constraint(
                                        "parent must be an approved, non-revoked node".into(),
                                    ))
                                }
                                Err(e) => return Err(e),
                            }
                            let node = storage::Node {
                                id: pending.id.clone(),
                                display_name: pending.name,
                                parent_id: pending.parent_id.clone(),
                                os: pending.os,
                                user: pending.user,
                                host: pending.address,
                                fingerprint: pending.fingerprint,
                                role: Role::Node,
                                status: NodeStatus::Offline,
                                bound_at: now(),
                                last_seen: None,
                                client_version: None,
                                inventory_json: pending.inventory_json,
                            };
                            store.insert_node(&node)?;
                            if guard.1.get(parent).is_some_and(|session| {
                                !session.sender.is_closed() && session.announced.contains(&node_id)
                            }) {
                                crate::runtime::Runtime::new(store).mark_online(&node_id, now())?;
                            }
                            store.delete_pending(&node_id)?;
                            store.append_audit(&storage::NewAuditEntry {
                                ts: now(),
                                actor: "operator".into(),
                                action: "node.approve".into(),
                                target_node: Some(node_id.clone()),
                                params_json: serde_json::json!({"parent": parent}).to_string(),
                                outcome: "ok".into(),
                            })?;
                            Ok(Some(node))
                        })
                        .inspect(|result| {
                            if let Some(node) = result {
                                if let Some(session) = node
                                    .parent_id
                                    .as_ref()
                                    .and_then(|parent| guard.1.get(parent))
                                {
                                    if session.announced.contains(&node.id)
                                        && !session.sender.is_closed()
                                    {
                                        let _ = session.child_online.send(node.id.clone());
                                    }
                                }
                            }
                        }),
                    Err(_) => return failure(id, "internal", "store unavailable"),
                };
                match child {
                    Ok(Some(node)) => {
                        response.node = Some(ApprovedNode {
                            id: node.id,
                            role: node.role.as_str().into(),
                        });
                        return response;
                    }
                    Ok(None) => {}
                    Err(storage::Error::InvalidState(message)) => {
                        return failure(id, "invalid", &message)
                    }
                    Err(storage::Error::Constraint(message)) => {
                        return failure(id, "conflict", &message)
                    }
                    Err(e) => {
                        eprintln!("operator node.approve: {e}");
                        return failure(id, "internal", &e.to_string());
                    }
                }
                let Some(fingerprint) = request.fingerprint else {
                    return failure(id, "invalid", "missing node_id or fingerprint");
                };
                let role = match request.role {
                    None => None,
                    Some(role) => match serde_json::from_value::<OperatorRole>(Value::String(role))
                    {
                        Ok(OperatorRole::Node) => Some(Role::Node),
                        Ok(OperatorRole::Control) => Some(Role::Control),
                        Err(_) => return failure(id, "invalid", "invalid role"),
                    },
                };
                let issuer = match state.issuer(now()) {
                    Ok(issuer) => issuer,
                    Err(IssuerError::Changing) => {
                        return failure(
                            id, "busy", "El certificado está cambiando; vuelve a intentarlo",
                        );
                    }
                    Err(IssuerError::Unreadable) => {
                        return failure(id, "internal", "No se pudo leer el certificado");
                    }
                };
                let Some(_approval) = state.begin_approval(&node_id) else {
                    return failure(id, "conflict", "pairing already in progress");
                };
                let pairing = state.pairing_with(issuer.as_ref());
                pairing.approve(&node_id, &fingerprint, role, now()).await.map(|n| {
                    state.cert_expiry_wake.notify_one();
                    response.node = Some(ApprovedNode {
                        id: n.id,
                        role: n.role.as_str().into(),
                    });
                })
            };
            return match result {
                Ok(()) => response,
                Err(e) => {
                    let code = match &e {
                        PairingError::NotFound(_) => "not_found",
                        PairingError::Expired(_)
                        | PairingError::RoleMismatch { .. }
                        | PairingError::FingerprintChanged(_)
                        | PairingError::IssuedKeyMismatch(_)
                        | PairingError::CertificateChanged
                        | PairingError::Conflict(_)
                        | PairingError::BoundUnrecorded => "conflict",
                        PairingError::CertificateBusy => "busy",
                        PairingError::InvalidFingerprint => "invalid",
                        PairingError::Unreachable { .. } | PairingError::AddUnreachable { .. } => {
                            "offline"
                        }
                        PairingError::Pair(nova_pair::PairError::AlreadyBound) => "already_bound",
                        PairingError::Pair(
                            nova_pair::PairError::NotLan
                            | nova_pair::PairError::Rejected(_)
                            | nova_pair::PairError::BadBundle(_),
                        ) => "denied",
                        PairingError::Pair(nova_pair::PairError::Timeout(_)) => "timeout",
                        PairingError::Store(_) => {
                            eprintln!("operator {}: {e}", request.op);
                            "internal"
                        }
                        PairingError::Pair(_) | PairingError::Pki(_)
                        | PairingError::IssuerUnavailable => "internal",
                    };
                    failure(id, code, &e.to_string())
                }
            };
        }
        if op == Some(Op::NodeRevoke) {
            let Some(node_id) = request.node_id else {
                return failure(request.id, "invalid", "missing node_id");
            };
            match revoke_device(shared, state, desktop, &node_id, None) {
                Ok(_) => {
                    return Response {
                        id: request.id,
                        ok: true,
                        nodes: None,
                        rotation: None,
                        pending: None,
                        pending_node: None,
                        node: None,
                        inventory: None,
                        updated_at: None,
                        error: None,
                    };
                }
                Err(storage::Error::NotFound { .. }) => {
                    return failure(request.id, "not_found", &format!("unknown node {node_id}"))
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(request.id, "internal", &e.to_string());
                }
            }
        }
        if op == Some(Op::Inventory) {
            let Some(node) = request.node else {
                return failure(request.id, "invalid", "missing node");
            };
            let mut fresh = None;
            if request.refresh {
                let mut random = [0u8; 16];
                if getrandom::fill(&mut random).is_err() {
                    return failure(request.id, "internal", "task id generation failed");
                }
                let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                let envelope = Envelope::new(
                    task_id.clone(),
                    node.clone(),
                    None,
                    Message::InventoryRequest(InventoryRequest {}),
                );
                let result = dispatch(
                    shared,
                    DispatchRequest {
                        task_id: task_id.clone(),
                        node_id: node.clone(),
                        kind: "inventory.request".into(),
                        request_json: serde_json::to_string(&envelope).expect("serialize envelope"),
                        queue_ttl_secs: None,
                    },
                    envelope,
                    request.actor.as_deref().unwrap_or("operator"),
                )
                .await;
                let mut subscriber = match result {
                    Ok(result) => match result.outcome {
                        Dispatch::Rejected { code, message } => {
                            return failure(
                                request.id,
                                serde_json::to_value(code)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_owned))
                                    .as_deref()
                                    .unwrap_or("internal"),
                                &message,
                            )
                        }
                        _ => result.subscriber,
                    },
                    Err(error) => return failure(request.id, "internal", &error.to_string()),
                };
                let Some(subscriber) = &mut subscriber else {
                    return failure(request.id, "internal", "subscriber closed without result");
                };
                let timeout = match shared.lock() {
                    Ok(guard) => guard.6,
                    Err(_) => return failure(request.id, "internal", "store unavailable"),
                };
                let deadline = tokio::time::Instant::now() + timeout;
                loop {
                    let message = match tokio::time::timeout_at(deadline, subscriber.recv()).await {
                        Ok(message) => message,
                        Err(_) => {
                            let mut guard = match shared.lock() {
                                Ok(guard) => guard,
                                Err(_) => {
                                    return failure(request.id, "internal", "store unavailable")
                                }
                            };
                            let result = guard.0.get_task(&task_id).and_then(|task| {
                                if task.state != storage::TaskState::Running {
                                    return Ok(false);
                                }
                                crate::daemon::serve::fail_queued_request(
                                    &guard.0,
                                    &task,
                                    "inventory timeout",
                                )?;
                                Ok(true)
                            });
                            match result {
                                Ok(true) => {
                                    guard.2.remove(&task_id);
                                    return failure(
                                        request.id,
                                        "timeout",
                                        &format!("no inventory report from {node}"),
                                    );
                                }
                                Ok(false) => match subscriber.try_recv() {
                                    Ok(message) => Some(message),
                                    Err(_) => {
                                        return failure(
                                            request.id,
                                            "internal",
                                            "subscriber closed without result",
                                        )
                                    }
                                },
                                Err(error) => {
                                    return failure(request.id, "internal", &error.to_string())
                                }
                            }
                        }
                    };
                    match message.map(|e| e.message) {
                        Some(Message::InventoryReport(report)) => {
                            fresh = Some(serde_json::json!(report));
                            break;
                        }
                        Some(Message::Error(error)) => {
                            return failure(
                                request.id,
                                serde_json::to_value(error.code)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_owned))
                                    .as_deref()
                                    .unwrap_or("internal"),
                                &error.message,
                            )
                        }
                        None => {
                            return failure(
                                request.id,
                                "internal",
                                "subscriber closed without result",
                            )
                        }
                        _ => continue,
                    }
                }
            }
            let guard = match shared.lock() {
                Ok(guard) => guard,
                Err(e) => {
                    eprintln!("operator {} lock: {e}", request.op);
                    return failure(request.id, "internal", "store unavailable");
                }
            };
            let row = match guard.0.get_node(&node) {
                Ok(row) => row,
                Err(storage::Error::NotFound { .. }) => {
                    return failure(request.id, "not_found", &format!("unknown node {node}"))
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(request.id, "internal", &e.to_string());
                }
            };
            let Some(json) = row.inventory_json else {
                return failure(request.id, "not_found", &format!("no inventory for {node}"));
            };
            let inventory = match fresh.or_else(|| serde_json::from_str(&json).ok()) {
                Some(value) => value,
                None => return failure(request.id, "internal", "invalid stored inventory"),
            };
            let updated_at = match guard.0.inventory_updated_at(&node) {
                Ok(ts) => ts,
                Err(e) => return failure(request.id, "internal", &e.to_string()),
            };
            return Response {
                id: request.id,
                ok: true,
                nodes: None,
                rotation: None,
                pending: None,
                pending_node: None,
                node: None,
                inventory: Some(inventory),
                updated_at: Some(updated_at),
                error: None,
            };
        }
        if op != Some(Op::NodeList) {
            return failure(request.id, "unsupported", "unsupported operation");
        }
        let guard = match shared.lock() {
            Ok(guard) => guard,
            Err(e) => {
                eprintln!("operator {} lock: {e}", request.op);
                return failure(request.id, "internal", "store unavailable");
            }
        };
        let mut response = Response {
            id: request.id,
            ok: true,
            nodes: None,
            rotation: None,
            pending: None,
            pending_node: None,
            node: None,
            inventory: None,
            updated_at: None,
            error: None,
        };
        if request.pending {
            match guard.0.list_pending(now()) {
                Ok(rows) => response.pending = Some(rows.into_iter().map(pending_node).collect()),
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(response.id, "internal", &e.to_string());
                }
            }
        } else {
            if let Some(dir) = &state.state_dir {
                response.rotation = super::super::serve::rotation_status(dir, &guard, now())
                    .unwrap_or_else(|error| {
                        eprintln!("rotation status: {error}");
                        None
                    });
            }
            match guard.0.list_nodes() {
                Ok(rows) => {
                    response.nodes = Some(
                        rows.into_iter()
                            .map(|n| {
                                let os = n.inventory_json.as_deref().and_then(|json| {
                                    let inventory: Value = serde_json::from_str(json).ok()?;
                                    let os = inventory.get("os")?.as_str()?;
                                    let version = inventory
                                        .get("os_version")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    Some(if version.is_empty() {
                                        os.to_owned()
                                    } else {
                                        format!("{os} {version}")
                                    })
                                });
                                Node {
                                    id: n.id,
                                    parent: n.parent_id,
                                    role: n.role.as_str().into(),
                                    status: n.status.as_str().into(),
                                    last_seen: n.last_seen,
                                    os,
                                }
                            })
                            .collect(),
                    )
                }
                Err(e) => {
                    eprintln!("operator {}: {e}", request.op);
                    return failure(response.id, "internal", &e.to_string());
                }
            }
        }
        response
    }
}
#[cfg(unix)]
pub(super) use server::{bind, connection, create_pwa_code, revoke_device, Access, PairingState,
    PairSlot};
#[cfg(unix)]
pub(super) use super::desktop_ops::{desktop_answer, desktop_attention_answer, desktop_expiry_worker, desktop_stop, DesktopState};
