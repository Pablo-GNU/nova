use nova_client::{desktop::{DesktopBackend, Fake, LaunchWatch}, Handler};
use nova_proto::*;
use std::sync::{mpsc as channel, Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

type Result<T> = std::result::Result<T, (ErrorCode, String)>;
struct Watch(channel::Receiver<isize>, channel::Sender<()>);
impl LaunchWatch for Watch {
    fn poll(&mut self, _: bool) -> Option<isize> {
        let _ = self.1.send(());
        self.0.try_recv().ok()
    }
}
struct Backend {
    fake: Fake,
    receiver: Option<channel::Receiver<isize>>,
    polled: channel::Sender<()>,
    raised: Arc<Mutex<Vec<isize>>>,
}
impl DesktopBackend for Backend {
    fn capture_backend(&self) -> Box<dyn DesktopBackend> { Box::new(self.fake.clone()) }
    fn screen(&self) -> Option<Screen> { self.fake.screen() }
    fn screenshot(&mut self, d: u32, m: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
        self.fake.screenshot(d, m)
    }
    fn pointer_move(&mut self, x: i32, y: i32) -> Result<()> { self.fake.pointer_move(x, y) }
    fn click(&mut self, b: DesktopButton, n: u32) -> Result<()> { self.fake.click(b, n) }
    fn scroll(&mut self, x: i32, y: i32) -> Result<()> { self.fake.scroll(x, y) }
    fn key(&mut self, k: &str, m: &[DesktopModifier]) -> Result<()> { self.fake.key(k, m) }
    fn type_text(&mut self, t: &str) -> Result<()> { self.fake.type_text(t) }
    fn launch(&mut self, _: &str, _: &[String]) -> Result<()> { Ok(()) }
    fn launch_start(&mut self, _: &str, _: &[String]) -> Result<Option<Box<dyn LaunchWatch>>> {
        Ok(Some(Box::new(Watch(self.receiver.take().unwrap(), self.polled.clone()))))
    }
    fn launch_raise(&mut self, window: isize) -> Result<()> {
        self.raised.lock().unwrap().push(window);
        Ok(())
    }
    fn border(&mut self, b: bool) -> Result<()> { self.fake.border(b) }
    fn release_all(&mut self) -> Result<()> { self.fake.release_all() }
}
fn open(s: &str) -> Message {
    Message::DesktopOpen(DesktopOpen {
        session: s.into(), controller: "controller".into(), purple_border: true,
    })
}
fn close() -> Message {
    Message::DesktopClose(DesktopClose {
        session: "old".into(), reason: DesktopCloseReason::EmergencyStop,
    })
}
async fn send(h: &Handler, rx: &mut mpsc::Receiver<Envelope>, msg: Message) -> Message {
    h.handle(Envelope::new("req", "node", None, msg)).await;
    rx.recv().await.unwrap().message
}
async fn scenario(kind: u8) {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, poll_rx) = channel::channel();
    let raised = Arc::new(Mutex::new(Vec::new()));
    let backend = Backend {
        fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: raised.clone(),
    };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    assert!(matches!(send(&h, &mut rx, open("old")).await, Message::DesktopResult(_)));
    let worker = h.clone();
    let launch = tokio::spawn(async move {
        worker.handle(Envelope::new("launch", "node", None,
            Message::DesktopLaunch(DesktopLaunch {
                session: "old".into(), program: "app".into(), args: vec![],
            }))).await;
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while poll_rx.try_recv().is_err() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    if kind == 0 || kind == 3 {
        let response = tokio::time::timeout(Duration::from_millis(200),
            send(&h, &mut rx, close())).await.expect("close blocked");
        assert!(matches!(response, Message::DesktopResult(r) if r.ok));
        if kind == 3 {
            assert!(matches!(send(&h, &mut rx, open("new")).await,
                Message::DesktopResult(r) if r.ok));
        }
    }
    if kind == 1 {
        let response = tokio::time::timeout(Duration::from_millis(200), send(&h, &mut rx,
            Message::DesktopScreenshot(DesktopScreenshot {
                session: "old".into(), display: 0, max_dimension: None,
            }))).await.expect("screenshot blocked");
        assert!(matches!(response, Message::DesktopScreenshotResult(_)));
    }
    let _ = window_tx.send(42);
    tokio::time::timeout(Duration::from_secs(2), launch).await.unwrap().unwrap();
    let reply = rx.recv().await.unwrap();
    if kind == 0 || kind == 3 {
        assert!(matches!(reply.message, Message::Error(e) if e.code == ErrorCode::Denied));
        assert!(raised.lock().unwrap().is_empty());
    } else {
        assert!(matches!(reply.message, Message::DesktopResult(r) if r.ok));
        assert_eq!(*raised.lock().unwrap(), vec![42]);
    }
    if kind == 3 {
        assert!(matches!(send(&h, &mut rx, open("another")).await,
            Message::Error(e) if e.code == ErrorCode::Busy));
    }
}
#[tokio::test]
async fn close_during_wait() { scenario(0).await; }
#[tokio::test]
async fn screenshot_during_wait() { scenario(1).await; }
#[tokio::test]
async fn normal_launch() { scenario(2).await; }
#[tokio::test]
async fn replacement_session() { scenario(3).await; }
