//! Public-API tests: CNSA mTLS WebSocket loopback, Unix socket, stdio (in-memory), gate, heartbeat.

use std::sync::Arc;
use std::time::Duration;

use nova_link::*;
use nova_pki::{client_config, server_config, Ca, PkiKey, Role as PkiRole};
use nova_proto::*;
use rustls::pki_types::CertificateDer;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::mpsc;

const NAME: &str = "server.example.com";

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

struct World {
    ca: Ca,
    srv_chain: Vec<CertificateDer<'static>>,
    srv_key: PkiKey,
}

fn world() -> World {
    let ca = Ca::generate(now()).unwrap();
    let srv_key = PkiKey::generate().unwrap();
    let srv = ca
        .issue_server(&[NAME.to_string()], &srv_key, now())
        .unwrap();
    World {
        ca,
        srv_chain: vec![CertificateDer::from(srv.der)],
        srv_key,
    }
}

impl World {
    fn client_tls(&self, id: &str, role: PkiRole) -> (Arc<rustls::ClientConfig>, String) {
        let key = PkiKey::generate().unwrap();
        let c = self
            .ca
            .issue_client(&key.csr_der().unwrap(), id, role, now())
            .unwrap();
        let cfg =
            client_config(self.ca.cert_der(), vec![CertificateDer::from(c.der)], &key).unwrap();
        (Arc::new(cfg), c.serial)
    }

    fn acceptor(&self, cfg: Config, rev: Revocation) -> Arc<Acceptor> {
        let tls = server_config(self.ca.cert_der(), self.srv_chain.clone(), &self.srv_key).unwrap();
        Arc::new(Acceptor::new(tls, self.ca.cert_der().to_vec(), cfg, rev))
    }
}

#[tokio::test]
async fn acceptor_uses_each_trusted_ca() {
    let w = world();
    let b = Ca::generate(now()).unwrap();
    let c = Ca::generate(now()).unwrap();
    let tls_roots = [w.ca.cert_der(), b.cert_der(), c.cert_der()];
    let tls = nova_pki::server_config_with(&tls_roots, w.srv_chain.clone(), &w.srv_key, None)
        .unwrap();
    let acceptor = Arc::new(Acceptor::with_trust(
        tls,
        vec![w.ca.cert_der().to_vec(), b.cert_der().to_vec()],
        Config::new("core"),
        valid(),
        Arc::new(now),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut rx = serve(listener, acceptor);
    for (ca, expected) in [(&w.ca, true), (&b, true), (&c, false)] {
        let key = PkiKey::generate().unwrap();
        let cert = ca.issue_client(&key.csr_der().unwrap(), "n", PkiRole::Node, now()).unwrap();
        let tls = client_config(w.ca.cert_der(), vec![cert.der.into()], &key).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            dialer(addr.clone(), Arc::new(tls)).connect(&hello("n", 0, None), Some(1)),
        ).await.unwrap();
        assert_eq!(result.is_ok(), expected);
        assert_eq!(rx.recv().await.unwrap().is_ok(), expected);
    }
}

fn valid() -> Revocation {
    Arc::new(|_| CertStatus::Valid)
}

fn hello(id: &str, minor: u64, app: Option<&str>) -> Hello {
    Hello {
        node_id: id.into(),
        client_version: "0.1.0".into(),
        protocol_version: 1,
        os: "linux".into(),
        child_nodes: vec![],
        protocol_minor: minor,
        app: app.map(Into::into),
        capabilities: None,
    }
}

/// A control hello declares an output (nova-control §5.3): capabilities are mandatory.
fn control_hello(id: &str) -> Hello {
    let mut h = hello(id, 0, Some("control"));
    h.capabilities = Some(Capabilities {
        audio_out: Some(AudioOut::default()),
        ..Capabilities::default()
    });
    h
}

type Served = Result<(Session, Negotiated), LinkError>;

/// Accept connections forever; each handshaken session (or the error) goes to the channel.
fn serve(l: TcpListener, acc: Arc<Acceptor>) -> mpsc::UnboundedReceiver<Served> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            let (acc, tx) = (acc.clone(), tx.clone());
            tokio::spawn(async move {
                let r = async {
                    let mut s = acc.accept(tcp).await?;
                    let n = s.serve_hello(&HelloPolicy::default()).await?;
                    Ok((s, n))
                }
                .await;
                let _ = tx.send(r);
            });
        }
    });
    rx
}

fn dialer(addr: String, tls: Arc<rustls::ClientConfig>) -> Dialer {
    let mut d = Dialer::new(addr, NAME, tls, Config::new("n"));
    d.backoff = Backoff::new(Duration::from_millis(20), Duration::from_millis(100));
    d
}

async fn listen(
    w: &World,
    cfg: Config,
    rev: Revocation,
) -> (String, mpsc::UnboundedReceiver<Served>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    (addr, serve(l, w.acceptor(cfg, rev)))
}

async fn setup(w: &World, id: &str, role: PkiRole, h: Hello) -> (Session, Session, Negotiated) {
    let (addr, mut rx) = listen(w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls(id, role);
    let (c, ack) = dialer(addr, tls).connect(&h, Some(1)).await.unwrap();
    let (s, n) = rx.recv().await.unwrap().unwrap();
    assert_eq!(ack.accepted_minor, n.accepted_minor);
    (c, s, n)
}

fn env(id: &str, m: Message) -> Envelope {
    Envelope::new(id, "n", None, m)
}

fn hb() -> Message {
    Message::Heartbeat(Heartbeat { timestamp_ms: 1 })
}

fn unknown(t: &str, payload: serde_json::Value) -> Message {
    Message::Unknown(UnknownMessage {
        type_name: t.into(),
        payload,
    })
}

async fn expect_error(s: &mut Session, code: ErrorCode, rf: &str) {
    match s.next().await.unwrap() {
        Event::Message(e) => match e.message {
            Message::Error(p) => {
                assert_eq!(p.code, code);
                assert_eq!(e.r#ref.as_deref(), Some(rf));
            }
            m => panic!("expected error, got {m:?}"),
        },
        _ => panic!("expected message"),
    }
}

#[tokio::test]
async fn ipv6_literal_dial() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let l = match TcpListener::bind("[::1]:0").await {
            Ok(l) => l,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
                ) =>
            {
                eprintln!("skipping IPv6 loopback: {e}");
                return;
            }
            Err(e) => panic!("IPv6 bind: {e}"),
        };
        let ca = Ca::generate(now()).unwrap();
        let srv_key = PkiKey::generate().unwrap();
        let srv = ca.issue_server(&["::1".into()], &srv_key, now()).unwrap();
        let w = World {
            ca,
            srv_chain: vec![srv.der.into()],
            srv_key,
        };
        let addr = l.local_addr().unwrap().to_string();
        let mut rx = serve(l, w.acceptor(Config::new("core"), valid()));
        let (tls, _) = w.client_tls("n", PkiRole::Node);
        let d = Dialer::new(addr, "::1", tls, Config::new("n"));
        let (_, ack) = d.connect(&hello("n", 0, None), Some(1)).await.unwrap();
        let (_, negotiated) = rx.recv().await.unwrap().unwrap();
        assert_eq!(ack.accepted_minor, negotiated.accepted_minor);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hello_equal_and_higher_minor() {
    let w = world();
    let (c, s, n) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    assert_eq!(n.accepted_minor, 0);
    assert_eq!(s.peer().unwrap().id, "n");
    assert!(c.peer().is_none());
    // a peer that speaks a higher minor is tolerated: accepted = min(both)
    let (_, _, n) = setup(&w, "n", PkiRole::Node, hello("n", PROTOCOL_MINOR + 1, None)).await;
    assert_eq!(n.accepted_minor, PROTOCOL_MINOR);
}

#[tokio::test]
async fn different_major_refused() {
    let w = world();
    let (addr, mut rx) = listen(&w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let mut h = hello("n", 0, None);
    h.protocol_version = 2;
    let r = dialer(addr, tls).connect(&h, Some(1)).await;
    assert!(
        matches!(
            r,
            Err(LinkError::Remote {
                code: ErrorCode::Unsupported,
                ..
            })
        ),
        "{:?}",
        r.err()
    );
    assert!(matches!(
        rx.recv().await.unwrap(),
        Err(LinkError::Version(2))
    ));
}

#[tokio::test]
async fn revoked_and_unknown_certs_rejected_before_any_message() {
    for st in [CertStatus::Revoked, CertStatus::Unknown] {
        let w = world();
        let (addr, mut rx) = listen(&w, Config::new("core"), Arc::new(move |_| st)).await;
        let (tls, _) = w.client_tls("n", PkiRole::Node);
        let r = dialer(addr, tls)
            .connect(&hello("n", 0, None), Some(1))
            .await;
        assert!(r.is_err());
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(LinkError::Rejected(_))
        ));
    }
}

#[tokio::test]
async fn revocation_check_sees_serial_id_and_role() {
    let w = world();
    let (tx, mut seen) = mpsc::unbounded_channel();
    let rev: Revocation = Arc::new(move |i| {
        tx.send((i.id.clone(), i.role, i.serial.clone())).unwrap();
        CertStatus::Valid
    });
    let (addr, _rx) = listen(&w, Config::new("core"), rev).await;
    let (tls, serial) = w.client_tls("n", PkiRole::Control);
    dialer(addr, tls)
        .connect(&control_hello("n"), Some(1))
        .await
        .unwrap();
    let (id, role, ser) = seen.recv().await.unwrap();
    assert_eq!((id.as_str(), role, ser), ("n", PkiRole::Control, serial));
}

#[tokio::test]
async fn role_comes_from_certificate_not_hello() {
    let w = world();
    // node certificate claiming to be a control in hello: refused, never becomes a control
    let (addr, mut rx) = listen(&w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let r = dialer(addr, tls)
        .connect(&hello("n", 0, Some("control")), Some(1))
        .await;
    assert!(matches!(
        r,
        Err(LinkError::Remote {
            code: ErrorCode::Unauthorized,
            ..
        })
    ));
    assert!(matches!(
        rx.recv().await.unwrap(),
        Err(LinkError::Handshake(_))
    ));
    // a hello for another node id is refused too
    let (addr, _rx) = listen(&w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let r = dialer(addr, tls)
        .connect(&hello("other", 0, None), Some(1))
        .await;
    assert!(matches!(
        r,
        Err(LinkError::Remote {
            code: ErrorCode::Unauthorized,
            ..
        })
    ));
    // matching hello: the role is the certificate's
    let (_, s, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    assert_eq!(s.peer().unwrap().role, nova_proto::Role::Control);
    let (_, s, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    assert_eq!(s.peer().unwrap().role, nova_proto::Role::Node);
}

#[tokio::test]
async fn node_desktop_role_direction() {
    let w = world();
    let (mut node, mut core, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    let call = nova_proto::Message::NodeDesktopCall(nova_proto::NodeDesktopCall { call_id: "c".into(), caller: "gentle-shell n".into(), op: "wait".into(), args: serde_json::json!({"ticket":"t"}) });
    let result = nova_proto::Message::NodeDesktopResult(nova_proto::NodeDesktopResult { call_id: "c".into(), ok: true, result: Some(serde_json::json!({})), error: None });
    node.send(&env("call", call.clone())).await.unwrap();
    assert!(matches!(core.next().await.unwrap(), Event::Message(e) if e.id == "call"));
    core.send(&env("result", result.clone())).await.unwrap();
    assert!(matches!(node.next().await.unwrap(), Event::Message(e) if e.id == "result"));
    node.send(&env("bad", result.clone())).await.unwrap();
    node.send(&env("hb", hb())).await.unwrap();
    assert!(matches!(core.next().await.unwrap(), Event::Message(e) if e.id == "hb"));
    expect_error(&mut node, ErrorCode::Unauthorized, "bad").await;
    assert!(matches!(core.send(&env("bad2", call.clone())).await, Err(LinkError::AclDenied(_))));
    let (mut control, mut core, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    control.send(&env("bad3", call)).await.unwrap();
    control.send(&env("hb", hb())).await.unwrap();
    assert!(matches!(core.next().await.unwrap(), Event::Message(e) if e.id == "hb"));
    expect_error(&mut control, ErrorCode::Unauthorized, "bad3").await;
    assert!(matches!(core.send(&env("bad4", result)).await, Err(LinkError::AclDenied(_))));
}

#[tokio::test]
async fn desktop_role_direction() {
    let w = world();
    let (mut node, mut core, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    let request = unknown("desktop.open", serde_json::json!({"session":"s","controller":"c","purple_border":true}));
    let result = unknown("desktop.result", serde_json::json!({"session":"s","ok":true}));
    node.send(&env("bad", request.clone())).await.unwrap();
    node.send(&env("good", result)).await.unwrap();
    assert!(matches!(core.next().await.unwrap(), Event::Message(e) if e.id == "good"));
    expect_error(&mut node, ErrorCode::Unauthorized, "bad").await;
    core.send(&env("request", request.clone())).await.unwrap();
    assert!(matches!(node.next().await.unwrap(), Event::Message(e) if e.id == "request"));
    let (mut control, mut core, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    assert!(matches!(core.send(&env("x", request)).await, Err(LinkError::AclDenied(_))));
    let changed = unknown("control.desktop.changed", serde_json::json!({"pending":[],"active":[]}));
    control.send(&env("push", changed.clone())).await.unwrap();
    control.send(&env("heartbeat", hb())).await.unwrap();
    assert!(matches!(core.next().await.unwrap(), Event::Message(e) if e.id == "heartbeat"));
    expect_error(&mut control, ErrorCode::Unauthorized, "push").await;
    core.send(&env("push2", changed)).await.unwrap();
    assert!(matches!(control.next().await.unwrap(), Event::Message(e) if e.id == "push2"));
}

#[tokio::test]
async fn voice_controls_and_bidirectional_audio() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    for (i, (kind, payload)) in [
        ("control.listen.start", serde_json::json!({"format":"pcm16","rate":16000,"channels":1})),
        ("control.listen.cancel", serde_json::json!({"stream_id":1})),
        ("control.speak.cancel", serde_json::json!({"stream_id":1})),
        ("control.speak.done", serde_json::json!({"stream_id":1})),
        ("control.voice.set", serde_json::json!({"speak":true})),
    ].into_iter().enumerate() {
        c.send(&env(&format!("request{i}"), unknown(kind, payload))).await.unwrap();
        assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.message.type_name() == kind));
    }
    for (i, (kind, payload)) in [
        ("control.listen.accept", serde_json::json!({"stream_id":1,"codec":"pcm16","sample_rate":16000,"frame_ms":20,"max_secs":30})),
        ("control.listen.reject", serde_json::json!({"reason":"busy"})),
        ("control.listen.end", serde_json::json!({"stream_id":1,"reason":"limit"})),
        ("control.transcript", serde_json::json!({"stream_id":1,"text":"hi","final":true})),
        ("control.speak.start", serde_json::json!({"turn_id":1,"stream_id":2,"codec":"pcm16","sample_rate":16000,"text":"hi"})),
        ("control.speak.end", serde_json::json!({"stream_id":2})),
    ].into_iter().enumerate() {
        let id = format!("push{i}");
        c.send(&env(&id, unknown(kind, payload.clone()))).await.unwrap();
        c.send(&env("heartbeat", hb())).await.unwrap();
        assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "heartbeat"));
        expect_error(&mut c, ErrorCode::Unauthorized, &id).await;
        s.send(&env(&id, unknown(kind, payload))).await.unwrap();
        assert!(matches!(c.next().await.unwrap(), Event::Message(e) if e.message.type_name() == kind));
    }
    let f = Frame { kind: FrameKind::Audio, last: true, stream_id: 1, seq: 0, payload: vec![0; 640] };
    c.send_frame(&f).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Frame(received) if received == f));
    s.send_frame(&f).await.unwrap();
    assert!(matches!(c.next().await.unwrap(), Event::Frame(received) if received == f));
}

#[tokio::test]
async fn acl_node_cannot_send_control_kinds_or_frames() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    c.send(&env("a", unknown("control.wake", serde_json::json!({}))))
        .await
        .unwrap();
    let f = Frame {
        kind: FrameKind::Audio,
        last: false,
        stream_id: 1,
        seq: 0,
        payload: vec![1],
    };
    c.send_frame(&f).await.unwrap();
    c.send(&env("b", hb())).await.unwrap();
    // neither the control kind nor the frame reaches the handler; the heartbeat does
    match s.next().await.unwrap() {
        Event::Message(e) => assert_eq!(e.id, "b"),
        _ => panic!("handler saw a denied item"),
    }
    expect_error(&mut c, ErrorCode::Unauthorized, "a").await;
    match c.next().await.unwrap() {
        Event::Message(e) => {
            assert!(matches!(e.message, Message::Error(p) if p.code == ErrorCode::Unauthorized))
        }
        _ => panic!(),
    }
}

#[tokio::test]
async fn acl_exec_cannot_target_a_control_and_nodes_cannot_send_requests() {
    let w = world();
    let req = Message::FsList(FsList { path: "/".into() });
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    assert!(matches!(
        s.send(&env("x", req.clone())).await,
        Err(LinkError::AclDenied(_))
    ));
    // a control sending an exec kind is refused at the gateway
    c.send(&env("y", Message::ExecCancel(ExecCancel {})))
        .await
        .unwrap();
    c.send(&env("z", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "z"));
    expect_error(&mut c, ErrorCode::Unauthorized, "y").await;
    // core may send an exec/fs request to a node
    let (_, mut s, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    s.send(&env("x", req)).await.unwrap();
}

#[tokio::test]
async fn refusal_gate_answers_unsupported_and_skips_handler() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    let mut bad = env("crit", hb());
    bad.crit = Some(vec!["not_understood".into()]);
    c.send(&bad).await.unwrap();
    c.send(&env("unk", unknown("future.kind", serde_json::json!({}))))
        .await
        .unwrap();
    c.send(&env("ok", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    expect_error(&mut c, ErrorCode::Unsupported, "crit").await;
    expect_error(&mut c, ErrorCode::Unsupported, "unk").await;
}

#[tokio::test]
async fn oversize_frame_envelope_and_deep_nesting_are_rejected() {
    let w = world();
    let mut cfg = Config::new("core");
    cfg.limits = Limits {
        max_envelope_bytes: 2048,
        max_frame_bytes: 64,
    };
    let (addr, mut rx) = listen(&w, cfg, valid()).await;
    let (tls, _) = w.client_tls("n", PkiRole::Control);
    let (mut c, _) = dialer(addr, tls)
        .connect(&control_hello("n"), Some(1))
        .await
        .unwrap();
    let (mut s, _) = rx.recv().await.unwrap().unwrap();
    // a frame above max_frame_bytes is dropped with error invalid; the connection survives
    let big = Frame {
        kind: FrameKind::Audio,
        last: false,
        stream_id: 1,
        seq: 0,
        payload: vec![0; 100],
    };
    c.send_frame(&big).await.unwrap();
    let ok = Frame {
        kind: FrameKind::Audio,
        last: true,
        stream_id: 1,
        seq: 1,
        payload: vec![9; 8],
    };
    c.send_frame(&ok).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Frame(f) if f == ok));
    // nesting above 64 levels is invalid and dropped
    let deep = format!("{}1{}", "[".repeat(70), "]".repeat(70));
    let deep = serde_json::from_str::<serde_json::Value>(&deep);
    // serde_json's own limit is 128, so 70 parses; the link must still refuse it
    c.send(&env("deep", unknown("control.wake", deep.unwrap())))
        .await
        .unwrap();
    c.send(&env("ok", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    // an envelope above max_envelope_bytes: error invalid, then the connection closes
    let pad = serde_json::json!({"pad": "x".repeat(4096)});
    c.send(&env("big", unknown("control.wake", pad)))
        .await
        .unwrap();
    assert!(matches!(s.next().await, Err(LinkError::Oversize)));
    drop(s);
    let mut codes = vec![];
    while let Ok(ev) = c.next().await {
        if let Event::Message(Envelope {
            message: Message::Error(p),
            ..
        }) = ev
        {
            codes.push(p.code);
        }
    }
    // the dropped frame, the deep message and the oversize envelope were all answered `invalid`
    assert_eq!(codes, vec![ErrorCode::Invalid; 3]);
}

#[tokio::test]
async fn stdio_and_unix_carry_identical_envelopes() {
    let e = Envelope::new(
        "01J0000000000000000000000A",
        "win-desktop/wsl",
        Some("r1".into()),
        Message::ExecRequest(ExecRequest {
            command: ExecCommand::Shell {
                line: "echo hi".into(),
            },
            cwd: None,
            env: Default::default(),
            stdin: false,
            timeout_secs: Some(5),
            max_output_bytes: None,
        }),
    );
    let peer = Peer {
        id: "linux-1".into(),
        role: nova_proto::Role::Node,
        serial: None,
    };
    // stdio-like: in-memory duplex
    let (a, b) = tokio::io::duplex(65536);
    let srv_a = Session::from_io(a, Config::new("core"), Some(peer.clone()));
    let cli_a = Session::from_io(b, Config::new("linux-1"), None);
    let mut pairs = vec![(srv_a, cli_a)];
    // Unix socket, identity from the policy over SO_PEERCRED
    #[cfg(unix)]
    {
        let (ua, ub) = UnixStream::pair().unwrap();
        let uid = ua.peer_cred().unwrap().uid();
        let srv_u = accept_unix(ub, Config::new("core"), |c| {
            assert_eq!(c.uid, uid);
            Some(peer.clone())
        })
        .unwrap();
        pairs.push((srv_u, Session::from_io(ua, Config::new("linux-1"), None)));
    }
    for (mut srv, mut cli) in pairs {
        let h = hello("linux-1", 0, None);
        let pol0 = HelloPolicy::default();
        let (r, c) = tokio::join!(srv.serve_hello(&pol0), cli.client_hello(&h));
        r.unwrap();
        c.unwrap();
        srv.send(&e).await.unwrap();
        match cli.next().await.unwrap() {
            Event::Message(got) => assert_eq!(got, e),
            _ => panic!(),
        }
        // frames are WebSocket-only
        let f = Frame {
            kind: FrameKind::Blob,
            last: true,
            stream_id: 1,
            seq: 0,
            payload: vec![],
        };
        assert!(matches!(
            srv.send_frame(&f).await,
            Err(LinkError::BinaryUnsupported)
        ));
    }
    // a policy that refuses the credentials rejects before any message
    #[cfg(unix)]
    {
        let (_x, y) = UnixStream::pair().unwrap();
        assert!(matches!(
            accept_unix(y, Config::new("core"), |_| None),
            Err(LinkError::Rejected(_))
        ));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn unix_identity_comes_from_policy_not_hello() {
    let (ua, ub) = UnixStream::pair().unwrap();
    let peer = Peer {
        id: "linux-1".into(),
        role: nova_proto::Role::Node,
        serial: None,
    };
    let mut srv = accept_unix(ub, Config::new("core"), |_| Some(peer)).unwrap();
    let mut cli = Session::from_io(ua, Config::new("linux-1"), None);
    let h = hello("linux-1", 0, Some("control"));
    let pol0 = HelloPolicy::default();
    let (r, c) = tokio::join!(srv.serve_hello(&pol0), cli.client_hello(&h));
    assert!(matches!(r, Err(LinkError::Handshake(_))));
    assert!(matches!(
        c,
        Err(LinkError::Remote {
            code: ErrorCode::Unauthorized,
            ..
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn heartbeat_misses_mark_offline_and_traffic_resets() {
    let (a, b) = tokio::io::duplex(65536);
    let peer = Peer {
        id: "n".into(),
        role: nova_proto::Role::Node,
        serial: None,
    };
    let mut srv = Session::from_io(a, Config::new("core"), Some(peer));
    let mut cli = Session::from_io(b, Config::new("n"), None);
    let pol = HelloPolicy {
        heartbeat_interval_secs: Some(10),
        ..HelloPolicy::default()
    };
    let h = hello("n", 0, None);
    let (r, c) = tokio::join!(srv.serve_hello(&pol), cli.client_hello(&h));
    r.unwrap();
    assert_eq!(c.unwrap().heartbeat_interval_secs, 10);
    assert_eq!(srv.heartbeat_interval(), Some(Duration::from_secs(10)));
    // a heartbeat inside the window is delivered and restarts the count
    tokio::time::sleep(Duration::from_secs(9)).await;
    cli.send_heartbeat(5).await.unwrap();
    assert!(matches!(srv.next().await.unwrap(), Event::Message(_)));
    assert!(matches!(srv.next().await.unwrap(), Event::Missed(1)));
    assert!(matches!(srv.next().await.unwrap(), Event::Missed(2)));
    assert!(matches!(srv.next().await.unwrap(), Event::Offline));
    assert_eq!(OFFLINE_MISSED_HEARTBEATS, 3);
    cli.send_heartbeat(6).await.unwrap();
    assert!(matches!(srv.next().await.unwrap(), Event::Message(_)));
    assert!(matches!(srv.next().await.unwrap(), Event::Missed(1)));
}

#[tokio::test]
async fn reconnect_after_server_restart() {
    let w = world();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l); // nothing listens yet: the first attempts are refused
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let d = dialer(addr.to_string(), tls);
    let h = hello("n", 0, None);
    let client = tokio::spawn(async move { d.connect(&h, None).await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(150)).await;
    let l = TcpListener::bind(addr).await.unwrap();
    let mut rx = serve(l, w.acceptor(Config::new("core"), valid()));
    client.await.unwrap().unwrap();
    assert!(rx.recv().await.unwrap().is_ok());
}

#[test]
fn backoff_grows_and_is_capped() {
    let b = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
    assert!(b.delay(0) <= Duration::from_secs(1));
    assert!(b.delay(3) <= Duration::from_secs(8) && b.delay(3) >= Duration::from_secs(4));
    assert!(b.delay(30) <= Duration::from_secs(60) && b.delay(30) >= Duration::from_secs(30));
}

// ---- verifier regression tests (adapted: `control_hello` for control fixtures) ----

#[tokio::test]
async fn acl_first() {
    // S6
    let (mut c, mut s, _) = setup(&world(), "n", PkiRole::Node, hello("n", 1, None)).await;
    c.send(&env(
        "bad",
        unknown("fs.read", serde_json::json!({"path":42})),
    ))
    .await
    .unwrap();
    c.send_heartbeat(1).await.unwrap();
    s.next().await.unwrap();
    expect_error(&mut c, ErrorCode::Unauthorized, "bad").await;
}

#[tokio::test]
async fn cap() {
    // S6
    let w = world();
    let mut cfg = Config::new("core");
    cfg.limits.max_envelope_bytes = 512;
    let (a, mut rx) = listen(&w, cfg, valid()).await;
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let (mut c, _) = dialer(a, t)
        .connect(&hello("n", 9, None), Some(1))
        .await
        .unwrap();
    let (mut s, _) = rx.recv().await.unwrap().unwrap();
    let len = encode_frame(&env("", hb())).unwrap().len();
    for n in [512, 513, 514, len + 1] {
        c.send(&env(&"x".repeat(n - len), hb())).await.unwrap();
    }
    for n in [512, len + 1] {
        assert!(matches!(s.next().await.unwrap(),
            Event::Message(e) if e.id.len() == n - len));
    }
}

#[tokio::test]
async fn no_output() {
    // S6
    let w = world();
    let (a, _rx) = listen(&w, Config::new("core"), valid()).await;
    let (t, _) = w.client_tls("n", PkiRole::Control);
    assert!(matches!(
        dialer(a, t)
            .connect(&hello("n", 0, Some("control")), Some(1))
            .await,
        Err(LinkError::Remote {
            code: ErrorCode::Invalid,
            ..
        })
    ));
}

#[tokio::test]
async fn revoked_once() {
    // S3, S7
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let count = Arc::new(AtomicUsize::new(0));
    let x = count.clone();
    let w = world();
    let (a, _rx) = listen(
        &w,
        Config::new("core"),
        Arc::new(move |_| {
            x.fetch_add(1, SeqCst);
            CertStatus::Revoked
        }),
    )
    .await;
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let e = dialer(a, t)
        .connect(&hello("n", 0, None), Some(3))
        .await
        .err();
    assert_eq!(count.load(SeqCst), 1, "{e:?}");
}

#[tokio::test]
async fn origin() {
    // S3, S6
    let (mut c, mut s, _) = setup(&world(), "n", PkiRole::Node, hello("n", 0, None)).await;
    c.send(&Envelope::new("x", "other", None, hb()))
        .await
        .unwrap();
    c.send(&env("ok", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    // the forged origin was answered `unauthorized` (ref = its id), not silently dropped
    expect_error(&mut c, ErrorCode::Unauthorized, "x").await;
}

#[tokio::test]
async fn control_receives_request() {
    // S6
    let (mut c, mut s, _) = setup(&world(), "n", PkiRole::Control, control_hello("n")).await;
    let forged = env("x", unknown("fs.list", serde_json::json!({"path":"/"})));
    let r = s.send(&forged).await;
    assert!(matches!(r, Err(LinkError::AclDenied(_))), "{r:?}");
    // nothing was written: the next thing the control sees is the heartbeat
    s.send_heartbeat(1).await.unwrap();
    assert!(matches!(c.next().await.unwrap(),
        Event::Message(e) if matches!(e.message, Message::Heartbeat(_))));
}

#[tokio::test(start_paused = true)]
async fn partial() {
    // S7
    use tokio::io::AsyncWriteExt;
    let (a, mut b) = tokio::io::duplex(8192);
    let mut s = Session::from_io(
        a,
        Config::new("n"),
        Some(Peer {
            id: "n".into(),
            role: nova_proto::Role::Node,
            serial: None,
        }),
    );
    b.write_all(
        encode_line(&env("h", Message::Hello(hello("n", 7, None))))
            .unwrap()
            .as_bytes(),
    )
    .await
    .unwrap();
    s.serve_hello(&HelloPolicy::default()).await.unwrap();
    let line = encode_line(&env("x", hb())).unwrap();
    let (l, r) = line.as_bytes().split_at(10);
    b.write_all(l).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Missed(1)));
    b.write_all(r).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(_)));
    assert!(matches!(s.next().await.unwrap(), Event::Missed(1)));
    assert!(matches!(s.next().await.unwrap(), Event::Missed(2)));
    assert!(matches!(s.next().await.unwrap(), Event::Offline));
}

// ---- raw-peer helpers (a hand-driven other end over an in-memory duplex) ----

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

fn node_peer(id: &str) -> Peer {
    Peer {
        id: id.into(),
        role: nova_proto::Role::Node,
        serial: None,
    }
}

async fn put(raw: &mut DuplexStream, e: &Envelope) {
    raw.write_all(encode_line(e).unwrap().as_bytes())
        .await
        .unwrap();
}

/// Accepting session with `peer` over a duplex of `cap` bytes, handshaken by a raw peer that
/// sent a hello for `hello_node` (the ack is drained). Returns the session and the raw end.
async fn raw_server(cap: usize, cfg: Config, peer: Peer) -> (Session, DuplexStream) {
    let (a, b) = tokio::io::duplex(cap);
    let mut s = Session::from_io(a, cfg, Some(peer.clone()));
    let mut raw = BufReader::new(b);
    put(
        raw.get_mut(),
        &Envelope::new(
            "h",
            peer.id.as_str(),
            None,
            Message::Hello(hello(&peer.id, 0, None)),
        ),
    )
    .await;
    let mut line = String::new();
    let pol = HelloPolicy::default();
    let (r, l) = tokio::join!(s.serve_hello(&pol), raw.read_line(&mut line));
    r.unwrap();
    l.unwrap();
    assert!(line.contains("hello_ack"), "{line}");
    (s, raw.into_inner())
}

fn ack(secs: u64) -> Envelope {
    Envelope::new(
        "a",
        "core",
        Some("h".into()),
        Message::HelloAck(HelloAck {
            accepted_version: 1,
            heartbeat_interval_secs: secs,
            server_time_ms: 0,
            accepted_minor: 0,
            features: vec![],
            limits: None,
        }),
    )
}

/// Dialing session handshaken against a raw "core" that answers `hello_ack` with `secs`.
async fn raw_dial(h: Hello, secs: u64) -> (Result<HelloAck, LinkError>, Session, DuplexStream) {
    let (a, b) = tokio::io::duplex(65536);
    let mut cli = Session::from_io(b, Config::new("n"), None);
    let mut raw = BufReader::new(a);
    let server = async {
        let mut line = String::new();
        raw.read_line(&mut line).await.unwrap();
        put(raw.get_mut(), &ack(secs)).await;
    };
    let (r, ()) = tokio::join!(cli.client_hello(&h), server);
    (r, cli, raw.into_inner())
}

/// Read `n` lines from the raw end and return `(code, ref)` of each error.
async fn errors(raw: &mut DuplexStream, n: usize) -> Vec<(ErrorCode, Option<String>)> {
    let mut r = BufReader::new(raw);
    let mut out = vec![];
    for _ in 0..n {
        let mut l = String::new();
        r.read_line(&mut l).await.unwrap();
        match decode_line(&l).unwrap().message {
            Message::Error(p) => out.push((p.code, p.r#ref)),
            m => panic!("expected error, got {m:?}"),
        }
    }
    out
}

fn line_env(id: &str, node: &str, m: Message) -> Envelope {
    Envelope::new(id, node, None, m)
}

// ---- item 1: wire-type classification, both directions ----

#[tokio::test]
async fn unknown_with_a_known_type_name_is_classified_by_the_wire_type() {
    let w = world();
    let (_, mut to_control, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    for t in [
        "fs.list",
        "exec.request",
        "inventory.report",
        "exec.result",
        "fs.write",
    ] {
        let r = to_control
            .send(&env("x", unknown(t, serde_json::json!({}))))
            .await;
        assert!(matches!(r, Err(LinkError::AclDenied(_))), "{t}: {r:?}");
    }
    let (_, mut to_node, _) = setup(&w, "n", PkiRole::Node, hello("n", 0, None)).await;
    for t in ["control.wake", "notify.done", "confirm.ask", "avatar.set"] {
        let r = to_node
            .send(&env("x", unknown(t, serde_json::json!({}))))
            .await;
        assert!(matches!(r, Err(LinkError::AclDenied(_))), "{t}: {r:?}");
    }
}

#[tokio::test]
async fn dialing_side_enforces_its_own_inbound_role_table() {
    // node client: control kinds and node reports are refused, a request is delivered
    let (r, mut node, mut raw) = raw_dial(hello("n", 0, None), 15).await;
    r.unwrap();
    for (id, t) in [
        ("c", "control.wake"),
        ("r", "exec.result"),
        ("i", "inventory.report"),
    ] {
        put(
            &mut raw,
            &line_env(id, "n", unknown(t, serde_json::json!({}))),
        )
        .await;
    }
    put(
        &mut raw,
        &line_env("q", "n", Message::FsList(FsList { path: "/".into() })),
    )
    .await;
    assert!(matches!(node.next().await.unwrap(), Event::Message(e) if e.id == "q"));
    let got = errors(&mut raw, 3).await;
    assert_eq!(
        got,
        ["c", "r", "i"]
            .map(|i| (ErrorCode::Unauthorized, Some(i.to_string())))
            .to_vec()
    );
    // control client: exec/fs requests are refused (even as Unknown with a known name)
    let (r, mut ctl, mut raw) = raw_dial(control_hello("n"), 15).await;
    r.unwrap();
    put(
        &mut raw,
        &line_env("a", "n", unknown("fs.list", serde_json::json!({"path": 1}))),
    )
    .await;
    put(
        &mut raw,
        &line_env("b", "n", Message::ExecCancel(ExecCancel {})),
    )
    .await;
    put(&mut raw, &line_env("ok", "n", hb())).await;
    assert!(matches!(ctl.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    assert_eq!(
        errors(&mut raw, 2).await,
        ["a", "b"]
            .map(|i| (ErrorCode::Unauthorized, Some(i.to_string())))
            .to_vec()
    );
}

// ---- item 2: authorize the wire type before decoding the payload ----

#[tokio::test]
async fn unauthorized_kind_with_a_malformed_payload_is_unauthorized_not_invalid() {
    let (mut s, mut raw) = raw_server(65536, Config::new("core"), node_peer("n")).await;
    for (id, t) in [
        ("a", "control.wake"),
        ("b", "exec.request"),
        ("c", "avatar.set"),
    ] {
        let line = format!(
            "{{\"v\":1,\"id\":\"{id}\",\"node\":\"n\",\"type\":\"{t}\",\"ref\":null,\"payload\":[1,\"x\"]}}\n"
        );
        raw.write_all(line.as_bytes()).await.unwrap();
    }
    // a malformed payload of an AUTHORIZED kind is still `invalid`
    raw.write_all(b"{\"v\":1,\"id\":\"d\",\"node\":\"n\",\"type\":\"heartbeat\",\"payload\":{\"timestamp_ms\":\"x\"}}\n")
        .await
        .unwrap();
    put(&mut raw, &line_env("ok", "n", hb())).await;
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    assert_eq!(
        errors(&mut raw, 4).await,
        vec![
            (ErrorCode::Unauthorized, Some("a".into())),
            (ErrorCode::Unauthorized, Some("b".into())),
            (ErrorCode::Unauthorized, Some("c".into())),
            (ErrorCode::Invalid, Some("d".into())),
        ]
    );
}

// ---- item 3: origin bound to the authenticated identity ----

#[tokio::test]
async fn origin_is_the_authenticated_id_or_its_child_path() {
    let (mut s, mut raw) = raw_server(65536, Config::new("core"), node_peer("win-desktop")).await;
    for (id, node) in [
        ("other", "linux-1"),
        ("prefix", "pontix"),
        ("empty", "win-desktop/"),
        ("deep-empty", "win-desktop//wsl"),
        ("parent", "win-desktop/../x"),
        ("empty-origin", ""),
    ] {
        put(&mut raw, &line_env(id, node, hb())).await;
    }
    put(&mut raw, &line_env("self", "win-desktop", hb())).await;
    put(&mut raw, &line_env("child", "win-desktop/wsl", hb())).await;
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "self"));
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "child"));
    let got = errors(&mut raw, 6).await;
    assert!(
        got.iter().all(|(c, _)| *c == ErrorCode::Unauthorized),
        "{got:?}"
    );
}

#[tokio::test]
async fn raw_secret_requests_refused_for_old_minor_and_child_origin() {
    for (minor, node, expected) in [(12, "n", ErrorCode::Unsupported), (13, "n/child", ErrorCode::Unauthorized)] {
        let (a, b) = tokio::io::duplex(65536);
        let mut server = Session::from_io(a, Config::new("core"), Some(Peer { id:"n".into(), role:Role::Control, serial:None }));
        let mut raw = BufReader::new(b);
        let mut h = control_hello("n"); h.protocol_minor = minor;
        put(raw.get_mut(), &line_env("hello", "n", Message::Hello(h))).await;
        let mut ack = String::new();
        let policy = HelloPolicy::default();
        let (result, _) = tokio::join!(server.serve_hello(&policy), raw.read_line(&mut ack));
        result.unwrap();
        put(raw.get_mut(), &line_env("secret", node, Message::ControlSecretList(ControlSecretList {}))).await;
        put(raw.get_mut(), &line_env("ok", "n", hb())).await;
        assert!(matches!(server.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
        let mut error = String::new(); raw.read_line(&mut error).await.unwrap();
        assert!(matches!(decode_line(&error).unwrap().message, Message::Error(e) if e.code == expected));
    }
}

#[tokio::test]
async fn secret_messages_require_minor_and_control_direction() {
    let w = world();
    let request = || Message::ControlSecretList(ControlSecretList {});
    let result = || Message::ControlSecretChanged(ControlSecretChanged { secrets: vec![] });
    let mut old = control_hello("n");
    old.protocol_minor = 12;
    let (mut client, mut server, _) = setup(&w, "n", PkiRole::Control, old).await;
    assert!(matches!(client.send(&env("old", request())).await, Err(LinkError::AclDenied(_))));
    assert!(matches!(server.send(&env("old-push", result())).await, Err(LinkError::AclDenied(_))));
    let mut current = control_hello("n");
    current.protocol_minor = 13;
    let (mut client, mut server, _) = setup(&w, "n", PkiRole::Control, current).await;
    client.send(&env("request", request())).await.unwrap();
    assert!(matches!(server.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::ControlSecretList(_))));
    server.send(&env("push", result())).await.unwrap();
    assert!(matches!(client.next().await.unwrap(), Event::Message(e) if matches!(e.message, Message::ControlSecretChanged(_))));
    assert!(matches!(client.send(&env("wrong", result())).await, Err(LinkError::AclDenied(_))));
    assert!(matches!(server.send(&env("wrong", request())).await, Err(LinkError::AclDenied(_))));
    let (mut node, mut server, _) = setup(&w, "n", PkiRole::Node, hello("n", 13, None)).await;
    assert!(matches!(node.send(&env("node", request())).await, Err(LinkError::AclDenied(_))));
    assert!(matches!(server.send(&env("node", result())).await, Err(LinkError::AclDenied(_))));
}

#[tokio::test]
async fn renewal_is_bound_to_the_authenticated_peer() {
    let (mut s, mut raw) = raw_server(65536, Config::new("core"), node_peer("win-desktop")).await;
    let request = || Message::CertRenew(CertRenew { csr: "aa".into(), nonce: "n".into() });
    put(&mut raw, &line_env("self", "win-desktop", request())).await;
    put(&mut raw, &line_env("child", "win-desktop/wsl", request())).await;
    put(&mut raw, &line_env("after", "win-desktop", hb())).await;
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "self"));
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "after"));
    assert_eq!(errors(&mut raw, 1).await, vec![(ErrorCode::Unauthorized, Some("child".into()))]);

    let w = world();
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    c.send(&env("control", request())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "control"));
    c.send(&env("result", Message::CertRenewResult(CertRenewResult {
        bundle: Some("bundle".into()), reason: None,
    }))).await.unwrap();
    c.send(&env("after-result", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "after-result"));
    expect_error(&mut c, ErrorCode::Unauthorized, "result").await;
}

#[tokio::test]
async fn trust_messages_require_minor_direct_peer_and_direction() {
    let w = world();
    let update = || Message::TrustUpdate(TrustUpdate { next_ca: "aa".into(), signature: "bb".into() });
    let result = || Message::TrustUpdateResult(TrustUpdateResult {
        fingerprint: "ab".repeat(48), ok: true, reason: None,
    });
    for role in [PkiRole::Node, PkiRole::Control] {
        for minor in [16, 17] {
            let mut h = if role == PkiRole::Control { control_hello("n") } else { hello("n", minor, None) };
            h.protocol_minor = minor;
            let (mut client, mut server, _) = setup(&w, "n", role, h).await;
            if minor == 16 {
                assert!(matches!(server.send(&env("old", update())).await, Err(LinkError::AclDenied(_))));
                assert!(matches!(client.send(&env("old", result())).await, Err(LinkError::AclDenied(_))));
                continue;
            }
            server.send(&env("offer", update())).await.unwrap();
            assert!(matches!(client.next().await.unwrap(), Event::Message(e) if e.id == "offer"));
            client.send(&env("result", result())).await.unwrap();
            assert!(matches!(server.next().await.unwrap(), Event::Message(e) if e.id == "result"));
            assert!(matches!(client.send(&env("wrong", update())).await, Err(LinkError::AclDenied(_))));
            assert!(matches!(server.send(&env("wrong", result())).await, Err(LinkError::AclDenied(_))));
            assert!(matches!(server.send(&Envelope::new("child", "n/wsl", None, update())).await, Err(LinkError::AclDenied(_))));
            assert!(matches!(client.send(&Envelope::new("child", "n/wsl", None, result())).await, Err(LinkError::AclDenied(_))));
        }
    }
}

#[tokio::test]
async fn trust_result_raw_peer_cannot_use_old_minor_or_child_origin() {
    for minor in [16, 17] {
        let (a, b) = tokio::io::duplex(65536);
        let mut server = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
        let mut raw = BufReader::new(b);
        put(raw.get_mut(), &line_env("hello", "n", Message::Hello(hello("n", minor, None)))).await;
        let mut ack = String::new();
        let policy = HelloPolicy::default();
        let (result, _) = tokio::join!(server.serve_hello(&policy), raw.read_line(&mut ack));
        result.unwrap();
        let mut raw = raw.into_inner();
        let result = Message::TrustUpdateResult(TrustUpdateResult {
            fingerprint: "ab".repeat(48), ok: true, reason: None,
        });
        let origin = if minor == 16 { "n" } else { "n/wsl" };
        put(&mut raw, &line_env("bad", origin, result)).await;
        put(&mut raw, &line_env("after", "n", hb())).await;
        assert!(matches!(server.next().await.unwrap(), Event::Message(e) if e.id == "after"));
        let code = if minor == 16 { ErrorCode::Unsupported } else { ErrorCode::Unauthorized };
        assert_eq!(errors(&mut raw, 1).await, vec![(code, Some("bad".into()))]);
    }
}

#[tokio::test]
async fn a_control_has_no_child_paths() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "n", PkiRole::Control, control_hello("n")).await;
    c.send(&Envelope::new("kid", "n/wsl", None, hb()))
        .await
        .unwrap();
    c.send(&env("ok", hb())).await.unwrap();
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "ok"));
    expect_error(&mut c, ErrorCode::Unauthorized, "kid").await;
}

#[tokio::test]
async fn hello_origin_must_be_the_authenticated_id() {
    // a foreign origin is dropped (answered unauthorized); the real hello that follows works
    let (a, mut raw) = tokio::io::duplex(65536);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    put(
        &mut raw,
        &line_env("h1", "other", Message::Hello(hello("n", 0, None))),
    )
    .await;
    put(
        &mut raw,
        &line_env("h2", "n", Message::Hello(hello("n", 0, None))),
    )
    .await;
    s.serve_hello(&HelloPolicy::default()).await.unwrap();
    let mut r = BufReader::new(&mut raw);
    let mut l = String::new();
    r.read_line(&mut l).await.unwrap();
    assert!(
        matches!(decode_line(&l).unwrap().message, Message::Error(p) if p.code == ErrorCode::Unauthorized)
    );
    // a child origin is not allowed for hello either: unauthorized, handshake fails
    let (a, mut raw) = tokio::io::duplex(65536);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    put(
        &mut raw,
        &line_env("h3", "n/wsl", Message::Hello(hello("n", 0, None))),
    )
    .await;
    assert!(matches!(
        s.serve_hello(&HelloPolicy::default()).await,
        Err(LinkError::Handshake(_))
    ));
    assert_eq!(
        errors(&mut raw, 1).await,
        vec![(ErrorCode::Unauthorized, Some("h3".into()))]
    );
}

// ---- item 4: certificate refusals are final and distinguishable ----

#[tokio::test]
async fn certificate_refusals_are_final_for_the_dialer() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let far = now() + 366 * 24 * 3600;
    // `Unknown` is not final: see `unknown_certificate_is_not_enrolled_and_retried`
    for (st, expired) in [(CertStatus::Revoked, false), (CertStatus::Valid, true)] {
        let count = Arc::new(AtomicUsize::new(0));
        let x = count.clone();
        let w = world();
        let tls = server_config(w.ca.cert_der(), w.srv_chain.clone(), &w.srv_key).unwrap();
        let mut acc = Acceptor::new(
            tls,
            w.ca.cert_der().to_vec(),
            Config::new("core"),
            Arc::new(move |_| {
                x.fetch_add(1, SeqCst);
                st
            }),
        );
        if expired {
            acc = acc.with_clock(Arc::new(move || far));
        }
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let mut rx = serve(l, Arc::new(acc));
        let (t, _) = w.client_tls("n", PkiRole::Node);
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            dialer(addr, t).connect(&hello("n", 0, None), None),
        )
        .await
        .expect("a refusal must end the retry loop");
        assert!(
            matches!(r, Err(LinkError::Refused(_))),
            "{st:?}/{expired}: {:?}",
            r.err()
        );
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(LinkError::Rejected(_))
        ));
        assert_eq!(
            count.load(SeqCst),
            usize::from(!expired),
            "{st:?}/{expired}"
        );
    }
}

// ---- item 5: exact envelope cap on the line transport ----

#[tokio::test]
async fn line_cap_is_exact_with_lf_and_crlf() {
    let len = encode_frame(&env("", hb())).unwrap().len();
    let max = len + 400;
    for term in ["\n", "\r\n"] {
        for (extra, ok) in [(0usize, true), (1, false), (2, false)] {
            let (a, mut raw) = tokio::io::duplex(65536);
            let mut cfg = Config::new("core");
            cfg.limits.max_envelope_bytes = max;
            let mut s = Session::from_io(a, cfg, Some(node_peer("n")));
            raw.write_all(
                encode_line(&env("h", Message::Hello(hello("n", 0, None))))
                    .unwrap()
                    .as_bytes(),
            )
            .await
            .unwrap();
            s.serve_hello(&HelloPolicy::default()).await.unwrap();
            let body = encode_frame(&env(&"x".repeat(400 + extra), hb())).unwrap();
            assert_eq!(body.len(), max + extra);
            raw.write_all(format!("{body}{term}").as_bytes())
                .await
                .unwrap();
            let r = s.next().await;
            if ok {
                assert!(
                    matches!(r, Ok(Event::Message(_))),
                    "{term:?}+{extra}: {r:?}"
                );
            } else {
                assert!(
                    matches!(r, Err(LinkError::Oversize)),
                    "{term:?}+{extra}: {r:?}"
                );
            }
        }
    }
}

// ---- item 6 (also pinned by `no_output`): capabilities are mandatory for a control ----

#[tokio::test]
async fn control_with_an_empty_capabilities_object_is_invalid_and_with_an_output_is_accepted() {
    let w = world();
    let (a, _rx) = listen(&w, Config::new("core"), valid()).await;
    let (t, _) = w.client_tls("n", PkiRole::Control);
    let mut h = hello("n", 0, Some("control"));
    h.capabilities = Some(Capabilities::default());
    assert!(matches!(
        dialer(a, t).connect(&h, Some(1)).await,
        Err(LinkError::Remote {
            code: ErrorCode::Invalid,
            ..
        })
    ));
    for caps in [
        Capabilities {
            screen: Some(Screen::default()),
            ..Capabilities::default()
        },
        Capabilities {
            leds: Some(serde_json::json!({})),
            ..Capabilities::default()
        },
    ] {
        let (a, _rx) = listen(&w, Config::new("core"), valid()).await;
        let (t, _) = w.client_tls("n", PkiRole::Control);
        let mut h = hello("n", 0, Some("control"));
        h.capabilities = Some(caps);
        dialer(a, t).connect(&h, Some(1)).await.unwrap();
    }
}

// ---- item 8: deadlines against a stalled peer ----

#[tokio::test(start_paused = true)]
async fn hello_wait_has_a_deadline_on_both_sides() {
    let (a, _keep_open) = tokio::io::duplex(4096);
    let mut cfg = Config::new("core");
    cfg.timeouts.hello = Duration::from_secs(3);
    let mut s = Session::from_io(a, cfg, Some(node_peer("n")));
    assert!(matches!(
        s.serve_hello(&HelloPolicy::default()).await,
        Err(LinkError::Timeout(_))
    ));
    let (b, _keep_open) = tokio::io::duplex(4096);
    let mut cfg = Config::new("n");
    cfg.timeouts.hello = Duration::from_secs(3);
    let mut c = Session::from_io(b, cfg, None);
    assert!(matches!(
        c.client_hello(&hello("n", 0, None)).await,
        Err(LinkError::Timeout(_))
    ));
}

#[tokio::test]
async fn tls_handshake_and_dial_have_deadlines() {
    let w = world();
    // accepting side: a TCP peer that never speaks TLS
    let mut cfg = Config::new("core");
    cfg.timeouts.handshake = Duration::from_millis(200);
    let acc = w.acceptor(cfg, valid());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let silent = tokio::spawn(async move {
        let _c = tokio::net::TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let (tcp, _) = l.accept().await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), acc.accept(tcp)).await;
    assert!(
        matches!(r, Ok(Err(LinkError::Timeout(_)))),
        "{:?}",
        r.map(|r| r.err())
    );
    silent.abort();
    // dialing side: a server that accepts the TCP connection and never answers
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let _hold = tokio::spawn(async move {
        let mut held = vec![];
        while let Ok((c, _)) = l.accept().await {
            held.push(c);
        }
    });
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let mut d = dialer(addr, t);
    d.cfg.timeouts.dial = Duration::from_millis(200);
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        d.connect(&hello("n", 0, None), Some(1)),
    )
    .await;
    assert!(
        matches!(r, Ok(Err(LinkError::Timeout(_)))),
        "{:?}",
        r.map(|r| r.err())
    );
}

// ---- item 9: gate replies cannot block heartbeat detection or tear a line ----

/// Handshake `s` against a raw peer over a tiny pipe (hello and ack are written and read
/// concurrently, so the pipe never has to hold them).
async fn tiny_handshake(s: &mut Session, raw: DuplexStream) -> DuplexStream {
    let pol = HelloPolicy::default();
    let hello_line = encode_line(&line_env("h", "n", Message::Hello(hello("n", 0, None)))).unwrap();
    let (rd, mut wr) = tokio::io::split(raw);
    let mut rd = BufReader::new(rd);
    let mut sink = String::new();
    let (w, r, l) = tokio::join!(
        wr.write_all(hello_line.as_bytes()),
        s.serve_hello(&pol),
        rd.read_line(&mut sink)
    );
    w.unwrap();
    r.unwrap();
    l.unwrap();
    rd.into_inner().unsplit(wr)
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_cannot_stall_the_gate() {
    let mut cfg = Config::new("core");
    cfg.timeouts.write = Duration::from_secs(1);
    // 16-byte pipe: any error reply blocks mid-write
    let (a, b) = tokio::io::duplex(16);
    let mut s = Session::from_io(a, cfg, Some(node_peer("n")));
    let mut raw = tiny_handshake(&mut s, b).await;
    raw.write_all(b"bad\nbad\n").await.unwrap();
    // never read from `raw`: the reply write must give up instead of blocking forever
    let r = tokio::time::timeout(Duration::from_secs(60), s.next())
        .await
        .expect("the gate blocked on an error reply");
    assert!(matches!(r, Err(LinkError::Timeout(_))), "{r:?}");
}

#[tokio::test]
async fn cancelling_next_never_tears_a_line() {
    let (a, b) = tokio::io::duplex(32);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    let mut raw = tiny_handshake(&mut s, b).await;
    raw.write_all(b"not json\n").await.unwrap();
    // the error reply cannot fit the pipe: cancel next() in the middle of writing it
    assert!(tokio::time::timeout(Duration::from_millis(100), s.next())
        .await
        .is_err());
    let reader = tokio::spawn(async move {
        let mut all = String::new();
        raw.read_to_string(&mut all).await.unwrap();
        all
    });
    s.send_heartbeat(7).await.unwrap();
    drop(s);
    let all = reader.await.unwrap();
    let lines: Vec<_> = all.lines().collect();
    assert_eq!(lines.len(), 2, "{all:?}");
    assert!(matches!(
        decode_line(lines[0]).unwrap().message,
        Message::Error(_)
    ));
    assert!(matches!(
        decode_line(lines[1]).unwrap().message,
        Message::Heartbeat(_)
    ));
}

// ---- item 10: peer-supplied heartbeat interval ----

#[tokio::test]
async fn out_of_range_hello_ack_interval_is_a_handshake_error_not_a_panic() {
    for secs in [u64::MAX, 3601, 0] {
        let (r, _, _) = raw_dial(hello("n", 0, None), secs).await;
        assert!(matches!(r, Err(LinkError::Handshake(_))), "{secs}: {r:?}");
    }
    for secs in [1, 3600] {
        let (r, cli, _) = raw_dial(hello("n", 0, None), secs).await;
        r.unwrap();
        assert_eq!(cli.heartbeat_interval(), Some(Duration::from_secs(secs)));
    }
}

#[tokio::test]
async fn policy_interval_is_clamped_on_the_accepting_side() {
    for (asked, sent) in [(u64::MAX, 3600), (0, 1), (15, 15)] {
        let (a, mut raw) = tokio::io::duplex(65536);
        let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
        put(
            &mut raw,
            &line_env("h", "n", Message::Hello(hello("n", 0, None))),
        )
        .await;
        let pol = HelloPolicy {
            heartbeat_interval_secs: Some(asked),
            ..HelloPolicy::default()
        };
        s.serve_hello(&pol).await.unwrap();
        assert_eq!(s.heartbeat_interval(), Some(Duration::from_secs(sent)));
        let mut l = String::new();
        BufReader::new(&mut raw).read_line(&mut l).await.unwrap();
        assert!(matches!(
            decode_line(&l).unwrap().message,
            Message::HelloAck(a) if a.heartbeat_interval_secs == sent
        ));
    }
}

// ---- item 11: `unsupported` replies are rate limited per session ----

#[tokio::test(start_paused = true)]
async fn unsupported_replies_are_rate_limited() {
    let (mut s, mut raw) = raw_server(1 << 20, Config::new("core"), node_peer("n")).await;
    for i in 0..50 {
        put(
            &mut raw,
            &line_env(
                &format!("u{i}"),
                "n",
                unknown("future.kind", serde_json::json!({})),
            ),
        )
        .await;
    }
    assert!(matches!(s.next().await.unwrap(), Event::Missed(1)));
    assert_eq!(s.dropped(), 40, "burst of 10, the rest dropped and counted");
    let got = errors(&mut raw, 10).await;
    assert!(got.iter().all(|(c, _)| *c == ErrorCode::Unsupported));
    // tokens come back with time
    tokio::time::sleep(Duration::from_secs(3)).await;
    put(
        &mut raw,
        &line_env("later", "n", unknown("future.kind", serde_json::json!({}))),
    )
    .await;
    assert!(matches!(s.next().await.unwrap(), Event::Missed(_)));
    assert_eq!(
        errors(&mut raw, 1).await,
        vec![(ErrorCode::Unsupported, Some("later".into()))]
    );
}

// ---- T4a follow-ups (Log L21) ----

/// A TLS fatal alert record: bad_certificate (42).
const ALERT_BAD_CERT: [u8; 7] = [0x15, 3, 3, 0, 2, 2, 42];

/// Item 1: a certificate-class alert is final only when it comes from a core whose own
/// certificate verified.
#[tokio::test]
async fn certificate_alert_from_an_authenticated_core_is_final() {
    let w = world();
    let (addr, mut rx) = listen(&w, Config::new("core"), valid()).await;
    // a client certificate from a foreign CA, but the client trusts our CA (so core verifies)
    let other = Ca::generate(now()).unwrap();
    let key = PkiKey::generate().unwrap();
    let c = other
        .issue_client(&key.csr_der().unwrap(), "n", PkiRole::Node, now())
        .unwrap();
    let tls = client_config(w.ca.cert_der(), vec![CertificateDer::from(c.der)], &key).unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        dialer(addr, Arc::new(tls)).connect(&hello("n", 0, None), None),
    )
    .await
    .expect("a certificate refusal must end the retry loop");
    assert!(matches!(r, Err(LinkError::Refused(_))), "{:?}", r.err());
    assert!(rx.recv().await.unwrap().is_err());
}

#[tokio::test]
async fn certificate_alert_before_server_verification_is_transient() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let w = world();
    // an on-path party answers the ClientHello with a bad_certificate alert
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let count = Arc::new(AtomicUsize::new(0));
    let n = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut c, _) = l.accept().await.unwrap();
            n.fetch_add(1, SeqCst);
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf).await;
            c.write_all(&ALERT_BAD_CERT).await.unwrap();
            // keep the socket open until the client is done
            tokio::spawn(async move {
                let _ = c.read(&mut buf).await;
            });
        }
    });
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let r = dialer(addr, t).connect(&hello("n", 0, None), Some(3)).await;
    assert!(
        matches!(&r, Err(LinkError::Io(m)) if m.contains("BadCertificate")),
        "{:?}",
        r.err()
    );
    assert_eq!(count.load(SeqCst), 3, "retried until max_attempts");
}

#[tokio::test]
async fn server_certificate_that_does_not_verify_is_retried() {
    let w = world();
    // core presents a certificate from a CA the client does not trust
    let rogue = World {
        ca: Ca::generate(now()).unwrap(),
        ..world()
    };
    let key = PkiKey::generate().unwrap();
    let srv = rogue
        .ca
        .issue_server(&[NAME.to_string()], &key, now())
        .unwrap();
    let rogue = World {
        srv_chain: vec![CertificateDer::from(srv.der)],
        srv_key: key,
        ..rogue
    };
    let (addr, mut rx) = listen(&rogue, Config::new("core"), valid()).await;
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let r = dialer(addr, t).connect(&hello("n", 0, None), Some(2)).await;
    assert!(matches!(r, Err(LinkError::Io(_))), "{:?}", r.err());
    for _ in 0..2 {
        assert!(rx.recv().await.unwrap().is_err());
    }
}

/// Item 2.
#[tokio::test]
async fn unknown_certificate_is_not_enrolled_and_retried() {
    let w = world();
    let (addr, mut rx) = listen(&w, Config::new("core"), Arc::new(|_| CertStatus::Unknown)).await;
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let mut d = dialer(addr, t);
    d.not_enrolled_backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(50));
    let r = d.connect(&hello("n", 0, None), Some(3)).await;
    assert!(matches!(r, Err(LinkError::NotEnrolled(_))), "{:?}", r.err());
    for _ in 0..3 {
        assert!(matches!(
            rx.recv().await.unwrap(),
            Err(LinkError::Rejected(_))
        ));
    }
    assert!(rx.try_recv().is_err());
    // revoked stays distinguishable and final
    let (addr, _rx) = listen(&w, Config::new("core"), Arc::new(|_| CertStatus::Revoked)).await;
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let r = dialer(addr, t).connect(&hello("n", 0, None), Some(3)).await;
    assert!(matches!(r, Err(LinkError::Refused(_))), "{:?}", r.err());
}

#[tokio::test(start_paused = true)]
async fn not_enrolled_waits_at_least_a_minute_by_default() {
    let w = world();
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let d = Dialer::new("127.0.0.1:1", NAME, t, Config::new("n"));
    assert!(d.not_enrolled_backoff.initial >= Duration::from_secs(60));
    assert!(d.not_enrolled_backoff.max >= d.not_enrolled_backoff.initial);
}

/// Item 3: the write deadline is `write + bytes / write_min_bandwidth`.
#[test]
fn write_deadline_formula() {
    let t = Timeouts::default();
    assert_eq!(t.write_min_bandwidth, 64 * 1024);
    assert_eq!(t.write_deadline(0), Duration::from_secs(5));
    assert_eq!(t.write_deadline(1 << 20), Duration::from_secs(5 + 16));
    let z = Timeouts {
        write_min_bandwidth: 0,
        ..t
    };
    assert_eq!(z.write_deadline(10), Duration::from_secs(15));
}

#[tokio::test(start_paused = true)]
async fn a_near_1mib_send_on_a_slow_link_succeeds() {
    let (a, mut b) = tokio::io::duplex(64 * 1024);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    let big = env(&"x".repeat((1 << 20) - 200), hb());
    // ~100 KiB/s reader: above the 64 KiB/s floor, far too slow for the 5 s base
    let reader = tokio::spawn(async move {
        let (mut total, mut buf) = (0usize, vec![0u8; 10240]);
        loop {
            let n = b.read(&mut buf).await.unwrap();
            total += n;
            if n == 0 || buf[n - 1] == b'\n' {
                return total;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let t = tokio::time::Instant::now();
    s.send(&big).await.unwrap();
    assert!(t.elapsed() > Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(reader.await.unwrap() > (1 << 20) - 400);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_peer_still_times_out_with_the_scaled_deadline() {
    let (a, _b) = tokio::io::duplex(64 * 1024);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    let big = env(&"x".repeat((1 << 20) - 200), hb());
    let t = tokio::time::Instant::now();
    assert!(matches!(
        s.send(&big).await,
        Err(LinkError::Timeout("write"))
    ));
    let e = t.elapsed();
    assert!(
        e >= Duration::from_secs(20) && e < Duration::from_secs(22),
        "{e:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn heartbeat_keeps_the_base_write_deadline() {
    let (a, _b) = tokio::io::duplex(16);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    let t = tokio::time::Instant::now();
    assert!(matches!(
        s.send_heartbeat(1).await,
        Err(LinkError::Timeout("write"))
    ));
    assert_eq!(t.elapsed().as_secs(), 5);
}

/// Item 4: `None` disables monitoring; a number is clamped (0 is 1, never off).
#[tokio::test(start_paused = true)]
async fn heartbeat_can_be_disabled_explicitly() {
    let (a, mut raw) = tokio::io::duplex(65536);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    put(
        &mut raw,
        &line_env("h", "n", Message::Hello(hello("n", 0, None))),
    )
    .await;
    let pol = HelloPolicy {
        heartbeat_interval_secs: None,
        ..HelloPolicy::default()
    };
    s.serve_hello(&pol).await.unwrap();
    assert_eq!(s.heartbeat_interval(), None);
    let mut l = String::new();
    BufReader::new(&mut raw).read_line(&mut l).await.unwrap();
    assert!(matches!(
        decode_line(&l).unwrap().message,
        Message::HelloAck(a) if a.heartbeat_interval_secs == MAX_HEARTBEAT_SECS
    ));
    // two hours of silence: no Missed, no Offline
    let r = tokio::time::timeout(Duration::from_secs(7200), s.next()).await;
    assert!(r.is_err(), "{r:?}");
    // traffic still flows
    put(&mut raw, &line_env("x", "n", hb())).await;
    assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "x"));
    assert_eq!(HelloPolicy::default().heartbeat_interval_secs, Some(15));
}

/// Item 6: a timeout is transient and retried (two attempts).
#[tokio::test]
async fn dial_timeout_is_retried() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let w = world();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let count = Arc::new(AtomicUsize::new(0));
    let n = count.clone();
    tokio::spawn(async move {
        let mut held = vec![];
        while let Ok((c, _)) = l.accept().await {
            n.fetch_add(1, SeqCst);
            held.push(c);
        }
    });
    let (t, _) = w.client_tls("n", PkiRole::Node);
    let mut d = dialer(addr, t);
    d.cfg.timeouts.dial = Duration::from_millis(100);
    let r = d.connect(&hello("n", 0, None), Some(2)).await;
    assert!(
        matches!(r, Err(LinkError::Timeout("dial"))),
        "{:?}",
        r.err()
    );
    assert_eq!(count.load(SeqCst), 2);
}

// ---- verifier regression tests, round 2 (adapted: see the T4a report) ----

#[tokio::test]
async fn expired_on_wire() {
    // S3, S7
    let mut w = world();
    let old = now() - 32 * 86400;
    w.ca = Ca::generate(old).unwrap();
    w.srv_chain = vec![CertificateDer::from(
        w.ca.issue_server(&[NAME.into()], &w.srv_key, now())
            .unwrap()
            .der,
    )];
    let key = PkiKey::generate().unwrap();
    let cert =
        w.ca.issue_client(&key.csr_der().unwrap(), "n", PkiRole::Node, old + 1)
            .unwrap();
    let tls = client_config(w.ca.cert_der(), vec![CertificateDer::from(cert.der)], &key).unwrap();
    let (a, mut rx) = listen(&w, Config::new("core"), valid()).await;
    let e = dialer(a, Arc::new(tls))
        .connect(&hello("n", 0, None), Some(3))
        .await
        .err();
    assert!(matches!(e, Some(LinkError::Refused(_))), "{e:?}");
    assert!(rx.recv().await.unwrap().is_err());
    assert!(rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn refill_boundary() {
    // S6
    let (mut s, mut r) = raw_server(65536, Config::new("core"), node_peer("n")).await;
    for (ms, n, d) in [(0, 11, 1), (999, 1, 2), (1, 2, 3)] {
        tokio::time::advance(Duration::from_millis(ms)).await;
        for _ in 0..n {
            put(
                &mut r,
                &env("u", unknown("new.kind", serde_json::json!({}))),
            )
            .await;
        }
        put(&mut r, &env("end", hb())).await;
        assert!(matches!(s.next().await.unwrap(), Event::Message(e) if e.id == "end"));
        assert_eq!(s.dropped(), d);
    }
    assert_eq!(
        errors(&mut r, 11).await,
        vec![(ErrorCode::Unsupported, Some("u".into())); 11]
    );
}

#[tokio::test(start_paused = true)]
async fn bounds() {
    // S7
    let (a, mut b) = tokio::io::duplex(8192);
    let mut s = Session::from_io(a, Config::new("core"), Some(node_peer("n")));
    b.write_all(b"bad\n").await.unwrap();
    let t = tokio::time::Instant::now();
    assert!(matches!(
        s.serve_hello(&HelloPolicy::default()).await,
        Err(LinkError::Timeout("hello"))
    ));
    assert_eq!(t.elapsed().as_secs(), 10);

    let (mut s, mut r) = raw_server(512, Config::new("core"), node_peer("n")).await;
    r.write_all(&b"bad\n".repeat(10)).await.unwrap();
    let t = tokio::time::Instant::now();
    assert!(matches!(s.next().await, Err(LinkError::Timeout("write"))));
    assert_eq!(t.elapsed().as_secs(), 5);
    assert!(matches!(
        s.send_heartbeat(1).await,
        Err(LinkError::Timeout("write"))
    ));

    let (mut s, _r) = raw_server(512, Config::new("core"), node_peer("n")).await;
    assert!(matches!(
        s.send(&env(&"x".repeat(600), hb())).await,
        Err(LinkError::Timeout("write"))
    ));
    assert!(matches!(s.next().await, Err(LinkError::Timeout("write"))));
}

#[tokio::test(start_paused = true)]
async fn edge_intervals() {
    // S7
    for i in [1, 3600] {
        let (ok, c, _) = raw_dial(hello("n", 0, None), i).await;
        ok.unwrap();
        assert_eq!(c.heartbeat_interval(), Some(Duration::from_secs(i)));
    }
    for i in [0, 3601, u64::MAX] {
        assert!(matches!(
            raw_dial(hello("n", 0, None), i).await.0,
            Err(LinkError::Handshake(_))
        ));
    }
}

#[tokio::test]
async fn dial_includes_hello() {
    // S7
    let w = world();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let mut d = dialer(l.local_addr().unwrap().to_string(), tls);
    d.cfg.timeouts.dial = Duration::from_millis(500);
    let acc = w.acceptor(Config::new("core"), valid());
    let h = hello("n", 0, None);
    let (s, r) = tokio::join!(
        async { acc.accept(l.accept().await.unwrap().0).await.unwrap() },
        d.connect(&h, Some(1))
    );
    assert!(s.peer().is_some());
    assert!(matches!(r, Err(LinkError::Timeout("dial"))));
}

#[tokio::test(start_paused = true)]
async fn upgrade_deadline() {
    // S3, S7
    let w = world();
    let (tls, _) = w.client_tls("n", PkiRole::Node);
    let (a, b) = tokio::io::duplex(65536);
    let acc = w.acceptor(Config::new("core"), valid());
    let connector = tokio_rustls::TlsConnector::from(tls);
    let (r, t) = tokio::join!(
        acc.accept(a),
        connector.connect(NAME.try_into().unwrap(), b)
    );
    t.unwrap();
    assert!(matches!(r, Err(LinkError::Timeout("handshake"))));
}
