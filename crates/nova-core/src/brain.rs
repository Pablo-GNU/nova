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
    pub(super) const PI_CODING_AGENT_PACKAGE: &str = "@earendil-works/pi-coding-agent@1.6.0";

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

use nova_core::brain::{config::configure, retry_busy, sandbox::{self, Mode, Mounts}, BrainEnv};

use nova_core::brain::operator::command as operator_command;

fn driver_command(env: &BrainEnv, node: &Path, driver: &Path, scripts: &Path) -> SetupResult<Command> {
    let mounts = Mounts { read_only: vec![node.to_path_buf(), driver.to_path_buf(), scripts.parent().ok_or("scripts directory has no parent")?.to_path_buf()], read_write: vec![] };
    let args = [driver.as_os_str().to_os_string(), scripts.as_os_str().to_os_string(), GENTLE_SHELL_VERSION.into()];
    let mut command = sandbox::command(env, Mode::Operator, node, &args, &env.root, &mounts)?;
    if let Some(dir) = node.parent().filter(|p| p.is_absolute()) {
        command.env("PATH", std::env::join_paths([dir, Path::new("/usr/bin"), Path::new("/bin")])?);
    }
    command.stdin(std::process::Stdio::null());
    Ok(command)
}

fn setup_probe(env: &BrainEnv) -> SetupResult<()> {
    use std::{fs, io};
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    struct ProbeDir(PathBuf);
    impl Drop for ProbeDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    let dir = loop {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let name = random.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let path = std::env::temp_dir().join(format!("nova-setup-probe-{name}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)] builder.mode(0o700);
        match builder.create(&path) {
            Ok(()) => break ProbeDir(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let mut probe = env.clone();
    probe.root = dir.0.join("root");
    fs::create_dir(&probe.root)?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(sandbox::check(&probe, &Mounts::default())).map_err(Into::into)
}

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

const GENTLE_SHELL_VERSION: &str = "5.4.0";

fn installer_url() -> String {
    format!("https://registry.npmjs.org/gentle-pi/-/gentle-pi-{GENTLE_SHELL_VERSION}.tgz")
}
#[allow(dead_code)]
const INSTALLER_INTEGRITY: &str = "sha512-Kctkwr9OUsafN1vXAIR7NsukWEukwxrDUMt8NtSZp6CFNtkP46xJ/lOXVHOGWeAeLW1LcdG1t2xKHLU95a8l7w==";

type SetupResult<T> = Result<T, Box<dyn std::error::Error>>;

fn resolve_node(explicit: Option<&OsStr>) -> SetupResult<PathBuf> {
    Ok(nova_core::brain::resolve_node(explicit)?)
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
    env.prepare_root()?;
    fs::create_dir_all(&tmp)?;
    #[cfg(unix)]
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700))?;
    let archive = tmp.join(format!("gentle-pi-{GENTLE_SHELL_VERSION}.tgz"));
    let status = retry_busy(|| {
        Command::new(&programs.curl)
            .args(["--proto", "=https", "--tlsv1.2", "-fsSL", "-o"])
            .arg(&archive)
            .arg(installer_url())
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
    setup_probe(env)?;
    env.prepare_root()?;
    node_version_ok(programs)?;
    let already = env.launcher().is_file()
        && operator_command(env, nova, &["--version".into(), "--json".into()]).ok().and_then(|mut command| retry_busy(|| command.output()).ok())
            .is_some_and(|o| {
                o.status.success()
                    && serde_json::from_slice::<serde_json::Value>(&o.stdout)
                        .ok()
                        .is_some_and(|v| v["gentleShell"] == GENTLE_SHELL_VERSION)
            });
    let brain = env.root.parent().ok_or("brain root has no parent")?;
    let marker = brain.join("setup.complete");
    let complete = already && fs::read_to_string(&marker).is_ok_and(|v| v == GENTLE_SHELL_VERSION);
    if !complete {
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
        let mut cmd = driver_command(env, &programs.node, &driver, &scripts)?;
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
        let mut command = operator_command(env, nova, &["setup".into()])?;
        let status = retry_busy(|| command.stdin(Stdio::null()).status())
            .map_err(|e| spawn_error("gentle-shell", "setup", e))?;
        if !status.success() {
            return Err(format!("gentle-shell setup failed: {status}").into());
        }
        fs::write(&marker, GENTLE_SHELL_VERSION)?;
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

pub fn run(state: &Path, args: &[OsString]) -> Result<i32, Box<dyn std::error::Error>> {
    let state = if state.is_absolute() {
        state.to_path_buf()
    } else {
        std::env::current_dir()?.join(state)
    };
    run_with_env(BrainEnv::new(&state), args)
}

fn run_with_env(env: BrainEnv, args: &[OsString]) -> Result<i32, Box<dyn std::error::Error>> {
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
            println!("brain set up: gentleShell {GENTLE_SHELL_VERSION}");
        }
        if let Ok(output) = operator_command(&env, &nova, &["--version".into(), "--json".into()]).and_then(|mut command| retry_busy(|| command.output()).map_err(sandbox::SandboxError::Io)) {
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
    let _job_lock = if forwarded.first().is_some_and(|arg| arg == "update" || arg == "upgrade") {
        let path = env.root.parent().ok_or("brain root has no parent")?.join("update.lock");
        Some(nova_core::brain::operator::lock(&path)?)
    } else {
        None
    };
    let nova = std::env::current_exe()?.with_file_name("nova");
    let mut command = match operator_command(&env, &nova, &forwarded) {
        Ok(command) => command,
        Err(error) => { eprintln!("{error}"); return Ok(1); }
    };
    Ok(retry_busy(|| command.status())?.code().unwrap_or(1))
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
    fn test_env(dir: &Path) -> BrainEnv {
        let bwrap = fake(dir, "fake-bwrap", "for arg do case \"$arg\" in *.nova-probe.*) exit 0 ;; esac; done\nwhile [ $# -gt 0 ]; do case \"$1\" in --chdir) cd \"$2\" || exit 1; shift 2 ;; --) shift; exec \"$@\" ;; *) shift ;; esac; done\nexit 1");
        BrainEnv::new(dir).with_bwrap(bwrap)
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
        assert!(!dir.path().join(format!("brain/tmp/gentle-pi-{GENTLE_SHELL_VERSION}.tgz")).exists());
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
    fn setup_probe_uses_private_layout_without_touching_state() {
        let dir = tempfile::tempdir().unwrap();
        let bwrap = fake(dir.path(), "bwrap", "[ \"$HOME\" != /tmp ] || exit 9\n[ -d \"$HOME/../skills\" ] || exit 10\nexit 0");
        let state = dir.path().join("state");
        let env = BrainEnv::new(&state).with_bwrap(bwrap);
        setup_probe(&env).unwrap();
        assert!(!state.exists());
    }

    #[cfg(unix)]
    #[test]
    fn missing_bwrap_prevents_setup_writes_and_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let env = BrainEnv::new(&state).with_bwrap(dir.path().join("missing-bwrap"));
        let marker = dir.path().join("downloaded");
        let programs = Programs { curl: fake(dir.path(), "curl", &format!("touch '{}'; exit 1", marker.display())), node: fake(dir.path(), "node", "echo v22.0.0"), ..Programs::default() };
        let error = setup_with(&env, &programs, INSTALLER_INTEGRITY, &dir.path().join("nova")).unwrap_err().to_string();
        assert!(error.contains("bubblewrap"), "{error}");
        assert!(!marker.exists());
        assert!(!state.exists());
        let failing = fake(dir.path(), "failed-bwrap", "echo namespace-failed >&2; exit 1");
        let env = env.with_bwrap(failing);
        let error = setup_with(&env, &programs, INSTALLER_INTEGRITY, &dir.path().join("nova")).unwrap_err().to_string();
        assert_eq!(error, "bubblewrap failed: namespace-failed");
        assert!(!marker.exists());
        assert!(!state.exists());
    }

    #[cfg(unix)]
    #[test]
    fn setup_refuses_symlink_root_without_touching_target() {
        use std::{fs, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        fs::create_dir(dir.path().join("brain")).unwrap();
        let outside = dir.path().join("outside"); fs::create_dir(&outside).unwrap();
        symlink(&outside, &env.root).unwrap();
        let programs = Programs { node: fake(dir.path(), "node", "echo v22.0.0"), ..Programs::default() };
        assert!(setup_with(&env, &programs, INSTALLER_INTEGRITY, &dir.path().join("nova")).is_err());
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn status_missing_bwrap_returns_one_and_diagnostic() {
        const CHILD: &str = "NOVA_TEST_STATUS_BWRAP_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let dir = tempfile::tempdir().unwrap();
            let env = BrainEnv::new(dir.path()).with_bwrap(dir.path().join("missing"));
            std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
            write_script(&env.launcher(), "exit 7");
            assert_eq!(run_with_env(env, &["status".into()]).unwrap(), 1);
            return;
        }
        let output = Command::new(std::env::current_exe().unwrap()).args(["--exact", "brain::tests::status_missing_bwrap_returns_one_and_diagnostic", "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stderr, b"bubblewrap is not installed at /usr/bin/bwrap\n");
    }

    #[cfg(unix)]
    #[test]
    fn cli_update_and_shell_update_refuse_the_shared_lock() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        write_script(&env.launcher(), "exit 0");
        let lock_path = env.root.parent().unwrap().join("update.lock");
        let _lock = nova_core::brain::operator::lock(&lock_path).unwrap();
        for args in [vec!["update"], vec!["upgrade"], vec!["shell", "update", "--extensions"]] {
            let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            let error = run_with_env(env.clone(), &args).unwrap_err();
            assert_eq!(error.to_string(), nova_core::brain::operator::BUSY_MESSAGE);
        }
    }

    #[cfg(unix)]
    #[test]
    fn operator_launcher_preserves_arguments_environment_and_exit() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        std::fs::create_dir_all(env.launcher().parent().unwrap()).unwrap();
        write_script(&env.launcher(), "printf '%s\\n' \"$@\" \"PATH=$PATH\" \"HOME=$HOME\" \"POLICY=$ENGRAM_STARTUP_POLICY\" \"DATA=$ENGRAM_DATA_DIR\" \"LEAK=${NOVA_TEST_SECRET-unset}\"\nexit 7");
        let args = ["install".into(), "npm:foo".into(), "--force".into()];
        let output = operator_command(&env, &dir.path().join("nova"), &args).unwrap().output().unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert!(output.stderr.is_empty());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("install\nnpm:foo\n--force\nPATH=/usr/bin:/bin\nHOME={}\nPOLICY=disabled\nDATA={}/.engram-brain\nLEAK=unset\n", env.root.display(), env.root.display()));
    }

    #[cfg(unix)]
    #[test]
    fn operator_and_driver_mount_only_expected_paths() {
        use std::{ffi::OsStr, fs};
        let dir = tempfile::tempdir().unwrap();
        let recorder = fake(dir.path(), "recorder", "printf '%s\\n' \"$@\" > \"$HOME/bwrap-args\"\nexit 0");
        let env = BrainEnv::new(dir.path()).with_bwrap(recorder);
        env.prepare_root().unwrap();
        let nova = dir.path().join("nova"); fs::write(&nova, "").unwrap();
        let node = dir.path().join("node"); fs::write(&node, "").unwrap();
        let brain = env.root.parent().unwrap();
        let prompt = brain.join("system.md"); fs::write(&prompt, "").unwrap();
        let ipc = brain.join("ipc"); fs::create_dir(&ipc).unwrap();
        let driver = brain.join("driver.mjs"); fs::write(&driver, "").unwrap();
        let package = brain.join("tmp/package"); let scripts = package.join("scripts"); fs::create_dir_all(&scripts).unwrap();
        for (mut command, expected) in [(operator_command(&env, &nova, &[]).unwrap(), vec![nova, prompt, ipc]), (driver_command(&env, &node, &driver, &scripts).unwrap(), vec![node, driver, package])] {
            let args: Vec<_> = command.get_args().collect();
            assert!(!args.contains(&OsStr::new("--new-session")));
            let binds: Vec<_> = args.windows(3).filter(|a| a[0] == "--bind").collect();
            assert_eq!(binds.len(), 1);
            assert_eq!(binds[0], [OsStr::new("--bind"), env.root.canonicalize().unwrap().as_os_str(), env.root.as_os_str()]);
            for path in expected { assert!(args.windows(3).any(|a| a == [OsStr::new("--ro-bind"), path.canonicalize().unwrap().as_os_str(), path.as_os_str()])); }
            let system_binds = ["/bin", "/lib", "/lib64", "/sbin"].iter().filter(|p| fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink())).count();
            assert_eq!(args.iter().filter(|arg| **arg == "--ro-bind").count(), 4 + system_binds);
            let expected: Vec<_> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert!(command.status().unwrap().success());
            let recorded = fs::read_to_string(env.root.join("bwrap-args")).unwrap();
            assert_eq!(recorded.lines().collect::<Vec<_>>(), expected.iter().map(String::as_str).collect::<Vec<_>>());
        }
    }

    #[cfg(unix)]
    #[test]
    fn old_installation_is_reinstalled_by_setup() {
        use std::fs;
        let d = tempfile::tempdir().unwrap();
        let env = test_env(d.path());
        let launcher = env.launcher();
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        write_script(&launcher, "echo '{\"gentleShell\":\"5.3.0\"}'");
        let marker = d.path().join("brain/setup.complete");
        fs::write(&marker, "5.3.0").unwrap();
        let calls = d.path().join("curl-called");
        let programs = Programs {
            curl: fake(d.path(), "curl", &format!("echo called > '{}'; exit 1", calls.display())),
            node: fake(d.path(), "node", "echo v22.22.1"),
            ..Programs::default()
        };
        assert!(setup_with(&env, &programs, INSTALLER_INTEGRITY, Path::new("/nova")).is_err());
        assert!(calls.exists(), "old version must trigger installer download");
        assert_eq!(fs::read_to_string(&marker).unwrap(), "");

        write_script(&launcher, &format!("echo '{{\"gentleShell\":\"{GENTLE_SHELL_VERSION}\"}}'"));
        fs::write(&marker, "5.3.0").unwrap();
        fs::write(&calls, "not called").unwrap();
        assert!(setup_with(&env, &programs, INSTALLER_INTEGRITY, Path::new("/nova")).is_err());
        assert_eq!(fs::read_to_string(&calls).unwrap(), "called\n");
        assert_eq!(fs::read_to_string(marker).unwrap(), "");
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
        let env = test_env(d.path());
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
        write_script(&launcher, &format!("if [ \"$1\" = --version ]; then echo '{{\"gentleShell\":\"{GENTLE_SHELL_VERSION}\"}}'; else echo call >> '{}'; exit 1; fi", setup_calls.display()));
        assert!(setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string()
            .contains("setup"));
        assert!(!d.path().join("brain/setup.complete").exists());
        write_script(&launcher, &format!("if [ \"$1\" = --version ]; then echo '{{\"gentleShell\":\"{GENTLE_SHELL_VERSION}\"}}'; else echo call >> '{}'; fi", setup_calls.display()));
        let err = setup_with(&env, &programs, &integrity, &nova)
            .unwrap_err()
            .to_string();
        assert!(err.contains("engram"), "{err}");
        assert_eq!(fs::read_to_string(&setup_calls).unwrap().lines().count(), 2);
        assert_eq!(
            fs::read_to_string(d.path().join("brain/setup.complete")).unwrap(),
            GENTLE_SHELL_VERSION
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
            serde_json::json!(["--state-dir", d.path().join("brain/ipc"), "mcp", "--allow-sessions", "--allow-desktop", "--allow-schedule", "--caller", "nova"])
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
        assert_eq!(installer_url(), "https://registry.npmjs.org/gentle-pi/-/gentle-pi-5.4.0.tgz");
        assert_eq!(
            PI_CODING_AGENT_PACKAGE,
            "@earendil-works/pi-coding-agent@1.6.0"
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

    #[cfg(unix)]
    #[test]
    fn commands_use_private_paths_and_exact_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path());
        std::fs::create_dir_all(&env.root).unwrap();
        for args in [
            vec![],
            vec!["update"],
            vec!["install", "npm:foo"],
            vec!["--version", "--json"],
        ] {
            let expected: Vec<OsString> = args.into_iter().map(Into::into).collect();
            let command = operator_command(&env, &dir.path().join("nova"), &expected).unwrap();
            let actual: Vec<_> = command.get_args().skip_while(|arg| *arg != "--").skip(1).collect();
            assert_eq!(actual[0], env.launcher().as_os_str());
            assert_eq!(&actual[1..], expected.iter().map(OsString::as_os_str).collect::<Vec<_>>());
            let vars: std::collections::HashMap<_, _> = command.get_envs().collect();
            assert_eq!(vars.get(OsStr::new("HOME")), Some(&Some(env.root.as_os_str())));
            assert_eq!(vars.get(OsStr::new("PATH")), Some(&Some(OsStr::new("/usr/bin:/bin"))));
            assert_eq!(vars.get(OsStr::new("ENGRAM_STARTUP_POLICY")), Some(&Some(OsStr::new("disabled"))));
            assert_eq!(vars.get(OsStr::new("ENGRAM_DATA_DIR")), Some(&Some(env.root.join(".engram-brain").as_os_str())));
        }
    }
}
