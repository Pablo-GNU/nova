//! Public-API tests: CNSA mTLS WebSocket loopback, Unix socket, stdio (in-memory), gate, heartbeat.

use std::sync::Arc;
use std::time::Duration;

use nova_link::*;
use nova_pki::{client_config, server_config, Ca, PkiKey, Role as PkiRole};
use nova_proto::*;
use rustls::pki_types::CertificateDer;
use tokio::net::{TcpListener, UnixStream};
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
    let mut d = Dialer::new(addr, NAME, tls, Config::new("client"));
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
async fn hello_equal_and_higher_minor() {
    let w = world();
    let (c, s, n) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 0, None)).await;
    assert_eq!(n.accepted_minor, 0);
    assert_eq!(s.peer().unwrap().id, "win-desktop");
    assert!(c.peer().is_none());
    // a peer that speaks a higher minor is tolerated: accepted = min(both)
    let (_, _, n) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 7, None)).await;
    assert_eq!(n.accepted_minor, PROTOCOL_MINOR);
}

#[tokio::test]
async fn different_major_refused() {
    let w = world();
    let (addr, mut rx) = listen(&w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls("win-desktop", PkiRole::Node);
    let mut h = hello("win-desktop", 0, None);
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
        let (tls, _) = w.client_tls("win-desktop", PkiRole::Node);
        let r = dialer(addr, tls)
            .connect(&hello("win-desktop", 0, None), Some(1))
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
    let (tls, serial) = w.client_tls("win-desktop-control", PkiRole::Control);
    dialer(addr, tls)
        .connect(&hello("win-desktop-control", 0, Some("control")), Some(1))
        .await
        .unwrap();
    let (id, role, ser) = seen.recv().await.unwrap();
    assert_eq!(
        (id.as_str(), role, ser),
        ("win-desktop-control", PkiRole::Control, serial)
    );
}

#[tokio::test]
async fn role_comes_from_certificate_not_hello() {
    let w = world();
    // node certificate claiming to be a control in hello: refused, never becomes a control
    let (addr, mut rx) = listen(&w, Config::new("core"), valid()).await;
    let (tls, _) = w.client_tls("win-desktop", PkiRole::Node);
    let r = dialer(addr, tls)
        .connect(&hello("win-desktop", 0, Some("control")), Some(1))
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
    let (tls, _) = w.client_tls("win-desktop", PkiRole::Node);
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
    let (_, s, _) = setup(
        &w,
        "win-desktop-control",
        PkiRole::Control,
        hello("win-desktop-control", 0, Some("control")),
    )
    .await;
    assert_eq!(s.peer().unwrap().role, nova_proto::Role::Control);
    let (_, s, _) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 0, None)).await;
    assert_eq!(s.peer().unwrap().role, nova_proto::Role::Node);
}

#[tokio::test]
async fn acl_node_cannot_send_control_kinds_or_frames() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 0, None)).await;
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
    let (mut c, mut s, _) = setup(
        &w,
        "win-desktop-control",
        PkiRole::Control,
        hello("win-desktop-control", 0, Some("control")),
    )
    .await;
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
    let (_, mut s, _) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 0, None)).await;
    s.send(&env("x", req)).await.unwrap();
}

#[tokio::test]
async fn refusal_gate_answers_unsupported_and_skips_handler() {
    let w = world();
    let (mut c, mut s, _) = setup(&w, "win-desktop", PkiRole::Node, hello("win-desktop", 0, None)).await;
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
    let (tls, _) = w.client_tls("win-desktop-control", PkiRole::Control);
    let (mut c, _) = dialer(addr, tls)
        .connect(&hello("win-desktop-control", 0, Some("control")), Some(1))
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
    // Unix socket, identity from the policy over SO_PEERCRED
    let (ua, ub) = UnixStream::pair().unwrap();
    let uid = ua.peer_cred().unwrap().uid();
    let srv_u = accept_unix(ub, Config::new("core"), |c| {
        assert_eq!(c.uid, uid);
        Some(peer.clone())
    })
    .unwrap();
    let cli_u = Session::from_io(ua, Config::new("linux-1"), None);
    for (mut srv, mut cli) in [(srv_a, cli_a), (srv_u, cli_u)] {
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
    let (_x, y) = UnixStream::pair().unwrap();
    assert!(matches!(
        accept_unix(y, Config::new("core"), |_| None),
        Err(LinkError::Rejected(_))
    ));
}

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
        id: "win-desktop".into(),
        role: nova_proto::Role::Node,
        serial: None,
    };
    let mut srv = Session::from_io(a, Config::new("core"), Some(peer));
    let mut cli = Session::from_io(b, Config::new("win-desktop"), None);
    let pol = HelloPolicy {
        heartbeat_interval_secs: 10,
        ..HelloPolicy::default()
    };
    let h = hello("win-desktop", 0, None);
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
    let (tls, _) = w.client_tls("win-desktop", PkiRole::Node);
    let d = dialer(addr.to_string(), tls);
    let h = hello("win-desktop", 0, None);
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
