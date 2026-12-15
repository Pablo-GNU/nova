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
            root: state.join("brain"),
        }
    }

    fn launcher(&self) -> PathBuf {
        self.root.join("npm/bin/gentle-shell")
    }

    fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(self.launcher());
        command.args([OsStr::new("--home"), self.root.join("home").as_os_str()]);
        command.args(args).env_clear();
        for name in ["TERM", "LANG", "LC_ALL", "COLORTERM"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let path = std::env::join_paths([
            self.root.join("runtime/current/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])
        .expect("brain path must not contain a PATH separator");
        command
            .env("PATH", path)
            .env("HOME", self.root.join("home-npm"))
            .env("npm_config_cache", self.root.join("npm-cache"))
            .env("npm_config_userconfig", self.root.join("npmrc"));
        command
    }
}

pub fn run(state: &Path, args: &[OsString]) -> Result<i32, Box<dyn std::error::Error>> {
    let env = BrainEnv::new(state);
    std::env::join_paths([env.root.join("runtime/current/bin")])?;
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
                OsStr::new("/state/brain/npm/bin/gentle-shell")
            );
            let actual: Vec<_> = command.get_args().collect();
            let expected: Vec<_> = ["--home", "/state/brain/home"]
                .into_iter()
                .chain(args)
                .map(OsStr::new)
                .collect();
            assert_eq!(actual, expected);
            let vars: std::collections::HashMap<_, _> = command.get_envs().collect();
            for (key, value) in [
                ("PATH", "/state/brain/runtime/current/bin:/usr/bin:/bin"),
                ("HOME", "/state/brain/home-npm"),
                ("npm_config_cache", "/state/brain/npm-cache"),
                ("npm_config_userconfig", "/state/brain/npmrc"),
            ] {
                assert_eq!(vars.get(OsStr::new(key)), Some(&Some(OsStr::new(value))));
            }
        }
    }
}
