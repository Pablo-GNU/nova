use crate::{brain_fs::BrainRoot, storage::{NewAuditEntry, Store}};
use nova_proto::{FileOffer, FileParty, FilePartyKind, valid_file_size, valid_file_name, valid_file_sha256, valid_file_path, valid_file_party, valid_file_chunk_size, MAX_FILE_CHUNK_SIZE};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{fs::{self, OpenOptions}, io::{Read, Seek, SeekFrom, Write}, path::{Component, Path, PathBuf}, time::{SystemTime, UNIX_EPOCH}};

pub struct FileStore<'a> { store: &'a Store, dir: &'a Path }
#[derive(Debug)]
pub struct Transfer { pub offer: FileOffer, pub received: u64, pub state: String }
#[derive(Debug)]
pub struct Attachment { pub rel_path: String, pub mime: String, pub size: u64, pub image_b64: Option<String> }
fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 }
fn kind(k: FilePartyKind) -> &'static str { match k { FilePartyKind::Core => "core", FilePartyKind::Node => "node", FilePartyKind::Control => "control" } }
fn party(k: String, id: Option<String>) -> rusqlite::Result<FileParty> {
    let kind = match k.as_str() { "core" => FilePartyKind::Core, "node" => FilePartyKind::Node, "control" => FilePartyKind::Control, _ => return Err(rusqlite::Error::InvalidQuery) };
    Ok(FileParty { kind, id })
}
pub const FORBIDDEN_OFFER: &str = "Ese equipo no puede enviar archivos a ese destino";
pub(crate) const FILE_CHANGED: &str =
    "El archivo ha cambiado desde que se pidió; pídelo otra vez.";
const APPROVED_DELIVERY: &str = "nova.approved.no_retry";

fn read_work_file(work_dir: &Path, path: &Path) -> Result<(PathBuf, Vec<u8>), String> {
    let root = BrainRoot::open(work_dir).map_err(|e| e.to_string())?;
    let path = path.strip_prefix(work_dir).map_err(|_| "Ruta fuera del espacio de Nova")?;
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => (),
            Component::ParentDir if relative.pop() => (),
            _ => return Err("Ruta fuera del espacio de Nova".into()),
        }
    }
    let file = root.open_file(&relative).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
            return "Ruta fuera del espacio de Nova".to_owned();
        }
        error.to_string()
    })?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || !valid_file_size(metadata.len()) {
        return Err("Archivo inválido o demasiado grande".into());
    }
    let mut bytes = Vec::new();
    file.take(nova_proto::MAX_FILE_SIZE + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if !valid_file_size(bytes.len() as u64) {
        return Err("Archivo inválido o demasiado grande".into());
    }
    Ok((relative, bytes))
}

pub(crate) fn work_file_digest(work_dir: &Path, path: &Path)
    -> Result<(String, u64, String), String>
{
    let (relative, bytes) = read_work_file(work_dir, path)?;
    let name = relative.file_name().and_then(|n| n.to_str())
        .ok_or("Nombre de archivo inválido")?.to_owned();
    Ok((name, bytes.len() as u64, format!("{:x}", Sha256::digest(&bytes))))
}
#[cfg(test)]
pub(crate) static VERIFY_HOOK: std::sync::Mutex<Option<Box<dyn Fn(&str) + Send>>> = std::sync::Mutex::new(None);
impl<'a> FileStore<'a> {
    pub fn new(store: &'a Store, dir: &'a Path) -> Self { Self { store, dir } }
    pub fn register_fetch(&self, transfer_id: &str, node_id: &str, to: &FileParty, dest_path: Option<&str>) -> Result<(), String> {
        self.path_of(transfer_id)?;
        let from = FileParty { kind:FilePartyKind::Node, id:Some(node_id.into()) };
        if !valid_file_party(&from) || !valid_file_party(to) || dest_path.is_some_and(|p| !valid_file_path(p)) { return Err("Metadatos de archivo inválidos".into()); }
        self.store.guard_write().map_err(|e| e.to_string())?;
        if self.find(transfer_id)?.is_some() { return Err("El identificador ya tiene otros metadatos".into()); }
        self.store.conn.execute("INSERT INTO file_fetches (id,node_id,to_kind,to_id,dest_path,created_at) VALUES (?1,?2,?3,?4,?5,?6)", params![transfer_id,node_id,kind(to.kind),to.id,dest_path,now()]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub(crate) fn unregister_fetch(&self, transfer_id: &str) -> Result<(), String> {
        self.store.guard_write().map_err(|e| e.to_string())?;
        self.store.conn.execute("DELETE FROM file_fetches WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM file_transfers WHERE id=?1)", [transfer_id]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn offer(&self, o: &FileOffer, sender: FileParty) -> Result<u64, String> {
        self.path_of(&o.transfer_id)?;
        if sender.kind == FilePartyKind::Node && o.session.is_some() { return Err(FORBIDDEN_OFFER.into()); }
        if !valid_file_size(o.size) || !valid_file_name(&o.name) || !valid_file_sha256(&o.sha256) || !valid_file_party(&o.from) || !valid_file_party(&o.to) || o.from != sender || o.session.as_deref().is_some_and(|s| !nova_proto::valid_file_session(s)) || o.note.as_deref().is_some_and(|n| !nova_proto::valid_file_note(n)) || (o.session.is_some() && o.to.kind != FilePartyKind::Node) { return Err("Metadatos de archivo inválidos".into()); }
        let mut normalized = o.clone();
        if sender.kind == FilePartyKind::Node {
            let fetch: Option<(String, String, Option<String>, Option<String>)> = self.store.conn.query_row("SELECT node_id,to_kind,to_id,dest_path FROM file_fetches WHERE id=?1", [&o.transfer_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|e| e.to_string())?;
            if let Some((node, to_kind, to_id, path)) = fetch {
                if sender.id.as_deref() != Some(&node) || kind(o.to.kind) != to_kind || o.to.id != to_id || o.path != path { return Err(FORBIDDEN_OFFER.into()); }
            } else if o.to.kind == FilePartyKind::Node { return Err(FORBIDDEN_OFFER.into()); }
            else { normalized.path = None; }
        }
        let o = &normalized;
        if o.to.kind == FilePartyKind::Control && o.to.id.as_deref().is_some_and(|id| {
            self.store.get_node(id).is_ok_and(|node| node.os.eq_ignore_ascii_case("esp32"))
        }) {
            return Err(FORBIDDEN_OFFER.into());
        }
        if o.path.as_deref().is_some_and(|p| !valid_file_path(p)) { return Err("Metadatos de archivo inválidos".into()); }
        if let Some(t) = self.find(&o.transfer_id)? {
            if t.offer != *o { return Err("El identificador ya tiene otros metadatos".into()); }
            if t.state != "receiving" { return Err("La transferencia no está recibiendo".into()); }
            let length=fs::metadata(self.path_of(&o.transfer_id)?).map_err(|e|e.to_string())?.len();
            if length < t.received {
                self.store.guard_write().map_err(|e|e.to_string())?;
                self.store.conn.execute("UPDATE file_transfers SET received=?2,updated_at=?3 WHERE id=?1",params![o.transfer_id,length,now()]).map_err(|e|e.to_string())?;
                return Ok(length);
            }
            return Ok(t.received);
        }
        self.store.guard_write().map_err(|e| e.to_string())?;
        let active: i64 = self.store.conn.query_row("SELECT count(*) FROM file_transfers WHERE from_kind=?1 AND from_id IS ?2 AND state IN ('receiving','received','delivering')", params![kind(o.from.kind),o.from.id], |r|r.get(0)).map_err(|e|e.to_string())?;
        if o.from.kind != FilePartyKind::Core && active >= 4 { return Err("Demasiados archivos en curso".into()); }
        let dir = self.dir.join("files");
        #[cfg(unix)] {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| e.to_string())?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
            let disk = rustix::fs::statvfs(&dir).map_err(|e| e.to_string())?;
            let remaining: u64 = self.store.conn.query_row("SELECT COALESCE(SUM(MAX(size-received,0)),0) FROM file_transfers WHERE state IN ('receiving','received','delivering')", [], |r|r.get(0)).map_err(|e|e.to_string())?;
            let required = remaining.saturating_add(o.size).saturating_add(1024*1024*1024);
            if disk.f_bavail.saturating_mul(disk.f_frsize) < required { return Err("No hay espacio suficiente en el servidor".into()); }
        }
        #[cfg(not(unix))] { fs::create_dir_all(&dir).map_err(|e| e.to_string())?; /* TODO: free-space check on non-Unix platforms. */ }
        let path = self.path_of(&o.transfer_id)?;
        let mut options = OpenOptions::new(); options.write(true).create_new(true);
        #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600); }
        options.open(&path).map_err(|e| e.to_string())?;
        let result = self.store.transaction(|db| {
            if o.from.kind == FilePartyKind::Core {
                let active: i64 = db.conn.query_row("SELECT count(*) FROM file_transfers WHERE from_kind='core' AND state IN ('receiving','received','delivering')", [], |r|r.get(0))?;
                if active >= 8 { return Ok(false); }
            }
            db.conn.execute("INSERT INTO file_transfers (id,from_kind,from_id,to_kind,to_id,name,size,sha256,mime,path,conversation,received,state,created_at,updated_at,session,note) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,0,'receiving',?12,?12,?13,?14)", params![o.transfer_id,kind(o.from.kind),o.from.id,kind(o.to.kind),o.to.id,o.name,o.size,o.sha256,o.mime,o.path,o.conversation,now(),o.session,o.note])?;
            db.append_audit(&NewAuditEntry { ts:now(), actor:format!("{}:{}",kind(o.from.kind),o.from.id.as_deref().unwrap_or("")), action:"file.offer".into(), target_node:None, params_json:serde_json::json!({"name":o.name,"size":o.size,"sha256_prefix":&o.sha256[..12],"from":o.from,"to":o.to,"session":o.session}).to_string(), outcome:"accepted".into() })?;
            Ok(true)
        });
        match result {
            Ok(true) => Ok(0),
            Ok(false) => { let _ = fs::remove_file(path); Err("Demasiados envíos de Nova en curso".into()) },
            Err(e) => { let _ = fs::remove_file(path); Err(e.to_string()) },
        }
    }
    pub fn chunk(&self, id: &str, offset: u64, data: &str) -> Result<u64, String> {
        let t=self.get(id)?; if t.state != "receiving" { return Err("La transferencia no está recibiendo".into()); }
        if offset != t.received { return Err(format!("Se esperaba el offset {}",t.received)); }
        if data.len() > ((MAX_FILE_CHUNK_SIZE + 2) / 3) * 4 { return Err("Bloque demasiado grande".into()); }
        let bytes=STANDARD.decode(data).map_err(|_| "Base64 inválido".to_string())?;
        if !valid_file_chunk_size(bytes.len()) || offset + bytes.len() as u64 > t.offer.size { return Err("Bloque demasiado grande".into()); }
        self.store.guard_write().map_err(|e| e.to_string())?;
        let mut file=OpenOptions::new().write(true).open(self.path_of(id)?).map_err(|e| e.to_string())?;
        let len=file.metadata().map_err(|e| e.to_string())?.len(); if len < offset { return Err("Archivo incompleto".into()); } if len > offset { file.set_len(offset).map_err(|e| e.to_string())?; }
        file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?; file.write_all(&bytes).map_err(|e| e.to_string())?;
        let new=offset + bytes.len() as u64;
        if offset / (4*1024*1024) != new / (4*1024*1024) { file.sync_all().map_err(|e| e.to_string())?; }
        self.store.conn.execute("UPDATE file_transfers SET received=?2, updated_at=?3 WHERE id=?1",params![id,new,now()]).map_err(|e| e.to_string())?; Ok(new)
    }
    pub(crate) fn prepare_done(&self, id: &str) -> Result<Transfer, String> {
        let t=self.get(id)?; if t.state != "receiving" { return Err("La transferencia no está recibiendo".into()); }
        Ok(t)
    }
    pub(crate) fn verify_done(dir: &Path, t: &Transfer) -> Result<bool, String> {
        let id=&t.offer.transfer_id;
        #[cfg(test)] if let Some(hook) = &*VERIFY_HOOK.lock().unwrap() { hook(id); }
        let path=dir.join("files").join(format!("{id}.part"));
        let mut f=OpenOptions::new().read(true).write(true).open(path).map_err(|e| e.to_string())?; f.sync_all().map_err(|e| e.to_string())?;
        let mut h=Sha256::new(); let mut size=0u64; let mut buf=[0u8;65536]; loop { let n=f.read(&mut buf).map_err(|e| e.to_string())?; if n==0 { break; } size+=n as u64; h.update(&buf[..n]); }
        Ok(size == t.offer.size && size == t.received && format!("{:x}",h.finalize()).eq_ignore_ascii_case(&t.offer.sha256))
    }
    pub(crate) fn finish_done(&self, t: &Transfer, valid: bool) -> Result<(), String> {
        let id=&t.offer.transfer_id;
        let current=self.prepare_done(id)?;
        if current.received != t.received || current.offer != t.offer { return Err("La transferencia cambió durante la verificación".into()); }
        self.store.guard_write().map_err(|e| e.to_string())?;
        if !valid {
            self.store.conn.execute("UPDATE file_transfers SET state='failed',error=?2,updated_at=?3 WHERE id=?1",params![id,"El archivo llegó dañado",now()]).map_err(|e| e.to_string())?;
            fs::remove_file(self.path_of(id)?).map_err(|e| e.to_string())?; return Err("El archivo llegó dañado".into());
        }
        self.store.conn.execute("UPDATE file_transfers SET state='received',updated_at=?2 WHERE id=?1",params![id,now()]).map_err(|e| e.to_string())?; Ok(())
    }
    /// Verify and finish synchronously. Callers must not hold the daemon's shared lock.
    pub fn done(&self, id: &str) -> Result<(), String> {
        let t=self.prepare_done(id)?; let valid=Self::verify_done(self.dir, &t)?; self.finish_done(&t,valid)
    }
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        let t=self.get(id)?; if !["receiving","received"].contains(&t.state.as_str()) { return Err("La transferencia no se puede cancelar".into()); }
        self.store.guard_write().map_err(|e| e.to_string())?;
        fs::remove_file(self.path_of(id)?).map_err(|e| e.to_string())?;
        self.store.conn.execute("UPDATE file_transfers SET state='cancelled',updated_at=?2 WHERE id=?1",params![id,now()]).map_err(|e| e.to_string())?; Ok(())
    }
    pub fn recover_deliveries(&self) -> Result<(), String> {
        self.store.guard_write().map_err(|e|e.to_string())?;
        let ids = self.store.conn.prepare(concat!(
            "SELECT id,state FROM file_transfers WHERE ",
            "state IN ('receiving','received','delivering') AND error=?1"))
            .map_err(|e| e.to_string())?.query_map([APPROVED_DELIVERY], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for (id, state) in ids {
            let result = if state == "delivering" {
                self.delivery_rejected(&id, "Resultado desconocido")
            } else {
                self.cancel(&id)
            };
            if let Err(error) = result {
                eprintln!("attachment recovery: failed to close approved transfer {id}: {error}");
            }
        }
        self.store.conn.execute(concat!("UPDATE file_transfers SET state='received' ",
            "WHERE state='delivering' AND (error IS NULL OR error != ?1)"),
            [APPROVED_DELIVERY]).map_err(|e|e.to_string())?;
        if self.cleanup_terminal(now()).is_err() { eprintln!("attachment recovery: cleanup failed"); }
        Ok(())
    }
    pub fn pending_deliveries(&self, _now: i64) -> Result<Vec<Transfer>, String> {
        let mut stmt = self.store.conn.prepare(concat!(
            "SELECT t.id FROM file_transfers t LEFT JOIN nodes n ON n.id=t.to_id ",
            "WHERE t.state='received' AND t.to_kind != 'core' ",
            "AND (t.to_kind != 'control' OR n.os IS NULL OR n.os != 'esp32' COLLATE NOCASE) ",
            "AND (t.error IS NULL OR t.error != ?1) ORDER BY t.created_at,t.id"))
            .map_err(|e| e.to_string())?;
        let ids = stmt.query_map([APPROVED_DELIVERY], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        ids.iter().map(|id|self.get(id)).collect()
    }
    pub fn begin_delivery(&self, id: &str) -> Result<(), String> {
        self.begin_delivery_inner(id, false)
    }
    pub(crate) fn begin_delivery_once(&self, id: &str) -> Result<(), String> {
        self.begin_delivery_inner(id, true)
    }
    fn mark_approved(&self, id: &str) -> Result<(), String> {
        self.store.guard_write().map_err(|e| e.to_string())?;
        let count = self.store.conn.execute(
            "UPDATE file_transfers SET error=?2 WHERE id=?1 AND state='receiving'",
            params![id, APPROVED_DELIVERY]).map_err(|e| e.to_string())?;
        if count != 1 { return Err("La transferencia no está recibiendo".into()); }
        Ok(())
    }
    fn begin_delivery_inner(&self, id: &str, once: bool) -> Result<(), String> {
        let t=self.get(id)?; if t.state != "received" || t.offer.to.kind == FilePartyKind::Core { return Err("La transferencia no se puede entregar".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        self.store.conn.execute(
            "UPDATE file_transfers SET state='delivering',error=?3,updated_at=?2 WHERE id=?1",
            params![id,now(),once.then_some(APPROVED_DELIVERY)])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn delivery_chunk(&self, id: &str, offset: u64) -> Result<(Vec<u8>, bool), String> {
        let t=self.get(id)?; if t.state != "delivering" || offset >= t.offer.size { return Err("Offset o estado de entrega inválido".into()); }
        let mut f=OpenOptions::new().read(true).open(self.path_of(id)?).map_err(|e|e.to_string())?;
        f.seek(SeekFrom::Start(offset)).map_err(|e|e.to_string())?;
        let len=(t.offer.size-offset).min(MAX_FILE_CHUNK_SIZE as u64) as usize; let mut bytes=vec![0;len]; f.read_exact(&mut bytes).map_err(|e|e.to_string())?;
        Ok((bytes,offset+len as u64==t.offer.size))
    }
    fn terminal(&self, t: &Transfer, state: &str, outcome: &str, timestamp: i64, dest_path: Option<&str>) -> Result<(), String> {
        self.store.transaction(|db| {
            db.conn.execute("UPDATE file_transfers SET state=?2,updated_at=?3 WHERE id=?1",params![t.offer.transfer_id,state,timestamp])?;
            db.append_audit(&NewAuditEntry { ts:timestamp, actor:format!("{}:{}",kind(t.offer.from.kind),t.offer.from.id.as_deref().unwrap_or("")), action:format!("file.{state}"), target_node:None, params_json:serde_json::json!({"name":t.offer.name,"size":t.offer.size,"sha256_prefix":&t.offer.sha256[..12],"from":t.offer.from,"to":t.offer.to,"dest_path":dest_path,"session":t.offer.session}).to_string(), outcome:outcome.into() })?;
            Ok(())
        }).map_err(|e|e.to_string())?;
        match fs::remove_file(self.path_of(&t.offer.transfer_id)?) { Ok(()) => Ok(()), Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()) }
    }
    pub fn stage_local(&self, path: &Path, work_dir: &Path, to: FileParty, dest_path: Option<String>) -> Result<String, String> {
        self.stage_file(path, work_dir, to, dest_path, None, None, None, None)
    }
    pub(crate) fn stage_local_session(&self, path: &Path, work_dir: &Path, to: FileParty,
        dest_path: Option<String>, session: Option<String>, note: Option<String>,
        expected_sha256: Option<&str>) -> Result<String, String>
    {
        self.stage_file(path, work_dir, to, dest_path, None, session, note, expected_sha256)
    }
    pub(crate) fn stage_core_preview(&self, path: &Path, work_dir: &Path, to: FileParty, id: &str, name: &str) -> Result<String, String> {
        self.stage_file(path, work_dir, to, None, Some((id, name)), None, None, None)
    }
    fn stage_file(&self, path: &Path, work_dir: &Path, to: FileParty, dest_path: Option<String>,
        preview: Option<(&str, &str)>, session: Option<String>, note: Option<String>,
        expected_sha256: Option<&str>) -> Result<String, String>
    {
        let (relative, bytes) = read_work_file(work_dir, path)?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        if expected_sha256.is_some_and(|expected| expected != sha256) {
            return Err(FILE_CHANGED.into());
        }
        let (id, name, mime) = if let Some((id, name)) = preview {
            (id.to_owned(), name.to_owned(), "application/pdf")
        } else {
            let name = relative.file_name().and_then(|n| n.to_str()).ok_or("Nombre de archivo inválido")?.to_owned();
            let mut random = [0u8; 16]; getrandom::fill(&mut random).map_err(|e| e.to_string())?;
            (random.iter().map(|b| format!("{b:02x}")).collect(), name, "application/octet-stream")
        };
        let from = FileParty { kind:FilePartyKind::Core, id:None };
        let once = session.is_some() && expected_sha256.is_some();
        let offer = FileOffer { transfer_id:id.clone(), name, size:bytes.len() as u64, sha256,
            mime:mime.into(), from:from.clone(), to, path:dest_path, conversation:None,
            session, note };
        self.offer(&offer, from)?;
        if once {
            if let Err(error) = self.mark_approved(&id) {
                let _ = self.cancel(&id);
                return Err(error);
            }
        }
        for (i, chunk) in bytes.chunks(MAX_FILE_CHUNK_SIZE).enumerate() {
            if let Err(error) = self.chunk(&id, (i * MAX_FILE_CHUNK_SIZE) as u64, &STANDARD.encode(chunk)) {
                let _ = self.cancel(&id); return Err(error);
            }
        }
        if let Err(error) = self.done(&id) { let _ = self.cancel(&id); return Err(error); }
        Ok(id)
    }
    pub fn take_attachment(&self, transfer_id: &str, control_id: &str, conversation: &str, work_dir: &Path) -> Result<Attachment, String> {
        let sender=FileParty { kind:FilePartyKind::Control,id:Some(control_id.into()) };
        self.take_attachment_inner(transfer_id, &sender, conversation, work_dir).map_err(|_| "Adjunto no válido".into())
    }
    pub(crate) fn take_fetched_attachment(&self, transfer_id: &str, work_dir: &Path) -> Result<Option<Attachment>, String> {
        let t=self.get(transfer_id)?;
        if t.offer.to.kind != FilePartyKind::Core || t.offer.from.kind != FilePartyKind::Node { return Ok(None); }
        let registered: bool=self.store.conn.query_row("SELECT EXISTS(SELECT 1 FROM file_fetches WHERE id=?1 AND node_id=?2 AND to_kind='core')",params![transfer_id,t.offer.from.id],|r|r.get(0)).map_err(|e|e.to_string())?;
        if !registered { return Ok(None); }
        self.take_attachment_inner(transfer_id, &t.offer.from, "inbox", work_dir).map(Some)
    }
    fn take_attachment_inner(&self, transfer_id: &str, sender: &FileParty, conversation: &str, work_dir: &Path) -> Result<Attachment, String> {
        if conversation.is_empty() || conversation.len()>128 || conversation=="." || conversation==".." || !conversation.bytes().all(|b|b.is_ascii_alphanumeric() || matches!(b,b'-'|b'_'|b'.')) { return Err("conversation".into()); }
        let t=self.get(transfer_id)?;
        if t.state != "received" || t.offer.to.kind != FilePartyKind::Core || &t.offer.from != sender || !valid_file_name(&t.offer.name) { return Err("transfer".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        let source=self.path_of(transfer_id)?;
        let image_b64=if matches!(t.offer.mime.as_str(),"image/png"|"image/jpeg"|"image/gif"|"image/webp") && t.offer.size <= 5*1024*1024 { Some(STANDARD.encode(fs::read(&source).map_err(|e|e.to_string())?)) } else { None };
        let work = match BrainRoot::open(work_dir) {
            Ok(work) => work,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // mkdir does not follow the final entry; the subsequent open refuses symlinks.
                match fs::create_dir(work_dir) { Ok(()) => (), Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (), Err(error) => return Err(error.to_string()) }
                BrainRoot::open(work_dir).map_err(|e| e.to_string())?
            },
            Err(error) => return Err(error.to_string()),
        };
        let attachments = work.private_dir(Path::new("attachments")).map_err(|e| e.to_string())?;
        let target = attachments.private_dir(Path::new(conversation)).map_err(|e| e.to_string())?;
        let dir = work_dir.join("attachments").join(conversation);
        let source = if source.is_absolute() { source } else { std::env::current_dir().map_err(|e|e.to_string())?.join(source) };
        let name=Path::new(&t.offer.name);
        let stem=name.file_stem().and_then(|s|s.to_str()).ok_or("name")?;
        let ext=name.extension().and_then(|s|s.to_str());
        for n in 0u32.. {
            let filename=if n==0 { t.offer.name.clone() } else { format!("{} ({}){}",stem,n,ext.map(|e|format!(".{e}")).unwrap_or_default()) };
            let dest=dir.join(&filename);
            match target.link_from(&source, std::ffi::OsStr::new(&filename)) {
                Ok(()) => {
                    self.terminal(&t,"delivered","entregado",now(),Some(&dest.to_string_lossy()))?;
                    return Ok(Attachment { rel_path:format!("attachments/{conversation}/{filename}"),mime:t.offer.mime,size:t.offer.size,image_b64 });
                },
                Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => {
                    if target.is_link_to(&source, std::ffi::OsStr::new(&filename)).map_err(|e| e.to_string())? {
                        // Atomically replace only the core-owned source with a separate copy.
                        // The attachment becomes single-linked while a retryable source remains.
                        let parent = source.parent().ok_or("source directory unavailable")?;
                        let name = source.file_name().ok_or("source name unavailable")?;
                        let bytes = fs::read(&source).map_err(|e| e.to_string())?;
                        BrainRoot::open(parent).and_then(|root| root.write_atomic(Path::new(name), &bytes, 0o600)).map_err(|e| e.to_string())?;
                        if let Err(error) = target.open_file(Path::new(&filename)) {
                            eprintln!("attachment recovery: attachment unavailable");
                            return Err(error.to_string());
                        }
                        self.terminal(&t,"delivered","entregado",now(),Some(&dest.to_string_lossy()))?;
                        return Ok(Attachment { rel_path:format!("attachments/{conversation}/{filename}"),mime:t.offer.mime,size:t.offer.size,image_b64 });
                    }
                    continue;
                },
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("name".into())
    }
    pub fn delivered(&self, id: &str, dest_path: &str) -> Result<(), String> {
        let t=self.get(id)?; if t.state != "delivering" { return Err("La transferencia no se está entregando".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?; self.terminal(&t,"delivered","entregado",now(),Some(dest_path))
    }
    pub fn notification_failed(&self, id: &str, error: &str) -> Result<(), String> {
        let t=self.get(id)?; if t.state != "delivered" { return Err("La transferencia no se ha entregado".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        self.store.conn.execute("UPDATE file_transfers SET error=?2,updated_at=?3 WHERE id=?1",params![id,error,now()]).map_err(|e|e.to_string())?; Ok(())
    }
    pub fn delivery_failed(&self, id: &str, error: &str) -> Result<(), String> {
        let t=self.get(id)?; if t.state != "delivering" { return Err("La transferencia no se está entregando".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        self.store.conn.execute("UPDATE file_transfers SET state='received',error=?2,updated_at=?3 WHERE id=?1",params![id,error,now()]).map_err(|e|e.to_string())?; Ok(())
    }
    pub fn delivery_rejected(&self, id: &str, error: &str) -> Result<(), String> {
        let t=self.get(id)?; if t.state != "delivering" { return Err("La transferencia no se está entregando".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        self.store.conn.execute("UPDATE file_transfers SET error=?2 WHERE id=?1",params![id,error]).map_err(|e|e.to_string())?;
        self.terminal(&t,"failed","rechazado",now(),None)
    }
    pub fn cleanup_fetches(&self, timestamp: i64) -> Result<(), String> {
        self.store.guard_write().map_err(|e| e.to_string())?;
        self.store.conn.execute("UPDATE file_fetches SET created_at=?1 WHERE created_at=0", [timestamp]).map_err(|e| e.to_string())?;
        self.store.conn.execute("DELETE FROM file_fetches WHERE EXISTS (SELECT 1 FROM file_transfers t WHERE t.id=file_fetches.id AND t.state IN ('delivered','failed','expired','cancelled')) OR (created_at < ?1 AND NOT EXISTS (SELECT 1 FROM file_transfers t WHERE t.id=file_fetches.id))", [timestamp.saturating_sub(86400)]).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn expire(&self, timestamp: i64, max_age: i64) -> Result<Vec<Transfer>, String> {
        if max_age < 0 { return Err("Edad máxima inválida".into()); }
        self.store.guard_write().map_err(|e|e.to_string())?;
        let mut stmt=self.store.conn.prepare("SELECT id FROM file_transfers WHERE (state='receiving' AND updated_at <= ?1) OR (state='received' AND created_at <= ?1) ORDER BY updated_at,id").map_err(|e|e.to_string())?;
        let ids=stmt.query_map([timestamp.saturating_sub(max_age)],|r|r.get::<_,String>(0)).map_err(|e|e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
        let mut expired=Vec::new(); for id in ids { let mut t=self.get(&id)?; self.terminal(&t,"expired","expirado",timestamp,None)?; t.state="expired".into(); expired.push(t); } Ok(expired)
    }
    pub fn cleanup_terminal(&self, _now: i64) -> Result<(), String> {
        self.store.guard_write().map_err(|e|e.to_string())?;
        let mut stmt=self.store.conn.prepare("SELECT id FROM file_transfers WHERE state IN ('failed','cancelled','expired','delivered')").map_err(|e|e.to_string())?;
        let ids=stmt.query_map([],|r|r.get::<_,String>(0)).map_err(|e|e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())?;
        for id in ids { match fs::remove_file(self.path_of(&id)?) { Ok(()) => (), Err(e) if e.kind()==std::io::ErrorKind::NotFound => (), Err(e) => return Err(e.to_string()) } } Ok(())
    }
    fn find(&self, id: &str) -> Result<Option<Transfer>, String> {
        self.path_of(id)?;
        self.store.conn.query_row("SELECT id,name,size,sha256,mime,from_kind,from_id,to_kind,to_id,path,conversation,received,state,session,note FROM file_transfers WHERE id=?1",[id],|r| Ok(Transfer { offer:FileOffer { transfer_id:r.get(0)?,name:r.get(1)?,size:r.get(2)?,sha256:r.get(3)?,mime:r.get(4)?,from:party(r.get(5)?,r.get(6)?)?,to:party(r.get(7)?,r.get(8)?)?,path:r.get(9)?,conversation:r.get(10)?,session:r.get(13)?,note:r.get(14)? }, received:r.get(11)?,state:r.get(12)? })).optional().map_err(|e| e.to_string())
    }
    pub fn get(&self, id: &str) -> Result<Transfer, String> { self.find(id)?.ok_or_else(|| "Transferencia no encontrada".into()) }
    pub fn path_of(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty() || id.len()>128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') { return Err("Identificador inválido".into()); }
        Ok(self.dir.join("files").join(format!("{id}.part")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_proto::{FilePartyKind, MAX_FILE_SIZE, MAX_FILE_CHUNK_SIZE};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    fn offer(data: &[u8]) -> FileOffer {
        FileOffer { transfer_id:"transfer-1".into(), name:"doc.pdf".into(), size:data.len() as u64, sha256:format!("{:x}", Sha256::digest(data)), mime:"application/pdf".into(), from:FileParty { kind:FilePartyKind::Control, id:Some("sender".into()) }, to:FileParty { kind:FilePartyKind::Core, id:None }, path:None, conversation:None, session:None, note:None }
    }
    fn received_file(s: &FileStore<'_>, id: &str, data: &[u8]) -> FileOffer {
        let mut o=offer(data); o.transfer_id=id.into(); o.to=FileParty { kind:FilePartyKind::Node, id:Some("dest".into()) };
        s.offer(&o,o.from.clone()).unwrap();
        for (i, chunk) in data.chunks(MAX_FILE_CHUNK_SIZE).enumerate() { s.chunk(id,(i*MAX_FILE_CHUNK_SIZE) as u64,&STANDARD.encode(chunk)).unwrap(); }
        s.done(id).unwrap(); o
    }
    #[test]
    fn approved_staged_delivery_is_not_dispatched_by_maintenance() {
        let d = tempfile::tempdir().unwrap();
        let work = d.path().join("work");
        fs::create_dir(&work).unwrap();
        let path = work.join("file.txt");
        fs::write(&path, b"data").unwrap();
        let db = Store::open_in_memory().unwrap();
        let store = FileStore::new(&db, d.path());
        let to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
        let hash = format!("{:x}", Sha256::digest(b"data"));
        let id = store.stage_local_session(&path, &work, to, None, Some("agent".into()), None,
            Some(&hash)).unwrap();
        assert!(store.pending_deliveries(1).unwrap().is_empty());
        store.recover_deliveries().unwrap();
        assert_ne!(store.get(&id).unwrap().state, "received");
        assert!(store.pending_deliveries(1).unwrap().is_empty());
    }

    #[test]
    fn recovery_continues_when_approved_delivery_cannot_close() {
        let d = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        let store = FileStore::new(&db, d.path());
        received_file(&store, "approved", b"data");
        store.begin_delivery_once("approved").unwrap();
        received_file(&store, "ordinary", b"data");
        store.begin_delivery("ordinary").unwrap();
        db.conn.execute_batch(concat!(
            "CREATE TRIGGER fail_approved BEFORE UPDATE ON file_transfers ",
            "WHEN OLD.id='approved' BEGIN SELECT RAISE(FAIL, 'cannot close'); END;"
        )).unwrap();
        store.recover_deliveries().unwrap();
        assert_eq!(store.get("approved").unwrap().state, "delivering");
        assert_eq!(store.get("ordinary").unwrap().state, "received");
        let pending = store.pending_deliveries(1).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].offer.transfer_id, "ordinary");
    }

    #[test]
    fn approved_delivery_is_not_retried_after_recovery() {
        let d = tempfile::tempdir().unwrap();
        let work = d.path().join("work");
        fs::create_dir(&work).unwrap();
        let path = work.join("file.txt");
        fs::write(&path, b"data").unwrap();
        let db = Store::open_in_memory().unwrap();
        let store = FileStore::new(&db, d.path());
        let to = FileParty { kind:FilePartyKind::Node, id:Some("node".into()) };
        let id = store.stage_local(&path, &work, to, None).unwrap();
        store.begin_delivery_once(&id).unwrap();
        store.recover_deliveries().unwrap();
        assert_eq!(store.get(&id).unwrap().state, "failed");
        assert!(store.pending_deliveries(1).unwrap().is_empty());
    }

    #[test]
    fn stage_refuses_changed_file_before_creating_transfer() {
        let d = tempfile::tempdir().unwrap();
        let work = d.path().join("work");
        fs::create_dir(&work).unwrap();
        let path = work.join("file.txt");
        fs::write(&path, b"changed").unwrap();
        let db = Store::open_in_memory().unwrap();
        let store = FileStore::new(&db, d.path());
        let to = FileParty { kind:FilePartyKind::Control, id:Some("control".into()) };
        let expected = format!("{:x}", Sha256::digest(b"original"));
        assert_eq!(store.stage_file(&path, &work, to, None, None, None, None, Some(&expected))
            .unwrap_err(), "El archivo ha cambiado desde que se pidió; pídelo otra vez.");
        let rows: u64 = db.conn.query_row("SELECT count(*) FROM file_transfers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert!(!d.path().join("files").exists());
    }

    #[cfg(unix)]
    #[test]
    fn stage_rejects_untrusted_paths_without_creating_transfers() {
        use std::{os::unix::fs::symlink, sync::mpsc, time::Duration};
        let d=tempfile::tempdir().unwrap(); let work=d.path().join("work"); fs::create_dir(&work).unwrap();
        let outside=d.path().join("outside"); fs::create_dir(&outside).unwrap(); let secret=outside.join("secret"); fs::write(&secret,b"secret").unwrap();
        symlink(&secret,work.join("link")).unwrap(); symlink(&outside,work.join("dirlink")).unwrap(); fs::hard_link(&secret,work.join("hard")).unwrap();
        rustix::fs::mknodat(rustix::fs::CWD,work.join("fifo"),rustix::fs::FileType::Fifo,rustix::fs::Mode::from_bits_truncate(0o600),rustix::fs::makedev(0,0)).unwrap();
        for path in [work.join("link"),work.join("dirlink/secret"),work.join("hard"),work.join("fifo"),work.join("../outside/secret")] {
            if path.file_name().is_none_or(|name| name != "fifo") {
                assert!(work_file_digest(&work, &path).is_err());
            }
            let (tx,rx)=mpsc::channel(); let dir=d.path().to_owned(); let work=work.clone();
            std::thread::spawn(move || { let db=Store::open_in_memory().unwrap(); let store=FileStore::new(&db,&dir); let to=FileParty { kind:FilePartyKind::Control,id:Some("control".into()) }; let result=store.stage_local(&path,&work,to,None); let rows=db.conn.query_row("SELECT count(*) FROM file_transfers",[],|r|r.get::<_,u64>(0)).unwrap(); tx.send((result.is_err(),rows)).unwrap(); });
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(),(true,0));
            assert!(!d.path().join("files").exists());
        }
        fs::rename(&work,d.path().join("old-work")).unwrap(); symlink(&outside,&work).unwrap();
        let db=Store::open_in_memory().unwrap(); let store=FileStore::new(&db,d.path()); let to=FileParty { kind:FilePartyKind::Control,id:Some("control".into()) };
        assert!(store.stage_local(&work.join("secret"),&work,to,None).is_err());
        assert_eq!(db.conn.query_row("SELECT count(*) FROM file_transfers",[],|r|r.get::<_,u64>(0)).unwrap(),0);
        assert!(!d.path().join("files").exists()); assert_eq!(fs::read(secret).unwrap(),b"secret");
    }

    #[cfg(unix)]
    #[test]
    fn stage_normalizes_inner_components_and_trusted_prefix() {
        use std::os::unix::fs::symlink;
        let d=tempfile::tempdir().unwrap(); let real=d.path().join("real"); fs::create_dir(&real).unwrap();
        symlink(&real,d.path().join("alias")).unwrap();
        let work=d.path().join("alias/work"); fs::create_dir_all(work.join("sub")).unwrap(); fs::write(work.join("file"),b"safe").unwrap();
        let db=Store::open_in_memory().unwrap(); let store=FileStore::new(&db,d.path());
        let to=FileParty { kind:FilePartyKind::Control,id:Some("control".into()) };
        let id=store.stage_local(&work.join("sub/../file"),&work,to,None).unwrap();
        assert_eq!(fs::read(store.path_of(&id).unwrap()).unwrap(),b"safe");
    }

    #[test]
    fn stage_local_enforces_workspace_and_size() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let work=d.path().join("work"); std::fs::create_dir(&work).unwrap();
        let outside=d.path().join("outside.pdf"); std::fs::write(&outside,b"outside").unwrap();
        let inside=work.join("inside.pdf"); std::fs::write(&inside,b"inside").unwrap();
        let to=FileParty { kind:FilePartyKind::Control,id:Some("control".into()) };
        assert_eq!(s.stage_local(&outside,&work,to.clone(),None).unwrap_err(),"Ruta fuera del espacio de Nova");
        #[cfg(unix)] { let link=work.join("escape.pdf"); std::os::unix::fs::symlink(&outside,&link).unwrap(); assert_eq!(s.stage_local(&link,&work,to.clone(),None).unwrap_err(),"Ruta fuera del espacio de Nova"); }
        let big=work.join("big.pdf"); std::fs::File::create(&big).unwrap().set_len(MAX_FILE_SIZE+1).unwrap();
        assert!(s.stage_local(&big,&work,to.clone(),None).is_err());
        assert!(s.stage_local(&work,&work,to.clone(),None).is_err());
        let id=s.stage_local(&inside,&work,to.clone(),None).unwrap();
        let transfer=s.get(&id).unwrap(); assert_eq!(transfer.state,"received"); assert_eq!(transfer.offer.from,FileParty { kind:FilePartyKind::Core,id:None }); assert_eq!(transfer.offer.to,to);
        assert_eq!(transfer.offer.sha256,format!("{:x}",Sha256::digest(b"inside"))); assert_eq!(std::fs::read(s.path_of(&id).unwrap()).unwrap(),b"inside");
        assert!(format!("{:?}",db.list_audit().unwrap()).contains("inside.pdf"));
    }
    #[test]
    fn recovery_ignores_cleanup_failures_after_reset() {
        const CHILD: &str = "NOVA_FILE_RECOVERY_CLEANUP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "services::file_store::tests::recovery_ignores_cleanup_failures_after_reset", "--nocapture"]).env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert_eq!(String::from_utf8_lossy(&output.stderr), "attachment recovery: cleanup failed\n");
            return;
        }
        let d = tempfile::tempdir().unwrap(); let db = Store::open_in_memory().unwrap(); let store = FileStore::new(&db, d.path());
        let o = received_file(&store, "pending", b"data"); store.begin_delivery(&o.transfer_id).unwrap();
        let done = received_file(&store, "finished", b"other"); store.begin_delivery(&done.transfer_id).unwrap(); store.delivered(&done.transfer_id, "destination").unwrap();
        fs::create_dir(store.path_of(&done.transfer_id).unwrap()).unwrap();
        store.recover_deliveries().unwrap();
        assert_eq!(store.get(&o.transfer_id).unwrap().state, "received");
        assert_eq!(store.get(&done.transfer_id).unwrap().state, "delivered");
        assert_eq!(fs::read(store.path_of(&o.transfer_id).unwrap()).unwrap(), b"data");
    }

    #[cfg(unix)]
    #[test]
    fn failed_recovered_attachment_remains_retryable() {
        const CHILD: &str = "NOVA_ATTACHMENT_RECOVERY_FAILURE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "services::file_store::tests::failed_recovered_attachment_remains_retryable", "--nocapture"]).env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert_eq!(String::from_utf8_lossy(&output.stderr), "attachment recovery: attachment unavailable\n");
            return;
        }
        let d = tempfile::tempdir().unwrap(); let db = Store::open_in_memory().unwrap(); let store = FileStore::new(&db, d.path());
        let work = d.path().join("work"); let dir = work.join("attachments/chat"); fs::create_dir_all(&dir).unwrap();
        let mut o = offer(b"image-data"); o.name = "image.png".into(); o.mime = "image/png".into();
        store.offer(&o, o.from.clone()).unwrap(); store.chunk(&o.transfer_id, 0, &STANDARD.encode(b"image-data")).unwrap(); store.done(&o.transfer_id).unwrap();
        let source = store.path_of(&o.transfer_id).unwrap(); let dest = dir.join("image.png"); let extra = d.path().join("extra");
        fs::hard_link(&source, &dest).unwrap(); fs::hard_link(&source, &extra).unwrap();
        assert_eq!(store.take_attachment(&o.transfer_id, "sender", "chat", &work).unwrap_err(), "Adjunto no válido");
        assert_eq!(store.get(&o.transfer_id).unwrap().state, "received"); assert_eq!(fs::read(&source).unwrap(), b"image-data");
        fs::remove_file(extra).unwrap();
        let attachment = store.take_attachment(&o.transfer_id, "sender", "chat", &work).unwrap();
        assert_eq!(BrainRoot::open(&work).unwrap().read(Path::new(&attachment.rel_path), 1024).unwrap(), b"image-data");
        assert_eq!(store.get(&o.transfer_id).unwrap().state, "delivered");
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_attachment_delivery_recovers_both_link_states() {
        use std::os::unix::fs::MetadataExt;
        let d = tempfile::tempdir().unwrap(); let db = Store::open_in_memory().unwrap(); let store = FileStore::new(&db, d.path());
        let work = d.path().join("work"); let dir = work.join("attachments/chat"); fs::create_dir_all(&dir).unwrap();
        let mut o = offer(b"image-data"); o.name = "image.png".into(); o.mime = "image/png".into();
        store.offer(&o, o.from.clone()).unwrap(); store.chunk(&o.transfer_id, 0, &STANDARD.encode(b"image-data")).unwrap(); store.done(&o.transfer_id).unwrap();
        let source = store.path_of(&o.transfer_id).unwrap(); let dest = dir.join("image.png");
        fs::hard_link(&source, &dest).unwrap(); assert_eq!(fs::metadata(&dest).unwrap().nlink(), 2);
        assert!(BrainRoot::open(&work).unwrap().read(Path::new("attachments/chat/image.png"), 1024).is_err());
        let attachment = store.take_attachment(&o.transfer_id, "sender", "chat", &work).unwrap();
        assert_eq!(attachment.rel_path, "attachments/chat/image.png");
        assert_eq!(BrainRoot::open(&work).unwrap().read(Path::new(&attachment.rel_path), 1024).unwrap(), b"image-data");
        fs::hard_link(&dest, &source).unwrap(); assert_eq!(fs::metadata(&dest).unwrap().nlink(), 2);
        store.recover_deliveries().unwrap();
        assert_eq!(BrainRoot::open(&work).unwrap().read(Path::new(&attachment.rel_path), 1024).unwrap(), b"image-data");
        assert!(!source.exists());
    }

    #[cfg(unix)]
    #[test]
    fn attachment_rejects_symlinked_directories() {
        use std::os::unix::fs::{symlink,PermissionsExt};
        for kind in ["work", "attachments", "conversation"] {
            let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=FileStore::new(&db,d.path());
            let outside=d.path().join("outside"); fs::create_dir(&outside).unwrap(); fs::set_permissions(&outside,fs::Permissions::from_mode(0o755)).unwrap();
            let work=d.path().join("work");
            match kind {
                "work" => symlink(&outside,&work).unwrap(),
                "attachments" => { fs::create_dir(&work).unwrap(); symlink(&outside,work.join("attachments")).unwrap(); },
                _ => { fs::create_dir_all(work.join("attachments")).unwrap(); symlink(&outside,work.join("attachments/chat")).unwrap(); },
            }
            let mut o=offer(b"data"); o.name="image.png".into(); o.mime="image/png".into(); store.offer(&o,o.from.clone()).unwrap(); store.chunk(&o.transfer_id,0,&STANDARD.encode(b"data")).unwrap(); store.done(&o.transfer_id).unwrap();
            assert_eq!(store.take_attachment(&o.transfer_id,"sender","chat",&work).unwrap_err(),"Adjunto no válido", "{kind}");
            assert_eq!(store.get(&o.transfer_id).unwrap().state,"received"); assert_eq!(fs::read_dir(&outside).unwrap().count(),0);
            assert_eq!(fs::metadata(&outside).unwrap().permissions().mode() & 0o777,0o755);
        }
    }

    #[cfg(unix)]
    #[test]
    fn attachment_collision_with_symlink_uses_numbered_name() {
        use std::os::unix::fs::symlink;
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=FileStore::new(&db,d.path());
        let work=d.path().join("work"); let dir=work.join("attachments/chat"); fs::create_dir_all(&dir).unwrap();
        let outside=d.path().join("outside"); fs::write(&outside,b"secret").unwrap(); symlink(&outside,dir.join("image.png")).unwrap();
        let mut o=offer(b"data"); o.name="image.png".into(); o.mime="image/png".into(); store.offer(&o,o.from.clone()).unwrap(); store.chunk(&o.transfer_id,0,&STANDARD.encode(b"data")).unwrap(); store.done(&o.transfer_id).unwrap();
        let attachment=store.take_attachment(&o.transfer_id,"sender","chat",&work).unwrap();
        assert_eq!(attachment.rel_path,"attachments/chat/image (1).png");
        assert_eq!(fs::read(&outside).unwrap(),b"secret"); assert!(fs::symlink_metadata(dir.join("image.png")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(work.join(attachment.rel_path)).unwrap(),b"data"); assert_eq!(store.get(&o.transfer_id).unwrap().state,"delivered");
    }

    #[test]
    fn attachment_delivery_validates_and_preserves_existing_files() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let work=d.path().join("work"); let bytes=b"png data"; let mut o=offer(bytes); o.name="image.png".into(); o.mime="image/png".into();
        s.offer(&o,o.from.clone()).unwrap(); s.chunk(&o.transfer_id,0,&STANDARD.encode(bytes)).unwrap();
        assert_eq!(s.take_attachment(&o.transfer_id,"sender","conversation",&work).unwrap_err(),"Adjunto no válido");
        s.done(&o.transfer_id).unwrap();
        assert_eq!(s.take_attachment(&o.transfer_id,"foreign","conversation",&work).unwrap_err(),"Adjunto no válido");
        assert_eq!(s.take_attachment(&o.transfer_id,"sender","../escape",&work).unwrap_err(),"Adjunto no válido");
        assert_eq!(s.get(&o.transfer_id).unwrap().state,"received"); assert!(s.path_of(&o.transfer_id).unwrap().exists());
        let dir=work.join("attachments/conversation"); std::fs::create_dir_all(&dir).unwrap(); std::fs::write(dir.join("image.png"),b"existing").unwrap();
        let a=s.take_attachment(&o.transfer_id,"sender","conversation",&work).unwrap();
        assert_eq!(a.rel_path,"attachments/conversation/image (1).png"); assert_eq!(a.mime,"image/png"); assert_eq!(a.size,bytes.len() as u64); assert_eq!(a.image_b64.as_deref(),Some(STANDARD.encode(bytes).as_str()));
        assert_eq!(std::fs::read(dir.join("image.png")).unwrap(),b"existing"); assert_eq!(std::fs::read(work.join(&a.rel_path)).unwrap(),bytes);
        assert_eq!(s.get(&o.transfer_id).unwrap().state,"delivered"); assert!(!s.path_of(&o.transfer_id).unwrap().exists());
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,0o700); }
        assert_eq!(s.take_attachment(&o.transfer_id,"sender","conversation",&work).unwrap_err(),"Adjunto no válido");
    }
    #[test]
    fn attachment_image_types_and_size_limit() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let work=d.path().join("work"); std::fs::create_dir(&work).unwrap();
        for (index,mime,size,encoded) in [(0,"image/png",1,true),(1,"image/jpeg",1,true),(2,"image/gif",1,true),(3,"image/webp",1,true),(4,"image/png",5*1024*1024,true),(5,"image/png",5*1024*1024+1,false),(6,"application/pdf",1,false)] {
            let data=vec![42;size]; let mut o=offer(&data); o.transfer_id=format!("image-{index}"); o.name=format!("image-{index}"); o.mime=mime.into();
            s.offer(&o,o.from.clone()).unwrap(); for (i,chunk) in data.chunks(MAX_FILE_CHUNK_SIZE).enumerate() { s.chunk(&o.transfer_id,(i*MAX_FILE_CHUNK_SIZE) as u64,&STANDARD.encode(chunk)).unwrap(); } s.done(&o.transfer_id).unwrap();
            let result=s.take_attachment(&o.transfer_id,"sender","inbox",&work).unwrap();
            assert_eq!(result.image_b64.as_deref(),if encoded { Some(STANDARD.encode(&data)) } else { None }.as_deref());
            assert_eq!(std::fs::read(work.join(result.rel_path)).unwrap(),data);
        }
        let mut foreign=offer(b"x"); foreign.transfer_id="other-destination".into(); foreign.to=FileParty { kind:FilePartyKind::Node,id:Some("dest".into()) }; s.offer(&foreign,foreign.from.clone()).unwrap(); s.chunk(&foreign.transfer_id,0,&STANDARD.encode(b"x")).unwrap(); s.done(&foreign.transfer_id).unwrap();
        assert_eq!(s.take_attachment(&foreign.transfer_id,"sender","inbox",&work).unwrap_err(),"Adjunto no válido"); assert_eq!(s.get(&foreign.transfer_id).unwrap().state,"received");
    }
    #[test]
    fn fetch_registration_retention() {
        let d = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        let s = FileStore::new(&db, d.path());
        let to = FileParty { kind: FilePartyKind::Core, id: None };
        for id in ["legacy", "old", "boundary", "recent", "active", "delivered", "failed", "expired", "cancelled"] {
            s.register_fetch(id, "source", &to, None).unwrap();
        }
        assert!(db.conn.query_row("SELECT created_at FROM file_fetches WHERE id='recent'", [], |r| r.get::<_,i64>(0)).unwrap() > 0);
        let stamp = 200_000i64;
        db.conn.execute("UPDATE file_fetches SET created_at=100 WHERE id IN ('old','active','delivered','failed','expired','cancelled')", []).unwrap();
        db.conn.execute("UPDATE file_fetches SET created_at=0 WHERE id='legacy'", []).unwrap();
        db.conn.execute("UPDATE file_fetches SET created_at=?1 WHERE id='boundary'", [stamp-86400]).unwrap();
        db.conn.execute("UPDATE file_fetches SET created_at=?1 WHERE id='recent'", [stamp-86399]).unwrap();
        for id in ["active", "delivered", "failed", "expired", "cancelled"] {
            let mut o=offer(b"x"); o.transfer_id=id.into(); o.from=FileParty { kind:FilePartyKind::Node, id:Some("source".into()) }; o.to=to.clone();
            s.offer(&o,o.from.clone()).unwrap();
            if id != "active" { db.conn.execute("UPDATE file_transfers SET state=?2 WHERE id=?1", params![id,id]).unwrap(); }
        }
        s.cleanup_fetches(stamp).unwrap();
        let mut stmt=db.conn.prepare("SELECT id, created_at FROM file_fetches ORDER BY id").unwrap();
        let rows=stmt.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
        assert_eq!(rows, vec![("active".into(),100),("boundary".into(),stamp-86400),("legacy".into(),stamp),("recent".into(),stamp-86399)]);
        drop(stmt);
        s.cleanup_fetches(stamp + 86401).unwrap();
        let remaining: Vec<String> = db.conn.prepare("SELECT id FROM file_fetches ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_,_>>().unwrap();
        assert_eq!(remaining, vec!["active"]);
    }
    #[test]
    fn file_fetches_exist_in_migrated_schema() {
        let db=Store::open_in_memory().unwrap();
        assert_eq!(db.schema_version().unwrap(), crate::storage::SCHEMA_VERSION);
        let count: i64=db.conn.query_row("SELECT count(*) FROM file_fetches", [], |r|r.get(0)).unwrap();
        assert_eq!(count,0);
    }
    #[test]
    fn v14_fetch_migration_preserves_registration_and_grants_grace_period() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("core.db");
        drop(Store::open(&path).unwrap());
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute_batch("DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json;").unwrap();
        raw.execute("ALTER TABLE file_fetches DROP COLUMN created_at", []).unwrap();
        raw.execute("ALTER TABLE file_transfers DROP COLUMN session", []).unwrap();
        raw.execute("ALTER TABLE file_transfers DROP COLUMN note", []).unwrap();
        raw.execute("INSERT INTO file_fetches VALUES ('legacy','source','core',NULL,NULL)", []).unwrap();
        raw.execute("DROP TRIGGER pwa_session_revoke", []).unwrap();
        raw.execute("DROP TABLE pwa_sessions", []).unwrap();
        raw.execute("DROP TRIGGER push_subscription_revoke", []).unwrap();
        raw.execute("DROP TABLE push_subscriptions", []).unwrap();
        raw.execute("DROP TABLE pending_actions", []).unwrap();
        raw.execute("DROP TABLE pending_secret_proposals", []).unwrap();
        raw.execute("DROP TABLE secrets", []).unwrap();
        raw.execute("DROP TRIGGER trust_confirmation_revoke", []).unwrap();
        raw.execute("DROP TABLE trust_confirmations", []).unwrap();
        raw.pragma_update(None, "user_version", 14).unwrap();
        drop(raw);
        let db = Store::open(&path).unwrap();
        let s = FileStore::new(&db, d.path());
        assert_eq!(db.conn.query_row("SELECT created_at FROM file_fetches WHERE id='legacy'", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        s.cleanup_fetches(200_000).unwrap();
        assert_eq!(db.conn.query_row("SELECT created_at FROM file_fetches WHERE id='legacy'", [], |r| r.get::<_,i64>(0)).unwrap(), 200_000);
    }
    #[test]
    fn v13_fetch_migration_supports_missing_and_existing_table() {
        for existing in [false, true] {
            let d=tempfile::tempdir().unwrap(); let path=d.path().join("core.db");
            drop(Store::open(&path).unwrap());
            let raw=rusqlite::Connection::open(&path).unwrap();
            raw.execute_batch("DROP TABLE pending_skill_proposals; DROP TABLE repeated_requests; ALTER TABLE scheduled_tasks DROP COLUMN voice_targets_json; DROP TABLE voice_groups; ALTER TABLE attention DROP COLUMN question_json;").unwrap();
            raw.execute("ALTER TABLE file_transfers DROP COLUMN session",[]).unwrap();
            raw.execute("ALTER TABLE file_transfers DROP COLUMN note",[]).unwrap();
            if existing { raw.execute("ALTER TABLE file_fetches DROP COLUMN created_at",[]).unwrap(); raw.execute("INSERT INTO file_fetches VALUES ('keep','source','core',NULL,NULL)",[]).unwrap(); }
            else { raw.execute("DROP TABLE file_fetches",[]).unwrap(); }
            raw.execute("DROP TRIGGER pwa_session_revoke",[]).unwrap();
            raw.execute("DROP TABLE pwa_sessions",[]).unwrap();
            raw.execute("DROP TRIGGER push_subscription_revoke",[]).unwrap();
            raw.execute("DROP TABLE push_subscriptions",[]).unwrap();
            raw.execute("DROP TABLE pending_actions",[]).unwrap();
            raw.execute("DROP TABLE pending_secret_proposals",[]).unwrap();
            raw.execute("DROP TABLE secrets",[]).unwrap();
            raw.execute("DROP TRIGGER trust_confirmation_revoke",[]).unwrap();
            raw.execute("DROP TABLE trust_confirmations",[]).unwrap();
            raw.pragma_update(None,"user_version",13).unwrap(); drop(raw);
            let db=Store::open(&path).unwrap(); assert_eq!(db.schema_version().unwrap(),crate::storage::SCHEMA_VERSION);
            let s=FileStore::new(&db,d.path()); let mut o=offer(b"x");
            o.from=FileParty { kind:FilePartyKind::Node, id:Some("source".into()) };
            s.register_fetch(&o.transfer_id,"source",&o.to,None).unwrap();
            assert_eq!(s.offer(&o,o.from.clone()).unwrap(),0);
            if existing { assert_eq!(db.conn.query_row("SELECT count(*) FROM file_fetches WHERE id='keep'",[],|r|r.get::<_,i64>(0)).unwrap(),1); }
        }
    }
    #[test]
    fn received_expiry_ignores_delivery_retries_but_receiving_uses_idle_time() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        received_file(&s,"retry",b"x"); let mut uploading=offer(b"xx"); uploading.transfer_id="uploading".into(); s.offer(&uploading,uploading.from.clone()).unwrap();
        let timestamp=now(); db.conn.execute("UPDATE file_transfers SET created_at=?1,updated_at=?1 WHERE id IN ('retry','uploading')",[timestamp-86400]).unwrap();
        for _ in 0..2 { s.begin_delivery("retry").unwrap(); s.delivery_failed("retry","offline").unwrap(); }
        s.chunk("uploading",0,&STANDARD.encode(b"x")).unwrap();
        let expired=s.expire(timestamp,86400).unwrap(); assert_eq!(expired.len(),1); assert_eq!(expired[0].offer.transfer_id,"retry");
        assert_eq!(s.get("retry").unwrap().state,"expired"); assert!(!s.path_of("retry").unwrap().exists());
        assert_eq!(s.get("uploading").unwrap().state,"receiving"); assert_eq!(s.get("uploading").unwrap().received,1); assert!(s.path_of("uploading").unwrap().exists());
    }
    #[test]
    fn registered_fetch_requires_exact_sender_destination_and_path() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let mut o=offer(b"x"); o.from=FileParty { kind:FilePartyKind::Node, id:Some("source".into()) }; o.to=FileParty { kind:FilePartyKind::Node, id:Some("dest".into()) }; o.path=Some("/tmp/right".into());
        s.register_fetch(&o.transfer_id,"source",&o.to,o.path.as_deref()).unwrap();
        assert!(s.register_fetch(&o.transfer_id,"other",&o.to,None).is_err());
        let mut bad=o.clone(); bad.path=Some("/tmp/wrong".into()); assert_eq!(s.offer(&bad,bad.from.clone()).unwrap_err(),FORBIDDEN_OFFER);
        bad=o.clone(); bad.to.id=Some("other".into()); assert_eq!(s.offer(&bad,bad.from.clone()).unwrap_err(),FORBIDDEN_OFFER);
        bad=o.clone(); bad.from.id=Some("other".into()); assert_eq!(s.offer(&bad,bad.from.clone()).unwrap_err(),FORBIDDEN_OFFER);
        assert!(s.get(&o.transfer_id).is_err()); assert!(!s.path_of(&o.transfer_id).unwrap().exists());
        assert_eq!(s.offer(&o,o.from.clone()).unwrap(),0); assert_eq!(s.get(&o.transfer_id).unwrap().offer,o);
        assert_eq!(s.offer(&o,o.from.clone()).unwrap(),0);
    }
    #[test]
    fn file_store_recovers_interrupted_deliveries() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        received_file(&s,"interrupted",b"data"); received_file(&s,"pending",b"data");
        s.begin_delivery("interrupted").unwrap();
        s.recover_deliveries().unwrap();
        assert_eq!(s.get("interrupted").unwrap().state,"received");
        assert_eq!(s.pending_deliveries(now()).unwrap().len(),2);
    }
    #[test]
    fn delivery_chunks_retry_and_completion() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let data=vec![42; 600*1024]; let o=received_file(&s,"delivery",&data);
        assert_eq!(s.pending_deliveries(now()).unwrap().len(),1);
        s.begin_delivery(&o.transfer_id).unwrap();
        let mut assembled=Vec::new(); for i in 0..3 { let (chunk,last)=s.delivery_chunk(&o.transfer_id,(i*MAX_FILE_CHUNK_SIZE) as u64).unwrap(); assert_eq!(last,i==2); assembled.extend(chunk); } assert_eq!(assembled,data);
        s.delivery_failed(&o.transfer_id,"offline").unwrap(); assert_eq!(s.get(&o.transfer_id).unwrap().state,"received");
        let error:String=db.conn.query_row("SELECT error FROM file_transfers WHERE id=?1",[&o.transfer_id],|r|r.get(0)).unwrap(); assert_eq!(error,"offline");
        s.begin_delivery(&o.transfer_id).unwrap(); s.delivered(&o.transfer_id,"/destination/doc.pdf").unwrap(); assert_eq!(s.get(&o.transfer_id).unwrap().state,"delivered"); assert!(!s.path_of(&o.transfer_id).unwrap().exists()); assert!(format!("{:?}",db.list_audit().unwrap()).contains("entregado"));
    }
    #[test]
    fn expiry_and_terminal_cleanup() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        received_file(&s,"old",b"old"); received_file(&s,"new",b"new");
        db.conn.execute("UPDATE file_transfers SET created_at=100,updated_at=100 WHERE id='old'",[]).unwrap(); db.conn.execute("UPDATE file_transfers SET created_at=101,updated_at=101 WHERE id='new'",[]).unwrap();
        let expired=s.expire(100+86400,86400).unwrap(); assert_eq!(expired.len(),1); assert_eq!(expired[0].offer.transfer_id,"old"); assert_eq!(expired[0].state,"expired"); assert!(!s.path_of("old").unwrap().exists()); assert_eq!(s.get("new").unwrap().state,"received");
        let mut receiving=offer(b"waiting"); receiving.transfer_id="receiving".into(); s.offer(&receiving,receiving.from.clone()).unwrap();
        received_file(&s,"delivering",b"sending"); s.begin_delivery("delivering").unwrap();
        db.conn.execute("UPDATE file_transfers SET created_at=100,updated_at=100 WHERE id IN ('receiving','delivering')",[]).unwrap();
        let expired=s.expire(100+86400,86400).unwrap(); assert_eq!(expired.len(),1); assert_eq!(expired[0].offer.transfer_id,"receiving"); assert_eq!(expired[0].state,"expired");
        assert_eq!(s.get("delivering").unwrap().state,"delivering"); assert!(s.path_of("delivering").unwrap().exists());
        std::fs::write(s.path_of("old").unwrap(),b"leftover").unwrap(); s.cleanup_terminal(100+86400).unwrap(); assert!(!s.path_of("old").unwrap().exists()); assert!(s.path_of("new").unwrap().exists());
    }
    #[test]
    fn core_sends_are_capped_at_eight_active() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let work=d.path().join("work"); std::fs::create_dir(&work).unwrap(); let path=work.join("test.txt"); std::fs::write(&path,b"x").unwrap();
        let to=FileParty { kind:FilePartyKind::Control,id:Some("control".into()) };
        let mut ids=Vec::new(); for _ in 0..8 { ids.push(s.stage_local(&path,&work,to.clone(),None).unwrap()); }
        assert_eq!(s.stage_local(&path,&work,to.clone(),None).unwrap_err(),"Demasiados envíos de Nova en curso");
        assert_eq!(s.pending_deliveries(now()).unwrap().len(),8);
        assert_eq!(std::fs::read_dir(d.path().join("files")).unwrap().count(),8);
        s.cancel(&ids[0]).unwrap();
        let replacement=s.stage_local(&path,&work,to,None).unwrap();
        assert_eq!(s.get(&replacement).unwrap().state,"received");
    }
    #[test]
    fn core_send_limit_is_atomic_across_connections() {
        let d=tempfile::tempdir().unwrap();
        let db_path=d.path().join("core.db"); drop(Store::open(&db_path).unwrap());
        let work=d.path().join("work"); std::fs::create_dir(&work).unwrap(); let path=work.join("test.txt"); std::fs::write(&path,b"x").unwrap();
        let barrier=std::sync::Arc::new(std::sync::Barrier::new(12));
        let threads:Vec<_>=(0..12).map(|_| {
            let dir=d.path().to_owned(); let work=work.clone(); let path=path.clone(); let db_path=db_path.clone(); let barrier=barrier.clone();
            std::thread::spawn(move || {
                let db=Store::open(db_path).unwrap(); let s=FileStore::new(&db,&dir);
                barrier.wait();
                s.stage_local(&path,&work,FileParty { kind:FilePartyKind::Control,id:Some("control".into()) },None)
            })
        }).collect();
        let results:Vec<_>=threads.into_iter().map(|t|t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r|r.is_ok()).count(),8,"{results:?}");
        assert!(results.iter().filter_map(|r|r.as_ref().err()).all(|e|e=="Demasiados envíos de Nova en curso"),"{results:?}");
        assert_eq!(std::fs::read_dir(d.path().join("files")).unwrap().count(),8);
    }
    #[test]
    fn sender_limit_counts_active_and_allows_resume_and_other_sender() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let mut a=offer(b"x"); a.transfer_id="a".into(); s.offer(&a,a.from.clone()).unwrap();
        received_file(&s,"b",b"b"); received_file(&s,"c",b"c"); s.begin_delivery("c").unwrap();
        let mut fourth=offer(b"x"); fourth.transfer_id="fourth".into(); s.offer(&fourth,fourth.from.clone()).unwrap();
        let mut fifth=offer(b"x"); fifth.transfer_id="fifth".into();
        assert_eq!(s.offer(&fifth,fifth.from.clone()).unwrap_err(),"Demasiados archivos en curso");
        assert!(s.get("fifth").is_err()); assert!(!s.path_of("fifth").unwrap().exists());
        assert_eq!(s.offer(&a,a.from.clone()).unwrap(),0);
        fifth.from.id=Some("other".into()); assert_eq!(s.offer(&fifth,fifth.from.clone()).unwrap(),0);
        s.cancel("fourth").unwrap(); let mut replacement=offer(b"x"); replacement.transfer_id="replacement".into(); assert_eq!(s.offer(&replacement,replacement.from.clone()).unwrap(),0);
    }
    #[cfg(unix)]
    #[test]
    fn free_space_reserves_remaining_active_bytes_and_margin() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let mut active=offer(b"abc"); active.transfer_id="active".into(); s.offer(&active,active.from.clone()).unwrap();
        let disk=rustix::fs::statvfs(d.path()).unwrap(); let free=disk.f_bavail.saturating_mul(disk.f_frsize);
        assert!(free > 1_073_741_824 + 2 && free < i64::MAX as u64);
        db.conn.execute("UPDATE file_transfers SET size=?1,received=1 WHERE id='active'",[free - 536_870_912]).unwrap();
        let mut next=offer(b"xx"); next.transfer_id="next".into(); next.from.id=Some("other".into());
        assert_eq!(s.offer(&next,next.from.clone()).unwrap_err(),"No hay espacio suficiente en el servidor");
        assert!(s.get("next").is_err()); assert!(!s.path_of("next").unwrap().exists());
    }
    #[test]
    fn resumed_offer_recovers_shorter_temp_file() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path());
        let o=offer(b"abcdef"); s.offer(&o,o.from.clone()).unwrap();
        assert_eq!(s.chunk(&o.transfer_id,0,&STANDARD.encode(b"abcde")).unwrap(),5);
        OpenOptions::new().write(true).open(s.path_of(&o.transfer_id).unwrap()).unwrap().set_len(3).unwrap();
        assert_eq!(s.offer(&o,o.from.clone()).unwrap(),3);
        assert_eq!(s.get(&o.transfer_id).unwrap().received,3);
        assert_eq!(s.chunk(&o.transfer_id,3,&STANDARD.encode(b"def")).unwrap(),6);
        s.done(&o.transfer_id).unwrap(); assert_eq!(s.get(&o.transfer_id).unwrap().state,"received");
    }
    #[test]
    fn upload_resume_and_audit() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path()); let bytes=b"private content to never audit"; let o=offer(bytes);
        assert_eq!(s.offer(&o,o.from.clone()).unwrap(),0);
        assert_eq!(s.chunk(&o.transfer_id,0,&STANDARD.encode(&bytes[..5])).unwrap(),5);
        assert_eq!(s.offer(&o,o.from.clone()).unwrap(),5);
        assert_eq!(s.chunk(&o.transfer_id,5,&STANDARD.encode(&bytes[5..])).unwrap(),bytes.len() as u64);
        s.done(&o.transfer_id).unwrap(); assert_eq!(s.get(&o.transfer_id).unwrap().state,"received"); assert_eq!(std::fs::read(s.path_of(&o.transfer_id).unwrap()).unwrap(),bytes);
        let audit=format!("{:?}",db.list_audit().unwrap()); assert!(!audit.contains("private content")); assert!(audit.contains("doc.pdf")); assert!(audit.contains(&o.sha256[..12])); assert!(audit.contains("sender"));
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(d.path().join("files")).unwrap().permissions().mode() & 0o777,0o700); assert_eq!(std::fs::metadata(s.path_of(&o.transfer_id).unwrap()).unwrap().permissions().mode() & 0o777,0o600); }
    }
    #[test]
    fn corrupted_and_cancelled() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path()); let o=offer(b"good"); s.offer(&o,o.from.clone()).unwrap(); s.chunk(&o.transfer_id,0,&STANDARD.encode(b"evil")).unwrap(); assert_eq!(s.done(&o.transfer_id).unwrap_err(),"El archivo llegó dañado"); assert_eq!(s.get(&o.transfer_id).unwrap().state,"failed"); assert!(!s.path_of(&o.transfer_id).unwrap().exists());
        let mut o=offer(b"hello"); o.transfer_id="another".into(); s.offer(&o,o.from.clone()).unwrap(); s.cancel(&o.transfer_id).unwrap(); assert_eq!(s.get(&o.transfer_id).unwrap().state,"cancelled"); assert!(!s.path_of(&o.transfer_id).unwrap().exists());
    }
    #[test]
    fn rejects_invalid_requests_without_mutation() {
        let d=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=FileStore::new(&db,d.path()); let o=offer(b"abcdef");
        let mut invalid=o.clone(); invalid.size=MAX_FILE_SIZE+1; assert!(s.offer(&invalid,o.from.clone()).is_err()); assert!(s.get(&o.transfer_id).is_err());
        let other=FileParty { kind:FilePartyKind::Control, id:Some("spoof".into()) }; assert!(s.offer(&o,other).is_err()); assert!(s.get(&o.transfer_id).is_err());
        s.offer(&o,o.from.clone()).unwrap(); let mut different=o.clone(); different.name="other".into(); assert!(s.offer(&different,o.from.clone()).is_err());
        assert!(s.chunk(&o.transfer_id,4,&STANDARD.encode(b"x")).unwrap_err().contains('0')); assert!(s.chunk(&o.transfer_id,0,"not base64!").is_err()); assert!(s.chunk(&o.transfer_id,0,&STANDARD.encode(vec![0; MAX_FILE_CHUNK_SIZE+1])).is_err());
        assert_eq!(s.get(&o.transfer_id).unwrap().received,0); assert_eq!(std::fs::metadata(s.path_of(&o.transfer_id).unwrap()).unwrap().len(),0);
    }
}
