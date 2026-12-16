use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Debug)]
pub(crate) struct AttentionItemSummary {
    pub id: i64,
    pub node: String,
    pub session: String,
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
    pub question_id: Option<String>,
}

pub(crate) enum ConvEvent {
    AskStarted,
    AskFinished,
    Presence(bool),
}
pub(crate) enum ItemEvent {
    Open(AttentionItemSummary),
    Closed(i64),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpeakEvent {
    Delta(String),
    Final { text: String, aborted: bool },
    Error { code: String, message: String },
}
pub(crate) trait Speaker: Send + Sync {
    fn speak(&self, prompt: String) -> mpsc::Receiver<SpeakEvent>;
}
pub(crate) trait Delivery: Send + Sync {
    fn online(&self) -> bool;
    fn push(&self, chat_id: &str, event: &SpeakEvent);
}
pub(crate) async fn run(
    idle: Duration,
    mut items: mpsc::Receiver<ItemEvent>,
    mut conv: mpsc::Receiver<ConvEvent>,
    speaker: Arc<dyn Speaker>,
    delivery: Arc<dyn Delivery>,
    mut shutdown: oneshot::Receiver<()>,
) {
    use super::conversation::{Conversation, Decision};
    use std::{collections::HashMap, time::Instant};

    let mut state = Conversation::new(idle);
    let mut summaries = HashMap::new();
    let mut items_open = true;
    let mut conv_open = true;
    // Delivery exposes no notification when online changes, so retry without spinning.
    let retry = Duration::from_millis(50).max(idle.min(Duration::from_secs(1)));
    let mut retry_at = None;
    loop {
        let now = Instant::now();
        let deadline = state
            .next_deadline(now)
            .map(|d| d.max(retry_at.unwrap_or(d)));
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            event = conv.recv(), if conv_open => match event {
                Some(ConvEvent::AskStarted) => state.ask_started(Instant::now()),
                Some(ConvEvent::AskFinished) => state.ask_finished(Instant::now()),
                Some(ConvEvent::Presence(active)) => state.presence(active, Instant::now()),
                None => conv_open = false,
            },
            event = items.recv(), if items_open => match event {
                Some(ItemEvent::Open(item)) => {
                    state.item_added(item.id, Instant::now());
                    summaries.insert(item.id, item);
                }
                Some(ItemEvent::Closed(id)) => { state.item_removed(id); summaries.remove(&id); }
                None => items_open = false,
            },
            _ = async { tokio::time::sleep_until(tokio::time::Instant::from_std(deadline.unwrap())).await }, if deadline.is_some() => {
                if let Decision::Announce(ids) = state.decide(Instant::now()) {
                    if !delivery.online() {
                        retry_at = Instant::now().checked_add(retry);
                        continue;
                    }
                    let mut random = [0u8; 16];
                    if getrandom::fill(&mut random).is_err() {
                        retry_at = Instant::now().checked_add(retry);
                        continue;
                    }
                    let chat_id: String = random.iter().map(|b| format!("{b:02x}")).collect();
                    let batch: Vec<_> = ids.iter().filter_map(|id| summaries.get(id).cloned()).collect();
                    let mut stream = speaker.speak(build_prompt(&batch));
                    loop {
                        tokio::select! {
                            _ = &mut shutdown => return,
                            event = stream.recv() => match event {
                                Some(event) => delivery.push(&chat_id, &event),
                                None => break,
                            },
                        }
                    }
                    state.announced(&ids);
                    retry_at = None;
                }
            }
        }
    }
}
fn build_prompt(items: &[AttentionItemSummary]) -> String {
    use std::fmt::Write;
    let mut prompt = String::from("Informa al usuario de estos asuntos pendientes de forma natural; no respondas por el usuario ni tomes decisiones en su nombre.\n");
    for item in items {
        let _ = writeln!(
            prompt,
            "- id: {}; nodo: {}; sesión: {}; tipo: {}; título: {}; detalle: {}; pregunta: {}",
            item.id,
            item.node,
            item.session,
            item.kind,
            item.title,
            item.detail.as_deref().unwrap_or(""),
            item.question_id.as_deref().unwrap_or("")
        );
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };
    const IDLE: Duration = Duration::from_millis(50);
    #[derive(Default)]
    struct Fake {
        online: AtomicBool,
        prompts: Mutex<Vec<String>>,
        pushed: Mutex<Vec<(String, SpeakEvent)>>,
    }
    impl Speaker for Fake {
        fn speak(&self, prompt: String) -> mpsc::Receiver<SpeakEvent> {
            self.prompts.lock().unwrap().push(prompt);
            let (tx, rx) = mpsc::channel(2);
            tx.try_send(SpeakEvent::Delta("hola".into())).unwrap();
            tx.try_send(SpeakEvent::Final {
                text: "hola".into(),
                aborted: false,
            })
            .unwrap();
            rx
        }
    }
    impl Delivery for Fake {
        fn online(&self) -> bool {
            self.online.load(Ordering::SeqCst)
        }
        fn push(&self, id: &str, event: &SpeakEvent) {
            self.pushed.lock().unwrap().push((id.into(), event.clone()));
        }
    }
    fn item(id: i64) -> AttentionItemSummary {
        AttentionItemSummary {
            id,
            node: format!("node{id}"),
            session: format!("session{id}"),
            kind: "needs_you".into(),
            title: format!("title{id}"),
            detail: Some(format!("detail{id}")),
            question_id: Some("q1".into()),
        }
    }
    struct Harness {
        fake: Arc<Fake>,
        items: mpsc::Sender<ItemEvent>,
        conv: mpsc::Sender<ConvEvent>,
        shutdown: Option<oneshot::Sender<()>>,
    }
    impl Harness {
        fn new(online: bool) -> Self {
            let fake = Arc::new(Fake::default());
            fake.online.store(online, Ordering::SeqCst);
            let (items, ir) = mpsc::channel(16);
            let (conv, cr) = mpsc::channel(16);
            let (shutdown, sr) = oneshot::channel();
            tokio::spawn(run(IDLE, ir, cr, fake.clone(), fake.clone(), sr));
            Self {
                fake,
                items,
                conv,
                shutdown: Some(shutdown),
            }
        }
        async fn wait(&self) {
            tokio::time::sleep(IDLE * 4).await;
        }
    }
    impl Drop for Harness {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
        }
    }
    #[tokio::test]
    async fn idle_item_pushes_stream() {
        let h = Harness::new(true);
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.wait().await;
        let p = h.fake.pushed.lock().unwrap();
        assert_eq!(p.len(), 2);
        assert!(!p[0].0.is_empty());
        assert_eq!(p[0].0, p[1].0);
        assert_eq!(p[0].1, SpeakEvent::Delta("hola".into()));
        assert_eq!(
            p[1].1,
            SpeakEvent::Final {
                text: "hola".into(),
                aborted: false
            }
        );
    }
    #[tokio::test]
    async fn ask_defers_until_idle() {
        let h = Harness::new(true);
        h.conv.send(ConvEvent::AskStarted).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.wait().await;
        assert!(h.fake.pushed.lock().unwrap().is_empty());
        h.conv.send(ConvEvent::AskFinished).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(h.fake.pushed.lock().unwrap().is_empty());
        h.wait().await;
        assert_eq!(h.fake.pushed.lock().unwrap().len(), 2);
    }
    #[tokio::test]
    async fn closed_before_idle_is_not_pushed() {
        let h = Harness::new(true);
        h.conv.send(ConvEvent::AskStarted).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.items.send(ItemEvent::Closed(1)).await.unwrap();
        h.conv.send(ConvEvent::AskFinished).await.unwrap();
        h.wait().await;
        assert!(h.fake.pushed.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn items_are_batched() {
        let h = Harness::new(true);
        h.conv.send(ConvEvent::AskStarted).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.items.send(ItemEvent::Open(item(2))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.conv.send(ConvEvent::AskFinished).await.unwrap();
        h.wait().await;
        let p = h.fake.prompts.lock().unwrap();
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("title1") && p[0].contains("title2"));
    }
    #[tokio::test]
    async fn offline_then_online() {
        let h = Harness::new(false);
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.wait().await;
        assert!(h.fake.pushed.lock().unwrap().is_empty());
        h.fake.online.store(true, Ordering::SeqCst);
        h.wait().await;
        assert_eq!(h.fake.pushed.lock().unwrap().len(), 2);
    }
    #[tokio::test]
    async fn announced_not_repeated() {
        let h = Harness::new(true);
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.wait().await;
        h.items.send(ItemEvent::Open(item(1))).await.unwrap();
        h.wait().await;
        assert_eq!(h.fake.prompts.lock().unwrap().len(), 1);
        assert_eq!(h.fake.pushed.lock().unwrap().len(), 2);
    }
    #[test]
    fn prompt_includes_context_and_no_user_answer() {
        let p = build_prompt(&[item(1)]);
        for s in [
            "node1",
            "session1",
            "title1",
            "detail1",
            "no respondas por el usuario",
        ] {
            assert!(p.contains(s), "missing {s}: {p}");
        }
    }
}
