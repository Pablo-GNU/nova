use std::{path::Path, time::Duration};
use base64::{engine::general_purpose::STANDARD, Engine};
use nova_proto::{Envelope, FileChunk, FileDone, FilePartyKind, Message};
use crate::{runtime::{Dispatch, DispatchRequest}, services::{file_store::FileStore, office_preview}};
use sha2::{Digest, Sha256};
use super::serve::{dispatch, Shared};

async fn request(shared: &Shared, node: &str, message: Message,
    uncertain: Option<&std::sync::atomic::AtomicBool>) -> Result<Message, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let task_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let transfer = match &message {
        Message::FileOffer(value) => Some(value.transfer_id.clone()),
        Message::FileChunk(value) => Some(value.transfer_id.clone()),
        Message::FileDone(value) => Some(value.transfer_id.clone()),
        _ => None,
    };
    let kind = message.type_name().to_owned();
    let envelope = Envelope::new(task_id.clone(), node, None, message);
    let request = DispatchRequest { task_id, node_id:node.into(), kind, request_json:serde_json::to_string(&envelope).map_err(|e| e.to_string())?, queue_ttl_secs:None };
    let result = super::serve::dispatch_marked(shared, request, envelope, "core", uncertain)
        .await.map_err(|e| e.to_string())?;
    let mut subscriber = match (result.outcome, result.subscriber) { (Dispatch::Deliver(_), Some(rx)) => rx, _ => return Err("offline".into()) };
    match tokio::time::timeout(Duration::from_secs(30), subscriber.recv()).await {
        Ok(Some(reply)) => {
            let definitive = match &reply.message {
                Message::FileReject(value) => Some(&value.transfer_id) == transfer.as_ref(),
                Message::FileResult(value) => {
                    !value.ok && Some(&value.transfer_id) == transfer.as_ref()
                },
                _ => false,
            };
            if reply.node == node && definitive {
                if let Some(marker) = uncertain {
                    marker.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Ok(reply.message)
        },
        Ok(None) => Err("offline".into()), Err(_) => Err("timeout".into()),
    }
}

pub(crate) async fn session_destination(shared: &Shared, actor: &crate::services::Actor, node: &str, session: &str) -> Result<String, crate::services::ServiceError> {
    let invalid = |message: String| crate::services::ServiceError { code:"invalid".into(), message };
    if !nova_proto::valid_file_session(session) { return Err(invalid("Metadatos de archivo inválidos".into())); }
    let value = crate::services::sessions::request(shared, actor, node, "list", &serde_json::json!({})).await?;
    let list: nova_proto::SessionListResult = serde_json::from_value(value).map_err(|e| invalid(e.to_string()))?;
    let cwd = &list.sessions.iter().find(|item| item.id == session).ok_or_else(|| invalid("La sesión no existe en ese equipo".into()))?.cwd;
    if !nova_proto::valid_file_path(cwd) { return Err(invalid("Ruta de sesión inválida".into())); }
    let bytes = cwd.as_bytes();
    let separator = if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' { '\\' } else { '/' };
    let base = if separator == '\\' { cwd.trim_end_matches(['/', '\\']) } else { cwd.trim_end_matches('/') };
    let path = format!("{base}{separator}.nova{separator}recibidos{separator}");
    if !nova_proto::valid_file_path(&path) { return Err(invalid("Ruta de sesión inválida".into())); }
    Ok(path)
}

async fn wait_for_session_delivery<F>(delivery: F, wait: Duration, transfer_id: &str,
    uncertain: &std::sync::atomic::AtomicBool, terminated: &std::sync::atomic::AtomicBool,
    timed_out: &mut bool)
    -> Result<Option<String>, String>
where F: std::future::Future<Output = Result<Option<String>, String>> + Send + 'static {
    let task = tokio::spawn(delivery);
    tokio::time::timeout(wait, task).await.map_err(|_| {
        *timed_out = true;
        uncertain.store(true, std::sync::atomic::Ordering::Relaxed);
        format!("La entrega sigue en curso (transferencia {transfer_id})")
    })?.map_err(|error| {
        uncertain.store(true, std::sync::atomic::Ordering::Relaxed);
        terminated.store(true, std::sync::atomic::Ordering::Relaxed);
        format!("Error al entregar el archivo: {error}")
    })?
}

pub(crate) struct FileArgs<'a> {
    pub fetch: bool,
    pub path: &'a str,
    pub node: &'a str,
    pub destination: &'a str,
    pub session: Option<String>,
    pub dest_path: Option<String>,
    pub note: Option<String>,
}

pub(crate) fn parse_file(value: &serde_json::Value) -> Result<FileArgs<'_>, &'static str> {
    let fetch = match value["action"].as_str() {
        Some("send") => false,
        Some("fetch") => true,
        _ => return Err("Operación de archivo no disponible"),
    };
    let path = value["path"].as_str().filter(|s| !s.is_empty()).ok_or("Ruta inválida")?;
    if !fetch && Path::new(path).is_absolute() { return Err("Ruta fuera del espacio de Nova"); }
    if fetch && !nova_proto::valid_file_path(path) { return Err("Ruta inválida"); }
    let node = if fetch {
        value["node"].as_str().filter(|s| !s.is_empty()).ok_or("Nodo inválido")?
    } else { "" };
    if fetch && (value.get("session").is_some() || value.get("note").is_some()) {
        return Err("Metadatos de sesión inválidos");
    }
    let session = if fetch { None } else { match value.get("session") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) if nova_proto::valid_file_session(s) => Some(s.clone()),
        _ => return Err("Sesión inválida"),
    }};
    let dest_path = if session.is_some() { None } else { match value.get("dest_path") {
        None => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        _ => return Err("Ruta de destino inválida"),
    }};
    let note = if fetch { None } else { match value.get("note") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) if nova_proto::valid_file_note(s) => Some(s.clone()),
        _ => return Err("Nota inválida"),
    }};
    if note.is_some() && session.is_none() { return Err("La nota requiere una sesión"); }
    let destination = value["to"].as_str().ok_or("Destino inválido")?;
    if !(fetch && destination == "nova") && destination != "control"
        && !destination.strip_prefix("control:").is_some_and(|id| !id.is_empty())
        && !destination.strip_prefix("node:").is_some_and(|id| !id.is_empty()) {
        return Err("Destino inválido");
    }
    Ok(FileArgs { fetch, path, node, destination, session, dest_path, note })
}

pub(crate) async fn operator_send(shared: &Shared, state_dir: &Path, value: &serde_json::Value) -> serde_json::Value {
    operator_send_with_wait(shared, state_dir, value, Duration::from_secs(120), None).await
}

pub(crate) async fn approved_send(shared: &Shared, state_dir: &Path, value: &serde_json::Value,
    expected: Option<String>) -> serde_json::Value
{
    operator_send_with_wait(shared, state_dir, value, Duration::from_secs(120), expected).await
}

pub(crate) async fn operator_send_with_wait(shared: &Shared, state_dir: &Path,
    value: &serde_json::Value, wait: Duration, expected_sha256: Option<String>) -> serde_json::Value
{
    use nova_proto::FileParty;
    use serde_json::json;
    let id = value.get("id").cloned().unwrap_or_default();
    let fail = |message: &str| json!({"id":id,"ok":false,"error":{"code":"invalid","message":message}});
    let FileArgs { fetch, path, node, destination, session, mut dest_path, note } =
        match parse_file(value) { Ok(args) => args, Err(error) => return fail(error) };
    let destinations: Vec<FileParty> = if fetch && destination == "nova" {
        vec![FileParty { kind:FilePartyKind::Core,id:None }]
    } else if destination == "control" {
        let guard = match shared.lock() { Ok(guard) => guard, Err(_) => return fail("Almacenamiento no disponible") };
        let mut ids: Vec<_> = guard.7.iter().filter(|(id, entry)| {
            !entry.sender.is_closed() && guard.0.get_node(id)
                .is_ok_and(|node| !node.os.eq_ignore_ascii_case("esp32"))
        }).map(|(id,_)| id.clone()).collect(); ids.sort();
        ids.into_iter().map(|id| FileParty { kind:FilePartyKind::Control,id:Some(id) }).collect()
    } else if let Some(id) = destination.strip_prefix("control:").filter(|s| !s.is_empty()) {
        let guard = match shared.lock() {
            Ok(guard) => guard,
            Err(_) => return fail("Almacenamiento no disponible"),
        };
        if guard.0.get_node(id).is_ok_and(|node| node.os.eq_ignore_ascii_case("esp32")) {
            return fail("Destino inválido");
        }
        vec![FileParty { kind:FilePartyKind::Control,id:Some(id.into()) }]
    } else if let Some(id) = destination.strip_prefix("node:").filter(|s| !s.is_empty()) {
        vec![FileParty { kind:FilePartyKind::Node,id:Some(id.into()) }]
    } else { return fail("Destino inválido"); };
    if destinations.is_empty() {
        return fail("No hay controles disponibles para recibir archivos");
    }
    if let Some(session) = &session {
        if destinations.len() != 1 || destinations[0].kind != FilePartyKind::Node { return fail("Destino inválido"); }
        let node = destinations[0].id.as_deref().unwrap_or("");
        dest_path = match session_destination(shared, &crate::services::Actor::Core, node, session).await { Ok(path) => Some(path), Err(error) => return fail(&error.message) };
    }
    let work = state_dir.join("brain/root/work");
    let path = work.join(path);
    let mut transfers = Vec::new();
    let mut errors = Vec::new();
    for to in destinations {
        let label = match to.kind { FilePartyKind::Core => "nova".to_owned(), FilePartyKind::Control => format!("control:{}",to.id.as_deref().unwrap_or("")), FilePartyKind::Node => format!("node:{}",to.id.as_deref().unwrap_or("")) };
        if fetch {
            let mut random=[0u8;16];
            if getrandom::fill(&mut random).is_err() { errors.push(json!({"to":label,"error":"No se pudo generar el identificador"})); continue; }
            let transfer_id: String=random.iter().map(|b|format!("{b:02x}")).collect();
            let registered = match shared.lock() { Ok(guard) => FileStore::new(&guard.0,state_dir).register_fetch(&transfer_id,node,&to,dest_path.as_deref()), Err(_) => Err("Almacenamiento no disponible".into()) };
            if let Err(error)=registered { errors.push(json!({"to":label,"error":error})); continue; }
            let message=Message::FileFetch(nova_proto::FileFetch { transfer_id:transfer_id.clone(),path:value["path"].as_str().unwrap().into(),to:to.clone(),dest_path:dest_path.clone() });
            let envelope=Envelope::new(transfer_id.clone(),node,None,message);
            let dispatch_request=DispatchRequest { task_id:transfer_id.clone(),node_id:node.into(),kind:"file.fetch".into(),request_json:serde_json::to_string(&envelope).expect("serialize file fetch"),queue_ttl_secs:None };
            match dispatch(shared,dispatch_request,envelope,"core").await {
                Ok(result) if matches!(result.outcome,Dispatch::Deliver(_)) => {
                    if let Some(mut subscriber)=result.subscriber { tokio::spawn(async move { let _=tokio::time::timeout(Duration::from_secs(30),subscriber.recv()).await; }); }
                    transfers.push(json!({"transfer_id":transfer_id,"to":label}));
                },
                outcome => {
                    let mut error=match outcome { Ok(_) => "offline".to_owned(), Err(error) => error.to_string() };
                    let cleanup=match shared.lock() { Ok(guard) => FileStore::new(&guard.0,state_dir).unregister_fetch(&transfer_id), Err(_) => Err("Almacenamiento no disponible".into()) };
                    if let Err(cleanup)=cleanup { error=format!("{error}; no se pudo retirar la autorización: {cleanup}"); }
                    errors.push(json!({"to":label,"error":error}));
                },
            }
            continue;
        }
        let dir = state_dir.to_path_buf(); let work = work.clone(); let path = path.clone(); let target = to.clone(); let dest = dest_path.clone(); let staged_session = session.clone(); let note = note.clone();
        let expected = expected_sha256.clone();
        let staged = tokio::task::spawn_blocking(move || {
            let store = crate::storage::Store::open(dir.join("core.db")).map_err(|e| e.to_string())?;
            FileStore::new(&store, &dir).stage_local_session(&path, &work, target, dest,
                staged_session, note, expected.as_deref())
        }).await;
        let transfer_id = match staged {
            Ok(Ok(id)) => id,
            outcome => {
                let error=match outcome { Ok(Err(error)) => error, Err(_) => "No se pudo preparar el archivo".into(), Ok(Ok(_)) => unreachable!() };
                errors.push(json!({"to":label,"error":error})); continue;
            }
        };
        if session.is_some() {
            let delivery_shared = shared.clone();
            let delivery_dir = state_dir.to_path_buf();
            let delivery_id = transfer_id.clone();
            let uncertain = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let terminated = std::sync::atomic::AtomicBool::new(false);
            let mut timed_out = false;
            let delivery_marker = expected_sha256.as_ref().map(|_| uncertain.clone());
            let result = wait_for_session_delivery(async move {
                deliver(&delivery_shared, &delivery_dir, &delivery_id, FilePartyKind::Node,
                    delivery_marker).await
            }, wait, &transfer_id, &uncertain, &terminated, &mut timed_out).await;
            if expected_sha256.is_some() && terminated.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(guard) = shared.lock() {
                    let files = FileStore::new(&guard.0, state_dir);
                    if let Ok(transfer) = files.get(&transfer_id) {
                        if transfer.state == "delivering" {
                            let _ = files.delivery_rejected(&transfer_id, "Resultado desconocido");
                        } else if transfer.state == "received" {
                            let _ = files.cancel(&transfer_id);
                        }
                    }
                }
            }
            return match result {
                Ok(Some(path)) => json!({"id":id,"ok":true,"path":path,"notified":true}),
                Ok(None) => if expected_sha256.is_some() {
                    json!({"id":id,"ok":false,"unknown":true})
                } else { fail("El envío ya está en curso; comprueba su estado") },
                Err(_) if expected_sha256.is_some()
                    && (timed_out || uncertain.load(std::sync::atomic::Ordering::Relaxed)) => {
                        json!({"id":id,"ok":false,"unknown":true})
                    },
                Err(error) => fail(&error),
            };
        }
        transfers.push(json!({"transfer_id":transfer_id,"to":label}));
        let shared=shared.clone(); let state_dir=state_dir.to_path_buf(); let kind=to.kind;
        tokio::spawn(async move {
            match kind { FilePartyKind::Control => { let _=deliver_to_control(&shared,&state_dir,&transfer_id).await; }, FilePartyKind::Node => { let _=deliver_to_node(&shared,&state_dir,&transfer_id).await; }, FilePartyKind::Core => () }
        });
    }
    json!({"id":id,"ok":!transfers.is_empty(),"transfers":transfers,"errors":errors})
}

struct PendingControl { shared: Shared, control: String, id: String, sender: tokio::sync::mpsc::Sender<Envelope> }
impl Drop for PendingControl {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.lock() {
            if let Some(entry) = guard.7.get_mut(&self.control) {
                if entry.sender.same_channel(&self.sender) { entry.file_replies.remove(&self.id); }
            }
        }
    }
}

async fn control_request(shared: &Shared, control: &str, message: Message) -> Result<Message, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = {
        let mut guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        let entry = guard.7.get_mut(control).ok_or("offline")?;
        entry.file_replies.insert(id.clone(), tx);
        entry.sender.clone()
    };
    let _pending = PendingControl { shared: shared.clone(), control: control.into(), id: id.clone(), sender: sender.clone() };
    let envelope = Envelope::new(id, "core", None, message);
    tokio::time::timeout(Duration::from_secs(30), async {
        sender.send(envelope).await.map_err(|_| "offline".to_string())?;
        rx.await.map(|e| e.message).map_err(|_| "offline".to_string())
    }).await.map_err(|_| "timeout".to_string())?
}

async fn delivery_request(shared: &Shared, destination: &str, kind: FilePartyKind,
    message: Message, uncertain: Option<&std::sync::atomic::AtomicBool>) -> Result<Message, String>
{
    match kind {
        FilePartyKind::Control => control_request(shared, destination, message).await,
        _ => request(shared, destination, message, uncertain).await,
    }
}

struct DeliveryError { message: String, permanent: bool }
impl From<String> for DeliveryError {
    fn from(message: String) -> Self { Self { message, permanent: false } }
}
impl From<&str> for DeliveryError {
    fn from(message: &str) -> Self { message.to_owned().into() }
}
impl DeliveryError {
    fn rejected(reject: nova_proto::FileReject) -> Self {
        let permanent = !reject.code.eq_ignore_ascii_case("busy") && !reject.code.eq_ignore_ascii_case("offline");
        Self { message: reject.message, permanent }
    }
}

type DeliveryKey = (std::path::PathBuf, String);
fn in_flight() -> &'static std::sync::Mutex<std::collections::HashSet<DeliveryKey>> {
    static IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<DeliveryKey>>> = std::sync::OnceLock::new();
    IN_FLIGHT.get_or_init(Default::default)
}
struct ControlRetry {
    sender: tokio::sync::mpsc::Sender<Envelope>,
    failures: usize,
    next: tokio::time::Instant,
}
fn control_retries()
    -> &'static std::sync::Mutex<std::collections::HashMap<DeliveryKey, ControlRetry>>
{
    static RETRIES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<DeliveryKey, ControlRetry>>
    > = std::sync::OnceLock::new();
    RETRIES.get_or_init(Default::default)
}
pub(crate) fn reset_control_retries(state_dir: &Path) {
    if let Ok(mut retries) = control_retries().lock() {
        retries.retain(|(dir, _), _| dir != state_dir);
    }
}
struct DeliveryGuard(DeliveryKey);
impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = in_flight().lock() { active.remove(&self.0); }
    }
}

async fn deliver(shared: &Shared, state_dir: &Path, transfer_id: &str, kind: FilePartyKind,
    uncertain: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>)
    -> Result<Option<String>, String>
{
    let key = (state_dir.to_path_buf(), transfer_id.to_owned());
    {
        let mut active = in_flight().lock().map_err(|_| "delivery tracking unavailable".to_string())?;
        if !active.insert(key.clone()) { return Ok(None); }
    }
    let _guard = DeliveryGuard(key.clone());
    let control = if kind == FilePartyKind::Control {
        let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        let files = FileStore::new(&guard.0, state_dir);
        let transfer = files.get(transfer_id).map_err(|error| {
            eprintln!("files: entrega {transfer_id} falló: {error}");
            error
        })?;
        if transfer.offer.to.kind == FilePartyKind::Control
            && transfer.offer.to.id.as_deref().is_some_and(|id| {
                guard.0.get_node(id).is_ok_and(|node| node.os.eq_ignore_ascii_case("esp32"))
            }) { return Ok(None); }
        transfer.offer.to.id.and_then(|id| {
            guard.7.get(&id).filter(|entry| !entry.sender.is_closed())
                .map(|entry| (id, entry.sender.clone()))
        })
    } else { None };
    if let Some((_, sender)) = &control {
        let mut retries = control_retries().lock().map_err(|_| "retry tracking unavailable")?;
        if retries.get(&key).is_some_and(|retry| !retry.sender.same_channel(sender)) {
            retries.remove(&key);
        }
        if retries.get(&key).is_some_and(|retry| {
            retry.failures >= 5 || tokio::time::Instant::now() < retry.next
        }) { return Ok(None); }
    }
    let result = deliver_inner(shared, state_dir, transfer_id, kind, uncertain.as_deref()).await;
    if result.as_ref().is_err_and(|error| error == "timeout") {
        if let Some((id, sender)) = control {
            let connected = shared.lock().ok().is_some_and(|guard| {
                guard.7.get(&id).is_some_and(|entry| {
                    !entry.sender.is_closed() && entry.sender.same_channel(&sender)
                })
            });
            if connected {
                let mut retries = control_retries().lock()
                    .map_err(|_| "retry tracking unavailable")?;
                let retry = retries.entry(key).or_insert_with(|| ControlRetry {
                    sender, failures:0, next:tokio::time::Instant::now(),
                });
                retry.failures += 1;
                if retry.failures == 5 {
                    eprintln!("files: entrega {transfer_id} detenida tras 5 tiempos de espera");
                } else {
                    let delay = [60, 300, 900, 3600][retry.failures - 1];
                    retry.next = tokio::time::Instant::now() + Duration::from_secs(delay);
                }
                return result.map(Some);
            }
        }
    } else if result.is_ok() {
        if let Ok(mut retries) = control_retries().lock() { retries.remove(&key); }
    }
    if let Err(err) = &result { eprintln!("files: entrega {transfer_id} falló: {err}"); }
    result.map(Some)
}

pub(crate) async fn deliver_to_node(shared: &Shared, state_dir: &Path, transfer_id: &str) -> Result<Option<String>, String> {
    deliver(shared, state_dir, transfer_id, FilePartyKind::Node, None).await
}

pub(crate) async fn deliver_to_control(shared: &Shared, state_dir: &Path, transfer_id: &str) -> Result<Option<String>, String> {
    deliver(shared, state_dir, transfer_id, FilePartyKind::Control, None).await
}

struct PreviewDir(std::path::PathBuf);
impl Drop for PreviewDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

fn prepare_preview(state_dir: &Path, offer: &nova_proto::FileOffer) -> Result<String, String> {
    let id = format!("preview-{:x}", Sha256::digest(offer.transfer_id.as_bytes()));
    let db = crate::storage::Store::open(state_dir.join("core.db")).map_err(|e| e.to_string())?;
    let store = FileStore::new(&db, state_dir);
    match store.get(&id) {
        Ok(existing) if existing.offer.from.kind == FilePartyKind::Core && existing.offer.mime == "application/pdf" && existing.offer.name.ends_with(".vista-previa.pdf") => return Ok(id),
        Ok(_) => return Err("invalid existing preview".into()),
        Err(e) if e == "Transferencia no encontrada" => (),
        Err(e) => return Err(e),
    }
    let source = store.path_of(&offer.transfer_id)?;
    let work = state_dir.join("files/preview-work");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let mut random = [0u8; 16]; getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let input_dir = work.join(format!("input-{suffix}"));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
    builder.create(&input_dir).map_err(|e| e.to_string())?;
    let _input_guard = PreviewDir(input_dir.clone());
    let extension = Path::new(&offer.name).extension().and_then(|s| s.to_str()).ok_or("invalid preview name")?;
    let input = input_dir.join(format!("input.{extension}"));
    std::fs::copy(source, &input).map_err(|e| e.to_string())?;
    let output_dir = work.join(format!("output-{suffix}"));
    builder.create(&output_dir).map_err(|e| e.to_string())?;
    let _output_guard = PreviewDir(output_dir.clone());
    let converter = office_preview::delivery_converter(&work);
    let pdf = converter(&input, &output_dir, Duration::from_secs(60))?;
    let parent = pdf.parent().ok_or("invalid preview path")?;
    let canonical_work = std::fs::canonicalize(&output_dir).map_err(|e| e.to_string())?;
    let canonical_parent = std::fs::canonicalize(parent).map_err(|e| e.to_string())?;
    if canonical_parent.parent() != Some(canonical_work.as_path()) { return Err("invalid preview path".into()); }
    let stem = Path::new(&offer.name).file_stem().and_then(|s| s.to_str()).ok_or("invalid preview name")?;
    let name = format!("{stem}.vista-previa.pdf");
    store.stage_core_preview(&pdf, &work, offer.to.clone(), &id, &name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::{FileOffer, FileParty};

    #[tokio::test]
    async fn session_wait_timeout_does_not_cancel_delivery() {
        let (release, proceed) = tokio::sync::oneshot::channel();
        let (notified, notice) = tokio::sync::oneshot::channel();
        let delivery = async move {
            proceed.await.map_err(|e| e.to_string())?;
            notified.send("delivered and notified").map_err(|_| "receiver closed".to_owned())?;
            Ok(Some("/final/file".to_owned()))
        };
        let uncertain = std::sync::atomic::AtomicBool::new(false);
        let terminated = std::sync::atomic::AtomicBool::new(false);
        let result = wait_for_session_delivery(delivery, Duration::from_millis(10), "transfer-123",
            &uncertain, &terminated, &mut false).await;
        assert!(uncertain.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(result.unwrap_err(), "La entrega sigue en curso (transferencia transfer-123)");
        release.send(()).expect("delivery was cancelled");
        assert_eq!(tokio::time::timeout(Duration::from_secs(1), notice).await.unwrap().unwrap(), "delivered and notified");
    }

    #[tokio::test]
    async fn session_wait_panicked_delivery_is_unknown() {
        let uncertain = std::sync::atomic::AtomicBool::new(false);
        let terminated = std::sync::atomic::AtomicBool::new(false);
        let delivery = async { panic!("delivery failed") };
        let result = wait_for_session_delivery(delivery, Duration::from_secs(1), "test",
            &uncertain, &terminated, &mut false).await;
        assert!(terminated.load(std::sync::atomic::Ordering::Relaxed));
        assert!(result.is_err());
        assert!(uncertain.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn file_store_preview_does_not_reuse_foreign_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open(dir.path().join("core.db")).unwrap();
        let store = FileStore::new(&db, dir.path());
        let sender = FileParty { kind: FilePartyKind::Control, id: Some("sender".into()) };
        let recipient = FileParty { kind: FilePartyKind::Control, id: Some("recipient".into()) };
        let original = FileOffer { transfer_id:"original".into(), name:"report.docx".into(), size:1, sha256:format!("{:x}", Sha256::digest(b"x")), mime:"application/msword".into(), from:sender.clone(), to:recipient, path:None, conversation:None, session:None, note:None };
        let core = FileParty { kind: FilePartyKind::Core, id: None };
        for (index, from, name, mime, reusable) in [
            (0, sender, "foreign.vista-previa.pdf", "application/pdf", false),
            (1, core.clone(), "wrong.vista-previa.pdf", "text/plain", false),
            (2, core.clone(), "wrong.pdf", "application/pdf", false),
            (3, core, "valid.vista-previa.pdf", "application/pdf", true),
        ] {
            let mut original = original.clone();
            original.transfer_id = format!("original-{index}");
            let mut existing = original.clone();
            existing.transfer_id = format!("preview-{:x}", Sha256::digest(original.transfer_id.as_bytes()));
            existing.from = from.clone(); existing.name = name.into(); existing.mime = mime.into();
            store.offer(&existing, from).unwrap();
            store.chunk(&existing.transfer_id, 0, &STANDARD.encode(b"x")).unwrap();
            store.done(&existing.transfer_id).unwrap();
            let preview = prepare_preview(dir.path(), &original);
            if reusable { assert_eq!(preview.unwrap(), existing.transfer_id); }
            else { assert!(preview.is_err()); }
            let after = store.get(&existing.transfer_id).unwrap();
            assert_eq!(after.offer, existing);
            assert_eq!(after.state, "received");
            assert_eq!(std::fs::read(store.path_of(&existing.transfer_id).unwrap()).unwrap(), b"x");
        }
    }
}

async fn deliver_inner(shared: &Shared, state_dir: &Path, transfer_id: &str, kind: FilePartyKind,
    uncertain: Option<&std::sync::atomic::AtomicBool>) -> Result<String, String> {
    let offer = {
        let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        let store = FileStore::new(&guard.0, state_dir);
        let transfer = store.get(transfer_id)?;
        if transfer.offer.to.kind != kind { return Err("wrong destination kind".into()); }
        if uncertain.is_some() {
            store.begin_delivery_once(transfer_id)?;
        } else {
            store.begin_delivery(transfer_id)?;
        }
        transfer.offer
    };
    let preview = if kind == FilePartyKind::Control && office_preview::needs_preview(&offer.name, &offer.mime) {
        let dir = state_dir.to_path_buf(); let original = offer.clone();
        match tokio::task::spawn_blocking(move || prepare_preview(&dir, &original)).await {
            Ok(Ok(id)) => Some(id),
            Ok(Err(err)) => { eprintln!("office preview failed: {err}"); None },
            Err(err) => { eprintln!("office preview failed: {err}"); None }
        }
    } else { None };
    let result: Result<String, DeliveryError> = async {
        let node = offer.to.id.as_deref().ok_or("missing node")?;
        let mut outgoing = offer.clone();
        if kind == FilePartyKind::Node { outgoing.session = None; outgoing.note = None; }
        let offer_reply = delivery_request(shared, node, kind, Message::FileOffer(outgoing),
            uncertain).await?;
        let mut offset = match offer_reply {
            Message::FileAccept(a) if a.transfer_id == transfer_id && a.offset <= offer.size => a.offset,
            Message::FileReject(r) if r.transfer_id == transfer_id => return Err(DeliveryError::rejected(r)),
            _ => return Err("invalid file offer reply".into()),
        };
        while offset < offer.size {
            let bytes = {
                let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
                FileStore::new(&guard.0, state_dir).delivery_chunk(transfer_id, offset)?.0
            };
            let next = offset + bytes.len() as u64;
            let chunk = FileChunk { transfer_id:transfer_id.into(), offset,
                data:STANDARD.encode(bytes) };
            let reply = delivery_request(shared, node, kind, Message::FileChunk(chunk),
                uncertain).await?;
            match reply {
                Message::FileAck(a) if a.transfer_id == transfer_id && a.offset == next => offset = next,
                Message::FileReject(r) if r.transfer_id == transfer_id => return Err(DeliveryError::rejected(r)),
                _ => return Err("invalid file chunk reply".into()),
            }
        }
        let done = FileDone { transfer_id:transfer_id.into() };
        match delivery_request(shared, node, kind, Message::FileDone(done), uncertain).await? {
            Message::FileResult(r) if r.transfer_id == transfer_id && r.ok => r.path.ok_or_else(|| DeliveryError::from("missing destination path")),
            Message::FileResult(r) if r.transfer_id == transfer_id => Err(r.error.unwrap_or_else(|| "delivery failed".into()).into()),
            Message::FileReject(r) if r.transfer_id == transfer_id => Err(DeliveryError::rejected(r)),
            _ => Err("invalid file result".into()),
        }
    }.await;
    let mut delivered = {
    let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
    let store = FileStore::new(&guard.0, state_dir);
    match result { Ok(path) => {
        store.delivered(transfer_id, &path)?;
        if kind == FilePartyKind::Control && offer.from.kind == FilePartyKind::Control && offer.from.id != offer.to.id {
            if let Some(sender) = offer.from.id.as_deref().and_then(|id| guard.7.get(id)).map(|entry| entry.sender.clone()) {
                let status = Message::FileStatus(nova_proto::FileStatus { transfer_id:transfer_id.into(), state:"delivered".into(), path:Some(path.clone()), error:None });
                if let Err(error) = sender.try_send(Envelope::new("file-status", "core", None, status)) { eprintln!("file status delivery failed: {error}"); }
            }
        }
        Ok(path)
    }, Err(error) => {
        if error.permanent || uncertain.is_some() {
            store.delivery_rejected(transfer_id, &error.message)?;
        } else { store.delivery_failed(transfer_id, &error.message)?; }
        Err(error.message)
    } }
    };
    let delivery_succeeded = delivered.is_ok();
    if let (Ok(path), Some(session)) = (&delivered, &offer.session) {
        let mut message = format!("Te han enviado el archivo {}: {path}", offer.name);
        if let Some(note) = &offer.note { message.push_str("\nNota: "); message.push_str(note); }
        let notification = crate::services::sessions::request(shared, &crate::services::Actor::Core, offer.to.id.as_deref().unwrap_or(""), "send", &serde_json::json!({"session":session,"message":message})).await;
        let error = match notification {
            Ok(value) if value["accepted"].as_bool() == Some(true) => None,
            Ok(_) => Some("la sesión rechazó el mensaje".to_owned()),
            Err(error) => Some(error.message),
        }.map(|reason| format!("Archivo entregado, pero no se pudo avisar a la sesión: {reason}"));
        let guard = shared.lock().map_err(|_| "storage unavailable".to_string())?;
        if let Some(error) = &error { if let Err(record_error) = FileStore::new(&guard.0, state_dir).notification_failed(transfer_id, error) { eprintln!("file notification error recording failed: {record_error}"); } }
        if offer.from.kind == FilePartyKind::Control {
            if let Some(sender) = offer.from.id.as_deref().and_then(|id| guard.7.get(id)).map(|entry| entry.sender.clone()) {
                let status = Message::FileStatus(nova_proto::FileStatus { transfer_id:transfer_id.into(), state:"delivered".into(), path:Some(path.clone()), error:error.clone() });
                if let Err(error) = sender.try_send(Envelope::new("file-status", "core", None, status)) { eprintln!("file status delivery failed: {error}"); }
            }
        }
        if let Some(error) = error { delivered = Err(error); }
    }
    if let Some(id) = preview {
        if delivery_succeeded {
            let _ = Box::pin(deliver_to_control(shared, state_dir, &id)).await;
        }
    }
    delivered
}
