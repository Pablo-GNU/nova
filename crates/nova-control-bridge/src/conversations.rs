use crate::{chats::{Chats, UNCERTAIN_REASON}, host::{Bridge, Host}};
use nova_control_core::ControlClient;
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::runtime::Handle;

pub struct OwnedSession {
    pub state: Arc<Bridge>,
    pub host: Arc<dyn Host>,
    pub runtime: Handle,
}

impl OwnedSession {
    pub fn view(&self) -> crate::host::Session<'_> {
        crate::host::Session { state: &self.state, host: &*self.host }
    }

    pub(crate) fn spawn_background(&self, future: impl Future<Output = ()> + Send + 'static) {
        let mut background = self.state.background.lock().unwrap_or_else(|e| e.into_inner());
        if background.closed { return; }
        background.tasks.retain(|task| !task.is_finished());
        background.tasks.push(self.runtime.spawn(future).abort_handle());
    }

    /// Cancel detached session work and release the bridge's client reference.
    pub fn close(&self) {
        let mut background = self.state.background.lock().unwrap_or_else(|e| e.into_inner());
        background.closed = true;
        for task in background.tasks.drain(..) { task.abort(); }
        drop(background);
        self.state.client.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

pub type ConversationFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

pub trait ConversationClient: Send + Sync + 'static {
    fn change(&self, id: Option<String>) -> ConversationFuture<'_>;
    fn history(&self) -> ConversationFuture<'_>;
}

impl ConversationClient for ControlClient {
    fn change(&self, id: Option<String>) -> ConversationFuture<'_> {
        Box::pin(async move {
            match id {
                Some(id) => self.conversation_switch(id).await,
                None => self.conversation_new().await,
            }.map_err(|error| error.to_string())
        })
    }
    fn history(&self) -> ConversationFuture<'_> {
        Box::pin(async move {
            self.conversation_history().await.map(|history| json!(history))
                .map_err(|error| error.to_string())
        })
    }
}

impl Chats {
    pub fn apply_conversation(&mut self, result: &mut Value, switched: bool) -> Result<(), String> {
        let history = if switched {
            let items = result.get("messages").and_then(Value::as_array)
                .ok_or_else(|| "La conversación no incluye historial".to_string())?;
            items.iter().map(|message| {
                let role = message.get("role").and_then(Value::as_str)
                    .filter(|role| *role == "user" || *role == "assistant")
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                let text = message.get("text").and_then(Value::as_str)
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                Ok(json!({"role":role, "origin":"history", "text":text, "lines":[]}))
            }).collect::<Result<Vec<_>, String>>()?
        } else {
            Vec::new()
        };
        for (id, turn) in &self.turns.turns {
            if turn.local && !turn.finished { self.included_local.insert(*id); }
        }
        self.reset_transcript();
        self.history = history;
        self.conversation_id = result.get("id").and_then(Value::as_str).map(str::to_owned);
        self.conversation_revision += 1;
        self.history_watermark = None;
        result["messages"] = self.messages();
        result["transcript_version"] = json!(self.version);
        self.conversation_uncertain = false;
        Ok(())
    }
}

pub fn resync_backoff(attempt: usize) -> Option<u64> {
    // Three attempts: start immediately, then wait 250 ms and 1 s; no 4 s wait.
    [0, 250, 1000].get(attempt).copied()
}

pub async fn resync_conversation(session: &OwnedSession, client: &dyn ConversationClient) {
    let revision = {
        let chats = session.state.chats.lock().unwrap();
        if chats.mutation_in_progress { return; }
        chats.conversation_revision
    };
    for attempt in 0..3 {
        let delay = resync_backoff(attempt).unwrap();
        if delay > 0 { tokio::time::sleep(std::time::Duration::from_millis(delay)).await; }
        {
            let chats = session.state.chats.lock().unwrap();
            if chats.mutation_in_progress || chats.conversation_revision != revision { return; }
        }
        let result = client.history().await;
        let mut chats = session.state.chats.lock().unwrap();
        if chats.mutation_in_progress || chats.conversation_revision != revision { return; }
        let result = result.and_then(|history| chats.apply_history(&history));
        match result {
            Ok(()) => {
                session.view().emit("conversation-sync", json!({"version":chats.version}));
                session.view().emit("conversation-uncertain", json!({"uncertain":false}));
                return;
            }
            Err(error) => eprintln!("conversation history resync attempt {} failed: {}", attempt + 1, error),
        }
        if attempt == 2 {
            chats.conversation_uncertain = true;
            session.view().emit("conversation-uncertain",
            json!({"uncertain":true, "reason":UNCERTAIN_REASON}));
        }
    }
}

struct MutationGuard {
    session: Arc<OwnedSession>,
    client: Arc<dyn ConversationClient>,
}
impl MutationGuard {
    fn new(session: Arc<OwnedSession>, client: Arc<dyn ConversationClient>) -> Self {
        Self { session, client }
    }
}
impl Drop for MutationGuard {
    fn drop(&mut self) {
        {
            let mut chats = self.session.state.chats.lock().unwrap();
            chats.mutation_in_progress = false;
            chats.gate.finish_mutation();
        }
        let session = self.session.clone();
        let client = self.client.clone();
        self.session.spawn_background(async move {
            resync_conversation(&session, &*client).await;
        });
    }
}

pub async fn conversation_mutation(
    session: Arc<OwnedSession>, client: Arc<dyn ConversationClient>, id: Option<String>,
) -> Result<Value, String> {
    {
        let mut chats = session.state.chats.lock().unwrap();
        if !chats.begin_conversation() {
            return Err("Hay una conversación en curso".into());
        }
        session.view().emit("conversation-uncertain",
            json!({"uncertain":true, "reason":UNCERTAIN_REASON}));
    }
    let _guard = MutationGuard::new(session.clone(), client.clone());
    let switched = id.is_some();
    let mut result = client.change(id).await
        .map_err(|error| format!("{UNCERTAIN_REASON} ({error})"))?;
    let mut chats = session.state.chats.lock().unwrap();
    chats.apply_conversation(&mut result, switched)
        .map_err(|error| format!("{UNCERTAIN_REASON} ({error})"))?;
    session.view().emit("conversation-uncertain", json!({"uncertain":false}));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{Bridge, Host};
    use serde_json::json;
    use std::{collections::VecDeque, future::Future, pin::Pin, sync::{Arc, Mutex}};
    use tokio::time::{timeout, Duration};

    #[derive(Default)]
    struct FakeHost(Mutex<Vec<(String, Value)>>);
    impl Host for FakeHost {
        fn files_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_files__".into())
        }
        fn state_dir(&self) -> Result<std::path::PathBuf, String> {
            Ok("/__nova_test_state__".into())
        }
        fn emit(&self, event: &str, payload: Value) {
            self.0.lock().unwrap().push((event.into(), payload));
        }
        fn emit_to(&self, _: &str, _: &str, _: Value) { panic!("unexpected targeted event") }
    }
    struct FakeClient {
        change: Mutex<Option<Result<Value, String>>>,
        history: Mutex<VecDeque<Result<Value, String>>>,
        pending: bool,
    }
    impl ConversationClient for FakeClient {
        fn change(&self, _: Option<String>) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
            Box::pin(async move {
                if self.pending { return std::future::pending().await; }
                self.change.lock().unwrap().take().unwrap()
            })
        }
        fn history(&self) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
            Box::pin(async move { self.history.lock().unwrap().pop_front().unwrap() })
        }
    }
    fn setup(change: Result<Value, String>, pending: bool)
        -> (Arc<OwnedSession>, Arc<FakeHost>, Arc<FakeClient>) {
        let host = Arc::new(FakeHost::default());
        let session = Arc::new(OwnedSession {
            state: Arc::new(Bridge::default()), host: host.clone(),
            runtime: tokio::runtime::Handle::current(),
        });
        let history = json!({"id":"a","messages":[],"last_turn_id":0});
        let client = Arc::new(FakeClient {
            change: Mutex::new(Some(change)), history: Mutex::new(vec![Ok(history)].into()), pending,
        });
        (session, host, client)
    }
    async fn wait_events(host: &FakeHost, count: usize) {
        timeout(Duration::from_secs(2), async {
            while host.0.lock().unwrap().len() < count { tokio::task::yield_now().await; }
        }).await.unwrap();
    }
    fn uncertain() -> (String, Value) {
        ("conversation-uncertain".into(), json!({"uncertain":true,"reason":UNCERTAIN_REASON}))
    }
    fn synced(version: u64) -> [(String, Value); 2] {
        [("conversation-sync".into(), json!({"version":version})),
         ("conversation-uncertain".into(), json!({"uncertain":false}))]
    }

    #[tokio::test]
    async fn successful_change_then_resync() {
        let (session, host, client) = setup(Ok(json!({"id":"a"})), false);
        let result = conversation_mutation(session.clone(), client, None).await.unwrap();
        assert_eq!(result, json!({"id":"a","messages":[],"transcript_version":1}));
        wait_events(&host, 4).await;
        let mut expected = vec![uncertain(), ("conversation-uncertain".into(), json!({"uncertain":false}))];
        expected.extend(synced(2));
        assert_eq!(*host.0.lock().unwrap(), expected);
        assert!(!session.state.chats.lock().unwrap().conversation_uncertain);
    }

    #[tokio::test]
    async fn switch_applies_history_and_failure_is_uncertain() {
        let (session, host, client) = setup(Ok(json!({"id":"b","messages":[
            {"role":"user","text":"previous"}
        ]})), false);
        let result = conversation_mutation(session, client, Some("b".into())).await.unwrap();
        assert_eq!(result["messages"], json!([
            {"role":"user","origin":"history","text":"previous","lines":[]}
        ]));
        wait_events(&host, 4).await;
        let (session, host, client) = setup(Err("rejected".into()), false);
        assert_eq!(conversation_mutation(session, client, Some("b".into())).await.unwrap_err(),
            format!("{UNCERTAIN_REASON} (rejected)"));
        wait_events(&host, 3).await;
    }

    #[tokio::test]
    async fn certain_rejection_still_resyncs() {
        let (session, host, client) = setup(Err("rejected".into()), false);
        assert_eq!(conversation_mutation(session, client, None).await.unwrap_err(),
            format!("{UNCERTAIN_REASON} (rejected)"));
        wait_events(&host, 3).await;
        let mut expected = vec![uncertain()]; expected.extend(synced(1));
        assert_eq!(*host.0.lock().unwrap(), expected);
    }

    #[tokio::test]
    async fn lost_answer_stays_uncertain_until_resync() {
        let (session, host, client) = setup(Err("request timed out".into()), false);
        assert_eq!(conversation_mutation(session.clone(), client, None).await.unwrap_err(),
            format!("{UNCERTAIN_REASON} (request timed out)"));
        assert!(session.state.chats.lock().unwrap().conversation_uncertain);
        wait_events(&host, 3).await;
        let mut expected = vec![uncertain()]; expected.extend(synced(1));
        assert_eq!(*host.0.lock().unwrap(), expected);
        assert!(!session.state.chats.lock().unwrap().conversation_uncertain);
    }

    #[tokio::test]
    async fn dropping_inflight_change_resyncs() {
        let (session, host, client) = setup(Ok(json!({})), true);
        let task = tokio::spawn(conversation_mutation(session.clone(), client, None));
        wait_events(&host, 1).await;
        task.abort(); assert!(task.await.unwrap_err().is_cancelled());
        wait_events(&host, 3).await;
        let mut expected = vec![uncertain()]; expected.extend(synced(1));
        assert_eq!(*host.0.lock().unwrap(), expected);
        assert!(!session.state.chats.lock().unwrap().mutation_in_progress);
    }

    #[tokio::test]
    async fn concurrent_change_is_rejected_without_extra_events() {
        let (session, host, client) = setup(Ok(json!({})), true);
        let task = tokio::spawn(conversation_mutation(session.clone(), client.clone(), None));
        wait_events(&host, 1).await;
        assert_eq!(conversation_mutation(session, client, None).await.unwrap_err(),
            "Hay una conversación en curso");
        assert_eq!(*host.0.lock().unwrap(), vec![uncertain()]);
        task.abort(); let _ = task.await;
        wait_events(&host, 3).await;
    }

    #[tokio::test]
    async fn guard_can_drop_on_thread_without_runtime() {
        let (session, host, client) = setup(Ok(json!({})), false);
        assert!(session.state.chats.lock().unwrap().begin_conversation());
        let guard = MutationGuard::new(session.clone(), client);
        std::thread::spawn(move || drop(guard)).join().unwrap();
        wait_events(&host, 2).await;
        assert_eq!(*host.0.lock().unwrap(), synced(1));
        assert!(!session.state.chats.lock().unwrap().mutation_in_progress);
    }
}
