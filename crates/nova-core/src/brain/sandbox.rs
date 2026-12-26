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

pub enum Mode { Daemon, Operator }
#[derive(Default)]
pub struct Mounts { pub read_only: Vec<PathBuf>, pub read_write: Vec<PathBuf> }
#[derive(Debug)]
pub enum SandboxError { Missing, Unsafe(&'static str), Io(std::io::Error) }
impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::Missing => write!(f, "bubblewrap is not installed at /usr/bin/bwrap"), Self::Unsafe(reason) => write!(f, "unsafe sandbox path: {reason}"), Self::Io(error) => error.fmt(f) }
    }
}
impl std::error::Error for SandboxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> { match self { Self::Io(error) => Some(error), _ => None } }
}
impl From<std::io::Error> for SandboxError { fn from(error: std::io::Error) -> Self { Self::Io(error) } }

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
    let mut cmd = Command::new(&env.bwrap);
    cmd.args(["--unshare-all", "--share-net", "--die-with-parent"]);
    if matches!(mode, Mode::Daemon) { cmd.arg("--new-session"); }
    cmd.args(crate::services::mcp_sandbox::system_mounts());
    cmd.arg("--bind").arg(root).arg(&env.root);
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
    let command = command(env, Mode::Daemon, Path::new("/bin/sh"), &["-c".into(), "exit 0".into()], &env.root, mounts)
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
        for path in [&ipc, &prompt, &nova] {
            let canonical = path.canonicalize().unwrap();
            assert!(args.windows(3).any(|a| a == ["--ro-bind", canonical.to_str().unwrap(), path.to_str().unwrap()]));
        }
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

    #[test]
    fn command_order_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let env = BrainEnv::new(dir.path()).with_bwrap(PathBuf::from("/bin/sh"));
        std::fs::create_dir_all(&env.root).unwrap();
        for (mode, session) in [(Mode::Daemon, true), (Mode::Operator, false)] {
            let command = command(&env, mode, Path::new("/bin/sh"), &[OsString::from("arg")], &env.root, &Mounts::default()).unwrap();
            let args: Vec<_> = command.get_args().collect();
            let mut expected: Vec<OsString> = ["--unshare-all", "--share-net", "--die-with-parent"].into_iter().map(Into::into).collect();
            if session { expected.push("--new-session".into()); }
            expected.extend(crate::services::mcp_sandbox::system_mounts().into_iter().map(Into::into));
            expected.extend([OsString::from("--bind"), env.root.canonicalize().unwrap().into_os_string(), env.root.clone().into_os_string(), "--chdir".into(), env.root.clone().into_os_string(), "--".into(), "/bin/sh".into(), "arg".into()]);
            assert_eq!(args, expected.iter().map(OsString::as_os_str).collect::<Vec<_>>());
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
        assert!(args.windows(3).any(|a| a == [std::ffi::OsStr::new("--bind"), source.as_os_str(), env.root.as_os_str()]));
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
