use std::collections::HashSet;
use crate::storage::{self, NewAuditEntry, NodeStatus, Role, Store};
use nova_proto::{VoiceGroup, VoiceTarget};
use rusqlite::params;

#[derive(Debug, thiserror::Error)]
pub enum GroupError {
    #[error("El grupo no existe")]
    NotFound,
    #[error("El nombre del grupo no es válido")]
    InvalidName,
    #[error("Ya existe un grupo con ese nombre")]
    DuplicateName,
    #[error("Dispositivo desconocido: {0}")]
    UnknownDevice(String),
    #[error("Demasiados grupos o dispositivos")]
    TooMany,
    #[error("Error de almacenamiento: {0}")]
    Store(#[from] storage::Error),
}

pub fn list(store: &Store) -> storage::Result<Vec<VoiceGroup>> {
    let mut statement = store.conn.prepare("SELECT id,name,devices_json FROM voice_groups")?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?;
    let mut groups = Vec::new();
    for row in rows {
        let (id, name, json) = row?;
        let devices = serde_json::from_str(&json).map_err(|e| storage::Error::Corrupt(e.to_string()))?;
        groups.push(VoiceGroup { id, name, devices });
    }
    groups.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    Ok(groups)
}

pub fn put(store: &Store, id: Option<&str>, name: &str, devices: &[String], actor: &str, now: i64) -> Result<VoiceGroup, GroupError> {
    store.transaction(|store| {
        let groups = list(store)?;
        if id.is_some_and(|id| !groups.iter().any(|g| g.id == id)) { return Ok(Err(GroupError::NotFound)); }
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 40 { return Ok(Err(GroupError::InvalidName)); }
        if groups.iter().any(|g| Some(g.id.as_str()) != id && g.name.to_lowercase() == name.to_lowercase()) { return Ok(Err(GroupError::DuplicateName)); }
        if (id.is_none() && groups.len() >= 32) || devices.len() > 32 { return Ok(Err(GroupError::TooMany)); }
        let mut unique = HashSet::new();
        let mut normalized = Vec::new();
        for device in devices {
            if !unique.insert(device) { continue; }
            match store.get_node(device) {
                Ok(node) if node.role == Role::Control && node.status != NodeStatus::Revoked => {},
                Ok(_) | Err(storage::Error::NotFound { .. }) => return Ok(Err(GroupError::UnknownDevice(device.clone()))),
                Err(error) => return Err(error),
            }
            normalized.push(device.clone());
        }
        let id = match id { Some(id) => id.to_owned(), None => {
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|e| storage::Error::InvalidState(format!("No se pudo generar identificador: {e}")))?;
            random.iter().map(|b| format!("{b:02x}")).collect()
        }};
        let json = serde_json::to_string(&normalized).map_err(|e| storage::Error::Corrupt(e.to_string()))?;
        store.guard_write()?;
        store.conn.execute("INSERT INTO voice_groups(id,name,devices_json,updated_at) VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET name=excluded.name,devices_json=excluded.devices_json,updated_at=excluded.updated_at", params![id,name,json,now])?;
        audit(store, actor, "voice.group.put", &id, normalized.len(), now)?;
        Ok(Ok(VoiceGroup { id, name: name.into(), devices: normalized }))
    }).map_err(GroupError::Store)?
}

fn audit(store: &Store, actor: &str, action: &str, id: &str, devices: usize, now: i64) -> storage::Result<()> {
    store.append_audit(&NewAuditEntry { ts: now, actor: actor.into(), action: action.into(), target_node: None, params_json: serde_json::json!({"id": id, "devices": devices}).to_string(), outcome: "ok".into() })?;
    Ok(())
}

fn clean_tasks(store: &Store, target: &VoiceTarget, now: i64) -> storage::Result<()> {
    for mut task in store.list_scheduled_tasks()? {
        let mut targets = task.voice_targets.clone();
        targets.retain(|entry| entry != target);
        if targets != task.voice_targets {
            task.set_voice_targets(targets);
            task.updated_at = now;
            store.update_scheduled_task(&task)?;
        }
    }
    Ok(())
}

pub fn delete(store: &Store, id: &str, actor: &str, now: i64) -> Result<(), GroupError> {
    store.transaction(|store| {
        let Some(group) = list(store)?.into_iter().find(|g| g.id == id) else { return Ok(Err(GroupError::NotFound)); };
        store.guard_write()?;
        store.conn.execute("DELETE FROM voice_groups WHERE id=?1", [id])?;
        clean_tasks(store, &VoiceTarget::Group(id.into()), now)?;
        audit(store, actor, "voice.group.delete", id, group.devices.len(), now)?;
        Ok(Ok(()))
    }).map_err(GroupError::Store)?
}

pub fn forget_device(store: &Store, device: &str, now: i64) -> storage::Result<()> {
    store.transaction(|store| forget_device_in(store, device, now))
}

pub(crate) fn forget_device_in(store: &Store, device: &str, now: i64) -> storage::Result<()> {
        for group in list(store)? {
            let mut devices = group.devices.clone();
            devices.retain(|id| id != device);
            if devices != group.devices {
                let json = serde_json::to_string(&devices).map_err(|e| storage::Error::Corrupt(e.to_string()))?;
                store.guard_write()?;
                store.conn.execute("UPDATE voice_groups SET devices_json=?2,updated_at=?3 WHERE id=?1", params![group.id,json,now])?;
            }
        }
        clean_tasks(store, &VoiceTarget::Device(device.into()), now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Node, ScheduledTask};

    fn node(store: &Store, id: &str, role: Role, status: NodeStatus) {
        store.insert_node(&Node { id:id.into(), display_name:id.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:id.into(), role, status, bound_at:0, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    }
    fn task(store: &Store, id: &str, targets: Vec<VoiceTarget>) {
        let mut task = ScheduledTask { id:id.into(), name:id.into(), instruction:"x".into(), cron:"* * * * *".into(), enabled:true, deliver_ntfy:true, deliver_voice_device:None, voice_targets:vec![], deliver_conversation:true, created_at:0, updated_at:0, last_run_at:None, next_run_at:None };
        task.set_voice_targets(targets); store.create_scheduled_task(&task).unwrap();
    }
    #[test]
    fn create_rename_and_duplicate() {
        let store = Store::open_in_memory().unwrap();
        let group = put(&store, None, " Sala ", &[], "operator", 1).unwrap();
        assert_eq!(group.name, "Sala"); assert_eq!(group.id.len(), 32);
        assert!(matches!(put(&store, None, "sALA", &[], "operator", 2), Err(GroupError::DuplicateName)));
        assert_eq!(put(&store, Some(&group.id), "Otra", &[], "operator", 3).unwrap().name, "Otra");
        assert_eq!(list(&store).unwrap().len(), 1);
        assert!(matches!(put(&store, Some("missing"), "x", &[], "operator", 0), Err(GroupError::NotFound)));
        assert!(matches!(put(&store, None, " ", &[], "operator", 0), Err(GroupError::InvalidName)));
        assert!(matches!(put(&store, None, &"x".repeat(41), &[], "operator", 0), Err(GroupError::InvalidName)));
        let audit = store.list_audit().unwrap();
        assert_eq!(audit.len(), 2); assert!(!format!("{audit:?}").contains("Sala")); assert!(!format!("{audit:?}").contains("Otra"));
    }
    #[test]
    fn limits_and_device_validation() {
        let store = Store::open_in_memory().unwrap();
        node(&store, "ok", Role::Control, NodeStatus::Offline); node(&store, "revoked", Role::Control, NodeStatus::Revoked); node(&store, "node", Role::Node, NodeStatus::Online);
        for id in ["revoked", "node", "missing"] { assert!(matches!(put(&store,None,"a",&[id.into()],"operator",0),Err(GroupError::UnknownDevice(_)))); }
        assert!(matches!(put(&store,None,"a",&vec!["ok".into();33],"operator",0),Err(GroupError::TooMany)));
        let group = put(&store,None,"a",&["ok".into(),"ok".into()],"operator",0).unwrap(); assert_eq!(group.devices, vec!["ok"]);
        for i in 1..32 { put(&store,None,&format!("g{i}"),&[],"operator",0).unwrap(); }
        assert!(matches!(put(&store,None,"extra",&[],"operator",0),Err(GroupError::TooMany)));
        assert_eq!(list(&store).unwrap().len(),32); assert_eq!(store.list_audit().unwrap().len(),32);
    }
    #[test]
    fn cleanup_preserves_other_targets_and_deliveries() {
        let store = Store::open_in_memory().unwrap(); node(&store,"a",Role::Control,NodeStatus::Online); node(&store,"b",Role::Control,NodeStatus::Online);
        let g = put(&store,None,"secret",&["a".into()],"operator",0).unwrap();
        task(&store,"one",vec![VoiceTarget::Group(g.id.clone()),VoiceTarget::Device("b".into())]);
        task(&store,"two",vec![VoiceTarget::Group(g.id.clone()),VoiceTarget::Device("a".into())]);
        delete(&store,&g.id,"operator",1).unwrap();
        assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets,vec![VoiceTarget::Device("b".into())]);
        assert_eq!(store.get_scheduled_task("two").unwrap().voice_targets,vec![VoiceTarget::Device("a".into())]);
        let g = put(&store,None,"other",&["a".into()],"operator",2).unwrap();
        forget_device(&store,"a",3).unwrap();
        assert!(list(&store).unwrap().iter().find(|x| x.id == g.id).unwrap().devices.is_empty());
        let two = store.get_scheduled_task("two").unwrap(); assert!(two.voice_targets.is_empty()); assert!(two.deliver_ntfy && two.deliver_conversation); assert_eq!(two.deliver_voice_device,None);
        assert_eq!(store.get_scheduled_task("one").unwrap().voice_targets,vec![VoiceTarget::Device("b".into())]);
        let audit = store.list_audit().unwrap(); assert!(!format!("{audit:?}").contains("secret")); assert!(audit.iter().any(|e| e.action == "voice.group.delete"));
    }
}
