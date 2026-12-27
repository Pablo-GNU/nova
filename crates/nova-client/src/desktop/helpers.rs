/// Four rectangles, in virtual-desktop coordinates, inset at the monitor edge.
#[cfg(any(windows, target_os = "linux", test))]
pub(super) fn frame_bars(x: i32, y: i32, width: u32, height: u32) -> [(i32, i32, u32, u32); 4] {
    let horizontal = height.min(6);
    let vertical = width.min(6);
    let middle = height.saturating_sub(horizontal.saturating_mul(2));
    [
        (x, y, width, horizontal),
        (x, y.saturating_add((height - horizontal) as i32), width, horizontal),
        (x, y.saturating_add(horizontal as i32), vertical, middle),
        (x.saturating_add((width - vertical) as i32), y.saturating_add(horizontal as i32), vertical, middle),
    ]
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NamedKey { Enter, Tab, Escape, Backspace, Delete, Insert, Home, End, PageUp, PageDown, Left, Right, Up, Down, Space, Character(char) }

#[cfg(any(windows, test))]
pub(super) fn parse_key(name: &str) -> Option<NamedKey> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => NamedKey::Enter, "tab" => NamedKey::Tab, "escape" | "esc" => NamedKey::Escape,
        "backspace" => NamedKey::Backspace, "delete" => NamedKey::Delete, "insert" => NamedKey::Insert,
        "home" => NamedKey::Home, "end" => NamedKey::End, "pageup" => NamedKey::PageUp, "pagedown" => NamedKey::PageDown,
        "left" | "arrowleft" => NamedKey::Left, "right" | "arrowright" => NamedKey::Right,
        "up" | "arrowup" => NamedKey::Up, "down" | "arrowdown" => NamedKey::Down, "space" => NamedKey::Space,
        _ => { let mut chars = name.chars(); let c = chars.next()?; if chars.next().is_some() { return None; } NamedKey::Character(c) }
    })
}

#[cfg(any(windows, test))]
pub(super) fn button_index(b: nova_proto::DesktopButton) -> Option<u8> {
    match b { nova_proto::DesktopButton::Left => Some(0), nova_proto::DesktopButton::Middle => Some(1), nova_proto::DesktopButton::Right => Some(2), nova_proto::DesktopButton::Unknown => None }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TypeAction { Character(char), Return, Tab, Pause(std::time::Duration) }

#[cfg(any(windows, test))]
pub(super) const TYPE_PAUSE: std::time::Duration = std::time::Duration::from_millis(12);

#[cfg(any(windows, test))]
pub(super) fn typing_plan(text: &str) -> Vec<TypeAction> {
    let mut actions = Vec::new();
    for (index, c) in text.chars().enumerate() {
        if index != 0 { actions.push(TypeAction::Pause(TYPE_PAUSE)); }
        actions.push(match c { '\n' => TypeAction::Return, '\t' => TypeAction::Tab, c => TypeAction::Character(c) });
    }
    actions
}

pub(super) fn reuse_allowed(last: bool, ended: bool, elapsed: std::time::Duration) -> bool {
    last || (ended && elapsed >= std::time::Duration::from_millis(700))
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug)]
pub(super) struct WindowInfo {
    pub handle: usize,
    pub pid: u32,
    pub image: String,
}

#[cfg(any(windows, test))]
pub(super) fn choose_window(
    before: &[WindowInfo], after: &[WindowInfo], program: &str, pids: &[u32], deadline: bool,
    reuse: bool,
) -> Option<usize> {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = if name.to_ascii_lowercase().ends_with(".exe") {
        name.to_ascii_lowercase()
    } else {
        format!("{}.exe", name.to_ascii_lowercase())
    };
    let is_new = |w: &WindowInfo| !before.iter().any(|old| old.handle == w.handle);
    let matches = |w: &WindowInfo| w.image.eq_ignore_ascii_case(&name) || pids.contains(&w.pid);
    if let Some(window) = after.iter().find(|w| is_new(w) && matches(w)) {
        return Some(window.handle);
    }
    let mut candidates = after.iter().filter(|w| is_new(w)
        && !w.image.eq_ignore_ascii_case("nova-client.exe")
        && !w.image.eq_ignore_ascii_case("nova-control.exe"));
    if let Some(first) = candidates.next() {
        return if deadline && candidates.next().is_none() { Some(first.handle) } else { None };
    }
    if reuse { after.iter().find(|w| matches(w)).map(|window| window.handle) } else { None }
}

#[cfg(any(windows, test))]
pub(super) fn unicode_input(c: char) -> Vec<(u16, bool)> {
    let mut buffer = [0; 2];
    let mut events = Vec::new();
    for &unit in c.encode_utf16(&mut buffer).iter() {
        events.push((unit, false));
        events.push((unit, true));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_waits_for_grace_and_exit_or_last_attempt() {
        use std::time::Duration;
        assert!(!reuse_allowed(false, true, Duration::from_millis(699)));
        assert!(reuse_allowed(false, true, Duration::from_millis(700)));
        assert!(!reuse_allowed(false, false, Duration::from_secs(5)));
        assert!(reuse_allowed(true, false, Duration::ZERO));
    }

    #[test]
    fn new_window_prefers_child_and_ignores_existing_windows() {
        let window = |handle, pid, image: &str| WindowInfo { handle, pid, image: image.into() };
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
        assert_eq!(choose_window(&stacked, &stacked, "missing", &[], true, true), None);
        let mut after = unrelated.clone();
        after.insert(0, window(3, 30, "NOTEPAD.EXE"));
        assert_eq!(choose_window(&before, &after, "notepad.exe", &[40], false, false), Some(3));
        after.insert(0, window(4, 41, "child.exe"));
        assert_eq!(choose_window(&before, &after, "otherapp", &[40, 41], false, false), Some(4));
        assert_eq!(choose_window(&[], &after, "missing", &[], true, true), None);
    }

    #[test]
    fn unicode_input_pairs_each_utf16_unit() {
        assert_eq!(unicode_input('H'), vec![(0x0048, false), (0x0048, true)]);
        assert_eq!(unicode_input('á'), vec![(0x00e1, false), (0x00e1, true)]);
        assert_eq!(unicode_input('¿'), vec![(0x00bf, false), (0x00bf, true)]);
        assert_eq!(unicode_input('€'), vec![(0x20ac, false), (0x20ac, true)]);
        assert_eq!(unicode_input('🦀'), vec![
            (0xd83e, false), (0xd83e, true), (0xdd80, false), (0xdd80, true),
        ]);
    }

    #[test]
    fn typing_plan_splits_unicode_and_paces_only_between_characters() {
        use TypeAction::*;
        let pause = Pause(std::time::Duration::from_millis(12));
        assert_eq!(typing_plan(""), vec![]);
        assert_eq!(typing_plan("é"), vec![Character('é')]);
        assert_eq!(typing_plan("a\n\t🦀"), vec![Character('a'), pause, Return, pause, Tab, pause, Character('🦀')]);
        let expected = "hola que tal".chars().flat_map(|c| [pause, Character(c)]).skip(1).collect::<Vec<_>>();
        assert_eq!(typing_plan("hola que tal"), expected);
    }

    #[test]
    fn key_names_and_buttons_are_validated() {
        use nova_proto::DesktopButton;
        assert_eq!(parse_key("ENTER"), Some(NamedKey::Enter));
        assert_eq!(parse_key("arrowleft"), Some(NamedKey::Left));
        assert_eq!(parse_key("é"), Some(NamedKey::Character('é')));
        assert_eq!(parse_key("not-a-key"), None);
        assert_eq!(button_index(DesktopButton::Left), Some(0));
        assert_eq!(button_index(DesktopButton::Middle), Some(1));
        assert_eq!(button_index(DesktopButton::Right), Some(2));
        assert_eq!(button_index(DesktopButton::Unknown), None);
    }

    #[test]
    fn frame_bars_cover_monitor_edges_and_handle_small_displays() {
        assert_eq!(frame_bars(-100, 20, 200, 100), [(-100, 20, 200, 6), (-100, 114, 200, 6), (-100, 26, 6, 88), (94, 26, 6, 88)]);
        assert_eq!(frame_bars(0, 0, 4, 4), [(0, 0, 4, 4), (0, 0, 4, 4), (0, 4, 4, 0), (0, 4, 4, 0)]);
    }
}
