use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// The web integration must pass the sender to `RestartService::with_brain_jobs` and
/// select on the receiver in `serve`. After receiving the code, `serve` must call
/// `server.shutdown().await` and return that code from `main`.
pub fn shutdown_channel() -> (
    tokio::sync::mpsc::UnboundedSender<i32>,
    tokio::sync::mpsc::UnboundedReceiver<i32>,
) {
    tokio::sync::mpsc::unbounded_channel()
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RunningActivity {
    pub kind: String,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RestartError {
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("Ya se ha solicitado un reinicio")]
    AlreadyRequested,
    #[error("Hay una actualización del cerebro en marcha.")]
    Busy,
}

pub struct RestartService {
    under_systemd: bool,
    pending: Arc<AtomicBool>,
    shutdown: Arc<dyn Fn(i32) + Send + Sync>,
    jobs: Option<Arc<super::brain_jobs::BrainJobs>>,
}

impl RestartService {
    fn new(invocation_id: Option<&str>, shutdown: impl Fn(i32) + Send + Sync + 'static) -> Self {
        Self {
            under_systemd: invocation_id.is_some(),
            pending: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(shutdown),
            jobs: None,
        }
    }

    pub fn with_brain_jobs(
        invocation_id: Option<&str>,
        shutdown: impl Fn(i32) + Send + Sync + 'static,
        jobs: Arc<super::brain_jobs::BrainJobs>,
    ) -> Self {
        let mut service = Self::new(invocation_id, shutdown);
        service.jobs = Some(jobs);
        service
    }

    pub fn running(&self, source: impl FnOnce() -> Vec<RunningActivity>) -> Vec<RunningActivity> {
        source()
    }

    pub fn request_restart(&self) -> Result<RestartPermit, RestartError> {
        if !self.under_systemd {
            return Err(RestartError::Unsupported(
                "El reinicio solo está disponible cuando Nova funciona bajo systemd.",
            ));
        }
        if self.pending.swap(true, Ordering::AcqRel) {
            return Err(RestartError::AlreadyRequested);
        }
        let reservation = match &self.jobs {
            Some(jobs) => match jobs.reserve_restart() {
                Some(reservation) => Some(reservation),
                None => {
                    self.pending.store(false, Ordering::Release);
                    return Err(RestartError::Busy);
                }
            },
            None => None,
        };
        Ok(RestartPermit {
            pending: self.pending.clone(),
            shutdown: Some(self.shutdown.clone()),
            reservation,
        })
    }
}

/// The HTTP layer must call this only after the response has actually been sent.
pub struct RestartPermit {
    pending: Arc<AtomicBool>,
    shutdown: Option<Arc<dyn Fn(i32) + Send + Sync>>,
    reservation: Option<super::brain_jobs::RestartReservation>,
}

impl RestartPermit {
    pub fn response_sent(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            if let Some(reservation) = &mut self.reservation { reservation.commit(); }
            shutdown(75);
        }
    }
}

impl Drop for RestartPermit {
    fn drop(&mut self) {
        if self.shutdown.is_some() {
            self.pending.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn restart_refuses_cli_update_lock() {
        use crate::brain::operator;
        use crate::brain_jobs::{BrainJobs, Kind, Start};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 1));
        let service = RestartService::with_brain_jobs(Some("systemd"), |_| {}, jobs.clone());
        let cli = operator::lock(&path).unwrap();
        assert_eq!(service.request_restart().err(), Some(RestartError::Busy));
        drop(cli);
        let permit = service.request_restart().unwrap();
        assert_eq!(operator::lock(&path).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(jobs.start(Kind::Update), Start::Busy(None));
        drop(permit);
        drop(operator::lock(&path).unwrap());
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        while jobs.is_running() { std::thread::yield_now(); }
    }

    #[test]
    fn broken_operator_lock_does_not_prevent_restart() {
        use crate::brain_jobs::BrainJobs;
        let dir = tempfile::tempdir().unwrap();
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, dir.path().join("missing/lock"), || 1));
        let service = RestartService::with_brain_jobs(Some("systemd"), |_| {}, jobs);
        assert!(service.request_restart().is_ok());
    }

    #[test]
    fn brain_job_refuses_restart_and_reservation_blocks_new_jobs() {
        use crate::brain_jobs::{BrainJobs, Kind, Start};
        use std::sync::Condvar;
        let dir = tempfile::tempdir().unwrap();
        let wait = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = wait.clone();
        let jobs = Arc::new(BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
            let (lock, cond) = &*worker;
            let mut released = lock.lock().unwrap();
            while !*released { released = cond.wait(released).unwrap(); }
            0
        }, || false, dir.path().join("lock"), || 1));
        let service = RestartService::with_brain_jobs(Some("systemd"), |_| {}, jobs.clone());
        assert_eq!(jobs.start(Kind::Update), Start::Started);
        assert_eq!(service.request_restart().err(), Some(RestartError::Busy));
        let (lock, cond) = &*wait;
        *lock.lock().unwrap() = true;
        cond.notify_all();
        while jobs.is_running() { std::thread::yield_now(); }
        let permit = service.request_restart().unwrap();
        assert_eq!(jobs.start(Kind::Upgrade), Start::Busy(None));
        drop(permit);
        assert_eq!(jobs.start(Kind::Upgrade), Start::Started);
    }

    #[test]
    fn systemd_restart_returns_exit_code_after_response() {
        let result = Arc::new(Mutex::new(None));
        let captured = result.clone();
        let service = RestartService::new(Some("systemd"), move |code| {
            *captured.lock().unwrap() = Some(code);
        });
        let permit = service.request_restart().unwrap();
        assert_eq!(*result.lock().unwrap(), None);
        permit.response_sent();
        assert_eq!(*result.lock().unwrap(), Some(75));
    }

    #[test]
    fn answer_precedes_shutdown_and_duplicate_is_refused() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let service = RestartService::new(Some("systemd"), move |_| {
            captured.lock().unwrap().push("shutdown");
        });
        let permit = service.request_restart().unwrap();
        assert_eq!(service.request_restart().err(), Some(RestartError::AlreadyRequested));
        events.lock().unwrap().push("answer sent");
        permit.response_sent();
        assert_eq!(*events.lock().unwrap(), vec!["answer sent", "shutdown"]);
    }

    #[test]
    fn unsupported_unit_does_not_shutdown() {
        let service = RestartService::new(None, |_| panic!("must not shutdown"));
        let error = service.request_restart().err().unwrap();
        assert!(matches!(error, RestartError::Unsupported(_)));
        assert!(error.to_string().contains("systemd"));
    }

    #[test]
    fn dropped_response_does_not_shutdown() {
        let service = RestartService::new(Some("systemd"), |_| panic!("must not shutdown"));
        drop(service.request_restart().unwrap());
        assert!(service.request_restart().is_ok());
    }
}
