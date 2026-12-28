//! Windows desktop implementation. All overlay windows belong to the overlay thread.
use super::{
    encode_screenshot,
    helpers::{frame_bars, parse_key, button_index, typing_plan, unicode_input,
        NamedKey, TypeAction, WindowInfo},
    DesktopBackend, LaunchWatch, Result,
};
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use nova_proto::{DesktopButton, DesktopModifier, ErrorCode, Screen};
use std::{os::windows::process::CommandExt, process::Command, sync::mpsc, thread};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{CreateSolidBrush, DeleteObject},
    System::{LibraryLoader::GetModuleHandleW,
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW,
            PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        Threading::{AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
            PROCESS_QUERY_LIMITED_INFORMATION}},
    UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
        KEYBDINPUT, MOUSEINPUT, MOUSEEVENTF_MOVE, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE},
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

fn visible_windows() -> Vec<WindowInfo> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        if IsWindowVisible(hwnd) != 0 && GetWindowTextLengthW(hwnd) > 0
            && GetWindow(hwnd, GW_OWNER).is_null()
        {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            let mut path = [0u16; 32768];
            let mut len = path.len() as u32;
            let image = if !process.is_null() {
                let result = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
                CloseHandle(process);
                if result != 0 { String::from_utf16_lossy(&path[..len as usize]) } else { String::new() }
            } else { String::new() };
            let image = image.rsplit('\\').next().unwrap_or("").to_owned();
            let windows = &mut *(data as *mut Vec<WindowInfo>);
            windows.push(WindowInfo { handle: hwnd as usize, pid, image });
        }
        1
    }
    let mut windows = Vec::new();
    // SAFETY: EnumWindows calls synchronously, and the callback receives this valid vector.
    unsafe { EnumWindows(Some(collect), &mut windows as *mut Vec<WindowInfo> as LPARAM); }
    windows
}

fn descendant_pids(root: u32) -> Vec<u32> {
    let mut pids = vec![root];
    // SAFETY: The snapshot and initialized entry are valid for the Toolhelp calls.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE { return pids; }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut processes = Vec::new();
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        loop {
            let count = pids.len();
            for &(pid, parent) in &processes {
                if pids.contains(&parent) && !pids.contains(&pid) { pids.push(pid); }
            }
            if pids.len() == count { break; }
        }
    }
    pids
}

struct ForegroundWindow {
    hwnd: HWND,
    attached: Option<(u32, u32)>,
}
impl super::foreground::Foreground for ForegroundWindow {
    fn iconic(&mut self) -> bool {
        // SAFETY: Win32 accepts a window handle and reports whether it is minimized.
        unsafe { IsIconic(self.hwnd) != 0 }
    }
    fn restore(&mut self) {
        // SAFETY: Win32 validates the window handle.
        unsafe { ShowWindowAsync(self.hwnd, SW_RESTORE); }
    }
    fn set(&mut self) {
        // SAFETY: Win32 validates the window handle.
        unsafe { SetForegroundWindow(self.hwnd); }
    }
    fn front(&mut self) -> bool {
        // SAFETY: GetForegroundWindow has no preconditions.
        unsafe { GetForegroundWindow() == self.hwnd }
    }
    fn neutral_input(&mut self) {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT {
                dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE,
                time: 0, dwExtraInfo: 0,
            } },
        };
        // SAFETY: The input points to one initialized mouse event for this call.
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32); }
    }
    fn hung(&mut self) -> bool {
        // SAFETY: Win32 accepts window handles, including a null foreground handle.
        unsafe { IsHungAppWindow(self.hwnd) != 0 || IsHungAppWindow(GetForegroundWindow()) != 0 }
    }
    fn attach(&mut self) -> bool {
        // SAFETY: The thread IDs are obtained from Win32; only successful attachments are saved.
        unsafe {
            let foreground = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
            let current = GetCurrentThreadId();
            if foreground == 0 || foreground == current {
                return false;
            }
            if AttachThreadInput(current, foreground, 1) == 0 {
                return false;
            }
            self.attached = Some((current, foreground));
            true
        }
    }
    fn bring_to_top(&mut self) -> bool {
        // SAFETY: Win32 validates the window handle.
        unsafe { BringWindowToTop(self.hwnd) != 0 }
    }
    fn detach(&mut self) {
        if let Some((current, foreground)) = self.attached.take() {
            // SAFETY: These thread IDs identify the attachment made above.
            unsafe { AttachThreadInput(current, foreground, 0); }
        }
    }
}
#[cfg(test)]
fn foreground_window(hwnd: HWND) -> bool {
    let mut system = ForegroundWindow { hwnd, attached: None };
    super::foreground::raise(&mut system);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        if super::foreground::Foreground::front(&mut system) { return true; }
        thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

struct WindowsLaunchWatch {
    before: Vec<WindowInfo>,
    program: String,
    pid: u32,
    pids: Vec<u32>,
    child: std::process::Child,
    started: std::time::Instant,
    candidate: super::foreground::Candidate,
    readiness: super::foreground::Readiness,
}

struct InputProbe(HWND);
impl super::foreground::InputProbe for InputProbe {
    fn foreground(&mut self) -> bool {
        // SAFETY: Win32 validates the handle.
        unsafe { !self.0.is_null() && GetForegroundWindow() == self.0 }
    }
    fn visible(&mut self) -> bool {
        // SAFETY: Win32 validates the handle.
        unsafe { IsWindowVisible(self.0) != 0 }
    }
    fn hung(&mut self) -> bool {
        // SAFETY: Win32 validates the handle.
        unsafe { IsHungAppWindow(self.0) != 0 }
    }
    fn responsive(&mut self) -> bool {
        let mut result = 0usize;
        // SAFETY: The result pointer is valid for this bounded call.
        unsafe { SendMessageTimeoutW(self.0, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 50,
            &mut result) != 0 }
    }
    fn focused_descendant(&mut self) -> super::foreground::Focus {
        use super::foreground::Focus;
        // SAFETY: Win32 validates the handle; the output structure is initialized.
        unsafe {
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(0, &mut info) == 0 { return Focus::Unknown; }
            if info.hwndFocus.is_null()
                || (info.hwndFocus != self.0 && IsChild(self.0, info.hwndFocus) == 0)
            {
                return Focus::NoFocus;
            }
            Focus::Focused(info.hwndFocus as usize)
        }
    }
}

impl LaunchWatch for WindowsLaunchWatch {
    fn poll(&mut self, last: bool) -> Result<Option<isize>> {
        for pid in descendant_pids(self.pid) {
            if !self.pids.contains(&pid) { self.pids.push(pid); }
        }
        let status = self.child.try_wait().map_err(internal)?;
        let reuse = super::reuse_allowed(last, status.is_some_and(|s| s.success()),
            self.started.elapsed());
        let after = visible_windows();
        // SAFETY: GetForegroundWindow has no preconditions.
        let front = unsafe { GetForegroundWindow() };
        let front = (!front.is_null()).then_some(front as usize);
        let found = super::choose_stable_window(&self.before, &after, &self.program, &self.pids,
            last, reuse, self.started.elapsed(), &mut self.candidate,
            status.is_some_and(|s| s.success()), front);
        let found = found.filter(|w| status.is_none_or(|s| s.success())
            || !self.before.iter().any(|old| old.handle == *w));
        if found.is_none() {
            if let Some(error) = status.and_then(|s| super::launch_failure(last, s)) {
                return Err(error);
            }
        }
        Ok(found.map(|window| window as isize))
    }
    fn focus(&mut self, window: isize) -> Result<()> {
        super::foreground::raise(&mut ForegroundWindow { hwnd: window as HWND, attached: None });
        Ok(())
    }
    fn front(&mut self, window: isize) -> Result<bool> {
        Ok(super::foreground::Foreground::front(&mut ForegroundWindow {
            hwnd: window as HWND, attached: None,
        }))
    }
    fn ready(&mut self, window: isize) -> Result<bool> {
        let focus = super::foreground::input_focus(&mut InputProbe(window as HWND));
        Ok(self.readiness.observe(self.started.elapsed(), focus))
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
        let Some(mut watch) = self.launch_start(program, args)? else { return Ok(()); };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if let Some(window) = watch.poll(remaining.is_zero())? {
                watch.focus(window)?;
                let end = std::time::Instant::now() + std::time::Duration::from_millis(600);
                let mut seen = 0;
                while std::time::Instant::now() < end {
                    thread::sleep(std::time::Duration::from_millis(50));
                    if watch.front(window).unwrap_or(false) { seen += 1; } else { seen = 0; }
                    if seen == 2 { return Ok(()); }
                }
                return Err(internal("application opened but could not be brought to the front"));
            }
            if remaining.is_zero() {
                return Err(internal("application started but no window was verified in front"));
            }
            thread::sleep(remaining.min(std::time::Duration::from_millis(100)));
        }
    }
    fn launch_start(
        &mut self, program: &str, args: &[String],
    ) -> Result<Option<Box<dyn LaunchWatch>>> {
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        let before = visible_windows();
        let child = Command::new(program).args(args)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).spawn().map_err(internal)?;
        let pid = child.id();
        // SAFETY: The process ID comes from the child that was just spawned.
        unsafe { AllowSetForegroundWindow(pid); }
        Ok(Some(Box::new(WindowsLaunchWatch {
            before, program: program.into(), pid, pids: vec![pid], child,
            started: std::time::Instant::now(),
            candidate: super::foreground::Candidate::default(),
            readiness: super::foreground::Readiness::default(),
        })))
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
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};

    fn window_class(hwnd: HWND) -> String {
        let mut class = [0u16; 256];
        // SAFETY: The buffer is writable and its length is passed to Win32.
        let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        String::from_utf16_lossy(&class[..len.max(0) as usize])
    }

    fn front_description() -> String {
        // SAFETY: These calls accept the current foreground handle, including null.
        unsafe {
            let hwnd = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            let mut path = [0u16; 32768];
            let mut len = path.len() as u32;
            let image = if process.is_null() {
                "<unavailable>".to_owned()
            } else {
                let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
                CloseHandle(process);
                if ok == 0 { "<unavailable>".to_owned() }
                else { String::from_utf16_lossy(&path[..len as usize]) }
            };
            format!("handle={hwnd:?}, class={:?}, image={image:?}", window_class(hwnd))
        }
    }

    fn check(condition: bool, step: &str) {
        assert!(condition, "{step}; foreground: {}", front_description());
    }

    fn checked<T, E: std::fmt::Debug>(result: std::result::Result<T, E>, step: &str) -> T {
        result.unwrap_or_else(|error| panic!("{step}: {error:?}; foreground: {}", front_description()))
    }

    fn child_windows(hwnd: HWND) -> Vec<(HWND, String)> {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
            let children = &mut *(data as *mut Vec<(HWND, String)>);
            children.push((hwnd, window_class(hwnd)));
            1
        }
        let mut children = Vec::new();
        // SAFETY: EnumChildWindows invokes the callback synchronously with a valid vector.
        unsafe { EnumChildWindows(hwnd, Some(collect), &mut children as *mut _ as LPARAM); }
        children
    }

    fn find_editor(children: &[(HWND, String)]) -> Option<HWND> {
        children.iter().find(|(_, class)| {
            ["RichEditD2DPT", "RichEditD2D", "Edit"].iter()
                .any(|expected| class.eq_ignore_ascii_case(expected))
        }).map(|(handle, _)| *handle)
    }

    fn editor_text(hwnd: HWND) -> Option<String> {
        let mut buffer = [0u16; 1024];
        let mut length = 0usize;
        // SAFETY: The buffer is writable, and SendMessageTimeoutW bounds the wait.
        let sent = unsafe {
            SendMessageTimeoutW(hwnd, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as LPARAM,
                SMTO_ABORTIFHUNG, 200, &mut length)
        };
        if sent == 0 { None } else { Some(String::from_utf16_lossy(&buffer[..length.min(1023)])) }
    }

    struct CleanupResult {
        cleared: bool,
        closed: bool,
    }

    struct TestWindows {
        notepads: Vec<usize>,
        cover: HWND,
        pointer: Option<POINT>,
        typed: bool,
        cleanup_ran: bool,
    }

    impl TestWindows {
        fn new() -> Self {
            let mut point = POINT { x: 0, y: 0 };
            // SAFETY: point is a valid output buffer.
            let pointer = if unsafe { GetCursorPos(&mut point) } != 0 { Some(point) } else { None };
            Self {
                notepads: Vec::new(), cover: std::ptr::null_mut(), pointer, typed: false,
                cleanup_ran: false,
            }
        }

        fn cleanup(&mut self) -> CleanupResult {
            self.cleanup_ran = true;
            let mut cleared = true;
            let mut closed = true;
            // SAFETY: Handles in this guard belong to windows opened by this test only.
            unsafe {
                if !self.cover.is_null() {
                    DestroyWindow(self.cover);
                    self.cover = std::ptr::null_mut();
                }
                for &handle in self.notepads.iter().rev() {
                    let hwnd = handle as HWND;
                    if IsWindow(hwnd) == 0 { continue; }
                    if self.typed {
                        foreground_window(hwnd);
                        let mut backend = WindowsBackend::new();
                        let moved = GetForegroundWindow() == hwnd
                            && backend.key("end", &[DesktopModifier::Control]).is_ok();
                        let selected = moved && GetForegroundWindow() == hwnd
                            && backend.key("home", &[DesktopModifier::Control, DesktopModifier::Shift])
                                .is_ok();
                        let deleted = selected && GetForegroundWindow() == hwnd
                            && backend.key("delete", &[]).is_ok();
                        let editor = find_editor(&child_windows(hwnd));
                        let deadline = std::time::Instant::now()
                            + std::time::Duration::from_secs(2);
                        let mut empty = false;
                        while deleted && std::time::Instant::now() < deadline {
                            if editor.and_then(editor_text).as_deref() == Some("") {
                                empty = true;
                                break;
                            }
                            thread::sleep(std::time::Duration::from_millis(50));
                        }
                        if !empty {
                            cleared = false;
                            closed = false;
                            continue;
                        }
                    }
                    if PostMessageW(hwnd, WM_CLOSE, 0, 0) == 0 { closed = false; }
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                    while IsWindow(hwnd) != 0 && std::time::Instant::now() < deadline {
                        thread::sleep(std::time::Duration::from_millis(50));
                    }
                    closed &= IsWindow(hwnd) == 0;
                }
                if let Some(point) = self.pointer.take() {
                    closed &= SetCursorPos(point.x, point.y) != 0;
                }
            }
            CleanupResult { cleared, closed }
        }
    }

    impl Drop for TestWindows {
        fn drop(&mut self) {
            if !self.cleanup_ran {
                let result = self.cleanup();
                if !result.cleared || !result.closed {
                    eprintln!("cleanup failed; foreground: {}", front_description());
                }
            }
        }
    }

    fn launch_new_notepad(backend: &mut WindowsBackend, windows: &mut TestWindows) -> HWND {
        let before = visible_windows();
        let result = backend.launch("notepad.exe", &[]);
        let after = visible_windows();
        for window in &after {
            if window.image.eq_ignore_ascii_case("notepad.exe")
                && !before.iter().any(|old| old.handle == window.handle)
            {
                windows.notepads.push(window.handle);
            }
        }
        checked(result, "launch Notepad");
        // SAFETY: GetForegroundWindow has no preconditions.
        let hwnd = unsafe { GetForegroundWindow() };
        let is_new = after.iter().any(|w| w.handle == hwnd as usize
            && w.image.eq_ignore_ascii_case("notepad.exe"))
            && !before.iter().any(|w| w.handle == hwnd as usize);
        check(is_new, "launch: foreground must be a new Notepad window");
        hwnd
    }

    #[test]
    #[ignore = "launches Notepad on an interactive Windows desktop"]
    fn live_launch_foregrounds_new_window() {
        let mut windows = TestWindows::new();
        let mut backend = WindowsBackend::new();
        launch_new_notepad(&mut backend, &mut windows);
        launch_new_notepad(&mut backend, &mut windows);
        check(windows.cleanup().closed, "close test Notepad windows");
    }

    #[test]
    #[ignore = "uses Notepad and input on an interactive Windows desktop"]
    fn live_notepad_end_to_end() {
        let mut windows = TestWindows::new();
        check(windows.pointer.is_some(), "save pointer position");
        let mut backend = WindowsBackend::new();
        let hwnd = launch_new_notepad(&mut backend, &mut windows);
        // SAFETY: The output structures are valid and hwnd is a new Notepad window.
        unsafe {
            let mut rect: RECT = std::mem::zeroed();
            check(GetWindowRect(hwnd, &mut rect) != 0, "get Notepad window rectangle");
            let mut client: RECT = std::mem::zeroed();
            check(GetClientRect(hwnd, &mut client) != 0, "get Notepad client rectangle");
            let mut centre = POINT {
                x: (client.left + client.right) / 2,
                y: (client.top + client.bottom) / 2,
            };
            check(ClientToScreen(hwnd, &mut centre) != 0, "convert client centre to screen");
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "Nova test cover\0".encode_utf16().collect();
            windows.cover = CreateWindowExW(
                0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                rect.left, rect.top, 300, 180, std::ptr::null_mut(), std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()), std::ptr::null(),
            );
            check(!windows.cover.is_null(), "create covering window");
            foreground_window(windows.cover);
            check(GetForegroundWindow() == windows.cover, "foreground covering window");
            let (bytes, view_w, view_h) = checked(
                backend.screenshot(0, Some(1568)), "capture screenshot",
            );
            let decoded = checked(image::load_from_memory(&bytes), "decode screenshot");
            check(decoded.width() == view_w && decoded.height() == view_h,
                "verify screenshot dimensions");
            check(view_w >= 1500, "verify screenshot width is at least 1500 pixels");
            eprintln!("screenshot: {view_w}x{view_h}, {} bytes", bytes.len());
            let screen = backend.screen().unwrap_or_else(|| {
                panic!("get screen dimensions; foreground: {}", front_description())
            });
            check(centre.x >= 0 && centre.y >= 0 && centre.x < screen.width as i32
                && centre.y < screen.height as i32, "Notepad centre must be on display 0");
            let to_view = |real: i32, real_size: u32, view_size: u32| {
                (((real as f64 + 0.5) * view_size as f64 / real_size as f64) - 0.5).round()
            };
            let to_real = |view: f64, real_size: u32, view_size: u32| {
                (((view + 0.5) * real_size as f64 / view_size as f64) - 0.5).round() as i32
            };
            let x = to_real(to_view(centre.x, screen.width, view_w), screen.width, view_w);
            let y = to_real(to_view(centre.y, screen.height, view_h), screen.height, view_h);
            check(DestroyWindow(windows.cover) != 0, "destroy covering window");
            windows.cover = std::ptr::null_mut();
            checked(backend.pointer_move(x, y), "move pointer to Notepad");
            checked(backend.click(DesktopButton::Left, 1), "click Notepad");
            check(GetForegroundWindow() == hwnd, "click must foreground Notepad");
            windows.typed = true;
            checked(backend.type_text("Hola, qué tal. ¿Año €5?"), "type Notepad text");
            let children = child_windows(hwnd);
            let editor = find_editor(&children);
            let classes: Vec<_> = children.iter().map(|(_, class)| class.as_str()).collect();
            check(editor.is_some(), &format!("find Notepad editor; child classes: {classes:?}"));
            let editor = editor.unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let text = loop {
                let text = editor_text(editor);
                if text.as_deref() == Some("Hola, qué tal. ¿Año €5?")
                    || std::time::Instant::now() >= deadline
                {
                    break text;
                }
                thread::sleep(std::time::Duration::from_millis(50));
            };
            check(text.as_deref() == Some("Hola, qué tal. ¿Año €5?"),
                &format!("read Notepad text: {text:?}"));
        }
        let cleanup = windows.cleanup();
        check(cleanup.cleared, "select with Ctrl+Shift+Home and delete");
        check(cleanup.closed, "clean up Notepad and restore pointer");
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
