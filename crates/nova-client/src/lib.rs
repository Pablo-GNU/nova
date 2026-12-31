#![deny(unsafe_code)]
//! Node-side filesystem handling for decoded nova envelopes.
pub mod attention;
pub mod child;
pub mod desktop;
pub mod desktop_ipc;
mod exec;
mod files;
mod fs;
pub mod gss;
pub mod inventory;
pub mod oem;
pub mod registration_path;
mod question_rounds;
mod question_info;
mod question_replay;
pub mod run;
mod sessions;
mod signal;
pub mod stdio;

use exec::Running;
use fs::Transfers;
use nova_proto::{Envelope, ErrorCode, ErrorPayload, Message, NodeLimits};
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::mpsc;

const CHUNK: usize = 256 * 1024;
const READ_CAP: u64 = 16 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy { Dispatch, Desktop, Command, Transfer, Sessions }

#[derive(Clone)]
pub struct Handler {
    outbound: mpsc::Sender<Envelope>,
    running: Running,
    node: String,
    transfers: Transfers,
    files: Arc<Mutex<files::Handler>>,
    file_replies: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Message>>>>,
    file_sends: Arc<Mutex<HashMap<String, Option<tokio::sync::oneshot::Sender<()>>>>>,
    idle: Duration,
    limits: NodeLimits,
    critical_attention: Arc<Mutex<VecDeque<String>>>,
    desktop: Arc<Mutex<desktop::DesktopSessions>>,
    last_screen: Arc<Mutex<Option<nova_proto::Screen>>>,
    dispatch_count: Arc<std::sync::atomic::AtomicUsize>,
    session_dispatch_count: Arc<std::sync::atomic::AtomicUsize>,
    desktop_generation: Arc<std::sync::atomic::AtomicU64>,
    desktop_capture: Arc<tokio::sync::Semaphore>,
    desktop_exec: Arc<Mutex<HashMap<String, String>>>,
}
impl Handler {
    pub fn new(node: &str, outbound: mpsc::Sender<Envelope>) -> Self {
        Self::with_idle_timeout(node, IDLE, outbound)
    }
    /// Construct a handler with an explicit default directory for received files.
    pub fn with_file_default_dir(node: &str, outbound: mpsc::Sender<Envelope>, dir: std::path::PathBuf) -> Self {
        Self::with_files(node, IDLE, outbound, files::Handler::with_default(Some(dir)))
    }
    /// Configure transfer expiry; Tokio's clock can be controlled in tests.
    pub fn with_idle_timeout(node: &str, idle: Duration, outbound: mpsc::Sender<Envelope>) -> Self {
        Self::with_files(node, idle, outbound, files::Handler::new())
    }
    fn with_files(node: &str, idle: Duration, outbound: mpsc::Sender<Envelope>, files: files::Handler) -> Self {
        #[cfg(target_os = "linux")]
        let desktop = desktop::DesktopSessions::default_with_refresh();
        #[cfg(not(target_os = "linux"))]
        let desktop = desktop::DesktopSessions::new(desktop::default_backend());
        Self::with_files_and_desktop(node, idle, outbound, files, desktop)
    }
    fn with_files_and_desktop(
        node: &str, idle: Duration, outbound: mpsc::Sender<Envelope>, files: files::Handler,
        desktop: desktop::DesktopSessions,
    ) -> Self {
        let last_screen = desktop.hello_screen();
        Self {
            outbound,
            running: Arc::new(Mutex::new(HashMap::new())),
            node: node.into(),
            transfers: Arc::new(Mutex::new(HashMap::new())),
            files: Arc::new(Mutex::new(files)),
            file_replies: Arc::new(Mutex::new(HashMap::new())),
            file_sends: Arc::new(Mutex::new(HashMap::new())),
            critical_attention: Arc::new(Mutex::new(VecDeque::new())),
            desktop: Arc::new(Mutex::new(desktop)),
            last_screen: Arc::new(Mutex::new(last_screen)),
            dispatch_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_dispatch_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            desktop_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            desktop_capture: Arc::new(tokio::sync::Semaphore::new(1)),
            desktop_exec: Arc::new(Mutex::new(HashMap::new())),
            idle,
            limits: NodeLimits {
                default_timeout_secs: 60,
                max_timeout_secs: 3600,
                default_max_output_bytes: 1048576,
                max_output_bytes: 16777216,
            },
        }
    }
    pub fn with_desktop_backend(node: &str, outbound: mpsc::Sender<Envelope>, backend: Box<dyn desktop::DesktopBackend>) -> Self {
        Self::with_desktop_sessions(node, outbound, desktop::DesktopSessions::new(backend))
    }
    fn with_desktop_sessions(node: &str, outbound: mpsc::Sender<Envelope>, desktop: desktop::DesktopSessions) -> Self {
        Self::with_files_and_desktop(node, IDLE, outbound, files::Handler::new(), desktop)
    }
    pub fn screen(&self) -> Option<nova_proto::Screen> {
        let screen = match self.desktop.try_lock() {
            Ok(desktop) => desktop.hello_screen(),
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner().hello_screen(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return self.last_screen.lock().unwrap_or_else(|e| e.into_inner()).clone();
            }
        };
        *self.last_screen.lock().unwrap_or_else(|e| e.into_inner()) = screen.clone();
        screen
    }
    /// Construct a handler with an explicit local exec policy.
    pub fn with_limits(node: &str, limits: NodeLimits, outbound: mpsc::Sender<Envelope>) -> Self {
        let mut handler = Self::new(node, outbound);
        handler.limits = limits;
        handler
    }
    /// Accept only envelopes decoded by nova-proto or delivered by nova-link.
    pub async fn handle(&self, envelope: Envelope) {
        self.handle_generation(envelope, None).await;
    }

    async fn handle_generation(&self, envelope: Envelope, generation: Option<u64>) {
        let reference = envelope.id.clone();
        if let Some(id) = &envelope.r#ref {
            let waiter = self.file_replies.lock().expect("file replies mutex poisoned").remove(id);
            if let Some(waiter) = waiter { let _ = waiter.send(envelope.message); return; }
        }
        if let Some(code) = envelope.refusal() {
            let _ = self
                .outbound
                .send(self.error(&reference, code, "unsupported request"))
                .await;
            return;
        }
        if let Message::Error(error) = &envelope.message {
            if envelope.r#ref.as_deref().is_some_and(|id| self.forget_critical_attention(id))
                && error.code == ErrorCode::Unsupported {
                eprintln!("core refused critical attention update (unsupported critical field)");
            }
            return;
        }
        if let Message::FileFetch(fetch) = envelope.message.clone() {
            let id = fetch.transfer_id.clone();
            let (cancel, cancelled) = tokio::sync::oneshot::channel();
            let rejected = {
                let mut sends = self.file_sends.lock().expect("file sends mutex poisoned");
                if sends.contains_key(&id) { Some("transfer already active") }
                else if sends.len() >= 2 { Some("Demasiados envíos en curso") }
                else { sends.insert(id.clone(), Some(cancel)); None }
            };
            if let Some(error) = rejected {
                let result = nova_proto::FileResult { transfer_id: id, ok: false, path: None, error: Some(error.into()) };
                let _ = self.outbound.send(self.reply(&reference, Message::FileResult(result))).await;
                return;
            }
            let handler = self.clone();
            tokio::spawn(async move {
                let result = tokio::select! {
                    result = files::send_file(&handler, fetch) => result,
                    _ = cancelled => nova_proto::FileResult { transfer_id: id.clone(), ok: false, path: None, error: Some("cancelado".into()) },
                };
                handler.file_sends.lock().expect("file sends mutex poisoned").remove(&id);
                let _ = handler.outbound.send(handler.reply(&reference, Message::FileResult(result))).await;
            });
            return;
        }
        if let Message::FileCancel(cancel) = &envelope.message {
            if let Some(sender) = self.file_sends.lock().expect("file sends mutex poisoned").get_mut(&cancel.transfer_id).and_then(Option::take) { let _ = sender.send(()); }
        }
        if desktop::is_desktop(&envelope.message) {
            #[cfg(target_os = "linux")]
            let needs_refresh = matches!(envelope.message, Message::DesktopOpen(_))
                && self.last_screen.lock().unwrap_or_else(|e| e.into_inner()).is_none();
            #[cfg(target_os = "linux")]
            if needs_refresh {
                let handler = self.clone();
                let refresh = tokio::task::spawn_blocking(move || handler.refresh_desktop());
                if tokio::time::timeout(Duration::from_secs(2), refresh).await.is_err() {
                    let _ = self.outbound.send(self.error(&reference, ErrorCode::NoScreen, "no screen")).await;
                    return;
                }
            }
            let capture_permit = if matches!(envelope.message, Message::DesktopScreenshot(_)) {
                if generation.is_some_and(|generation| generation != self.desktop_generation()) { return; }
                match self.desktop_capture.clone().try_acquire_owned() {
                    Ok(permit) => Some(permit),
                    Err(_) => {
                        let _ = self.outbound.send(self.error(&reference, ErrorCode::Busy, "desktop screenshot already in progress")).await;
                        return;
                    }
                }
            } else { None };
            let handler = self.clone();
            let task_reference = reference.clone();
            let result = tokio::task::spawn_blocking(move || {
                // Keep the permit in the worker even if the request future is cancelled.
                let _capture_permit = capture_permit;
                let mut desktop = handler.desktop.lock().expect("desktop mutex poisoned");
                if generation.is_some_and(|generation| generation != handler.desktop_generation()) { return None; }
                let result = match envelope.message {
                    Message::DesktopExec(r) => desktop.check(&r.session).and_then(|()| handler.start_exec(&task_reference, r.request, Some(r.session))).map(|()| None),
                    Message::DesktopLaunch(r) => {
                        let wait = desktop.launch_begin(&r);
                        drop(desktop);
                        let result = wait.and_then(|mut wait| {
                            let deadline = std::time::Instant::now() + Duration::from_secs(6);
                            while let Some(mut watch) = wait.watch.take() {
                                handler.desktop.lock().expect("desktop mutex poisoned")
                                    .launch_check(&wait)?;
                                let remaining = deadline.saturating_duration_since(
                                    std::time::Instant::now(),
                                );
                                let window = watch.poll(remaining.is_zero());
                                if let Err((code, error)) = &window {
                                    handler.desktop.lock().expect("desktop mutex poisoned")
                                        .launch_check(&wait)?;
                                    if nova_proto::launch_unverified(error) {
                                        return Err((*code, error.clone()));
                                    }
                                    return Err((ErrorCode::Internal, format!(
                                        "{}its window could not be checked: {error}",
                                        nova_proto::LAUNCH_STARTED_UNVERIFIED)));

                                }
                                if let Some(window) = window? {
                                    let check = || handler.desktop.lock()
                                        .expect("desktop mutex poisoned").launch_check(&wait);
                                    let submit = |watch: &mut Box<dyn desktop::LaunchWatch>| {
                                        let desktop = handler.desktop.lock()
                                            .expect("desktop mutex poisoned");
                                        desktop.launch_check(&wait)?;
                                        watch.focus(window).map_err(|(code, error)| {
                                            if code == ErrorCode::Denied { return (code, error); }
                                            (ErrorCode::Internal, format!(
                                                "{}could not be brought to the front: {error}",
                                                nova_proto::LAUNCH_OPENED_UNVERIFIED))
                                        })
                                    };
                                    submit(&mut watch)?;
                                    let start = std::time::Instant::now();
                                    let end = start + Duration::from_millis(600);
                                    let (mut seen, mut retried) = (0, false);
                                    while seen < 2 {
                                        std::thread::sleep(Duration::from_millis(50));
                                        check()?;
                                        match watch.front(window) {
                                            Ok(true) => seen += 1,
                                            _ if !retried && (seen > 0
                                                || start.elapsed() >= Duration::from_millis(150))
                                                => {
                                                seen = 0;
                                                retried = true;
                                                submit(&mut watch)?;
                                            }
                                            _ => seen = 0,
                                        }
                                        if seen < 2 && std::time::Instant::now() >= end {
                                            check()?;
                                            return Err((ErrorCode::Internal, format!(
                                                "{}could not be brought to the front",
                                                nova_proto::LAUNCH_OPENED_UNVERIFIED)));

                                        }
                                    }
                                    let ready_end = std::time::Instant::now()
                                        + Duration::from_secs(2);
                                    loop {
                                        check()?;
                                        let ready = watch.ready(window).unwrap_or(false);
                                        check()?;
                                        if ready { break; }
                                        if std::time::Instant::now() >= ready_end {
                                            return Err((ErrorCode::Internal, format!(
                                                "{}the window may not accept input yet",
                                                nova_proto::LAUNCH_OPENED_UNVERIFIED)));
                                        }
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                    break;
                                }
                                wait.watch = Some(watch);
                                if remaining.is_zero() {
                                    handler.desktop.lock().expect("desktop mutex poisoned")
                                        .launch_check(&wait)?;
                                    return Err((ErrorCode::Internal, format!(
                                        "{}no window was verified in front",
                                        nova_proto::LAUNCH_STARTED_UNVERIFIED)));

                                }
                                std::thread::sleep(remaining.min(Duration::from_millis(100)));
                            }
                            Ok(Message::DesktopResult(nova_proto::DesktopResult {
                                session: r.session, ok: true,
                            }))
                        });
                        return Some(result.map(Some));
                    }
                    Message::DesktopScreenshot(r) => {
                        let backend = desktop.prepare_capture(&r.session);
                        let session = r.session.clone();
                        let capture_generation = desktop.generation();
                        drop(desktop);
                        let result = backend.and_then(|backend| desktop::DesktopSessions::capture(backend, r));
                        let desktop = handler.desktop.lock().expect("desktop mutex poisoned");
                        if desktop.generation() != capture_generation || desktop.active_session().as_deref() != Some(&session) {
                            return Some(Err((ErrorCode::Denied, "desktop session not active".into())));
                        }
                        return Some(result.map(Some));
                    }
                    message => {
                        let closing = if let Message::DesktopClose(r) = &message { Some(r.session.clone()) } else { None };
                        let opening = matches!(message, Message::DesktopOpen(_));
                        let result = desktop.dispatch(message);
                        if opening {
                            *handler.last_screen.lock().unwrap_or_else(|e| e.into_inner()) = desktop.hello_screen();
                        }
                        if let Some(session) = closing { if desktop.check(&session).is_err() { handler.cancel_desktop(&session); } }
                        result.map(Some)
                    }
                };
                Some(result)
            }).await;
            let result = match result {
                Ok(Some(result)) => result,
                Ok(None) => return,
                Err(error) => Err((ErrorCode::Internal, format!("desktop worker failed: {error}"))),
            };
            match result {
                Ok(Some(message)) => { let _ = self.outbound.send(self.reply(&reference, message)).await; }
                Err((code, message)) => { let _ = self.outbound.send(self.error(&reference, code, &message)).await; }
                Ok(None) => {}
            }
            return;
        }
        if self.handle_exec(&reference, &envelope).await {
            return;
        }
        let result = if files::is_file(&envelope.message) {
            let files = self.files.clone();
            tokio::task::spawn_blocking(move || {
                if let Message::FileDone(done) = envelope.message {
                    let inbound = files.lock().expect("file mutex poisoned").take_for_finish(&done.transfer_id);
                    let result = match inbound {
                        Some(mut inbound) => {
                            let result = inbound.finish();
                            files.lock().expect("file mutex poisoned").finished(&done.transfer_id);
                            result
                        }
                        None => Err(io::Error::other("unknown transfer")),
                    };
                    Ok(files::Handler::finish_result(done.transfer_id, result))
                } else {
                    files.lock().expect("file mutex poisoned").dispatch(envelope.message)
                }
            })
                .await.map_err(|e| (ErrorCode::Internal, e.to_string()))
                .and_then(|result| result).map(|message| vec![message])
        } else if sessions::is_session(&envelope.message) {
            if generation.is_some_and(|generation| generation != self.desktop_generation()) {
                eprintln!("session request dropped: the connection changed before it started");
                return;
            }
            let result = sessions::dispatch(envelope.message).await.map(|message| vec![message]);
            if generation.is_some_and(|generation| generation != self.desktop_generation()) {
                eprintln!("session reply dropped: the connection changed while it ran");
                return;
            }
            result
        } else {
            self.dispatch(&reference, envelope.message).await
        };
        let messages = match result {
            Ok(messages) => messages
                .into_iter()
                .map(|message| self.reply(&reference, message))
                .collect(),
            Err((code, message)) => vec![self.error(&reference, code, &message)],
        };
        for message in messages {
            if self.outbound.send(message).await.is_err() {
                break;
            }
        }
    }

    fn remember_critical_attention(&self, id: &str) {
        let mut ids = self.critical_attention.lock().unwrap_or_else(|e| e.into_inner());
        if ids.len() == 128 { ids.pop_front(); }
        ids.push_back(id.to_owned());
    }

    fn forget_critical_attention(&self, id: &str) -> bool {
        let mut ids = self.critical_attention.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = ids.iter().position(|candidate| candidate == id) {
            ids.remove(index);
            true
        } else { false }
    }

    /// Gather a fresh unsolicited inventory report without blocking the runtime.
    pub async fn inventory_report(&self) -> Result<Envelope, tokio::task::JoinError> {
        let report = tokio::task::spawn_blocking(inventory::gather).await?;
        let mut envelope = self.reply("", Message::InventoryReport(report));
        envelope.r#ref = None;
        Ok(envelope)
    }

    fn desktop_generation(&self) -> u64 {
        self.desktop_generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn invalidate_desktop_generation(&self) {
        self.desktop_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(not(target_os = "linux"))]
    fn refresh_desktop(&self) -> bool { false }

    #[cfg(test)]
    fn is_idle(&self) -> bool { self.busy_reason().is_none() }

    #[cfg(not(target_os = "linux"))]
    fn busy_reason(&self) -> Option<Busy> { Some(Busy::Desktop) }

    #[cfg(target_os = "linux")]
    fn busy_reason(&self) -> Option<Busy> {
        if self.dispatch_count.load(std::sync::atomic::Ordering::Acquire) != 0 {
            return Some(Busy::Dispatch);
        }
        if !self.desktop.try_lock().is_ok_and(|desktop| desktop.active_session().is_none()) {
            return Some(Busy::Desktop);
        }
        if !self.running.try_lock().is_ok_and(|running| running.is_empty()) {
            return Some(Busy::Command);
        }
        if !self.transfers.try_lock().is_ok_and(|transfers| transfers.is_empty())
            || !self.files.try_lock().is_ok_and(|files| files.is_idle())
            || !self.file_sends.try_lock().is_ok_and(|sends| sends.is_empty())
            || !self.file_replies.try_lock().is_ok_and(|replies| replies.is_empty()) {
            return Some(Busy::Transfer);
        }
        if self.session_dispatch_count.load(std::sync::atomic::Ordering::Acquire) != 0 || !sessions::is_idle() {
            return Some(Busy::Sessions);
        }
        None
    }

    #[cfg(target_os = "linux")]
    fn refresh_desktop(&self) -> bool { self.refresh_desktop_inner(false) }

    #[cfg(target_os = "linux")]
    fn refresh_desktop_inner(&self, skip_active: bool) -> bool {
        let Ok(mut desktop) = self.desktop.try_lock() else { return false };
        if skip_active && desktop.active_session().is_some() { return false; }
        let previous = desktop.active_session();
        let changed = desktop.refresh();
        *self.last_screen.lock().unwrap_or_else(|e| e.into_inner()) = desktop.screen_snapshot();
        let ended = previous.filter(|_| desktop.active_session().is_none());
        if changed {
            match desktop.screen_snapshot() {
                Some(screen) => eprintln!("desktop: screen available {}x{}", screen.width, screen.height),
                None => eprintln!("desktop: screen gone"),
            }
        }
        drop(desktop);
        if let Some(session) = ended {
            self.cancel_desktop(&session);
        }
        changed
    }

    fn disconnect_desktop(&self) {
        let mut desktop = self.desktop.lock().expect("desktop mutex poisoned");
        if let Some(session) = desktop.active_session() {
            let _ = desktop.dispatch(Message::DesktopClose(nova_proto::DesktopClose { session: session.clone(), reason: nova_proto::DesktopCloseReason::EmergencyStop }));
            self.cancel_desktop(&session);
        }
    }

    fn cancel_desktop(&self, session: &str) {
        let running = self.running.lock().expect("running mutex poisoned");
        let refs = self.desktop_exec.lock().expect("desktop exec mutex poisoned");
        for (reference, owner) in refs.iter() {
            if owner == session { if let Some(cancel) = running.get(reference).and_then(|h| h.cancel.as_ref()) { let _ = cancel.send(()); } }
        }
    }

    fn cancel_all(&self) {
        let running = self.running.lock().expect("running mutex poisoned");
        for handle in running.values() {
            if let Some(cancel) = &handle.cancel {
                let _ = cancel.send(());
            }
        }
    }

    fn reply(&self, reference: &str, message: Message) -> Envelope {
        let session = self.desktop_exec.lock().expect("desktop exec mutex poisoned").get(reference).cloned();
        let message = match (session, message) {
            (Some(session), Message::ExecStream(stream)) => Message::DesktopExecStream(nova_proto::DesktopExecStream { session, stream }),
            (Some(session), Message::ExecResult(result)) => Message::DesktopExecResult(nova_proto::DesktopExecResult { session, result }),
            (_, message) => message,
        };
        let ms = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut random = [0; 10];
        // If the RNG fails, do not silently reuse response IDs.
        aws_lc_rs::rand::fill(&mut random).expect("OS randomness unavailable");
        let mut n =
            (u128::from(ms) << 80) | random.iter().fold(0u128, |v, b| (v << 8) | u128::from(*b));
        let mut id = [b'0'; 26];
        for c in id.iter_mut().rev() {
            *c = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(n & 31) as usize];
            n >>= 5;
        }
        Envelope::new(
            String::from_utf8_lossy(&id),
            &self.node,
            Some(reference.into()),
            message,
        )
    }
    fn error(&self, reference: &str, code: ErrorCode, message: &str) -> Envelope {
        self.reply(
            reference,
            Message::Error(ErrorPayload {
                code,
                message: message.into(),
                r#ref: Some(reference.into()),
            }),
        )
    }
}

fn io_error(e: io::Error) -> (ErrorCode, String) {
    let code = match e.kind() {
        io::ErrorKind::NotFound => ErrorCode::NotFound,
        io::ErrorKind::PermissionDenied => ErrorCode::Denied,
        io::ErrorKind::InvalidInput | io::ErrorKind::AlreadyExists => ErrorCode::Invalid,
        io::ErrorKind::TimedOut => ErrorCode::Timeout,
        _ => ErrorCode::Internal,
    };
    (code, e.to_string())
}
