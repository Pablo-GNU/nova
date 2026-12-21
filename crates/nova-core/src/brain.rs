use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
};

// These primitives are consumed by the upcoming setup command.
#[allow(dead_code)]
mod install {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{self, Read},
        path::{Component, Path},
    };

    pub(super) const NODE_VERSION: &str = "24.21.0";
    pub(super) const GENTLE_PI_PACKAGE: &str = "gentle-pi@5.3.0";
    pub(super) const PI_CODING_AGENT_PACKAGE: &str = "@earendil-works/pi-coding-agent@1.10.0";

    pub(super) fn node_artifact(arch: &str) -> Option<(String, String, &'static str)> {
        let (arch, hash) = match arch {
            "x86_64" => (
                "x64",
                "fd8e59d5a511510f6a298afb548f18c7d2b1be404d8b4a27d94fbe49f56cb2d6",
            ),
            "aarch64" => (
                "arm64",
                "6ad1325edbdb5649c379b75a237147a666c95d4f9ae8d340fef2d1575d289ad2",
            ),
            _ => return None,
        };
        let file = format!("node-v{NODE_VERSION}-linux-{arch}.tar.xz");
        let url = format!("https://nodejs.org/dist/v{NODE_VERSION}/{file}");
        Some((file, url, hash))
    }

    #[derive(Debug, thiserror::Error)]
    pub(super) enum VerifyError {
        #[error(transparent)]
        Io(#[from] io::Error),
        #[error("SHA-256 mismatch: expected {expected}, actual {actual}")]
        Mismatch { expected: String, actual: String },
    }

    pub(super) fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
        let mut file = fs::File::open(path)?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 8192];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Ok(hash.finalize().into())
    }

    pub(super) fn verify_sha256(path: &Path, expected_hex: &str) -> Result<(), VerifyError> {
        use std::fmt::Write;
        let mut actual = String::with_capacity(64);
        for byte in sha256_file(path)? {
            write!(actual, "{byte:02x}").expect("writing to String cannot fail");
        }
        if actual == expected_hex {
            Ok(())
        } else {
            Err(VerifyError::Mismatch {
                expected: expected_hex.to_owned(),
                actual,
            })
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("invalid archive entry: {0}")]
    pub(super) struct EntryError(String);

    pub(super) fn validate_tar_entries(entries: &[&str], top: &str) -> Result<(), EntryError> {
        for &entry in entries {
            let path = Path::new(entry);
            if entry.is_empty()
                || entry.contains('\\')
                || path.is_absolute()
                || path.components().any(|c| matches!(c, Component::ParentDir))
                || !(entry == top || entry.strip_prefix(top).is_some_and(|s| s.starts_with('/')))
            {
                return Err(EntryError(entry.to_owned()));
            }
        }
        Ok(())
    }

    pub(super) fn publish_dir_atomically(staging: &Path, dest: &Path) -> io::Result<()> {
        let mut prev_name = dest.as_os_str().to_os_string();
        prev_name.push(".prev");
        let prev = Path::new(&prev_name);
        let exists = match fs::symlink_metadata(dest) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if exists {
            match fs::symlink_metadata(prev) {
                Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(prev)?,
                Ok(_) => fs::remove_file(prev)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            fs::rename(dest, prev)?;
        }
        if let Err(error) = fs::rename(staging, dest) {
            if exists {
                fs::rename(prev, dest).map_err(|restore| {
                    io::Error::other(format!(
                        "publish failed: {error}; restore failed: {restore}"
                    ))
                })?;
            }
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
use install::*;

use nova_core::brain::{retry_busy, BrainEnv};

#[allow(dead_code)]
struct Programs {
    curl: PathBuf,
    tar: PathBuf,
    node: PathBuf,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            curl: "curl".into(),
            tar: "tar".into(),
            node: "node".into(),
        }
    }
}

const INSTALLER_URL: &str = "https://registry.npmjs.org/gentle-pi/-/gentle-pi-5.3.0.tgz";
#[allow(dead_code)]
const INSTALLER_INTEGRITY: &str = "sha512-tdxM6HCgRGUKhnmCSjKkEOIv2ukeDiWRezmjysTIZeveV+Bl+PyXIICYjj5JC4bhNcjJ1XSkVIzpwB34hsgLow==";

type SetupResult<T> = Result<T, Box<dyn std::error::Error>>;

fn resolve_node(explicit: Option<&OsStr>) -> SetupResult<PathBuf> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let path = if let Some(path) = explicit {
        PathBuf::from(path)
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join("node"))
            .find(|path| {
                std::fs::metadata(path).is_ok_and(|m| {
                    #[cfg(unix)]
                    {
                        m.is_file() && m.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    {
                        m.is_file()
                    }
                })
            })
            .ok_or("node >= 22 not found; install it or pass --node <path>")?
    };
    Ok(if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    })
}

fn spawn_error(program: &str, step: &str, error: std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("running {program} ({step}): {error}"))
}

#[allow(dead_code)]
fn fetch_installer(env: &BrainEnv, programs: &Programs) -> SetupResult<PathBuf> {
    fetch_installer_with_integrity(env, programs, INSTALLER_INTEGRITY)
}

fn fetch_installer_with_integrity(
    env: &BrainEnv,
    programs: &Programs,
    expected: &str,
) -> SetupResult<PathBuf> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::{Digest, Sha512};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{
        fs,
        io::{self, Read},
    };

    let tmp = env
        .root
        .parent()
        .ok_or("brain root has no parent")?
        .join("tmp");
    for dir in [&env.root, &tmp] {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let archive = tmp.join("gentle-pi-5.3.0.tgz");
    let status = retry_busy(|| {
        Command::new(&programs.curl)
            .args(["--proto", "=https", "--tlsv1.2", "-fsSL", "-o"])
            .arg(&archive)
            .arg(INSTALLER_URL)
            .status()
    })
    .map_err(|e| spawn_error("curl", "installer download", e))?;
    if !status.success() {
        return Err(format!("curl failed: {status}").into());
    }
    let mut file = fs::File::open(&archive)?;
    let mut hash = Sha512::new();
    let mut buffer = [0; 8192];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let actual = format!("sha512-{}", STANDARD.encode(hash.finalize()));
    if actual != expected {
        fs::remove_file(&archive).map_err(|e| io::Error::other(format!("integrity mismatch: expected {expected}, actual {actual}; removing archive failed: {e}")))?;
        return Err(format!("integrity mismatch: expected {expected}, actual {actual}").into());
    }
    let listing = retry_busy(|| {
        Command::new(&programs.tar)
            .arg("-tzf")
            .arg(&archive)
            .output()
    })
    .map_err(|e| spawn_error("tar", "archive listing", e))?;
    if !listing.status.success() {
        return Err(format!("tar listing failed: {}", listing.status).into());
    }
    let text = std::str::from_utf8(&listing.stdout)?;
    install::validate_tar_entries(&text.lines().collect::<Vec<_>>(), "package")?;
    let extract = tmp.join("extract");
    match fs::remove_dir_all(&extract) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    fs::create_dir_all(&extract)?;
    let status = retry_busy(|| {
        Command::new(&programs.tar)
            .arg("-xzf")
            .arg(&archive)
            .args(["--no-same-owner", "-C"])
            .arg(&extract)
            .status()
    })
    .map_err(|e| spawn_error("tar", "archive extraction", e))?;
    if !status.success() {
        return Err(format!("tar extraction failed: {status}").into());
    }
    let scripts = extract.join("package/scripts");
    if !scripts.join("bundled-install.mjs").is_file() {
        return Err("installer missing package/scripts/bundled-install.mjs".into());
    }
    Ok(scripts)
}

#[allow(dead_code)]
fn node_version_ok(programs: &Programs) -> SetupResult<()> {
    let output = retry_busy(|| Command::new(&programs.node).arg("--version").output())
        .map_err(|e| spawn_error("node", "version check", e))?;
    let version = std::str::from_utf8(&output.stdout)?.trim();
    let major = version
        .strip_prefix('v')
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse::<u64>().ok());
    if !output.status.success() || !major.is_some_and(|v| v >= 22) {
        return Err(format!("node >= 22 required (reported {version:?})").into());
    }
    Ok(())
}

fn setup_with(
    env: &BrainEnv,
    programs: &Programs,
    integrity: &str,
    nova: &Path,
) -> SetupResult<bool> {
    use std::{fs, process::Stdio};
    node_version_ok(programs)?;
    let already = env.launcher().is_file()
        && retry_busy(|| env.command(["--version", "--json"]).output())
            .ok()
            .is_some_and(|o| {
                o.status.success()
                    && serde_json::from_slice::<serde_json::Value>(&o.stdout)
                        .ok()
                        .is_some_and(|v| v["gentleShell"] == "5.3.0")
            });
    let brain = env.root.parent().ok_or("brain root has no parent")?;
    let marker = brain.join("setup.complete");
    let complete = already && fs::read_to_string(&marker).is_ok_and(|v| v == "5.3.0");
    if !already {
        fs::create_dir_all(brain)?;
        if marker.exists() {
            fs::write(&marker, "")?;
        }
        let scripts = if integrity == INSTALLER_INTEGRITY {
            fetch_installer(env, programs)?
        } else {
            fetch_installer_with_integrity(env, programs, integrity)?
        };
        let driver = brain.join("bundled-driver.mjs");
        fs::write(
            &driver,
            include_str!("../../../deploy/brain/bundled-driver.mjs"),
        )?;
        let mut cmd = Command::new(&programs.node);
        env.configure(&mut cmd);
        if let Some(dir) = programs.node.parent().filter(|p| p.is_absolute()) {
            let path = std::env::join_paths([dir, Path::new("/usr/bin"), Path::new("/bin")])?;
            cmd.env("PATH", path);
        }
        cmd.arg(&driver).arg(scripts).stdin(Stdio::null());
        let output =
            retry_busy(|| cmd.output()).map_err(|e| spawn_error("node", "installer driver", e))?;
        let mut last_failure = None;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(line) {
                if value["status"].as_str().is_some_and(|s| s != "done") {
                    last_failure = Some(format!(
                        "{}: {}",
                        value["step"].as_str().unwrap_or("unknown step"),
                        value["error"].as_str().unwrap_or("failed")
                    ));
                }
            }
        }
        if !output.status.success() || last_failure.is_some() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(1000)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(format!("bundled driver failed: {}", last_failure.unwrap_or(tail)).into());
        }
    }
    if !complete {
        let status = retry_busy(|| env.command(["setup"]).stdin(Stdio::null()).status())
            .map_err(|e| spawn_error("gentle-shell", "setup", e))?;
        if !status.success() {
            return Err(format!("gentle-shell setup failed: {status}").into());
        }
        fs::write(&marker, "5.3.0")?;
    }
    configure(env, nova)?;
    let state = brain.parent().ok_or("brain has no state directory")?;
    if let Err(error) = env.reconcile_persona(state) {
        eprintln!("brain persona reconciliation failed after setup: {error}");
    }
    match fs::remove_dir_all(brain.join("tmp")) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(complete)
}

fn configure(env: &BrainEnv, nova: &Path) -> SetupResult<()> {
    write_mcp(env, nova)?;
    let brain = env.root.parent().ok_or("brain root has no parent")?;
    std::fs::write(brain.join("system.md"), "# nova-managed additional guidance\n\nTo act on a computer, open a desktop session (the user must confirm), take a screenshot before acting, close the session when done, and never keep it open idle.\n\nYou are the brain of nova, a home control plane; nova-control is the keyboard, mouse and screen.\nPrefer the nova MCP tools (mcp__nova__*) over shell commands for anything about nodes: node_list includes OS, and inventory gives details. Node IDs may be children such as win-desktop/wsl. Use the engram MCP tools for durable memory. Answer in the user's language and briefly unless asked for detail. Never invent node data; say when a tool fails. Exec and write tools may be disabled.\n\n## Routing and Gentle Shell sessions\nFor general questions, use your own available tools first, without launching or using a client agent. Never launch a new agent for a general question. For questions requiring current web information, use a suitable own web tool if one is available; do not assume one is available. If no suitable web tool is available or it fails, say so honestly. Never use a client session as a fallback for web access.\nOnly use client sessions for an explicit user request targeting that client or session, or to reply to a notification. Do not use session_list or session_read for unrelated general questions. For an explicitly targeted task, use the requested session where possible; open a session only if needed for the user's explicitly targeted client task. When explicitly listing sessions, count the actual returned lists and include idle and waiting sessions; do not treat errors or unsupported responses as empty lists. Do not read or attach to sessions merely because they appear in a list or attention alert. For an explicitly requested waiting session or linked pending question, call session_read with max 1 even if the alert has no question_id or detail. Use the returned questions[] rather than records to present the exact question and all options; if unavailable or the read fails, say so. Never answer without the user's decision. For session_open use an absolute cwd and include full context in the first prompt. It returns as soon as the session exists; its agent starts in the background and the first prompt is sent once it is ready, so follow it with session_read (a nova_error record means a step failed). Never retry session_open after an error or timeout: check session_list first and reuse an existing session. Follow with session_read, paging with the returned seq, and use session_answer only when the user's intent is clear. Never close a session the user did not ask to close.\n\n## Attention (pending items)\nWhen the user explicitly asks to review pending items, session_read is also allowed only for the sessions linked to those items. This exception never authorizes opening an agent or sending a reply.\nNever interrupt or derail the current conversation to report pending items. Mention them only if the user asks, or in one short final line when there are items that need the user: ⚑ N pendientes.\nWhen the user asks to attend them (for example, 'atiende lo pendiente' or 'qué tengo pendiente'):\n1. Briefly note the current topic, then call attention_list.\n2. Handle items most urgent first: needs_you, failed, notice, finished. For each, call session_read on its node and session and show exactly what the agent asks or says, including options for questions and authorizations. Get the user's decision; apply it with session_answer, or session_send for free-form replies, then call attention_resolve. For finished or notice items, summarise them and resolve when the user acknowledges.\n3. Never answer a question or authorization on your own. If session_answer reports the question was answered or replaced, re-read the session.\n4. When done, say so and explicitly return to the previous topic ('Volvemos a …'), continuing it.\n")?;
    Ok(())
}

fn write_mcp(env: &BrainEnv, nova: &Path) -> SetupResult<()> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    use std::{fs, io::Write};
    let runtime = env.root.join(".gentle-shell/runtime");
    let mut engrams = Vec::new();
    for entry in fs::read_dir(&runtime)
        .map_err(|e| format!("engram runtime directory {}: {e}", runtime.display()))?
    {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("engram-") && entry.file_type()?.is_dir()
        {
            engrams.push(entry.path().join("engram"));
        }
    }
    if engrams.len() != 1 || !engrams[0].is_file() {
        return Err("expected exactly one engram runtime directory with an engram binary".into());
    }
    if !nova.is_absolute() || !nova.is_file() {
        return Err("install nova next to nova-core".into());
    }
    let dir = env.root.join(".gentle-shell/agent");
    fs::create_dir_all(&dir)?;
    let path = dir.join("mcp.json");
    let mut config: serde_json::Value = match fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e.into()),
    };
    let object = config.as_object_mut().ok_or("mcp.json must be an object")?;
    let servers = object
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or("mcpServers must be an object")?;
    let state = env
        .root
        .parent()
        .and_then(Path::parent)
        .ok_or("brain root has no state directory")?;
    servers.insert("nova".into(), serde_json::json!({"command": nova, "args": ["--state-dir", state, "mcp", "--allow-sessions", "--allow-desktop", "--caller", "nova"], "exposure": "direct", "description": "nova nodes, sessions and confirmed desktop control (general exec/write disabled)"}));
    servers.insert("engram".into(), serde_json::json!({"command": engrams[0], "args": ["mcp"], "env": {"ENGRAM_DATA_DIR": env.root.join(".engram-brain")}, "exposure": "direct"}));
    let temp = dir.join(format!(".mcp.json.{}.tmp", std::process::id()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&temp)?;
    serde_json::to_writer_pretty(&mut file, &config)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    Ok(())
}

pub fn run(state: &Path, args: &[OsString]) -> Result<i32, Box<dyn std::error::Error>> {
    let state = if state.is_absolute() {
        state.to_path_buf()
    } else {
        std::env::current_dir()?.join(state)
    };
    let env = BrainEnv::new(&state);
    let first = args.first().map(OsString::as_os_str);
    if first == Some(OsStr::new("setup")) {
        let node = match &args[1..] {
            [] => None,
            [flag, path] if flag == "--node" => Some(path.as_os_str()),
            _ => return Err("usage: brain setup [--node <path>]".into()),
        };
        let programs = Programs {
            node: resolve_node(node)?,
            ..Programs::default()
        };
        let nova = std::env::current_exe()?.with_file_name("nova");
        let already = setup_with(&env, &programs, INSTALLER_INTEGRITY, &nova)?;
        if already {
            println!("brain already set up");
        } else {
            println!("brain set up: gentleShell 5.3.0");
        }
        if let Ok(output) = retry_busy(|| env.command(["--version", "--json"]).output()) {
            if output.status.success() {
                print!("{}", String::from_utf8_lossy(&output.stdout));
            }
        }
        return Ok(0);
    }
    if first == Some(OsStr::new("configure")) {
        if args.len() != 1 {
            return Err("usage: brain configure".into());
        }
        let nova = std::env::current_exe()?.with_file_name("nova");
        configure(&env, &nova)?;
        println!("brain configured");
        return Ok(0);
    }
    let status = first == Some(OsStr::new("status"));
    if !env.launcher().is_file() {
        if status {
            println!("not installed");
            return Ok(0);
        }
        eprintln!("brain is not set up; run nova-core brain setup");
        return Ok(1);
    }
    let forwarded: Vec<OsString> = if status {
        vec!["--version".into(), "--json".into()]
    } else if first == Some(OsStr::new("shell")) {
        args[1..].to_vec()
    } else {
        args.to_vec()
    };
    Ok(retry_busy(|| env.command(&forwarded).status())?
        .code()
        .unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_busy_succeeds_after_transient_errors() {
        let mut attempts = 0;
        let result = retry_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from_raw_os_error(26))
            } else {
                Ok(42)
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn retry_busy_stops_at_limit_and_does_not_retry_other_errors() {
        let mut attempts = 0;
        let error = retry_busy::<()>(|| {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(26))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(26));
        assert_eq!(attempts, 5);

        let mut attempts = 0;
        let error = retry_busy::<()>(|| {
            attempts += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(attempts, 1);
    }

    #[cfg(unix)]
    fn write_script(path: &Path, body: &str) {
        use std::{fs, io::Write, os::unix::fs::PermissionsExt};
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
        write!(file, "#!/bin/sh\n{body}\n").unwrap();
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
        file.as_file().sync_all().unwrap();
        file.into_temp_path().persist(path).unwrap();
    }

    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        write_script(&path, body);
        path
    }

    #[cfg(unix)]
    #[test]
    fn fetch_checks_integrity_entries_and_extracts() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use sha2::{Digest, Sha512};
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path());
        let curl = fake(dir.path(), "curl", "[ \"$1 $2 $3 $4 $5\" = '--proto =https --tlsv1.2 -fsSL -o' ] || exit 11\nprintf abc > \"$6\"");
        let tar = fake(dir.path(), "tar", "if [ \"$1\" = -tzf ]; then printf 'package/\\npackage/scripts/bundled-install.mjs\\n'; else [ \"$1\" = -xzf ] && [ \"$3\" = --no-same-owner ] && [ \"$4\" = -C ] || exit 12; mkdir -p \"$5/package/scripts\"; : > \"$5/package/scripts/bundled-install.mjs\"; fi");
        let programs = Programs {
            curl,
            tar: tar.clone(),
            ..Programs::default()
        };
        let actual = format!("sha512-{}", STANDARD.encode(Sha512::digest(b"abc")));
        let err = fetch_installer_with_integrity(&env, &programs, "sha512-wrong")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("sha512-wrong") && err.contains(&actual),
            "{err}"
        );
        assert!(!dir.path().join("brain/tmp/gentle-pi-5.3.0.tgz").exists());
        assert_eq!(
            fs::metadata(&env.root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(dir.path().join("brain/tmp"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        write_script(&tar, "printf 'package/\\nother/evil\\n'");
        let err = fetch_installer_with_integrity(&env, &programs, &actual)
            .unwrap_err()
            .to_string();
        assert!(err.contains("other/evil"), "{err}");
        write_script(&tar, "if [ \"$1\" = -tzf ]; then printf 'package/\\npackage/scripts/bundled-install.mjs\\n'; else [ \"$1\" = -xzf ] && [ \"$3\" = --no-same-owner ] && [ \"$4\" = -C ] || exit 12; mkdir -p \"$5/package/scripts\"; : > \"$5/package/scripts/bundled-install.mjs\"; fi");
        let scripts = fetch_installer_with_integrity(&env, &programs, &actual).unwrap();
        assert_eq!(
            scripts,
            dir.path().join("brain/tmp/extract/package/scripts")
        );
        assert!(scripts.join("bundled-install.mjs").is_file());
        write_script(&tar, "[ \"$1\" != -tzf ] || echo package/");
        let err = fetch_installer_with_integrity(&env, &programs, &actual)
            .unwrap_err()
            .to_string();
        assert!(err.contains("bundled-install.mjs"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn requires_node_22_or_newer() {
        let dir = tempfile::tempdir().unwrap();
        let node = fake(
            dir.path(),
            "node",
            "[ \"$1\" = --version ] || exit 1; echo v20.0.0",
        );
        let programs = Programs {
            node: node.clone(),
            ..Programs::default()
        };
        assert!(node_version_ok(&programs).is_err());
        let node = fake(
            dir.path(),
            "node22",
            "[ \"$1\" = --version ] || exit 1; echo v22.22.1",
        );
        let programs = Programs {
            node,
            ..Programs::default()
        };
        node_version_ok(&programs).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn setup_flow_and_failures() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use sha2::{Digest, Sha512};
        use std::{fs, os::unix::fs::PermissionsExt};
        let d = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(d.path());
        let marker = d.path().join("called");
        let curl = fake(
            d.path(),
            "curl",
            &format!("echo yes >> '{}'; printf abc > \"$6\"", marker.display()),
        );
        let tar = fake(d.path(), "tar", "if [ \"$1\" = -tzf ]; then echo package/scripts/bundled-install.mjs; else mkdir -p \"$5/package/scripts\"; : > \"$5/package/scripts/bundled-install.mjs\"; fi");
        let node = fake(d.path(), "node", "if [ \"$1\" = --version ]; then echo v22.22.1; exit; fi\necho '{\"step\":\"installVersion\",\"status\":\"failed\",\"error\":\"boom\"}'; exit 1");
        let programs = Programs {
            curl,
            tar,
            node: node.clone(),
        };
        let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(b"abc")));
        let nova = fake(d.path(), "nova", "exit 0");
        let err = setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("installVersion") && err.contains("boom"),
            "{err}"
        );
        let agent = env.root.join(".gentle-shell/agent");
        fs::create_dir_all(&agent).unwrap();
        fs::write(
            agent.join("mcp.json"),
            r#"{"mcpServers":{"other":{"command":"keep"}}}"#,
        )
        .unwrap();
        let launcher = env.launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        write_script(&launcher, "[ \"$1\" = setup ] && exit 1\nexit 1");
        write_script(&node, "if [ \"$1\" = --version ]; then echo v22.22.1; else echo '{\"step\":\"ensureLauncher\",\"status\":\"done\"}'; fi");
        let err = setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string();
        assert!(err.contains("setup"), "{err}");
        let setup_calls = d.path().join("setup-calls");
        write_script(&launcher, &format!("if [ \"$1\" = --version ]; then echo '{{\"gentleShell\":\"5.3.0\"}}'; else echo call >> '{}'; exit 1; fi", setup_calls.display()));
        assert!(setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string()
            .contains("setup"));
        assert!(!d.path().join("brain/setup.complete").exists());
        write_script(&launcher, &format!("if [ \"$1\" = --version ]; then echo '{{\"gentleShell\":\"5.3.0\"}}'; else echo call >> '{}'; fi", setup_calls.display()));
        let err = setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string();
        assert!(err.contains("engram"), "{err}");
        assert_eq!(fs::read_to_string(&setup_calls).unwrap().lines().count(), 2);
        assert_eq!(
            fs::read_to_string(d.path().join("brain/setup.complete")).unwrap(),
            "5.3.0"
        );
        let runtime = env.root.join(".gentle-shell/runtime/engram-3.7.2");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(runtime.join("engram"), "").unwrap();
        let before = fs::read_to_string(&marker).unwrap();
        assert!(setup_with(&env, &programs, &integrity, &nova).unwrap());
        assert_eq!(fs::read_to_string(&marker).unwrap(), before);
        let config: serde_json::Value =
            serde_json::from_slice(&fs::read(agent.join("mcp.json")).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["other"]["command"], "keep");
        assert_eq!(
            config["mcpServers"]["nova"]["args"],
            serde_json::json!(["--state-dir", d.path(), "mcp", "--allow-sessions", "--allow-desktop", "--caller", "nova"])
        );
        let prompt = d.path().join("brain/system.md");
        let original = fs::read_to_string(&prompt).unwrap();
        assert!(original.contains("nova-managed"));
        assert!(original.contains("## Attention (pending items)"));
        for rule in ["open a desktop session", "user must confirm", "screenshot before acting", "close the session", "never keep it open idle"] { assert!(original.contains(rule), "missing {rule}"); }
        fs::write(&prompt, "stale").unwrap();
        assert!(setup_with(&env, &programs, &integrity, &nova).unwrap());
        assert_eq!(fs::read_to_string(&prompt).unwrap(), original);
        assert_eq!(
            config["mcpServers"]["nova"]["command"],
            nova.to_str().unwrap()
        );
        assert_eq!(
            config["mcpServers"]["engram"]["command"],
            runtime.join("engram").to_str().unwrap()
        );
        assert_eq!(
            fs::metadata(agent.join("mcp.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(!d.path().join("brain/tmp").exists());
        fs::write(d.path().join("settings.json"), "{\"persona\":\"neutral\"}\n").unwrap();
        let (global, project) = env.persona_paths();
        for path in [&global, &project] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{\"mode\":\"gentleman\"}\n").unwrap();
        }
        write_script(&launcher, "[ \"$1\" = setup ] && exit 0\nexit 1");
        assert!(!setup_with(&env, &programs, &integrity, &nova).unwrap());
        for path in [&global, &project] {
            assert_eq!(fs::read_to_string(path).unwrap(), "{\"mode\":\"neutral\"}\n");
        }
        assert_ne!(fs::read_to_string(&marker).unwrap(), before);
        assert!(!d.path().join("brain/tmp").exists());
    }

    #[test]
    fn verifies_file_hash_and_reports_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"abc").unwrap();
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_file(&file).unwrap().len(), 32);
        assert!(verify_sha256(&file, expected).is_ok());
        let error = verify_sha256(&file, "wrong").unwrap_err().to_string();
        assert!(error.contains("wrong") && error.contains(expected));
        assert!(verify_sha256(&dir.path().join("missing"), expected).is_err());
    }

    #[test]
    fn validates_node_tar_entries() {
        let top = "node-v24.21.0-linux-x64";
        assert!(validate_tar_entries(
            &[
                top,
                "node-v24.21.0-linux-x64/",
                "node-v24.21.0-linux-x64/bin/node"
            ],
            top
        )
        .is_ok());
        for entry in [
            "",
            "/node-v24.21.0-linux-x64/bin",
            "node-v24.21.0-linux-x64/../evil",
            "node-v24.21.0-linux-x64/..",
            "node-v24.21.0-linux-x64\\bin",
            "node-v24.21.0-linux-x64-other/bin",
            "other/bin",
        ] {
            assert!(
                validate_tar_entries(&[entry], top).is_err(),
                "accepted {entry:?}"
            );
        }
    }

    #[test]
    fn publishes_and_restores_directories() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        let dest = dir.path().join("runtime");
        let prev = dir.path().join("runtime.prev");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("version"), "first").unwrap();
        publish_dir_atomically(&staging, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("version")).unwrap(),
            "first"
        );
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("version"), "second").unwrap();
        std::fs::create_dir(&prev).unwrap();
        std::fs::write(prev.join("old"), "old").unwrap();
        publish_dir_atomically(&staging, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("version")).unwrap(),
            "second"
        );
        assert_eq!(
            std::fs::read_to_string(prev.join("version")).unwrap(),
            "first"
        );
        assert!(publish_dir_atomically(&staging, &dest).is_err());
        assert_eq!(
            std::fs::read_to_string(dest.join("version")).unwrap(),
            "second"
        );
    }

    #[test]
    fn pins_node_artifacts_and_packages() {
        assert_eq!(NODE_VERSION, "24.21.0");
        assert_eq!(GENTLE_PI_PACKAGE, "gentle-pi@5.3.0");
        assert_eq!(
            PI_CODING_AGENT_PACKAGE,
            "@earendil-works/pi-coding-agent@1.10.0"
        );
        for (arch, suffix, hash) in [
            (
                "x86_64",
                "x64",
                "fd8e59d5a511510f6a298afb548f18c7d2b1be404d8b4a27d94fbe49f56cb2d6",
            ),
            (
                "aarch64",
                "arm64",
                "6ad1325edbdb5649c379b75a237147a666c95d4f9ae8d340fef2d1575d289ad2",
            ),
        ] {
            let (file, url, sha) = node_artifact(arch).unwrap();
            assert_eq!(file, format!("node-v24.21.0-linux-{suffix}.tar.xz"));
            assert_eq!(url, format!("https://nodejs.org/dist/v24.21.0/{file}"));
            assert_eq!(sha, hash);
        }
        assert!(node_artifact("other").is_none());
    }

    #[test]
    fn commands_use_private_paths_and_exact_arguments() {
        let env = BrainEnv::new(Path::new("/state"));
        for args in [
            vec![],
            vec!["update"],
            vec!["install", "npm:foo"],
            vec!["--version", "--json"],
        ] {
            let command = env.command(&args);
            assert_eq!(
                command.get_program(),
                OsStr::new("/state/brain/root/.gentle-shell/bin/gentle-shell")
            );
            let actual: Vec<_> = command.get_args().collect();
            let expected: Vec<_> = args.into_iter().map(OsStr::new).collect();
            assert_eq!(actual, expected);
            let vars: std::collections::HashMap<_, _> = command.get_envs().collect();
            for (key, value) in [
                ("PATH", "/usr/bin:/bin"),
                ("HOME", "/state/brain/root"),
                ("ENGRAM_STARTUP_POLICY", "disabled"),
                ("ENGRAM_DATA_DIR", "/state/brain/root/.engram-brain"),
            ] {
                assert_eq!(vars.get(OsStr::new(key)), Some(&Some(OsStr::new(value))));
            }
        }
    }
}
