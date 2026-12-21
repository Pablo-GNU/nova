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

#[cfg(test)]
mod tests {
    use super::*;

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
