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

struct BrainEnv {
    root: PathBuf,
}

impl BrainEnv {
    fn new(state: &Path) -> Self {
        Self {
            root: state.join("brain/root"),
        }
    }

    fn launcher(&self) -> PathBuf {
        self.root.join(".gentle-shell/bin/gentle-shell")
    }

    fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(self.launcher());
        command.args(args).env_clear();
        for name in ["TERM", "LANG", "LC_ALL", "COLORTERM"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("ENGRAM_STARTUP_POLICY", "disabled")
            .env("ENGRAM_DATA_DIR", self.root.join(".engram-brain"));
        command
    }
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

const INSTALLER_URL: &str = "https://registry.npmjs.org/gentle-pi/-/gentle-pi-5.3.0.tgz";
#[allow(dead_code)]
const INSTALLER_INTEGRITY: &str = "sha512-tdxM6HCgRGUKhnmCSjKkEOIv2ukeDiWRezmjysTIZeveV+Bl+PyXIICYjj5JC4bhNcjJ1XSkVIzpwB34hsgLow==";

type SetupResult<T> = Result<T, Box<dyn std::error::Error>>;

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
    let status = Command::new(&programs.curl)
        .args(["--proto", "=https", "--tlsv1.2", "-fsSL", "-o"])
        .arg(&archive)
        .arg(INSTALLER_URL)
        .status()?;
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
    let listing = Command::new(&programs.tar)
        .arg("-tzf")
        .arg(&archive)
        .output()?;
    if !listing.status.success() {
        return Err(format!("tar listing failed: {}", listing.status).into());
    }
    let text = std::str::from_utf8(&listing.stdout)?;
    install::validate_tar_entries(&text.lines().collect::<Vec<_>>(), "package")?;
    let extract = tmp.join("extract");
    fs::create_dir_all(&extract)?;
    let status = Command::new(&programs.tar)
        .arg("-xzf")
        .arg(&archive)
        .args(["--no-same-owner", "-C"])
        .arg(&extract)
        .status()?;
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
    let output = Command::new(&programs.node).arg("--version").output()?;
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

pub fn run(state: &Path, args: &[OsString]) -> Result<i32, Box<dyn std::error::Error>> {
    let env = BrainEnv::new(state);
    let first = args.first().map(OsString::as_os_str);
    if first == Some(OsStr::new("setup")) {
        eprintln!("not implemented yet");
        return Ok(2);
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
    Ok(env.command(forwarded).status()?.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::{fs, os::unix::fs::PermissionsExt};
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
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
        fs::write(&tar, "#!/bin/sh\nprintf 'package/\\nother/evil\\n'\n").unwrap();
        let err = fetch_installer_with_integrity(&env, &programs, &actual)
            .unwrap_err()
            .to_string();
        assert!(err.contains("other/evil"), "{err}");
        fs::write(&tar, "#!/bin/sh\nif [ \"$1\" = -tzf ]; then printf 'package/\\npackage/scripts/bundled-install.mjs\\n'; else [ \"$1\" = -xzf ] && [ \"$3\" = --no-same-owner ] && [ \"$4\" = -C ] || exit 12; mkdir -p \"$5/package/scripts\"; : > \"$5/package/scripts/bundled-install.mjs\"; fi\n").unwrap();
        let scripts = fetch_installer_with_integrity(&env, &programs, &actual).unwrap();
        assert_eq!(
            scripts,
            dir.path().join("brain/tmp/extract/package/scripts")
        );
        assert!(scripts.join("bundled-install.mjs").is_file());
        let empty = tempfile::tempdir().unwrap();
        fs::write(&tar, "#!/bin/sh\n[ \"$1\" != -tzf ] || echo package/\n").unwrap();
        let err = fetch_installer_with_integrity(&BrainEnv::new(empty.path()), &programs, &actual)
            .unwrap_err()
            .to_string();
        assert!(err.contains("bundled-install.mjs"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn requires_node_22_or_newer() {
        use std::fs;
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
        fs::write(
            node,
            "#!/bin/sh\n[ \"$1\" = --version ] || exit 1; echo v22.22.1\n",
        )
        .unwrap();
        node_version_ok(&programs).unwrap();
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
