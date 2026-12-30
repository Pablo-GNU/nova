use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::PathBuf, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use crate::services::backup::{archive::Kind, manager::Manager};
use zeroize::Zeroizing;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal { Invalid, WrongAccount, WrongPassphrase, NotConfigured, Busy, NotFound, LastCopy, Unavailable }
pub(crate) struct WebBackups { manager: Arc<Manager>, running: Arc<AtomicBool> }
struct Running(Arc<AtomicBool>);
impl Drop for Running {
    fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); }
}

impl WebBackups {
    pub(crate) fn new(state_dir: PathBuf) -> Self { Self { manager: Arc::new(Manager::new(state_dir)), running: Arc::new(AtomicBool::new(false)) } }
    pub(crate) async fn view(&self) -> Result<serde_json::Value, Refusal> {
        let manager = self.manager.clone();
        let running = self.running.clone();
        tokio::task::spawn_blocking(move || {
            let running = running.load(Ordering::SeqCst);
            let status = manager.status();
            let items = manager.list().map_err(|_| Refusal::Unavailable)?.into_iter().map(|item| serde_json::json!({
                "file": item.file, "at": item.created_at, "bytes": item.bytes, "automatic": item.kind == Kind::Automatic
            })).collect::<Vec<_>>();
            let failure = status.last_failure.filter(|failure| status.last_ok.as_ref().is_none_or(|ok| failure.at > ok.at));
            Ok(serde_json::json!({
                "configured": manager.configured(), "running": running,
                "lastOk": status.last_ok.map(|ok| serde_json::json!({"at":ok.at,"bytes":ok.bytes,"automatic":ok.automatic,"warnings":ok.warnings.iter().map(|w| crate::services::backup::warning_text(w)).collect::<Vec<_>>()})),
                "lastFailure": failure.map(|f| serde_json::json!({"at":f.at,"automatic":f.automatic,"message":f.message})),
                "items": items
            }))
        }).await.map_err(|_| Refusal::Unavailable)?
    }
    pub(crate) fn configured(&self) -> bool { self.manager.configured() }
    pub(crate) async fn set_passphrase(&self, current: Option<String>, new: String, allow_first: bool) -> Result<(), Refusal> {
        let current = current.map(Zeroizing::new);
        let new = Zeroizing::new(new);
        if !(12..=256).contains(&new.chars().count()) { return Err(Refusal::Invalid); }
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || {
            manager.set_passphrase(current.as_deref().map(String::as_str), &new, allow_first).map_err(|message| match message.as_str() {
                "Falta autorización." => Refusal::WrongAccount,
                "Contraseña actual incorrecta." => Refusal::WrongPassphrase,
                "No se pudo bloquear la copia." => Refusal::Busy,
                _ => Refusal::Unavailable,
            })
        }).await.map_err(|_| Refusal::Unavailable)?
    }
    pub(crate) async fn start(&self, now: i64) -> Result<(), Refusal> {
        if self.running.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() { return Err(Refusal::Busy); }
        let guard = Running(self.running.clone());
        let manager = self.manager.clone();
        let guard = tokio::task::spawn_blocking(move || {
            if manager.configured() { Ok(guard) } else { Err(Refusal::NotConfigured) }
        }).await.map_err(|_| Refusal::Unavailable)??;
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            if let Err(error) = manager.run(Kind::Manual, now) { eprintln!("No se pudo completar la copia de seguridad: {error:?}"); }
        });
        Ok(())
    }
    pub(crate) async fn open(&self, file: String) -> Result<(std::fs::File, u64), Refusal> {
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || {
            let path = manager.path_of(&file).ok_or(Refusal::NotFound)?;
            let file = OpenOptions::new().read(true).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path)
                .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) { Refusal::NotFound } else { Refusal::Unavailable })?;
            let metadata = file.metadata().map_err(|_| Refusal::Unavailable)?;
            if !metadata.is_file() { return Err(Refusal::NotFound); }
            Ok((file, metadata.len()))
        }).await.map_err(|_| Refusal::Unavailable)?
    }
    pub(crate) async fn delete(&self, file: String) -> Result<(), Refusal> {
        let manager = self.manager.clone();
        tokio::task::spawn_blocking(move || manager.delete(&file).map_err(|message| match message.as_str() {
            "Copia no encontrada." => Refusal::NotFound,
            "No se puede borrar la última copia." => Refusal::LastCopy,
            "No se pudo bloquear la copia." => Refusal::Busy,
            _ => Refusal::Unavailable,
        })).await.map_err(|_| Refusal::Unavailable)?
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read, os::unix::fs::symlink, time::Duration};
    const PASS: &str = "correct horse battery staple";
    const NEXT: &str = "another good passphrase";
    const NOW: i64 = 1700000000;
    fn setup() -> (tempfile::TempDir, WebBackups) {
        let dir = tempfile::tempdir().unwrap();
        rusqlite::Connection::open(dir.path().join("core.db")).unwrap().execute_batch("CREATE TABLE t(x)").unwrap();
        let web = WebBackups::new(dir.path().to_owned()); (dir, web)
    }
    #[tokio::test]
    async fn view_translates_warnings() {
        let (dir, web) = setup(); fs::create_dir(dir.path().join("backups")).unwrap();
        fs::write(dir.path().join("backups/status.json"), serde_json::json!({"last_ok":{"at":1,"file":"x","bytes":1,"automatic":false,"warnings":["incomplete:brain/root/work"]},"last_failure":null}).to_string()).unwrap();
        assert_eq!(web.view().await.unwrap()["lastOk"]["warnings"], serde_json::json!(["No se pudo copiar la carpeta de trabajo"]));
    }
    #[tokio::test]
    async fn passphrase_and_view() {
        let (_dir, web) = setup();
        assert_eq!(web.view().await.unwrap(), serde_json::json!({"configured":false,"running":false,"lastOk":null,"lastFailure":null,"items":[]}));
        assert_eq!(web.start(NOW).await, Err(Refusal::NotConfigured));
        assert_eq!(web.set_passphrase(None, "short".into(), true).await, Err(Refusal::Invalid));
        assert_eq!(web.set_passphrase(None, "x".repeat(257), true).await, Err(Refusal::Invalid));
        assert_eq!(web.set_passphrase(None, PASS.into(), false).await, Err(Refusal::WrongAccount));
        web.set_passphrase(None, PASS.into(), true).await.unwrap();
        assert_eq!(web.view().await.unwrap()["configured"], true);
        assert_eq!(web.set_passphrase(None, NEXT.into(), false).await, Err(Refusal::WrongPassphrase));
        assert_eq!(web.set_passphrase(Some("wrong".into()), NEXT.into(), false).await, Err(Refusal::WrongPassphrase));
        web.set_passphrase(Some(PASS.into()), NEXT.into(), false).await.unwrap();
        assert_eq!(web.set_passphrase(Some(PASS.into()), PASS.into(), false).await, Err(Refusal::WrongPassphrase));
    }
    #[tokio::test]
    async fn lifecycle_open_and_delete() {
        let (dir, web) = setup();
        web.set_passphrase(None, PASS.into(), true).await.unwrap();
        web.start(NOW).await.unwrap();
        assert_eq!(web.start(NOW).await, Err(Refusal::Busy));
        tokio::time::timeout(Duration::from_secs(30), async {
            loop { if !web.view().await.unwrap()["running"].as_bool().unwrap() { break; } tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
        let view = web.view().await.unwrap();
        assert_eq!(view["items"].as_array().unwrap().len(), 1, "{view}");
        assert_eq!(view["lastOk"]["at"], NOW);
        assert!(view["lastFailure"].is_null());
        let name = view["items"][0]["file"].as_str().unwrap().to_owned();
        let (mut file, len) = web.open(name.clone()).await.unwrap();
        let mut bytes = vec![]; file.read_to_end(&mut bytes).unwrap();
        assert_eq!(len, bytes.len() as u64);
        assert_eq!(bytes, fs::read(dir.path().join("backups").join(&name)).unwrap());
        assert_eq!(web.open("unknown".into()).await.unwrap_err(), Refusal::NotFound);
        assert_eq!(web.open("../keys.json".into()).await.unwrap_err(), Refusal::NotFound);
        let link = "nova-20231114-221321-manual.novabackup";
        symlink(dir.path().join("backups").join(&name), dir.path().join("backups").join(link)).unwrap();
        assert_eq!(web.open(link.into()).await.unwrap_err(), Refusal::NotFound);
        assert_eq!(web.delete("unknown".into()).await, Err(Refusal::NotFound));
        assert_eq!(web.delete(name).await, Err(Refusal::LastCopy));
    }
}
