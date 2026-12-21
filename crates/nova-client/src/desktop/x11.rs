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
    conn: RustConnection,
    screen: usize,
    windows: Vec<u32>,
    held: Vec<(u8, u8)>,
    xwayland: bool,
}
impl X11 {
    pub(super) fn connect(display: &str) -> Result<Self> {
        let (conn, screen) = RustConnection::connect(Some(display)).map_err(internal)?;
        let xwayland = conn.query_extension(b"XWAYLAND").map_err(connection)?.reply().map_err(reply)?.present;
        Ok(Self { conn, screen, windows: Vec::new(), held: Vec::new(), xwayland })
    }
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
        let m = self.capture_rects().ok()?.into_iter().next()?;
        Some(Screen { width: m.width, height: m.height, color: "rgba".into(), fps_max: 30 })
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
    fn press(&mut self, kind: u8, detail: u8) -> Result<()> { self.fake(kind, detail, 0, 0)?; self.held.push((kind + 1, detail)); Ok(()) }
    fn release(&mut self, kind: u8, detail: u8) -> Result<()> { self.fake(kind, detail, 0, 0)?; if let Some(i) = self.held.iter().rposition(|v| *v == (kind, detail)) { self.held.remove(i); } Ok(()) }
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
        for _ in 0..count { self.press(BUTTON_PRESS_EVENT, b)?; self.release(BUTTON_RELEASE_EVENT, b)?; } Ok(())
    }
    pub(super) fn scroll(&mut self, x: i32, y: i32) -> Result<()> {
        for (delta, positive, negative) in [(x, 7, 6), (y, 4, 5)] { for _ in 0..delta.unsigned_abs() { let b = if delta > 0 { positive } else { negative }; self.press(BUTTON_PRESS_EVENT, b)?; self.release(BUTTON_RELEASE_EVENT, b)?; } } Ok(())
    }
    pub(super) fn key(&mut self, name: &str, mods: &[DesktopModifier]) -> Result<()> {
        let (key, shift) = self.keycode(x11_keysym(name).ok_or_else(|| invalid("invalid key"))?)?;
        let mut keys = Vec::new();
        for m in mods { let sym = match m { DesktopModifier::Shift => 0xffe1, DesktopModifier::Control => 0xffe3, DesktopModifier::Alt => 0xffe9, DesktopModifier::Meta => 0xffeb, _ => return Err(invalid("invalid modifier")) }; keys.push(self.keycode(sym)?.0); }
        if shift && !mods.contains(&DesktopModifier::Shift) { keys.push(self.keycode(0xffe1)?.0); }
        let result = (|| { for &m in &keys { self.press(KEY_PRESS_EVENT, m)?; } self.press(KEY_PRESS_EVENT, key)?; self.release(KEY_RELEASE_EVENT, key)?; for &m in keys.iter().rev() { self.release(KEY_RELEASE_EVENT, m)?; } Ok(()) })();
        if result.is_err() { let _ = self.release_all(); } result
    }
    pub(super) fn type_text(&mut self, text: &str) -> Result<()> { for c in text.chars() { self.key(&c.to_string(), &[])?; } Ok(()) }
    pub(super) fn release_all(&mut self) -> Result<()> { let mut failure = None; while let Some((kind, key)) = self.held.pop() { if let Err(e) = self.fake(kind, key, 0, 0) { failure.get_or_insert(e); } } failure.map_or(Ok(()), Err) }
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
impl Drop for X11 { fn drop(&mut self) { let _ = self.release_all(); let _ = self.border(false); } }

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut x11 = X11::connect(&display).unwrap();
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
