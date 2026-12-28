//! Platform-neutral desktop session and backend support.
mod helpers;
#[cfg(any(windows, test))]
mod foreground;
#[cfg(target_os = "linux")]
mod discovery;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{imageops::FilterType, RgbaImage};
use nova_proto::*;
use std::{io::Cursor, sync::{Arc, Mutex}};

pub type DesktopError = (ErrorCode, String);
type Result<T> = std::result::Result<T, DesktopError>;
fn no_screen<T>() -> Result<T> { Err((ErrorCode::NoScreen, "no screen".into())) }

fn reuse_allowed(_last: bool, success: bool, elapsed: std::time::Duration) -> bool {
    success && elapsed >= std::time::Duration::from_millis(700)
}

fn launch_failure(last: bool, status: std::process::ExitStatus) -> Option<DesktopError> {
    if !last || status.success() { return None; }
    let detail = match status.code() {
        Some(code) => format!("code {code}"),
        None => {
            #[cfg(unix)]
            { use std::os::unix::process::ExitStatusExt;
                format!("signal {}", status.signal().unwrap_or_default()) }
            #[cfg(not(unix))]
            { "unknown status".into() }
        }
    };
    Some((ErrorCode::Internal, format!(
        "{}no window was verified in front (the program ended with {detail})",
        nova_proto::LAUNCH_STARTED_UNVERIFIED)))
}

#[cfg(any(windows, test))]
fn choose_window(before: &[helpers::WindowInfo], after: &[helpers::WindowInfo], program: &str,
    pids: &[u32], last: bool, reuse: bool) -> Option<usize> {
    if let Some(window) = helpers::choose_window(before, after, program, pids, false) {
        return Some(window);
    }
    let mut new = after.iter().filter(|w| !before.iter().any(|old| old.handle == w.handle)
        && !w.image.eq_ignore_ascii_case("nova-client.exe")
        && !w.image.eq_ignore_ascii_case("nova-control.exe"));
    if let Some(first) = new.next() {
        return if last && new.next().is_none() { Some(first.handle) } else { None };
    }
    if reuse { helpers::choose_window(before, after, program, pids, true) }
    else { after.iter().find(|window| pids.contains(&window.pid)).map(|window| window.handle) }
}

#[cfg(any(windows, test))]
fn choose_stable_window(before: &[helpers::WindowInfo], after: &[helpers::WindowInfo],
    program: &str, pids: &[u32], last: bool, reuse: bool,
    elapsed: std::time::Duration, candidate: &mut foreground::Candidate,
    exited_successfully: bool, front: Option<usize>) -> Option<usize> {
    let matched = choose_window(before, after, program, pids, false, reuse);
    let sole = choose_window(before, after, program, pids, true, false)
        .filter(|handle| !before.iter().any(|old| old.handle == *handle));
    let stable = candidate.observe(elapsed, sole)
        .filter(|handle| exited_successfully && Some(*handle) == front);
    matched.or(stable).or_else(|| choose_window(before, after, program, pids, last, reuse))
}

#[cfg(test)]
mod launch_reuse_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stable_unmatched_candidate_waits_and_yields_to_match() {
        let window = |handle, image: &str| helpers::WindowInfo {
            handle, pid: handle as u32, image: image.into(),
        };
        let before = vec![window(1, "old.exe")];
        let sole = vec![window(2, "other.exe")];
        let mut candidate = foreground::Candidate::default();
        let pick = |candidate: &mut foreground::Candidate, after: &[helpers::WindowInfo], ms| {
            choose_stable_window(&before, after, "app.exe", &[], false, false,
                Duration::from_millis(ms), candidate, true, Some(2))
        };
        assert_eq!(pick(&mut candidate, &sole, 0), None);
        assert_eq!(pick(&mut candidate, &sole, 999), None);
        let matching = vec![window(2, "other.exe"), window(3, "app.exe")];
        assert_eq!(pick(&mut candidate, &matching, 1000), Some(3));
        let mut candidate = foreground::Candidate::default();
        assert_eq!(pick(&mut candidate, &sole, 0), None);
        assert_eq!(pick(&mut candidate, &sole, 1000), Some(2));
        let many = vec![window(2, "other.exe"), window(4, "else.exe")];
        let mut candidate = foreground::Candidate::default();
        assert_eq!(pick(&mut candidate, &many, 0), None);
        assert_eq!(pick(&mut candidate, &many, 2000), None);
        assert_eq!(pick(&mut candidate, &before, 3000), None);
    }

    #[test]
    fn unmatched_early_requires_exited_stub_and_foreground() {
        let window = |handle, image: &str| helpers::WindowInfo {
            handle, pid: handle as u32, image: image.into(),
        };
        let sole = vec![window(2, "popup.exe")];
        let matching = vec![window(2, "popup.exe"), window(3, "app.exe")];
        let pick = |candidate: &mut foreground::Candidate, after: &[helpers::WindowInfo],
                    ms, exited, front| {
            choose_stable_window(&[], after, "app.exe", &[], false, false,
                Duration::from_millis(ms), candidate, exited, front)
        };
        let mut candidate = foreground::Candidate::default();
        assert_eq!(pick(&mut candidate, &sole, 0, false, Some(2)), None);
        assert_eq!(pick(&mut candidate, &sole, 2000, false, Some(2)), None);
        let mut candidate = foreground::Candidate::default();
        assert_eq!(pick(&mut candidate, &sole, 0, true, Some(2)), None);
        assert_eq!(pick(&mut candidate, &sole, 999, true, Some(2)), None);
        assert_eq!(pick(&mut candidate, &sole, 1000, true, Some(2)), Some(2));
        let mut candidate = foreground::Candidate::default();
        assert_eq!(pick(&mut candidate, &sole, 0, true, Some(1)), None);
        assert_eq!(pick(&mut candidate, &sole, 2000, true, Some(1)), None);
        assert_eq!(pick(&mut candidate, &matching, 2100, false, Some(2)), Some(3));
    }

    #[test]
    fn reuse_waits_for_grace_and_exit_or_last_attempt() {
        assert!(!reuse_allowed(false, true, Duration::from_millis(699)));
        assert!(reuse_allowed(false, true, Duration::from_millis(700)));
        assert!(!reuse_allowed(false, false, Duration::from_secs(5)));
        assert!(!reuse_allowed(true, false, Duration::ZERO));
    }

    #[cfg(unix)]
    #[test]
    fn failed_exit_reports_code_or_signal() {
        let code = std::process::Command::new("/bin/sh").args(["-c", "exit 1"]).status().unwrap();
        let signal = std::process::Command::new("/bin/sh")
            .args(["-c", "kill -TERM $$"]).status().unwrap();
        assert!(launch_failure(false, code).is_none() && launch_failure(false, signal).is_none());
        assert_eq!(launch_failure(true, code).unwrap().1,
            "application started but no window was verified in front \
             (the program ended with code 1)");
        assert_eq!(launch_failure(true, signal).unwrap().1,
            "application started but no window was verified in front \
             (the program ended with signal 15)");
        let success = std::process::Command::new("/bin/true").status().unwrap();
        let old = vec![helpers::WindowInfo { handle: 1, pid: 3, image: "app.exe".into() }];
        for (status, expected) in [(success, Some(1)), (code, None), (signal, None)] {
            let reuse = reuse_allowed(true, status.success(), Duration::from_secs(1));
            assert_eq!(choose_window(&old, &old, "app", &[], true, reuse), expected);
        }
        assert_eq!(choose_window(&old, &old, "app", &[], true,
            reuse_allowed(true, false, Duration::from_secs(10))), None);
    }

    #[test]
    fn new_window_prefers_child_and_ignores_existing_windows() {
        let window = |handle, pid, image: &str| helpers::WindowInfo {
            handle, pid, image: image.into(),
        };
        let before = vec![window(1, 10, "notepad.exe")];
        let unrelated = vec![window(2, 20, "other.exe"), before[0].clone()];
        assert_eq!(choose_window(&before, &unrelated, "notepad", &[40], false, false), None);
        assert_eq!(choose_window(&before, &unrelated, "notepad", &[40], true, true), Some(2));
        assert_eq!(choose_window(&before, &before, "notepad", &[40], true, true), Some(1));
        assert_eq!(choose_window(&before, &before, "notepad", &[40], false, false), None);
        assert_eq!(choose_window(&before, &before, "notepad", &[40], false, true), Some(1));
        let stacked = vec![window(5, 50, "NOTEPAD.EXE"), before[0].clone()];
        assert_eq!(choose_window(&stacked, &stacked, "notepad", &[], false, true), Some(5));
        assert_eq!(choose_window(&stacked, &stacked, "missing", &[10], true, true), Some(1));
        assert_eq!(choose_window(&stacked, &stacked, "missing", &[10], false, false), Some(1));
        assert_eq!(choose_window(&stacked, &stacked, "notepad", &[], true, false), None);
        assert_eq!(choose_window(&stacked, &stacked, "missing", &[], true, true), None);
        let mut after = unrelated.clone();
        after.insert(0, window(3, 30, "NOTEPAD.EXE"));
        assert_eq!(choose_window(&before, &after, "notepad.exe", &[40], false, false), Some(3));
        after.insert(0, window(4, 41, "child.exe"));
        assert_eq!(choose_window(&before, &after, "otherapp", &[40, 41], false, false), Some(4));
        assert_eq!(choose_window(&[], &after, "missing", &[], true, true), None);
    }
}

/// Looks for the window of a launched program without touching session state.
pub trait LaunchWatch: Send {
    /// Returns the window to raise; `last` marks the final attempt.
    fn poll(&mut self, last: bool) -> Result<Option<isize>>;
    /// Submits the focus change without waiting. Called with the desktop mutex held, right after
    /// the session check, so a close either prevents it or finds it already authorized.
    fn focus(&mut self, window: isize) -> Result<()>;
    /// Tells whether the window is in front. May wait; never called with the mutex held.
    fn front(&mut self, window: isize) -> Result<bool>;
    /// Checks input readiness without holding the desktop mutex.
    fn ready(&mut self, _window: isize) -> Result<bool> { Ok(true) }
}

pub trait DesktopBackend: Send {
    /// A separate capture instance must not share the input/overlay lock.
    fn capture_backend(&self) -> Box<dyn DesktopBackend>;
    fn screen(&self) -> Option<Screen>;
    fn alive(&mut self) -> bool { true }
    #[cfg(target_os = "linux")]
    fn recovery_key(&self) -> Option<(String, u16)> { None }
    #[cfg(target_os = "linux")]
    fn has_pending_inputs(&self) -> bool { false }
    #[cfg(target_os = "linux")]
    fn retry_pending_inputs(&mut self) { let _ = self.release_all(); }
    #[cfg(target_os = "linux")]
    fn forget_pending_inputs(&mut self) {}
    fn screenshot(&mut self, display: u32, max_dim: Option<u32>) -> Result<(Vec<u8>, u32, u32)>;
    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()>;
    fn click(&mut self, button: DesktopButton, count: u32) -> Result<()>;
    fn scroll(&mut self, x: i32, y: i32) -> Result<()>;
    fn key(&mut self, key: &str, modifiers: &[DesktopModifier]) -> Result<()>;
    fn type_text(&mut self, text: &str) -> Result<()>;
    fn launch(&mut self, program: &str, args: &[String]) -> Result<()>;
    fn launch_start(
        &mut self, program: &str, args: &[String],
    ) -> Result<Option<Box<dyn LaunchWatch>>> {
        self.launch(program, args)?;
        Ok(None)
    }
    fn border(&mut self, show: bool) -> Result<()>;
    fn release_all(&mut self) -> Result<()>;
}
pub struct NoScreen;
impl DesktopBackend for NoScreen {
    fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(NoScreen) }
    fn screen(&self) -> Option<Screen> { None }
    fn screenshot(&mut self, _: u32, _: Option<u32>) -> Result<(Vec<u8>,u32,u32)> { no_screen() }
    fn pointer_move(&mut self, _: i32, _: i32) -> Result<()> { no_screen() }
    fn click(&mut self, _: DesktopButton, _: u32) -> Result<()> { no_screen() }
    fn scroll(&mut self, _: i32, _: i32) -> Result<()> { no_screen() }
    fn key(&mut self, _: &str, _: &[DesktopModifier]) -> Result<()> { no_screen() }
    fn type_text(&mut self, _: &str) -> Result<()> { no_screen() }
    fn launch(&mut self, _: &str, _: &[String]) -> Result<()> { no_screen() }
    fn border(&mut self, _: bool) -> Result<()> { no_screen() }
    fn release_all(&mut self) -> Result<()> { no_screen() }
}
#[cfg(target_os = "linux")]
fn select_backend<T>(
    sources: &dyn discovery::Sources,
    connect: &mut dyn FnMut(&discovery::DisplayEnv) -> std::result::Result<T, discovery::OpenError>,
) -> Option<(discovery::DisplayEnv, T)> {
    discovery::open(discovery::candidates(sources), connect, &std::time::Instant::now)
}

#[cfg(target_os = "linux")]
fn discover_backend() -> Option<Box<dyn DesktopBackend>> {
    let sources = discovery::SystemSources::new();
    let selected = select_backend(&sources, &mut |env| {
        let backend = linux::LinuxBackend::with_selected(env.clone());
        if env.display.is_some() {
            match x11::X11::connect(env) {
                Ok(x11) if x11.screen().is_some() => Ok(backend),
                Ok(x11) if x11.timed_out() => Err(discovery::OpenError::TimedOut),
                Err(error) if error.error.1.to_ascii_lowercase().contains("timed out") => Err(discovery::OpenError::TimedOut),
                _ => Err(discovery::OpenError::Other),
            }
        } else if backend.wayland_timed_out() { Err(discovery::OpenError::TimedOut) }
        else if backend.screen().is_some() { Ok(backend) } else { Err(discovery::OpenError::Other) }
    });
    selected.map(|(_, backend)| Box::new(backend) as Box<dyn DesktopBackend>)
}
#[cfg(target_os = "linux")]
pub fn default_backend() -> Box<dyn DesktopBackend> {
    discover_backend().unwrap_or_else(|| Box::new(NoScreen))
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn default_backend() -> Box<dyn DesktopBackend> { Box::new(NoScreen) }
#[cfg(windows)]
pub fn default_backend() -> Box<dyn DesktopBackend> { Box::new(windows::WindowsBackend::new()) }

/// Encode a capture, preferring PNG and then JPEG before reducing its dimensions.
pub fn encode_screenshot(image: &RgbaImage, max_dim: Option<u32>) -> Result<(Vec<u8>,u32,u32)> {
    if image.width() == 0 || image.height() == 0 || max_dim == Some(0) { return Err((ErrorCode::Invalid, "invalid screenshot dimensions".into())); }
    let mut current = image.clone();
    let max = max_dim.unwrap_or(u32::MAX);
    if current.width().max(current.height()) > max {
        let scale = max as f64 / current.width().max(current.height()) as f64;
        current = image::imageops::resize(&current, ((current.width() as f64 * scale) as u32).max(1), ((current.height() as f64 * scale) as u32).max(1), FilterType::Triangle);
    }
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(current.clone()).write_to(&mut bytes, image::ImageFormat::Png).map_err(|e| (ErrorCode::Internal, e.to_string()))?;
    let png = bytes.into_inner();
    if png.len().div_ceil(3) * 4 <= MAX_DESKTOP_SCREENSHOT_BASE64_BYTES { return Ok((png, current.width(), current.height())); }
    loop {
        let rgb = image::DynamicImage::ImageRgba8(current.clone()).to_rgb8();
        for quality in [85, 75, 65, 50] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode_image(&rgb).map_err(|e| (ErrorCode::Internal, e.to_string()))?;
            if jpeg.len().div_ceil(3) * 4 <= MAX_DESKTOP_SCREENSHOT_BASE64_BYTES {
                return Ok((jpeg, current.width(), current.height()));
            }
        }
        if current.width() == 1 && current.height() == 1 { return Err((ErrorCode::Limit, "screenshot exceeds limit".into())); }
        current = image::imageops::resize(&current, (current.width() * 3 / 4).max(1), (current.height() * 3 / 4).max(1), FilterType::Triangle);
    }
}

#[cfg(target_os = "linux")]
type BackendFactory = Box<dyn FnMut() -> Option<Box<dyn DesktopBackend>> + Send>;

#[cfg(target_os = "linux")]
struct OwedBackend {
    backend: Box<dyn DesktopBackend>,
    since: std::time::Instant,
    attempts: u8,
}
#[cfg(target_os = "linux")]
impl OwedBackend {
    fn expired(&self, now: std::time::Instant) -> bool {
        self.attempts >= 30 || now.saturating_duration_since(self.since) >= std::time::Duration::from_secs(300)
    }
    fn forget(&mut self, log: &dyn Fn()) {
        log();
        self.backend.forget_pending_inputs();
    }
}

pub struct LaunchWait {
    pub watch: Option<Box<dyn LaunchWatch>>,
    session: String,
    generation: u64,
}

pub struct DesktopSessions {
    backend: Box<dyn DesktopBackend>,
    active: Option<String>,
    generation: u64,
    #[cfg(target_os = "linux")]
    factory: Option<BackendFactory>,
    #[cfg(target_os = "linux")]
    present: bool,
    #[cfg(target_os = "linux")]
    last_screen: Option<Screen>,
    #[cfg(target_os = "linux")]
    screen_failure: bool,
    #[cfg(target_os = "linux")]
    retired: std::collections::HashSet<String>,
    #[cfg(target_os = "linux")]
    owed: Vec<OwedBackend>,
}
impl DesktopSessions {
    pub fn new(backend: Box<dyn DesktopBackend>) -> Self {
        #[cfg(target_os = "linux")]
        let last_screen = backend.screen();
        Self {
            backend,
            active: None,
            generation: 0,
            #[cfg(target_os = "linux")]
            factory: None,
            #[cfg(target_os = "linux")]
            present: last_screen.is_some(),
            #[cfg(target_os = "linux")]
            last_screen,
            #[cfg(target_os = "linux")]
            screen_failure: false,
            #[cfg(target_os = "linux")]
            retired: std::collections::HashSet::new(),
            #[cfg(target_os = "linux")]
            owed: Vec::new(),
        }
    }
    #[cfg(target_os = "linux")]
    pub fn with_factory(
        backend: Box<dyn DesktopBackend>,
        factory: BackendFactory,
    ) -> Self {
        let mut sessions = Self::new(backend);
        sessions.factory = Some(factory);
        sessions
    }
    #[cfg(target_os = "linux")]
    pub fn refresh(&mut self) -> bool { self.refresh_with_clock(&std::time::Instant::now) }
    #[cfg(target_os = "linux")]
    fn refresh_with_clock(&mut self, now: &dyn Fn() -> std::time::Instant) -> bool {
        self.refresh_with_clock_and_log(now, &|| eprintln!("desktop: pending input release expired"))
    }
    #[cfg(target_os = "linux")]
    fn refresh_with_clock_and_log(&mut self, now: &dyn Fn() -> std::time::Instant, log: &dyn Fn()) -> bool {
        let mut expired = Vec::new();
        for owed in &mut self.owed {
            if !owed.expired(now()) {
                owed.attempts += 1;
                owed.backend.retry_pending_inputs();
            }
            if owed.backend.has_pending_inputs() && owed.expired(now()) {
                expired.push(owed.backend.recovery_key());
                owed.forget(log);
            }
        }
        self.owed.retain(|owed| owed.backend.has_pending_inputs());
        if !self.present {
            if self.owed.len() >= 16 { return false; }
            if let Some(backend) = self.factory.as_mut().and_then(|factory| factory()) {
                let key = backend.recovery_key();
                if !expired.is_empty() && (key.is_none() || expired.contains(&None) || expired.contains(&key)) { return false; }
                if !self.owed.is_empty() && (key.is_none() || self.owed.iter().any(|old| old.backend.recovery_key().is_none())) { return false; }
                if key.is_some_and(|key| self.owed.iter().any(|old| old.backend.recovery_key() == Some(key.clone()))) { return false; }
                let screen = backend.screen();
                if screen.is_some() {
                    self.backend = backend;
                    self.present = true;
                    let changed = self.last_screen != screen;
                    self.last_screen = screen;
                    return changed;
                }
            }
            return false;
        }
        let alive = self.backend.alive();
        let screen = if alive { self.backend.screen() } else { None };
        if screen.is_none() && !self.screen_failure {
            self.screen_failure = true;
            return false;
        }
        self.screen_failure = false;
        if screen.is_none() {
            if let Some(session) = self.active.clone() {
                self.retired.insert(session.clone());
                let _ = self.dispatch(Message::DesktopClose(DesktopClose {
                    session,
                    reason: DesktopCloseReason::EmergencyStop,
                }));
            } else {
                let _ = self.backend.release_all();
                self.generation = self.generation.wrapping_add(1);
            }
            let backend = std::mem::replace(&mut self.backend, Box::new(NoScreen));
            if backend.has_pending_inputs() {
                self.owed.push(OwedBackend { backend, since: now(), attempts: 0 });
            }
            self.present = false;
            let changed = self.last_screen.is_some();
            self.last_screen = None;
            return changed;
        }
        let changed = self.last_screen != screen;
        self.last_screen = screen;
        changed
    }
    #[cfg(target_os = "linux")]
    pub fn default_with_refresh() -> Self {
        Self::with_factory(default_backend(), Box::new(discover_backend))
    }
    #[cfg(target_os = "linux")]
    pub fn screen_snapshot(&self) -> Option<Screen> { self.last_screen.clone() }
    #[cfg(target_os = "linux")]
    pub fn hello_screen(&self) -> Option<Screen> { self.screen_snapshot() }
    #[cfg(not(target_os = "linux"))]
    pub fn hello_screen(&self) -> Option<Screen> { self.screen() }
    pub fn generation(&self) -> u64 { self.generation }
    pub fn screen(&self) -> Option<Screen> { self.backend.screen() }
    pub fn active_session(&self) -> Option<String> { self.active.clone() }
    pub fn prepare_capture(&self, session: &str) -> Result<Box<dyn DesktopBackend>> {
        self.check(session)?;
        Ok(self.backend.capture_backend())
    }
    pub fn capture(mut backend: Box<dyn DesktopBackend>, r: DesktopScreenshot) -> Result<Message> {
        let (png, width, height) = backend.screenshot(r.display, r.max_dimension)?;
        let png = STANDARD.encode(png);
        if png.len() > MAX_DESKTOP_SCREENSHOT_BASE64_BYTES || width == 0 || height == 0 || r.max_dimension.is_some_and(|max| width > max || height > max) { return Err((ErrorCode::Limit, "invalid screenshot size".into())); }
        Ok(Message::DesktopScreenshotResult(DesktopScreenshotResult { session: r.session, png, width, height, display: r.display }))
    }
    pub fn check(&self, session: &str) -> Result<()> {
        if self.backend.screen().is_none() { return no_screen(); }
        if self.active.as_deref() != Some(session) { return Err((ErrorCode::Denied, "desktop session not active".into())); }
        Ok(())
    }
    pub fn launch_begin(&mut self, r: &DesktopLaunch) -> Result<LaunchWait> {
        self.check(&r.session)?;
        let watch = self.backend.launch_start(&r.program, &r.args)?;
        Ok(LaunchWait { watch, session: r.session.clone(), generation: self.generation })
    }
    pub fn launch_check(&self, wait: &LaunchWait) -> Result<()> {
        if self.active.as_deref() != Some(&wait.session) || self.generation != wait.generation {
            return Err((ErrorCode::Denied, "desktop session not active".into()));
        }
        self.check(&wait.session)
    }
    pub fn dispatch(&mut self, message: Message) -> Result<Message> {
        if !(matches!(message, Message::DesktopClose(_)) && self.active.is_some()) && self.backend.screen().is_none() { return no_screen(); }
        let session = match &message {
            Message::DesktopOpen(r) => &r.session, Message::DesktopClose(r) => &r.session,
            Message::DesktopScreenshot(r) => &r.session, Message::DesktopPointerMove(r) => &r.session,
            Message::DesktopPointerClick(r) => &r.session, Message::DesktopPointerScroll(r) => &r.session,
            Message::DesktopKey(r) => &r.session, Message::DesktopType(r) => &r.session,
            Message::DesktopLaunch(r) => &r.session, _ => return Err((ErrorCode::Unsupported, "unsupported request".into())),
        }.clone();
        if matches!(message, Message::DesktopOpen(_)) {
            #[cfg(target_os = "linux")]
            if self.retired.contains(&session) {
                return Err((ErrorCode::Denied, "desktop session not active".into()));
            }
            if self.active.is_some() { return Err((ErrorCode::Busy, "desktop session already active".into())); }
            self.backend.border(true)?; self.generation = self.generation.wrapping_add(1); self.active = Some(session.clone());
        } else {
            if matches!(message, Message::DesktopClose(_)) {
                if self.active.as_deref() != Some(&session) { return Err((ErrorCode::Denied, "desktop session not active".into())); }
            } else { self.check(&session)?; }
            match message {
                Message::DesktopClose(_) => {
                    self.active = None;
                    self.generation = self.generation.wrapping_add(1);
                    if let Err(error) = self.backend.release_all() { eprintln!("desktop input release failed after close: {error:?}"); }
                    if let Err(error) = self.backend.border(false) { eprintln!("desktop border removal failed after close: {error:?}"); }
                }
                Message::DesktopScreenshot(r) => {
                    let (png, width, height) = self.backend.screenshot(r.display, r.max_dimension)?;
                    let png = STANDARD.encode(png);
                    if png.len() > MAX_DESKTOP_SCREENSHOT_BASE64_BYTES || width == 0 || height == 0 || r.max_dimension.is_some_and(|max| width > max || height > max) { return Err((ErrorCode::Limit, "invalid screenshot size".into())); }
                    return Ok(Message::DesktopScreenshotResult(DesktopScreenshotResult { session, png, width, height, display: r.display }));
                }
                Message::DesktopPointerMove(r) => self.backend.pointer_move(r.x, r.y)?,
                Message::DesktopPointerClick(r) => {
                    if r.count > 10 { return Err((ErrorCode::Invalid, "click count exceeds limit".into())); }
                    self.backend.click(r.button, r.count)?;
                }
                Message::DesktopPointerScroll(r) => {
                    if r.x.unsigned_abs() > 100 || r.y.unsigned_abs() > 100 { return Err((ErrorCode::Invalid, "scroll delta exceeds limit".into())); }
                    self.backend.scroll(r.x, r.y)?;
                }
                Message::DesktopKey(r) => self.backend.key(&r.key, &r.modifiers)?,
                Message::DesktopType(r) => self.backend.type_text(&r.text)?,
                Message::DesktopLaunch(r) => self.backend.launch(&r.program, &r.args)?,
                _ => unreachable!(),
            }
        }
        Ok(Message::DesktopResult(DesktopResult { session, ok: true }))
    }
}
#[cfg(target_os = "linux")]
impl Drop for DesktopSessions {
    fn drop(&mut self) {
        for owed in &mut self.owed {
            if !owed.expired(std::time::Instant::now()) {
                owed.attempts += 1;
                owed.backend.retry_pending_inputs();
            }
            if owed.backend.has_pending_inputs() && owed.expired(std::time::Instant::now()) {
                owed.forget(&|| eprintln!("desktop: pending input release expired"));
            } else {
                owed.backend.forget_pending_inputs();
            }
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
mod selection_tests {
    use super::*;

    struct FakeSources;
    impl discovery::Sources for FakeSources {
        fn own(&self) -> discovery::DisplayEnv {
            discovery::DisplayEnv { display: Some(":1".into()), ..Default::default() }
        }
        fn manager(&self) -> Option<discovery::DisplayEnv> {
            Some(discovery::DisplayEnv { display: Some(":2".into()), ..Default::default() })
        }
        fn uid(&self) -> u32 { 1 }
        fn processes(&self) -> Vec<(u32, discovery::DisplayEnv)> { Vec::new() }
    }

    #[test]
    fn refresh_discovers_and_revokes_lost_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let fake = Fake::default();
        let backend = fake.clone();
        let mut sessions = DesktopSessions::with_factory(Box::new(NoScreen), Box::new(move || {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                None
            } else {
                Some(Box::new(backend.clone()))
            }
        }));
        assert!(!sessions.refresh());
        assert!(sessions.screen().is_none());
        assert!(sessions.refresh());
        assert!(sessions.screen().is_some());
        let open = Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "controller".into(), purple_border: true,
        });
        sessions.dispatch(open).unwrap();
        let generation = sessions.generation();
        fake.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert_eq!(sessions.active_session().as_deref(), Some("old"));
        assert!(sessions.refresh());
        assert!(sessions.screen().is_none());
        assert!(sessions.active_session().is_none());
        assert_ne!(sessions.generation(), generation);
        assert!(fake.calls().contains(&"release_all".to_owned()));
        fake.set_screen_missing(false);
        assert!(sessions.refresh());
        assert_eq!(sessions.check("old").unwrap_err().0, ErrorCode::Denied);
        let old_open = Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "controller".into(), purple_border: true,
        });
        assert_eq!(sessions.dispatch(old_open).unwrap_err().0, ErrorCode::Denied);
    }

    #[test]
    fn transient_screen_failure_preserves_active_session() {
        struct Transient(Fake);
        impl DesktopBackend for Transient {
            fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(self.0.clone()) }
            fn screen(&self) -> Option<Screen> { self.0.screen() }
            fn alive(&mut self) -> bool { true }
            fn screenshot(&mut self, d: u32, m: Option<u32>) -> Result<(Vec<u8>, u32, u32)> { self.0.screenshot(d, m) }
            fn pointer_move(&mut self, x: i32, y: i32) -> Result<()> { self.0.pointer_move(x, y) }
            fn click(&mut self, b: DesktopButton, n: u32) -> Result<()> { self.0.click(b, n) }
            fn scroll(&mut self, x: i32, y: i32) -> Result<()> { self.0.scroll(x, y) }
            fn key(&mut self, k: &str, m: &[DesktopModifier]) -> Result<()> { self.0.key(k, m) }
            fn type_text(&mut self, t: &str) -> Result<()> { self.0.type_text(t) }
            fn launch(&mut self, p: &str, a: &[String]) -> Result<()> { self.0.launch(p, a) }
            fn launch_start(
                &mut self, p: &str, a: &[String],
            ) -> Result<Option<Box<dyn LaunchWatch>>> {
                self.0.launch_start(p, a)
            }
            fn border(&mut self, b: bool) -> Result<()> { self.0.border(b) }
            fn release_all(&mut self) -> Result<()> { self.0.release_all() }
        }
        let fake = Fake::default();
        let mut sessions = DesktopSessions::new(Box::new(Transient(fake.clone())));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "active".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        fake.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert_eq!(sessions.active_session().as_deref(), Some("active"));
        fake.set_screen_missing(false);
        assert!(!sessions.refresh());
        fake.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert!(sessions.refresh());
        assert!(sessions.active_session().is_none());
    }

    #[test]
    fn failed_cleanup_is_retried_after_retirement_without_discovery() {
        let fake = Fake::default();
        let mut sessions = DesktopSessions::with_factory(Box::new(fake.clone()), Box::new(|| None));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        fake.set_cleanup_fails(true);
        fake.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert!(sessions.refresh());
        let before = fake.calls().iter().filter(|call| *call == "release_all").count();
        assert!(!sessions.refresh());
        assert!(fake.calls().iter().filter(|call| *call == "release_all").count() > before);
        fake.set_cleanup_fails(false);
        assert!(!sessions.refresh());
        let after = fake.calls().iter().filter(|call| *call == "release_all").count();
        assert!(after > before);
        fake.set_screen_missing(false);
        let mut other = DesktopSessions::new(Box::new(fake.clone()));
        other.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "another".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        fake.set_cleanup_fails(true);
        fake.set_screen_missing(true);
        assert!(!other.refresh());
        assert!(other.refresh());
        let before = fake.calls().iter().filter(|call| *call == "release_all").count();
        drop(other);
        assert!(fake.calls().iter().filter(|call| *call == "release_all").count() > before);
    }

    #[test]
    fn pending_releases_expire_after_five_minutes() {
        let old = Fake::default();
        let next = Fake::default();
        let candidate = next.clone();
        let mut sessions = DesktopSessions::with_factory(Box::new(old.clone()),
            Box::new(move || Some(Box::new(candidate.clone()))));
        let start = std::time::Instant::now();
        let now = std::cell::Cell::new(start);
        let clock = || now.get();
        let logs = std::cell::Cell::new(0);
        let log = || logs.set(logs.get() + 1);
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        old.set_cleanup_fails(true);
        old.set_screen_missing(true);
        assert!(!sessions.refresh_with_clock_and_log(&clock, &log));
        assert!(sessions.refresh_with_clock_and_log(&clock, &log));
        now.set(start + std::time::Duration::from_secs(299));
        assert!(!sessions.refresh_with_clock_and_log(&clock, &log));
        assert_eq!(logs.get(), 0);
        let calls = old.calls().iter().filter(|call| *call == "release_all").count();
        now.set(start + std::time::Duration::from_secs(300));
        assert!(!sessions.refresh_with_clock_and_log(&clock, &log));
        assert_eq!(logs.get(), 1);
        assert_eq!(old.calls().iter().filter(|call| *call == "release_all").count(), calls);
        assert!(sessions.refresh_with_clock_and_log(&clock, &log));
        assert_eq!(logs.get(), 1);
        assert_eq!(sessions.screen_snapshot(), next.screen());
    }

    #[test]
    fn pending_releases_expire_after_thirty_attempts() {
        let old = Fake::default();
        let next = Fake::default();
        let candidate = next.clone();
        let mut sessions = DesktopSessions::with_factory(Box::new(old.clone()),
            Box::new(move || Some(Box::new(candidate.clone()))));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        old.set_cleanup_fails(true);
        old.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert!(sessions.refresh());
        let before = old.calls().iter().filter(|call| *call == "release_all").count();
        for _ in 0..30 { assert!(!sessions.refresh()); }
        assert_eq!(old.calls().iter().filter(|call| *call == "release_all").count(), before + 30);
        assert!(sessions.screen_snapshot().is_none());
        assert!(sessions.refresh());
        assert_eq!(sessions.screen_snapshot(), next.screen());
    }

    #[test]
    fn pending_endpoint_is_not_reused_before_cleanup() {
        let old = Fake::default();
        let next = Fake::default();
        let candidate = next.clone();
        let mut sessions = DesktopSessions::with_factory(Box::new(old.clone()),
            Box::new(move || Some(Box::new(candidate.clone()))));
        sessions.dispatch(Message::DesktopOpen(DesktopOpen {
            session: "old".into(), controller: "test".into(), purple_border: true,
        })).unwrap();
        old.set_cleanup_fails(true);
        old.set_screen_missing(true);
        assert!(!sessions.refresh());
        assert!(sessions.refresh());
        assert!(!sessions.refresh());
        assert!(sessions.screen_snapshot().is_none());
        old.set_cleanup_fails(false);
        assert!(sessions.refresh());
        assert_eq!(sessions.screen_snapshot(), next.screen());
    }

    #[test]
    fn selects_first_connectable_backend_from_ordered_sources() {
        let mut attempted = Vec::new();
        let selected = select_backend(&FakeSources, &mut |env| {
            attempted.push(env.display.clone().unwrap());
            if env.display.as_deref() == Some(":2") { Ok(7) } else { Err(discovery::OpenError::Other) }
        });
        assert_eq!(attempted, [":1", ":2"]);
        assert_eq!(selected.unwrap().1, 7);
    }
}

pub fn is_desktop(message: &Message) -> bool { matches!(message, Message::DesktopOpen(_) | Message::DesktopClose(_) | Message::DesktopScreenshot(_) | Message::DesktopPointerMove(_) | Message::DesktopPointerClick(_) | Message::DesktopPointerScroll(_) | Message::DesktopKey(_) | Message::DesktopType(_) | Message::DesktopLaunch(_) | Message::DesktopExec(_)) }

#[derive(Clone, Default)]
pub struct Fake { calls: Arc<Mutex<Vec<String>>>, screen_missing: Arc<std::sync::atomic::AtomicBool>, cleanup_fails: Arc<std::sync::atomic::AtomicBool>, screenshot_delay_ms: Arc<std::sync::atomic::AtomicU64>, release_blocked: Arc<std::sync::atomic::AtomicBool>, release_panics: Arc<std::sync::atomic::AtomicBool> }
impl Fake {
    pub fn calls(&self) -> Vec<String> { self.calls.lock().unwrap().clone() }
    pub fn screen(&self) -> Option<Screen> { if self.screen_missing.load(std::sync::atomic::Ordering::SeqCst) { None } else { Some(Screen { width: 640, height: 480, color: "rgba".into(), fps_max: 30 }) } }
    pub fn set_screen_missing(&self, missing: bool) { self.screen_missing.store(missing, std::sync::atomic::Ordering::SeqCst); }
    pub fn set_cleanup_fails(&self, fails: bool) { self.cleanup_fails.store(fails, std::sync::atomic::Ordering::SeqCst); }
    pub fn set_screenshot_delay_ms(&self, delay: u64) { self.screenshot_delay_ms.store(delay, std::sync::atomic::Ordering::SeqCst); }
    pub fn set_release_blocked(&self, blocked: bool) { self.release_blocked.store(blocked, std::sync::atomic::Ordering::SeqCst); }
    pub fn set_release_panics(&self, panics: bool) { self.release_panics.store(panics, std::sync::atomic::Ordering::SeqCst); }
    fn record(&self, call: String) { self.calls.lock().unwrap().push(call); }
}
impl DesktopBackend for Fake {
    #[cfg(target_os = "linux")]
    fn recovery_key(&self) -> Option<(String, u16)> { Some(("fake".into(), 0)) }
    #[cfg(target_os = "linux")]
    fn has_pending_inputs(&self) -> bool { self.cleanup_fails.load(std::sync::atomic::Ordering::SeqCst) }
    #[cfg(target_os = "linux")]
    fn forget_pending_inputs(&mut self) { self.cleanup_fails.store(false, std::sync::atomic::Ordering::SeqCst); }
    fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(self.clone()) }
    fn screen(&self) -> Option<Screen> { self.screen() }
    fn alive(&mut self) -> bool { self.screen().is_some() }
    fn screenshot(&mut self, display:u32, max:Option<u32>) -> Result<(Vec<u8>,u32,u32)> { self.record(format!("screenshot:{display}:{max:?}")); std::thread::sleep(std::time::Duration::from_millis(self.screenshot_delay_ms.load(std::sync::atomic::Ordering::SeqCst))); encode_screenshot(&RgbaImage::new(4,4), max) }
    fn pointer_move(&mut self,x:i32,y:i32)->Result<()> { self.record(format!("move:{x}:{y}")); Ok(()) }
    fn click(&mut self,b:DesktopButton,n:u32)->Result<()> { self.record(format!("click:{b:?}:{n}")); Ok(()) }
    fn scroll(&mut self,x:i32,y:i32)->Result<()> { self.record(format!("scroll:{x}:{y}")); Ok(()) }
    fn key(&mut self,k:&str,m:&[DesktopModifier])->Result<()> { self.record(format!("key:{k}:{m:?}")); Ok(()) }
    fn type_text(&mut self,t:&str)->Result<()> { self.record(format!("type:{t}")); Ok(()) }
    fn launch(&mut self,p:&str,a:&[String])->Result<()> { self.record(format!("launch:{p}:{a:?}")); Ok(()) }
    fn border(&mut self,b:bool)->Result<()> { self.record(format!("border:{b}")); if !b && self.cleanup_fails.load(std::sync::atomic::Ordering::SeqCst) { return no_screen(); } Ok(()) }
    fn release_all(&mut self)->Result<()> { self.record("release_all".into()); while self.release_blocked.load(std::sync::atomic::Ordering::SeqCst) { std::thread::sleep(std::time::Duration::from_millis(10)); } assert!(!self.release_panics.load(std::sync::atomic::Ordering::SeqCst), "injected release panic"); if self.cleanup_fails.load(std::sync::atomic::Ordering::SeqCst) { return no_screen(); } Ok(()) }
}
