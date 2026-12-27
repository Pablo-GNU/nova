//! Provider sign-in for the admin web: one web session owns a sign-in from start to end.

use crate::brain_jobs::BrainJobs;
use crate::services::provider_login::{Launcher, Provider, ProviderLogin, Secret, State};
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) type Service = ProviderLogin<Box<dyn Launcher + Send + Sync>>;
pub(crate) type Session = [u8; 32];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal { Invalid, Busy, NotFound, Unavailable }

struct Owner { session: Session, provider: String, lock: Option<File> }

pub(crate) struct WebProviders {
    service: Service,
    jobs: Arc<BrainJobs>,
    lock_path: PathBuf,
    owner: Mutex<Option<Owner>>,
    list: tokio::sync::Mutex<Option<(Instant, Vec<Provider>)>>,
}

fn refusal(code: &'static str) -> Refusal {
    match code {
        "invalid" => Refusal::Invalid,
        "busy" | "stale" => Refusal::Busy,
        _ => Refusal::Unavailable,
    }
}

fn active(state: &State) -> bool {
    matches!(state.state.as_str(), "working" | "open" | "code" | "device" | "choose")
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
        Self { service, jobs, lock_path, owner: Mutex::new(None),
            list: tokio::sync::Mutex::new(None) }
    }

    /// Frees the operator lock once the sign-in has ended; its result stays for the owner.
    async fn settle(&self) -> State {
        let state = self.service.state().await;
        if !active(&state) {
            let ended = self.owner.lock().unwrap().as_mut().and_then(|owner| owner.lock.take());
            if ended.is_some() { *self.list.lock().await = None; }
        }
        state
    }

    fn owns(&self, session: &Session) -> bool {
        self.owner.lock().unwrap().as_ref().is_some_and(|owner| owner.session == *session)
    }

    fn reserve(&self, session: Session, provider: &str) -> Result<(), Refusal> {
        let mut owner = self.owner.lock().unwrap();
        if owner.as_ref().is_some_and(|owner| owner.lock.is_some()) || self.jobs.is_running() {
            return Err(Refusal::Busy);
        }
        let lock = crate::brain::operator::lock(&self.lock_path).map_err(|_| Refusal::Busy)?;
        *owner = Some(Owner { session, provider: provider.to_owned(), lock: Some(lock) });
        Ok(())
    }

    async fn providers(&self) -> Result<Vec<Provider>, Refusal> {
        let mut list = self.list.lock().await;
        if let Some((at, providers)) = list.as_ref() {
            if at.elapsed() < Duration::from_secs(5) { return Ok(providers.clone()); }
        }
        let providers = self.service.list().await.map_err(refusal)?;
        *list = Some((Instant::now(), providers.clone()));
        Ok(providers)
    }

    pub(crate) async fn view(&self, session: Session) -> Result<serde_json::Value, Refusal> {
        let providers = self.providers().await?;
        let state = self.settle().await;
        let provider = self.owner.lock().unwrap().as_ref()
            .filter(|owner| owner.session == session).map(|owner| owner.provider.clone());
        let login = match provider {
            Some(provider) if state.state != "list" => serde_json::json!({
                "id": state.id, "provider": provider, "state": state.state,
                "url": safe_url(state.url.as_deref()), "user_code": state.user_code,
                "options": state.options, "message": state.message,
                "awaiting": state.awaiting, "restart_required": state.restart_required,
            }),
            _ => serde_json::Value::Null,
        };
        Ok(serde_json::json!({ "providers": providers, "login": login }))
    }

    pub(crate) async fn login(
        &self, session: Session, provider: &str, method: &str, key: Option<Secret>,
    ) -> Result<(), Refusal> {
        self.settle().await;
        self.reserve(session, provider)?;
        if let Err(code) = self.service.start(provider, method, key).await {
            *self.owner.lock().unwrap() = None;
            return Err(refusal(code));
        }
        Ok(())
    }

    pub(crate) async fn answer(&self, session: Session, id: &str, value: Secret)
        -> Result<(), Refusal>
    {
        if !self.owns(&session) { return Err(Refusal::NotFound); }
        self.service.answer(id, value).await.map_err(refusal)
    }

    pub(crate) async fn cancel(&self, session: Session, id: &str) -> Result<(), Refusal> {
        if !self.owns(&session) || self.service.state().await.id.as_deref() != Some(id) {
            return Err(Refusal::NotFound);
        }
        self.service.cancel().await.map_err(refusal)?;
        self.settle().await;
        Ok(())
    }

    pub(crate) async fn logout(&self, session: Session, provider: &str) -> Result<(), Refusal> {
        self.settle().await;
        if !self.providers().await?.iter().any(|item| item.id == provider) {
            return Err(Refusal::NotFound);
        }
        self.reserve(session, provider)?;
        let result = self.service.logout(provider).await;
        *self.owner.lock().unwrap() = None;
        *self.list.lock().await = None;
        result.map_err(refusal)
    }

    /// Cancels a sign-in whose web session has ended.
    pub(crate) async fn session_ended(&self, valid: impl Fn(&Session) -> bool) {
        let gone = self.owner.lock().unwrap().as_ref().is_some_and(|owner| !valid(&owner.session));
        if gone {
            let _ = self.service.cancel().await;
            self.settle().await;
            let mut owner = self.owner.lock().unwrap();
            if owner.as_ref().is_some_and(|owner| !valid(&owner.session) && owner.lock.is_none()) {
                *owner = None;
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.service.shutdown().await;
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
        web.login(session, "maple", "oauth", None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if web.service.state().await.state == "done" { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        web.session_ended(|_| false).await;
        assert!(web.view(session).await.unwrap()["login"].is_null());
        assert!(crate::brain::operator::lock(&path).is_ok());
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
