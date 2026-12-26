use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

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
}

pub struct RestartService {
    clean_exit_restarts: bool,
    pending: Arc<AtomicBool>,
    shutdown: Arc<dyn Fn() + Send + Sync>,
}

impl RestartService {
    pub fn new(clean_exit_restarts: bool, shutdown: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            clean_exit_restarts,
            pending: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(shutdown),
        }
    }

    pub fn running(&self, source: impl FnOnce() -> Vec<RunningActivity>) -> Vec<RunningActivity> {
        source()
    }

    pub fn request_restart(&self) -> Result<RestartPermit, RestartError> {
        if !self.clean_exit_restarts {
            return Err(RestartError::Unsupported(
                "El servicio no reinicia tras una salida normal; necesita Restart=always.",
            ));
        }
        if self.pending.swap(true, Ordering::AcqRel) {
            return Err(RestartError::AlreadyRequested);
        }
        Ok(RestartPermit {
            pending: self.pending.clone(),
            shutdown: Some(self.shutdown.clone()),
        })
    }
}

/// The HTTP layer must call this only after the response has actually been sent.
pub struct RestartPermit {
    pending: Arc<AtomicBool>,
    shutdown: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl RestartPermit {
    pub fn response_sent(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown();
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
    fn answer_precedes_shutdown_and_duplicate_is_refused() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let service = RestartService::new(true, move || {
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
        let service = RestartService::new(false, || panic!("must not shutdown"));
        let error = service.request_restart().err().unwrap();
        assert!(matches!(error, RestartError::Unsupported(_)));
        assert!(error.to_string().contains("Restart=always"));
    }

    #[test]
    fn dropped_response_does_not_shutdown() {
        let service = RestartService::new(true, || panic!("must not shutdown"));
        drop(service.request_restart().unwrap());
        assert!(service.request_restart().is_ok());
    }
}
