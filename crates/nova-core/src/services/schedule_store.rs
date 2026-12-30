use crate::storage::{Error, Result, Store};
use rusqlite::{params, OptionalExtension, Row};
use nova_proto::VoiceTarget;
use std::collections::{HashMap, HashSet};

pub fn resolve_voice_devices(targets: &[VoiceTarget], groups: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    for target in targets {
        let members: &[String] = match target {
            VoiceTarget::Device(device) => std::slice::from_ref(device),
            VoiceTarget::Group(id) => groups.get(id).map(Vec::as_slice).unwrap_or(&[]),
        };
        for device in members {
            if seen.insert(device.clone()) { devices.push(device.clone()); }
        }
    }
    devices
}

const MAX_OUTPUT: usize = 16 * 1024;
const RETENTION_SECONDS: i64 = 90 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTask {
    pub id: String,
    pub name: String,
    pub instruction: String,
    pub cron: String,
    pub enabled: bool,
    pub deliver_ntfy: bool,
    pub deliver_voice_device: Option<String>,
    pub voice_targets: Vec<VoiceTarget>,
    pub deliver_conversation: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_run_at: Option<i64>,
    pub next_run_at: Option<i64>,
}

impl ScheduledTask {
    pub fn set_voice_targets(&mut self, targets: Vec<VoiceTarget>) {
        self.deliver_voice_device = targets.iter().find_map(|target| match target {
            VoiceTarget::Device(device) => Some(device.clone()),
            VoiceTarget::Group(_) => None,
        });
        self.voice_targets = targets;
    }

    fn voice_targets_json(&self) -> Result<Option<String>> {
        let first = self.voice_targets.iter().find_map(|target| match target {
            VoiceTarget::Device(device) => Some(device.as_str()),
            VoiceTarget::Group(_) => None,
        });
        if self.deliver_voice_device.is_none() && first.is_some() { return Ok(None); }
        let legacy = self.deliver_voice_device.as_ref().filter(|device| first != Some(device.as_str()))
            .map(|device| vec![VoiceTarget::Device(device.clone())]);
        let targets = legacy.as_deref().unwrap_or(&self.voice_targets);
        if targets.is_empty() { return Ok(None); }
        serde_json::to_string(targets).map(Some).map_err(|e| Error::Corrupt(e.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledRun {
    pub id: String,
    pub task_id: String,
    pub due_at: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub status: String,
    pub delayed: bool,
    pub output: Option<String>,
    pub error: Option<String>,
}

fn task_row(row: &Row<'_>) -> rusqlite::Result<ScheduledTask> {
    let device: Option<String> = row.get(6)?;
    let json: Option<String> = row.get("voice_targets_json")?;
    let voice_targets = match json {
        Some(json) => serde_json::from_str(&json).map_err(|e| rusqlite::Error::FromSqlConversionFailure(row.as_ref().column_index("voice_targets_json").unwrap(), rusqlite::types::Type::Text, Box::new(e)))?,
        None => device.iter().cloned().map(VoiceTarget::Device).collect(),
    };
    Ok(ScheduledTask { voice_targets, id: row.get(0)?, name: row.get(1)?, instruction: row.get(2)?, cron: row.get(3)?, enabled: row.get(4)?, deliver_ntfy: row.get(5)?, deliver_voice_device: device, deliver_conversation: row.get(7)?, created_at: row.get(8)?, updated_at: row.get(9)?, last_run_at: row.get(10)?, next_run_at: row.get(11)? })
}

fn run_row(row: &Row<'_>) -> rusqlite::Result<ScheduledRun> {
    Ok(ScheduledRun { id: row.get(0)?, task_id: row.get(1)?, due_at: row.get(2)?, started_at: row.get(3)?, finished_at: row.get(4)?, status: row.get(5)?, delayed: row.get(6)?, output: row.get(7)?, error: row.get(8)? })
}

fn missing(entity: &'static str, id: &str) -> Error {
    Error::NotFound { entity, key: id.into() }
}

fn cap(text: &str) -> &str {
    let mut end = text.len().min(MAX_OUTPUT);
    while !text.is_char_boundary(end) { end -= 1; }
    &text[..end]
}

impl Store {
    pub fn voice_group_devices(&self) -> Result<HashMap<String, Vec<String>>> {
        let mut stmt = self.conn.prepare("SELECT id, devices_json FROM voice_groups")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut groups = HashMap::new();
        for row in rows {
            let (id, json) = row?;
            groups.insert(id, serde_json::from_str(&json).map_err(|e| Error::Corrupt(e.to_string()))?);
        }
        Ok(groups)
    }

    pub fn insert_pending_schedule_change(&self, attention_id: i64, request_json: &str, expires_at: i64) -> Result<()> {
        self.guard_write()?;
        self.conn.execute("INSERT INTO pending_schedule_changes(attention_id, request_json, expires_at) VALUES (?1, ?2, ?3)", params![attention_id, request_json, expires_at])?;
        Ok(())
    }

    pub fn pending_schedule_change(&self, attention_id: i64) -> Result<Option<(String, i64)>> {
        Ok(self.conn.query_row("SELECT request_json, expires_at FROM pending_schedule_changes WHERE attention_id=?1", [attention_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
    }

    pub fn delete_pending_schedule_change(&self, attention_id: i64) -> Result<()> {
        self.guard_write()?;
        self.conn.execute("DELETE FROM pending_schedule_changes WHERE attention_id=?1", [attention_id])?;
        Ok(())
    }

    pub fn create_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        super::schedule::Schedule::new(&task.cron).map_err(Error::InvalidState)?;
        self.guard_write()?;
        self.conn.execute(
            "INSERT INTO scheduled_tasks (id,name,instruction,cron,enabled,deliver_ntfy,deliver_voice_device,deliver_conversation,created_at,updated_at,last_run_at,next_run_at,voice_targets_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![task.id,task.name,task.instruction,task.cron,task.enabled,task.deliver_ntfy,task.deliver_voice_device,task.deliver_conversation,task.created_at,task.updated_at,task.last_run_at,task.next_run_at,task.voice_targets_json()?],
        )?;
        Ok(())
    }

    pub fn get_scheduled_task(&self, id: &str) -> Result<ScheduledTask> {
        self.conn.query_row("SELECT * FROM scheduled_tasks WHERE id=?1", [id], task_row).optional()?.ok_or_else(|| missing("scheduled task", id))
    }

    pub fn list_scheduled_tasks(&self) -> Result<Vec<ScheduledTask>> {
        Ok(self.conn.prepare("SELECT * FROM scheduled_tasks ORDER BY created_at,id")?.query_map([], task_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn update_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        super::schedule::Schedule::new(&task.cron).map_err(Error::InvalidState)?;
        self.guard_write()?;
        let n = self.conn.execute("UPDATE scheduled_tasks SET name=?2,instruction=?3,cron=?4,enabled=?5,deliver_ntfy=?6,deliver_voice_device=?7,deliver_conversation=?8,updated_at=?9,last_run_at=?10,next_run_at=?11,voice_targets_json=?12 WHERE id=?1", params![task.id,task.name,task.instruction,task.cron,task.enabled,task.deliver_ntfy,task.deliver_voice_device,task.deliver_conversation,task.updated_at,task.last_run_at,task.next_run_at,task.voice_targets_json()?])?;
        if n == 0 { return Err(missing("scheduled task", &task.id)); }
        Ok(())
    }

    pub fn delete_scheduled_task(&self, id: &str) -> Result<()> {
        self.guard_write()?;
        if self.conn.execute("DELETE FROM scheduled_tasks WHERE id=?1", [id])? == 0 { return Err(missing("scheduled task", id)); }
        Ok(())
    }

    pub fn insert_scheduled_run(&self, run: &ScheduledRun) -> Result<()> {
        self.guard_write()?;
        self.conn.execute("INSERT INTO scheduled_runs(id,task_id,due_at,started_at,finished_at,status,delayed,output,error) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)", params![run.id,run.task_id,run.due_at,run.started_at,run.finished_at,run.status,run.delayed,run.output.as_deref().map(cap),run.error])?;
        Ok(())
    }

    pub fn finish_scheduled_run(&self, id: &str, at: i64, status: &str, output: Option<&str>, error: Option<&str>) -> Result<()> {
        if !matches!(status, "ok" | "failed" | "skipped") { return Err(Error::InvalidState(format!("invalid scheduled run outcome: {status}"))); }
        self.guard_write()?;
        let n = self.conn.execute("UPDATE scheduled_runs SET finished_at=?2,status=?3,output=?4,error=?5 WHERE id=?1 AND status='running'", params![id,at,status,output.map(cap),error])?;
        if n == 0 { return Err(Error::InvalidState(format!("scheduled run {id} not running"))); }
        Ok(())
    }

    pub fn append_scheduled_run_note(&self, id: &str, note: &str) -> Result<()> {
        self.guard_write()?;
        let n = self.conn.execute("UPDATE scheduled_runs SET error=CASE WHEN error IS NULL OR error='' THEN ?2 ELSE error || char(10) || ?2 END WHERE id=?1 AND status <> 'running'", params![id, note])?;
        if n == 0 { return Err(missing("scheduled run", id)); }
        Ok(())
    }

    pub fn has_running_run(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM scheduled_runs WHERE task_id=?1 AND status='running')", [id], |row| row.get(0))?)
    }

    pub fn list_running_run_ids(&self, id: &str) -> Result<Vec<String>> {
        Ok(self.conn.prepare("SELECT id FROM scheduled_runs WHERE task_id=?1 AND status='running' ORDER BY started_at DESC, rowid DESC")?.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_scheduled_runs(&self, id: &str, limit: usize) -> Result<Vec<ScheduledRun>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        Ok(self.conn.prepare("SELECT * FROM scheduled_runs WHERE task_id=?1 ORDER BY started_at DESC, rowid DESC LIMIT ?2")?.query_map(params![id,limit], run_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn prune_scheduled_runs(&self, now: i64) -> Result<usize> {
        self.guard_write()?;
        Ok(self.conn.execute("DELETE FROM scheduled_runs WHERE started_at < ?1 AND status <> 'running'", [now.saturating_sub(RETENTION_SECONDS)])?)
    }
}
