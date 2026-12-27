//! Linux graphical session discovery helpers.
#[cfg(test)]
use std::{fs, os::unix::fs::FileTypeExt, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SessionEnv {
    pub(super) display: Option<String>,
    pub(super) wayland_display: Option<String>,
    pub(super) runtime_dir: Option<String>,
}
impl SessionEnv {
    fn display_env(&self) -> super::discovery::DisplayEnv {
        super::discovery::DisplayEnv {
            display: self.display.clone(),
            wayland_display: self.wayland_display.clone(),
            runtime_dir: self.runtime_dir.as_ref().map(Into::into),
            ..Default::default()
        }
    }
}

pub(super) fn unquote_systemd_value(value: &str) -> Option<String> {
    let mut chars = value.chars();
    let mut result = String::new();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (Some('\''), _) => result.push(c),
            (_, '\\') => result.push(chars.next()?),
            _ => result.push(c),
        }
    }
    if quote.is_some() || result.is_empty() { None } else { Some(result) }
}

#[cfg(test)]
fn parse_systemd_environment(output: &str) -> SessionEnv {
    let mut env = SessionEnv::default();
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = unquote_systemd_value(value);
        match key {
            "DISPLAY" => env.display = value,
            "WAYLAND_DISPLAY" => env.wayland_display = value,
            "XDG_RUNTIME_DIR" => env.runtime_dir = value,
            _ => {}
        }
    }
    env
}

#[cfg(test)]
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

#[cfg(test)]
fn resolve_session(process: SessionEnv, systemd: SessionEnv, sockets: SessionEnv) -> SessionEnv {
    let wayland_display = process.wayland_display.or(systemd.wayland_display).or(sockets.wayland_display);
    let display = process.display.or(systemd.display).or_else(|| if wayland_display.is_none() { sockets.display } else { None });
    SessionEnv { display, wayland_display, runtime_dir: process.runtime_dir.or(systemd.runtime_dir).or(sockets.runtime_dir) }
}

#[cfg(test)]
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

#[cfg(test)]
fn systemd_environment(run: impl FnOnce(&mut std::process::Command, std::time::Duration) -> Option<String>) -> SessionEnv {
    run(std::process::Command::new("systemctl").args(["--user", "show-environment"]), std::time::Duration::from_secs(2))
        .map(|output| parse_systemd_environment(&output)).unwrap_or_default()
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
    if result.as_ref().is_err_and(|error| error.connection) {
        *connection = None;
    }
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

fn forget_if_restarted(pending: &mut Vec<(u8, u8)>, old: Option<i32>, new: Option<i32>) {
    if let (Some(old), Some(new)) = (old, new) {
        if old != new { pending.clear(); }
    }
}

fn recover_x11<'a>(cache: &'a mut Option<super::x11::X11>, pending: &mut Vec<(u8, u8)>,
    identity: &mut Option<i32>, env: &super::discovery::DisplayEnv, border_shown: bool,
) -> super::Result<&'a mut super::x11::X11> {
    if cache.as_ref().is_some_and(|connection| connection.is_dead()) {
        if let Some(connection) = cache.as_mut() { pending.extend(connection.take_held()); }
        *cache = None;
    }
    ensure_x11(cache, || {
        let mut connection = super::x11::X11::connect(env).map_err(|e| e.error)?;
        forget_if_restarted(pending, *identity, connection.server_pid());
        *identity = connection.server_pid();
        connection.set_held(std::mem::take(pending));
        if let Err(error) = connection.bounded(std::time::Duration::from_secs(2), |x11| x11.release_all()) {
            *pending = connection.take_held();
            if error.connection || !pending.is_empty() { return Err(error.error); }
        }
        Ok(connection)
    }, |connection| if border_shown {
        connection.bounded(std::time::Duration::from_secs(2), |x11| x11.border(true))
            .map_err(|e| e.error)
    } else { Ok(()) })
}

pub(super) struct LinuxBackend {
    discover: Box<dyn Fn() -> SessionEnv + Send>,
    cache: std::sync::Mutex<Option<(std::time::Instant, SessionEnv)>>,
    x11: std::cell::RefCell<Option<super::x11::X11>>,
    wayland_probe: Option<std::os::unix::net::UnixStream>,
    wayland_timeout: bool,
    border_shown: bool,
    pending_held: std::cell::RefCell<Vec<(u8, u8)>>,
    server_pid: std::cell::RefCell<Option<i32>>,
    selected: Option<super::discovery::DisplayEnv>,
}
impl LinuxBackend {
    pub(super) fn with_selected(env: super::discovery::DisplayEnv) -> Self {
        let session = SessionEnv {
            display: env.display.clone(),
            wayland_display: env.wayland_display.clone(),
            runtime_dir: env.runtime_dir.as_ref().map(|path| path.to_string_lossy().into_owned()),
        };
        let mut backend = Self::with_discoverer(Box::new(move || session.clone()));
        let probe = Self::open_wayland_probe(&env);
        backend.wayland_timeout = probe.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut);
        backend.wayland_probe = probe.ok();
        backend.selected = Some(env);
        backend
    }
    fn with_discoverer(discover: Box<dyn Fn() -> SessionEnv + Send>) -> Self {
        Self { discover, cache: std::sync::Mutex::new(None), x11: Default::default(), wayland_probe: None, wayland_timeout: false, border_shown: false, pending_held: Default::default(), server_pid: Default::default(), selected: None }
    }
    fn open_wayland_probe(env: &super::discovery::DisplayEnv) -> std::io::Result<std::os::unix::net::UnixStream> {
        use rustix::{event::{poll, PollFd, PollFlags, Timespec}, io::Errno,
            net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType}};
        let display = std::path::Path::new(env.wayland_display.as_deref().ok_or(std::io::ErrorKind::NotFound)?);
        let path = if display.is_absolute() { display.to_path_buf() } else {
            env.runtime_dir.as_ref().ok_or(std::io::ErrorKind::NotFound)?.join(display)
        };
        let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC, None)?;
        match connect(&fd, &SocketAddrUnix::new(path)?) {
            Ok(()) => {},
            Err(Errno::AGAIN) => return Err(std::io::ErrorKind::TimedOut.into()),
            Err(Errno::INPROGRESS) => {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                let mut fds = [PollFd::new(&fd, PollFlags::OUT)];
                loop {
                    let left = until.saturating_duration_since(std::time::Instant::now());
                    let timeout = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
                    match poll(&mut fds, Some(&timeout)) {
                        Ok(0) => return Err(std::io::ErrorKind::TimedOut.into()),
                        Ok(_) => break,
                        Err(Errno::INTR) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                rustix::net::sockopt::socket_error(&fd)??;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(fd.into())
    }
    pub(super) fn wayland_timed_out(&self) -> bool { self.wayland_timeout }
    fn wayland_alive(&self) -> bool {
        use std::io::Read;
        let Some(mut stream) = self.wayland_probe.as_ref() else { return false };
        match stream.read(&mut [0; 1]) {
            Ok(0) => false,
            Ok(_) => true,
            Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
        }
    }
    fn display_env(&self) -> super::discovery::DisplayEnv {
        self.selected.clone().unwrap_or_else(|| self.session().display_env())
    }
    #[cfg(test)]
    fn with_session(session: SessionEnv) -> Self { Self::with_discoverer(Box::new(move || session.clone())) }
    fn x11(&mut self) -> super::Result<&mut super::x11::X11> {
        let env = self.display_env();
        recover_x11(self.x11.get_mut(), self.pending_held.get_mut(), self.server_pid.get_mut(), &env, self.border_shown)
    }
    fn with_x11<R>(&mut self, f: impl FnOnce(&mut super::x11::X11) -> std::result::Result<R, super::x11::XError>) -> super::Result<R> {
        self.with_x11_timeout(std::time::Duration::from_secs(2), f)
    }
    fn with_x11_timeout<R>(&mut self, limit: std::time::Duration,
        f: impl FnOnce(&mut super::x11::X11) -> std::result::Result<R, super::x11::XError>,
    ) -> super::Result<R> {
        let result = self.x11()?.bounded(limit, f);
        if result.as_ref().is_err_and(|error| error.connection) { self.remember_held(); }
        x11_result(self.x11.get_mut(), result)
    }
    fn remember_held(&mut self) {
        if let Some(connection) = self.x11.get_mut() {
            self.pending_held.get_mut().extend(connection.take_held());
        }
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
impl Drop for LinuxBackend {
    fn drop(&mut self) {
        if !self.pending_held.get_mut().is_empty() { let _ = self.x11(); }
    }
}
struct FailedLaunchWatch(super::DesktopError);
impl super::LaunchWatch for FailedLaunchWatch {
    fn poll(&mut self, _: bool) -> super::Result<Option<isize>> { Err(self.0.clone()) }
    fn focus(&mut self, _: isize) -> super::Result<()> { unreachable!() }
    fn front(&mut self, _: isize) -> super::Result<bool> { Ok(false) }
}
impl super::DesktopBackend for LinuxBackend {
    fn recovery_key(&self) -> Option<(String, u16)> { super::discovery::endpoint_key(&self.display_env()) }
    fn has_pending_inputs(&self) -> bool {
        !self.pending_held.borrow().is_empty()
            || self.x11.borrow().as_ref().is_some_and(|connection| connection.has_held())
    }
    fn retry_pending_inputs(&mut self) {
        self.border_shown = false;
        let _ = <Self as super::DesktopBackend>::release_all(self);
    }
    fn forget_pending_inputs(&mut self) {
        self.pending_held.get_mut().clear();
        if let Some(connection) = self.x11.get_mut() { let _ = connection.take_held(); }
    }
    fn capture_backend(&self) -> Box<dyn super::DesktopBackend> {
        Box::new(Self::with_selected(self.display_env()))
    }
    fn screen(&self) -> Option<nova_proto::Screen> {
        let session = self.session();
        let env = self.display_env();
        if session.display.is_none() && session.wayland_display.is_some() && self.selected.is_some() && !self.wayland_alive() {
            return None;
        }
        if session.display.is_some() {
            let mut cache = self.x11.borrow_mut();
            let mut pending = self.pending_held.borrow_mut();
            let mut identity = self.server_pid.borrow_mut();
            recover_x11(&mut cache, &mut pending, &mut identity, &env, self.border_shown).ok()?.screen()
        } else if session.wayland_display.is_some() {
            super::wayland::screen(&env)
        } else {
            None
        }
    }
    fn alive(&mut self) -> bool {
        let env = self.display_env();
        if env.display.is_some() {
            if self.x11.get_mut().as_ref().is_some_and(|connection| connection.screen().is_none()) {
                self.remember_held();
                *self.x11.get_mut() = None;
            }
            if self.x11.get_mut().is_none() { let _ = self.x11(); }
            return true;
        }
        if env.wayland_display.is_some() && !self.wayland_alive() { return false; }
        env.wayland_display.is_some()
    }
    fn screenshot(&mut self, display: u32, max: Option<u32>) -> super::Result<(Vec<u8>, u32, u32)> {
        let session = self.session();
        if session.display.is_none() && session.wayland_display.is_some() { return super::wayland::screenshot(&self.display_env(), display, max); }
        match capture_route(self.x11()?.is_xwayland(), session.wayland_display.is_some()) {
            CaptureRoute::X11 => self.with_x11_timeout(std::time::Duration::from_secs(10),
                |x11| x11.screenshot(display, max)),
            CaptureRoute::Wayland => super::wayland::screenshot(&self.display_env(), display, max),
            CaptureRoute::Unsupported => Err(super::x11::rootless_capture_error()),
        }
    }
    fn pointer_move(&mut self, x: i32, y: i32) -> super::Result<()> {
        let session = self.session();
        let env = self.display_env();
        route_input(&session, &["ydotool"], super::wayland::has_tool,
            || super::wayland::pointer_move(&env, x, y),
            || self.with_x11(|x11| x11.pointer_move(x, y)))
    }
    fn click(&mut self, button: nova_proto::DesktopButton, count: u32) -> super::Result<()> {
        let session = self.session();
        let env = self.display_env();
        route_input(&session, &["ydotool"], super::wayland::has_tool,
            || super::wayland::click(&env, button, count),
            || self.with_x11(|x11| x11.click(button, count)))
    }
    fn scroll(&mut self, x: i32, y: i32) -> super::Result<()> {
        let session = self.session();
        let env = self.display_env();
        route_input(&session, &["ydotool"], super::wayland::has_tool,
            || super::wayland::scroll(&env, x, y),
            || self.with_x11(|x11| x11.scroll(x, y)))
    }
    fn key(&mut self, key: &str, modifiers: &[nova_proto::DesktopModifier]) -> super::Result<()> {
        let session = self.session();
        let env = self.display_env();
        route_input(&session, &["wtype"], super::wayland::has_tool,
            || super::wayland::key(&env, key, modifiers),
            || self.with_x11(|x11| x11.key(key, modifiers)))
    }
    fn type_text(&mut self, text: &str) -> super::Result<()> {
        let session = self.session();
        let env = self.display_env();
        route_input(&session, &["wtype", "ydotool"], super::wayland::has_tool,
            || super::wayland::text(&env, text),
            || self.with_x11(|x11| x11.type_text(text)))
    }
    fn launch(&mut self, program: &str, args: &[String]) -> super::Result<()> {
        let Some(mut watch) = self.launch_start(program, args)? else { return Ok(()) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if let Some(window) = watch.poll(left.is_zero())? {
                watch.focus(window)?;
                let end = std::time::Instant::now() + std::time::Duration::from_millis(600);
                let mut seen = 0;
                while std::time::Instant::now() < end {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    if watch.front(window).unwrap_or(false) { seen += 1; } else { seen = 0; }
                    if seen == 2 { return Ok(()); }
                }
                return Err((nova_proto::ErrorCode::Internal,
                    "application opened but could not be brought to the front".into()));
            }
            if left.is_zero() {
                return Err((nova_proto::ErrorCode::Internal,
                    "application started but no window was verified in front".into()));
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(100)));
        }
    }
    fn launch_start(
        &mut self, program: &str, args: &[String],
    ) -> super::Result<Option<Box<dyn super::LaunchWatch>>> {
        use std::{os::unix::process::CommandExt, process::Stdio};
        let env = self.display_env();
        let before = if env.display.is_some() {
            self.with_x11(|x11| x11.launch_snapshot())
        } else {
            Err((nova_proto::ErrorCode::Internal,
                "Wayland does not allow checking the window".into()))
        };
        let mut command = super::discovery::launch_command(&env, program);
        let child = command.args(args).process_group(0).stdin(Stdio::null())
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn()
            .map_err(|e| (nova_proto::ErrorCode::Internal, e.to_string()))?;
        let watch = before.map(|before| {
            super::x11::X11::launch_watch(env, before, program.into(), child.id())
        });
        Ok(Some(watch.unwrap_or_else(|error| Box::new(FailedLaunchWatch(error)))))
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
    fn launch_starts_even_when_x11_snapshot_fails() {
        use super::super::DesktopBackend;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let env = SessionEnv { display: Some("not-a-display".into()), ..Default::default() };
        let mut backend = LinuxBackend::with_session(env);
        let args = vec!["-c".into(), "printf started > \"$1\"".into(), "sh".into(),
            marker.to_string_lossy().into_owned()];
        let mut watch = backend.launch_start("/bin/sh", &args).unwrap().unwrap();
        assert!(watch.poll(false).is_err());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(marker).unwrap(), "started");
    }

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
    fn stale_wayland_does_not_hide_x11_or_end_control_on_one_failure() {
        use super::super::DesktopBackend;
        let env = super::super::discovery::DisplayEnv {
            display: Some(":50000".into()), wayland_display: Some("missing".into()),
            runtime_dir: Some("/nonexistent".into()), ..Default::default()
        };
        let mut backend = LinuxBackend::with_selected(env);
        assert!(backend.alive());
        assert!(backend.screen().is_none());
    }

    #[test]
    fn full_wayland_backlog_does_not_block_probe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wayland-0");
        let listener = UnixListener::bind(&path).unwrap();
        rustix::net::listen(&listener, 0).unwrap();
        let _pending = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let env = super::super::discovery::DisplayEnv {
            wayland_display: Some(path.to_string_lossy().into_owned()), ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || { tx.send(LinuxBackend::open_wayland_probe(&env)).unwrap(); });
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        let _ = listener.accept();
        worker.join().unwrap();
        assert_eq!(result.unwrap().unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn stale_wayland_socket_is_not_alive() {
        use super::super::DesktopBackend;
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("wayland-0")).unwrap();
        let env = super::super::discovery::DisplayEnv {
            wayland_display: Some("wayland-0".into()),
            runtime_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let mut backend = LinuxBackend::with_selected(env);
        assert!(backend.alive());
        drop(listener);
        assert!(!backend.alive());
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
    fn pending_input_identity_distinguishes_restart_and_unknown_peer() {
        let mut pending = vec![(3, 42)];
        forget_if_restarted(&mut pending, Some(10), Some(10));
        assert_eq!(pending, [(3, 42)]);
        forget_if_restarted(&mut pending, Some(10), None);
        forget_if_restarted(&mut pending, None, Some(10));
        forget_if_restarted(&mut pending, None, None);
        assert_eq!(pending, [(3, 42)]);
        forget_if_restarted(&mut pending, Some(10), Some(11));
        assert!(pending.is_empty());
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

    struct SharedBackend(std::sync::Arc<std::sync::Mutex<LinuxBackend>>);
    impl super::super::DesktopBackend for SharedBackend {
        fn recovery_key(&self) -> Option<(String, u16)> { self.0.lock().unwrap().recovery_key() }
        fn has_pending_inputs(&self) -> bool { self.0.lock().unwrap().has_pending_inputs() }
        fn retry_pending_inputs(&mut self) { self.0.lock().unwrap().retry_pending_inputs(); }
        fn forget_pending_inputs(&mut self) { self.0.lock().unwrap().forget_pending_inputs(); }
        fn capture_backend(&self) -> Box<dyn super::super::DesktopBackend> { self.0.lock().unwrap().capture_backend() }
        fn screen(&self) -> Option<nova_proto::Screen> { self.0.lock().unwrap().screen() }
        fn alive(&mut self) -> bool { self.0.lock().unwrap().alive() }
        fn screenshot(&mut self, d: u32, m: Option<u32>) -> super::super::Result<(Vec<u8>, u32, u32)> { self.0.lock().unwrap().screenshot(d, m) }
        fn pointer_move(&mut self, x: i32, y: i32) -> super::super::Result<()> { self.0.lock().unwrap().pointer_move(x, y) }
        fn click(&mut self, b: nova_proto::DesktopButton, n: u32) -> super::super::Result<()> { self.0.lock().unwrap().click(b, n) }
        fn scroll(&mut self, x: i32, y: i32) -> super::super::Result<()> { self.0.lock().unwrap().scroll(x, y) }
        fn key(&mut self, k: &str, m: &[nova_proto::DesktopModifier]) -> super::super::Result<()> { self.0.lock().unwrap().key(k, m) }
        fn type_text(&mut self, t: &str) -> super::super::Result<()> { self.0.lock().unwrap().type_text(t) }
        fn launch(&mut self, p: &str, a: &[String]) -> super::super::Result<()> { self.0.lock().unwrap().launch(p, a) }
        fn border(&mut self, b: bool) -> super::super::Result<()> { self.0.lock().unwrap().border(b) }
        fn release_all(&mut self) -> super::super::Result<()> { self.0.lock().unwrap().release_all() }
    }
    #[test]
    fn tcp_stall_retirement_retries_release_before_endpoint_reuse() {
        use super::super::DesktopSessions;
        use std::{io::{Read, Write}, net::TcpListener, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
        use x11rb::{protocol::xproto::{GetGeometryReply, GetInputFocusReply, QueryExtensionReply, Screen, Setup, KEY_PRESS_EVENT, KEY_RELEASE_EVENT}, reexports::x11rb_protocol::x11_utils::Serialize};

        let (listener, display) = (12000..13000).find_map(|n| {
            TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|listener| (listener, n))
        }).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stalled = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let (server_stalled, server_stopped, server_events) = (stalled.clone(), stopped.clone(), events.clone());
        let server = std::thread::spawn(move || {
            let mut peers: Vec<(std::net::TcpStream, Vec<u8>, bool, u16)> = Vec::new();
            while !server_stopped.load(Ordering::SeqCst) {
                while let Ok((socket, _)) = listener.accept() {
                    socket.set_nonblocking(true).unwrap();
                    peers.push((socket, Vec::new(), false, 0));
                }
                peers.retain_mut(|(socket, bytes, setup_done, sequence)| {
                    let mut buf = [0; 4096];
                    loop {
                        match socket.read(&mut buf) {
                            Ok(0) => return false,
                            Ok(n) => bytes.extend_from_slice(&buf[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => return false,
                        }
                    }
                    if !*setup_done && bytes.len() >= 12 {
                        let name = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
                        let data = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
                        let len = 12 + name.div_ceil(4) * 4 + data.div_ceil(4) * 4;
                        if bytes.len() < len { return true; }
                        bytes.drain(..len);
                        if server_stalled.load(Ordering::SeqCst) { return true; }
                        let mut setup = Setup {
                            status: 1, protocol_major_version: 11, resource_id_base: 0x100000,
                            resource_id_mask: 0xfffff, maximum_request_length: u16::MAX,
                            roots: vec![Screen { root: 1, root_depth: 24, width_in_pixels: 640,
                                height_in_pixels: 480, ..Default::default() }], ..Default::default()
                        };
                        setup.length = ((setup.serialize().len() - 8) / 4) as u16;
                        if socket.write_all(&setup.serialize()).is_err() { return false; }
                        *setup_done = true;
                    }
                    while *setup_done && bytes.len() >= 4 {
                        let len = u16::from_le_bytes([bytes[2], bytes[3]]) as usize * 4;
                        if len < 4 { return false; }
                        if bytes.len() < len { break; }
                        let request: Vec<_> = bytes.drain(..len).collect();
                        *sequence = sequence.wrapping_add(1);
                        if server_stalled.load(Ordering::SeqCst) { continue; }
                        let response = match request[0] {
                            98 => {
                                let is_xtest = request.get(8..13) == Some(b"XTEST");
                                Some(QueryExtensionReply { sequence: *sequence, present: is_xtest,
                                    major_opcode: if is_xtest { 128 } else { 0 }, ..Default::default() }.serialize().to_vec())
                            }
                            14 => Some(GetGeometryReply { sequence: *sequence, root: 1, depth: 24,
                                width: 640, height: 480, ..Default::default() }.serialize().to_vec()),
                            43 => Some(GetInputFocusReply { sequence: *sequence, ..Default::default() }.serialize().to_vec()),
                            128 => { server_events.lock().unwrap().push((request[4], request[5])); None }
                            _ => None,
                        };
                        if let Some(mut reply) = response {
                            reply.resize(32, 0);
                            if socket.write_all(&reply).is_err() { return false; }
                        }
                    }
                    true
                });
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        struct Stop(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
                if let Some(server) = self.1.take() { server.join().unwrap(); }
            }
        }
        let _stop = Stop(stopped, Some(server));
        let dir = tempfile::tempdir().unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(format!("127.0.0.1:{display}")), allow_tcp: true,
            xauthority: Some(dir.path().join("missing")), ..Default::default()
        };
        let mut backend = LinuxBackend::with_selected(env.clone());
        backend.x11().unwrap().hold_test_key(42).unwrap();
        assert_eq!(*events.lock().unwrap(), [(KEY_PRESS_EVENT, 42)]);
        let mut sessions = DesktopSessions::with_factory(Box::new(backend), Box::new(move || {
            Some(Box::new(LinuxBackend::with_selected(env.clone())))
        }));
        assert!(sessions.screen_snapshot().is_some());
        stalled.store(true, Ordering::SeqCst);
        assert!(!sessions.refresh());
        assert!(sessions.refresh());
        assert!(sessions.screen_snapshot().is_none());
        assert!(!sessions.refresh());
        assert!(sessions.screen_snapshot().is_none());
        assert_eq!(*events.lock().unwrap(), [(KEY_PRESS_EVENT, 42)]);
        stalled.store(false, Ordering::SeqCst);
        assert!(sessions.refresh());
        assert!(sessions.screen_snapshot().is_some());
        assert_eq!(*events.lock().unwrap(), [(KEY_PRESS_EVENT, 42), (KEY_RELEASE_EVENT, 42)]);
        assert!(!sessions.backend.has_pending_inputs());
    }

    struct StoppedServer(rustix::process::Pid);
    impl StoppedServer {
        fn new() -> Self {
            let pid = std::env::var("XPID").unwrap().parse::<i32>().unwrap();
            let pid = rustix::process::Pid::from_raw(pid).unwrap();
            rustix::process::kill_process(pid, rustix::process::Signal::STOP).unwrap();
            Self(pid)
        }
    }
    impl Drop for StoppedServer {
        fn drop(&mut self) { let _ = rustix::process::kill_process(self.0, rustix::process::Signal::CONT); }
    }
    fn live_session() -> (super::super::DesktopSessions, std::sync::Arc<std::sync::Mutex<LinuxBackend>>) {
        use nova_proto::{DesktopOpen, Message};
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").unwrap()), ..Default::default()
        };
        let backend = std::sync::Arc::new(std::sync::Mutex::new(LinuxBackend::with_selected(env)));
        let mut sessions = super::super::DesktopSessions::new(Box::new(SharedBackend(backend.clone())));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "live".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        (sessions, backend)
    }
    #[test]
    #[ignore = "requires private Xvfb with XPID"]
    fn live_stall_recovers_border_and_releases_held_key() {
        use nova_proto::{DesktopPointerMove, Message};
        use x11rb::protocol::xproto::ConnectionExt as _;
        let (mut sessions, backend) = live_session();
        let (inspector, _) = x11rb::connect(None).unwrap();
        let key = 42u8;
        backend.lock().unwrap().x11().unwrap().hold_test_key(key).unwrap();
        assert_ne!(inspector.query_keymap().unwrap().reply().unwrap().keys[(key / 8) as usize] & (1 << (key % 8)), 0);
        let stopped = StoppedServer::new();
        let start = std::time::Instant::now();
        assert!(sessions.dispatch(Message::DesktopPointerMove(DesktopPointerMove {
            session: "live".into(), x: 1, y: 1,
        })).is_err());
        assert!(start.elapsed() < std::time::Duration::from_millis(2500));
        drop(stopped);
        assert!(!sessions.refresh());
        assert_eq!(sessions.active_session().as_deref(), Some("live"));
        assert!(backend.lock().unwrap().x11.borrow().as_ref().unwrap().border_window_count() > 0);
        assert_eq!(inspector.query_keymap().unwrap().reply().unwrap().keys[(key / 8) as usize] & (1 << (key % 8)), 0);
        sessions.dispatch(Message::DesktopPointerMove(DesktopPointerMove {
            session: "live".into(), x: 1, y: 1,
        })).unwrap();
    }
    #[test]
    #[ignore = "requires private Xvfb with XPID"]
    fn live_stall_ends_session_after_two_failed_refreshes() {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let (mut sessions, backend) = live_session();
        let (inspector, _) = x11rb::connect(None).unwrap();
        let key = 42u8;
        backend.lock().unwrap().x11().unwrap().hold_test_key(key).unwrap();
        let stopped = StoppedServer::new();
        assert!(!sessions.refresh());
        assert_eq!(sessions.active_session().as_deref(), Some("live"));
        assert!(sessions.refresh());
        assert!(sessions.active_session().is_none());
        drop(stopped);
        assert!(!sessions.refresh());
        assert_eq!(inspector.query_keymap().unwrap().reply().unwrap().keys[(key / 8) as usize] & (1 << (key % 8)), 0);
    }

    #[test]
    #[ignore = "requires an active X11 display"]
    fn live_x11_reconnect_after_injected_error() {
        let display = std::env::var("DISPLAY").expect("DISPLAY must identify a live X11 session");
        let mut backend = LinuxBackend::with_session(SessionEnv { display: Some(display), wayland_display: None, runtime_dir: None });
        use super::super::DesktopBackend;
        backend.border(true).unwrap();
        assert!(backend.x11.borrow().as_ref().unwrap().border_window_count() > 0);
        let held = vec![(x11rb::protocol::xproto::KEY_RELEASE_EVENT, 42)];
        backend.x11().unwrap().set_held(held.clone());
        let error = (nova_proto::ErrorCode::Internal, "injected connection failure".into());
        assert_eq!(backend.with_x11::<()>(|_| Err(super::super::x11::XError { error: error.clone(), connection: true })), Err(error));
        assert!(backend.x11.borrow().is_none());
        assert_eq!(*backend.pending_held.borrow(), held);
        assert!(backend.screen().is_some());
        assert!(backend.x11.borrow().as_ref().unwrap().border_window_count() > 0);
        assert!(backend.pending_held.borrow().is_empty());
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
        let mut backend = LinuxBackend::with_session(SessionEnv::default());
        assert!(backend.screen().is_none());
        assert_eq!(backend.pointer_move(1, 1).unwrap_err(), (ErrorCode::NoScreen, "no screen".into()));
        let mut sessions = DesktopSessions::new(Box::new(backend));
        assert_eq!(sessions.dispatch(Message::DesktopOpen(DesktopOpen { session: "test".into(), controller: "controller".into(), purple_border: true })).unwrap_err(), (ErrorCode::NoScreen, "no screen".into()));
    }

    #[test]
    fn systemd_environment_unquotes_display_values() {
        let env = parse_systemd_environment(
            "DISPLAY=':7.0'\nWAYLAND_DISPLAY=\"wayland-0\"\nXDG_RUNTIME_DIR='/run/user/1000'\n",
        );
        assert_eq!(env.display.as_deref(), Some(":7.0"));
        assert_eq!(env.wayland_display.as_deref(), Some("wayland-0"));
        assert_eq!(env.runtime_dir.as_deref(), Some("/run/user/1000"));
        assert_eq!(parse_systemd_environment("DISPLAY='unterminated\n").display, None);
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
