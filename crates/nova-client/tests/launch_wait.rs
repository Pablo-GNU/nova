use nova_client::{desktop::{DesktopBackend, Fake, LaunchWatch}, Handler};
use nova_proto::*;
use std::sync::{mpsc as channel, Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

type Result<T> = std::result::Result<T, (ErrorCode, String)>;
struct Watch {
    receiver: channel::Receiver<isize>,
    polled: channel::Sender<()>,
    raised: Arc<Mutex<Vec<isize>>>,
    slow: Option<(channel::Sender<()>, channel::Receiver<()>)>,
    fronts: usize,
    failed: bool,
}
impl LaunchWatch for Watch {
    fn poll(&mut self, last: bool) -> Result<Option<isize>> {
        let _ = self.polled.send(());
        let window = self.receiver.try_recv().ok();
        if window == Some(43) {
            if let Some((started, release)) = self.slow.take() {
                started.send(()).unwrap();
                release.recv().unwrap();
            }
        }
        if window == Some(-2) { self.failed = true; }
        if self.failed && last && (window.is_none() || window == Some(-2)) {
            return Err((ErrorCode::Internal, format!("{}no window was verified in front \
                (the program ended with code 1)", LAUNCH_STARTED_UNVERIFIED)));
        }
        match window {
            Some(-1) => Err((ErrorCode::Internal, "poll failed".into())),
            Some(-2) => Ok(None),
            value => Ok(value),
        }
    }
    fn focus(&mut self, window: isize) -> Result<()> {
        if window == 47 { return Err((ErrorCode::Internal, "focus failed".into())); }
        if window == 48 { return Err((ErrorCode::Denied, "focus denied".into())); }
        self.raised.lock().unwrap().push(window);
        Ok(())
    }
    fn ready(&mut self, window: isize) -> Result<bool> {
        Ok(window != 50)
    }
    fn front(&mut self, window: isize) -> Result<bool> {
        if let Some((started, release)) = self.slow.take() {
            started.send(()).unwrap();
            release.recv().unwrap();
        }
        self.fronts += 1;
        Ok(match window {
            44 => self.fronts != 2,
            45 => self.fronts == 1,
            46 => self.raised.lock().unwrap().len() >= 2,
            _ => true,
        })
    }
}
struct Backend {
    fake: Fake,
    receiver: Option<channel::Receiver<isize>>,
    polled: channel::Sender<()>,
    raised: Arc<Mutex<Vec<isize>>>,
    slow: Option<(channel::Sender<()>, channel::Receiver<()>)>,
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
        Ok(Some(Box::new(Watch { receiver: self.receiver.take().unwrap(),
            polled: self.polled.clone(), raised: self.raised.clone(), slow: self.slow.take(),
            fronts: 0, failed: false })))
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
        raised: raised.clone(), slow: None,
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
async fn failed_poll(error: bool) {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _poll_rx) = channel::channel();
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: Arc::new(Mutex::new(Vec::new())), slow: None };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    if error { window_tx.send(-1).unwrap(); }
    let response = send(&h, &mut rx, Message::DesktopLaunch(DesktopLaunch {
        session: "old".into(), program: "app".into(), args: vec![],
    })).await;
    let expected = if error {
        "application started but its window could not be checked: poll failed"
    } else { "application started but no window was verified in front" };
    assert!(matches!(response, Message::Error(e) if e.code == ErrorCode::Internal
        && e.message == expected));
}
#[tokio::test]
async fn no_window_reports_started_but_unverified() { failed_poll(false).await; }
#[tokio::test]
async fn poll_error() { failed_poll(true).await; }
#[tokio::test]
async fn failed_launch_keeps_exact_error() {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _) = channel::channel();
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: Arc::new(Mutex::new(Vec::new())), slow: None };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    window_tx.send(-2).unwrap();
    let started = std::time::Instant::now();
    let reply = send(&h, &mut rx, Message::DesktopLaunch(DesktopLaunch {
        session: "old".into(), program: "app".into(), args: vec![],
    })).await;
    assert!(started.elapsed() >= Duration::from_millis(5900));
    assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Internal
        && e.message == "application started but no window was verified in front \
            (the program ended with code 1)"));
}
async fn during_raise(close_session: bool, before_focus: bool) {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _) = channel::channel();
    let (started_tx, started_rx) = channel::channel();
    let (release_tx, release_rx) = channel::channel();
    let raised = Arc::new(Mutex::new(Vec::new()));
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: raised.clone(), slow: Some((started_tx, release_rx)) };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    let worker = h.clone();
    let launch = tokio::spawn(async move {
        worker.handle(Envelope::new("launch", "node", None, Message::DesktopLaunch(
            DesktopLaunch { session: "old".into(), program: "app".into(), args: vec![] }
        ))).await;
    });
    let window = if before_focus { 43 } else { 42 };
    window_tx.send(window).unwrap();
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let request = if close_session { close() } else {
        Message::DesktopScreenshot(DesktopScreenshot {
            session: "old".into(), display: 0, max_dimension: None,
        })
    };
    let response = tokio::time::timeout(Duration::from_secs(1), send(&h, &mut rx, request)).await;
    release_tx.send(()).unwrap();
    let response = response.expect("request blocked during raise");
    if close_session { assert!(matches!(response, Message::DesktopResult(r) if r.ok)); }
    else { assert!(matches!(response, Message::DesktopScreenshotResult(_))); }
    launch.await.unwrap();
    let reply = rx.recv().await.unwrap().message;
    if close_session { assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Denied)); }
    else { assert!(matches!(reply, Message::DesktopResult(r) if r.ok)); }
    assert_eq!(*raised.lock().unwrap(), if before_focus { vec![] } else { vec![window] });
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_before_focus() { during_raise(true, true).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_during_raise() { during_raise(true, false).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn screenshot_during_raise() { during_raise(false, false).await; }
async fn stolen(window: isize) {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _) = channel::channel();
    let raised = Arc::new(Mutex::new(Vec::new()));
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: raised.clone(), slow: None };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    if window == 49 {
        window_tx.send(-2).unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            window_tx.send(42).unwrap();
        });
    } else { window_tx.send(window).unwrap(); }
    let reply = send(&h, &mut rx, Message::DesktopLaunch(DesktopLaunch {
        session: "old".into(), program: "app".into(), args: vec![],
    })).await;
    if window == 44 || window == 46 || window == 49 {
        assert!(matches!(reply, Message::DesktopResult(r) if r.ok));
    } else if window == 47 {
        assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Internal
        && e.message == "application opened but could not be brought to the front: focus failed"));
    } else if window == 48 {
        assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Denied
            && e.message == "focus denied"));
    } else {
        assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Internal
            && e.message == "application opened but could not be brought to the front"));
    }
    let expected = match window { 47 | 48 => vec![], 49 => vec![42], _ => vec![window, window] };
    assert_eq!(*raised.lock().unwrap(), expected);
}
#[tokio::test]
async fn focus_stolen_and_recovered() { stolen(44).await; }
#[tokio::test]
async fn focus_stolen_for_good() { stolen(45).await; }
#[tokio::test]
async fn focus_retry_when_never_seen() { stolen(46).await; }
#[tokio::test]
async fn nonzero_handoff_can_open_window_late() { stolen(49).await; }
#[tokio::test]
async fn focus_failure_is_unverified_unless_denied() { stolen(47).await; stolen(48).await; }
#[tokio::test]
async fn no_input_focus_reports_unverified_after_front_verification() {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _) = channel::channel();
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: Arc::new(Mutex::new(Vec::new())), slow: None };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    window_tx.send(50).unwrap();
    let start = std::time::Instant::now();
    let reply = send(&h, &mut rx, Message::DesktopLaunch(DesktopLaunch {
        session: "old".into(), program: "app".into(), args: vec![],
    })).await;
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert!(matches!(reply, Message::Error(e) if e.code == ErrorCode::Internal
        && e.message == "application opened but the window may not accept input yet"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_stop_interrupts_input_readiness_wait() {
    let (tx, mut rx) = mpsc::channel(16);
    let (window_tx, window_rx) = channel::channel();
    let (poll_tx, _) = channel::channel();
    let raised = Arc::new(Mutex::new(Vec::new()));
    let backend = Backend { fake: Fake::default(), receiver: Some(window_rx), polled: poll_tx,
        raised: raised.clone(), slow: None };
    let h = Handler::with_desktop_backend("node", tx, Box::new(backend));
    send(&h, &mut rx, open("old")).await;
    window_tx.send(50).unwrap();
    let worker = h.clone();
    let launch = tokio::spawn(async move {
        worker.handle(Envelope::new("launch", "node", None,
            Message::DesktopLaunch(DesktopLaunch {
                session: "old".into(), program: "app".into(), args: vec![],
            }))).await;
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(*raised.lock().unwrap(), vec![50]);
    assert!(matches!(send(&h, &mut rx, close()).await, Message::DesktopResult(r) if r.ok));
    tokio::time::timeout(Duration::from_millis(300), launch).await.unwrap().unwrap();
    assert!(matches!(rx.recv().await.unwrap().message,
        Message::Error(e) if e.code == ErrorCode::Denied));
}

#[tokio::test]
async fn close_during_wait() { scenario(0).await; }
#[tokio::test]
async fn screenshot_during_wait() { scenario(1).await; }
#[tokio::test]
async fn normal_launch() { scenario(2).await; }
#[tokio::test]
async fn replacement_session() { scenario(3).await; }
