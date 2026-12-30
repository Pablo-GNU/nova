use std::{ffi::OsString, path::{Path, PathBuf}, process::Command};
use super::BrainEnv;

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp { dev: u64, ino: u64 }

#[cfg(unix)]
pub(crate) fn resolver_stamp(path: &Path) -> Option<FileStamp> {
    use std::{io::Read, os::unix::fs::MetadataExt};
    if !std::fs::metadata(path).ok()?.is_file() { return None; }
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || file.read(&mut [0u8; 1]).ok()? == 0 { return None; }
    Some(FileStamp { dev: metadata.dev(), ino: metadata.ino() })
}

#[cfg(unix)]
pub(crate) struct ResolverWatch { pub(crate) mounted: Option<FileStamp> }
#[cfg(unix)]
impl ResolverWatch {
    pub(crate) fn changed(&mut self, now: Option<FileStamp>) -> bool {
        let Some(now) = now else { return false; };
        if self.mounted == Some(now) { return false; }
        self.mounted = Some(now);
        true
    }
}

pub enum Mode { Daemon, Prepare, Operator }
#[derive(Default)]
pub struct Mounts { pub read_only: Vec<PathBuf>, pub read_write: Vec<PathBuf> }
#[derive(Debug)]
pub enum SandboxError { Missing, Unsafe(&'static str), Prepare(&'static str, std::io::Error), Io(std::io::Error) }
impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Missing => write!(f, "bubblewrap is not installed at /usr/bin/bwrap"), Self::Unsafe(reason) => write!(f, "unsafe sandbox path: {reason}"), Self::Prepare(path, error) => write!(f, "cannot prepare {path}: {error}"), Self::Io(error) => error.fmt(f) }
    }
}
impl std::error::Error for SandboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { match self { Self::Io(error) | Self::Prepare(_, error) => Some(error), _ => None } }
}
impl From<std::io::Error> for SandboxError { fn from(error: std::io::Error) -> Self { Self::Io(error) } }

pub(crate) const MCP_PLACEHOLDER: &[u8] = b"{}";

const WRITABLE: &[&str] = &["work", "sessions", ".engram-brain", ".cache", ".config", ".local", ".gentle-shell/tmp", ".gentle-shell/tower", ".gentle-shell/config", ".gentle-shell/gentle-ai", ".gentle-shell/agent"];
const DIRS: &[&str] = &["npm", "agents", "chains", "skills", "prompts", "extensions", "themes"];
const FILES: &[&str] = &["settings.json", "trust.json", "mcp.json", "SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md", "CLAUDE.md"];

fn prepare_error(path: &'static str, error: std::io::Error) -> SandboxError {
    use std::io::ErrorKind;
    if matches!(error.kind(), ErrorKind::InvalidInput | ErrorKind::InvalidData | ErrorKind::NotADirectory | ErrorKind::IsADirectory)
        || matches!(error.raw_os_error(), Some(40)) // ELOOP on Linux
    { SandboxError::Unsafe(path) } else { SandboxError::Prepare(path, error) }
}

pub(crate) fn prepare_daemon(env: &BrainEnv) -> Result<(), SandboxError> {
    use crate::brain_fs::BrainRoot;
    if !std::fs::symlink_metadata(&env.root)?.file_type().is_dir() { return Err(SandboxError::Unsafe("root is not a real directory")); }
    let canonical = env.root.canonicalize()?;
    if !env.root.is_absolute() || overlaps_system(&env.root) || overlaps_system(&canonical) { return Err(SandboxError::Unsafe("root overlaps system paths")); }
    let root = BrainRoot::open(&env.root)?;
    for &path in WRITABLE { root.private_dir(Path::new(path)).map_err(|e| prepare_error(path, e))?; }
    let agent = root.private_dir(Path::new(".gentle-shell/agent")).map_err(|e| prepare_error(".gentle-shell/agent", e))?;
    for &path in DIRS { agent.private_dir(Path::new(path)).map_err(|e| prepare_error(path, e))?; }
    for &path in FILES {
        match agent.open_file(Path::new(path)) {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => agent.write_atomic(Path::new(path), if path == "mcp.json" { MCP_PLACEHOLDER } else if ["settings.json", "trust.json"].contains(&path) { b"{}" } else { b"" }, 0o600).map_err(|e| prepare_error(path, e))?,
            Err(e) => return Err(prepare_error(path, e)),
        }
    }
    let brain = BrainRoot::open(env.root.parent().ok_or(SandboxError::Unsafe("brain"))?)?;
    brain.private_dir(Path::new("skills")).map_err(|e| prepare_error("skills", e))?;
    let sealed = brain.private_dir(Path::new("sealed")).map_err(|e| prepare_error("sealed", e))?;
    let empty = sealed.private_dir(Path::new("empty")).map_err(|e| prepare_error("sealed/empty", e))?;
    if !empty.list(Path::new("")).map_err(|e| prepare_error("sealed/empty", e))?.is_empty() { return Err(SandboxError::Unsafe("sealed/empty")); }
    match sealed.open_file(Path::new("blank")) {
        Ok(file) => {
            if file.metadata().map_err(|e| prepare_error("sealed/blank", e))?.len() != 0 { return Err(SandboxError::Unsafe("sealed/blank")); }
            #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; file.set_permissions(std::fs::Permissions::from_mode(0o400)).map_err(|e| prepare_error("sealed/blank", e))?; }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => sealed.write_atomic(Path::new("blank"), b"", 0o400).map_err(|e| prepare_error("sealed/blank", e))?,
        Err(e) => return Err(prepare_error("sealed/blank", e)),
    }
    Ok(())
}

fn overlaps_system(path: &Path) -> bool {
    ["/usr", "/bin", "/lib", "/lib64", "/sbin", "/etc", "/proc", "/dev"].iter().any(|system| path.starts_with(system) || Path::new(system).starts_with(path))
}

pub fn command(env: &BrainEnv, mode: Mode, program: &Path, args: &[OsString], cwd: &Path, mounts: &Mounts) -> Result<Command, SandboxError> {
    if !env.bwrap.is_file() { return Err(SandboxError::Missing); }
    if !std::fs::symlink_metadata(&env.root)?.file_type().is_dir() { return Err(SandboxError::Unsafe("root is not a real directory")); }
    let root = env.root.canonicalize()?;
    if !env.root.is_absolute() || overlaps_system(&env.root) || overlaps_system(&root) { return Err(SandboxError::Unsafe("root overlaps system paths")); }
    let canonical_cwd = cwd.canonicalize()?;
    if !cwd.starts_with(&env.root) || !canonical_cwd.starts_with(&root) { return Err(SandboxError::Unsafe("cwd outside root")); }
    let mut extra = Vec::new();
    for (paths, writable) in [(&mounts.read_only, false), (&mounts.read_write, true)] {
        for path in paths {
            if !path.is_absolute() { return Err(SandboxError::Unsafe("relative mount")); }
            let usr_file = !writable && path.starts_with("/usr") && path.is_file();
            if overlaps_system(path) && !usr_file { return Err(SandboxError::Unsafe("mount overlaps system paths")); }
            let canonical = path.canonicalize()?;
            if usr_file && canonical.starts_with("/usr") && canonical.is_file() { continue; }
            if overlaps_system(&canonical) { return Err(SandboxError::Unsafe("mount overlaps system paths")); }
            if env.root.starts_with(path) || root.starts_with(&canonical) { return Err(SandboxError::Unsafe("mount contains root")); }
            if path.starts_with(&env.root) || canonical.starts_with(&root) { return Err(SandboxError::Unsafe("mount inside root")); }
            extra.push((path, canonical, writable));
        }
    }
    if matches!(mode, Mode::Daemon | Mode::Prepare) { prepare_daemon(env)?; }
    let mut cmd = Command::new(&env.bwrap);
    cmd.args(["--unshare-all", "--share-net", "--die-with-parent"]);
    if matches!(mode, Mode::Daemon | Mode::Prepare) { cmd.arg("--new-session"); }
    cmd.args(crate::services::mcp_sandbox::system_mounts());
    if matches!(mode, Mode::Daemon) {
        cmd.arg("--ro-bind").arg(&root).arg(&env.root);
        for path in WRITABLE { cmd.arg("--bind").arg(root.join(path)).arg(env.root.join(path)); }
        let agent = ".gentle-shell/agent";
        for path in ["settings.json", "npm", "agents", "chains", "trust.json", "mcp.json"] {
            cmd.arg("--ro-bind").arg(root.join(agent).join(path)).arg(env.root.join(agent).join(path));
        }
    } else { cmd.arg("--bind").arg(&root).arg(&env.root); }
    if matches!(mode, Mode::Daemon | Mode::Prepare) {
        let agent = ".gentle-shell/agent";
        let sealed = root.parent().ok_or(SandboxError::Unsafe("brain"))?.join("sealed");
        for path in ["skills", "prompts", "extensions", "themes"] { cmd.arg("--ro-bind").arg(sealed.join("empty")).arg(env.root.join(agent).join(path)); }
        for path in ["SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md", "CLAUDE.md"] { cmd.arg("--ro-bind").arg(sealed.join("blank")).arg(env.root.join(agent).join(path)); }
    }
    for (path, canonical, writable) in extra { cmd.arg(if writable { "--bind" } else { "--ro-bind" }).arg(canonical).arg(path); }
    cmd.arg("--chdir").arg(cwd).arg("--").arg(program).args(args);
    env.configure(&mut cmd);
    Ok(cmd)
}

/// Optional files mounted by both the daemon probe and launcher.
pub fn daemon_mounts(env: &BrainEnv, nova: &Path) -> Mounts {
    let mut mounts = Mounts::default();
    if nova.is_file() { mounts.read_only.push(nova.to_path_buf()); }
    if let Some(brain) = env.root.parent() {
        let skills = brain.join("skills");
        if skills.is_dir() { mounts.read_only.push(skills); }
        let ipc = brain.join("ipc");
        if ipc.is_dir() { mounts.read_only.push(ipc); }
        let prompt = brain.join("system.md");
        if prompt.is_file() { mounts.read_only.push(prompt); }
    }
    mounts
}

/// Probe bubblewrap without launching the brain.
pub async fn check(env: &BrainEnv, mounts: &Mounts) -> Result<(), String> {
    fn one_line(text: &str) -> String {
        text.split('\n').next().unwrap_or("").chars().filter(|c| !c.is_control()).take(200).collect()
    }
    let command = command(env, Mode::Daemon, Path::new("/bin/sh"), &["-c".into(), "f=$(mktemp work/.nova-probe.XXXXXX) && rm -f \"$f\" && ! mkdir .gentle-shell/agent/skills/x".into()], &env.root, mounts)
        .map_err(|error| one_line(&error.to_string()))?;
    let mut command = tokio::process::Command::from(command);
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    // Spawn on the runtime worker so --die-with-parent tracks this thread.
    let child = command.spawn().map_err(|error| one_line(&format!("bubblewrap failed: {error}")))?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output()).await
        .map_err(|_| "bubblewrap timed out".to_string())?
        .map_err(|error| one_line(&format!("bubblewrap failed: {error}")))?;
    if output.status.success() { Ok(()) } else {
        Err(one_line(&format!("bubblewrap failed: {}", String::from_utf8_lossy(&output.stderr))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, path::Path};

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_sanitizes_errors_and_uses_first_line() {
        use std::io::Write;
        fn write_script(path: &Path, script: &str) {
            // A child owns the write descriptor, so concurrent forks cannot retain it at exec time.
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
                .arg(path)
                .stdin(std::process::Stdio::piped())
                .spawn().unwrap();
            child.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
            assert!(child.wait().unwrap().success());
        }
        let dir = tempfile::tempdir().unwrap();
        let bwrap = dir.path().join("bwrap");
        write_script(&bwrap, "#!/bin/sh\nprintf 'bwrap: bad\\001message\\nignored\\n' >&2\nexit 1\n");
        let env = BrainEnv::new(dir.path()).with_bwrap(bwrap.clone());
        std::fs::create_dir_all(&env.root).unwrap();
        assert_eq!(check(&env, &Mounts::default()).await.unwrap_err(), "bubblewrap failed: bwrap: badmessage");
        write_script(&bwrap, &format!("#!/bin/sh\nprintf '%s' '{}' >&2\nexit 1\n", "x".repeat(300)));
        let error = check(&env, &Mounts::default()).await.unwrap_err();
        assert_eq!(error.chars().count(), 200);
        assert!(error.starts_with("bubblewrap failed: "));
        assert_eq!(check(&env.with_bwrap(dir.path().join("missing")), &Mounts::default()).await.unwrap_err(), "bubblewrap is not installed at /usr/bin/bwrap");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_includes_daemon_mounts() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let bwrap = dir.path().join("bwrap");
        fs::write(&bwrap, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$HOME/probe-args\"\nexit 0\n").unwrap();
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap(bwrap);
        fs::create_dir_all(&env.root).unwrap();
        let ipc = dir.path().join("brain/ipc"); fs::create_dir_all(&ipc).unwrap();
        let prompt = dir.path().join("brain/system.md"); fs::write(&prompt, "prompt").unwrap();
        let nova = dir.path().join("nova"); fs::write(&nova, "").unwrap();
        check(&env, &daemon_mounts(&env, &nova)).await.unwrap();
        let args = fs::read_to_string(env.root.join("probe-args")).unwrap();
        let args: Vec<_> = args.lines().collect();
        assert!(args.contains(&"f=$(mktemp work/.nova-probe.XXXXXX) && rm -f \"$f\" && ! mkdir .gentle-shell/agent/skills/x"));
        for path in [&ipc, &prompt, &nova] {
            let canonical = path.canonicalize().unwrap();
            assert!(args.windows(3).any(|a| a == ["--ro-bind", canonical.to_str().unwrap(), path.to_str().unwrap()]));
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_survives_old_planted_directory() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("work/.nova-sandbox-probe")).unwrap();
        let skills = temp.path().join(".gentle-shell/agent/skills");
        fs::create_dir_all(&skills).unwrap();
        // Root bypasses permissions, so use an existing entry only in that case.
        if rustix::process::geteuid().is_root() { fs::create_dir(skills.join("x")).unwrap(); }
        fs::set_permissions(&skills, fs::Permissions::from_mode(0o500)).unwrap();
        let result = Command::new("/bin/sh").args(["-c", "f=$(mktemp work/.nova-probe.XXXXXX) && rm -f \"$f\" && ! mkdir .gentle-shell/agent/skills/x"]).current_dir(temp.path()).output().unwrap();
        fs::set_permissions(&skills, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.status.success());
        assert!(temp.path().join("work/.nova-sandbox-probe").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn preparation_reports_permission_cause() {
        use std::{fs, os::unix::fs::PermissionsExt};
        if rustix::process::geteuid().is_root() { return; }
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path());
        fs::create_dir_all(&env.root).unwrap();
        fs::set_permissions(&env.root, fs::Permissions::from_mode(0o500)).unwrap();
        let error = prepare_daemon(&env).unwrap_err();
        fs::set_permissions(&env.root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(error.to_string().starts_with("cannot prepare work: "), "{error}");
        assert!(error.to_string().contains("Permission denied"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn resolver_replacements_are_detected_once() {
        use std::{fs, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolver");
        let replacement = dir.path().join("replacement");
        assert_eq!(resolver_stamp(&path), None);
        fs::write(&path, "").unwrap();
        assert_eq!(resolver_stamp(&path), None);
        fs::write(&path, "first").unwrap();
        let first = resolver_stamp(&path).unwrap();
        let mut watch = ResolverWatch { mounted: Some(first) };
        fs::write(&path, "changed in place").unwrap();
        assert!(!watch.changed(resolver_stamp(&path)));
        fs::write(&replacement, "replacement").unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert!(watch.changed(resolver_stamp(&path)));
        assert!(!watch.changed(resolver_stamp(&path)));
        assert!(!watch.changed(None));
        let target = dir.path().join("target"); fs::write(&target, "target").unwrap();
        let link = dir.path().join("link"); symlink(&path, &link).unwrap();
        let mut link_watch = ResolverWatch { mounted: resolver_stamp(&link) };
        let other_link = dir.path().join("other-link"); symlink(&target, &other_link).unwrap();
        fs::rename(other_link, &link).unwrap();
        assert!(link_watch.changed(resolver_stamp(&link)));
        assert!(!link_watch.changed(resolver_stamp(&link)));
        let mut missing = ResolverWatch { mounted: None };
        assert!(!missing.changed(None));
        assert!(missing.changed(resolver_stamp(&path)));
        assert!(!missing.changed(resolver_stamp(&path)));
        assert_eq!(resolver_stamp(dir.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn daemon_seals_layout_and_refuses_planted_paths() {
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap("/bin/sh".into());
        fs::create_dir_all(env.root.join(".gentle-shell/agent")).unwrap();
        fs::write(env.root.join(".gentle-shell/agent/settings.json"), "existing").unwrap();
        let cmd = command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        let root = env.root.canonicalize().unwrap();
        let mut expected: Vec<OsString> = ["--unshare-all", "--share-net", "--die-with-parent", "--new-session"].into_iter().map(Into::into).collect();
        expected.extend(crate::services::mcp_sandbox::system_mounts().into_iter().map(Into::into));
        expected.extend(["--ro-bind".into(), root.clone().into_os_string(), env.root.clone().into_os_string()]);
        for path in WRITABLE { expected.extend(["--bind".into(), root.join(path).into_os_string(), env.root.join(path).into_os_string()]); }
        for path in ["settings.json", "npm", "agents", "chains", "trust.json", "mcp.json"] { expected.extend(["--ro-bind".into(), root.join(".gentle-shell/agent").join(path).into_os_string(), env.root.join(".gentle-shell/agent").join(path).into_os_string()]); }
        for (paths, source) in [(&["skills", "prompts", "extensions", "themes"][..], "empty"), (&["SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md", "CLAUDE.md"][..], "blank")] {
            for path in paths { expected.extend(["--ro-bind".into(), root.parent().unwrap().join("sealed").join(source).into_os_string(), env.root.join(".gentle-shell/agent").join(path).into_os_string()]); }
        }
        expected.extend(["--chdir".into(), env.root.clone().into_os_string(), "--".into(), "/bin/sh".into()]);
        assert_eq!(args, expected.iter().map(OsString::as_os_str).collect::<Vec<_>>());
        assert_eq!(fs::read_to_string(env.root.join(".gentle-shell/agent/settings.json")).unwrap(), "existing");
        assert_eq!(fs::metadata(env.root.join("work")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(dir.path().join("brain/sealed/blank")).unwrap().permissions().mode() & 0o777, 0o400);
        fs::write(dir.path().join("brain/sealed/empty/planted"), "x").unwrap();
        assert!(matches!(command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()), Err(SandboxError::Unsafe(_))));
        let other = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(other.path()).with_bwrap("/bin/sh".into());
        fs::create_dir_all(&env.root).unwrap();
        symlink(other.path(), env.root.join("work")).unwrap();
        assert!(matches!(command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()), Err(SandboxError::Unsafe(_))));
    }

    #[cfg(unix)]
    #[test]
    fn prepare_has_exact_mounts() {
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path()).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        prepare_daemon(&env).unwrap();
        let skills = temp.path().join("brain/skills");
        let mounts = Mounts { read_only: vec![skills.clone()], read_write: vec![] };
        let cmd = command(&env, Mode::Prepare, Path::new("/bin/sh"), &[], &env.root, &mounts).unwrap();
        let root = env.root.canonicalize().unwrap();
        let mut expected: Vec<OsString> = ["--unshare-all", "--share-net", "--die-with-parent", "--new-session"].into_iter().map(Into::into).collect();
        expected.extend(crate::services::mcp_sandbox::system_mounts().into_iter().map(Into::into));
        expected.extend(["--bind".into(), root.clone().into_os_string(), env.root.clone().into_os_string()]);
        for (paths, source) in [(&["skills", "prompts", "extensions", "themes"][..], "empty"), (&["SYSTEM.md", "APPEND_SYSTEM.md", "AGENTS.md", "CLAUDE.md"][..], "blank")] {
            for path in paths { expected.extend(["--ro-bind".into(), root.parent().unwrap().join("sealed").join(source).into_os_string(), env.root.join(".gentle-shell/agent").join(path).into_os_string()]); }
        }
        expected.extend(["--ro-bind".into(), skills.canonicalize().unwrap().into_os_string(), skills.into_os_string(), "--chdir".into(), env.root.clone().into_os_string(), "--".into(), "/bin/sh".into()]);
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), expected.iter().map(OsString::as_os_str).collect::<Vec<_>>());
    }

    #[cfg(unix)]
    #[test]
    fn operator_mounts_optional_skills_without_creating_them() {
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path()).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        let skills = temp.path().join("brain/skills");
        let mounts = daemon_mounts(&env, Path::new("/nonexistent"));
        assert!(!mounts.read_only.contains(&skills));
        assert!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts).is_ok());
        assert!(!skills.exists());
        std::fs::create_dir(&skills).unwrap();
        let mounts = daemon_mounts(&env, Path::new("/nonexistent"));
        let cmd = command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args.windows(3).any(|a| a == [std::ffi::OsStr::new("--ro-bind"), skills.canonicalize().unwrap().as_os_str(), skills.as_os_str()]));
    }

    #[cfg(unix)]
    #[test]
    fn daemon_rejects_all_symlinks_and_wrong_types() {
        use std::{fs, os::unix::fs::{symlink, PermissionsExt}};
        let mut cases: Vec<(PathBuf, bool)> = WRITABLE.iter().map(|p| (PathBuf::from("brain/root").join(p), true)).collect();
        cases.extend(DIRS.iter().map(|p| (PathBuf::from("brain/root/.gentle-shell/agent").join(p), true)));
        cases.extend(FILES.iter().map(|p| (PathBuf::from("brain/root/.gentle-shell/agent").join(p), false)));
        cases.extend([(PathBuf::from("brain/sealed"), true), (PathBuf::from("brain/sealed/empty"), true), (PathBuf::from("brain/sealed/blank"), false), (PathBuf::from("brain/skills"), true)]);
        for (path, directory) in cases {
            for link in [true, false] {
                let temp = tempfile::tempdir().unwrap();
                let env = BrainEnv::new(temp.path()).with_bwrap("/bin/sh".into());
                fs::create_dir_all(&env.root).unwrap();
                let planted = temp.path().join(&path);
                fs::create_dir_all(planted.parent().unwrap()).unwrap();
                let target = temp.path().join("target");
                fs::write(&target, b"canary").unwrap();
                fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
                if link { symlink(&target, &planted).unwrap(); }
                else if directory { fs::write(&planted, b"wrong").unwrap(); }
                else { fs::create_dir(&planted).unwrap(); }
                let result = command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default());
                assert!(matches!(result, Err(SandboxError::Unsafe(_))), "{} link={link}: {:?}", path.display(), result.err());
                assert_eq!(fs::read(&target).unwrap(), b"canary");
                assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o644);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn daemon_creates_private_layout_and_rejects_nonempty_blank() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(temp.path()).with_bwrap("/bin/sh".into());
        fs::create_dir_all(&env.root).unwrap();
        command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()).unwrap();
        for path in WRITABLE { assert_eq!(fs::metadata(env.root.join(path)).unwrap().permissions().mode() & 0o777, 0o700, "{path}"); }
        let agent = env.root.join(".gentle-shell/agent");
        for path in DIRS { assert_eq!(fs::metadata(agent.join(path)).unwrap().permissions().mode() & 0o777, 0o700, "{path}"); }
        for path in FILES {
            assert_eq!(fs::metadata(agent.join(path)).unwrap().permissions().mode() & 0o777, 0o600, "{path}");
            assert_eq!(fs::read(agent.join(path)).unwrap(), if ["settings.json", "trust.json", "mcp.json"].contains(path) { &b"{}"[..] } else { &b""[..] }, "{path}");
        }
        for path in ["brain/sealed", "brain/sealed/empty", "brain/skills"] { assert_eq!(fs::metadata(temp.path().join(path)).unwrap().permissions().mode() & 0o777, 0o700, "{path}"); }
        assert_eq!(fs::read_dir(temp.path().join("brain/sealed/empty")).unwrap().count(), 0);
        let blank = temp.path().join("brain/sealed/blank");
        assert_eq!(fs::metadata(&blank).unwrap().permissions().mode() & 0o777, 0o400);
        assert_eq!(fs::read(&blank).unwrap(), b"");
        fs::set_permissions(&blank, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&blank, b"not blank").unwrap();
        assert!(matches!(command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()), Err(SandboxError::Unsafe("sealed/blank"))));
        assert_eq!(fs::read(blank).unwrap(), b"not blank");
    }

    #[test]
    fn command_order_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap(PathBuf::from("/bin/sh"));
        std::fs::create_dir_all(&env.root).unwrap();
        let operator = command(&env, Mode::Operator, Path::new("/bin/sh"), &[OsString::from("arg")], &env.root, &Mounts::default()).unwrap();
        let args: Vec<_> = operator.get_args().collect();
        let mut expected: Vec<OsString> = ["--unshare-all", "--share-net", "--die-with-parent"].into_iter().map(Into::into).collect();
        expected.extend(crate::services::mcp_sandbox::system_mounts().into_iter().map(Into::into));
        expected.extend([OsString::from("--bind"), env.root.canonicalize().unwrap().into_os_string(), env.root.clone().into_os_string(), "--chdir".into(), env.root.clone().into_os_string(), "--".into(), "/bin/sh".into(), "arg".into()]);
        assert_eq!(args, expected.iter().map(OsString::as_os_str).collect::<Vec<_>>());
        let daemon = command(&env, Mode::Daemon, Path::new("/bin/sh"), &[OsString::from("arg")], &env.root, &Mounts::default()).unwrap();
        for command in [&operator, &daemon] {
            assert!(!command.get_envs().any(|(key, _)| key == "PARENT_CANARY"));
            assert!(command.get_envs().any(|(key, value)| key == "HOME" && value == Some(env.root.as_os_str())));
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_state_uses_canonical_source_and_original_destination() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("real");
        std::fs::create_dir(&state).unwrap();
        let alias = dir.path().join("alias");
        symlink(&state, &alias).unwrap();
        let env = BrainEnv::new(&alias).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        let cmd = command(&env, Mode::Daemon, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        let source = env.root.canonicalize().unwrap();
        assert!(args.windows(3).any(|a| a == [std::ffi::OsStr::new("--ro-bind"), source.as_os_str(), env.root.as_os_str()]));
    }

    #[test]
    fn relative_state_is_made_absolute() {
        let env = BrainEnv::new(Path::new("relative-state"));
        assert_eq!(env.root, std::path::absolute("relative-state").unwrap().join("brain/root"));
    }

    #[test]
    fn reject_invalid_roots_and_mounts() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = BrainEnv::new(dir.path()).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        let check = |env: &BrainEnv, cwd: &Path, mounts: &Mounts| command(env, Mode::Operator, Path::new("/bin/sh"), &[], cwd, mounts);
        let relative = Mounts { read_only: vec!["relative".into()], read_write: vec![] };
        assert!(matches!(check(&env, &env.root, &relative), Err(SandboxError::Unsafe(_))));
        let missing = Mounts { read_only: vec![dir.path().join("missing")], read_write: vec![] };
        assert!(matches!(check(&env, &env.root, &missing), Err(SandboxError::Io(_))));
        let inner = env.root.join("inner");
        std::fs::create_dir(&inner).unwrap();
        let inside = Mounts { read_only: vec![inner], read_write: vec![] };
        assert!(matches!(check(&env, &env.root, &inside), Err(SandboxError::Unsafe(_))));
        env.root = "/usr".into();
        assert!(matches!(check(&env, &env.root, &Mounts::default()), Err(SandboxError::Unsafe(_))));
        env.root = ".".into();
        assert!(matches!(check(&env, &env.root, &Mounts::default()), Err(SandboxError::Unsafe(_))));
        assert_eq!(SandboxError::Missing.to_string(), "bubblewrap is not installed at /usr/bin/bwrap");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_non_utf8_extras() {
        use std::os::unix::{ffi::OsStringExt, fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap("/bin/sh".into());
        std::fs::create_dir_all(&env.root).unwrap();
        let inner = env.root.join("inner");
        std::fs::create_dir(&inner).unwrap();
        let alias = dir.path().join("alias");
        symlink(&inner, &alias).unwrap();
        let mounts = Mounts { read_only: vec![alias], read_write: vec![] };
        assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts), Err(SandboxError::Unsafe(_))));
        let escape = env.root.join("escape");
        symlink(dir.path(), &escape).unwrap();
        assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &escape, &Mounts::default()), Err(SandboxError::Unsafe(_))));
        let file = dir.path().join(OsString::from_vec(b"mount-\xff".to_vec()));
        std::fs::write(&file, b"test").unwrap();
        let arg = OsString::from_vec(b"arg-\xff".to_vec());
        let mounts = Mounts { read_only: vec![], read_write: vec![file.clone()] };
        let cmd = command(&env, Mode::Operator, Path::new("/bin/sh"), std::slice::from_ref(&arg), &env.root, &mounts).unwrap();
        let args: Vec<_> = cmd.get_args().collect();
        let canonical = file.canonicalize().unwrap();
        assert!(args.windows(3).any(|a| a == [std::ffi::OsStr::new("--bind"), canonical.as_os_str(), file.as_os_str()]));
        assert_eq!(args.last(), Some(&arg.as_os_str()));
    }

    #[test]
    fn missing_and_unsafe_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = BrainEnv::new(dir.path()).with_bwrap(dir.path().join("missing"));
        assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &Mounts::default()), Err(SandboxError::Missing)));
        env = env.with_bwrap(PathBuf::from("/bin/sh"));
        std::fs::create_dir_all(&env.root).unwrap();
        assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], dir.path(), &Mounts::default()), Err(SandboxError::Unsafe(_))));
        for path in ["/", "/usr", "/etc", "/proc", "/dev", "/bin", "/lib", "/lib64", "/sbin"] {
            let mounts = Mounts { read_only: vec![path.into()], read_write: vec![] };
            assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts), Err(SandboxError::Unsafe(_))), "{path}");
        }
        let mounts = Mounts { read_only: vec![dir.path().to_path_buf()], read_write: vec![] };
        assert!(matches!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts), Err(SandboxError::Unsafe(_))));
        let mounts = Mounts { read_only: vec!["/usr/bin/env".into()], read_write: vec![] };
        assert!(command(&env, Mode::Operator, Path::new("/bin/sh"), &[], &env.root, &mounts).is_ok());
    }
}
