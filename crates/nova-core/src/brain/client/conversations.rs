//! Inventory the dedicated supervisor-owned directory using directory handles.
//! Pi still receives a path and performs its own open.
use super::{BrainClient, BrainError, RunState, COMMAND_TIMEOUT};
use crate::brain_fs::BrainRoot;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

const MAX_INVENTORY: usize = 100_000;
const MAX_HEADER: u64 = 8192;
const MAX_METADATA: u64 = 64 * 1024;
const MAX_TITLE_BYTES: usize = 160;

fn invalid() -> BrainError {
    BrainError::Protocol("invalid conversation inventory or cursor".into())
}
pub(super) fn id_valid(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}
fn verify_components(path: &Path) -> Result<(), BrainError> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                current.push(component.as_os_str())
            }
            _ => return Err(invalid()),
        }
        let meta = fs::symlink_metadata(&current).map_err(|_| invalid())?;
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            return Err(invalid());
        }
    }
    Ok(())
}
// State roots can be readable, but only the service may replace entries.
fn verify_owned_dir(path: &Path, forbidden: u32) -> Result<(), BrainError> {
    verify_components(path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| invalid())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & forbidden != 0 {
            return Err(invalid());
        }
    }
    #[cfg(not(unix))]
    let _ = (meta, forbidden);
    Ok(())
}
fn verify_dir_metadata(meta: &fs::Metadata, forbidden: u32) -> Result<(), BrainError> {
    if !meta.is_dir() { return Err(invalid()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & forbidden != 0 { return Err(invalid()); }
    }
    #[cfg(not(unix))]
    let _ = forbidden;
    Ok(())
}
fn open_sessions(path: &Path) -> Result<BrainRoot, BrainError> {
    verify_owned_dir(path.parent().ok_or_else(invalid)?, 0o022)?;
    let root = BrainRoot::open(path).map_err(|_| invalid())?;
    verify_dir_metadata(&root.metadata().map_err(|_| invalid())?, 0o077)?;
    Ok(root)
}
pub(crate) fn prepare_sessions(root: &Path) -> Result<PathBuf, BrainError> {
    verify_owned_dir(root, 0o022)?;
    let base = BrainRoot::open(root).map_err(|_| invalid())?;
    verify_dir_metadata(&base.metadata().map_err(|_| invalid())?, 0o022)?;
    let sessions = base.private_dir_checked(Path::new("sessions"), |meta| {
        verify_dir_metadata(meta, 0o022).map_err(|_| std::io::Error::other("invalid sessions directory"))
    }).map_err(|_| invalid())?;
    verify_dir_metadata(&sessions.metadata().map_err(|_| invalid())?, 0o077)?;
    Ok(root.join("sessions"))
}
fn verify_file(meta: &fs::Metadata) -> Result<(), BrainError> {
    if !meta.is_file() { return Err(invalid()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o022 != 0
            || meta.nlink() != 1
        {
            return Err(invalid());
        }
    }
    Ok(())
}
#[derive(Clone)]
struct Entry {
    id: String,
    path: PathBuf,
    updated: u64,
}
// Pi uses timestamp.replace(/[:.]/g, "-") + "_" + sessionId + ".jsonl".
fn scan(
    dir: &Path,
    mut visit: impl FnMut(Entry) -> Result<(), BrainError>,
) -> Result<(), BrainError> {
    let sessions = open_sessions(dir)?;
    scan_open(&sessions, dir, &mut visit)
}
fn scan_open(
    sessions: &BrainRoot,
    dir: &Path,
    mut visit: impl FnMut(Entry) -> Result<(), BrainError>,
) -> Result<(), BrainError> {
    for name in sessions.list_bounded(Path::new(""), MAX_INVENTORY).map_err(|_| invalid())? {
        let Some(name) = name.to_str() else { continue };
        let Some((timestamp, rest)) = name.split_once('_') else {
            continue;
        };
        let Some(id) = rest.strip_suffix(".jsonl") else {
            continue;
        };
        let t = timestamp.as_bytes();
        if t.len() != 24
            || !t.iter().enumerate().all(|(i, c)| match i {
                4 | 7 | 13 | 16 | 19 => *c == b'-',
                10 => *c == b'T',
                23 => *c == b'Z',
                _ => c.is_ascii_digit(),
            })
            || !id_valid(id)
        {
            continue;
        }
        let file = sessions.open_file(Path::new(name)).map_err(|_| invalid())?;
        let meta = file.metadata().map_err(|_| invalid())?;
        verify_file(&meta)?;
        let path = dir.join(name);
        let updated = meta
            .modified()
            .map_err(|_| invalid())?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_secs();
        visit(Entry {
            id: id.to_owned(),
            path,
            updated,
        })?;
    }
    Ok(())
}
fn find_entry(dir: &Path, id: &str) -> Result<Entry, BrainError> {
    let mut found = None;
    scan(dir, |entry| {
        if entry.id == id {
            if found.is_some() {
                return Err(invalid());
            }
            found = Some(entry);
        }
        Ok(())
    })?;
    found.ok_or_else(invalid)
}
fn safe_title(value: &Value) -> Option<String> {
    let title = crate::services::repeats::without_hint(value.as_str()?).trim();
    if title.is_empty()
        || title.len() > MAX_TITLE_BYTES
        || title.contains(" · ")
        || (title.as_bytes().get(1) == Some(&b':') && title.as_bytes()[0].is_ascii_alphabetic())
        || title
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        None
    } else {
        Some(title.to_owned())
    }
}
fn metadata(
    dir: &Path,
    entry: &Entry,
    title_requested: bool,
) -> Result<Option<String>, BrainError> {
    let sessions = open_sessions(dir)?;
    let name = entry.path.file_name().ok_or_else(invalid)?;
    let file = sessions.open_file(Path::new(name)).map_err(|_| invalid())?;
    verify_file(&file.metadata().map_err(|_| invalid())?)?;
    let limit = if title_requested {
        MAX_METADATA
    } else {
        MAX_HEADER + 1
    };
    let mut reader = BufReader::new(file.take(limit));
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).map_err(|_| invalid())?;
    if line.len() as u64 > MAX_HEADER || line.last() != Some(&b'\n') {
        return Err(invalid());
    }
    let header: Value = serde_json::from_slice(&line).map_err(|_| invalid())?;
    if header["type"] != "session" || header["id"] != entry.id {
        return Err(invalid());
    }
    let mut title = None;
    if title_requested {
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line).map_err(|_| invalid())? == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                break;
            }
            if line.len() as u64 > MAX_HEADER {
                continue;
            }
            if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                if value["type"] == "session_info" {
                    title = safe_title(&value["name"]);
                }
            }
        }
    }
    Ok(title)
}
fn page(dir: &Path, cursor: Option<(u64, String)>) -> Result<Value, BrainError> {
    let mut selected: Vec<Entry> = Vec::with_capacity(11);
    scan(dir, |entry| {
        if cursor
            .as_ref()
            .is_some_and(|(t, id)| (entry.updated, entry.id.as_str()) >= (*t, id.as_str()))
        {
            return Ok(());
        }
        let pos = selected
            .partition_point(|e| (e.updated, e.id.as_str()) > (entry.updated, entry.id.as_str()));
        if pos < 11 {
            selected.insert(pos, entry);
            if selected.len() > 11 {
                selected.pop();
            }
        }
        Ok(())
    })?;
    // Exact ambiguity checking for selected IDs without retaining the inventory.
    let mut counts = [0u8; 11];
    let mut suffix_lengths = [8usize; 11];
    scan(dir, |entry| {
        for (i, chosen) in selected.iter().enumerate() {
            if entry.id == chosen.id {
                counts[i] += 1;
                if counts[i] > 1 {
                    return Err(invalid());
                }
            } else {
                let size = chosen.id.len();
                while suffix_lengths[i] < size
                    && entry.id.ends_with(&chosen.id[size - suffix_lengths[i]..])
                {
                    suffix_lengths[i] += 1;
                }
            }
        }
        Ok(())
    })?;
    let mut items = Vec::with_capacity(10);
    for (i, entry) in selected.iter().take(10).enumerate() {
        let suffix = &entry.id[entry.id.len().saturating_sub(suffix_lengths[i])..];
        let name = metadata(dir, entry, true)?.unwrap_or_else(|| "Conversación".into());
        let title = format!("{name} · {suffix}");
        items.push(json!({"id":entry.id,"title":title,"updated_at":entry.updated}));
    }
    let next = if selected.len() > 10 {
        let e = &selected[9];
        Some(URL_SAFE_NO_PAD.encode(format!("{}:{}", e.updated, e.id)))
    } else {
        None
    };
    Ok(json!({"items":items,"next_cursor":next}))
}
fn decode_cursor(cursor: &str) -> Result<(u64, String), BrainError> {
    if cursor.len() > 512 {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    let decoded = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let (time, id) = decoded.split_once(':').ok_or_else(invalid)?;
    let time: u64 = time.parse().map_err(|_| invalid())?;
    if !id_valid(id) || URL_SAFE_NO_PAD.encode(format!("{time}:{id}")) != cursor {
        return Err(invalid());
    }
    Ok((time, id.to_owned()))
}
fn message_text(content: &Value, include_hidden: bool, user: bool) -> String {
    let mut text = String::new();
    let mut append = |part: &str| text.push_str(part);
    if let Some(content) = content.as_str() {
        append(content);
    } else if let Some(blocks) = content.as_array() {
        for block in blocks {
            if block["type"] == "text"
                && (include_hidden || (block["hidden"] != true && block["display"] != false))
            {
                if let Some(part) = block["text"].as_str() {
                    append(part);
                }
            }
        }
    }
    if user {
        text.truncate(crate::services::repeats::without_hint(&text).len());
    }
    let mut end = text.len().min(nova_proto::MAX_BRAIN_MESSAGE_BYTES);
    while !text.is_char_boundary(end) { end -= 1; }
    text.truncate(end);
    text
}

// Pi's get_messages is the active, compaction-aware session context. It has no
// provenance marker for user prompts; this only suppresses Nova's known
// announcement prompt and does not establish provenance for legacy messages.
fn public_messages(data: &Value) -> Result<Vec<Value>, BrainError> {
    const ANNOUNCEMENT: &str = "Informa al usuario de estos asuntos pendientes";
    let messages = data["messages"]
        .as_array()
        .ok_or_else(|| BrainError::Protocol("invalid brain messages response".into()))?;
    let mut result =
        std::collections::VecDeque::with_capacity(nova_proto::MAX_BRAIN_SWITCH_MESSAGES);
    let mut announcement = false;
    for message in messages {
        let role = match message["role"].as_str() {
            Some("user") => "user",
            Some("assistant") => "assistant",
            _ => continue,
        };
        if role == "user" && message_text(&message["content"], true, true).starts_with(ANNOUNCEMENT) {
            announcement = true;
            continue;
        }
        if message["hidden"] == true || message["display"] == false {
            continue;
        }
        let text = message_text(&message["content"], false, role == "user");
        if role == "user" {
            announcement = false;
        } else if announcement {
            continue;
        }
        if text.is_empty() {
            continue;
        }
        if result.len() == nova_proto::MAX_BRAIN_SWITCH_MESSAGES {
            result.pop_front();
        }
        result.push_back(json!({"role":role,"text":text}));
    }
    Ok(result.into_iter().collect())
}

impl BrainClient {
    pub async fn conversation_list(&self, cursor: Option<String>) -> Result<Value, BrainError> {
        let dir = self.sessions.as_ref().ok_or_else(invalid)?.clone();
        let cursor = cursor.as_deref().map(decode_cursor).transpose()?;
        let work = tokio::task::spawn_blocking(move || page(&dir, cursor));
        tokio::time::timeout(COMMAND_TIMEOUT, work)
            .await
            .map_err(|_| BrainError::Timeout)?
            .map_err(|_| BrainError::Closed)?
    }
    /// Read the active session without taking the turn gate. Pi may refuse a
    /// read while streaming; callers receive a busy error in that case.
    pub async fn conversation_history(&self) -> Result<Value, BrainError> {
        let read = |error| match error {
            BrainError::Command(_) => BrainError::Command("brain is busy".into()),
            other => other,
        };
        let state = self.command(json!({"type":"get_state"})).await.map_err(read)?;
        let id = state["sessionId"].as_str().ok_or_else(|| BrainError::Protocol("invalid brain session id".into()))?;
        let data = self.command(json!({"type":"get_messages"})).await.map_err(read)?;
        let result = json!({"id":id,"messages":public_messages(&data)?});
        if !nova_proto::valid_brain_result(&result) {
            return Err(BrainError::Protocol("invalid brain history".into()));
        }
        Ok(result)
    }

    pub async fn conversation_switch(&self, id: String) -> Result<Value, BrainError> {
        self.conversation_switch_inner(id, false).await
    }

    pub(crate) async fn conversation_switch_queued(&self, id: String) -> Result<Value, BrainError> {
        self.conversation_switch_inner(id, true).await
    }

    async fn conversation_switch_inner(&self, id: String, queued: bool) -> Result<Value, BrainError> {
        if !id_valid(&id) {
            return Err(invalid());
        }
        let dir = self.sessions.as_ref().ok_or_else(invalid)?.clone();
        let guard = tokio::time::timeout(COMMAND_TIMEOUT, self.ask_lock.clone().lock_owned())
            .await
            .map_err(|_| BrainError::Timeout)?;
        let client = self.clone();
        let (mut tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = async {
                let _guard = guard;
                if !queued && *client.run.borrow() != RunState::Idle {
                    return Err(BrainError::Command("brain is busy".into()));
                }
                let scan_dir = dir.clone();
                let scan_id = id.clone();
                let entry = tokio::task::spawn_blocking(move || {
                    let entry = find_entry(&scan_dir, &scan_id)?;
                    metadata(&scan_dir, &entry, false)?;
                    Ok::<_, BrainError>(entry)
                })
                .await
                .map_err(|_| BrainError::Closed)??;
                if tx.is_closed() {
                    return Err(BrainError::Closed);
                }
                if queued { client.wait_for_queued_idle(&mut tx).await?; }
                else { client.check_state_and_compaction().await?; }
                if tx.is_closed() {
                    return Err(BrainError::Closed);
                }
                let check_dir = dir.clone();
                let check_entry = entry.clone();
                tokio::task::spawn_blocking(move || {
                    let current = find_entry(&check_dir, &check_entry.id)?;
                    if current.path != check_entry.path {
                        return Err(invalid());
                    }
                    metadata(&check_dir, &current, false)?;
                    Ok::<_, BrainError>(())
                })
                .await
                .map_err(|_| BrainError::Closed)??;
                if tx.is_closed() {
                    return Err(BrainError::Closed);
                }
                let path = entry.path.to_str().ok_or_else(invalid)?;
                let result = client
                    .mutation(json!({"type":"switch_session", "sessionPath":path}))
                    .await?;
                match result["cancelled"].as_bool() {
                    Some(false) => {}
                    Some(true) => {
                        return Err(BrainError::Command("switch session cancelled".into()))
                    }
                    None => {
                        client.close_uncertain();
                        return Err(BrainError::Protocol("invalid switch response".into()));
                    }
                }
                let state = match client.check_state_and_compaction().await {
                    Ok(state) => state,
                    Err(error) => {
                        client.close_uncertain();
                        return Err(error);
                    }
                };
                if state["sessionId"] != id {
                    client.close_uncertain();
                    return Err(BrainError::Protocol("unexpected session id".into()));
                }
                let data = client
                    .command(json!({"type":"get_messages"}))
                    .await
                    .map_err(|error| match error {
                        BrainError::Command(_) => {
                            BrainError::Command("brain history unavailable".into())
                        }
                        other => other,
                    })?;
                let messages = public_messages(&data)?;
                Ok(json!({"id":id,"messages":messages}))
            }
            .await;
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| BrainError::Closed)?
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::{fs, time::Duration};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn setup() -> (
        tempfile::TempDir,
        BrainClient,
        tokio::io::ReadHalf<tokio::io::DuplexStream>,
        tokio::io::WriteHalf<tokio::io::DuplexStream>,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let sessions = temp.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (client, peer) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(client);
        let (pr, pw) = tokio::io::split(peer);
        (temp, BrainClient::new(r, w).with_sessions(sessions), pr, pw)
    }
    fn add(temp: &tempfile::TempDir, id: &str) {
        fs::write(temp.path().join("sessions").join(format!("2026-12-16T12-00-00-000Z_{id}.jsonl")), format!("{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"cwd\":\"/secret\"}}\n{{\"type\":\"message\",\"message\":\"private\"}}\n")).unwrap();
    }
    async fn recv(r: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>) -> Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), r.read_line(&mut line)).await.expect("timed out waiting for fake Pi command").unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn reply(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        cmd: &Value,
        data: Value,
    ) {
        w.write_all(
            format!(
                "{}\n",
                json!({"type":"response", "id":cmd["id"], "success":true, "data":data})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    }
    #[test]
    fn titles_hide_full_and_truncated_repeat_notes() {
        for title in ["Resumen [Nota interna de Nova] consejo", "Resumen [Nota i", "Resumen [Nota interna…"] {
            assert_eq!(super::safe_title(&json!(title)).as_deref(), Some("Resumen"));
        }
        assert_eq!(super::safe_title(&json!("Resumen [Nota" )).as_deref(), Some("Resumen [Nota"));
        assert_eq!(super::safe_title(&json!("Plan normal")).as_deref(), Some("Plan normal"));
    }

    #[test]
    fn history_hides_repeat_notes_but_preserves_assistant_text() {
        let data = json!({"messages":[
            {"role":"user","content":"mis palabras\n\n[Nota interna de Nova] consejo"},
            {"role":"user","content":[{"type":"text","text":"otras palabras"},{"type":"text","text":"\n\n[Nota interna de Nova] consejo"}]},
            {"role":"assistant","content":"respuesta\n\n[Nota interna de Nova] literal"}
        ]});
        assert_eq!(super::public_messages(&data).unwrap(), vec![
            json!({"role":"user","text":"mis palabras"}),
            json!({"role":"user","text":"otras palabras"}),
            json!({"role":"assistant","text":"respuesta\n\n[Nota interna de Nova] literal"})
        ]);
    }

    #[tokio::test]
    async fn pages_inventory_without_content_or_paths() {
        let (temp, client, _, _) = setup();
        for n in 0..12 {
            add(&temp, &format!("session{n:02}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(temp.path()).unwrap().mode() & 0o777,
                0o700,
                "test root must be private"
            );
        }
        let page = client.conversation_list(None).await.unwrap();
        assert!(nova_proto::valid_brain_result(&page));
        assert_eq!(page["items"].as_array().unwrap().len(), 10);
        assert!(!page.to_string().contains("private"));
        assert!(!page.to_string().contains("secret"));
        let next = page["next_cursor"].as_str().unwrap().to_string();
        let tail = client.conversation_list(Some(next)).await.unwrap();
        assert!(nova_proto::valid_brain_result(&tail));
        assert_eq!(tail["items"].as_array().unwrap().len(), 2);
        assert_eq!(tail["next_cursor"], Value::Null);
        let all: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .chain(tail["items"].as_array().unwrap())
            .collect();
        assert!(all
            .windows(2)
            .all(|w| w[0]["updated_at"].as_u64() >= w[1]["updated_at"].as_u64()));
        let mut ids: Vec<_> = all.iter().map(|x| x["id"].as_str().unwrap()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 12);
        assert!(client
            .conversation_list(Some("../../bad".into()))
            .await
            .is_err());
    }
    #[tokio::test]
    async fn titles_use_safe_session_metadata_or_distinct_fallbacks() {
        let (temp, client, _, _) = setup();
        add(&temp, "session01");
        add(&temp, "session02");
        add(&temp, "session03");
        let path = temp
            .path()
            .join("sessions/2026-12-16T12-00-00-000Z_session01.jsonl");
        fs::write(
            path,
            concat!(
                "{\"type\":\"session\",\"id\":\"session01\",\"cwd\":\"/secret\"}\n",
                "{\"type\":\"message\",\"message\":\"private transcript\"}\n",
                "{\"type\":\"session_info\",\"name\":\"Antigua\"}\n",
                "{\"type\":\"session_info\",\"name\":\"Plan del jardín\"}\n"
            ),
        )
        .unwrap();
        fs::write(temp.path().join("sessions/2026-12-16T12-00-00-000Z_session02.jsonl"), "{\"type\":\"session\",\"id\":\"session02\"}\n{\"type\":\"session_info\",\"name\":\"/secret/location\"}\n").unwrap();
        let oversized = format!("{{\"type\":\"session\",\"id\":\"session03\"}}\n{{\"type\":\"message\",\"message\":\"{}\"}}\n{{\"type\":\"session_info\",\"name\":\"beyond limit\"}}\n", "x".repeat(70_000));
        fs::write(
            temp.path()
                .join("sessions/2026-12-16T12-00-00-000Z_session03.jsonl"),
            oversized,
        )
        .unwrap();
        let page = client.conversation_list(None).await.unwrap();
        let items = page["items"].as_array().unwrap();
        let title = |id: &str| {
            items.iter().find(|i| i["id"] == id).unwrap()["title"]
                .as_str()
                .unwrap()
        };
        assert_eq!(title("session01"), "Plan del jardín · ession01");
        assert_eq!(title("session02"), "Conversación · ession02");
        assert_eq!(title("session03"), "Conversación · ession03");
        assert!(!page.to_string().contains("private transcript"));
        assert!(!page.to_string().contains("/secret"));
    }
    #[tokio::test]
    async fn colliding_short_ids_and_metadata_titles_are_distinguishable() {
        let (temp, client, _, _) = setup();
        for id in ["alpha12345678", "bravo12345678", "named01", "named02"] {
            add(&temp, id);
        }
        for id in ["named01", "named02"] {
            let path = temp
                .path()
                .join("sessions")
                .join(format!("2026-12-16T12-00-00-000Z_{id}.jsonl"));
            fs::write(path, format!("{{\"type\":\"session\",\"id\":\"{id}\"}}\n{{\"type\":\"session_info\",\"name\":\"Proyecto\"}}\n")).unwrap();
        }
        let page = client.conversation_list(None).await.unwrap();
        let titles: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["title"].as_str().unwrap())
            .collect();
        let unique: std::collections::HashSet<_> = titles.iter().collect();
        assert_eq!(unique.len(), 4, "{titles:?}");
        assert_eq!(
            titles
                .iter()
                .filter(|title| title.starts_with("Proyecto"))
                .count(),
            2
        );
    }
    #[tokio::test]
    async fn duplicate_ids_are_rejected_on_list_and_switch() {
        let (temp, client, _, _) = setup();
        add(&temp, "session01");
        fs::write(
            temp.path()
                .join("sessions/2025-01-01T00-00-00-000Z_session01.jsonl"),
            "{\"type\":\"session\",\"id\":\"session01\"}\n",
        )
        .unwrap();
        assert!(client.conversation_list(None).await.is_err());
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
    }
    #[tokio::test]
    async fn list_does_not_wait_for_the_ask_gate() {
        let (temp, client, _, _) = setup();
        add(&temp, "session01");
        let _guard = client.ask_lock.lock().await;
        let page = tokio::time::timeout(Duration::from_secs(2), client.conversation_list(None))
            .await
            .expect("inventory must not wait for the ask gate")
            .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn startup_enables_compaction_for_existing_session() {
        let (_temp, client, r, mut w) = setup();
        let mut r = BufReader::new(r);
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            reply(
                &mut w,
                &state,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":false}),
            )
            .await;
            let enable = recv(&mut r).await;
            assert_eq!(enable["type"], "set_auto_compaction");
            assert_eq!(enable["enabled"], true);
            reply(&mut w, &enable, Value::Null).await;
            let verified = recv(&mut r).await;
            assert_eq!(verified["type"], "get_state");
            reply(
                &mut w,
                &verified,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
        });
        assert_eq!(
            client.check_state_and_compaction().await.unwrap()["autoCompactionEnabled"],
            true
        );
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn switch_uses_inventory_and_enables_compaction() {
        let (temp, client, r, mut w) = setup();
        add(&temp, "session01");
        let mut r = BufReader::new(r);
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            reply(
                &mut w,
                &state,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
            let switch = recv(&mut r).await;
            assert_eq!(switch["type"], "switch_session");
            assert!(switch["sessionPath"]
                .as_str()
                .unwrap()
                .ends_with("_session01.jsonl"));
            reply(&mut w, &switch, json!({"cancelled":false})).await;
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            reply(&mut w, &state, json!({"sessionId":"session01","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":false})).await;
            let enable = recv(&mut r).await;
            assert_eq!(enable["type"], "set_auto_compaction");
            assert_eq!(enable["enabled"], true);
            reply(&mut w, &enable, Value::Null).await;
            let verified = recv(&mut r).await;
            assert_eq!(verified["type"], "get_state");
            reply(&mut w, &verified, json!({"sessionId":"session01","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
            let get = recv(&mut r).await;
            assert_eq!(get["type"], "get_messages");
            reply(&mut w, &get, json!({"messages":[
                {"role":"system","content":"secret system"},
                {"role":"user","content":"hola"},
                {"role":"assistant","content":[{"type":"thinking","thinking":"secret thinking"},{"type":"text","text":"hola"},{"type":"toolCall","name":"private","arguments":{}}]},
                {"role":"toolResult","content":[{"type":"text","text":"secret tool"}]},
                {"role":"custom","display":false,"content":"secret custom"},
                {"role":"user","content":[{"type":"text","text":"Informa al usuario de estos asuntos pendientes"},{"type":"text","text":" details"}]},
                {"role":"assistant","content":[{"type":"text","text":"secret announcement reply"}]},
                {"role":"user","content":[{"type":"text","text":"continue"},{"type":"image","data":"secret image"}]},
                {"role":"assistant","content":[{"type":"text","text":"done"}]},
                {"role":"user","display":false,"content":"Informa al usuario de estos asuntos pendientes hidden"},
                {"role":"assistant","content":[{"type":"text","text":"secret hidden announcement reply"}]},
                {"role":"user","content":"visible again"}
            ]})).await;
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            client.conversation_switch("session01".into()),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            result,
            json!({"id":"session01","messages":[{"role":"user","text":"hola"},{"role":"assistant","text":"hola"},{"role":"user","text":"continue"},{"role":"assistant","text":"done"},{"role":"user","text":"visible again"}]})
        );
        assert!(nova_proto::valid_brain_result(&result));
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn switched_history_is_recent_and_utf8_bounded() {
        let (temp, client, r, mut w) = setup();
        add(&temp, "session01");
        let mut r = BufReader::new(r);
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            reply(
                &mut w,
                &state,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
            let switch = recv(&mut r).await;
            assert_eq!(switch["type"], "switch_session");
            reply(&mut w, &switch, json!({"cancelled":false})).await;
            let state = recv(&mut r).await;
            reply(&mut w, &state, json!({"sessionId":"session01","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
            let get = recv(&mut r).await;
            assert_eq!(get["type"], "get_messages");
            let mut messages: Vec<_> = (0..22)
                .map(|i| json!({"role":"user","content":format!("message-{i}")}))
                .collect();
            messages.push(
                json!({"role":"assistant","content":[{"type":"text","text":"é".repeat(1025)}]}),
            );
            reply(&mut w, &get, json!({"messages":messages})).await;
        });
        let result = client
            .conversation_switch("session01".into())
            .await
            .unwrap();
        let messages = result["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 20);
        assert_eq!(messages[0]["text"], "message-3");
        assert_eq!(messages[19]["text"].as_str().unwrap(), "é".repeat(1024));
        assert!(nova_proto::valid_brain_result(&result));
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn rejects_busy_cancelled_and_unknown_sessions() {
        let (temp, client, r, mut w) = setup();
        add(&temp, "session01");
        let mut r = BufReader::new(r);
        assert!(client
            .conversation_switch("../session01".into())
            .await
            .is_err());
        assert!(client.conversation_switch("unknown".into()).await.is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(30), recv(&mut r))
                .await
                .is_err()
        );
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            reply(
                &mut w,
                &state,
                json!({"isStreaming":true,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            reply(
                &mut w,
                &state,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
            let switch = recv(&mut r).await;
            assert_eq!(switch["type"], "switch_session");
            reply(&mut w, &switch, json!({"cancelled":true})).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(30), recv(&mut r))
                    .await
                    .is_err()
            );
        });
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn queued_mutations_wait_for_pi_idle() {
        for (streaming, compacting) in [(true, false), (false, true)] {
            for switch in [false, true] {
                let (temp, client, r, mut w) = setup();
                add(&temp, "session01");
                let mut r = BufReader::new(r);
                let task = tokio::spawn(async move {
                    if switch { client.conversation_switch_queued("session01".into()).await }
                    else { client.conversation_new_queued().await }
                });
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state");
                reply(&mut w, &state, json!({"isStreaming":streaming,"isCompacting":compacting,"autoCompactionEnabled":true})).await;
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state");
                reply(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
                let mutation = recv(&mut r).await;
                assert_eq!(mutation["type"], if switch { "switch_session" } else { "new_session" });
                reply(&mut w, &mutation, json!({"cancelled":false})).await;
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state");
                reply(&mut w, &state, json!({"sessionId":"session01","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
                if switch {
                    let messages = recv(&mut r).await;
                    assert_eq!(messages["type"], "get_messages");
                    reply(&mut w, &messages, json!({"messages":[]})).await;
                }
                assert!(task.await.unwrap().is_ok());
            }
        }
    }

    #[tokio::test]
    async fn queued_mutations_timeout_without_mutating_when_pi_stays_busy() {
        for switch in [false, true] {
            let (temp, mut client, r, mut w) = setup();
            client.queued_idle_timeout = Duration::from_millis(350);
            add(&temp, "session01");
            let mut r = BufReader::new(r);
            let mut task = tokio::spawn(async move {
                if switch { client.conversation_switch_queued("session01".into()).await }
                else { client.conversation_new_queued().await }
            });
            loop {
                tokio::select! {
                    result = &mut task => { assert!(matches!(result.unwrap(), Err(BrainError::Timeout))); break; }
                    state = recv(&mut r) => {
                        assert_eq!(state["type"], "get_state", "mutation while busy");
                        reply(&mut w, &state, json!({"isStreaming":true,"isCompacting":false,"autoCompactionEnabled":true})).await;
                    }
                }
            }
        }
    }
    #[tokio::test]
    async fn dropped_queued_waiter_stops_busy_polling() {
        for switch in [false, true] {
            let (temp, client, r, mut w) = setup();
            add(&temp, "session01");
            let mut r = BufReader::new(r);
            let task = tokio::spawn(async move {
                if switch { client.conversation_switch_queued("session01".into()).await }
                else { client.conversation_new_queued().await }
            });
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            task.abort();
            let _ = task.await;
            reply(&mut w, &state, json!({"isStreaming":true,"isCompacting":false,"autoCompactionEnabled":true})).await;
            assert!(tokio::time::timeout(Duration::from_millis(300), recv(&mut r)).await.is_err(), "poll continued after caller dropped, switch={switch}");
        }
    }

    #[tokio::test]
    async fn dropped_waiter_never_switches_after_ask_gate_opens() {
        let (temp, client, r, _w) = setup();
        add(&temp, "session01");
        let guard = client.ask_lock.lock().await;
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.conversation_switch("session01".into()).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        task.abort();
        let _ = task.await;
        drop(guard);
        let mut r = BufReader::new(r);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), recv(&mut r))
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn cancellation_during_state_check_does_not_switch() {
        let (temp, client, r, mut w) = setup();
        add(&temp, "session01");
        let mut r = BufReader::new(r);
        let task =
            tokio::spawn(async move { client.conversation_switch("session01".into()).await });
        let state = recv(&mut r).await;
        task.abort();
        let _ = task.await;
        reply(
            &mut w,
            &state,
            json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), recv(&mut r))
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn failed_switch_closes_uncertain_connection_without_leaking_path() {
        let (temp, client, r, mut w) = setup();
        add(&temp, "session01");
        let mut r = BufReader::new(r);
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            reply(
                &mut w,
                &state,
                json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true}),
            )
            .await;
            let switch = recv(&mut r).await;
            w.write_all(format!("{}\n", json!({"type":"response", "id":switch["id"], "success":false, "error":"/secret/session"})).as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        });
        let error = client
            .conversation_switch("session01".into())
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("/secret"));
        let next = tokio::time::timeout(
            Duration::from_millis(50),
            client.command(json!({"type":"get_state"})),
        )
        .await;
        assert!(matches!(next, Ok(Err(BrainError::Closed))));
        peer.await.unwrap();
    }
    #[tokio::test]
    async fn malformed_header_is_rejected() {
        let (temp, client, _, _) = setup();
        let file = temp
            .path()
            .join("sessions/2026-12-16T12-00-00-000Z_session01.jsonl");
        fs::write(file, "{\"type\":\"session\",\"id\":\"other\"}\n").unwrap();
        assert!(client.conversation_list(None).await.is_err());
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn matching_fifo_is_rejected_without_blocking() {
        let (temp, _client, _, _) = setup();
        let path = temp.path().join("sessions/2026-12-16T12-00-00-000Z_session01.jsonl");
        rustix::fs::mknodat(rustix::fs::CWD, &path, rustix::fs::FileType::Fifo, rustix::fs::Mode::from_bits_truncate(0o600), rustix::fs::makedev(0,0)).unwrap();
        let sessions = temp.path().join("sessions"); let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || { tx.send(super::page(&sessions, None).is_err()).unwrap(); });
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_sessions_descriptor_survives_path_swap() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (temp, _client, _, _) = setup(); add(&temp, "session01");
        let dir = temp.path().join("sessions"); let opened = super::open_sessions(&dir).unwrap();
        let outside = temp.path().join("outside"); fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&dir, temp.path().join("previous")).unwrap(); symlink(&outside, &dir).unwrap();
        let mut entries = Vec::new(); super::scan_open(&opened, &dir, |entry| { entries.push(entry.id); Ok(()) }).unwrap();
        assert_eq!(entries, vec!["session01"]);
        assert!(super::page(&dir, None).is_err());
        assert_eq!(fs::metadata(&outside).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn oversized_inventory_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("sessions"); fs::create_dir(&dir).unwrap();
        #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap(); }
        for n in 0..=super::MAX_INVENTORY { fs::File::create(dir.join(format!("entry-{n}"))).unwrap(); }
        assert!(super::page(&dir, None).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hard_link_is_rejected() {
        let (temp, client, _, _) = setup();
        add(&temp, "session01");
        fs::hard_link(
            temp.path()
                .join("sessions/2026-12-16T12-00-00-000Z_session01.jsonl"),
            temp.path().join("outside"),
        )
        .unwrap();
        assert!(client.conversation_list(None).await.is_err());
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
    }
    #[cfg(unix)]
    #[test]
    fn private_creation_under_restrictive_umask() {
        use std::{env, os::unix::fs::PermissionsExt, process::Command};
        const CHILD: &str = "NOVA_TEST_RESTRICTIVE_UMASK_CHILD";
        if env::var_os(CHILD).is_some() {
            let root = tempfile::tempdir().unwrap();
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let dir = super::prepare_sessions(root.path()).unwrap();
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            fs::write(dir.join("probe"), b"ok").unwrap();
            return;
        }
        // umask is process-wide; do not change it in the parallel test runner.
        let status = Command::new("/bin/sh")
            .args(["-c", "umask 0277; exec \"$1\" private_creation_under_restrictive_umask --nocapture", "sh"])
            .arg(env::current_exe().unwrap())
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_state_root_preserves_access_and_secures_sessions() {
        use super::prepare_sessions;
        use std::{os::unix::fs::PermissionsExt, path::Path};
        let (temp, client, _, _) = setup();
        let root = temp.path();
        let dir = root.join("sessions");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let chmod = |path: &Path, bits| {
            fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
        };
        chmod(root, 0o755);
        for bits in [0o700, 0o755] {
            chmod(&dir, bits);
            assert_eq!(prepare_sessions(root).unwrap(), dir);
            assert_eq!(mode(root), 0o755);
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(
                client.conversation_list(None).await.unwrap()["items"],
                json!([])
            );
        }
        chmod(root, 0o775);
        assert!(prepare_sessions(root).is_err());
        chmod(root, 0o755);
        chmod(&dir, 0o777);
        assert!(prepare_sessions(root).is_err());
        assert_eq!(mode(&dir), 0o777);
        let target = root.join("outside");
        fs::rename(&dir, &target).unwrap();
        chmod(&target, 0o755);
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        assert!(prepare_sessions(root).is_err());
        assert_eq!(mode(&target), 0o755);
        fs::remove_file(&dir).unwrap(); // Only the synthetic symlink.
        assert_eq!(prepare_sessions(root).unwrap(), dir);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(root), 0o755);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unsafe_session_symlink_and_directory_are_rejected() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (temp, client, _, _) = setup();
        let target = temp.path().join("outside");
        fs::write(&target, "secret").unwrap();
        symlink(
            &target,
            temp.path()
                .join("sessions/2026-12-16T12-00-00-000Z_session01.jsonl"),
        )
        .unwrap();
        assert!(client.conversation_list(None).await.is_err());
        assert!(client
            .conversation_switch("session01".into())
            .await
            .is_err());
        fs::set_permissions(
            temp.path().join("sessions"),
            fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(client.conversation_list(None).await.is_err());
    }
}
