use super::Subscription;
use crate::storage::Store;
use std::{cell::RefCell, collections::HashSet, path::Path};
use crate::services::secrets::Secrets;

pub struct PushStore<'a> {
    store: &'a Store,
    dir: &'a Path,
    logged: RefCell<HashSet<(String, Vec<u8>)>>,
}
pub struct StoredSubscription { pub node_id: String, pub sealed: Vec<u8>, pub subscription: Subscription }
impl std::fmt::Debug for StoredSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoredSubscription { .. }")
    }
}
impl<'a> PushStore<'a> {
    pub fn new(store: &'a Store, dir: &'a Path) -> Self {
        Self { store, dir, logged: RefCell::new(HashSet::new()) }
    }
    pub fn set(&self, node_id: &str, value: &serde_json::Value, now: i64) -> Result<(), String> {
        Subscription::parse(value).map_err(|_| "invalid subscription".to_string())?;
        let normalized = serde_json::json!({"endpoint": value["endpoint"], "keys": {
            "p256dh": value["keys"]["p256dh"], "auth": value["keys"]["auth"] }});
        let bytes = serde_json::to_vec(&normalized).map_err(|_| "invalid subscription")?;
        let secret = Secrets::load_for_store(self.dir, self.store)?;
        let sealed = secret.seal(&bytes, &aad(node_id))?;
        self.store.set_push_subscription(node_id, sealed.as_bytes(), now)
            .map_err(|e| e.to_string())
    }
    pub fn list(&self) -> Result<Vec<StoredSubscription>, String> {
        let rows = self.store.push_subscriptions().map_err(|e| e.to_string())?;
        if rows.is_empty() { return Ok(Vec::new()); }
        let secret = Secrets::load_for_store(self.dir, self.store)?;
        let mut result = Vec::new();
        for (node_id, sealed, _) in rows {
            let opened = std::str::from_utf8(&sealed).ok()
                .and_then(|s| secret.open(s, &aad(&node_id)).ok())
                .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok())
                .and_then(|v| Subscription::parse(&v).ok());
            if let Some(subscription) = opened {
                result.push(StoredSubscription { node_id, sealed, subscription });
            } else if self.logged.borrow_mut().insert((node_id, sealed)) {
                eprintln!("web push: invalid sealed subscription skipped");
            }
        }
        Ok(result)
    }
    pub fn delete(&self, node_id: &str, sealed: &[u8]) -> Result<bool, String> {
        self.store.delete_push_subscription(node_id, sealed).map_err(|e| e.to_string())
    }
}

fn aad(node_id: &str) -> Vec<u8> {
    let mut aad = b"nova:webpush:subscription\0".to_vec();
    aad.extend_from_slice(node_id.as_bytes());
    aad
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use aws_lc_rs::agreement;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::json;

    #[test]
    fn seal_open_binding_and_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        for id in ["a", "b"] {
            db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
                VALUES(?1,?1,'x','x','x',?1,'offline',1)", [id]).unwrap();
        }
        let key = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let endpoint = "https://web.push.apple.com/private-token";
        let data = json!({"endpoint": endpoint, "keys": {
            "p256dh": URL_SAFE_NO_PAD.encode(key.compute_public_key().unwrap().as_ref()),
            "auth": URL_SAFE_NO_PAD.encode([7;16]) }});
        let push = PushStore::new(&db, dir.path());
        push.set("a", &data, 1).unwrap();
        let rows = db.push_subscriptions().unwrap();
        assert!(!String::from_utf8_lossy(&rows[0].1).contains(endpoint));
        let opened = push.list().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].subscription.endpoint(), endpoint);
        assert!(!format!("{:?}", opened[0]).contains(endpoint));
        db.set_push_subscription("b", &rows[0].1, 2).unwrap();
        assert_eq!(push.list().unwrap().len(), 1);
        std::fs::rename(dir.path().join("secrets.key"), dir.path().join("saved.key")).unwrap();
        assert!(push.list().is_err());
        assert!(!dir.path().join("secrets.key").exists());
    }
}
