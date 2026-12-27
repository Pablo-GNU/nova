//! X11 desktop capture and control.
use super::{encode_screenshot, helpers::frame_bars, linux::{x11_keysym, x11_pixels}, DesktopError};
use nova_proto::{DesktopButton, DesktopModifier, ErrorCode, Screen};
use x11rb::{connection::Connection, protocol::{randr::ConnectionExt as _, shape::{ConnectionExt as _, SK, SO}, xtest::ConnectionExt as _, xproto::{ConnectionExt as _, *}}, rust_connection::RustConnection};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct XError { pub(super) error: DesktopError, pub(super) connection: bool }
type Result<T> = std::result::Result<T, XError>;
impl From<DesktopError> for XError { fn from(error: DesktopError) -> Self { Self { error, connection: false } } }
fn internal(e: impl std::fmt::Display) -> XError { (ErrorCode::Internal, e.to_string()).into() }
fn invalid(e: &str) -> XError { (ErrorCode::Invalid, e.into()).into() }
fn connection(e: x11rb::errors::ConnectionError) -> XError {
    // These are also returned before a request is sent on a healthy RustConnection.
    let lost = !matches!(e, x11rb::errors::ConnectionError::UnsupportedExtension | x11rb::errors::ConnectionError::MaximumRequestLengthExceeded);
    XError { error: (ErrorCode::Internal, e.to_string()), connection: lost }
}
fn reply(e: x11rb::errors::ReplyError) -> XError { match e { x11rb::errors::ReplyError::ConnectionError(e) => connection(e), other => internal(other) } }
fn reply_or_id(e: x11rb::errors::ReplyOrIdError) -> XError { match e { x11rb::errors::ReplyOrIdError::ConnectionError(e) => connection(e), other => internal(other) } }
pub(super) fn rootless_capture_error() -> DesktopError { (ErrorCode::Unsupported, "screen capture not supported on rootless Xwayland".into()) }

fn press_tracked(held: &mut Vec<(u8, u8)>, kind: u8, detail: u8,
    send: impl FnOnce(u8, u8) -> Result<()>,
) -> Result<()> {
    let inserted = !held.contains(&(kind + 1, detail));
    if inserted { held.push((kind + 1, detail)); }
    let result = send(kind, detail);
    if inserted && result.as_ref().is_err_and(|error| !error.connection) { held.pop(); }
    result
}
fn release_tracked(held: &mut Vec<(u8, u8)>, mut send: impl FnMut(u8, u8) -> Result<()>) -> Result<()> {
    let mut first = None;
    for index in (0..held.len()).rev() {
        let (kind, key) = held[index];
        match send(kind, key) {
            Ok(()) => { held.remove(index); }
            Err(error) => {
                if !error.connection { held.remove(index); }
                first.get_or_insert(error);
            }
        }
    }
    first.map_or(Ok(()), Err)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect { x: i32, y: i32, width: u32, height: u32 }
fn capture_rects(root: Rect, monitors: &[Rect]) -> Vec<Rect> {
    let mut result = Vec::new();
    for m in monitors {
        let x = m.x.max(root.x); let y = m.y.max(root.y);
        let right = (i64::from(m.x) + i64::from(m.width)).min(i64::from(root.x) + i64::from(root.width));
        let bottom = (i64::from(m.y) + i64::from(m.height)).min(i64::from(root.y) + i64::from(root.height));
        if right > i64::from(x) && bottom > i64::from(y) { result.push(Rect { x, y, width: (right - i64::from(x)) as u32, height: (bottom - i64::from(y)) as u32 }); }
    }
    if result.is_empty() && root.width > 0 && root.height > 0 { result.push(root); }
    result
}

pub(super) struct X11 {
    conn: std::sync::Arc<RustConnection<TimedStream>>,
    screen: usize,
    windows: Vec<u32>,
    held: Vec<(u8, u8)>,
    xwayland: bool,
    server_pid: Option<i32>,
}
#[derive(Debug)]
struct TimedStream {
    stream: x11rb::rust_connection::DefaultStream,
    dead: std::sync::atomic::AtomicBool,
    disconnected: std::sync::atomic::AtomicBool,
    deadline: std::sync::Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}
impl TimedStream {
    fn check(&self) -> std::io::Result<()> {
        use std::sync::atomic::Ordering;
        let expired = self.deadline.lock().unwrap_or_else(|e| e.into_inner())
            .is_some_and(|deadline| std::time::Instant::now() >= deadline);
        if expired { self.dead.store(true, Ordering::Relaxed); }
        if self.dead.load(Ordering::Relaxed) { return Err(std::io::ErrorKind::TimedOut.into()); }
        Ok(())
    }
}
impl x11rb::rust_connection::Stream for TimedStream {
    fn poll(&self, mode: x11rb::rust_connection::PollMode) -> std::io::Result<()> {
        use rustix::event::{poll, PollFd, PollFlags};
        use std::sync::atomic::Ordering;
        let mut flags = PollFlags::empty();
        if mode.readable() { flags |= PollFlags::IN; }
        if mode.writable() { flags |= PollFlags::OUT; }
        let mut fds = [PollFd::new(&self.stream, flags)];
        let deadline = self.deadline.lock().unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(|| std::time::Instant::now() + std::time::Duration::from_secs(2));
        loop {
            self.check()?;
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let timeout = rustix::event::Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) => { self.dead.store(true, Ordering::Relaxed); return Err(std::io::ErrorKind::TimedOut.into()); }
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => { self.disconnected.store(true, Ordering::Relaxed); return Err(error.into()); }
            }
        }
    }
    fn read(&self, buf: &mut [u8], fds: &mut Vec<x11rb::utils::RawFdContainer>) -> std::io::Result<usize> {
        self.check()?;
        let result = self.stream.read(buf, fds);
        if matches!(result, Ok(0)) || result.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::WouldBlock) {
            self.disconnected.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        result
    }
    fn write(&self, buf: &[u8], fds: &mut Vec<x11rb::utils::RawFdContainer>) -> std::io::Result<usize> {
        self.check()?;
        let result = self.stream.write(buf, fds);
        if result.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::WouldBlock) {
            self.disconnected.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        result
    }
}
fn remaining(deadline: std::time::Instant) -> std::io::Result<std::time::Duration> {
    deadline.checked_duration_since(std::time::Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| std::io::ErrorKind::TimedOut.into())
}

fn resolve(host: &str, port: u16, deadline: std::time::Instant) -> std::io::Result<Vec<std::net::SocketAddr>> {
    use std::{net::ToSocketAddrs, sync::atomic::{AtomicBool, Ordering}};
    static RESOLVING: AtomicBool = AtomicBool::new(false);
    if RESOLVING.swap(true, Ordering::AcqRel) { return Err(std::io::ErrorKind::TimedOut.into()); }
    struct Guard;
    impl Drop for Guard { fn drop(&mut self) { RESOLVING.store(false, Ordering::Release); } }
    let guard = Guard;
    let host = host.to_owned();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _guard = guard;
        let _ = send.send((host.as_str(), port).to_socket_addrs().map(|addrs| addrs.collect()));
    });
    receive.recv_timeout(remaining(deadline)?).map_err(|_| std::io::ErrorKind::TimedOut)?
}

fn peer_allowed(peer: u32, own: u32, own_display: bool) -> bool { own_display || peer == 0 || peer == own }

fn progress_deadline(now: std::time::Instant, current: std::time::Instant,
    cap: std::time::Instant) -> Option<std::time::Instant> {
    if now >= current || now >= cap { return None; }
    Some((now + std::time::Duration::from_secs(2)).min(cap))
}
fn input_cap(count: usize) -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(30)
        + std::time::Duration::from_millis(20).saturating_mul(count.min(u32::MAX as usize) as u32)
}
fn read_authority(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32).open(path)?;
    if !file.metadata()?.is_file() { return Err(std::io::ErrorKind::InvalidData.into()); }
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 { return Err(std::io::ErrorKind::InvalidData.into()); }
    Ok(bytes)
}

impl X11 {
    pub(super) fn connect(env: &super::discovery::DisplayEnv) -> Result<Self> {
        Self::connect_with_peer_uid(env, |uid| uid)
    }
    fn connect_with_peer_uid(env: &super::discovery::DisplayEnv, peer_uid: impl Fn(u32) -> u32) -> Result<Self> {
        use x11rb::{reexports::x11rb_protocol::parse_display::parse_display,
            rust_connection::DefaultStream};
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let deadline = std::sync::Arc::new(std::sync::Mutex::new(Some(until)));
        let display = env.display.as_deref().ok_or_else(|| XError::from((ErrorCode::NoScreen, "no screen".into())))?;
        let parsed = parse_display(Some(display)).map_err(internal)?;
        let screen = usize::from(parsed.screen);
        let authority = env.xauthority.clone().or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".Xauthority"))
        });
        let authority = authority.and_then(|path| read_authority(&path).ok());
        remaining(until).map_err(internal)?;
        let mut last_error = None;
        let server_pid = std::cell::Cell::new(None);
        for address in parsed.connect_instruction() {
            use x11rb::reexports::x11rb_protocol::parse_display::ConnectAddress;
            remaining(until).map_err(internal)?;
            let stream = match &address {
                ConnectAddress::Hostname(_, _) if !env.allow_tcp || parsed.host.is_empty() => continue,
                ConnectAddress::Hostname(host, port) => resolve(host, *port, until)
                    .and_then(|addrs| {
                        let mut last = std::io::Error::other("display unavailable");
                        for addr in addrs {
                            match std::net::TcpStream::connect_timeout(&addr, remaining(until)?) {
                                Ok(stream) => return Ok(stream),
                                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => return Err(error),
                                Err(error) => last = error,
                            }
                        }
                        Err(last)
                    }).and_then(DefaultStream::from_tcp_stream),
                ConnectAddress::Socket(path) => {
                    use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
                    let attempt = |addr: SocketAddrUnix| -> std::io::Result<_> {
                        let fd = socket_with(AddressFamily::UNIX, SocketType::STREAM,
                            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC, None)?;
                        match connect(&fd, &addr) {
                            Ok(()) => {
                                let peer = rustix::net::sockopt::socket_peercred(&fd)?;
                                if !peer_allowed(peer_uid(peer.uid.as_raw()), rustix::process::geteuid().as_raw(), env.own_display) {
                                    log_refusal(display, Some(parsed.display));
                                    return Err(std::io::ErrorKind::PermissionDenied.into());
                                }
                                server_pid.set(Some(peer.pid.as_raw_pid()));
                                DefaultStream::from_unix_stream(fd.into())
                            }
                            Err(rustix::io::Errno::AGAIN) => Err(std::io::ErrorKind::TimedOut.into()),
                            Err(error) => Err(error.into()),
                        }
                    };
                    let abstract_addr = SocketAddrUnix::new_abstract_name(path.as_bytes()).map_err(std::io::Error::from);
                    abstract_addr.and_then(attempt).or_else(|error| {
                        if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::PermissionDenied) {
                            return Err(error);
                        }
                        attempt(SocketAddrUnix::new(path).map_err(std::io::Error::from)?)
                    })
                }
                _ => DefaultStream::connect(&address),
            };
            match stream {
                Ok((stream, (family, host))) => {
                    let auth = authority.as_ref().and_then(|bytes| {
                        parse_xauthority(bytes, parsed.display, family, &host)
                    }).unwrap_or_default();
                    let stream = TimedStream {
                        stream, dead: Default::default(), disconnected: Default::default(), deadline: deadline.clone(),
                    };
                    let conn = RustConnection::connect_to_stream_with_auth_info(
                        stream, screen, auth.0, auth.1,
                    ).map_err(|error| { log_refusal(display, None); internal(error) })?;
                    let xwayland = conn.query_extension(b"XWAYLAND").map_err(connection)?
                        .reply().map_err(reply)?.present;
                    *deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    return Ok(Self {
                        conn: std::sync::Arc::new(conn), screen, windows: Vec::new(),
                        held: Vec::new(), xwayland, server_pid: server_pid.get(),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(internal(error));
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(internal(last_error.map(|e| e.to_string()).unwrap_or_else(|| "display unavailable".into())))
    }
    fn start_deadline(&self, limit: std::time::Duration) -> Result<()> {
        self.conn.stream().check().map_err(|error| XError {
            error: (ErrorCode::Internal, error.to_string()), connection: true,
        })?;
        *self.conn.stream().deadline.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now() + limit);
        Ok(())
    }
    fn finish_deadline<T>(&self, result: Result<T>) -> Result<T> {
        let check = self.conn.stream().check().map_err(|error| XError {
            error: (ErrorCode::Internal, error.to_string()), connection: true,
        });
        *self.conn.stream().deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        check?;
        result
    }
    pub(super) fn bounded<T>(
        &mut self, limit: std::time::Duration, f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.start_deadline(limit)?;
        let result = f(self);
        self.finish_deadline(result)
    }
    fn progress(&self, cap: std::time::Instant) -> Result<()> {
        let stream = self.conn.stream();
        let mut deadline = stream.deadline.lock().unwrap_or_else(|e| e.into_inner());
        let next = deadline.and_then(|current| progress_deadline(std::time::Instant::now(), current, cap));
        if !stream.dead.load(std::sync::atomic::Ordering::Relaxed) && next.is_some() {
            *deadline = next;
            return Ok(());
        }
        stream.dead.store(true, std::sync::atomic::Ordering::Relaxed);
        Err(XError { error: (ErrorCode::Internal, "input timed out".into()), connection: true })
    }
    pub(super) fn launch_snapshot(&self) -> Result<Vec<u32>> {
        client_windows(&self.conn, self.root().root)
    }
    pub(super) fn launch_watch(
        env: super::discovery::DisplayEnv, before: Vec<u32>, program: String,
        child: std::process::Child,
    ) -> Box<dyn super::LaunchWatch> {
        let pid = child.id();
        let (send, receive) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        std::thread::spawn(move || {
            let result = X11::connect(&env).and_then(|mut x11| {
                x11.bounded(std::time::Duration::from_secs(2), |x11| {
                    let window_atom = atom(&x11.conn, b"_NET_ACTIVE_WINDOW")?;
                    let supported = atom(&x11.conn, b"_NET_SUPPORTED")?;
                    let value = property(
                        &x11.conn, x11.root().root, supported, AtomEnum::ATOM.into(),
                    )?;
                    let managed = value.value32().is_some_and(|mut v| v.any(|v| v == window_atom));
                    Ok(X11LaunchWatch { conn: x11.conn.clone(), root: x11.root().root,
                        before, program, pid, pids: vec![pid], window_atom, managed, started,
                        child })
                })
            }).map_err(|error| error.error);
            let _ = send.send(result);
        });
        Box::new(PendingLaunchWatch { receive, watch: None })
    }
    pub(super) fn server_pid(&self) -> Option<i32> { self.server_pid }
    pub(super) fn is_xwayland(&self) -> bool { self.xwayland }
    #[cfg(test)]
    pub(super) fn border_window_count(&self) -> usize { self.windows.len() }
    fn root(&self) -> &x11rb::protocol::xproto::Screen { &self.conn.setup().roots[self.screen] }
    fn monitors(&self) -> Result<Vec<x11rb::protocol::randr::MonitorInfo>> {
        let mut monitors = self.conn.randr_get_monitors(self.root().root, true).map_err(connection)?.reply().map_err(reply)?.monitors;
        monitors.retain(|m| m.width > 0 && m.height > 0);
        monitors.sort_by_key(|m| !m.primary);
        Ok(monitors)
    }
    fn capture_rects(&self) -> Result<Vec<Rect>> {
        let geometry = self.conn.get_geometry(self.root().root).map_err(connection)?.reply().map_err(reply)?;
        let root = Rect { x: 0, y: 0, width: geometry.width.into(), height: geometry.height.into() };
        let monitors: Vec<_> = match self.monitors() { Ok(monitors) => monitors, Err(e) if e.connection => return Err(e), Err(_) => Vec::new() }.into_iter().map(|m| Rect { x: m.x.into(), y: m.y.into(), width: m.width.into(), height: m.height.into() }).collect();
        Ok(capture_rects(root, &monitors))
    }
    pub(super) fn screen(&self) -> Option<Screen> {
        self.start_deadline(std::time::Duration::from_secs(2)).ok()?;
        let result = self.capture_rects().and_then(|rects| {
            let m = rects.into_iter().next().ok_or_else(|| internal("screen unavailable"))?;
            Ok(Screen { width: m.width, height: m.height, color: "rgba".into(), fps_max: 30 })
        });
        let result = self.finish_deadline(result);
        if result.as_ref().is_err_and(|error| error.connection) {
            self.conn.stream().disconnected.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        result.ok()
    }
    pub(super) fn timed_out(&self) -> bool { self.conn.stream().dead.load(std::sync::atomic::Ordering::Relaxed) }
    pub(super) fn is_dead(&self) -> bool {
        self.timed_out() || self.conn.stream().disconnected.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub(super) fn screenshot(&self, display: u32, max: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
        if self.xwayland { return Err(rootless_capture_error().into()); }
        let monitors = self.capture_rects()?;
        let m = monitors.get(display as usize).ok_or_else(|| invalid("invalid display"))?;
        let reply = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root().root, m.x.try_into().map_err(internal)?, m.y.try_into().map_err(internal)?, m.width.try_into().map_err(internal)?, m.height.try_into().map_err(internal)?, u32::MAX).map_err(connection)?.reply().map_err(reply)?;
        let root = self.root();
        let visual = root.allowed_depths.iter().flat_map(|d| &d.visuals).find(|v| v.visual_id == root.root_visual).ok_or_else(|| internal("root visual unavailable"))?;
        if reply.depth != root.root_depth { return Err(internal("unexpected X11 image depth")); }
        let format = self.conn.setup().pixmap_formats.iter().find(|f| f.depth == root.root_depth).ok_or_else(|| internal("pixel format unavailable"))?;
        let image = x11_pixels(&reply.data, m.width.into(), m.height.into(), format.bits_per_pixel, format.scanline_pad, self.conn.setup().image_byte_order == ImageOrder::MSB_FIRST, (visual.red_mask, visual.green_mask, visual.blue_mask)).ok_or_else(|| internal("invalid X11 image"))?;
        encode_screenshot(&image, max).map_err(Into::into)
    }
    fn fake(&self, event: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.conn.xtest_fake_input(event, detail, 0, self.root().root, x, y, 0).map_err(connection)?.check().map_err(reply)
    }
    fn press(&mut self, kind: u8, detail: u8) -> Result<()> {
        let mut held = std::mem::take(&mut self.held);
        let result = press_tracked(&mut held, kind, detail, |kind, key| self.fake(kind, key, 0, 0));
        self.held = held;
        result
    }
    fn release(&mut self, kind: u8, detail: u8) -> Result<()> { self.fake(kind, detail, 0, 0)?; if let Some(i) = self.held.iter().rposition(|v| *v == (kind, detail)) { self.held.remove(i); } Ok(()) }
    #[cfg(test)]
    pub(super) fn hold_test_key(&mut self, key: u8) -> Result<()> {
        self.bounded(std::time::Duration::from_secs(2), |x11| x11.press(KEY_PRESS_EVENT, key))
    }
    fn keycode(&self, sym: u32) -> Result<(u8, bool)> {
        let setup = self.conn.setup();
        let count = setup.max_keycode - setup.min_keycode + 1;
        let mapping = self.conn.get_keyboard_mapping(setup.min_keycode, count).map_err(connection)?.reply().map_err(reply)?;
        let per = usize::from(mapping.keysyms_per_keycode);
        if per == 0 { return Err(invalid("key mapping unavailable")); }
        for (index, syms) in mapping.keysyms.chunks(per).enumerate() {
            if syms.first() == Some(&sym) { return Ok((setup.min_keycode + index as u8, false)); }
            if syms.get(1) == Some(&sym) { return Ok((setup.min_keycode + index as u8, true)); }
        }
        Err(invalid("unmappable key"))
    }
    pub(super) fn pointer_move(&self, x: i32, y: i32) -> Result<()> { self.fake(MOTION_NOTIFY_EVENT, 0, x.try_into().map_err(|_| invalid("invalid pointer position"))?, y.try_into().map_err(|_| invalid("invalid pointer position"))?) }
    pub(super) fn click(&mut self, button: DesktopButton, count: u32) -> Result<()> {
        let b = match button { DesktopButton::Left => 1, DesktopButton::Middle => 2, DesktopButton::Right => 3, _ => return Err(invalid("invalid button")) };
        let cap = input_cap(count as usize);
        for _ in 0..count {
            self.press(BUTTON_PRESS_EVENT, b)?;
            self.release(BUTTON_RELEASE_EVENT, b)?;
            self.progress(cap)?;
        }
        Ok(())
    }
    pub(super) fn scroll(&mut self, x: i32, y: i32) -> Result<()> {
        let cap = input_cap(x.unsigned_abs() as usize + y.unsigned_abs() as usize);
        for (delta, positive, negative) in [(x, 7, 6), (y, 4, 5)] {
            for _ in 0..delta.unsigned_abs() {
                let b = if delta > 0 { positive } else { negative };
                self.press(BUTTON_PRESS_EVENT, b)?;
                self.release(BUTTON_RELEASE_EVENT, b)?;
                self.progress(cap)?;
            }
        }
        Ok(())
    }
    pub(super) fn key(&mut self, name: &str, mods: &[DesktopModifier]) -> Result<()> {
        let (key, shift) = self.keycode(x11_keysym(name).ok_or_else(|| invalid("invalid key"))?)?;
        let mut keys = Vec::new();
        for m in mods { let sym = match m { DesktopModifier::Shift => 0xffe1, DesktopModifier::Control => 0xffe3, DesktopModifier::Alt => 0xffe9, DesktopModifier::Meta => 0xffeb, _ => return Err(invalid("invalid modifier")) }; keys.push(self.keycode(sym)?.0); }
        if shift && !mods.contains(&DesktopModifier::Shift) { keys.push(self.keycode(0xffe1)?.0); }
        let result = (|| { for &m in &keys { self.press(KEY_PRESS_EVENT, m)?; } self.press(KEY_PRESS_EVENT, key)?; self.release(KEY_RELEASE_EVENT, key)?; for &m in keys.iter().rev() { self.release(KEY_RELEASE_EVENT, m)?; } Ok(()) })();
        if result.is_err() { let _ = self.release_all(); } result
    }
    pub(super) fn type_text(&mut self, text: &str) -> Result<()> {
        let cap = input_cap(text.chars().count());
        for c in text.chars() {
            self.key(&c.to_string(), &[])?;
            self.progress(cap)?;
        }
        Ok(())
    }
    pub(super) fn has_held(&self) -> bool { !self.held.is_empty() }
    pub(super) fn take_held(&mut self) -> Vec<(u8, u8)> { std::mem::take(&mut self.held) }
    pub(super) fn set_held(&mut self, held: Vec<(u8, u8)>) { self.held = held; }
    pub(super) fn release_all(&mut self) -> Result<()> {
        let mut held = std::mem::take(&mut self.held);
        let result = release_tracked(&mut held, |kind, key| self.fake(kind, key, 0, 0));
        self.held = held;
        result
    }
    pub(super) fn border(&mut self, show: bool) -> Result<()> {
        for w in self.windows.drain(..) { let _ = self.conn.destroy_window(w); }
        if !show { return self.conn.flush().map_err(connection); }
        let monitors = self.monitors()?;
        let result = (|| {
            for m in monitors { for (x,y,w,h) in frame_bars(m.x.into(),m.y.into(),m.width.into(),m.height.into()) {
                if w == 0 || h == 0 { continue; }
                let id = self.conn.generate_id().map_err(reply_or_id)?;
                self.conn.create_window(self.root().root_depth, id, self.root().root, x.try_into().map_err(internal)?, y.try_into().map_err(internal)?, w.try_into().map_err(internal)?, h.try_into().map_err(internal)?, 0, WindowClass::INPUT_OUTPUT, self.root().root_visual, &CreateWindowAux::new().background_pixel(0x8b5cf6).override_redirect(1)).map_err(connection)?.check().map_err(reply)?;
                self.windows.push(id);
                self.conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[]).map_err(connection)?.check().map_err(reply)?;
                self.conn.map_window(id).map_err(connection)?.check().map_err(reply)?;
            }}
            self.conn.flush().map_err(connection)
        })();
        if result.is_err() { let _ = self.border(false); } result
    }
}
impl Drop for X11 {
    fn drop(&mut self) {
        let _ = self.bounded(std::time::Duration::from_secs(2), |this| {
            let _ = this.release_all();
            this.border(false)
        });
    }
}

fn log_refusal(display: &str, owner_differs: Option<u16>) {
    static LOGGED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<(String, bool)>>> =
        std::sync::OnceLock::new();
    let mut logged = LOGGED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if logged.insert((display.to_owned(), owner_differs.is_some())) {
        if let Some(number) = owner_differs { eprintln!("desktop: display {number} refused: owner differs"); }
        else { eprintln!("desktop: display refused the connection"); }
    }
}

fn parse_xauthority(mut data: &[u8], display: u16,
    peer_family: x11rb::reexports::x11rb_protocol::xauth::Family, host: &[u8],
) -> Option<(Vec<u8>, Vec<u8>)> {
    fn word(data: &mut &[u8]) -> Option<u16> {
        let bytes = data.get(..2)?;
        *data = &data[2..];
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }
    fn field<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
        let size = usize::from(word(data)?);
        let value = data.get(..size)?;
        *data = &data[size..];
        Some(value)
    }
    let number = display.to_string();
    let mut selected = None;
    let mut exact = false;
    while !data.is_empty() {
        let family = word(&mut data)?;
        let address = field(&mut data)?;
        let entry_display = field(&mut data)?;
        let name = field(&mut data)?;
        let cookie = field(&mut data)?;
        if (family == 65535 || (peer_family == family.into() && address == host))
            && (entry_display.is_empty() || entry_display == number.as_bytes())
            && name == b"MIT-MAGIC-COOKIE-1"
            && (selected.is_none() || (!exact && !entry_display.is_empty()))
        {
            exact = !entry_display.is_empty();
            selected = Some((name.to_vec(), cookie.to_vec()));
        }
    }
    selected
}

type SharedConnection = std::sync::Arc<RustConnection<TimedStream>>;

fn atom(conn: &SharedConnection, name: &[u8]) -> Result<u32> {
    Ok(conn.intern_atom(false, name).map_err(connection)?.reply().map_err(reply)?.atom)
}

fn property(
    conn: &SharedConnection, window: u32, property: u32, kind: u32,
) -> Result<GetPropertyReply> {
    conn.get_property(false, window, property, kind, 0, u32::MAX)
        .map_err(connection)?.reply().map_err(reply)
}

fn client_windows(conn: &SharedConnection, root: u32) -> Result<Vec<u32>> {
    for name in [b"_NET_CLIENT_LIST_STACKING".as_slice(), b"_NET_CLIENT_LIST"] {
        let list = atom(conn, name)?;
        let result = property(conn, root, list, AtomEnum::WINDOW.into())?;
        if result.type_ != u32::from(AtomEnum::NONE) {
            return Ok(result.value32().map(|values| values.collect()).unwrap_or_default());
        }
    }
    Ok(conn.query_tree(root).map_err(connection)?.reply().map_err(reply)?.children)
}

fn descendants(root: u32, known: &mut Vec<u32>) {
    let Ok(entries) = std::fs::read_dir("/proc") else { return };
    let mut processes = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        let Some(tail) = stat.rsplit_once(')').map(|(_, tail)| tail) else { continue };
        let Some(parent) = tail.split_whitespace().nth(1).and_then(|value| value.parse().ok())
            else { continue };
        processes.push((pid, parent));
    }
    if !known.contains(&root) { known.push(root); }
    loop {
        let count = known.len();
        for &(pid, parent) in &processes {
            if known.contains(&parent) && !known.contains(&pid) { known.push(pid); }
        }
        if count == known.len() { break; }
    }
}

struct PendingLaunchWatch {
    receive: std::sync::mpsc::Receiver<super::Result<X11LaunchWatch>>,
    watch: Option<X11LaunchWatch>,
}
impl super::LaunchWatch for PendingLaunchWatch {
    fn poll(&mut self, last: bool) -> super::Result<Option<isize>> {
        if self.watch.is_none() {
            self.watch = Some(self.receive.recv()
                .map_err(|e| (ErrorCode::Internal, e.to_string()))??);
        }
        self.watch.as_mut().unwrap().poll(last)
    }
    fn focus(&mut self, window: isize) -> super::Result<()> {
        self.watch.as_mut().unwrap().focus(window)
    }
    fn front(&mut self, window: isize) -> super::Result<bool> {
        self.watch.as_mut().unwrap().front(window)
    }
}
struct X11LaunchWatch {
    conn: SharedConnection,
    window_atom: u32,
    managed: bool,
    started: std::time::Instant,
    child: std::process::Child,
    root: u32,
    before: Vec<u32>,
    program: String,
    pid: u32,
    pids: Vec<u32>,
}
impl super::LaunchWatch for X11LaunchWatch {
    fn poll(&mut self, last: bool) -> super::Result<Option<isize>> {
        descendants(self.pid, &mut self.pids);
        let deadline = self.conn.stream().deadline.clone();
        *deadline.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
        let result = (|| -> super::Result<Option<isize>> {
            let windows = client_windows(&self.conn, self.root).map_err(|e| e.error)?;
            let pid_atom = atom(&self.conn, b"_NET_WM_PID").map_err(|e| e.error)?;
            let mut candidates = Vec::new();
            for window in windows {
                let attrs = match self.conn.get_window_attributes(window)
                    .map_err(connection).map_err(|e| e.error)?.reply() {
                    Ok(attrs) => attrs,
                    Err(_) => continue,
                };
                if attrs.map_state != MapState::VIEWABLE { continue; }
                let pid = property(&self.conn, window, pid_atom, AtomEnum::CARDINAL.into())
                    .ok().and_then(|value| value.value32().and_then(|mut values| values.next()));
                let class = property(
                    &self.conn, window, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into(),
                ).ok().map(|value| String::from_utf8_lossy(&value.value).into_owned())
                    .unwrap_or_default();
                candidates.push(LaunchCandidate { window, pid, class });
            }
            let status = self.child.try_wait().map_err(|e| (ErrorCode::Internal, e.to_string()))?;
            let reuse = super::reuse_allowed(last, status.is_some_and(|s| s.success()),
                self.started.elapsed());
            let found = choose_launch_candidate_with_reuse(
                &self.before, &candidates, &self.pids, &self.program, last, reuse);
            let found = found.filter(|w| status.is_none_or(|s| s.success())
                || !self.before.contains(w));
            if found.is_none() {
                if let Some(error) = status.and_then(|s| super::launch_failure(last, s)) {
                    return Err(error);
                }
            }
            Ok(found.map(|window| window as isize))
        })();
        let check = self.conn.stream().check().map_err(|e| (ErrorCode::Internal, e.to_string()));
        *deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        check?;
        result
    }
    fn focus(&mut self, window: isize) -> super::Result<()> {
        let stream = self.conn.stream();
        *stream.deadline.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(100));
        let result = (|| -> Result<()> {
            let window = window as u32;
            focus_route(self.managed, &self.conn, |conn| {
                let event = ClientMessageEvent::new(32, window, self.window_atom, [2, 0, 0, 0, 0]);
                conn.send_event(false, self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event)
                    .map_err(connection)?.ignore_error();
                Ok(())
            }, |conn| {
                conn.map_window(window).map_err(connection)?.ignore_error();
                conn.configure_window(
                    window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
                ).map_err(connection)?.ignore_error();
                conn.set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME)
                    .map_err(connection)?.ignore_error();
                Ok(())
            })?;
            self.conn.flush().map_err(connection)
        })();
        *stream.deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        result.map_err(|e| e.error)
    }
    fn front(&mut self, window: isize) -> super::Result<bool> {
        let stream = self.conn.stream();
        *stream.deadline.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(100));
        let result = (|| -> Result<bool> {
            let window = window as u32;
            let attrs = self.conn.get_window_attributes(window).map_err(connection)?
                .reply().map_err(reply);
            if attrs.is_err() { return Ok(false); }
            if self.managed {
                let value = property(
                    &self.conn, self.root, self.window_atom, AtomEnum::WINDOW.into(),
                )?;
                Ok(value.value32().and_then(|mut values| values.next()) == Some(window))
            } else {
                Ok(self.conn.get_input_focus().map_err(connection)?.reply().map_err(reply)?.focus
                    == window)
            }
        })();
        *stream.deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
        result.map_err(|e| e.error)
    }
}

fn focus_route<T>(managed: bool, calls: &T, activate: impl FnOnce(&T) -> Result<()>,
    fallback: impl FnOnce(&T) -> Result<()>) -> Result<()> {
    if managed { activate(calls) } else { fallback(calls) }
}

#[derive(Clone, Debug)]
struct LaunchCandidate {
    window: u32,
    pid: Option<u32>,
    class: String,
}

fn choose_launch_candidate_with_reuse(
    before: &[u32], candidates: &[LaunchCandidate], pids: &[u32], program: &str,
    last: bool, reuse: bool,
) -> Option<u32> {
    let new: Vec<_> = candidates.iter().filter(|item| !before.contains(&item.window)).collect();
    if let Some(item) = new.iter().find(|item| item.pid.is_some_and(|pid| pids.contains(&pid))) {
        return Some(item.window);
    }
    let name = program.rsplit('/').next().unwrap_or(program);
    if let Some(item) = new.iter().find(|item| {
        item.class.split('\0').any(|class| class.eq_ignore_ascii_case(name))
    }) {
        return Some(item.window);
    }
    if !new.is_empty() { return if last && new.len() == 1 { Some(new[0].window) } else { None }; }
    candidates.iter().rev().find(|item| {
        item.pid.is_some_and(|pid| pids.contains(&pid))
            || (reuse && item.class.split('\0').any(|class| class.eq_ignore_ascii_case(name)))
    }).map(|item| item.window)
}

#[cfg(test)]
fn choose_launch_candidate(
    before: &[u32], candidates: &[LaunchCandidate], pids: &[u32], program: &str, last: bool,
) -> Option<u32> {
    choose_launch_candidate_with_reuse(before, candidates, pids, program, last, last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_server_focus_does_not_block_close() {
        use super::super::{DesktopSessions, Fake, LaunchWatch};
        use nova_proto::{DesktopClose, DesktopCloseReason, DesktopLaunch, DesktopOpen, Message};
        use std::{io::{Read, Write}, net::TcpListener, sync::{mpsc, Arc, Mutex}, time::Duration};
        use x11rb::{protocol::xproto::{QueryExtensionReply, Screen, Setup},
            reexports::x11rb_protocol::x11_utils::Serialize};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(port > 6000);
        let (stop, stopped) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut hello = [0; 12];
            socket.read_exact(&mut hello).unwrap();
            let name = u16::from_le_bytes([hello[6], hello[7]]) as usize;
            let data = u16::from_le_bytes([hello[8], hello[9]]) as usize;
            let mut auth = vec![0; name.div_ceil(4) * 4 + data.div_ceil(4) * 4];
            socket.read_exact(&mut auth).unwrap();
            let mut setup = Setup { status: 1, protocol_major_version: 11,
                resource_id_base: 0x100000, resource_id_mask: 0xfffff,
                maximum_request_length: u16::MAX,
                roots: vec![Screen { root: 1, root_depth: 24, width_in_pixels: 640,
                    height_in_pixels: 480, ..Default::default() }], ..Default::default() };
            setup.length = ((setup.serialize().len() - 8) / 4) as u16;
            socket.write_all(&setup.serialize()).unwrap();
            let mut header = [0; 4];
            socket.read_exact(&mut header).unwrap();
            let len = u16::from_le_bytes([header[2], header[3]]) as usize * 4;
            let mut request = vec![0; len - 4];
            socket.read_exact(&mut request).unwrap();
            let mut reply = QueryExtensionReply { sequence: 1, ..Default::default() }
                .serialize().to_vec();
            reply.resize(32, 0);
            socket.write_all(&reply).unwrap();
            stopped.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(format!("127.0.0.1:{}", port - 6000)), allow_tcp: true,
            xauthority: Some(dir.path().join("missing")), ..Default::default()
        };
        let x11 = X11::connect(&env).unwrap();
        let child = std::process::Command::new("/bin/true").spawn().unwrap();
        let mut watch = X11LaunchWatch { conn: x11.conn.clone(), root: 1, window_atom: 2,
            managed: true, before: vec![], program: String::new(), pid: child.id(), pids: vec![],
            started: std::time::Instant::now(), child };
        let mut sessions = DesktopSessions::new(Box::new(Fake::default()));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        let wait = sessions.launch_begin(&DesktopLaunch {
            session: "old".into(), program: "app".into(), args: vec![],
        }).unwrap();
        let sessions = Arc::new(Mutex::new(sessions));
        let shared = sessions.clone();
        let (started, focus_started) = mpsc::channel();
        let focus = std::thread::spawn(move || {
            let desktop = shared.lock().unwrap();
            desktop.launch_check(&wait).unwrap();
            started.send(()).unwrap();
            let start = std::time::Instant::now();
            watch.focus(42).unwrap();
            assert!(start.elapsed() < Duration::from_millis(300));
            drop(desktop);
            let start = std::time::Instant::now();
            assert!(watch.poll(false).is_err());
            assert!(start.elapsed() < Duration::from_millis(800));
        });
        focus_started.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = std::time::Instant::now();
        sessions.lock().unwrap().dispatch(Message::DesktopClose(DesktopClose {
            session: "old".into(), reason: DesktopCloseReason::EmergencyStop,
        })).unwrap();
        assert!(start.elapsed() < Duration::from_millis(300));
        focus.join().unwrap();
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn launch_candidate_prefers_pid_then_class_then_unique_last() {
        let candidates = vec![
            LaunchCandidate { window: 1, pid: Some(5), class: "other".into() },
            LaunchCandidate { window: 2, pid: None, class: "Editor".into() },
            LaunchCandidate { window: 3, pid: Some(7), class: "other".into() },
        ];
        assert_eq!(choose_launch_candidate(&[1], &candidates, &[7], "editor", false), Some(3));
        assert_eq!(choose_launch_candidate(&[1], &candidates, &[8], "editor", false), Some(2));
        assert_eq!(choose_launch_candidate(&[1, 2], &candidates, &[8], "missing", false), None);
        assert_eq!(choose_launch_candidate(&[1, 2], &candidates, &[8], "missing", true), Some(3));
        assert_eq!(choose_launch_candidate(&[1], &candidates, &[8], "missing", true), None);
    }

    #[test]
    fn exited_child_status_is_reaped() {
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(child.try_wait().unwrap().unwrap().success());
    }

    #[test]
    fn launch_candidate_reuses_topmost_matching_window_only_when_allowed() {
        let old = vec![
            LaunchCandidate { window: 1, pid: Some(5), class: "Editor\0Editor".into() },
            LaunchCandidate { window: 2, pid: Some(7), class: "other".into() },
            LaunchCandidate { window: 3, pid: Some(8), class: "editor".into() },
        ];
        assert_eq!(choose_launch_candidate(&[1, 2, 3], &old, &[7], "editor", false), Some(2));
        assert_eq!(choose_launch_candidate(&[1, 2, 3], &old, &[7], "editor", true), Some(3));
        assert_eq!(choose_launch_candidate(&[1, 2, 3], &old, &[7], "missing", true), Some(2));
        assert_eq!(choose_launch_candidate(&[1, 2, 3], &old, &[9], "missing", true), None);
        let mut with_new = old.clone();
        with_new.push(LaunchCandidate { window: 4, pid: Some(9), class: "new".into() });
        assert_eq!(choose_launch_candidate(&[1, 2, 3], &with_new, &[9], "editor", true), Some(4));
        assert_eq!(choose_launch_candidate_with_reuse(
            &[1, 2, 3], &old, &[7], "editor", false, false), Some(2));
        assert_eq!(choose_launch_candidate_with_reuse(
            &[1, 2, 3], &old, &[], "editor", true, false), None);
        assert_eq!(choose_launch_candidate_with_reuse(
            &[1, 2, 3], &old, &[7], "editor", false, true), Some(3));
        assert_eq!(choose_launch_candidate_with_reuse(
            &[1, 2, 3], &with_new, &[9], "editor", false, true), Some(4));
    }

    #[test]
    fn launch_focus_selects_route() {
        for managed in [false, true] {
            let calls = std::cell::RefCell::new(Vec::new());
            focus_route(managed, &calls, |calls| {
                calls.borrow_mut().push("activate");
                Ok(())
            }, |calls| {
                calls.borrow_mut().push("fallback");
                Ok(())
            }).unwrap();
            assert_eq!(*calls.borrow(), [if managed { "activate" } else { "fallback" }]);
        }
    }
    fn xvfb_connection() -> X11 {
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").expect("private Xvfb DISPLAY required")),
            ..Default::default()
        };
        X11::connect(&env).unwrap()
    }

    fn xvfb_window(x11: &X11) -> u32 {
        let window = x11.conn.generate_id().unwrap();
        x11.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT, window, x11.root().root, 10, 10, 100, 100, 0,
            WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new(),
        ).unwrap().check().unwrap();
        x11.conn.map_window(window).unwrap().check().unwrap();
        window
    }

    #[test]
    #[ignore = "requires private Xvfb without a window manager"]
    fn xvfb_launch_later_window_is_front_and_focused() {
        let x11 = xvfb_connection();
        let first = xvfb_window(&x11);
        let before = x11.launch_snapshot().unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").unwrap()), ..Default::default()
        };
        let child = std::process::Command::new("/bin/true").spawn().unwrap();
        let mut watch = X11::launch_watch(env, before, "not-a-real-program".into(), child);
        let second = xvfb_window(&x11);
        assert_eq!(watch.poll(true).unwrap(), Some(second as isize));
        watch.focus(second as isize).unwrap();
        assert!(watch.front(second as isize).unwrap());
        let children = x11.conn.query_tree(x11.root().root).unwrap().reply().unwrap().children;
        assert!(children.iter().position(|window| *window == second).unwrap()
            > children.iter().position(|window| *window == first).unwrap());
        assert_eq!(x11.conn.get_input_focus().unwrap().reply().unwrap().focus, second);
        x11.conn.destroy_window(second).unwrap().check().unwrap();
        x11.conn.destroy_window(first).unwrap().check().unwrap();
    }

    #[test]
    #[ignore = "requires private Xvfb without a window manager"]
    fn xvfb_exited_launch_reuses_existing_window() {
        use x11rb::wrapper::ConnectionExt as _;
        let x11 = xvfb_connection();
        let window = xvfb_window(&x11);
        x11.conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS,
            AtomEnum::STRING, b"true\0True\0").unwrap().check().unwrap();
        let cover = xvfb_window(&x11);
        x11.conn.set_input_focus(InputFocus::POINTER_ROOT, cover, x11rb::CURRENT_TIME)
            .unwrap().check().unwrap();
        let before = x11.launch_snapshot().unwrap();
        let child = std::process::Command::new("/bin/true").spawn().unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").unwrap()), ..Default::default()
        };
        let start = std::time::Instant::now();
        let mut watch = X11::launch_watch(env, before, "/bin/true".into(), child);
        let found = loop {
            if let Some(window) = watch.poll(false).unwrap() { break window; }
            assert!(start.elapsed() < std::time::Duration::from_secs(3));
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(start.elapsed() >= std::time::Duration::from_millis(700));
        assert_eq!(found, window as isize);
        watch.focus(found).unwrap();
        assert!(watch.front(found).unwrap());
        assert_eq!(x11.conn.get_input_focus().unwrap().reply().unwrap().focus, window);
        x11.conn.destroy_window(cover).unwrap().check().unwrap();
        x11.conn.destroy_window(window).unwrap().check().unwrap();
    }

    #[test]
    #[ignore = "requires private Xvfb without a window manager"]
    fn xvfb_failed_launch_does_not_reuse_window() {
        use x11rb::wrapper::ConnectionExt as _;
        let x11 = xvfb_connection();
        let window = xvfb_window(&x11);
        x11.conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS,
            AtomEnum::STRING, b"false\0False\0").unwrap().check().unwrap();
        let cover = xvfb_window(&x11);
        x11.conn.set_input_focus(InputFocus::POINTER_ROOT, cover, x11rb::CURRENT_TIME)
            .unwrap().check().unwrap();
        let before = x11.launch_snapshot().unwrap();
        let mut child = std::process::Command::new("/bin/false").spawn().unwrap();
        while child.try_wait().unwrap().is_none() { std::thread::yield_now(); }
        let pid_atom = atom(&x11.conn, b"_NET_WM_PID").unwrap();
        x11.conn.change_property32(PropMode::REPLACE, window, pid_atom, AtomEnum::CARDINAL,
            &[child.id()]).unwrap().check().unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").unwrap()), ..Default::default()
        };
        let start = std::time::Instant::now();
        let mut watch = X11::launch_watch(env, before, "/bin/false".into(), child);
        let error = loop {
            match watch.poll(start.elapsed() >= std::time::Duration::from_secs(6)) {
                Ok(None) => {},
                Err(error) => break error,
                Ok(Some(_)) => panic!("reused a window after failure"),
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(8));
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(error.1, "application started but no window was verified in front \
            (the program ended with code 1)");
        assert_eq!(x11.conn.get_input_focus().unwrap().reply().unwrap().focus, cover);
        x11.conn.destroy_window(cover).unwrap().check().unwrap();
        x11.conn.destroy_window(window).unwrap().check().unwrap();
    }

    #[test]
    #[ignore = "requires private Xvfb without a window manager"]
    fn xvfb_window_disappears_during_raise() {
        let x11 = xvfb_connection();
        let before = x11.launch_snapshot().unwrap();
        let window = xvfb_window(&x11);
        let env = super::super::discovery::DisplayEnv {
            display: Some(std::env::var("DISPLAY").unwrap()), ..Default::default()
        };
        let child = std::process::Command::new("/bin/true").spawn().unwrap();
        let mut watch = X11::launch_watch(env, before, "missing".into(), child);
        assert_eq!(watch.poll(true).unwrap(), Some(window as isize));
        x11.conn.destroy_window(window).unwrap().check().unwrap();
        watch.focus(window as isize).unwrap();
        assert!(!watch.front(window as isize).unwrap());
    }

    #[test]
    fn xauthority_selects_display_and_rejects_bad_entries() {
        fn parse_xauthority(data: &[u8], display: u16, host: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
            super::parse_xauthority(data, display, 256u16.into(), host)
        }
        fn entry(family: u16, address: &[u8], number: &[u8], cookie: &[u8]) -> Vec<u8> {
            let mut out = family.to_be_bytes().to_vec();
            for field in [address, number, b"MIT-MAGIC-COOKIE-1", cookie] {
                out.extend_from_slice(&(field.len() as u16).to_be_bytes());
                out.extend_from_slice(field);
            }
            out
        }
        let mut data = entry(256, b"host", b"1", b"wrong");
        data.extend(entry(42, b"host", b"2", b"unknown"));
        data.extend(entry(256, b"other", b"2", b"other"));
        data.extend(entry(256, b"host", b"2", b"right"));
        assert_eq!(parse_xauthority(&data, 2, b"host").unwrap().1, b"right");
        assert_eq!(parse_xauthority(&data, 3, b"host"), None);
        assert_eq!(parse_xauthority(&data[..data.len() - 1], 2, b"host"), None);
        let empty = entry(256, b"host", b"", b"empty");
        assert_eq!(parse_xauthority(&empty, 2, b"host").unwrap().1, b"empty");
        let mut both = empty;
        both.extend(entry(256, b"host", b"2", b"exact"));
        assert_eq!(parse_xauthority(&both, 2, b"host").unwrap().1, b"exact");
        let internet = entry(0, &[192, 0, 2, 1], b"2", b"inet");
        assert_eq!(super::parse_xauthority(&internet, 2, 0u16.into(), &[192, 0, 2, 1]).unwrap().1, b"inet");
        let wild = entry(65535, b"", b"2", b"wild");
        assert_eq!(parse_xauthority(&wild, 2, b"host").unwrap().1, b"wild");
        let mut truncated = wild;
        truncated.push(0);
        assert_eq!(parse_xauthority(&truncated, 2, b"host"), None);
    }

    #[test]
    fn failed_releases_continue_and_retain_only_unknown_results() {
        let mut held = vec![(3, 1), (3, 2), (3, 3)];
        let mut calls = Vec::new();
        let error = release_tracked(&mut held, |_, key| {
            calls.push(key);
            match key {
                3 => Err(XError { error: (ErrorCode::Internal, "rejected".into()), connection: false }),
                2 => Err(XError { error: (ErrorCode::Internal, "disconnected".into()), connection: true }),
                _ => Ok(()),
            }
        }).unwrap_err();
        assert_eq!(error.error.1, "rejected");
        assert_eq!(calls, [3, 2, 1]);
        assert_eq!(held, [(3, 2)]);
        release_tracked(&mut held, |_, _| Ok(())).unwrap();
        assert!(held.is_empty());
    }

    #[test]
    fn press_tracks_only_unknown_or_successful_requests() {
        let mut held = Vec::new();
        let rejected = XError { error: (ErrorCode::Internal, "rejected".into()), connection: false };
        assert_eq!(press_tracked(&mut held, 2, 42, |_, _| Err(rejected.clone())), Err(rejected));
        assert!(held.is_empty());
        let disconnected = XError { error: (ErrorCode::Internal, "disconnected".into()), connection: true };
        assert_eq!(press_tracked(&mut held, 2, 43, |_, _| Err(disconnected.clone())), Err(disconnected));
        assert_eq!(held, [(3, 43)]);
    }

    #[test]
    fn input_progress_renews_idle_deadline_without_exceeding_total_cap() {
        use std::time::{Duration, Instant};
        let cap = Instant::now() + Duration::from_secs(30);
        let first = cap - Duration::from_secs(28);
        let renewed = progress_deadline(first - Duration::from_secs(1), first, cap).unwrap();
        assert_eq!(renewed, first + Duration::from_secs(1));
        assert_eq!(progress_deadline(renewed, renewed, cap), None);
        assert_eq!(progress_deadline(cap - Duration::from_secs(1), cap, cap), Some(cap));
        assert_eq!(progress_deadline(cap, cap, cap), None);
    }

    #[test]
    fn timed_stream_stops_waiting_for_a_silent_peer() {
        use x11rb::rust_connection::{DefaultStream, PollMode, Stream};
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = TimedStream {
            stream: DefaultStream::from_unix_stream(socket).unwrap().0,
            dead: Default::default(), disconnected: Default::default(), deadline: Default::default(),
        };
        let start = std::time::Instant::now();
        assert_eq!(stream.poll(PollMode::Readable).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() < std::time::Duration::from_millis(2500));
        assert_eq!(stream.read(&mut [0], &mut Vec::new()).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn peer_uid_is_restricted_to_root_or_user() {
        assert!(peer_allowed(0, 1000, false));
        assert!(peer_allowed(1000, 1000, false));
        assert!(!peer_allowed(1001, 1000, false));
    }

    #[test]
    fn explicit_display_accepts_other_owner_but_discovered_does_not() {
        use super::super::discovery::{candidates, DisplayEnv, Sources};
        struct TestSources { own: bool, source: u8 }
        impl Sources for TestSources {
            fn own(&self) -> DisplayEnv { if self.own { display() } else { DisplayEnv::default() } }
            fn manager(&self) -> Option<DisplayEnv> { (self.source == 0).then(display) }
            fn processes(&self) -> Vec<(u32, DisplayEnv)> { if self.source == 1 { vec![(1000, display())] } else { vec![] } }
            fn sockets(&self) -> Vec<DisplayEnv> { if self.source == 2 { vec![display()] } else { vec![] } }
            fn uid(&self) -> u32 { 1000 }
        }
        fn display() -> DisplayEnv { DisplayEnv { display: Some(":7".into()), ..Default::default() } }
        for source in 0..3 {
            let found = candidates(&TestSources { own: true, source });
            assert!(peer_allowed(1001, 1000, found[0].own_display));
            assert_eq!(found.len(), 2);
            assert!(!peer_allowed(1001, 1000, found[1].own_display));
        }
    }

    #[test]
    fn own_unix_display_connects_to_other_owner_but_discovered_is_refused() {
        use std::{io::{Read, Write}, os::{linux::net::SocketAddrExt, unix::net::{SocketAddr, UnixListener}}};
        use x11rb::{protocol::xproto::{QueryExtensionReply, Screen, Setup}, reexports::x11rb_protocol::x11_utils::Serialize};
        use super::super::discovery::{candidates, DisplayEnv, Sources};
        let (listener, number) = (40000..41000).find_map(|number| {
            let addr = SocketAddr::from_abstract_name(format!("/tmp/.X11-unix/X{number}")).unwrap();
            UnixListener::bind_addr(&addr).ok().map(|listener| (listener, number))
        }).unwrap();
        struct TestSources(String);
        impl Sources for TestSources {
            fn own(&self) -> DisplayEnv { DisplayEnv { display: Some(self.0.clone()), ..Default::default() } }
            fn manager(&self) -> Option<DisplayEnv> { Some(self.own()) }
            fn uid(&self) -> u32 { 1000 }
            fn processes(&self) -> Vec<(u32, DisplayEnv)> { vec![] }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut found = candidates(&TestSources(format!(":{number}")));
        for env in &mut found { env.xauthority = Some(dir.path().join("missing")); }
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut handshake = [0; 12];
            socket.read_exact(&mut handshake).unwrap();
            let mut setup = Setup { status: 1, protocol_major_version: 11, resource_id_base: 0x100000,
                resource_id_mask: 0xfffff, maximum_request_length: u16::MAX,
                roots: vec![Screen { root: 1, ..Default::default() }], ..Default::default() };
            setup.length = ((setup.serialize().len() - 8) / 4) as u16;
            socket.write_all(&setup.serialize()).unwrap();
            let mut request = [0; 16];
            socket.read_exact(&mut request).unwrap();
            let mut reply = QueryExtensionReply { sequence: 1, ..Default::default() }.serialize().to_vec();
            reply.resize(32, 0);
            socket.write_all(&reply).unwrap();
            let _ = listener.accept().unwrap();
        });
        let other = rustix::process::geteuid().as_raw().wrapping_add(1);
        let own = X11::connect_with_peer_uid(&found[0], |_| other).unwrap();
        drop(own);
        let error = X11::connect_with_peer_uid(&found[1], |_| other).err().unwrap();
        assert_eq!(error.error.0, ErrorCode::Internal);
        assert_eq!(error.error.1, std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string());
        server.join().unwrap();
    }

    #[test]
    fn fifo_authority_is_rejected_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("authority");
        rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR, 0).unwrap();
        let start = std::time::Instant::now();
        assert!(read_authority(&fifo).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn unsolicited_events_do_not_extend_screen_deadline() {
        use std::{io::{Read, Write}, time::{Duration, Instant}};
        use x11rb::{reexports::x11rb_protocol::x11_utils::Serialize,
            rust_connection::DefaultStream};
        let (socket, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            let mut request = [0; 12];
            peer.read_exact(&mut request).unwrap();
            let mut setup = x11rb::protocol::xproto::Setup {
                status: 1, protocol_major_version: 11, resource_id_base: 0x100000,
                resource_id_mask: 0xfffff, maximum_request_length: u16::MAX,
                roots: vec![x11rb::protocol::xproto::Screen { root: 1, ..Default::default() }],
                ..Default::default()
            };
            setup.length = ((setup.serialize().len() - 8) / 4) as u16;
            peer.write_all(&setup.serialize()).unwrap();
            let mut event = [0; 32];
            event[0] = 2;
            loop {
                if peer.write_all(&event).is_err() { break; }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let stream = TimedStream {
            stream: DefaultStream::from_unix_stream(socket).unwrap().0,
            dead: Default::default(), disconnected: Default::default(), deadline: Default::default(),
        };
        let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, vec![], vec![]).unwrap();
        let mut x11 = X11 {
            conn: std::sync::Arc::new(conn), screen: 0, windows: vec![], held: vec![],
            xwayland: false, server_pid: None,
        };
        x11.held.push((KEY_RELEASE_EVENT, 42));
        let start = Instant::now();
        assert!(x11.screen().is_none());
        assert!(start.elapsed() < Duration::from_millis(2500));
        let start = Instant::now();
        assert!(x11.screen().is_none());
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(x11.bounded(Duration::from_secs(2), |x11| x11.release_all()).is_err());
        assert_eq!(x11.take_held(), vec![(KEY_RELEASE_EVENT, 42)]);
        drop(x11);
        server.join().unwrap();
    }

    #[test]
    fn trickle_setup_has_one_deadline() {
        use std::io::Write;
        let (listener, display) = (1000..2000).find_map(|n| {
            std::net::TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|l| (l, n))
        }).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            for _ in 0..8 {
                if socket.write_all(&[0]).is_err() { break; }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        let env = super::super::discovery::DisplayEnv {
            display: Some(format!("127.0.0.1:{display}")), allow_tcp: true, ..Default::default()
        };
        let start = std::time::Instant::now();
        assert!(X11::connect(&env).is_err());
        assert!(start.elapsed() < std::time::Duration::from_millis(2500));
        server.join().unwrap();
    }

    #[test]
    fn bare_display_never_connects_to_tcp_listener() {
        let (listener, display) = (10000..11000).find_map(|n| {
            if std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() { return None; }
            std::net::TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|l| (l, n))
        }).unwrap();
        listener.set_nonblocking(true).unwrap();
        use super::super::discovery::DisplayEnv;
        let env = DisplayEnv { display: Some(format!(":{display}")), ..Default::default() };
        assert!(X11::connect(&env).is_err());
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn tcp_connect_timeout_is_preserved() {
        let (listener, display) = (2000..3000).find_map(|n| {
            std::net::TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|l| (l, n))
        }).unwrap();
        rustix::net::listen(&listener, 0).unwrap();
        let _pending = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let env = super::super::discovery::DisplayEnv {
            display: Some(format!("127.0.0.1:{display}")), allow_tcp: true, ..Default::default()
        };
        let error = X11::connect(&env).err().unwrap();
        assert!(error.error.1.to_ascii_lowercase().contains("timed out"), "{error:?}");
    }

    #[test]
    fn stalled_x11_setup_is_bounded() {
        let (listener, display) = (100..1000).find_map(|n| {
            std::net::TcpListener::bind(("127.0.0.1", 6000 + n)).ok().map(|l| (l, n))
        }).unwrap();
        let server = std::thread::spawn(move || {
            let (_socket, _) = listener.accept().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(4));
        });
        let env = super::super::discovery::DisplayEnv {
            display: Some(format!("127.0.0.1:{display}")), allow_tcp: true, ..Default::default()
        };
        let start = std::time::Instant::now();
        assert!(X11::connect(&env).is_err());
        assert!(start.elapsed() < std::time::Duration::from_millis(2500));
        server.join().unwrap();
    }

    #[test]
    fn x11_transport_error_classification() {
        use x11rb::errors::{ConnectionError, ReplyError, ReplyOrIdError};
        assert!(!connection(ConnectionError::UnsupportedExtension).connection);
        assert!(!connection(ConnectionError::MaximumRequestLengthExceeded).connection);
        assert!(connection(ConnectionError::IoError(std::io::Error::other("disconnected"))).connection);
        assert!(reply(ReplyError::ConnectionError(ConnectionError::IoError(std::io::Error::other("disconnected")))).connection);
        assert!(!reply_or_id(ReplyOrIdError::IdsExhausted).connection);
    }
    #[test]
    fn monitor_rectangles_clamp_and_fallback() {
        let root = Rect { x: 0, y: 0, width: 800, height: 600 };
        assert_eq!(capture_rects(root, &[]), vec![root]);
        assert_eq!(capture_rects(root, &[Rect { x: 900, y: 0, width: 100, height: 100 }]), vec![root]);
        assert_eq!(capture_rects(root, &[Rect { x: -50, y: 500, width: 200, height: 200 }]), vec![Rect { x: 0, y: 500, width: 150, height: 100 }]);
    }
    #[test]
    #[ignore = "requires an active X11 display"]
    fn live_x11_smoke() {
        let display = std::env::var("DISPLAY").expect("DISPLAY must identify a live X11 session");
        let env = super::super::discovery::DisplayEnv {
            display: Some(display),
            allow_tcp: true,
            ..Default::default()
        };
        let mut x11 = X11::connect(&env).unwrap();
        let geometry = x11.conn.get_geometry(x11.root().root).unwrap().reply().unwrap();
        eprintln!("root: x={} y={} width={} height={} depth={} setup_depth={}", geometry.x, geometry.y, geometry.width, geometry.height, geometry.depth, x11.root().root_depth);
        for m in x11.monitors().unwrap() { eprintln!("monitor: x={} y={} width={} height={}", m.x, m.y, m.width, m.height); }
        let attrs = x11.conn.get_window_attributes(x11.root().root).unwrap().reply().unwrap();
        eprintln!("root map_state={:?} class={:?}", attrs.map_state, attrs.class);
        eprintln!("XWAYLAND extension: {}", x11.is_xwayland());
        assert!(x11.screen().is_some());
        let capture = x11.screenshot(0, None);
        if x11.is_xwayland() {
            assert_eq!(capture.unwrap_err().error, rootless_capture_error());
            eprintln!("capture: rootless Xwayland typed error");
        } else {
            let (png, width, height) = capture.unwrap();
            assert!(!png.is_empty() && width > 0 && height > 0);
            eprintln!("capture: {width}x{height}");
        }
        x11.border(true).unwrap();
        eprintln!("border shown");
        std::thread::sleep(std::time::Duration::from_secs(1));
        x11.border(false).unwrap();
        eprintln!("border hidden");
        let pointer = x11.conn.query_pointer(x11.root().root).unwrap().reply().unwrap();
        x11.pointer_move(pointer.root_x.into(), pointer.root_y.into()).unwrap();
        eprintln!("pointer moved to current position: {},{}", pointer.root_x, pointer.root_y);
    }
}
