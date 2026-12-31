use std::{fs, os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::{Path, PathBuf}};
use serde::{Deserialize, Serialize};
use crate::brain_fs::BrainRoot;
use super::{archive::{self, BackupError, BackupInfo, Kind}, collect::Warning, policy::{self, Attempts}, seal::BackupKeys};

pub(crate) struct Manager { state: PathBuf }
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub(crate) struct Status { pub last_ok: Option<Done>, pub last_failure: Option<Failed>, #[serde(default)] pub attempts: Attempts, #[serde(default)] pub last_complete: Option<String> }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct Done { pub at: i64, pub file: String, pub bytes: u64, pub automatic: bool, pub warnings: Vec<String> }
#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct Failed { pub at: i64, pub automatic: bool, pub message: String }
#[derive(Debug)]
pub(crate) enum RunError { NotConfigured, Busy, Failed(String) }

impl Manager {
    pub(crate) fn new(state: impl Into<PathBuf>) -> Self { Self { state: state.into() } }
    fn dir(&self) -> PathBuf { self.state.join("backups") }
    fn keys(&self) -> PathBuf { self.dir().join("keys.json") }
    fn lock(&self) -> Result<fs::File, RunError> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(self.dir())
            .map_err(|_| RunError::Failed("No se pudo bloquear la copia.".into()))?;
        let file=fs::OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32).open(self.dir().join(".lock"))
            .map_err(|_| RunError::Failed("No se pudo bloquear la copia.".into()))?;
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(1);
        loop {
            match rustix::fs::flock(&file,rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(file),
                Err(e) if e==rustix::io::Errno::AGAIN => {
                    let remaining=deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() { return Err(RunError::Busy); }
                    std::thread::sleep(remaining.min(std::time::Duration::from_millis(20)));
                    if std::time::Instant::now() >= deadline { return Err(RunError::Busy); }
                }
                Err(_) => return Err(RunError::Failed("No se pudo bloquear la copia.".into())),
            }
        }
    }
    pub(crate) fn configured(&self) -> bool { self.keys().exists() }
    pub(crate) fn set_passphrase(&self, current: Option<&str>, new: &str, allow_first: bool) -> Result<(), String> {
        let _guard=self.lock().map_err(|_| "No se pudo bloquear la copia.".to_string())?;
        if self.configured() {
            let keys = BackupKeys::load(&self.keys()).map_err(|_| "No se pudieron leer las claves.".to_string())?;
            if !current.is_some_and(|p| keys.verify_passphrase(p)) { return Err("Contraseña actual incorrecta.".into()); }
        } else if !allow_first {
            return Err("Falta autorización.".into());
        }
        let keys = BackupKeys::create(new).map_err(|_| "No se pudo crear la contraseña de copia.".to_string())?;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(self.dir()).map_err(|_| "No se pudo guardar la contraseña.".to_string())?;
        keys.save(&self.keys()).map_err(|_| "No se pudo guardar la contraseña.".to_string())
    }
    pub(crate) fn status(&self) -> Status {
        BrainRoot::open(&self.dir()).and_then(|root| root.read(Path::new("status.json"), 1024 * 1024)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }
    fn legacy_status(&self) -> bool {
        BrainRoot::open(&self.dir()).and_then(|root| root.read(Path::new("status.json"), 1024 * 1024)).ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|value| value.as_object().is_some_and(|object| !object.contains_key("last_complete")))
    }
    fn save_status(&self, status: &Status) -> Result<(), String> {
        let data=serde_json::to_vec(status).map_err(|_| "No se pudo guardar el estado.".to_string())?;
        BrainRoot::open(&self.dir()).and_then(|root| root.write_atomic(Path::new("status.json"), &data, 0o600)).map_err(|_| "No se pudo guardar el estado.".to_string())
    }
    pub(crate) fn due(&self, now: i64) -> bool { self.configured() && policy::due(&self.status().attempts, now, crate::services::time_zone::current()) }
    pub(crate) fn list(&self) -> std::io::Result<Vec<BackupInfo>> { archive::list(&self.dir()) }
    pub(crate) fn path_of(&self, file: &str) -> Option<PathBuf> {
        self.list().ok()?.iter().any(|info| info.file == file).then(|| self.dir().join(file))
    }
    pub(crate) fn delete(&self, file: &str) -> Result<(), String> {
        let _guard=self.lock().map_err(|_| "No se pudo bloquear la copia.".to_string())?;
        let all=self.list().map_err(|_| "No se pudieron listar las copias.".to_string())?;
        if !all.iter().any(|info| info.file == file) { return Err("Copia no encontrada.".into()); }
        if all.len() <= 1 { return Err("No se puede borrar la última copia.".into()); }
        fs::remove_file(self.dir().join(file)).map_err(|_| "No se pudo borrar la copia.".into())
    }
    pub(crate) fn run(&self, kind: Kind, now: i64) -> Result<Done, RunError> {
        self.run_inner(kind, now, |state,keys,dest,kind,now| archive::create(state,keys,dest,kind,now,&archive::disk_space))
    }
    fn run_inner(&self, kind: Kind, now: i64, create: impl FnOnce(&Path, &BackupKeys, &Path, Kind, i64) -> Result<(BackupInfo, Vec<Warning>), BackupError>) -> Result<Done, RunError> {
        let tz = crate::services::time_zone::current();
        let _guard=match self.lock() {
            Ok(guard) => guard,
            Err(RunError::Failed(message)) => {
                if kind==Kind::Automatic && self.configured() {
                    let mut status=self.status();
                    status.last_failure=Some(Failed { at:now,automatic:true,message:message.clone() });
                    status.attempts=policy::after(&status.attempts,now,false,tz);
                    if let Err(error)=self.save_status(&status) { eprintln!("backup: status: {error}"); }
                }
                return Err(RunError::Failed(message));
            }
            Err(error) => return Err(error),
        };
        if !self.configured() { return Err(RunError::NotConfigured); }
        let automatic=kind==Kind::Automatic;
        let mut status=self.status();
        let result=BackupKeys::load(&self.keys()).map_err(|_| BackupError::Keys)
            .and_then(|keys| create(&self.state,&keys,&self.dir(),kind,now));
        match result {
            Ok((info,warnings)) => {
                let mut done=Done { at:now,file:info.file,bytes:info.bytes,automatic,warnings:warnings.into_iter().map(|w| w.code()).collect() };
                let incomplete=done.warnings.iter().any(|w| w.starts_with("incomplete:") || w=="memory_busy" || w=="memory_unreadable");
                let all = self.list();
                if !incomplete { status.last_complete=Some(done.file.clone()); }
                else if let Ok(ref all) = all {
                    let missing = status.last_complete.as_ref().is_some_and(|file| !all.iter().any(|item| &item.file == file));
                    if missing { status.last_complete=None; }
                    if status.last_complete.is_none() && (missing || self.legacy_status() || status.last_ok.as_ref().is_none_or(|ok| !ok.warnings.iter().any(|w| w.starts_with("incomplete:") || w=="memory_busy" || w=="memory_unreadable"))) {
                        status.last_complete=all.iter().filter(|item| item.created_at < now).max_by_key(|item| item.created_at).map(|item| item.file.clone());
                    }
                }
                status.last_failure=None;
                if automatic { status.attempts=policy::after(&status.attempts,now,true,tz); }
                status.last_ok=Some(done.clone()); if let Err(error)=self.save_status(&status) { eprintln!("backup: status: {error}"); }
                match all {
                    Ok(all) => for file in policy::to_delete(&all,now,tz) { if status.last_complete.as_deref()!=Some(&file) && fs::remove_file(self.dir().join(file)).is_err() && !done.warnings.iter().any(|w|w=="rotation") { done.warnings.push("rotation".into()); } },
                    Err(_) => done.warnings.push("rotation".into()),
                }
                if done.warnings.iter().any(|w| w == "rotation") { status.last_ok=Some(done.clone()); if let Err(error)=self.save_status(&status) { eprintln!("backup: status: {error}"); } }
                Ok(done)
            }
            Err(error) => {
                let message=error.to_string(); status.last_failure=Some(Failed { at:now,automatic,message:message.clone() });
                if automatic { status.attempts=policy::after(&status.attempts,now,false,tz); }
                if let Err(error)=self.save_status(&status) { eprintln!("backup: status: {error}"); } Err(RunError::Failed(message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::backup::{archive::{Kind, BackupError, BackupInfo, tests::{fixture, PASS, NOW}}, extract, seal::BackupKeys};
    use std::{fs, sync::Mutex};
    static TEST: Mutex<()> = Mutex::new(());
    fn setup() -> (tempfile::TempDir, Manager) {
        let (t,state,_,keys)=fixture();
        fs::create_dir(state.join("backups")).unwrap();
        keys.save(&state.join("backups/keys.json")).unwrap();
        (t,Manager::new(state))
    }
    fn simulated(m: &Manager, kind: Kind, now: i64, fail: bool) -> Result<Done,RunError> {
        m.run_inner(kind,now,|_,_,dest,kind,now| {
            if fail { return Err(BackupError::NoSpace); }
            let date=chrono::DateTime::from_timestamp(now,0).unwrap().format("%Y%m%d-%H%M%S");
            let file=format!("nova-{date}-{}.novabackup",if kind==Kind::Automatic {"auto"} else {"manual"});
            fs::write(dest.join(&file),b"x").unwrap();
            Ok((BackupInfo {file,bytes:1,created_at:now,kind},vec![]))
        })
    }
    fn incomplete(m: &Manager, now: i64, warning: Warning) -> Done {
        m.run_inner(Kind::Automatic,now,|_,_,dest,kind,now| {
            let date=chrono::DateTime::from_timestamp(now,0).unwrap().format("%Y%m%d-%H%M%S");
            let file=format!("nova-{date}-auto.novabackup"); fs::write(dest.join(&file),b"x").unwrap();
            Ok((BackupInfo {file,bytes:1,created_at:now,kind},vec![warning]))
        }).unwrap()
    }
    #[test] fn lock_retries_until_released() {
        let t=tempfile::tempdir().unwrap(); let m=Manager::new(t.path());
        let held=m.lock().unwrap();
        let releaser=std::thread::spawn(move || { std::thread::sleep(std::time::Duration::from_millis(200)); drop(held); });
        let started=std::time::Instant::now();
        let acquired=m.lock();
        releaser.join().unwrap();
        assert!(acquired.is_ok());
        assert!(started.elapsed() >= std::time::Duration::from_millis(180));
    }
    #[test] fn lock_times_out_when_held() {
        let t=tempfile::tempdir().unwrap(); let m=Manager::new(t.path());
        let _held=m.lock().unwrap();
        let started=std::time::Instant::now();
        assert!(matches!(m.lock(),Err(RunError::Busy)));
        let elapsed=started.elapsed();
        assert!(elapsed >= std::time::Duration::from_millis(950), "{elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
    }
    #[test] fn incomplete_rotation_preserves_last_complete() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        let old=simulated(&m,Kind::Automatic,NOW,false).unwrap();
        for day in 1..=10 {
            let warning=match day%3 { 0 => Warning::MemoryBusy, 1 => Warning::MemoryUnreadable, _ => Warning::Incomplete("brain/root/work") };
            incomplete(&m,NOW+day*86400,warning);
        }
        assert!(m.path_of(&old.file).is_some());
        assert_eq!(m.list().unwrap().len(),8);
        let new=simulated(&m,Kind::Automatic,NOW+11*86400,false).unwrap();
        assert!(m.path_of(&old.file).is_none()); assert!(m.path_of(&new.file).is_some());
    }
    #[test] fn incomplete_rotation_empty_start_is_bounded() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        for day in 0..30 { incomplete(&m,NOW+day*86400,Warning::MemoryBusy); }
        assert_eq!(m.list().unwrap().len(),7);
    }
    #[test] fn legacy_status_incomplete_rotation_preserves_newest_old() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        simulated(&m,Kind::Automatic,NOW,false).unwrap();
        let old=simulated(&m,Kind::Automatic,NOW+86400,false).unwrap();
        fs::write(m.dir().join("status.json"), br#"{"last_ok":null,"last_failure":null}"#).unwrap();
        for day in 2..32 { incomplete(&m,NOW+day*86400,Warning::MemoryBusy); }
        assert!(m.path_of(&old.file).is_some()); assert_eq!(m.list().unwrap().len(),8);
    }
    #[test] fn deleted_protected_copy_does_not_block_rotation() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        let old=simulated(&m,Kind::Automatic,NOW,false).unwrap();
        fs::remove_file(m.dir().join(old.file)).unwrap();
        for day in 1..=30 { incomplete(&m,NOW+day*86400,Warning::MemoryBusy); }
        assert!(m.list().unwrap().len()<=8);
    }
    #[test] fn backup_lock_failure_records_automatic_attempt() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        fs::create_dir(m.dir().join(".lock")).unwrap();
        assert!(matches!(m.run(Kind::Automatic,NOW),Err(RunError::Failed(_))));
        let status=m.status();
        assert_eq!(status.attempts.failures,1);
        assert!(status.last_failure.unwrap().automatic);
    }
    #[test] fn backup_status_write_failure_preserves_result_and_rotation() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        let old=simulated(&m,Kind::Automatic,NOW-86400*20,false).unwrap();
        fs::remove_file(m.dir().join("status.json")).unwrap();
        fs::create_dir(m.dir().join("status.json")).unwrap();
        assert!(simulated(&m,Kind::Automatic,NOW,false).is_ok());
        assert!(!m.dir().join(old.file).exists());
        assert!(matches!(simulated(&m,Kind::Automatic,NOW+1,true),Err(RunError::Failed(message)) if message==BackupError::NoSpace.to_string()));
    }
    #[test] fn lifecycle_and_rotation() {
        let _guard=TEST.lock().unwrap(); let (_t,m)=setup();
        const NOW: i64 = 1699964000;
        let old=simulated(&m,Kind::Automatic,NOW-86400*20,false).unwrap();
        assert!(matches!(simulated(&m,Kind::Automatic,NOW,true),Err(RunError::Failed(_))));
        assert!(m.path_of(&old.file).is_some()); assert_eq!(m.status().last_failure.unwrap().message,BackupError::NoSpace.to_string());
        assert!(!m.due(NOW+3599)); assert!(m.due(NOW+3600));
        let done=simulated(&m,Kind::Automatic,NOW+3600,false).unwrap();
        assert!(m.status().last_failure.is_none()); assert_eq!(m.status().last_ok.unwrap().file,done.file); assert!(!m.due(NOW+7200));
        assert!(m.path_of(&old.file).is_none()); assert!(m.path_of("../x").is_none()); assert!(m.path_of("unknown").is_none());
        assert!(m.delete(&done.file).is_err());
        let manual=simulated(&m,Kind::Manual,NOW+7200,false).unwrap(); assert!(m.delete(&manual.file).is_ok()); assert!(m.path_of(&done.file).is_some());
        fs::write(m.state.join("backups/status.json"),b"bad").unwrap(); assert!(m.status().last_ok.is_none());
    }
    #[test] fn configuration_busy_and_restore() {
        let _guard=TEST.lock().unwrap(); let (t,state,_,_)=fixture(); let m=Manager::new(state);
        assert!(!m.configured()); assert!(matches!(m.run(Kind::Manual,NOW),Err(RunError::NotConfigured)));
        fs::create_dir_all(m.state.join("backups")).unwrap(); BackupKeys::create_test(PASS).unwrap().save(&m.state.join("backups/keys.json")).unwrap();
        assert!(m.set_passphrase(Some("wrong"),"another good password", true).is_err());
        assert!(m.set_passphrase(Some(PASS),"another good password", true).is_ok());
        assert!(BackupKeys::load(&m.state.join("backups/keys.json")).unwrap().verify_passphrase("another good password"));
        let lock_path=m.state.join("backups/.lock");
        let first=fs::OpenOptions::new().read(true).write(true).create(true).open(&lock_path).unwrap();
        let second=fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap();
        rustix::fs::flock(&first,rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(rustix::fs::flock(&second,rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err());
        assert!(matches!(m.run(Kind::Manual,NOW),Err(RunError::Busy)));
        assert!(m.set_passphrase(Some("another good password"),"third password", true).is_err());
        assert!(m.delete("missing").is_err());
        assert!(m.list().unwrap().is_empty());
        drop(first); drop(second);
        let done=m.run(Kind::Manual,NOW).unwrap(); let path=m.path_of(&done.file).unwrap();
        let restored=extract::extract("another good password",&path,&t.path().join("restored"),42).unwrap();
        assert!(restored.excluded.iter().any(|s|s=="backups")); assert!(!t.path().join("restored/backups").exists());
    }
}
