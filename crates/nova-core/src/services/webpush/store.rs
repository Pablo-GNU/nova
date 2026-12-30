use super::Subscription;
use crate::storage::Store;
use std::{cell::RefCell, collections::HashSet, path::Path,
    sync::atomic::{AtomicBool, Ordering}};
use crate::services::secrets::Secrets;

pub struct PushStore<'a> {
    store: &'a Store,
    dir: &'a Path,
    logged: RefCell<HashSet<(String, Vec<u8>)>>,
    owned_log: LocalLog,
    external_log: Option<&'a LocalLog>,
}

#[derive(Default)]
pub(crate) struct LocalLog {
    failed: AtomicBool,
    #[cfg(test)] pub(super) count: std::sync::atomic::AtomicUsize,
}
pub struct StoredSubscription {
    pub node_id: String,
    pub sealed: Vec<u8>,
    pub subscription: Subscription,
    pub vapid: Option<String>,
}
impl std::fmt::Debug for StoredSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoredSubscription { .. }")
    }
}
impl<'a> PushStore<'a> {
    pub fn new(store: &'a Store, dir: &'a Path) -> Self {
        Self { store, dir, logged: RefCell::new(HashSet::new()),
            owned_log: LocalLog::default(), external_log: None }
    }
    pub(crate) fn with_log(store: &'a Store, dir: &'a Path, log: &'a LocalLog) -> Self {
        Self { external_log: Some(log), ..Self::new(store, dir) }
    }
    fn log(&self) -> &LocalLog { self.external_log.unwrap_or(&self.owned_log) }
    pub(super) fn local_error(&self) {
        let log = self.log();
        if !log.failed.swap(true, Ordering::Relaxed) {
            eprintln!("web push: subscriptions cannot be read");
            #[cfg(test)] log.count.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(super) fn local_success(&self) { self.log().failed.store(false, Ordering::Relaxed); }
    #[cfg(test)] pub(super) fn local_log_count(&self) -> usize {
        self.log().count.load(Ordering::Relaxed)
    }
    pub fn set(&self, node_id: &str, value: &serde_json::Value, vapid_public_key: &str,
        now: i64) -> Result<(), String> {
        Subscription::parse(value).map_err(|_| "invalid subscription".to_string())?;
        let normalized = serde_json::json!({"endpoint": value["endpoint"], "keys": {
            "p256dh": value["keys"]["p256dh"], "auth": value["keys"]["auth"] },
            "vapid": vapid_public_key });
        let bytes = serde_json::to_vec(&normalized).map_err(|_| "invalid subscription")?;
        let secret = Secrets::load_for_store(self.dir, self.store)?;
        let sealed = secret.seal(&bytes, &aad(node_id))?;
        self.store.transaction(|store| {
            let existed = store.push_subscriptions()?.iter().any(|(id, _, _)| id == node_id);
            if !existed { super::supervisor::cleanup(store, node_id)?; }
            store.set_push_subscription(node_id, sealed.as_bytes(), now)?;
            if !existed { super::supervisor::initialize(store, node_id)?; }
            Ok(())
        }).map_err(|e| e.to_string())?;
        super::supervisor::Bell::for_dir(self.dir).ring();
        Ok(())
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
                .and_then(|v| {
                    let subscription = Subscription::parse(&v).ok()?;
                    let vapid = v.get("vapid").and_then(|v| v.as_str()).map(str::to_owned);
                    Some((subscription, vapid))
                });
            if let Some((subscription, vapid)) = opened {
                result.push(StoredSubscription { node_id, sealed, subscription, vapid });
            } else if self.logged.borrow_mut().insert((node_id, sealed)) {
                eprintln!("web push: invalid sealed subscription skipped");
            }
        }
        Ok(result)
    }
    pub fn delete(&self, node_id: &str, sealed: &[u8]) -> Result<bool, String> {
        let deleted = self.store.delete_push_subscription(node_id, sealed)
            .map_err(|e| e.to_string())?;
        if deleted { super::supervisor::Bell::for_dir(self.dir).ring(); }
        Ok(deleted)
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
    fn local_log_survives_temporary_store_handles() {
        let db = Store::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let log = LocalLog::default();
        PushStore::with_log(&db, dir.path(), &log).local_error();
        PushStore::with_log(&db, dir.path(), &log).local_error();
        assert_eq!(log.count.load(Ordering::Relaxed), 1);
        PushStore::with_log(&db, dir.path(), &log).local_success();
        PushStore::with_log(&db, dir.path(), &log).local_error();
        assert_eq!(log.count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn resubscription_clears_old_baseline_before_supervisor_starts() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO nodes(id,display_name,os,user,host,fingerprint,status,bound_at)
            VALUES('a','a','ios','u','h','f','offline',1)", []).unwrap();
        let private = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let data = json!({"endpoint":"https://web.push.apple.com/a", "keys": {
            "p256dh": URL_SAFE_NO_PAD.encode(private.compute_public_key().unwrap().as_ref()),
            "auth": URL_SAFE_NO_PAD.encode([7;16]) }});
        let push = PushStore::new(&db, dir.path());
        push.set("a", &data, "key", 1).unwrap();
        db.set_setting("webpush.a.since", "1").unwrap();
        db.set_setting("webpush.a.sent.old", "1").unwrap();
        let old = db.push_subscriptions().unwrap()[0].1.clone();
        assert!(db.delete_push_subscription("a", &old).unwrap());
        let notice = crate::storage::Attention { question: None, id: 0, node: "host".into(), session: "one".into(),
            kind: "finished".into(), title: "title".into(), cwd: "/".into(), detail: None,
            question_id: None, options: None, since: 2, created_at: 2, updated_at: 2,
            resolved_at: None, resolution: None };
        let one = db.upsert_attention(&notice).unwrap().0;
        let mut notice = notice; notice.session = "two".into();
        let two = db.upsert_attention(&notice).unwrap().0;
        push.set("a", &data, "key", 2).unwrap();
        assert_eq!(db.get_setting("webpush.a.since").unwrap().as_deref(), Some("1"));
        for row in [one, two] {
            assert_eq!(db.get_setting(&format!("webpush.a.sent.{}.finished.s{}", row.id, row.since))
                .unwrap().as_deref(), Some("1"));
        }
        assert!(db.get_setting("webpush.a.sent.old").unwrap().is_none());
        assert_eq!(db.push_subscriptions().unwrap().len(), 1);
    }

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
        push.set("a", &data, "public-key", 1).unwrap();
        let rows = db.push_subscriptions().unwrap();
        assert!(!String::from_utf8_lossy(&rows[0].1).contains(endpoint));
        let opened = push.list().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].subscription.endpoint(), endpoint);
        assert_eq!(opened[0].vapid.as_deref(), Some("public-key"));
        assert!(!format!("{:?}", opened[0]).contains(endpoint));
        db.set_push_subscription("b", &rows[0].1, 2).unwrap();
        assert_eq!(push.list().unwrap().len(), 1);
        std::fs::rename(dir.path().join("secrets.key"), dir.path().join("saved.key")).unwrap();
        assert!(push.list().is_err());
        assert!(!dir.path().join("secrets.key").exists());
    }
}
