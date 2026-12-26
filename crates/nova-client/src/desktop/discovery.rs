//! Sources for discovering a Linux graphical session.
use std::path::PathBuf;

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct DisplayEnv {
    pub(super) display: Option<String>,
    pub(super) xauthority: Option<PathBuf>,
    pub(super) wayland_display: Option<String>,
    pub(super) runtime_dir: Option<PathBuf>,
    pub(super) session_type: Option<String>,
    pub(super) allow_tcp: bool,
    pub(super) own_display: bool,
}

pub(super) trait Sources {
    fn own(&self) -> DisplayEnv;
    fn manager(&self) -> Option<DisplayEnv>;
    fn uid(&self) -> u32;
    fn processes(&self) -> Vec<(u32, DisplayEnv)>;
    fn sockets(&self) -> Vec<DisplayEnv> { Vec::new() }
}

type OwnerLookup = dyn Fn(&std::path::Path) -> Option<u32>;

pub(super) struct SystemSources {
    own: DisplayEnv,
    proc_root: PathBuf,
    systemctl: PathBuf,
    uid: u32,
    owner: Box<OwnerLookup>,
}

impl DisplayEnv {
    fn set(&mut self, key: &str, value: &str) {
        if value.is_empty() {
            return;
        }
        match key {
            "DISPLAY" => self.display = Some(value.into()),
            "XAUTHORITY" => self.xauthority = Some(value.into()),
            "WAYLAND_DISPLAY" => self.wayland_display = Some(value.into()),
            "XDG_RUNTIME_DIR" => self.runtime_dir = Some(value.into()),
            "XDG_SESSION_TYPE" => self.session_type = Some(value.into()),
            _ => {}
        }
    }
}

impl SystemSources {
    pub(super) fn new() -> Self {
        use std::os::unix::fs::MetadataExt;
        let mut own = DisplayEnv::default();
        for key in ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "XDG_SESSION_TYPE"] {
            if let Ok(value) = std::env::var(key) {
                own.set(key, &value);
            }
        }
        Self {
            own,
            proc_root: "/proc".into(),
            systemctl: "systemctl".into(),
            uid: rustix::process::geteuid().as_raw(),
            owner: Box::new(|path| std::fs::metadata(path).ok().map(|m| m.uid())),
        }
    }
}

impl Sources for SystemSources {
    fn own(&self) -> DisplayEnv { self.own.clone() }

    fn manager(&self) -> Option<DisplayEnv> {
        use std::{process::{Command, Stdio}, time::Duration};
        let mut command = Command::new(&self.systemctl);
        command.args(["--user", "show-environment"]).stdin(Stdio::null());
        let output = super::linux::run_bytes(&mut command, Duration::from_secs(1), 256 * 1024)?;
        let mut env = DisplayEnv::default();
        for line in std::str::from_utf8(&output).ok()?.lines() {
            if let Some((key, raw)) = line.split_once('=') {
                if let Some(value) = super::linux::unquote_systemd_value(raw) {
                    env.set(key, &value);
                }
            }
        }
        Some(env)
    }

    fn uid(&self) -> u32 { self.uid }

    fn processes(&self) -> Vec<(u32, DisplayEnv)> {
        use std::io::Read;
        let mut result = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.proc_root) else { return result };
        let mut owned: Vec<_> = entries.flatten().filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            let path = entry.path();
            ((self.owner)(&path) == Some(self.uid)).then_some((pid, path))
        }).collect();
        owned.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        for (_, path) in owned.into_iter().take(512) {
            let uid = self.uid;
            let Ok(file) = std::fs::File::open(path.join("environ")) else { continue };
            let mut data = Vec::new();
            if file.take(256 * 1024).read_to_end(&mut data).is_err() {
                continue;
            }
            let mut env = DisplayEnv::default();
            for item in data.split_inclusive(|byte| *byte == 0) {
                let Some(item) = item.strip_suffix(&[0]) else { continue };
                let Ok(item) = std::str::from_utf8(item) else { continue };
                if let Some((key, value)) = item.split_once('=') {
                    env.set(key, value);
                }
            }
            drop(data);
            if env.display.is_some() || env.wayland_display.is_some() {
                result.push((uid, env));
            }
        }
        result
    }

    fn sockets(&self) -> Vec<DisplayEnv> {
        let authority = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".Xauthority"));
        let runtime = self.own.runtime_dir.clone()
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", self.uid)));
        let mut sockets = wayland_sockets(&runtime, self.uid, &*self.owner);
        sockets.extend(x11_sockets(std::path::Path::new("/tmp/.X11-unix"), self.uid, &*self.owner, authority));
        sockets
    }
}

fn wayland_sockets(dir: &std::path::Path, uid: u32, owner: &OwnerLookup) -> Vec<DisplayEnv> {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<_> = entries.flatten().filter_map(|entry| {
        if !entry.file_type().ok()?.is_socket() || owner(&entry.path()) != Some(uid) { return None; }
        let name = entry.file_name().into_string().ok()?;
        let number = name.strip_prefix("wayland-")?;
        (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(name)
    }).collect();
    names.sort();
    names.into_iter().take(16).map(|name| DisplayEnv {
        wayland_display: Some(name), runtime_dir: Some(dir.to_path_buf()), ..Default::default()
    }).collect()
}

fn x11_sockets(
    dir: &std::path::Path, uid: u32, owner: &OwnerLookup, authority: Option<PathBuf>,
) -> Vec<DisplayEnv> {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut sockets: Vec<_> = entries.flatten().filter_map(|entry| {
        if !entry.file_type().ok()?.is_socket() || owner(&entry.path()) != Some(uid) {
            return None;
        }
        let name = entry.file_name().into_string().ok()?;
        let number = name.strip_prefix('X')?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
        let modified = entry.metadata().ok()?.modified().ok()?;
        Some((modified, format!(":{number}")))
    }).collect();
    sockets.sort_unstable_by(|a, b| b.cmp(a));
    sockets.into_iter().take(16).map(|(_, display)| DisplayEnv {
        display: Some(display), xauthority: authority.clone(), ..Default::default()
    }).collect()
}

impl DisplayEnv {
    pub(super) fn apply(&self, command: &mut std::process::Command) {
        let values = [
            ("DISPLAY", self.display.as_ref().map(std::ffi::OsStr::new)),
            ("XAUTHORITY", self.xauthority.as_ref().map(|value| value.as_os_str())),
            ("WAYLAND_DISPLAY", self.wayland_display.as_ref().map(std::ffi::OsStr::new)),
            ("XDG_RUNTIME_DIR", self.runtime_dir.as_ref().map(|value| value.as_os_str())),
            ("XDG_SESSION_TYPE", self.session_type.as_ref().map(std::ffi::OsStr::new)),
        ];
        for (key, value) in values {
            match value {
                Some(value) => { command.env(key, value); }
                None => { command.env_remove(key); }
            }
        }
    }
}

pub(super) fn launch_command(env: &DisplayEnv, program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    env.apply(&mut command);
    command
}

fn local_session(display: &str) -> Option<(u16, u16)> {
    let number = display.strip_prefix(':').or_else(|| display.strip_prefix("unix:"))?;
    let (number, screen) = number.split_once('.').unwrap_or((number, "0"));
    Some((number.parse().ok()?, screen.parse().ok()?))
}

pub(super) fn candidates(sources: &dyn Sources) -> Vec<DisplayEnv> {
    let mut result = Vec::new();
    let mut add = |env: DisplayEnv| {
        if (env.display.is_some() || env.wayland_display.is_some()) && !result.contains(&env) {
            result.push(env);
        }
    };
    let mut own = sources.own();
    let manager = sources.manager();
    if own.display.is_some() && own.wayland_display.is_none() {
        if let Some(manager) = manager.as_ref().filter(|manager| {
            manager.wayland_display.is_some()
                && !matches!((&own.runtime_dir, &manager.runtime_dir), (Some(own), Some(manager)) if own != manager)
                && own.display.as_deref().and_then(local_session).is_some_and(|session| {
                    manager.display.as_deref().and_then(local_session) == Some(session)
                })
        }) {
            own.wayland_display = manager.wayland_display.clone();
            if own.runtime_dir.is_none() { own.runtime_dir = manager.runtime_dir.clone(); }
            if own.session_type.is_none() { own.session_type = manager.session_type.clone(); }
        }
    }
    own.own_display = own.display.is_some();
    own.allow_tcp = own.display.as_deref().and_then(|display| {
        x11rb::reexports::x11rb_protocol::parse_display::parse_display(Some(display)).ok()
    }).is_some_and(|parsed| !parsed.host.is_empty() && parsed.host != "unix");
    add(own);
    // Forwarded displays belong to another computer. Bare :N must not fall back to TCP.
    let mut add_local = |mut env: DisplayEnv| {
        env.allow_tcp = false;
        env.own_display = false;
        if env.display.as_deref().is_some_and(|display| {
            let number = display.strip_prefix(':').or_else(|| display.strip_prefix("unix:"));
            !number.is_some_and(|number| {
                let (display, screen) = number.split_once('.').unwrap_or((number, "0"));
                !display.is_empty() && !screen.is_empty()
                    && display.bytes().all(|b| b.is_ascii_digit())
                    && screen.bytes().all(|b| b.is_ascii_digit())
            })
        }) {
            env.display = None;
            env.xauthority = None;
        }
        add(env);
    };
    if let Some(env) = manager {
        add_local(env);
    }
    for (_, env) in sources.processes().into_iter().filter(|(uid, _)| *uid == sources.uid()).take(512) {
        add_local(env);
    }
    for mut env in sources.sockets() {
        env.allow_tcp = false;
        env.own_display = false;
        if !result.contains(&env) { result.push(env); }
    }
    result
}

pub(super) fn endpoint_key(env: &DisplayEnv) -> Option<(String, u16)> {
    let (host, number) = env.display.as_deref()?.rsplit_once(':')?;
    let number = number.split('.').next()?.parse().ok()?;
    let tcp = env.allow_tcp && !host.is_empty() && host != "unix" && !host.starts_with("unix/");
    let host = if tcp { host.rsplit('/').next()?.to_ascii_lowercase() } else { String::new() };
    Some((host, number))
}
pub(super) enum OpenError { TimedOut, Other }
pub(super) fn open<T>(
    candidates: impl IntoIterator<Item = DisplayEnv>,
    connect: &mut dyn FnMut(&DisplayEnv) -> Result<T, OpenError>,
    now: &dyn Fn() -> std::time::Instant,
) -> Option<(DisplayEnv, T)> {
    let until = now() + std::time::Duration::from_secs(6);
    let mut stalled = Vec::new();
    for env in candidates {
        if now() >= until { break; }
        let endpoint = endpoint_key(&env);
        if endpoint.as_ref().is_some_and(|key| stalled.contains(key)) { continue; }
        match connect(&env) {
            Ok(backend) => return Some((env, backend)),
            Err(OpenError::TimedOut) => { if let Some(endpoint) = endpoint { stalled.push(endpoint); } }
            Err(OpenError::Other) => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        own: DisplayEnv,
        manager: Option<DisplayEnv>,
        processes: Vec<(u32, DisplayEnv)>,
    }
    impl Sources for Fake {
        fn own(&self) -> DisplayEnv { self.own.clone() }
        fn manager(&self) -> Option<DisplayEnv> { self.manager.clone() }
        fn uid(&self) -> u32 { 42 }
        fn processes(&self) -> Vec<(u32, DisplayEnv)> { self.processes.clone() }
    }
    fn display(name: &str) -> DisplayEnv {
        DisplayEnv { display: Some(name.into()), ..Default::default() }
    }

    #[test]
    fn socket_fallback_orders_owned_sockets_and_limits_candidates() {
        use std::os::unix::net::UnixListener;
        let root = tempfile::tempdir().unwrap();
        let mut listeners = Vec::new();
        for n in 0..18 {
            listeners.push(UnixListener::bind(root.path().join(format!("X{n}"))).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::fs::write(root.path().join("X99"), b"not a socket").unwrap();
        let owner = |path: &std::path::Path| {
            Some(if path.file_name().unwrap() == "X17" { 43 } else { 42 })
        };
        let auth = Some(PathBuf::from("/home/example/.Xauthority"));
        let found = x11_sockets(root.path(), 42, &owner, auth.clone());
        assert_eq!(found.len(), 16);
        assert_eq!(found[0].display.as_deref(), Some(":16"));
        assert_eq!(found[15].display.as_deref(), Some(":1"));
        assert!(found.iter().all(|env| env.xauthority == auth));
        struct SocketSources(Vec<DisplayEnv>, Option<DisplayEnv>);
        impl Sources for SocketSources {
            fn own(&self) -> DisplayEnv { DisplayEnv::default() }
            fn manager(&self) -> Option<DisplayEnv> { self.1.clone() }
            fn uid(&self) -> u32 { 42 }
            fn processes(&self) -> Vec<(u32, DisplayEnv)> { Vec::new() }
            fn sockets(&self) -> Vec<DisplayEnv> { self.0.clone() }
        }
        assert_eq!(candidates(&SocketSources(found.clone(), None)), found);
        let mut expected = vec![display(":42")];
        expected.extend(found.clone());
        let candidates = candidates(&SocketSources(found, Some(display(":42"))));
        assert_eq!(candidates, expected);
        assert_eq!(open(candidates, &mut |env| {
            if env.display.as_deref() == Some(":16") { Ok(()) } else { Err(OpenError::Other) }
        }, &std::time::Instant::now).unwrap().0.display.as_deref(), Some(":16"));
        let envs = [display(":10"), display(":10.0"), display("unix:10"), display(":11")];
        let mut attempts = Vec::new();
        let found = open(envs, &mut |env| {
            attempts.push(env.display.clone().unwrap());
            if env.display.as_deref() == Some(":11") { Ok(()) } else { Err(OpenError::TimedOut) }
        }, &std::time::Instant::now);
        assert_eq!(found.unwrap().0, display(":11"));
        assert_eq!(attempts, [":10", ":11"]);
        let mut remote = display("example:10");
        remote.allow_tcp = true;
        let mut attempts = Vec::new();
        let found = open([remote, display(":10")], &mut |env| {
            attempts.push(env.display.clone().unwrap());
            if env.display.as_deref() == Some(":10") { Ok(()) } else { Err(OpenError::TimedOut) }
        }, &std::time::Instant::now);
        assert_eq!(found.unwrap().0, display(":10"));
        assert_eq!(attempts, ["example:10", ":10"]);
        let (now, mut calls) = (std::cell::Cell::new(std::time::Instant::now()), 0);
        let found = open([display(":1"), display(":2")], &mut |_| {
            calls += 1;
            now.set(now.get() + std::time::Duration::from_secs(6));
            Err::<(), _>(OpenError::Other)
        }, &|| now.get());
        assert!(found.is_none());
        assert_eq!(calls, 1);
    }

    #[test]
    fn system_sources_find_wayland_socket_in_runtime_directory() {
        let root = tempfile::tempdir().unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(root.path().join("wayland-7")).unwrap();
        std::fs::write(root.path().join("wayland-8"), b"not a socket").unwrap();
        let source = SystemSources {
            own: DisplayEnv { runtime_dir: Some(root.path().into()), ..Default::default() },
            proc_root: root.path().into(), systemctl: "nonexistent-systemctl".into(), uid: 42,
            owner: Box::new(|_| Some(42)),
        };
        let sockets = source.sockets();
        assert!(sockets.iter().any(|env| env.wayland_display.as_deref() == Some("wayland-7")
            && env.runtime_dir.as_deref() == Some(root.path())));
        assert!(!sockets.iter().any(|env| env.wayland_display.as_deref() == Some("wayland-8")));
    }

    #[test]
    fn process_scan_prioritizes_newest_owned_pids() {
        let root = tempfile::tempdir().unwrap();
        for pid in 1..=1200 {
            let dir = root.path().join(pid.to_string());
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("environ"), format!("DISPLAY=:{pid}\0")).unwrap();
        }
        let source = SystemSources {
            own: DisplayEnv::default(), proc_root: root.path().into(),
            systemctl: "nonexistent-systemctl".into(), uid: 42,
            owner: Box::new(|path| {
                let pid: u32 = path.file_name()?.to_str()?.parse().ok()?;
                Some(if pid <= 600 { 43 } else { 42 })
            }),
        };
        let found = source.processes();
        assert_eq!(found.len(), 512);
        assert_eq!(found.first().unwrap().1.display.as_deref(), Some(":1200"));
        assert_eq!(found.last().unwrap().1.display.as_deref(), Some(":689"));
    }

    #[test]
    fn only_own_environment_may_use_remote_displays() {
        let source = Fake {
            own: display("localhost:10"),
            manager: Some(display("host:1")),
            processes: vec![(42, display("localhost:2")), (42, display("unix:3.0"))],
        };
        let mut own = display("localhost:10");
        own.allow_tcp = true;
        own.own_display = true;
        assert_eq!(candidates(&source), vec![own, display("unix:3.0")]);
    }

    #[test]
    fn own_x11_inherits_wayland_only_for_the_same_local_session() {
        let source = Fake {
            own: display(":10"),
            manager: Some(DisplayEnv {
                display: Some(":10".into()), wayland_display: Some("wayland-7".into()),
                runtime_dir: Some("/run/user/42".into()), ..Default::default()
            }),
            processes: Vec::new(),
        };
        let found = candidates(&source);
        assert_eq!(found[0].display.as_deref(), Some(":10"));
        assert_eq!(found[0].wayland_display.as_deref(), Some("wayland-7"));
        assert_eq!(found[0].runtime_dir.as_deref(), Some(std::path::Path::new("/run/user/42")));
        let mut other = source;
        other.manager.as_mut().unwrap().display = Some(":11".into());
        assert_eq!(candidates(&other)[0].wayland_display, None);
        other.manager.as_mut().unwrap().display = None;
        assert_eq!(candidates(&other)[0].wayland_display, None);
        other.manager.as_mut().unwrap().display = Some(":10.0".into());
        other.own.runtime_dir = Some("/different".into());
        assert_eq!(candidates(&other)[0].wayland_display, None);
        other.own.runtime_dir = None;
        other.own.display = Some("localhost:10".into());
        assert_eq!(candidates(&other)[0].wayland_display, None);
        other.own.wayland_display = Some("own-wayland".into());
        assert_eq!(candidates(&other)[0].wayland_display.as_deref(), Some("own-wayland"));
    }

    #[test]
    fn launch_command_sets_and_removes_display_variables() {
        let env = DisplayEnv {
            display: Some(":9".into()),
            xauthority: Some("/tmp/example-auth".into()),
            wayland_display: None,
            runtime_dir: Some("/tmp/example-runtime".into()),
            session_type: None,
            allow_tcp: false,
            own_display: false,
        };
        let command = launch_command(&env, "app");
        let values: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert_eq!(values.get(std::ffi::OsStr::new("DISPLAY")), Some(&Some(":9".as_ref())));
        assert_eq!(values.get(std::ffi::OsStr::new("XAUTHORITY")),
            Some(&Some("/tmp/example-auth".as_ref())));
        assert_eq!(values.get(std::ffi::OsStr::new("WAYLAND_DISPLAY")), Some(&None));
        assert_eq!(values.get(std::ffi::OsStr::new("XDG_RUNTIME_DIR")),
            Some(&Some("/tmp/example-runtime".as_ref())));
        assert_eq!(values.get(std::ffi::OsStr::new("XDG_SESSION_TYPE")), Some(&None));
    }

    #[test]
    fn system_sources_filter_other_uids_and_environment_names() {
        let root = tempfile::tempdir().unwrap();
        for (pid, contents) in [
            ("1", b"DISPLAY=:1\0OTHER=secret\0XAUTHORITY=/tmp/auth\0".as_slice()),
            ("2", b"DISPLAY=:2\0".as_slice()),
        ] {
            let dir = root.path().join(pid);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("environ"), contents).unwrap();
        }
        let source = SystemSources {
            own: DisplayEnv::default(),
            proc_root: root.path().into(),
            systemctl: "nonexistent-systemctl".into(),
            uid: 42,
            owner: Box::new(|path| {
                Some(if path.file_name().unwrap() == "1" { 42 } else { 43 })
            }),
        };
        let processes = source.processes();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].1.display.as_deref(), Some(":1"));
        assert_eq!(processes[0].1.xauthority.as_deref(), Some(std::path::Path::new("/tmp/auth")));
        assert_eq!(source.manager(), None);
    }

    #[test]
    fn truncated_process_variable_is_not_used() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("1");
        std::fs::create_dir(&dir).unwrap();
        let mut data = b"DISPLAY=:".to_vec();
        data.extend(std::iter::repeat_n(b'1', 256 * 1024));
        std::fs::write(dir.join("environ"), data).unwrap();
        let source = SystemSources {
            own: DisplayEnv::default(),
            proc_root: root.path().into(),
            systemctl: "nonexistent-systemctl".into(),
            uid: 42,
            owner: Box::new(|_| Some(42)),
        };
        assert!(source.processes().is_empty());
    }

    #[test]
    fn systemctl_timeout_is_bounded() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("systemctl");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 5\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let source = SystemSources {
            own: DisplayEnv::default(),
            proc_root: dir.path().into(),
            systemctl: script,
            uid: 42,
            owner: Box::new(|_| Some(42)),
        };
        let start = std::time::Instant::now();
        assert_eq!(source.manager(), None);
        assert!(start.elapsed() >= std::time::Duration::from_millis(900));
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn candidates_preserve_order_deduplicate_and_ignore_other_users() {
        let source = Fake {
            own: display(":1"),
            manager: Some(display(":2")),
            processes: vec![
                (43, display(":3")),
                (42, display(":2")),
                (42, display(":4")),
            ],
        };
        let mut own = display(":1");
        own.own_display = true;
        assert_eq!(candidates(&source), vec![own, display(":2"), display(":4")]);
    }

    #[test]
    fn process_scan_is_limited_to_512_entries() {
        let source = Fake {
            own: DisplayEnv::default(),
            manager: None,
            processes: (0..513).map(|i| (42, display(&format!(":{i}")))).collect(),
        };
        let found = candidates(&source);
        assert_eq!(found.len(), 512);
        assert_eq!(found.last(), Some(&display(":511")));
    }

    #[test]
    fn missing_manager_and_dead_candidates_are_skipped() {
        let source = Fake {
            own: display(":1"),
            manager: None,
            processes: vec![(42, display(":2"))],
        };
        let mut attempted = Vec::new();
        let found = open(candidates(&source), &mut |env| {
            attempted.push(env.display.clone().unwrap());
            if env.display.as_deref() == Some(":2") { Ok(7) } else { Err(OpenError::Other) }
        }, &std::time::Instant::now);
        assert_eq!(attempted, [":1", ":2"]);
        assert_eq!(found, Some((display(":2"), 7)));
    }
}
