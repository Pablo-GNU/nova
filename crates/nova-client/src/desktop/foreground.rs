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

#[derive(Default)]
struct Stable(Option<(usize, std::time::Duration)>);

impl Stable {
    fn observe(&mut self, now: std::time::Duration, value: Option<usize>,
        duration: std::time::Duration) -> bool {
        let Some(value) = value else { self.0 = None; return false; };
        let (old, since) = self.0.get_or_insert((value, now));
        if *old != value { *old = value; *since = now; }
        now.saturating_sub(*since) >= duration
    }
}

pub(super) trait InputProbe {
    fn foreground(&mut self) -> bool;
    fn visible(&mut self) -> bool;
    fn hung(&mut self) -> bool;
    fn responsive(&mut self) -> bool;
    fn focused_descendant(&mut self) -> Option<usize>;
}

pub(super) fn input_focus(probe: &mut impl InputProbe) -> Option<usize> {
    if !probe.foreground() || !probe.visible() || probe.hung() || !probe.responsive() {
        return None;
    }
    let focus = probe.focused_descendant()?;
    if probe.foreground() { Some(focus) } else { None }
}

#[derive(Default)]
pub(super) struct Readiness(Stable);

impl Readiness {
    pub(super) fn observe(&mut self, now: std::time::Duration, focus: Option<usize>) -> bool {
        self.0.observe(now, focus, std::time::Duration::from_millis(150))
    }
}

#[derive(Default)]
pub(super) struct Candidate(Stable);

impl Candidate {
    pub(super) fn observe(&mut self, now: std::time::Duration, candidate: Option<usize>)
        -> Option<usize>
    {
        if self.0.observe(now, candidate, std::time::Duration::from_secs(1)) { candidate }
        else { None }
    }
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
    fn readiness_tracks_stable_focus_and_interruptions() {
        use std::time::Duration;
        let mut readiness = Readiness::default();
        let ms = |n| Duration::from_millis(n);
        assert!(!readiness.observe(ms(0), Some(1)));
        assert!(!readiness.observe(ms(100), Some(2)));
        assert!(!readiness.observe(ms(200), Some(3)));
        assert!(!readiness.observe(ms(349), Some(3)));
        assert!(readiness.observe(ms(350), Some(3)));
        assert!(!readiness.observe(ms(400), None));
        assert!(!readiness.observe(ms(500), Some(3)));
        assert!(readiness.observe(ms(650), Some(3)));
    }

    #[test]
    fn input_probe_rejects_hung_missing_focus_and_stolen_foreground() {
        struct Probe { front: bool, visible: bool, hung: bool, responds: bool, focus: Option<usize> }
        impl InputProbe for Probe {
            fn foreground(&mut self) -> bool { self.front }
            fn visible(&mut self) -> bool { self.visible }
            fn hung(&mut self) -> bool { self.hung }
            fn responsive(&mut self) -> bool { self.responds }
            fn focused_descendant(&mut self) -> Option<usize> { self.focus }
        }
        let mut p = Probe { front: true, visible: true, hung: false, responds: true,
            focus: Some(1) };
        assert_eq!(input_focus(&mut p), Some(1));
        p.focus = None;
        assert_eq!(input_focus(&mut p), None);
        p.focus = Some(1);
        p.hung = true;
        assert_eq!(input_focus(&mut p), None);
        p.hung = false;
        p.responds = false;
        assert_eq!(input_focus(&mut p), None);
        p.responds = true;
        p.front = false;
        assert_eq!(input_focus(&mut p), None);
        p.front = true;
        p.visible = false;
        assert_eq!(input_focus(&mut p), None);
    }

    #[test]
    fn candidate_requires_one_unchanged_new_window_for_one_second() {
        use std::time::Duration;
        let ms = |n| Duration::from_millis(n);
        let mut candidate = Candidate::default();
        assert_eq!(candidate.observe(ms(0), Some(1)), None);
        assert_eq!(candidate.observe(ms(999), Some(1)), None);
        assert_eq!(candidate.observe(ms(1000), Some(1)), Some(1));
        assert_eq!(candidate.observe(ms(1100), None), None);
        assert_eq!(candidate.observe(ms(2000), Some(2)), None);
        assert_eq!(candidate.observe(ms(2999), Some(2)), None);
        assert_eq!(candidate.observe(ms(3000), Some(2)), Some(2));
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
