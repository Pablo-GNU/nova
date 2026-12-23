//! nova-core: storage (phase 1, design §7 and §5).
#![forbid(unsafe_code)]

pub mod brain {
    pub mod client;
    pub mod config;
    pub mod supervisor;

    use std::{
        ffi::OsStr,
        path::{Path, PathBuf},
        process::Command,
    };

    pub struct BrainEnv {
        pub root: PathBuf,
    }
    impl BrainEnv {
        pub fn new(state: &Path) -> Self {
            Self {
                root: state.join("brain/root"),
            }
        }
        pub fn launcher(&self) -> PathBuf {
            self.root.join(".gentle-shell/bin/gentle-shell")
        }
        pub fn persona_paths(&self) -> (PathBuf, PathBuf) {
            (self.root.join(".gentle-shell/config/gentle-ai/persona.json"), self.root.join("work/.pi/gentle-ai/persona.json"))
        }
        pub fn reconcile_persona(&self, state: &Path) -> std::io::Result<()> {
            crate::services::settings::reconcile(state, self)
        }
        pub fn command<I, S>(&self, args: I) -> Command
        where
            I: IntoIterator<Item = S>,
            S: AsRef<OsStr>,
        {
            let mut command = Command::new(self.launcher());
            command.args(args);
            self.configure(&mut command);
            command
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
pub use services::attention_voice;
pub mod storage;
