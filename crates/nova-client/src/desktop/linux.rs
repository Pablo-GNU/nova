//! Linux graphical session discovery helpers.
use std::{fs, os::unix::fs::FileTypeExt, path::Path};

#[derive(Debug, Default, PartialEq, Eq)]
struct SessionEnv {
    display: Option<String>,
    wayland_display: Option<String>,
    runtime_dir: Option<String>,
}

fn parse_systemd_environment(output: &str) -> SessionEnv {
    let mut env = SessionEnv::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = (!value.is_empty()).then(|| value.to_owned());
        match key {
            "DISPLAY" => env.display = value,
            "WAYLAND_DISPLAY" => env.wayland_display = value,
            "XDG_RUNTIME_DIR" => env.runtime_dir = value,
            _ => {}
        }
    }
    env
}

fn scan_sockets(runtime: &Path, x11: &Path) -> SessionEnv {
    fn first_socket(dir: &Path, valid: impl Fn(&str) -> bool) -> Option<String> {
        let mut names: Vec<_> = fs::read_dir(dir).ok()?.filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_socket() { return None; }
            let name = entry.file_name().into_string().ok()?;
            valid(&name).then_some(name)
        }).collect();
        names.sort();
        names.into_iter().next()
    }
    SessionEnv {
        wayland_display: first_socket(runtime, |name| name.strip_prefix("wayland-").is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))),
        display: first_socket(x11, |name| name.strip_prefix('X').is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))).map(|name| format!(":{}", &name[1..])),
        runtime_dir: None,
    }
}

fn resolve_session(process: SessionEnv, systemd: SessionEnv, sockets: SessionEnv) -> SessionEnv {
    SessionEnv {
        display: process.display.or(systemd.display).or(sockets.display),
        wayland_display: process.wayland_display.or(systemd.wayland_display).or(sockets.wayland_display),
        runtime_dir: process.runtime_dir.or(systemd.runtime_dir).or(sockets.runtime_dir),
    }
}

fn discover_session() -> SessionEnv {
    let nonempty = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let process = SessionEnv { display: nonempty("DISPLAY"), wayland_display: nonempty("WAYLAND_DISPLAY"), runtime_dir: nonempty("XDG_RUNTIME_DIR") };
    let systemd = std::process::Command::new("systemctl").args(["--user", "show-environment"]).output().ok()
        .filter(|output| output.status.success())
        .map(|output| parse_systemd_environment(&String::from_utf8_lossy(&output.stdout))).unwrap_or_default();
    let runtime = process.runtime_dir.as_deref().or(systemd.runtime_dir.as_deref());
    let sockets = scan_sockets(runtime.map(Path::new).unwrap_or_else(|| Path::new("")), Path::new("/tmp/.X11-unix"));
    resolve_session(process, systemd, sockets)
}

pub(super) struct LinuxBackend { _session: SessionEnv }
impl LinuxBackend {
    pub(super) fn new() -> Self { Self::with_session(discover_session()) }
    fn with_session(session: SessionEnv) -> Self { Self { _session: session } }
}
impl super::DesktopBackend for LinuxBackend {
    fn screen(&self) -> Option<nova_proto::Screen> { None }
    fn screenshot(&mut self, display: u32, max: Option<u32>) -> super::Result<(Vec<u8>, u32, u32)> { super::NoScreen.screenshot(display, max) }
    fn pointer_move(&mut self, x: i32, y: i32) -> super::Result<()> { super::NoScreen.pointer_move(x, y) }
    fn click(&mut self, button: nova_proto::DesktopButton, count: u32) -> super::Result<()> { super::NoScreen.click(button, count) }
    fn scroll(&mut self, x: i32, y: i32) -> super::Result<()> { super::NoScreen.scroll(x, y) }
    fn key(&mut self, key: &str, modifiers: &[nova_proto::DesktopModifier]) -> super::Result<()> { super::NoScreen.key(key, modifiers) }
    fn type_text(&mut self, text: &str) -> super::Result<()> { super::NoScreen.type_text(text) }
    fn launch(&mut self, program: &str, args: &[String]) -> super::Result<()> { super::NoScreen.launch(program, args) }
    fn border(&mut self, show: bool) -> super::Result<()> { super::NoScreen.border(show) }
    fn release_all(&mut self) -> super::Result<()> { super::NoScreen.release_all() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::net::UnixListener};

    #[test]
    fn resolution_prefers_process_then_systemd_then_sockets() {
        let process = parse_systemd_environment("DISPLAY=:1\nXDG_RUNTIME_DIR=/run/user/1\n");
        let systemd = parse_systemd_environment("DISPLAY=:2\nWAYLAND_DISPLAY=wayland-2\nXDG_RUNTIME_DIR=/run/user/2\n");
        let sockets = parse_systemd_environment("DISPLAY=:3\nWAYLAND_DISPLAY=wayland-3\n");
        let resolved = resolve_session(process, systemd, sockets);
        assert_eq!(resolved.display.as_deref(), Some(":1"));
        assert_eq!(resolved.wayland_display.as_deref(), Some("wayland-2"));
        assert_eq!(resolved.runtime_dir.as_deref(), Some("/run/user/1"));
        let resolved = resolve_session(SessionEnv::default(), SessionEnv::default(), parse_systemd_environment("DISPLAY=:3\n"));
        assert_eq!(resolved.display.as_deref(), Some(":3"));
    }

    #[test]
    fn headless_backend_keeps_no_screen_errors() {
        use super::super::{DesktopBackend, DesktopSessions};
        use nova_proto::{DesktopOpen, ErrorCode, Message};
        let backend = LinuxBackend::with_session(SessionEnv::default());
        assert!(backend.screen().is_none());
        let mut sessions = DesktopSessions::new(Box::new(backend));
        assert_eq!(sessions.dispatch(Message::DesktopOpen(DesktopOpen { session: "test".into(), controller: "controller".into(), purple_border: true })).unwrap_err(), (ErrorCode::NoScreen, "no screen".into()));
    }

    #[test]
    fn systemd_environment_only_extracts_nonempty_display_values() {
        let env = parse_systemd_environment("DISPLAY=:2\nWAYLAND_DISPLAY=wayland-0\nOTHER=ignored\nXDG_RUNTIME_DIR=/run/user/1000\n");
        assert_eq!(env.display.as_deref(), Some(":2"));
        assert_eq!(env.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(env.runtime_dir.as_deref(), Some("/run/user/1000"));
        assert_eq!(parse_systemd_environment("DISPLAY=\nWAYLAND_DISPLAY=\n").display, None);
        assert_eq!(parse_systemd_environment("DISPLAY=\nWAYLAND_DISPLAY=\n").wayland_display, None);
    }

    #[test]
    fn scans_only_graphical_unix_sockets_in_sorted_order() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("runtime");
        let x11 = dir.path().join("x11");
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&x11).unwrap();
        let _wayland = UnixListener::bind(runtime.join("wayland-2")).unwrap();
        let _wayland_first = UnixListener::bind(runtime.join("wayland-0")).unwrap();
        let _x11 = UnixListener::bind(x11.join("X12")).unwrap();
        fs::write(runtime.join("wayland-1"), "not a socket").unwrap();
        fs::write(x11.join("X0"), "not a socket").unwrap();
        let found = scan_sockets(&runtime, &x11);
        assert_eq!(found.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(found.display.as_deref(), Some(":12"));
        assert_eq!(scan_sockets(&dir.path().join("missing"), &dir.path().join("missing")), SessionEnv::default());
    }
}
