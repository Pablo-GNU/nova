//! Linux graphical session discovery helpers.
use std::{fs, os::unix::fs::FileTypeExt, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SessionEnv {
    pub(super) display: Option<String>,
    pub(super) wayland_display: Option<String>,
    pub(super) runtime_dir: Option<String>,
}
impl SessionEnv {
    pub(super) fn apply(&self, command: &mut std::process::Command) {
        for (key, value) in [("DISPLAY", &self.display), ("WAYLAND_DISPLAY", &self.wayland_display), ("XDG_RUNTIME_DIR", &self.runtime_dir)] {
            match value { Some(value) => { command.env(key, value); }, None => { command.env_remove(key); } }
        }
    }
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
    let wayland_display = process.wayland_display.or(systemd.wayland_display).or(sockets.wayland_display);
    let display = process.display.or(systemd.display).or_else(|| if wayland_display.is_none() { sockets.display } else { None });
    SessionEnv { display, wayland_display, runtime_dir: process.runtime_dir.or(systemd.runtime_dir).or(sockets.runtime_dir) }
}

fn run_command(command: &mut std::process::Command, timeout: std::time::Duration) -> Option<String> {
    run_bytes(command, timeout, 1024 * 1024).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn run_bytes(command: &mut std::process::Command, timeout: std::time::Duration, max_bytes: usize) -> Option<Vec<u8>> {
    use std::{io::Read, process::Stdio, time::Instant};
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = match child.stdout.take() { Some(stdout) => stdout, None => { let _ = child.kill(); let _ = child.wait(); return None; } };
    let flags = rustix::fs::fcntl_getfl(&stdout).and_then(|flags| rustix::fs::fcntl_setfl(&stdout, flags | rustix::fs::OFlags::NONBLOCK));
    if flags.is_err() { let _ = child.kill(); let _ = child.wait(); return None; }
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    loop {
        let mut buffer = [0; 8192];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) if bytes.len() + n <= max_bytes => bytes.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                _ => { let _ = child.kill(); let _ = child.wait(); return None; }
            }
            if Instant::now() >= deadline { let _ = child.kill(); let _ = child.wait(); return None; }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() { return None; }
                loop {
                    match stdout.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) if bytes.len() + n <= max_bytes => bytes.extend_from_slice(&buffer[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        _ => return None,
                    }
                    if Instant::now() >= deadline { return None; }
                }
                return Some(bytes);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => { let _ = child.kill(); let _ = child.wait(); return None; }
        }
    }
}

fn systemd_environment(run: impl FnOnce(&mut std::process::Command, std::time::Duration) -> Option<String>) -> SessionEnv {
    run(std::process::Command::new("systemctl").args(["--user", "show-environment"]), std::time::Duration::from_secs(2))
        .map(|output| parse_systemd_environment(&output)).unwrap_or_default()
}

fn discover_session() -> SessionEnv {
    let nonempty = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let process = SessionEnv { display: nonempty("DISPLAY"), wayland_display: nonempty("WAYLAND_DISPLAY"), runtime_dir: nonempty("XDG_RUNTIME_DIR") };
    let systemd = systemd_environment(run_command);
    let runtime = process.runtime_dir.as_deref().or(systemd.runtime_dir.as_deref());
    let sockets = scan_sockets(runtime.map(Path::new).unwrap_or_else(|| Path::new("")), Path::new("/tmp/.X11-unix"));
    resolve_session(process, systemd, sockets)
}

#[derive(Debug, PartialEq, Eq)]
enum CaptureRoute { X11, Wayland, Unsupported }
fn capture_route(xwayland: bool, has_wayland: bool) -> CaptureRoute {
    match (xwayland, has_wayland) { (false, _) => CaptureRoute::X11, (true, true) => CaptureRoute::Wayland, (true, false) => CaptureRoute::Unsupported }
}

fn route_input<R>(session: &SessionEnv, tools: &[&str], which: impl Fn(&str) -> bool, wayland: impl FnOnce() -> R, x11: impl FnOnce() -> R) -> R {
    if session.wayland_display.is_some() && (session.display.is_none() || tools.iter().any(|tool| which(tool))) { wayland() } else { x11() }
}

fn x11_result<T, R>(connection: &mut Option<T>, result: std::result::Result<R, super::x11::XError>) -> super::Result<R> {
    if result.as_ref().is_err_and(|error| error.connection) { *connection = None; }
    result.map_err(|error| error.error)
}

fn ensure_x11<T>(cache: &mut Option<T>, connect: impl FnOnce() -> super::Result<T>, restore_border: impl FnOnce(&mut T) -> super::Result<()>) -> super::Result<&mut T> {
    if cache.is_none() {
        let mut connection = connect()?;
        if let Err(error) = restore_border(&mut connection) { eprintln!("nova-client: X11 border restoration failed: {error:?}"); }
        *cache = Some(connection);
    }
    Ok(cache.as_mut().unwrap())
}

pub(super) struct LinuxBackend {
    discover: Box<dyn Fn() -> SessionEnv + Send>,
    cache: std::sync::Mutex<Option<(std::time::Instant, SessionEnv)>>,
    x11: Option<super::x11::X11>,
    border_shown: bool,
}
impl LinuxBackend {
    pub(super) fn new() -> Self { Self::with_discoverer(Box::new(discover_session)) }
    fn with_discoverer(discover: Box<dyn Fn() -> SessionEnv + Send>) -> Self {
        Self { discover, cache: std::sync::Mutex::new(None), x11: None, border_shown: false }
    }
    #[cfg(test)]
    fn with_session(session: SessionEnv) -> Self { Self::with_discoverer(Box::new(move || session.clone())) }
    fn x11(&mut self) -> super::Result<&mut super::x11::X11> {
        let session = if self.x11.is_none() { Some(self.session()) } else { None };
        let border_shown = self.border_shown;
        ensure_x11(&mut self.x11, || {
            let display = session.as_ref().and_then(|s| s.display.as_deref()).ok_or_else(|| (nova_proto::ErrorCode::NoScreen, "no screen".into()))?;
            super::x11::X11::connect(display).map_err(|e| e.error)
        }, |connection| if border_shown { connection.border(true).map_err(|e| e.error) } else { Ok(()) })
    }
    fn with_x11<R>(&mut self, f: impl FnOnce(&mut super::x11::X11) -> std::result::Result<R, super::x11::XError>) -> super::Result<R> {
        let result = f(self.x11()?);
        x11_result(&mut self.x11, result)
    }
    fn session(&self) -> SessionEnv {
        let mut cache = self.cache.lock().unwrap();
        if let Some((at, session)) = &*cache {
            if at.elapsed() < std::time::Duration::from_secs(5) { return session.clone(); }
        }
        let session = (self.discover)();
        *cache = Some((std::time::Instant::now(), session.clone()));
        session
    }
}
impl super::DesktopBackend for LinuxBackend {
    fn capture_backend(&self) -> Box<dyn super::DesktopBackend> {
        let session = self.session();
        Box::new(Self::with_discoverer(Box::new(move || session.clone())))
    }
    fn screen(&self) -> Option<nova_proto::Screen> {
        let session = self.session();
        if let Some(display) = session.display.as_deref() { super::x11::X11::connect(display).ok()?.screen() }
        else if session.wayland_display.is_some() { super::wayland::screen(&session) } else { None }
    }
    fn screenshot(&mut self, display: u32, max: Option<u32>) -> super::Result<(Vec<u8>, u32, u32)> {
        let session = self.session();
        if session.display.is_none() && session.wayland_display.is_some() { return super::wayland::screenshot(&session, display, max); }
        match capture_route(self.x11()?.is_xwayland(), session.wayland_display.is_some()) {
            CaptureRoute::X11 => self.with_x11(|x11| x11.screenshot(display, max)),
            CaptureRoute::Wayland => super::wayland::screenshot(&session, display, max),
            CaptureRoute::Unsupported => Err(super::x11::rootless_capture_error()),
        }
    }
    fn pointer_move(&mut self, x: i32, y: i32) -> super::Result<()> { let s = self.session(); route_input(&s, &["ydotool"], super::wayland::has_tool, || super::wayland::pointer_move(&s, x, y), || self.with_x11(|x11| x11.pointer_move(x, y))) }
    fn click(&mut self, button: nova_proto::DesktopButton, count: u32) -> super::Result<()> { let s = self.session(); route_input(&s, &["ydotool"], super::wayland::has_tool, || super::wayland::click(&s, button, count), || self.with_x11(|x11| x11.click(button, count))) }
    fn scroll(&mut self, x: i32, y: i32) -> super::Result<()> { let s = self.session(); route_input(&s, &["ydotool"], super::wayland::has_tool, || super::wayland::scroll(&s, x, y), || self.with_x11(|x11| x11.scroll(x, y))) }
    fn key(&mut self, key: &str, modifiers: &[nova_proto::DesktopModifier]) -> super::Result<()> { let s = self.session(); route_input(&s, &["wtype"], super::wayland::has_tool, || super::wayland::key(&s, key, modifiers), || self.with_x11(|x11| x11.key(key, modifiers))) }
    fn type_text(&mut self, text: &str) -> super::Result<()> { let s = self.session(); route_input(&s, &["wtype", "ydotool"], super::wayland::has_tool, || super::wayland::text(&s, text), || self.with_x11(|x11| x11.type_text(text))) }
    fn launch(&mut self, program: &str, args: &[String]) -> super::Result<()> {
        use std::{os::unix::process::CommandExt, process::{Command, Stdio}};
        let mut command = Command::new(program);
        self.session().apply(&mut command);
        command.args(args).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| (nova_proto::ErrorCode::Internal, e.to_string()))?;
        Ok(())
    }
    fn border(&mut self, show: bool) -> super::Result<()> {
        let s = self.session();
        if s.display.is_none() && s.wayland_display.is_some() { if show { static ONCE: std::sync::Once = std::sync::Once::new(); ONCE.call_once(|| eprintln!("nova-client: Wayland desktop border is unavailable")); } return Ok(()); }
        if !show { self.border_shown = false; }
        let result = self.with_x11(|x11| x11.border(show));
        if show && result.is_ok() { self.border_shown = true; }
        result
    }
    fn release_all(&mut self) -> super::Result<()> { let s = self.session(); if s.display.is_none() && s.wayland_display.is_some() { Ok(()) } else { self.with_x11(|x11| x11.release_all()) } }
}

pub(super) fn x11_keysym(key: &str) -> Option<u32> {
    Some(match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => 0xff0d, "tab" => 0xff09, "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08, "delete" => 0xffff, "insert" => 0xff63,
        "home" => 0xff50, "end" => 0xff57, "pageup" => 0xff55, "pagedown" => 0xff56,
        "left" | "arrowleft" => 0xff51, "up" | "arrowup" => 0xff52,
        "right" | "arrowright" => 0xff53, "down" | "arrowdown" => 0xff54, "space" => 0x20,
        _ => { let mut chars = key.chars(); let c = chars.next()? as u32; if chars.next().is_some() { return None; } if (0x20..=0x7e).contains(&c) || (0xa0..=0xff).contains(&c) { c } else { 0x01000000 | c } }
    })
}

pub(super) fn x11_pixels(data: &[u8], width: u32, height: u32, bpp: u8, pad: u8, big_endian: bool, masks: (u32, u32, u32)) -> Option<image::RgbaImage> {
    if !matches!(bpp, 8 | 16 | 24 | 32) || !matches!(pad, 8 | 16 | 32) || [masks.0, masks.1, masks.2].contains(&0) { return None; }
    let stride_bits = width.checked_mul(bpp.into())?.checked_add(u32::from(pad) - 1)? / u32::from(pad) * u32::from(pad);
    let stride = usize::try_from(stride_bits / 8).ok()?;
    if data.len() < stride.checked_mul(height as usize)? { return None; }
    let mut image = image::RgbaImage::new(width, height);
    let bytes = usize::from(bpp / 8);
    let channel = |value: u32, mask: u32| -> u8 { let shift = mask.trailing_zeros(); let max = mask >> shift; ((u64::from((value & mask) >> shift) * 255 + u64::from(max / 2)) / u64::from(max)) as u8 };
    for y in 0..height as usize { for x in 0..width as usize {
        let chunk = &data[y * stride + x * bytes..][..bytes];
        let value = if big_endian { chunk.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b)) } else { chunk.iter().rev().fold(0u32, |v, b| (v << 8) | u32::from(*b)) };
        image.put_pixel(x as u32, y as u32, image::Rgba([channel(value, masks.0), channel(value, masks.1), channel(value, masks.2), 255]));
    }}
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::net::UnixListener};

    #[test]
    fn x11_keysyms_cover_named_and_unicode_keys() {
        assert_eq!(x11_keysym("Enter"), Some(0xff0d));
        assert_eq!(x11_keysym("arrowleft"), Some(0xff51));
        assert_eq!(x11_keysym("a"), Some(0x61));
        assert_eq!(x11_keysym("é"), Some(0xe9));
        assert_eq!(x11_keysym("€"), Some(0x010020ac));
        assert_eq!(x11_keysym("not-a-key"), None);
    }

    #[test]
    fn x11_pixels_decode_masks_stride_and_byte_order() {
        let data = [0x33, 0x22, 0x11, 0x00, 0xff, 0x00, 0x80, 0x00];
        let image = x11_pixels(&data, 2, 1, 32, 32, false, (0xff0000, 0xff00, 0xff)).unwrap();
        assert_eq!(image.as_raw(), &[0x11, 0x22, 0x33, 255, 0x80, 0x00, 0xff, 255]);
        assert!(x11_pixels(&data[..3], 2, 1, 32, 32, false, (0xff0000, 0xff00, 0xff)).is_none());
        let big = [0x12, 0x34, 0x00, 0x00];
        assert_eq!(x11_pixels(&big, 1, 1, 16, 32, true, (0xf800, 0x07e0, 0x001f)).unwrap().as_raw(), &[16, 69, 165, 255]);
    }

    #[test]
    fn systemd_timeout_returns_empty_environment() {
        let env = systemd_environment(|command, timeout| {
            assert_eq!(command.get_program(), "systemctl");
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--user", "show-environment"]);
            assert_eq!(timeout, std::time::Duration::from_secs(2));
            None
        });
        assert_eq!(env, SessionEnv::default());
    }

    #[test]
    fn completed_probe_does_not_wait_for_descendant_to_close_stdout() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 1 & printf 'DISPLAY=:7\\n'"]);
        assert_eq!(run_command(&mut command, std::time::Duration::from_millis(200)).as_deref(), Some("DISPLAY=:7\n"));
    }

    #[test]
    fn command_timeout_kills_hung_probe() {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exec sleep 5"]);
        let start = std::time::Instant::now();
        assert!(run_command(&mut command, std::time::Duration::from_millis(50)).is_none());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn discovery_is_lazy_and_cached() {
        use super::super::DesktopBackend;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let backend = LinuxBackend::with_discoverer(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            SessionEnv::default()
        }));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(backend.screen().is_none());
        assert!(backend.screen().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        backend.cache.lock().unwrap().as_mut().unwrap().0 = std::time::Instant::now() - std::time::Duration::from_secs(6);
        assert!(backend.screen().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn xwayland_capture_routing_and_missing_wayland_error() {
        assert_eq!(capture_route(false, false), CaptureRoute::X11);
        assert_eq!(capture_route(false, true), CaptureRoute::X11);
        assert_eq!(capture_route(true, true), CaptureRoute::Wayland);
        assert_eq!(capture_route(true, false), CaptureRoute::Unsupported);
        assert_eq!(super::super::x11::rootless_capture_error(), (nova_proto::ErrorCode::Unsupported, "screen capture not supported on rootless Xwayland".into()));
    }

    #[test]
    fn x11_connection_error_evicts_cached_connection() {
        let mut connection = Some(1);
        let error = (nova_proto::ErrorCode::Internal, "connection lost".into());
        assert_eq!(x11_result::<_, ()>(&mut connection, Err(super::super::x11::XError { error: error.clone(), connection: true })), Err(error));
        assert_eq!(connection, None);
        let next = connection.get_or_insert(2);
        assert_eq!(*next, 2);
        let error = (nova_proto::ErrorCode::Internal, "non-connection failure".into());
        assert_eq!(x11_result::<_, ()>(&mut connection, Err(error.clone().into())), Err(error));
        assert_eq!(connection, Some(2));
        assert_eq!(x11_result(&mut connection, Ok(42)), Ok(42));
        assert_eq!(connection, Some(2));
    }

    #[test]
    fn reconnect_keeps_connection_after_border_failure() {
        let mut cache = None;
        let error = (nova_proto::ErrorCode::Internal, "border failed".to_string());
        let connection = ensure_x11(&mut cache, || Ok(vec![]), |_| Err(error)).expect("connection should survive border failure");
        connection.push("input");
        let connection = ensure_x11(&mut cache, || panic!("unexpected reconnect"), |_| panic!("unexpected border restore")).unwrap();
        connection.push("screenshot");
        assert_eq!(cache, Some(vec!["input", "screenshot"]));
    }

    #[test]
    #[ignore = "requires an active X11 display"]
    fn live_x11_reconnect_after_injected_error() {
        let display = std::env::var("DISPLAY").expect("DISPLAY must identify a live X11 session");
        let mut backend = LinuxBackend::with_session(SessionEnv { display: Some(display), wayland_display: None, runtime_dir: None });
        use super::super::DesktopBackend;
        backend.border(true).unwrap();
        assert!(backend.x11.as_ref().unwrap().border_window_count() > 0);
        let error = (nova_proto::ErrorCode::Internal, "injected connection failure".into());
        assert_eq!(backend.with_x11::<()>(|_| Err(super::super::x11::XError { error: error.clone(), connection: true })), Err(error));
        assert!(backend.x11.is_none());
        assert!(backend.x11().unwrap().border_window_count() > 0, "border not restored after reconnect");
        backend.border(false).unwrap();
    }

    #[test]
    fn input_prefers_wayland_and_falls_back_to_x11_when_tools_missing() {
        let mixed = SessionEnv { display: Some(":1".into()), wayland_display: Some("wayland-test".into()), runtime_dir: None };
        for tools in [&["ydotool"][..], &["wtype"][..], &["wtype", "ydotool"][..]] {
            for available in tools {
                assert_eq!(route_input(&mixed, tools, |name| name == *available, || "wayland", || "x11"), "wayland");
            }
            assert_eq!(route_input(&mixed, tools, |_| false, || "wayland", || "x11"), "x11");
        }
        let pure_wayland = SessionEnv { display: None, ..mixed.clone() };
        assert_eq!(route_input(&pure_wayland, &["ydotool"], |_| false, || "wayland", || "x11"), "wayland");
        let pure_x11 = SessionEnv { wayland_display: None, ..mixed };
        assert_eq!(route_input(&pure_x11, &["ydotool"], |_| true, || "wayland", || "x11"), "x11");
        let mixed = SessionEnv { display: Some(":1".into()), wayland_display: Some("wayland-test".into()), runtime_dir: None };
        assert_eq!(route_input(&mixed, &["ydotool"], |_| true, || Err::<(), _>("runner failed"), || Ok(())), Err("runner failed"));
    }

    #[test]
    fn wayland_precedes_discovered_x11_but_not_explicit_display() {
        let wayland = parse_systemd_environment("WAYLAND_DISPLAY=wayland-0\n");
        let socket = parse_systemd_environment("DISPLAY=:8\n");
        assert_eq!(resolve_session(SessionEnv::default(), wayland.clone(), socket.clone()).display, None);
        assert_eq!(resolve_session(parse_systemd_environment("DISPLAY=:1\n"), wayland, socket).display.as_deref(), Some(":1"));
    }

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
