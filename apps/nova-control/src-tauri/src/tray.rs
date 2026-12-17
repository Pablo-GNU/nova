#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Settings,
    ToggleAvatar,
    Quit,
}

pub fn menu_action(id: &str) -> Option<Action> {
    match id {
        "open" => Some(Action::Open),
        "settings" => Some(Action::Settings),
        "avatar" => Some(Action::ToggleAvatar),
        "quit" => Some(Action::Quit),
        _ => None,
    }
}

pub fn parse_avatar_visibility(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|value| value.get("visible").and_then(|value| value.as_bool()))
        .unwrap_or(true)
}

pub fn serialize_avatar_visibility(visible: bool) -> String {
    serde_json::json!({"visible": visible}).to_string()
}

// None means visibility could not be determined; use both channels as a fail-safe.
pub fn proactive_delivery(visible: Option<bool>, minimized: bool, enabled: bool) -> (bool, bool) {
    match visible {
        None => (enabled, true),
        Some(visible) => {
            let hidden = !visible || minimized;
            (enabled && hidden, !enabled && hidden)
        }
    }
}

pub fn avatar_label(enabled: bool) -> &'static str {
    if enabled { "Desactivar widget" } else { "Activar widget" }
}

pub fn hide_on_close() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_matrix_including_visibility_error() {
        for visible in [Some(false), Some(true), None] {
            for minimized in [false, true] {
                for enabled in [false, true] {
                    let expected = match visible {
                        None => (enabled, true),
                        Some(value) => {
                            let hidden = !value || minimized;
                            (enabled && hidden, !enabled && hidden)
                        }
                    };
                    assert_eq!(proactive_delivery(visible, minimized, enabled), expected,
                        "visible={visible:?}, minimized={minimized}, enabled={enabled}");
                }
            }
        }
    }

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(menu_action("open"), Some(Action::Open));
        assert_eq!(menu_action("settings"), Some(Action::Settings));
        assert_eq!(menu_action("avatar"), Some(Action::ToggleAvatar));
        assert_eq!(menu_action("pending"), None);
        assert_eq!(menu_action("quit"), Some(Action::Quit));
        assert_eq!(menu_action("unknown"), None);
    }

    #[test]
    fn avatar_visibility_setting_and_label() {
        assert!(parse_avatar_visibility("{}"));
        assert!(parse_avatar_visibility("invalid"));
        assert!(parse_avatar_visibility("{\"visible\":null}"));
        assert!(parse_avatar_visibility("{\"visible\":true}"));
        assert!(!parse_avatar_visibility("{\"visible\":false}"));
        for visible in [true, false] {
            assert_eq!(parse_avatar_visibility(&serialize_avatar_visibility(visible)), visible);
        }
        assert_eq!(avatar_label(true), "Desactivar widget");
        assert_eq!(avatar_label(false), "Activar widget");
    }

    #[test]
    fn close_request_hides_instead_of_quitting() {
        assert!(hide_on_close());
    }
}
