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

pub fn widget_visible(enabled: bool, main_visible: bool) -> bool {
    enabled && !main_visible
}

pub fn proactive_delivery(main_visible: bool, widget_enabled: bool) -> (bool, bool) {
    (widget_visible(widget_enabled, main_visible), !main_visible && !widget_enabled)
}

pub fn widget_visible_with_minimized(enabled: bool, visible: bool, minimized: bool) -> bool {
    widget_visible(enabled, visible && !minimized)
}

pub fn visibility_or_hidden<E>(visible: Result<bool, E>) -> bool {
    visible.unwrap_or(false)
}

pub fn proactive_delivery_with_minimized(visible: bool, minimized: bool, enabled: bool) -> (bool, bool) {
    proactive_delivery(visible && !minimized, enabled)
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
    fn widget_visibility_requires_enabled_and_hidden_main() {
        assert!(!widget_visible(false, false));
        assert!(!widget_visible(false, true));
        assert!(widget_visible(true, false));
        assert!(!widget_visible(true, true));
    }

    #[test]
    fn proactive_delivery_respects_visibility_and_preference() {
        assert_eq!(proactive_delivery(false, true), (true, false));
        assert_eq!(proactive_delivery(false, false), (false, true));
        assert_eq!(proactive_delivery(true, true), (false, false));
        assert_eq!(proactive_delivery(true, false), (false, false));
    }

    #[test]
    fn minimized_main_is_hidden_for_widget_and_push() {
        for visible in [false, true] {
            for minimized in [false, true] {
                for enabled in [false, true] {
                    let hidden = !visible || minimized;
                    assert_eq!(widget_visible_with_minimized(enabled, visible, minimized), enabled && hidden);
                    assert_eq!(proactive_delivery_with_minimized(visible, minimized, enabled), (enabled && hidden, !enabled && hidden));
                }
            }
        }
    }

    #[test]
    fn visibility_query_error_uses_hidden_delivery_rule() {
        let visible = visibility_or_hidden(Err::<bool, _>("query failed"));
        assert_eq!(proactive_delivery_with_minimized(visible, false, true), (true, false));
        assert_eq!(proactive_delivery_with_minimized(visible, false, false), (false, true));
        assert!(visibility_or_hidden(Ok::<_, &str>(true)));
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
