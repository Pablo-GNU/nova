use std::sync::Mutex;

pub struct SessionRefs(Mutex<usize>);

impl SessionRefs {
    pub const fn new() -> Self { Self(Mutex::new(0)) }

    #[cfg(target_os = "ios")]
    pub fn restart<E>(&self, stop: impl FnOnce(), start: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
        let _count = self.0.lock().unwrap_or_else(|e| e.into_inner());
        stop();
        start()
    }

    pub fn acquire<'a, E>(&'a self, start: impl FnOnce() -> Result<(), E>, stop: &'a (dyn Fn() + Sync)) -> Result<SessionGuard<'a>, E> {
        let mut count = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *count == 0 { start()?; }
        *count += 1;
        Ok(SessionGuard { refs: self, stop })
    }
}

pub struct SessionGuard<'a> { refs: &'a SessionRefs, stop: &'a (dyn Fn() + Sync) }
impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        let mut count = self.refs.0.lock().unwrap_or_else(|e| e.into_inner());
        *count -= 1;
        if *count == 0 { (self.stop)(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn overlapping_users_only_activate_once_and_deactivate_after_last_drop() {
        let refs = SessionRefs::new();
        let starts = AtomicUsize::new(0);
        let stops = AtomicUsize::new(0);
        let start = || { starts.fetch_add(1, Ordering::SeqCst); Ok::<_, ()>(()) };
        let stop = || { stops.fetch_add(1, Ordering::SeqCst); };
        let input = refs.acquire(&start, &stop).unwrap();
        let output = refs.acquire(&start, &stop).unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        drop(input);
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        drop(output);
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        drop(refs.acquire(&start, &stop).unwrap());
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        assert_eq!(stops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn failed_activation_does_not_acquire_or_deactivate() {
        let refs = SessionRefs::new();
        let stops = AtomicUsize::new(0);
        let stop = || { stops.fetch_add(1, Ordering::SeqCst); };
        assert!(refs.acquire(|| Err::<(), _>(()), &stop).is_err());
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        drop(refs.acquire(|| Ok::<_, ()>(()), &stop).unwrap());
        assert_eq!(stops.load(Ordering::SeqCst), 1);
    }
}
