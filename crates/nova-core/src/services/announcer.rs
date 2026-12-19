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
    pub options: Option<Vec<String>>,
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
    fn refresh(&self, summaries: &mut std::collections::HashMap<i64, AttentionItemSummary>) -> bool;
    fn online(&self) -> bool;
    // True only when at least one modern control and no legacy chat recipient is online.
    fn modern_only(&self) -> bool { false }
    fn start(self: Arc<Self>, asks: Vec<nova_proto::PushAsk>) -> Box<dyn DeliverySession>;
}
pub(crate) trait DeliverySession: Send {
    fn count(&self) -> usize;
    fn push<'a>(
        &'a mut self,
        chat_id: &'a str,
        event: &'a SpeakEvent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>>;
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
                    if delivery.modern_only() { state.announced(&[item.id]); }
                    summaries.insert(item.id, item);
                }
                Some(ItemEvent::Closed(id)) => { state.item_removed(id); summaries.remove(&id); }
                None => items_open = false,
            },
            _ = async { tokio::time::sleep_until(tokio::time::Instant::from_std(deadline.unwrap())).await }, if deadline.is_some() => {
                if let Decision::Announce(mut ids) = state.decide(Instant::now()) {
                    // Feed events establish order, not freshness. Retry rather than send stale options.
                    if !delivery.refresh(&mut summaries) {
                        retry_at = Instant::now().checked_add(retry);
                        continue;
                    }
                    ids.retain(|id| {
                        if summaries.contains_key(id) { return true; }
                        state.item_removed(*id);
                        false
                    });
                    if ids.is_empty() { continue; }
                    // Only actionable asks consume wire capacity; retain the preceding notices.
                    let mut asks = 0;
                    let end = ids.iter().position(|id| {
                        if summaries.get(id).is_some_and(|item| item.kind == "needs_you" && item.question_id.is_some() && item.options.is_some()) {
                            asks += 1;
                        }
                        asks > nova_proto::MAX_PUSH_ASKS
                    }).unwrap_or(ids.len());
                    ids.truncate(end);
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
                    let asks = batch.iter().filter_map(|item| {
                        if item.kind != "needs_you" { return None; }
                        Some(nova_proto::PushAsk {
                            node: item.node.clone(),
                            session: item.session.clone(),
                            question_id: item.question_id.clone()?,
                            title: item.title.clone(),
                            options: item.options.clone()?,
                            attention_id: item.id,
                        })
                    }).collect();
                    let mut session = delivery.clone().start(asks);
                    let controls = session.count();
                    if controls == 0 {
                        // Modern controls receive the attention feed directly. Do not retain a
                        // legacy-chat backlog or run the chat-only brain speaker for them.
                        // The attention queue remains untouched for a future voice flow.
                        if delivery.online() { state.announced(&ids); retry_at = None; }
                        else { retry_at = Instant::now().checked_add(retry); }
                        continue;
                    }
                    eprintln!("announce: chat_id={chat_id} items={} controls={controls}", batch.len());
                    let mut stream = speaker.speak(build_prompt(&batch));
                    let mut failed = false;
                    let mut final_delivered = 0;
                    let mut deltas = 0;
                    let mut chars = 0;
                    loop {
                        tokio::select! {
                            _ = &mut shutdown => return,
                            event = stream.recv() => match event {
                                Some(event) => {
                                    match &event {
                                        SpeakEvent::Delta(text) => { deltas += 1; chars += text.chars().count(); },
                                        SpeakEvent::Final { text, .. } => chars = text.chars().count(),
                                        SpeakEvent::Error { .. } => failed = true,
                                    }
                                    let accepted = tokio::select! {
                                        _ = &mut shutdown => return,
                                        count = session.push(&chat_id, &event) => count,
                                    };
                                    if matches!(event, SpeakEvent::Final { .. }) { final_delivered = accepted; }
                                },
                                None => break,
                            },
                        }
                    }
                    eprintln!("announce: chat_id={chat_id} delivered={final_delivered}/{controls} deltas={deltas} final={} chars={chars}", if !failed && final_delivered > 0 { "ok" } else { "failed" });
                    if failed || final_delivered == 0 {
                        retry_at = Instant::now().checked_add(idle.max(Duration::from_millis(50)));
                    } else {
                        state.announced(&ids);
                        retry_at = None;
                    }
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
        fn refresh(&self, _: &mut std::collections::HashMap<i64, AttentionItemSummary>) -> bool {
            true
        }
        fn online(&self) -> bool {
            self.online.load(Ordering::SeqCst)
        }
        fn start(self: Arc<Self>, _asks: Vec<nova_proto::PushAsk>) -> Box<dyn DeliverySession> {
            Box::new(self)
        }
    }
    impl DeliverySession for Arc<Fake> {
        fn count(&self) -> usize {
            1
        }
        fn push<'a>(
            &'a mut self,
            id: &'a str,
            event: &'a SpeakEvent,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
            Box::pin(async move {
                self.pushed.lock().unwrap().push((id.into(), event.clone()));
                1
            })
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
            options: None,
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
    async fn nine_notices_share_one_digest() {
        let h = Harness::new(true);
        h.conv.send(ConvEvent::AskStarted).await.unwrap();
        for id in 1..=9 {
            let mut notice = item(id);
            notice.kind = "notice".into();
            h.items.send(ItemEvent::Open(notice)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.conv.send(ConvEvent::AskFinished).await.unwrap();
        h.wait().await;
        let prompts = h.fake.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        for id in 1..=9 {
            assert!(prompts[0].contains(&format!("título: title{id};")));
        }
        assert_eq!(h.fake.pushed.lock().unwrap().len(), 2);
    }
    #[tokio::test]
    async fn mixed_items_only_count_structured_asks() {
        let h = Harness::new(true);
        h.conv.send(ConvEvent::AskStarted).await.unwrap();
        for id in 1..=11 {
            let mut entry = item(id);
            if id == 2 { entry.kind = "notice".into(); }
            else if id != 3 { entry.options = Some(vec!["yes".into()]); }
            h.items.send(ItemEvent::Open(entry)).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.conv.send(ConvEvent::AskFinished).await.unwrap();
        h.wait().await;
        let prompts = h.fake.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 2);
        for id in 1..=10 {
            assert!(prompts[0].contains(&format!("título: title{id};")));
            assert!(!prompts[1].contains(&format!("título: title{id};")));
        }
        assert!(prompts[1].contains("título: title11;"));
        assert!(!prompts[0].contains("título: title11;"));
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
    struct Controlled {
        online: AtomicBool,
        calls: mpsc::UnboundedSender<mpsc::Sender<SpeakEvent>>,
        pushed: Mutex<Vec<SpeakEvent>>,
        offline_after_delta: AtomicBool,
        reject_final: AtomicBool,
    }
    impl Speaker for Controlled {
        fn speak(&self, _: String) -> mpsc::Receiver<SpeakEvent> {
            let (tx, rx) = mpsc::channel(8);
            self.calls.send(tx).unwrap();
            rx
        }
    }
    impl Delivery for Controlled {
        fn refresh(&self, _: &mut std::collections::HashMap<i64, AttentionItemSummary>) -> bool {
            true
        }
        fn online(&self) -> bool {
            self.online.load(Ordering::SeqCst)
        }
        fn start(self: Arc<Self>, _asks: Vec<nova_proto::PushAsk>) -> Box<dyn DeliverySession> {
            Box::new(self)
        }
    }
    impl DeliverySession for Arc<Controlled> {
        fn count(&self) -> usize {
            1
        }
        fn push<'a>(
            &'a mut self,
            _: &'a str,
            event: &'a SpeakEvent,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
            Box::pin(async move {
                if !self.online.load(Ordering::SeqCst) {
                    return 0;
                }
                if matches!(event, SpeakEvent::Final { .. })
                    && self.reject_final.swap(false, Ordering::SeqCst)
                {
                    return 0;
                }
                self.pushed.lock().unwrap().push(event.clone());
                if matches!(event, SpeakEvent::Delta(_))
                    && self.offline_after_delta.swap(false, Ordering::SeqCst)
                {
                    self.online.store(false, Ordering::SeqCst);
                }
                1
            })
        }
    }
    type ControlledSetup = (
        Arc<Controlled>,
        mpsc::Receiver<ItemEvent>,
        mpsc::Sender<ItemEvent>,
        mpsc::Receiver<ConvEvent>,
        mpsc::Sender<ConvEvent>,
        mpsc::UnboundedReceiver<mpsc::Sender<SpeakEvent>>,
    );
    fn controlled() -> ControlledSetup {
        let (calls, cr) = mpsc::unbounded_channel();
        let fake = Arc::new(Controlled {
            online: AtomicBool::new(true),
            calls,
            pushed: Mutex::new(Vec::new()),
            offline_after_delta: AtomicBool::new(false),
            reject_final: AtomicBool::new(false),
        });
        let (it, ir) = mpsc::channel(8);
        let (ct, cv) = mpsc::channel(8);
        (fake, ir, it, cv, ct, cr)
    }
    #[tokio::test]
    async fn rejected_final_is_retried_after_idle() {
        let (fake, ir, it, cv, _ct, mut calls) = controlled();
        fake.reject_final.store(true, Ordering::SeqCst);
        let (_shutdown, sr) = oneshot::channel();
        let task = tokio::spawn(run(IDLE, ir, cv, fake.clone(), fake.clone(), sr));
        it.send(ItemEvent::Open(item(1))).await.unwrap();
        let first = tokio::time::timeout(IDLE * 4, calls.recv())
            .await
            .unwrap()
            .unwrap();
        first
            .send(SpeakEvent::Final {
                text: "first".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(first);
        assert!(tokio::time::timeout(IDLE / 2, calls.recv()).await.is_err());
        let second = tokio::time::timeout(IDLE * 5, calls.recv())
            .await
            .expect("rejected final must retry")
            .unwrap();
        assert!(fake.pushed.lock().unwrap().is_empty());
        second
            .send(SpeakEvent::Final {
                text: "second".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(second);
        tokio::time::sleep(IDLE * 2).await;
        assert_eq!(
            *fake.pushed.lock().unwrap(),
            vec![SpeakEvent::Final {
                text: "second".into(),
                aborted: false
            }]
        );
        assert!(tokio::time::timeout(IDLE * 2, calls.recv()).await.is_err());
        task.abort();
    }
    #[tokio::test]
    async fn error_retries_after_idle() {
        let (fake, ir, it, cv, _ct, mut calls) = controlled();
        let (_shutdown, sr) = oneshot::channel();
        let task = tokio::spawn(run(IDLE, ir, cv, fake.clone(), fake.clone(), sr));
        it.send(ItemEvent::Open(item(1))).await.unwrap();
        let stream = tokio::time::timeout(IDLE * 4, calls.recv())
            .await
            .unwrap()
            .unwrap();
        stream
            .send(SpeakEvent::Error {
                code: "model".into(),
                message: "failed".into(),
            })
            .await
            .unwrap();
        drop(stream);
        assert!(tokio::time::timeout(IDLE / 2, calls.recv()).await.is_err());
        let retry = tokio::time::timeout(IDLE * 5, calls.recv())
            .await
            .expect("retry after error")
            .unwrap();
        retry
            .send(SpeakEvent::Final {
                text: "ok".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(retry);
        tokio::time::sleep(IDLE * 2).await;
        assert_eq!(fake.pushed.lock().unwrap().len(), 2);
        task.abort();
    }
    #[tokio::test]
    async fn offline_mid_stream_retries_after_idle() {
        let (fake, ir, it, cv, _ct, mut calls) = controlled();
        fake.offline_after_delta.store(true, Ordering::SeqCst);
        let (_shutdown, sr) = oneshot::channel();
        let task = tokio::spawn(run(IDLE, ir, cv, fake.clone(), fake.clone(), sr));
        it.send(ItemEvent::Open(item(1))).await.unwrap();
        let stream = tokio::time::timeout(IDLE * 4, calls.recv())
            .await
            .unwrap()
            .unwrap();
        stream
            .send(SpeakEvent::Delta("partial".into()))
            .await
            .unwrap();
        tokio::time::sleep(IDLE).await;
        stream
            .send(SpeakEvent::Final {
                text: "partial".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(stream);
        tokio::time::sleep(IDLE).await;
        fake.online.store(true, Ordering::SeqCst);
        let retry = tokio::time::timeout(IDLE * 5, calls.recv())
            .await
            .expect("retry after disconnect")
            .unwrap();
        retry
            .send(SpeakEvent::Final {
                text: "ok".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(retry);
        tokio::time::sleep(IDLE * 2).await;
        assert!(fake.pushed.lock().unwrap().contains(&SpeakEvent::Final {
            text: "ok".into(),
            aborted: false
        }));
        task.abort();
    }
    #[tokio::test]
    async fn conversation_events_during_stream_are_applied() {
        let (fake, ir, it, cv, ct, mut calls) = controlled();
        let (_shutdown, sr) = oneshot::channel();
        let task = tokio::spawn(run(IDLE, ir, cv, fake.clone(), fake.clone(), sr));
        it.send(ItemEvent::Open(item(1))).await.unwrap();
        let stream = tokio::time::timeout(IDLE * 4, calls.recv())
            .await
            .unwrap()
            .unwrap();
        ct.send(ConvEvent::AskStarted).await.unwrap();
        it.send(ItemEvent::Open(item(2))).await.unwrap();
        stream
            .send(SpeakEvent::Final {
                text: "ok".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(stream);
        assert!(tokio::time::timeout(IDLE * 3, calls.recv()).await.is_err());
        ct.send(ConvEvent::AskFinished).await.unwrap();
        assert!(tokio::time::timeout(IDLE / 2, calls.recv()).await.is_err());
        let retry = tokio::time::timeout(IDLE * 5, calls.recv())
            .await
            .expect("announce after ask")
            .unwrap();
        retry
            .send(SpeakEvent::Final {
                text: "ok".into(),
                aborted: false,
            })
            .await
            .unwrap();
        drop(retry);
        task.abort();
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
