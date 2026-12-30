#[derive(Default)]
pub struct QuietNow {
    active: bool,
    until_ms: Option<u64>,
    held: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Show,
    ShowSilent,
    Hold,
}

impl QuietNow {
    pub fn update(&mut self, active: bool, until_ms: Option<u64>) {
        self.active = active;
        self.until_ms = until_ms;
    }

    pub fn is_active(&self, now_ms: u64) -> bool {
        self.active && self.until_ms.map_or(true, |until| now_ms < until)
    }

    pub fn plan(&mut self, session: &str, now_ms: u64) -> Plan {
        if !self.is_active(now_ms) {
            Plan::Show
        } else if is_permission(session) {
            Plan::ShowSilent
        } else {
            self.held = self.held.saturating_add(1);
            Plan::Hold
        }
    }

    pub fn take_summary(&mut self, now_ms: u64) -> Option<String> {
        if self.is_active(now_ms) || self.held == 0 {
            return None;
        }
        let count = std::mem::take(&mut self.held);
        Some(if count == 1 {
            "Mientras estabas en no molestar ha llegado 1 aviso.".to_owned()
        } else {
            format!("Mientras estabas en no molestar han llegado {count} avisos.")
        })
    }
}

pub fn is_permission(session: &str) -> bool {
    (session.starts_with("nova.action.") && !session.starts_with("nova.action.outcome."))
        || session.starts_with("nova.desktop:")
        || session.starts_with("nova.secret.confirm:")
        || session.starts_with("nova.schedule.confirm:")
        || session.starts_with("nova.skill.confirm:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_permissions_and_holds_until_expiry() {
        let mut quiet = QuietNow::default();
        assert_eq!(quiet.plan("other", 0), Plan::Show);
        quiet.update(true, Some(100));
        for session in [
            "nova.action.foo",
            "nova.desktop:1",
            "nova.secret.confirm:x",
            "nova.schedule.confirm:1",
            "nova.skill.confirm:abcdef",
        ] {
            assert_eq!(quiet.plan(session, 99), Plan::ShowSilent);
        }
        assert_eq!(quiet.plan("nova.action.outcome.foo", 99), Plan::Hold);
        assert_eq!(quiet.plan("other", 99), Plan::Hold);
        assert_eq!(quiet.take_summary(99), None);
        assert_eq!(
            quiet.take_summary(100).as_deref(),
            Some("Mientras estabas en no molestar han llegado 2 avisos.")
        );
        assert_eq!(quiet.take_summary(100), None);
        assert_eq!(quiet.plan("other", 100), Plan::Show);
    }

    #[test]
    fn manual_quiet_ends_on_update_and_singular_summary() {
        let mut quiet = QuietNow::default();
        quiet.update(true, None);
        assert!(quiet.is_active(u64::MAX));
        assert_eq!(quiet.plan("notice", 1), Plan::Hold);
        quiet.update(false, None);
        assert_eq!(
            quiet.take_summary(1).as_deref(),
            Some("Mientras estabas en no molestar ha llegado 1 aviso.")
        );
        assert_eq!(quiet.take_summary(1), None);
    }
}
