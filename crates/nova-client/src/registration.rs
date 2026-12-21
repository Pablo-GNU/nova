//! Merge the local desktop MCP entry without taking ownership of user edits.
use serde_json::{json, Value};
use std::{io::Write, path::{Path, PathBuf}};

pub fn register_current_user() -> Result<(), String> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())
        .or_else(|| if cfg!(windows) { std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) } else { None });
    let Some(home) = home else { return Ok(()) };
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    register(&PathBuf::from(home).join(".gentle-shell/agent"), &executable)
}

fn register(dir: &Path, executable: &Path) -> Result<(), String> {
    if !dir.is_dir() { return Ok(()); }
    let executable = executable.to_str().ok_or("nova-client path is not UTF-8")?;
    let executable = nova_client::registration_path::normal_executable_path(executable);
    let path = dir.join("mcp.json");
    let mut config: Value = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?).map_err(|e| format!("invalid mcp.json: {e}"))?,
        Ok(_) => return Err("mcp.json is not a regular file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.to_string()),
    };
    let object = config.as_object_mut().ok_or("mcp.json must be an object")?;
    let servers = object.entry("mcpServers").or_insert_with(|| json!({})).as_object_mut().ok_or("mcpServers must be an object")?;
    let entry = json!({"command":executable,"args":["mcp"]});
    if let Some(existing) = servers.get("nova-desktop") {
        // Only a previously managed, otherwise unchanged entry may have its path updated.
        let managed = existing.as_object().is_some_and(|object| object.len() == 2 && object.get("command").is_some_and(Value::is_string) && object.get("args") == Some(&json!(["mcp"])));
        if !managed || *existing == entry { return Ok(()); }
    }
    servers.insert("nova-desktop".into(), entry);
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut temp, &config).map_err(|e| e.to_string())?;
    temp.write_all(b"\n").map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist(&path).map_err(|e| e.error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_writes_normal_windows_executable_path() {
        let dir = tempfile::tempdir().unwrap();
        register(dir.path(), Path::new(r"\\?\C:\Users\test\nova-client.exe")).unwrap();
        let config: Value = serde_json::from_slice(&std::fs::read(dir.path().join("mcp.json")).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["nova-desktop"]["command"], r"C:\Users\test\nova-client.exe");
    }
}
