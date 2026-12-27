//! Platform-independent Windows foreground decision sequence.

pub(super) trait Foreground {
    fn iconic(&mut self) -> bool;
    fn restore(&mut self);
    fn set(&mut self);
    fn front(&mut self) -> bool;
    fn neutral_input(&mut self);
    fn hung(&mut self) -> bool;
    fn attach(&mut self) -> bool;
    fn bring_to_top(&mut self) -> bool;
    fn detach(&mut self);
}

pub(super) fn raise(system: &mut impl Foreground) -> bool {
    if system.iconic() {
        system.restore();
    }
    system.set();
    if system.front() {
        return true;
    }
    system.neutral_input();
    system.set();
    if system.front() {
        return true;
    }
    if !system.hung() && system.attach() {
        let _ = system.bring_to_top();
        system.set();
        system.detach();
    }
    system.front()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        calls: Vec<&'static str>,
        wins: usize,
        sets: usize,
        iconic: bool,
        top_ok: bool,
        hung: bool,
    }
    impl Foreground for Fake {
        fn iconic(&mut self) -> bool { self.calls.push("iconic"); self.iconic }
        fn restore(&mut self) { self.calls.push("restore"); }
        fn set(&mut self) { self.calls.push("set"); self.sets += 1; }
        fn front(&mut self) -> bool { self.sets == self.wins }
        fn neutral_input(&mut self) { self.calls.push("input"); }
        fn hung(&mut self) -> bool { self.hung }
        fn attach(&mut self) -> bool { self.calls.push("attach"); true }
        fn bring_to_top(&mut self) -> bool { self.calls.push("top"); self.top_ok }
        fn detach(&mut self) { self.calls.push("detach"); }
    }
    fn fake(wins: usize) -> Fake {
        Fake { calls: Vec::new(), wins, sets: 0, iconic: false, top_ok: true, hung: false }
    }
    #[test]
    fn foreground_steps_stop_on_success() {
        for (win, expected) in [
            (1, vec!["iconic", "set"]),
            (2, vec!["iconic", "set", "input", "set"]),
            (3, vec!["iconic", "set", "input", "set", "attach", "top", "set", "detach"]),
        ] {
            let mut system = fake(win);
            assert!(raise(&mut system));
            assert_eq!(system.calls, expected);
        }
    }
    #[test]
    fn foreground_restores_minimised_and_reports_failure() {
        let mut system = fake(99);
        system.iconic = true;
        assert!(!raise(&mut system));
        assert_eq!(&system.calls[..3], ["iconic", "restore", "set"]);
        assert!(system.calls.contains(&"detach"));
        assert!(!system.calls.contains(&"wait"));
    }
    #[test]
    fn foreground_skips_attach_when_hung() {
        let mut system = fake(99);
        system.hung = true;
        assert!(!raise(&mut system));
        assert!(!system.calls.contains(&"attach"));
        assert!(!system.calls.contains(&"wait"));
    }
    #[test]
    fn foreground_detaches_after_error() {
        let mut system = fake(99);
        system.top_ok = false;
        assert!(!raise(&mut system));
        assert!(system.calls.contains(&"detach"));
    }
}
