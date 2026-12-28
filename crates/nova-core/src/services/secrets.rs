use std::{io::{Read, Write}, path::Path};
use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};

pub struct Secrets([u8; 32]);
impl Secrets {
    pub(crate) fn load_for_store(dir: &Path, store: &crate::storage::Store) -> Result<Self, String> {
        Self::load_for_store_inner(dir, store, false)
    }
    pub(crate) fn load_for_vault(dir: &Path, store: &crate::storage::Store) -> Result<Self, String> {
        Self::load_for_store_inner(dir, store, true)
    }
    fn load_for_store_inner(dir: &Path, store: &crate::storage::Store, vault: bool) -> Result<Self, String> {
        let saved: bool = store.conn.query_row("SELECT EXISTS(SELECT 1 FROM email_accounts) OR EXISTS(SELECT 1 FROM mcp_servers WHERE env_json <> '{}' OR headers_json <> '{}') OR EXISTS(SELECT 1 FROM secrets) OR EXISTS(SELECT 1 FROM push_subscriptions)", [], |r| r.get(0)).map_err(|e| if vault { "Error leyendo secretos".into() } else { e.to_string() })?;
        Self::load_inner(dir, saved, vault)
    }
    pub fn load(dir: &Path) -> Result<Self, String> {
        Self::load_with_saved_passwords(dir, false)
    }
    pub(crate) fn load_with_saved_passwords(dir: &Path, has_saved_passwords: bool) -> Result<Self, String> {
        Self::load_inner(dir, has_saved_passwords, false)
    }
    fn load_inner(dir: &Path, has_saved_passwords: bool, vault: bool) -> Result<Self, String> {
        #[cfg(not(unix))]
        { let _ = (dir, has_saved_passwords, vault); return Err("No se pueden verificar los permisos de la clave".into()); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let path = dir.join("secrets.key");
            static CREATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _guard = CREATE_LOCK.lock().map_err(|_| "Error creando clave".to_string())?;
            let mut key = [0u8; 32];
            let mut file = match std::fs::File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && has_saved_passwords => return Err("Falta la clave de cifrado; las contraseñas guardadas no se pueden leer".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let tmp = dir.join(format!("secrets.key.tmp-{}", std::process::id()));
                    let mut tmp_file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| format!("Error creando clave temporal: {e}"))?;
                    let result = (|| -> Result<(), String> {
                        getrandom::fill(&mut key).map_err(|e| format!("Error generando clave: {e}"))?;
                        tmp_file.write_all(&key).map_err(|e| format!("Error guardando clave: {e}"))?;
                        tmp_file.sync_all().map_err(|e| format!("Error guardando clave: {e}"))?;
                        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
                        match rustix::fs::renameat_with(rustix::fs::CWD, &tmp, rustix::fs::CWD, &path, rustix::fs::RenameFlags::NOREPLACE) {
                            Ok(()) | Err(rustix::io::Errno::EXIST) => {},
                            Err(e) => return Err(format!("Error publicando clave: {e}")),
                        }
                        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
                        match std::fs::hard_link(&tmp, &path) {
                            Ok(()) => {},
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {},
                            Err(e) => return Err(format!("Error publicando clave: {e}")),
                        }
                        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| format!("Error guardando directorio de clave: {e}"))?;
                        Ok(())
                    })();
                    let cleanup = std::fs::remove_file(&tmp);
                    result?;
                    if let Err(e) = cleanup { if e.kind() != std::io::ErrorKind::NotFound { return Err(format!("Error eliminando clave temporal: {e}")); } }
                    std::fs::File::open(&path).map_err(|e| if vault { "Clave ilegible".into() } else { format!("Error abriendo clave: {e}") })?
                },
                Err(e) => return Err(if vault { "Clave ilegible".into() } else { format!("Error abriendo clave: {e}") }),
            };
            let meta = file.metadata().map_err(|e| if vault { "Clave ilegible".into() } else { format!("Error comprobando clave: {e}") })?;
            if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
                return Err("La clave tiene permisos inseguros o no es un archivo normal".into());
            }
            let mut bytes = Vec::new();
            Read::by_ref(&mut file).take(33).read_to_end(&mut bytes).map_err(|e| if vault { "Clave ilegible".into() } else { format!("Error leyendo clave: {e}") })?;
            if bytes.len() != 32 { return Err("La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas".into()); }
            key.copy_from_slice(&bytes);
            Ok(Self(key))
        }
    }
    pub fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<String, String> {
        let cipher = ChaCha20Poly1305::new((&self.0).into());
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| format!("Error generando nonce: {e}"))?;
        let encrypted = cipher.encrypt(&Nonce::from(nonce), Payload { msg: plaintext, aad }).map_err(|_| "Error cifrando secreto".to_string())?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&encrypted);
        Ok(STANDARD.encode(out))
    }
    pub fn open(&self, sealed: &str, aad: &[u8]) -> Result<Vec<u8>, String> {
        let bytes = STANDARD.decode(sealed).map_err(|_| "Secreto inválido".to_string())?;
        if bytes.len() < 28 { return Err("Secreto inválido".into()); }
        ChaCha20Poly1305::new((&self.0).into()).decrypt(&Nonce::try_from(&bytes[..12]).map_err(|_| "Secreto inválido".to_string())?, Payload { msg: &bytes[12..], aad }).map_err(|_| "No se pudo descifrar el secreto".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};

    #[cfg(unix)]
    #[test]
    fn push_subscription_prevents_recreating_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::storage::Store::open_in_memory().unwrap();
        store.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('p','p','x','x','x','p','offline',1)", []).unwrap();
        store.set_push_subscription("p", b"sealed", 1).unwrap();
        assert!(Secrets::load_for_store(dir.path(), &store).is_err());
        assert!(!dir.path().join("secrets.key").exists());
    }

    #[cfg(unix)]
    #[test]
    fn round_trip_wrong_aad_and_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let s = Secrets::load(dir.path()).unwrap();
        let sealed = s.seal(b"password", b"account1").unwrap();
        assert_eq!(s.open(&sealed, b"account1").unwrap(), b"password");
        assert!(s.open(&sealed, b"account2").is_err());
        let mut bytes = STANDARD.decode(&sealed).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert!(s.open(&STANDARD.encode(bytes), b"account1").is_err());
        assert_eq!(Secrets::load(dir.path()).unwrap().open(&sealed, b"account1").unwrap(), b"password");
    }

    #[cfg(unix)]
    #[test]
    fn malformed_key_is_reported_without_replacement() {
        use std::os::unix::fs::PermissionsExt;
        for length in [0, 31, 33] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("secrets.key");
            std::fs::write(&path, vec![7; length]).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(Secrets::load(dir.path()).err().unwrap(), "La clave de cifrado está dañada (secrets.key); restaura una copia o bórrala solo si no hay cuentas guardadas");
            assert_eq!(std::fs::metadata(path).unwrap().len(), length as u64);
        }
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_creation_reuses_one_complete_key() {
        let dir = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8).map(|_| scope.spawn(|| Secrets::load(dir.path()).unwrap())).collect();
            let keys: Vec<_> = handles.into_iter().map(|h| h.join().unwrap().0).collect();
            assert!(keys.iter().all(|key| key == &keys[0]));
        });
        assert_eq!(std::fs::metadata(dir.path().join("secrets.key")).unwrap().len(), 32);
        assert!(!dir.path().join(format!("secrets.key.tmp-{}", std::process::id())).exists());
    }

    #[cfg(unix)]
    #[test]
    fn key_permissions_are_private_and_insecure_key_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        Secrets::load(dir.path()).unwrap();
        let path = dir.path().join("secrets.key");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(Secrets::load(dir.path()).err().unwrap().contains("permisos"));
    }
}
