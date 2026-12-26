//! Windows desktop implementation. All overlay windows belong to the overlay thread.
use super::{
    encode_screenshot,
    helpers::{frame_bars, parse_key, button_index, typing_plan, unicode_input, choose_new_window,
        NamedKey, TypeAction},
    DesktopBackend, Result,
};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use nova_proto::{DesktopButton, DesktopModifier, ErrorCode, Screen};
use std::{os::windows::process::CommandExt, process::Command, sync::mpsc, thread};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{CreateSolidBrush, DeleteObject},
    System::{LibraryLoader::GetModuleHandleW, Threading::{AttachThreadInput, GetCurrentThreadId}},
    UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE},
    UI::WindowsAndMessaging::*,
};

fn internal(e: impl std::fmt::Display) -> (ErrorCode, String) { (ErrorCode::Internal, e.to_string()) }
fn invalid(s: &str) -> (ErrorCode, String) { (ErrorCode::Invalid, s.into()) }

fn send_unicode(c: char) -> Result<()> {
    // KEYEVENTF_UNICODE sends each UTF-16 unit as a key-down followed by its key-up.
    let inputs: Vec<INPUT> = unicode_input(c).into_iter().map(|(unit, key_up)| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT {
            wVk: 0,
            wScan: unit,
            dwFlags: KEYEVENTF_UNICODE | if key_up { KEYEVENTF_KEYUP } else { 0 },
            time: 0,
            dwExtraInfo: 0,
        } },
    }).collect();
    // SAFETY: The input array is valid for the duration of the call and has the stated size.
    let sent = unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32)
    };
    if sent != inputs.len() as u32 {
        return Err(internal(format!("SendInput sent {sent} of {} events", inputs.len())));
    }
    Ok(())
}

fn visible_windows() -> Vec<(usize, u32)> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        if IsWindowVisible(hwnd) != 0 && GetWindowTextLengthW(hwnd) > 0
            && GetWindow(hwnd, GW_OWNER).is_null()
        {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let windows = &mut *(data as *mut Vec<(usize, u32)>);
            windows.push((hwnd as usize, pid));
        }
        1
    }
    let mut windows = Vec::new();
    // SAFETY: EnumWindows calls synchronously, and the callback receives this valid vector.
    unsafe { EnumWindows(Some(collect), &mut windows as *mut Vec<(usize, u32)> as LPARAM); }
    windows
}

fn foreground_window(hwnd: HWND) {
    // SAFETY: Window handles are used only with Win32 APIs; thread input is always detached.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            return;
        }
        let foreground = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        let current_thread = GetCurrentThreadId();
        if foreground_thread != 0 && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, 1) != 0
        {
            SetForegroundWindow(hwnd);
            AttachThreadInput(current_thread, foreground_thread, 0);
        }
        let _raised = GetForegroundWindow() == hwnd;
    }
}

pub(super) struct WindowsBackend {
    input: Option<Enigo>,
    held_keys: Vec<Key>,
    held_buttons: Vec<Button>,
    overlay: Option<Overlay>,
}
impl WindowsBackend {
    pub(super) fn new() -> Self {
        Self { input: Enigo::new(&Settings::default()).ok(), held_keys: Vec::new(), held_buttons: Vec::new(), overlay: None }
    }
    fn input(&mut self) -> Result<&mut Enigo> { self.input.as_mut().ok_or_else(|| internal("input unavailable")) }
    fn press_key(&mut self, key: Key) -> Result<()> {
        self.input()?.key(key, Direction::Press).map_err(internal)?;
        self.held_keys.push(key);
        Ok(())
    }
    fn release_key(&mut self, key: Key) -> Result<()> {
        self.input()?.key(key, Direction::Release).map_err(internal)?;
        if let Some(i) = self.held_keys.iter().rposition(|k| *k == key) { self.held_keys.remove(i); }
        Ok(())
    }
}
fn key_name(name: &str) -> Result<Key> {
    let key = match parse_key(name).ok_or_else(|| invalid("invalid key"))? {
        NamedKey::Enter => Key::Return, NamedKey::Tab => Key::Tab, NamedKey::Escape => Key::Escape,
        NamedKey::Backspace => Key::Backspace, NamedKey::Delete => Key::Delete, NamedKey::Insert => Key::Insert,
        NamedKey::Home => Key::Home, NamedKey::End => Key::End, NamedKey::PageUp => Key::PageUp, NamedKey::PageDown => Key::PageDown,
        NamedKey::Left => Key::LeftArrow, NamedKey::Right => Key::RightArrow, NamedKey::Up => Key::UpArrow, NamedKey::Down => Key::DownArrow,
        NamedKey::Space => Key::Space, NamedKey::Character(c) => Key::Unicode(c),
    };
    Ok(key)
}
fn modifier(m: DesktopModifier) -> Result<Key> {
    match m { DesktopModifier::Shift => Ok(Key::Shift), DesktopModifier::Control => Ok(Key::Control), DesktopModifier::Alt => Ok(Key::Alt), DesktopModifier::Meta => Ok(Key::Meta), DesktopModifier::Unknown => Err(invalid("invalid modifier")) }
}
fn button(b: DesktopButton) -> Result<Button> {
    match button_index(b) { Some(0) => Ok(Button::Left), Some(1) => Ok(Button::Middle), Some(2) => Ok(Button::Right), _ => Err(invalid("invalid button")) }
}
fn monitors() -> Result<Vec<xcap::Monitor>> {
    let mut monitors = xcap::Monitor::all().map_err(internal)?;
    monitors.sort_by_key(|m| !m.is_primary());
    Ok(monitors)
}
impl DesktopBackend for WindowsBackend {
    fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(Self::new()) }
    fn screen(&self) -> Option<Screen> {
        let monitors = monitors().ok()?;
        let m = monitors.first()?;
        Some(Screen { width: m.width(), height: m.height(), color: "rgba".into(), fps_max: 30 })
    }
    fn screenshot(&mut self, display: u32, max_dim: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
        let monitors = monitors()?;
        let monitor = monitors.get(display as usize).ok_or_else(|| invalid("invalid display"))?;
        let image = monitor.capture_image().map_err(internal)?;
        encode_screenshot(&image, max_dim)
    }
    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()> { self.input()?.move_mouse(x, y, Coordinate::Abs).map_err(internal) }
    fn click(&mut self, b: DesktopButton, count: u32) -> Result<()> {
        let b = button(b)?;
        for _ in 0..count {
            self.input()?.button(b, Direction::Press).map_err(internal)?;
            self.held_buttons.push(b);
            self.input()?.button(b, Direction::Release).map_err(internal)?;
            self.held_buttons.pop();
        }
        Ok(())
    }
    fn scroll(&mut self, x: i32, y: i32) -> Result<()> {
        if x != 0 { self.input()?.scroll(x, Axis::Horizontal).map_err(internal)?; }
        if y != 0 { self.input()?.scroll(y, Axis::Vertical).map_err(internal)?; }
        Ok(())
    }
    fn key(&mut self, name: &str, modifiers: &[DesktopModifier]) -> Result<()> {
        let key = key_name(name)?;
        let modifiers = modifiers.iter().copied().map(modifier).collect::<Result<Vec<_>>>()?;
        let result = (|| { for &m in &modifiers { self.press_key(m)?; } self.press_key(key)?; self.release_key(key)?; for &m in modifiers.iter().rev() { self.release_key(m)?; } Ok(()) })();
        if result.is_err() { let _ = self.release_all(); }
        result
    }
    fn type_text(&mut self, text: &str) -> Result<()> {
        for action in typing_plan(text) {
            let result = match action {
                TypeAction::Character(c) => send_unicode(c),
                TypeAction::Return => self.press_key(Key::Return)
                    .and_then(|()| self.release_key(Key::Return)),
                TypeAction::Tab => self.press_key(Key::Tab)
                    .and_then(|()| self.release_key(Key::Tab)),
                TypeAction::Pause(duration) => { thread::sleep(duration); continue; }
            };
            if result.is_err() { let _ = self.release_all(); }
            result?;
        }
        Ok(())
    }
    fn launch(&mut self, program: &str, args: &[String]) -> Result<()> {
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        let before = visible_windows();
        let child = Command::new(program).args(args)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).spawn().map_err(internal)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(hwnd) = choose_new_window(&before, &visible_windows(), child.id()) {
                foreground_window(hwnd as HWND);
                break;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() { break; }
            thread::sleep(remaining.min(std::time::Duration::from_millis(100)));
        }
        Ok(())
    }
    fn border(&mut self, show: bool) -> Result<()> {
        if show && self.overlay.is_none() { self.overlay = Some(Overlay::start()?); }
        if let Some(overlay) = &self.overlay { overlay.set(show)?; }
        Ok(())
    }
    fn release_all(&mut self) -> Result<()> {
        let mut failure = None;
        while let Some(key) = self.held_keys.last().copied() {
            if let Err(e) = self.release_key(key) { failure.get_or_insert(e); self.held_keys.pop(); }
        }
        while let Some(button) = self.held_buttons.pop() {
            if let Err(e) = self.input().and_then(|i| i.button(button, Direction::Release).map_err(internal)) { failure.get_or_insert(e); }
        }
        failure.map_or(Ok(()), Err)
    }
}
impl Drop for WindowsBackend { fn drop(&mut self) { let _ = self.release_all(); } }

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};

    #[test]
    #[ignore = "launches Notepad on an interactive Windows desktop"]
    fn live_launch_foregrounds_new_window() {
        let before = visible_windows();
        WindowsBackend::new().launch("notepad.exe", &[]).unwrap();
        // SAFETY: The foreground handle is checked against the pre-launch window list before close.
        unsafe {
            let hwnd = GetForegroundWindow();
            let after = visible_windows();
            assert!(after.iter().any(|&(handle, _)| handle == hwnd as usize));
            assert!(!before.iter().any(|&(handle, _)| handle == hwnd as usize));
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            assert!(!process.is_null(), "could not inspect foreground process");
            let mut path = [0u16; 32768];
            let mut len = path.len() as u32;
            let result = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
            CloseHandle(process);
            assert_ne!(result, 0, "could not inspect foreground process image");
            let path = String::from_utf16_lossy(&path[..len as usize]);
            assert!(path.to_ascii_lowercase().ends_with("\\notepad.exe"));
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn live_type_text_into_edit_control() {
        // An off-screen visible edit can receive real keyboard input without appearing on screen.
        unsafe {
            let class: Vec<u16> = "EDIT\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), WS_POPUP | WS_VISIBLE | ES_MULTILINE as u32,
                -32000, -32000, 300, 100, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null());
            assert!(!hwnd.is_null(), "CreateWindowExW failed: {}", std::io::Error::last_os_error());
            struct Window(HWND);
            impl Drop for Window { fn drop(&mut self) { unsafe { DestroyWindow(self.0); } } }
            let _window = Window(hwnd);
            assert_ne!(SetForegroundWindow(hwnd), 0, "could not foreground test edit");
            SetFocus(hwnd);
            assert_eq!(GetFocus(), hwnd, "test edit did not receive focus");
            let mut backend = WindowsBackend::new();
            backend.type_text("hola que tal").unwrap();
            backend.type_text("¡Hola, qué tal! ¿Año €5? 🦀").unwrap();
            let mut msg = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut buffer = [0u16; 64];
            let len = SendMessageW(hwnd, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as LPARAM) as usize;
            assert_eq!(String::from_utf16(&buffer[..len]).unwrap(),
                "hola que tal¡Hola, qué tal! ¿Año €5? 🦀");
        }
    }
}

const OVERLAY_MESSAGE: u32 = WM_APP + 1;
type OverlayCommand = (bool, mpsc::Sender<std::result::Result<(), String>>);
struct Overlay { thread_id: u32, tx: mpsc::Sender<OverlayCommand> }
impl Overlay {
    fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<OverlayCommand>();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            // SAFETY: This thread owns the message queue, registered class, brush and
            // frame windows; pointers passed to Win32 stay valid for each call and
            // windows are destroyed before their class and brush are released.
            unsafe {
            let mut msg = std::mem::zeroed();
            // Create the thread message queue before publishing its ID.
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let name: Vec<u16> = "NovaDesktopBorder\0".encode_utf16().collect();
            let instance = GetModuleHandleW(std::ptr::null());
            let brush = CreateSolidBrush(0x00F65C8B);
            let class = WNDCLASSW { lpfnWndProc: Some(frame_proc), hInstance: instance, hbrBackground: brush, lpszClassName: name.as_ptr(), ..std::mem::zeroed() };
            if brush.is_null() || RegisterClassW(&class) == 0 {
                if !brush.is_null() { DeleteObject(brush); }
                return;
            }
            let _ = ready_tx.send(GetCurrentThreadId());
            let mut windows: Vec<HWND> = Vec::new();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == OVERLAY_MESSAGE {
                    while let Ok((show, reply)) = rx.try_recv() {
                        for hwnd in windows.drain(..) { DestroyWindow(hwnd); }
                        let result = if show { create_frames(&mut windows) } else { Ok(()) };
                        if result.is_err() { for hwnd in windows.drain(..) { DestroyWindow(hwnd); } }
                        let _ = reply.send(result);
                    }
                } else { TranslateMessage(&msg); DispatchMessageW(&msg); }
            }
            for hwnd in windows { DestroyWindow(hwnd); }
            UnregisterClassW(name.as_ptr(), instance);
            DeleteObject(brush);
            }
        });
        let thread_id = ready_rx.recv().map_err(internal)?;
        Ok(Self { thread_id, tx })
    }
    fn set(&self, show: bool) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.tx.send((show, tx)).map_err(internal)?;
        // SAFETY: The ID was published by the overlay thread after its message
        // queue was created; posting contains no pointers or borrowed data.
        if unsafe { PostThreadMessageW(self.thread_id, OVERLAY_MESSAGE, 0, 0) } == 0 { return Err(internal(std::io::Error::last_os_error())); }
        rx.recv().map_err(internal)?.map_err(internal)
    }
}
impl Drop for Overlay {
    fn drop(&mut self) {
        // SAFETY: Posting WM_QUIT uses the published thread ID and no pointers.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0); }
    }
}
extern "system" fn frame_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Windows supplies the callback arguments unchanged for its default window procedure.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
fn create_frames(windows: &mut Vec<HWND>) -> std::result::Result<(), String> {
    // SAFETY: Called on the overlay thread while its window class is registered.
    // The UTF-16 class name is NUL-terminated and lives through the Win32 calls;
    // created handles are retained for destruction by that same thread.
    unsafe {
    let name: Vec<u16> = "NovaDesktopBorder\0".encode_utf16().collect();
    let instance = GetModuleHandleW(std::ptr::null());
    (|| {
        for monitor in monitors().map_err(|e| e.1)? {
            for (x, y, w, h) in frame_bars(monitor.x(), monitor.y(), monitor.width(), monitor.height()) {
                if w == 0 || h == 0 { continue; }
                let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, name.as_ptr(), name.as_ptr(), WS_POPUP, x, y, w as i32, h as i32, std::ptr::null_mut(), std::ptr::null_mut(), instance, std::ptr::null());
                if hwnd.is_null() { return Err(std::io::Error::last_os_error().to_string()); }
                windows.push(hwnd);
                if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 { return Err(std::io::Error::last_os_error().to_string()); }
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        if windows.is_empty() { return Err("no monitors".into()); }
        Ok(())
    })()
    }
}
