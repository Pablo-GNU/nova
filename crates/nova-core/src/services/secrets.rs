use std::{io::{Read, Write}, path::Path};
use base64::{engine::general_purpose::STANDARD, Engine};
use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};

pub struct Secrets([u8; 32]);
impl Secrets {
    pub fn load(dir: &Path) -> Result<Self, String> {
        Self::load_with_saved_passwords(dir, false)
    }
    pub(crate) fn load_with_saved_passwords(dir: &Path, has_saved_passwords: bool) -> Result<Self, String> {
        #[cfg(not(unix))]
        { let _ = (dir, has_saved_passwords); return Err("No se pueden verificar los permisos de la clave".into()); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let path = dir.join("secrets.key");
            let mut key = [0u8; 32];
            let mut file = if has_saved_passwords {
                std::fs::File::open(&path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound {
                    "Falta la clave de cifrado; las contraseñas guardadas no se pueden leer".to_string()
                } else { format!("Error abriendo clave: {e}") })?
            } else { match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
                Ok(mut file) => {
                    getrandom::fill(&mut key).map_err(|e| format!("Error generando clave: {e}"))?;
                    file.write_all(&key).map_err(|e| format!("Error guardando clave: {e}"))?;
                    file.sync_all().map_err(|e| format!("Error guardando clave: {e}"))?;
                    return Ok(Self(key));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::File::open(&path).map_err(|e| format!("Error abriendo clave: {e}"))?,
                Err(e) => return Err(format!("Error creando clave: {e}")),
            }};
            let meta = file.metadata().map_err(|e| format!("Error comprobando clave: {e}"))?;
            if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
                return Err("La clave tiene permisos inseguros o no es un archivo normal".into());
            }
            let mut bytes = Vec::new();
            Read::by_ref(&mut file).take(33).read_to_end(&mut bytes).map_err(|e| format!("Error leyendo clave: {e}"))?;
            if bytes.len() != 32 { return Err("Longitud de clave inválida".into()); }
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
