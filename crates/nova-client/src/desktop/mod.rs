//! Platform-neutral desktop session and backend support.
mod helpers;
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

pub trait DesktopBackend: Send {
    /// A separate capture instance must not share the input/overlay lock.
    fn capture_backend(&self) -> Box<dyn DesktopBackend>;
    fn screen(&self) -> Option<Screen>;
    fn screenshot(&mut self, display: u32, max_dim: Option<u32>) -> Result<(Vec<u8>, u32, u32)>;
    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()>;
    fn click(&mut self, button: DesktopButton, count: u32) -> Result<()>;
    fn scroll(&mut self, x: i32, y: i32) -> Result<()>;
    fn key(&mut self, key: &str, modifiers: &[DesktopModifier]) -> Result<()>;
    fn type_text(&mut self, text: &str) -> Result<()>;
    fn launch(&mut self, program: &str, args: &[String]) -> Result<()>;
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
pub fn default_backend() -> Box<dyn DesktopBackend> { Box::new(linux::LinuxBackend::new()) }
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

pub struct DesktopSessions { backend: Box<dyn DesktopBackend>, active: Option<String>, generation: u64 }
impl DesktopSessions {
    pub fn new(backend: Box<dyn DesktopBackend>) -> Self { Self { backend, active: None, generation: 0 } }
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
    fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(self.clone()) }
    fn screen(&self) -> Option<Screen> { self.screen() }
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
