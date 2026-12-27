use std::{ffi::OsString, fs::{File, OpenOptions}, io, path::Path, process::Command};

use super::{sandbox::{self, Mode, Mounts}, BrainEnv};

pub const BUSY_MESSAGE: &str = "Ya hay una actualización del cerebro en marcha.";

pub fn command(env: &BrainEnv, nova: &Path, args: &[OsString]) -> Result<Command, sandbox::SandboxError> {
    let mut mounts = Mounts::default();
    if nova.is_file() { mounts.read_only.push(nova.to_path_buf()); }
    let brain = env.root.parent().expect("brain root has parent");
    let prompt = brain.join("system.md");
    if prompt.is_file() { mounts.read_only.push(prompt); }
    let ipc = brain.join("ipc");
    if ipc.is_dir() { mounts.read_only.push(ipc); }
    let work = env.root.join("work");
    let cwd = if work.is_dir() { work.as_path() } else { env.root.as_path() };
    sandbox::command(env, Mode::Operator, &env.launcher(), args, cwd, &mounts)
}

pub fn lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options.open(path)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, BUSY_MESSAGE),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}
