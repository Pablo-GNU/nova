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

#[test]
fn screenshot_limits() {
    use base64::Engine;
    let mut state = 1234567u32;
    let image = image::RgbaImage::from_fn(1600, 1200, |_,_| { state ^= state << 13; state ^= state >> 17; state ^= state << 5; image::Rgba([state as u8, (state >> 8) as u8, (state >> 16) as u8, 255]) });
    let (png, width, height) = encode_screenshot(&image, Some(1000)).unwrap();
    assert!(width < 1000 && height < 1000, "wire cap must cause additional shrinking");
    assert!(base64::engine::general_purpose::STANDARD.encode(&png).len() <= MAX_DESKTOP_SCREENSHOT_BASE64_BYTES);
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (width, height));
}
