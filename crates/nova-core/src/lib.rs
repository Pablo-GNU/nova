//! nova-core: storage (phase 1, design §7 and §5).
#![deny(unsafe_code)]

pub(crate) mod brain_fs;
#[cfg(unix)]
pub mod backup_cli;

pub mod brain {
    pub mod client;
    pub mod config;
    pub mod operator;
    pub mod supervisor;
    pub mod sandbox;

    use std::{
        path::{Path, PathBuf},
        process::Command,
    };

    pub fn resolve_node(explicit: Option<&std::ffi::OsStr>) -> std::io::Result<PathBuf> {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let path = if let Some(path) = explicit {
            PathBuf::from(path)
        } else {
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .map(|dir| dir.join("node"))
                .find(|path| std::fs::metadata(path).is_ok_and(|m| {
                    #[cfg(unix)]
                    { m.is_file() && m.permissions().mode() & 0o111 != 0 }
                    #[cfg(not(unix))]
                    { m.is_file() }
                }))
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound,
                    "node >= 22 not found; install it or pass --node <path>"))?
        };
        if path.is_absolute() { Ok(path) } else { Ok(std::env::current_dir()?.join(path)) }
    }

    static TEST_BWRAP: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

    #[doc(hidden)]
    pub fn use_test_bwrap(path: PathBuf) {
        if let Err(path) = TEST_BWRAP.set(path) {
            assert_eq!(TEST_BWRAP.get(), Some(&path), "test bubblewrap already registered");
        }
    }

    #[derive(Clone)]
    pub struct BrainEnv {
        pub root: PathBuf,
        bwrap: PathBuf,
    }
    impl BrainEnv {
        pub fn new(state: &Path) -> Self {
            Self {
                root: std::path::absolute(state).unwrap_or_else(|_| state.to_path_buf()).join("brain/root"),
                bwrap: TEST_BWRAP.get().cloned().unwrap_or_else(|| PathBuf::from("/usr/bin/bwrap")),
            }
        }
        #[doc(hidden)]
        pub fn with_bwrap(mut self, path: PathBuf) -> Self {
            self.bwrap = path;
            self
        }
        pub fn launcher(&self) -> PathBuf {
            self.root.join(".gentle-shell/bin/gentle-shell")
        }
        pub(crate) fn persona_relative_paths() -> [&'static Path; 2] {
            [Path::new(".gentle-shell/config/gentle-ai/persona.json"), Path::new("work/.pi/gentle-ai/persona.json")]
        }
        pub fn persona_paths(&self) -> (PathBuf, PathBuf) {
            let [global, project] = Self::persona_relative_paths();
            (self.root.join(global), self.root.join(project))
        }
        pub fn reconcile_persona(&self, state: &Path) -> std::io::Result<()> {
            crate::services::settings::reconcile(state, self)
        }
        #[doc(hidden)]
        pub fn prepare_root(&self) -> std::io::Result<()> {
            let state = self.root.parent().and_then(Path::parent).ok_or_else(|| std::io::Error::other("brain root has no state directory"))?;
            std::fs::create_dir_all(state)?;
            let root = crate::brain_fs::BrainRoot::open(&state.canonicalize()?)?;
            root.private_dir(Path::new("brain/root"))?;
            Ok(())
        }
        pub fn configure(&self, command: &mut Command) {
            command.env_clear();
            for name in ["TERM", "LANG", "LC_ALL", "COLORTERM"] {
                if let Some(value) = std::env::var_os(name) {
                    command.env(name, value);
                }
            }
            command
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &self.root)
                .env("TZ", crate::services::time_zone::current().name())
                .env("ENGRAM_STARTUP_POLICY", "disabled")
                .env("ENGRAM_DATA_DIR", self.root.join(".engram-brain"));
        }
    }

    pub fn retry_busy<T>(mut spawn: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
        for attempt in 0..5 {
            match spawn() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 4 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20 << attempt))
                }
                result => return result,
            }
        }
        unreachable!()
    }
}
pub mod cert_expiry;
pub mod daemon;
pub mod pairing;
pub mod renewal;
pub mod runtime;
mod services;
pub use services::secret_store;
pub use services::attention_voice;
pub use services::brain_jobs;
pub use services::restart;
pub use services::provider_login;
pub mod storage;
