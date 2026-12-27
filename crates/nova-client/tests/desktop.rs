use nova_client::{desktop::{Fake, NoScreen, encode_screenshot}, Handler};
use nova_proto::*;
use std::collections::BTreeMap;
use tokio::sync::mpsc;

async fn send(h: &Handler, rx: &mut mpsc::Receiver<Envelope>, msg: Message) -> Message {
    h.handle(Envelope::new("req", "node", None, msg)).await;
    rx.recv().await.unwrap().message
}
fn open(s: &str) -> Message { Message::DesktopOpen(DesktopOpen { session: s.into(), controller: "controller".into(), purple_border: true }) }
fn movement(s: &str) -> Message { Message::DesktopPointerMove(DesktopPointerMove { session: s.into(), x: 4, y: 5 }) }
fn exec(s: &str) -> Message { Message::DesktopExec(DesktopExec { session: s.into(), request: ExecRequest { command: ExecCommand::Argv { program: "definitely-missing-nova-program".into(), args: vec![] }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: None } }) }
fn setup() -> (Handler, Fake, mpsc::Receiver<Envelope>) { let (tx, rx) = mpsc::channel(64); let fake = Fake::default(); (Handler::with_desktop_backend("node", tx, Box::new(fake.clone())), fake, rx) }

#[tokio::test]
async fn sessions_gate_actions_and_exec() {
    let (h, fake, mut rx) = setup();
    assert!(matches!(send(&h, &mut rx, movement("s")).await, Message::Error(e) if e.code == ErrorCode::Denied));
    assert!(matches!(send(&h, &mut rx, exec("s")).await, Message::Error(e) if e.code == ErrorCode::Denied));
    assert!(matches!(send(&h, &mut rx, open("s")).await, Message::DesktopResult(r) if r.ok));
    assert!(matches!(send(&h, &mut rx, open("other")).await, Message::Error(e) if e.code == ErrorCode::Busy));
    assert!(matches!(send(&h, &mut rx, movement("other")).await, Message::Error(e) if e.code == ErrorCode::Denied));
    assert!(matches!(send(&h, &mut rx, exec("s")).await, Message::Error(e) if e.code == ErrorCode::NotFound));
    assert_eq!(fake.calls(), vec!["border:true"]);
}

#[tokio::test]
async fn dispatch_all_actions_and_capability() {
    let (h, fake, mut rx) = setup();
    assert_eq!(h.screen(), fake.screen());
    assert!(h.screen().is_some());
    send(&h, &mut rx, open("s")).await;
    let actions = vec![movement("s"), Message::DesktopPointerClick(DesktopPointerClick { session:"s".into(), button: DesktopButton::Left, count:2 }), Message::DesktopPointerScroll(DesktopPointerScroll { session:"s".into(), x:1, y:-2 }), Message::DesktopKey(DesktopKey { session:"s".into(), key:"a".into(), modifiers:vec![DesktopModifier::Shift] }), Message::DesktopType(DesktopType { session:"s".into(), text:"hello".into() }), Message::DesktopLaunch(DesktopLaunch { session:"s".into(), program:"app".into(), args:vec!["arg".into()] })];
    for action in actions { assert!(matches!(send(&h, &mut rx, action).await, Message::DesktopResult(r) if r.ok)); }
    assert!(matches!(send(&h, &mut rx, Message::DesktopScreenshot(DesktopScreenshot { session:"s".into(), display:0, max_dimension:Some(100) })).await, Message::DesktopScreenshotResult(r) if r.width > 0 && r.height > 0));
    assert_eq!(fake.calls(), vec!["border:true", "move:4:5", "click:Left:2", "scroll:1:-2", "key:a:[Shift]", "type:hello", "launch:app:[\"arg\"]", "screenshot:0:Some(100)"]);
}

#[tokio::test]
async fn pointer_counts_are_bounded_without_backend_effects() {
    let (h, fake, mut rx) = setup();
    send(&h, &mut rx, open("s")).await;
    for count in [11, u32::MAX] {
        let msg = Message::DesktopPointerClick(DesktopPointerClick { session: "s".into(), button: DesktopButton::Left, count });
        assert!(matches!(send(&h, &mut rx, msg).await, Message::Error(e) if e.code == ErrorCode::Invalid));
    }
    for (x, y) in [(101, 0), (-101, 0), (0, 101), (0, -101), (i32::MIN, 0), (0, i32::MIN)] {
        let msg = Message::DesktopPointerScroll(DesktopPointerScroll { session: "s".into(), x, y });
        assert!(matches!(send(&h, &mut rx, msg).await, Message::Error(e) if e.code == ErrorCode::Invalid));
    }
    assert_eq!(fake.calls(), vec!["border:true"]);
    assert!(matches!(send(&h, &mut rx, Message::DesktopPointerClick(DesktopPointerClick { session: "s".into(), button: DesktopButton::Left, count: 10 })).await, Message::DesktopResult(r) if r.ok));
    assert!(matches!(send(&h, &mut rx, Message::DesktopPointerScroll(DesktopPointerScroll { session: "s".into(), x: -100, y: 100 })).await, Message::DesktopResult(r) if r.ok));
    assert_eq!(fake.calls(), vec!["border:true", "click:Left:10", "scroll:-100:100"]);
}

#[tokio::test]
async fn close_releases_for_every_reason() {
    for reason in [DesktopCloseReason::Done, DesktopCloseReason::Expired, DesktopCloseReason::EmergencyStop] {
        let (h, fake, mut rx) = setup(); send(&h, &mut rx, open("s")).await;
        assert!(matches!(send(&h, &mut rx, Message::DesktopClose(DesktopClose { session:"s".into(), reason })).await, Message::DesktopResult(r) if r.ok));
        assert!(matches!(send(&h, &mut rx, movement("s")).await, Message::Error(e) if e.code == ErrorCode::Denied));
        assert_eq!(fake.calls(), vec!["border:true", "release_all", "border:false"]);
        assert!(matches!(send(&h, &mut rx, open("next")).await, Message::DesktopResult(r) if r.ok));
    }
}

#[tokio::test]
async fn close_succeeds_after_screen_disappears_and_cleanup_fails() {
    for reason in [DesktopCloseReason::Done, DesktopCloseReason::Expired, DesktopCloseReason::EmergencyStop] {
        let (h, fake, mut rx) = setup();
        assert!(matches!(send(&h, &mut rx, open("s")).await, Message::DesktopResult(r) if r.ok));
        fake.set_screen_missing(true);
        fake.set_cleanup_fails(true);
        assert!(matches!(send(&h, &mut rx, Message::DesktopClose(DesktopClose { session: "s".into(), reason })).await, Message::DesktopResult(r) if r.ok));
        assert_eq!(fake.calls(), vec!["border:true", "release_all", "border:false"]);
        fake.set_screen_missing(false);
        fake.set_cleanup_fails(false);
        assert!(matches!(send(&h, &mut rx, open("next")).await, Message::DesktopResult(r) if r.ok));
    }
}

#[tokio::test]
async fn no_screen_errors_for_desktop_requests() {
    let (tx, mut rx) = mpsc::channel(64);
    let h = Handler::with_desktop_backend("node", tx, Box::new(NoScreen));
    assert_eq!(h.screen(), None);
    for message in [open("s"), movement("s"), exec("s"), Message::DesktopClose(DesktopClose { session: "s".into(), reason: DesktopCloseReason::EmergencyStop })] {
        assert!(matches!(send(&h, &mut rx, message).await, Message::Error(e) if e.code == ErrorCode::NoScreen));
    }
}

#[tokio::test]
async fn launch_without_screen_does_not_start_program() {
    let (h, fake, mut rx) = setup();
    send(&h, &mut rx, open("s")).await;
    fake.set_screen_missing(true);
    let result = send(&h, &mut rx, Message::DesktopLaunch(DesktopLaunch {
        session: "s".into(), program: "app".into(), args: vec![],
    })).await;
    assert!(matches!(result, Message::Error(e) if e.code == ErrorCode::NoScreen));
    assert_eq!(fake.calls(), vec!["border:true"]);
}

#[cfg(unix)]
#[tokio::test]
async fn active_exec_is_session_tagged_and_existing_exec_is_preserved() {
    let (h, _, mut rx) = setup();
    send(&h, &mut rx, open("s")).await;
    let request = ExecRequest { command: ExecCommand::Shell { line: "printf desktop".into() }, cwd: None, env: BTreeMap::new(), stdin: false, timeout_secs: None, max_output_bytes: None };
    h.handle(Envelope::new("desktop-exec", "node", None, Message::DesktopExec(DesktopExec { session: "s".into(), request: request.clone() }))).await;
    let mut saw_stream = false;
    loop { let e = rx.recv().await.unwrap(); assert_eq!(e.r#ref.as_deref(), Some("desktop-exec")); match e.message {
        Message::DesktopExecStream(s) => { assert_eq!(s.session, "s"); saw_stream = true; },
        Message::DesktopExecResult(r) => { assert_eq!(r.session, "s"); assert_eq!(r.result.exit_code, Some(0)); break; },
        other => panic!("unexpected {other:?}"),
    }}
    assert!(saw_stream);
    h.handle(Envelope::new("ordinary-exec", "node", None, Message::ExecRequest(request))).await;
    loop { let e = rx.recv().await.unwrap(); match e.message { Message::ExecStream(_) => {}, Message::ExecResult(r) => { assert_eq!(r.exit_code, Some(0)); break; }, other => panic!("unexpected {other:?}") } }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn slow_screenshot_does_not_block_close() {
    use std::time::{Duration, Instant};
    let (h, fake, mut rx) = setup();
    assert!(matches!(send(&h, &mut rx, open("s")).await, Message::DesktopResult(r) if r.ok));
    fake.set_screenshot_delay_ms(1500);
    let capture_handler = h.clone();
    let capture = tokio::spawn(async move { capture_handler.handle(Envelope::new("capture", "node", None, Message::DesktopScreenshot(DesktopScreenshot { session: "s".into(), display: 0, max_dimension: None }))).await; });
    tokio::time::timeout(Duration::from_secs(2), async { while !fake.calls().iter().any(|c| c.starts_with("screenshot:")) { tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
    let start = Instant::now();
    let close_handler = h.clone();
    let close = tokio::spawn(async move { close_handler.handle(Envelope::new("close", "node", None, Message::DesktopClose(DesktopClose { session: "s".into(), reason: DesktopCloseReason::EmergencyStop }))).await; });
    tokio::time::timeout(Duration::from_millis(500), close).await.expect("close blocked by capture").unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(matches!(rx.recv().await.unwrap().message, Message::DesktopResult(r) if r.ok));
    assert_eq!(fake.calls(), vec!["border:true", "screenshot:0:None", "release_all", "border:false"]);
    assert!(matches!(send(&h, &mut rx, open("s")).await, Message::DesktopResult(r) if r.ok));
    capture.await.unwrap();
    let reply = rx.recv().await.unwrap();
    assert_eq!(reply.r#ref.as_deref(), Some("capture"));
    assert!(matches!(reply.message, Message::Error(e) if e.code == ErrorCode::Denied && e.message == "desktop session not active"));
}

#[tokio::test]
async fn concurrent_screenshot_is_busy_until_capture_finishes() {
    use std::time::Duration;
    let (h, fake, mut rx) = setup();
    send(&h, &mut rx, open("s")).await;
    fake.set_screenshot_delay_ms(1200);
    let message = || Message::DesktopScreenshot(DesktopScreenshot { session: "s".into(), display: 0, max_dimension: None });
    let first = h.clone();
    let task = tokio::spawn(async move { first.handle(Envelope::new("first", "node", None, message())).await; });
    tokio::time::timeout(Duration::from_secs(2), async { while !fake.calls().iter().any(|c| c.starts_with("screenshot:")) { tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
    tokio::time::timeout(Duration::from_millis(400), h.handle(Envelope::new("second", "node", None, message()))).await.expect("second capture did not reply promptly");
    let reply = rx.recv().await.unwrap();
    assert_eq!(reply.r#ref.as_deref(), Some("second"));
    assert!(matches!(reply.message, Message::Error(e) if e.code == ErrorCode::Busy));
    assert_eq!(fake.calls(), vec!["border:true", "screenshot:0:None"]);
    task.await.unwrap();
    assert!(matches!(rx.recv().await.unwrap().message, Message::DesktopScreenshotResult(_)));
    fake.set_screenshot_delay_ms(0);
    assert!(matches!(send(&h, &mut rx, message()).await, Message::DesktopScreenshotResult(_)));
    assert_eq!(fake.calls(), vec!["border:true", "screenshot:0:None", "screenshot:0:None"]);
}

#[tokio::test]
async fn slow_capture_does_not_stall_runtime_timer() {
    use std::time::{Duration, Instant};
    let (h, fake, mut rx) = setup();
    send(&h, &mut rx, open("s")).await;
    fake.set_screenshot_delay_ms(1000);
    let task = tokio::spawn(async move { h.handle(Envelope::new("capture", "node", None, Message::DesktopScreenshot(DesktopScreenshot { session: "s".into(), display: 0, max_dimension: None }))).await; });
    while !fake.calls().iter().any(|c| c.starts_with("screenshot:")) { tokio::time::sleep(Duration::from_millis(5)).await; }
    let start = Instant::now();
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(start.elapsed() < Duration::from_millis(300));
    task.await.unwrap();
}

#[test]
fn desktop_screenshot_limits() {
    use base64::Engine;
    let mut state = 1234567u32;
    let image = image::RgbaImage::from_fn(3440, 1440, |_,_| { state ^= state << 13; state ^= state >> 17; state ^= state << 5; image::Rgba([state as u8, (state >> 8) as u8, (state >> 16) as u8, 255]) });
    let (png, width, height) = encode_screenshot(&image, Some(1568)).unwrap();
    assert_eq!(width, 1568);
    assert!(png.starts_with(&[0xff, 0xd8, 0xff]));
    assert!(base64::engine::general_purpose::STANDARD.encode(&png).len() <= MAX_DESKTOP_SCREENSHOT_BASE64_BYTES);
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (width, height));
    for (width, height, max) in [(1, 1, None), (4000, 1, Some(1)), (100, 100, None)] {
        let flat = image::RgbaImage::new(width, height);
        let (bytes, actual_width, actual_height) = encode_screenshot(&flat, max).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (actual_width, actual_height));
        if max == Some(1) { assert_eq!((actual_width, actual_height), (1, 1)); }
    }
    assert!(encode_screenshot(&image::RgbaImage::new(0, 1), None).is_err());
    assert!(encode_screenshot(&image::RgbaImage::new(1, 1), Some(0)).is_err());
}
