//! Provider sign-in for the admin web: one web session owns a sign-in from start to end.

use crate::brain_jobs::BrainJobs;
use crate::services::provider_login::{Launcher, Provider, ProviderLogin, Secret};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub(crate) type Service = ProviderLogin<Box<dyn Launcher + Send + Sync>>;
pub(crate) type Session = [u8; 32];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal { Invalid, Busy, NotFound, SessionEnded, Unavailable }

struct Owner { session: Session, provider: String, id: u64, active: bool, abandoned: bool }
struct Inner {
    service: Service,
    jobs: Arc<BrainJobs>,
    lock_path: PathBuf,
    owner: Mutex<Option<Owner>>,
    next_id: AtomicU64,
    pending: AtomicUsize,
    ended: tokio::sync::Notify,
    list: tokio::sync::Mutex<Option<(Instant, Vec<Provider>)>>,
}
pub(crate) struct WebProviders { inner: Arc<Inner> }

struct PendingOperation { inner: Arc<Inner>, lock: Option<std::fs::File> }
impl PendingOperation {
    fn new(inner: Arc<Inner>, lock: std::fs::File) -> Self {
        inner.pending.fetch_add(1, Ordering::SeqCst);
        Self { inner, lock: Some(lock) }
    }
}
impl Drop for PendingOperation {
    fn drop(&mut self) {
        drop(self.lock.take());
        self.inner.pending.fetch_sub(1, Ordering::SeqCst);
        self.inner.ended.notify_waiters();
    }
}

fn refusal(code: &'static str) -> Refusal {
    match code {
        "invalid" => Refusal::Invalid,
        "busy" | "stale" => Refusal::Busy,
        _ => Refusal::Unavailable,
    }
}

fn safe_url(url: Option<&str>) -> Option<String> {
    let url = url?;
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains('@') && !url.contains(['\\', '\n', '\r']))
        .then(|| url.to_owned())
}

impl WebProviders {
    pub(crate) fn new(service: Service, jobs: Arc<BrainJobs>, lock_path: PathBuf) -> Self {
        Self { inner: Arc::new(Inner { service, jobs, lock_path, owner: Mutex::new(None),
            next_id: AtomicU64::new(0), pending: AtomicUsize::new(0),
            ended: tokio::sync::Notify::new(),
            list: tokio::sync::Mutex::new(None) }) }
    }

    async fn providers(&self) -> Result<Vec<Provider>, Refusal> {
        let mut list = self.inner.list.lock().await;
        if let Some((at, providers)) = list.as_ref() {
            if at.elapsed() < Duration::from_secs(5) { return Ok(providers.clone()); }
        }
        match self.inner.service.list().await {
            Ok(providers) => {
                *list = Some((Instant::now(), providers.clone()));
                Ok(providers)
            }
            Err("busy") => list.as_ref().map(|(_, p)| p.clone()).ok_or(Refusal::Busy),
            Err(code) => Err(refusal(code)),
        }
    }

    pub(crate) async fn view(&self, session: Session) -> Result<serde_json::Value, Refusal> {
        let providers = self.providers().await?;
        let owner = self.inner.owner.lock().unwrap();
        let state = self.inner.service.state_now();
        let provider = owner.as_ref().filter(|owner| owner.session == session && !owner.abandoned)
            .map(|owner| owner.provider.clone());
        let login = match provider {
            Some(provider) if state.state != "list" && state.id.is_some() => serde_json::json!({
                "id": state.id, "provider": provider, "state": state.state,
                "url": safe_url(state.url.as_deref()), "user_code": state.user_code,
                "options": state.options, "message": state.message,
                "awaiting": state.awaiting, "restart_required": state.restart_required,
            }),
            _ => serde_json::Value::Null,
        };
        Ok(serde_json::json!({ "providers": providers, "login": login,
            "restart_required": state.restart_required }))
    }

    #[cfg(test)]
    async fn login_for_test(
        &self, session: Session, provider: &str, method: &str, key: Option<Secret>,
    ) -> Result<(), Refusal>
    {
        self.login(session, provider, method, key, || true, |_| async {}).await
    }

    pub(crate) async fn login<Fut>(
        &self, session: Session, provider: &str, method: &str, key: Option<Secret>,
        still_valid: impl Fn() -> bool + Send + 'static,
        on_end: impl FnOnce(bool) -> Fut + Send + 'static,
    ) -> Result<(), Refusal>
    where Fut: std::future::Future<Output = ()> + Send + 'static
    {
        self.providers().await?;
        let mut owner = self.inner.owner.lock().unwrap();
        if !still_valid() { return Err(Refusal::SessionEnded); }
        if owner.as_ref().is_some_and(|owner| owner.active) || self.inner.jobs.is_running() {
            return Err(Refusal::Busy);
        }
        let lock = crate::brain::operator::lock(&self.inner.lock_path).map_err(|_| Refusal::Busy)?;
        let done = match self.inner.service.start_tracked_result(provider, method, key) {
            Ok(done) => done,
            Err(code) => { *owner = None; return Err(refusal(code)); }
        };
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        *owner = Some(Owner { session, provider: provider.to_owned(), id, active: true,
            abandoned: false });
        let inner = self.inner.clone();
        let pending = PendingOperation::new(inner.clone(), lock);
        tokio::spawn(async move {
            let result = done.await;
            {
                let mut list = inner.list.lock().await;
                let mut owner = inner.owner.lock().unwrap();
                if let Some(current) = owner.as_mut().filter(|owner| owner.id == id) {
                    *list = None;
                    if current.abandoned { *owner = None; } else { current.active = false; }
                }
            }
            on_end(result.is_ok()).await;
            drop(pending);
        });
        Ok(())
    }

    pub(crate) async fn answer(&self, session: Session, id: &str, value: Secret)
        -> Result<(), Refusal>
    {
        let owner = self.inner.owner.lock().unwrap();
        if !owner.as_ref().is_some_and(|owner| owner.session == session && !owner.abandoned) {
            return Err(Refusal::NotFound);
        }
        self.inner.service.answer_now(id, value).map_err(refusal)
    }

    pub(crate) async fn cancel(&self, session: Session, id: &str) -> Result<(), Refusal> {
        let owner = self.inner.owner.lock().unwrap();
        if !owner.as_ref().is_some_and(|owner| owner.session == session && !owner.abandoned)
            || self.inner.service.state_now().id.as_deref() != Some(id) {
            return Err(Refusal::NotFound);
        }
        self.inner.service.cancel_now().map_err(refusal)
    }

    #[cfg(test)]
    async fn logout_for_test(&self, session: Session, provider: &str) -> Result<(), Refusal> {
        self.logout(session, provider, || true).await
    }

    pub(crate) async fn logout(&self, session: Session, provider: &str,
        still_valid: impl Fn() -> bool + Send + 'static) -> Result<(), Refusal> {
        if !self.providers().await?.iter().any(|item| item.id == provider) {
            return Err(Refusal::NotFound);
        }
        let receiver = {
            let mut owner = self.inner.owner.lock().unwrap();
            if !still_valid() { return Err(Refusal::SessionEnded); }
            if owner.as_ref().is_some_and(|owner| owner.active) || self.inner.jobs.is_running() {
                return Err(Refusal::Busy);
            }
            let lock = crate::brain::operator::lock(&self.inner.lock_path)
                .map_err(|_| Refusal::Busy)?;
            let done = match self.inner.service.logout_tracked(provider) {
                Ok(done) => done,
                Err(code) => { *owner = None; return Err(refusal(code)); }
            };
            let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
            *owner = Some(Owner { session, provider: provider.to_owned(), id, active: true,
                abandoned: false });
            let inner = self.inner.clone();
            let pending = PendingOperation::new(inner.clone(), lock);
            let (send, receive) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let result = done.await;
                {
                    let mut list = inner.list.lock().await;
                    let mut owner = inner.owner.lock().unwrap();
                    if owner.as_ref().is_some_and(|owner| owner.id == id) {
                        *list = None;
                        *owner = None;
                    }
                }
                drop(pending);
                let _ = send.send(result);
            });
            receive
        };
        receiver.await.map_err(|_| Refusal::Unavailable)?.map_err(refusal)
    }

    /// Cancels a sign-in whose web session has ended.
    pub(crate) async fn session_ended(&self, valid: impl Fn(&Session) -> bool) {
        let mut owner = self.inner.owner.lock().unwrap();
        if let Some(current) = owner.as_mut().filter(|owner| !valid(&owner.session)) {
            if current.active {
                current.abandoned = true;
                let _ = self.inner.service.cancel_now();
            } else {
                *owner = None;
            }
        }
    }

    pub(crate) fn acknowledge_restart_after(&self, started: tokio::time::Instant) {
        self.inner.service.acknowledge_restart_after(started);
    }

    pub(crate) async fn shutdown(&self) {
        self.inner.service.shutdown().await;
        loop {
            let notified = self.inner.ended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.pending.load(Ordering::SeqCst) == 0 { return; }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct Fake;
    impl Launcher for Fake {
        fn command(&self) -> Result<Command, &'static str> {
            let mut command = Command::new("node");
            command.args(["-e", r#"
                require('readline').createInterface({input:process.stdin}).on('line', line => {
                  const request = JSON.parse(line);
                  if (request.command === 'list') console.log(JSON.stringify({event:'list',
                    providers:[{id:'maple',name:'Maple',oauth:true,api_key:true,
                      connected:false}]}));
                  if (request.command === 'login') console.log(JSON.stringify({event:'done'}));
                });
            "#]);
            Ok(command)
        }
    }

    #[tokio::test]
    async fn ended_session_forgets_finished_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let service = ProviderLogin::new(Box::new(Fake) as Box<dyn Launcher + Send + Sync>);
        let web = WebProviders::new(service, jobs, path.clone());
        let session = [1; 32];
        web.view(session).await.unwrap();
        web.login_for_test(session, "maple", "oauth", None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if web.inner.service.state().await.state == "done" { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        web.session_ended(|_| false).await;
        assert!(web.view(session).await.unwrap()["login"].is_null());
        assert!(crate::brain::operator::lock(&path).is_ok());
        web.shutdown().await;
    }

    #[tokio::test]
    async fn login_loads_providers_before_starting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let service = ProviderLogin::new(Box::new(Fake) as Box<dyn Launcher + Send + Sync>);
        let web = WebProviders::new(service, jobs, path);
        assert_eq!(web.login_for_test([1; 32], "maple", "oauth", None).await, Ok(()));
        web.shutdown().await;
    }

    struct Script { mode: &'static str, count: Option<PathBuf> }
    impl Launcher for Script {
        fn command(&self) -> Result<Command, &'static str> {
            let mut command = Command::new("node");
            command.args(["-e", r#"
                const mode = process.env.MODE;
                require('readline').createInterface({input:process.stdin}).on('line', line => {
                  const r = JSON.parse(line);
                  const emit = e => console.log(JSON.stringify(e));
                  if (r.command === 'list') {
                    if (process.env.COUNT) require('fs').appendFileSync(process.env.COUNT, 'x');
                    emit({event:'list', providers:[{id:'maple',
                      name:'Maple',oauth:true,api_key:true,connected:false}]});
                  }
                  if (r.command === 'login') {
                    if (mode === 'fail') emit({event:'failed',kind:'login'});
                    if (mode === 'key') emit({event:'prompt',type:'secret',id:'p'});
                    if (mode === 'flow') {
                      emit({event:'page',url:'https://example.test/'});
                      emit({event:'prompt',type:'manual_code',id:'p'});
                    }
                    if (mode === 'hang') emit({event:'progress'});
                  }
                  if (r.command === 'answer') emit({event:'done'});
                  if (r.command === 'logout') setTimeout(() => emit({event:'done'}), 150);
                });
            "#]);
            command.env("MODE", self.mode);
            if let Some(path) = &self.count { command.env("COUNT", path); }
            Ok(command)
        }
    }

    fn setup(mode: &'static str, timeout: Duration)
        -> (tempfile::TempDir, PathBuf, Arc<BrainJobs>, WebProviders)
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let service = ProviderLogin::new(Box::new(Script { mode, count: None })
            as Box<dyn Launcher + Send + Sync>).with_timeout(timeout);
        let web = WebProviders::new(service, jobs.clone(), path.clone());
        (dir, path, jobs, web)
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !condition() { tokio::time::sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn address_code_other_session_and_lock() {
        let (_dir, path, jobs, web) = setup("flow", Duration::from_secs(5));
        let owner = [1; 32];
        let other = [2; 32];
        web.login_for_test(owner, "maple", "oauth", None).await.unwrap();
        assert!(crate::brain::operator::lock(&path).is_err());
        assert_eq!(jobs.start(crate::brain_jobs::Kind::Update),
            crate::brain_jobs::Start::Busy(None));
        assert!(jobs.reserve_restart().is_none());
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let view = web.view(owner).await.unwrap();
        assert_eq!(view["login"]["url"], "https://example.test/");
        let id = view["login"]["id"].as_str().unwrap();
        assert!(web.view(other).await.unwrap()["login"].is_null());
        assert_eq!(web.login_for_test(other, "maple", "oauth", None).await, Err(Refusal::Busy));
        assert_eq!(web.answer(other, id, Secret::new("code".into())).await,
            Err(Refusal::NotFound));
        assert_eq!(web.cancel(other, id).await, Err(Refusal::NotFound));
        web.answer(owner, id, Secret::new("code".into())).await.unwrap();
        wait_until(|| web.inner.service.state_now().state == "done").await;
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        web.shutdown().await;
    }

    #[tokio::test]
    async fn keys_are_validated_and_hidden() {
        let (_dir, path, _jobs, web) = setup("key", Duration::from_secs(5));
        for key in ["!bad".to_owned(), "x".repeat(8193)] {
            assert_eq!(web.login_for_test([1; 32], "maple", "api_key", Some(Secret::new(key)))
                .await, Err(Refusal::Invalid));
            assert!(crate::brain::operator::lock(&path).is_ok());
            assert!(web.view([1; 32]).await.unwrap()["login"].is_null());
        }
        let key = "DistinctivePrivateKey";
        web.login_for_test([1; 32], "maple", "api_key", Some(Secret::new(key.into())))
            .await.unwrap();
        wait_until(|| web.inner.service.state_now().state == "done").await;
        assert!(!web.view([1; 32]).await.unwrap().to_string().contains(key));
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        web.shutdown().await;
    }

    #[tokio::test]
    async fn lock_released_after_failure_cancel_timeout_and_session_end() {
        for mode in ["fail", "cancel", "timeout", "session"] {
            let timeout = if mode == "timeout" { Duration::from_millis(250) }
                else { Duration::from_secs(5) };
            let (_dir, path, _jobs, web) = setup(if mode == "fail" { "fail" } else { "hang" },
                timeout);
            let session = [1; 32];
            web.login_for_test(session, "maple", "oauth", None).await.unwrap();
            assert!(crate::brain::operator::lock(&path).is_err());
            let id = web.inner.service.state_now().id.unwrap();
            if mode == "cancel" { web.cancel(session, &id).await.unwrap(); }
            if mode == "session" { web.session_ended(|_| false).await; }
            wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
            if mode == "session" {
                assert!(web.view(session).await.unwrap()["login"].is_null());
                wait_until(|| web.inner.owner.lock().unwrap().is_none()).await;
                web.login_for_test([2; 32], "maple", "oauth", None).await.unwrap();
            }
            web.shutdown().await;
        }
    }

    #[tokio::test]
    async fn dropped_request_futures_do_not_retain_lock() {
        use std::{future::Future, task::{Context, Poll, Waker}};
        let (_dir, path, _jobs, web) = setup("flow", Duration::from_secs(5));
        web.view([1; 32]).await.unwrap();
        let mut login = Box::pin(web.login_for_test([1; 32], "maple", "oauth", None));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(login.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        drop(login);
        assert!(crate::brain::operator::lock(&path).is_err());
        let id = web.inner.service.state_now().id.unwrap();
        web.cancel([1; 32], &id).await.unwrap();
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        wait_until(|| !web.inner.owner.lock().unwrap().as_ref().unwrap().active).await;
        web.view([1; 32]).await.unwrap();
        let mut logout = Box::pin(web.logout_for_test([1; 32], "maple"));
        assert!(matches!(logout.as_mut().poll(&mut cx), Poll::Pending));
        assert!(crate::brain::operator::lock(&path).is_err());
        drop(logout);
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        web.shutdown().await;
    }

    #[tokio::test]
    async fn job_and_restart_reservation_block_login() {
        use std::sync::Condvar;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = gate.clone();
        let jobs = Arc::new(BrainJobs::new(move |_, _: &mut dyn FnMut(&[u8])| {
            let (lock, wake) = &*worker;
            let mut released = lock.lock().unwrap();
            while !*released { released = wake.wait(released).unwrap(); }
            0
        }, || false, path.clone(), || 0));
        let service = ProviderLogin::new(Box::new(Script { mode: "hang", count: None })
            as Box<dyn Launcher + Send + Sync>);
        let web = WebProviders::new(service, jobs.clone(), path);
        assert_eq!(jobs.start(crate::brain_jobs::Kind::Update), crate::brain_jobs::Start::Started);
        assert_eq!(web.login_for_test([1; 32], "maple", "oauth", None).await, Err(Refusal::Busy));
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
        wait_until(|| !jobs.is_running()).await;
        let reservation = jobs.reserve_restart().unwrap();
        assert_eq!(web.login_for_test([1; 32], "maple", "oauth", None).await, Err(Refusal::Busy));
        drop(reservation);
        web.shutdown().await;
    }

    #[tokio::test]
    async fn list_cache_expires_and_is_invalidated_by_operations() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path, || 0));
        let launcher = Script { mode: "fail", count: Some(count.clone()) };
        let service = ProviderLogin::new(Box::new(launcher) as Box<dyn Launcher + Send + Sync>);
        let web = WebProviders::new(service, jobs, dir.path().join("lock"));
        web.view([1; 32]).await.unwrap();
        web.view([1; 32]).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 1);
        tokio::time::sleep(Duration::from_secs(5)).await;
        web.view([1; 32]).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 2);
        web.login_for_test([1; 32], "maple", "oauth", None).await.unwrap();
        wait_until(|| web.inner.owner.lock().unwrap().as_ref().is_some_and(|o| !o.active)).await;
        web.view([1; 32]).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 3);
        web.logout_for_test([1; 32], "maple").await.unwrap();
        web.view([1; 32]).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 4);
        web.shutdown().await;
    }

    #[tokio::test]
    async fn dropped_login_continues_to_done() {
        use std::{future::Future, task::{Context, Poll, Waker}};
        let (_dir, path, _jobs, web) = setup("flow", Duration::from_secs(5));
        let session = [1; 32];
        web.view(session).await.unwrap();
        let mut login = Box::pin(web.login_for_test(session, "maple", "oauth", None));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(login.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        drop(login);
        assert!(crate::brain::operator::lock(&path).is_err());
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let view = web.view(session).await.unwrap();
        let id = view["login"]["id"].as_str().unwrap();
        web.answer(session, id, Secret::new("code".into())).await.unwrap();
        wait_until(|| web.inner.service.state_now().state == "done").await;
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        assert_eq!(web.view(session).await.unwrap()["login"]["state"], "done");
        web.shutdown().await;
    }

    #[tokio::test]
    async fn successful_login_invalidates_list_cache() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let launcher = Script { mode: "flow", count: Some(count.clone()) };
        let service = ProviderLogin::new(Box::new(launcher) as Box<dyn Launcher + Send + Sync>);
        let web = WebProviders::new(service, jobs, path);
        let session = [1; 32];
        web.view(session).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 1);
        web.login_for_test(session, "maple", "oauth", None).await.unwrap();
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let view = web.view(session).await.unwrap();
        let id = view["login"]["id"].as_str().unwrap();
        web.answer(session, id, Secret::new("code".into())).await.unwrap();
        wait_until(|| web.inner.owner.lock().unwrap().as_ref().is_some_and(|o| !o.active)).await;
        web.view(session).await.unwrap();
        assert_eq!(std::fs::read(&count).unwrap().len(), 2);
        web.shutdown().await;
    }

    #[tokio::test]
    async fn key_is_absent_from_intermediate_views() {
        let (_dir, _path, _jobs, web) = setup("key", Duration::from_secs(5));
        let session = [1; 32];
        let key = "DistinctivePrivateKey";
        web.login_for_test(session, "maple", "api_key", Some(Secret::new(key.into())))
            .await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let view = web.view(session).await.unwrap();
                assert!(!view.to_string().contains(key));
                if view["login"]["state"] == "done" { break; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        web.shutdown().await;
    }

    #[tokio::test]
    async fn restart_acknowledgement_requires_newer_brain() {
        let (_dir, _path, _jobs, web) = setup("flow", Duration::from_secs(5));
        let before = tokio::time::Instant::now();
        web.login_for_test([1; 32], "maple", "oauth", None).await.unwrap();
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let id = web.inner.service.state_now().id.unwrap();
        web.answer([1; 32], &id, Secret::new("code".into())).await.unwrap();
        wait_until(|| web.inner.service.state_now().restart_required).await;
        web.acknowledge_restart_after(before);
        assert!(web.view([1; 32]).await.unwrap()["restart_required"].as_bool().unwrap());
        let after = tokio::time::Instant::now();
        web.acknowledge_restart_after(after);
        assert!(!web.view([1; 32]).await.unwrap()["restart_required"].as_bool().unwrap());
        web.shutdown().await;
    }

    #[tokio::test]
    async fn completion_retains_operator_lock_until_end_audit_finishes() {
        let (_dir, path, _jobs, web) = setup("flow", Duration::from_secs(5));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let audited = finished.clone();
        web.login([1; 32], "maple", "oauth", None, || true, move |ok| async move {
            assert!(ok);
            let _ = entered_tx.send(());
            let _ = release_rx.await;
            audited.store(true, Ordering::SeqCst);
        }).await.unwrap();
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let id = web.inner.service.state_now().id.unwrap();
        web.answer([1; 32], &id, Secret::new("code".into())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered_rx).await.unwrap().unwrap();
        // A slow end audit must not hold the owner mutex or block unrelated session cleanup.
        tokio::time::timeout(Duration::from_secs(1), web.session_ended(|session| {
            *session != [2; 32]
        })).await.unwrap();
        assert_eq!(web.view([1; 32]).await.unwrap()["login"]["state"], "done");
        assert_eq!(crate::brain::operator::lock(&path).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock);
        assert_eq!(web.login_for_test([2; 32], "maple", "oauth", None).await,
            Err(Refusal::Busy));
        release_tx.send(()).unwrap();
        wait_until(|| crate::brain::operator::lock(&path).is_ok()).await;
        assert!(finished.load(Ordering::SeqCst));
        web.login_for_test([2; 32], "maple", "oauth", None).await.unwrap();
        web.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_finishes_after_end_audit_panics() {
        let (_dir, path, _jobs, web) = setup("flow", Duration::from_secs(5));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        web.login([1; 32], "maple", "oauth", None, || true, move |_| async move {
            let _ = entered_tx.send(());
            panic!("end audit failed");
        }).await.unwrap();
        wait_until(|| web.inner.service.state_now().awaiting).await;
        let id = web.inner.service.state_now().id.unwrap();
        web.answer([1; 32], &id, Secret::new("code".into())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered_rx).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(1), web.shutdown()).await.unwrap();
        assert!(crate::brain::operator::lock(&path).is_ok());
    }

    #[tokio::test]
    async fn busy_without_a_cached_list_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let jobs = Arc::new(BrainJobs::new(|_, _: &mut dyn FnMut(&[u8])| 0,
            || false, path.clone(), || 0));
        let launcher = Script { mode: "hang", count: None };
        let service = ProviderLogin::new(Box::new(launcher) as Box<dyn Launcher + Send + Sync>);
        service.list().await.unwrap();
        let done = service.logout_tracked("maple").unwrap();
        let web = WebProviders::new(service, jobs, path);
        assert_eq!(web.view([1; 32]).await, Err(Refusal::Busy));
        done.await.unwrap();
        web.shutdown().await;
    }

    #[test]
    fn unsafe_addresses_are_withheld() {
        assert_eq!(safe_url(Some("http://example.test")), None);
        assert_eq!(safe_url(Some("https://user@example.test")), None);
        assert_eq!(safe_url(Some("https://example.test/path")),
            Some("https://example.test/path".into()));
    }
}
