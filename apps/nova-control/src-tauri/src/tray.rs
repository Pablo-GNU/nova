#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Pending,
    Quit,
}

pub fn menu_action(id: &str) -> Option<Action> {
    match id {
        "open" => Some(Action::Open),
        "pending" => Some(Action::Pending),
        "quit" => Some(Action::Quit),
        _ => None,
    }
}

pub fn hide_on_close() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(menu_action("open"), Some(Action::Open));
        assert_eq!(menu_action("pending"), Some(Action::Pending));
        assert_eq!(menu_action("quit"), Some(Action::Quit));
        assert_eq!(menu_action("unknown"), None);
    }

    #[test]
    fn close_request_hides_instead_of_quitting() {
        assert!(hide_on_close());
    }
}
