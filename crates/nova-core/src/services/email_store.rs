use std::path::Path;
use crate::storage::Store;
use super::secrets::Secrets;
use rusqlite::{params, OptionalExtension, Row};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EmailAccount {
    pub id: String, pub name: String, pub address: String,
    pub imap_host: String, pub imap_port: u32, pub imap_tls: String,
    pub smtp_host: String, pub smtp_port: u32, pub smtp_tls: String,
    pub username: String, pub can_read: bool, pub can_send: bool, pub can_reply: bool, pub can_delete: bool,
    pub created_at: i64, pub updated_at: i64,
}
#[derive(Clone)]
pub struct EmailInput { pub account: EmailAccount, pub password: Option<String> }
pub struct EmailStore<'a> { store: &'a Store, dir: &'a Path }
impl<'a> EmailStore<'a> {
    pub fn new(store: &'a Store, dir: &'a Path) -> Self { Self { store, dir } }
    fn secrets(&self) -> Result<Secrets, String> {
        let has_saved_passwords = self.store.conn.query_row("SELECT EXISTS(SELECT 1 FROM email_accounts)", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        Secrets::load_with_saved_passwords(self.dir, has_saved_passwords)
    }
    pub fn create(&self, input: &EmailInput) -> Result<EmailAccount, String> {
        validate(&input.account)?;
        let password = input.password.as_ref().ok_or("Se requiere una contraseña")?;
        let a = &input.account;
        self.store.guard_write().map_err(|e| e.to_string())?;
        let sealed = self.secrets()?.seal(password.as_bytes(), a.id.as_bytes())?;
        self.store.conn.execute("INSERT INTO email_accounts (id,name,address,imap_host,imap_port,imap_tls,smtp_host,smtp_port,smtp_tls,username,password_sealed,can_read,can_send,can_reply,created_at,updated_at,can_delete) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)", params![a.id,a.name,a.address,a.imap_host,a.imap_port,a.imap_tls,a.smtp_host,a.smtp_port,a.smtp_tls,a.username,sealed,a.can_read,a.can_send,a.can_reply,a.created_at,a.updated_at,a.can_delete]).map_err(|e| e.to_string())?;
        self.get(&a.id)
    }
    pub fn update(&self, input: &EmailInput) -> Result<EmailAccount, String> {
        validate(&input.account)?;
        self.store.guard_write().map_err(|e| e.to_string())?;
        let a = &input.account;
        let sealed = input.password.as_ref().map(|p| self.secrets()?.seal(p.as_bytes(), a.id.as_bytes())).transpose()?;
        let n = self.store.conn.execute("UPDATE email_accounts SET name=?2,address=?3,imap_host=?4,imap_port=?5,imap_tls=?6,smtp_host=?7,smtp_port=?8,smtp_tls=?9,username=?10,password_sealed=COALESCE(?11,password_sealed),can_read=?12,can_send=?13,can_reply=?14,updated_at=?15,can_delete=?16 WHERE id=?1", params![a.id,a.name,a.address,a.imap_host,a.imap_port,a.imap_tls,a.smtp_host,a.smtp_port,a.smtp_tls,a.username,sealed,a.can_read,a.can_send,a.can_reply,a.updated_at,a.can_delete]).map_err(|e| e.to_string())?;
        if n == 0 { return Err("Cuenta de correo no encontrada".into()); }
        self.get(&a.id)
    }
    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.store.guard_write().map_err(|e| e.to_string())?;
        if self.store.conn.execute("DELETE FROM email_accounts WHERE id=?1", [id]).map_err(|e| e.to_string())? == 0 { return Err("Cuenta de correo no encontrada".into()); }
        Ok(())
    }
    pub fn get(&self, id: &str) -> Result<EmailAccount, String> {
        self.store.conn.query_row(&format!("SELECT {COLUMNS} FROM email_accounts WHERE id=?1"), [id], row).optional().map_err(|e| e.to_string())?.ok_or_else(|| "Cuenta de correo no encontrada".into())
    }
    pub fn has_password(&self, id: &str) -> Result<bool, String> {
        self.store.conn.query_row("SELECT password_sealed IS NOT NULL AND length(password_sealed) > 0 FROM email_accounts WHERE id=?1", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())?.ok_or_else(|| "Cuenta de correo no encontrada".into())
    }
    pub fn list(&self) -> Result<Vec<EmailAccount>, String> {
        let mut stmt = self.store.conn.prepare(&format!("SELECT {COLUMNS} FROM email_accounts ORDER BY id")).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], row).map_err(|e| e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string());
        rows
    }
    #[allow(dead_code)] // Used by the mail engine in T3.
    pub(crate) fn credentials(&self, id: &str) -> Result<String, String> {
        let sealed: String = self.store.conn.query_row("SELECT password_sealed FROM email_accounts WHERE id=?1", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())?.ok_or("Cuenta de correo no encontrada")?;
        String::from_utf8(self.secrets()?.open(&sealed, id.as_bytes())?).map_err(|_| "Contraseña inválida".into())
    }
}
const COLUMNS: &str = "id,name,address,imap_host,imap_port,imap_tls,smtp_host,smtp_port,smtp_tls,username,can_read,can_send,can_reply,created_at,updated_at,can_delete";
fn row(r: &Row<'_>) -> rusqlite::Result<EmailAccount> {
    Ok(EmailAccount { id:r.get(0)?, name:r.get(1)?, address:r.get(2)?, imap_host:r.get(3)?, imap_port:r.get(4)?, imap_tls:r.get(5)?, smtp_host:r.get(6)?, smtp_port:r.get(7)?, smtp_tls:r.get(8)?, username:r.get(9)?, can_read:r.get(10)?, can_send:r.get(11)?, can_reply:r.get(12)?, created_at:r.get(13)?, updated_at:r.get(14)?, can_delete:r.get(15)? })
}
fn validate(a: &EmailAccount) -> Result<(), String> {
    if a.imap_host.trim().is_empty() || a.smtp_host.trim().is_empty() { return Err("El servidor no puede estar vacío".into()); }
    if !(1..=65535).contains(&a.imap_port) || !(1..=65535).contains(&a.smtp_port) { return Err("El puerto debe estar entre 1 y 65535".into()); }
    let mut parts = a.address.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    if local.is_empty() || domain.is_empty() || parts.next().is_some() || a.address.chars().any(char::is_whitespace) { return Err("Dirección de correo inválida".into()); }
    if !["tls", "starttls"].contains(&a.imap_tls.as_str()) || !["tls", "starttls"].contains(&a.smtp_tls.as_str()) { return Err("Modo TLS inválido".into()); }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn missing_key_with_saved_passwords_is_never_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let email = EmailStore::new(&store, dir.path());
        let account = EmailAccount { id:"a".into(), name:"n".into(), address:"a@b".into(), imap_host:"h".into(), imap_port:993, imap_tls:"tls".into(), smtp_host:"h".into(), smtp_port:465, smtp_tls:"tls".into(), username:"u".into(), can_read:true, can_send:true, can_reply:true, can_delete:false, created_at:1, updated_at:1 };
        let mut input = EmailInput { account, password:Some("secret".into()) };
        email.create(&input).unwrap();
        std::fs::rename(dir.path().join("secrets.key"), dir.path().join("saved.key")).unwrap();
        let expected = "Falta la clave de cifrado; las contraseñas guardadas no se pueden leer";
        assert_eq!(email.credentials("a").unwrap_err(), expected);
        assert!(!dir.path().join("secrets.key").exists());
        assert_eq!(email.update(&input).unwrap_err(), expected);
        input.account.id = "b".into();
        assert_eq!(email.create(&input).unwrap_err(), expected);
        assert_eq!(email.list().unwrap().len(), 1);
        assert!(!dir.path().join("secrets.key").exists());
    }

    #[test]
    fn credentials_are_bound_to_account_and_retained() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let email = EmailStore::new(&store, dir.path());
        let account = EmailAccount { id:"a".into(), name:"n".into(), address:"a@b".into(), imap_host:"h".into(), imap_port:1, imap_tls:"tls".into(), smtp_host:"h".into(), smtp_port:65535, smtp_tls:"starttls".into(), username:"u".into(), can_read:true, can_send:true, can_reply:true, can_delete:false, created_at:1, updated_at:1 };
        let mut input = EmailInput { account, password:Some("secret".into()) };
        email.create(&input).unwrap();
        input.password = None;
        email.update(&input).unwrap();
        assert_eq!(email.credentials("a").unwrap(), "secret");
        input.account.id = "b".into(); input.password = Some("other".into());
        email.create(&input).unwrap();
        store.conn.execute("UPDATE email_accounts SET password_sealed=(SELECT password_sealed FROM email_accounts WHERE id='a') WHERE id='b'", []).unwrap();
        assert!(email.credentials("b").is_err());
    }
}
