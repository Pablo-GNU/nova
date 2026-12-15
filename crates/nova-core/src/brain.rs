use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
};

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
