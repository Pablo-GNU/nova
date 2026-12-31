use chrono::{TimeZone, Timelike, Utc};
use std::{sync::Arc, time::Duration};
use nova_link::{Dialer, Event};
use nova_pki::{Ca, PkiKey};
use nova_proto::{Capabilities, Envelope, Hello, Message};
use nova_core::storage::{Certificate, Node, NodeStatus, Role};

async fn control(dir: &std::path::Path, store: &Store, server: &serve::ServeHandle, id: &str, minor: u64) -> nova_link::Session {
    let now = Utc::now().timestamp();
    let ca = Ca::load(&dir.join("ca")).unwrap();
    let key = PkiKey::generate().unwrap();
    let cert = ca.issue_client(&key.csr_der().unwrap(), id, nova_pki::Role::Control, now).unwrap();
    store.insert_node(&Node { id:id.into(), display_name:id.into(), parent_id:None, os:"linux".into(), user:"u".into(), host:"h".into(), fingerprint:key.spki_fingerprint(), role:Role::Control, status:NodeStatus::Offline, bound_at:now, last_seen:None, client_version:None, inventory_json:None }).unwrap();
    store.insert_certificate(&Certificate { serial:cert.serial.clone(), node_id:id.into(), role:Role::Control, fingerprint:key.spki_fingerprint(), bundle_sent_at:Some(now), not_before:cert.not_before, not_after:cert.not_after, revoked_at:None, revoke_reason:None }).unwrap();
    let tls = nova_pki::client_config(ca.cert_der(), vec![cert.der.into()], &key).unwrap();
    let dial = Dialer::new(server.local_addr.to_string(), "127.0.0.1", Arc::new(tls), nova_link::Config::new(id));
    let hello = Hello { node_id:id.into(), client_version:"1".into(), protocol_version:1, os:"linux".into(), child_nodes:vec![], protocol_minor:minor, app:Some("control".into()), capabilities:Some(Capabilities { audio_out:Some(Default::default()), ..Default::default() }) };
    let (mut client, _) = dial.connect(&hello, Some(1)).await.unwrap();
    client.send(&Envelope::new("ready", id, None, Message::ControlAttentionList(nova_proto::ControlAttentionList { all:None }))).await.unwrap();
    loop { if let Event::Message(e) = next(&mut client).await { if e.r#ref.as_deref() == Some("ready") { break; } } }
    client
}
async fn next(client: &mut nova_link::Session) -> Event { tokio::time::timeout(Duration::from_secs(5), client.next()).await.unwrap().unwrap() }
async fn reply(client: &mut nova_link::Session, id: &str) -> Envelope { loop { if let Event::Message(e) = next(client).await { if e.r#ref.as_deref() == Some(id) { return e; } } } }
use nova_core::{daemon::{init, serve::{self, Config}}, storage::{ScheduledTask, Store}};

fn next_daily(now: chrono::DateTime<Utc>, zone: chrono_tz::Tz) -> chrono::DateTime<Utc> {
    let date = now.with_timezone(&zone).date_naive();
    let today = zone.from_local_datetime(&date.and_hms_opt(7, 30, 0).unwrap()).single().unwrap().with_timezone(&Utc);
    if today > now { today } else {
        zone.from_local_datetime(&date.succ_opt().unwrap().and_hms_opt(7, 30, 0).unwrap()).single().unwrap().with_timezone(&Utc)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_recalculates_tasks_in_configured_time_zone() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], Utc::now().timestamp()).unwrap();
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","time_zone":"America/Mexico_City"}"#).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let now = Utc::now();
    let madrid = next_daily(now, chrono_tz::Europe::Madrid);
    let mexico = next_daily(now, chrono_tz::America::Mexico_City);
    assert_eq!((mexico.hour(), mexico.minute()), (13, 30));
    let mut task = ScheduledTask { id: "one".into(), name: "name".into(), instruction: "instruction".into(), cron: "30 7 * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: now.timestamp(), updated_at: now.timestamp(), last_run_at: None, next_run_at: Some(madrid.timestamp()) };
    store.create_scheduled_task(&task).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved, serde_json::json!({"persona":"gentleman","time_zone":"America/Mexico_City"}));
    task.next_run_at = Some(mexico.timestamp());
    assert_eq!(store.get_scheduled_task("one").unwrap(), task);
    server.shutdown().await;

    // A failed lookup after restart must retain the previously effective zone.
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","default_location":"Ejemplo","last_time_zone":"America/Mexico_City"}"#).unwrap();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(|_| Err(()))));
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut restart_client = control(&dir, &store, &server, "restart", 22).await;
    restart_client.send(&Envelope::new("get", "restart", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
    assert!(matches!(reply(&mut restart_client, "get").await.message, Message::ControlTimeZoneResult(r) if r.effective == "America/Mexico_City"));
    server.shutdown().await;
    serve::set_location_zone_lookup_for_test(None);

    // Exercise a live change separately from startup, in this same process-wide test.
    std::fs::write(tmp.path().join("state/settings.json"), r#"{"persona":"gentleman","time_zone":"Europe/Madrid"}"#).unwrap();
    let dir = tmp.path().join("state");
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = control(&dir, &store, &server, "control", 22).await;
    store.set_setting("approvals.device.control", "1").unwrap();
    let mut second = control(&dir, &store, &server, "control-b", 22).await;
    let mut old = control(&dir, &store, &server, "control-old", 21).await;
    client.send(&Envelope::new("set", "control", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting:"America/Mexico_City".into() }))).await.unwrap();
    let (mut result, mut schedule, mut quiet) = (false, false, false);
    while !result || !schedule || !quiet {
        if let Event::Message(e) = next(&mut client).await { match e.message {
            Message::ControlTimeZoneResult(r) => { assert_eq!((r.setting.as_str(), r.effective.as_str(), r.source.as_str()), ("America/Mexico_City", "America/Mexico_City", "manual")); result = true; },
            Message::ControlScheduleChanged(_) => schedule = true,
            Message::ControlQuietChanged(r) => { assert_eq!(r.snapshot.tz, "America/Mexico_City"); quiet = true; },
            _ => {}
        }}
    }
    assert_eq!(store.get_scheduled_task("one").unwrap().next_run_at, Some(next_daily(Utc::now(), chrono_tz::America::Mexico_City).timestamp()));
    loop { if let Event::Message(e) = next(&mut second).await { if let Message::ControlTimeZoneChanged(r) = e.message { assert_eq!(r.effective, "America/Mexico_City"); break; } } }
    let before = std::fs::read(dir.join("settings.json")).unwrap();
    let task_before = store.get_scheduled_task("one").unwrap();
    client.send(&Envelope::new("invalid", "control", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting:"No/Such_Zone".into() }))).await.unwrap();
    assert!(matches!(reply(&mut client, "invalid").await.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Invalid));
    assert_eq!(std::fs::read(dir.join("settings.json")).unwrap(), before);
    assert_eq!(store.get_scheduled_task("one").unwrap(), task_before);
    old.send(&Envelope::new("old", "control-old", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
    assert!(matches!(reply(&mut old, "old").await.message, Message::Error(e) if e.code == nova_proto::ErrorCode::Unsupported));
    client.send(&Envelope::new("auto", "control", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting:"auto".into() }))).await.unwrap();
    let Message::ControlTimeZoneResult(r) = reply(&mut client, "auto").await.message else { panic!("expected auto result") };
    assert_eq!(r.setting, "auto");
    assert!(r.source == "server" || r.source == "default");
    assert_eq!(r.effective, r.server.unwrap_or_else(|| "Europe/Madrid".into()));
    serve::set_location_zone_lookup_for_test(Some(Arc::new(|_| Ok(Some(chrono_tz::America::Mexico_City)))));
    client.send(&Envelope::new("location", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo".into() }))).await.unwrap();
    let mut announced = false;
    while !announced { if let Event::Message(e) = next(&mut second).await { if let Message::ControlTimeZoneChanged(r) = e.message { if r.source == "location" { assert_eq!(r.effective, "America/Mexico_City"); announced = true; } } } }
    assert_eq!(store.get_scheduled_task("one").unwrap().next_run_at, Some(next_daily(Utc::now(), chrono_tz::America::Mexico_City).timestamp()));
    client.send(&Envelope::new("clear", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "".into() }))).await.unwrap();
    loop { if let Event::Message(e) = next(&mut second).await { if let Message::ControlTimeZoneChanged(r) = e.message { if r.source == "server" || r.source == "default" { break; } } } }
    // A manually selected zone wins while geocoding still populates the cache.
    client.send(&Envelope::new("manual-lisbon", "control", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "Europe/Lisbon".into() }))).await.unwrap();
    let Message::ControlTimeZoneResult(r) = reply(&mut client, "manual-lisbon").await.message else { panic!("expected zone") };
    assert_eq!((r.effective.as_str(), r.source.as_str()), ("Europe/Lisbon", "manual"));
    let manual_task = store.get_scheduled_task("one").unwrap();
    client.send(&Envelope::new("manual-location", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo Dos".into() }))).await.unwrap();
    reply(&mut client, "manual-location").await;
    let r = loop {
        client.send(&Envelope::new("manual-get", "control", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
        let Message::ControlTimeZoneResult(r) = reply(&mut client, "manual-get").await.message else { panic!("expected zone") };
        if r.location.as_deref() == Some("America/Mexico_City") { break r; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!((r.effective.as_str(), r.source.as_str()), ("Europe/Lisbon", "manual"));
    assert_eq!(store.get_scheduled_task("one").unwrap(), manual_task);
    client.send(&Envelope::new("cached-auto", "control", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "auto".into() }))).await.unwrap();
    let Message::ControlTimeZoneResult(r) = reply(&mut client, "cached-auto").await.message else { panic!("expected zone") };
    assert_eq!((r.effective.as_str(), r.source.as_str()), ("America/Mexico_City", "location"));
    assert_eq!(store.get_scheduled_task("one").unwrap().next_run_at, Some(next_daily(Utc::now(), chrono_tz::America::Mexico_City).timestamp()));

    // Hold the old lookup while a newer location is saved.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    serve::set_location_zone_lookup_for_test(Some(Arc::new(move |place| {
        if place == "Ejemplo Antiguo" { started_tx.send(()).unwrap(); release_rx.lock().unwrap().recv().unwrap(); Ok(Some(chrono_tz::Europe::Lisbon)) }
        else { Ok(Some(chrono_tz::America::Mexico_City)) }
    })));
    client.send(&Envelope::new("old-location", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo Antiguo".into() }))).await.unwrap();
    reply(&mut client, "old-location").await;
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap()).await.unwrap();
    client.send(&Envelope::new("new-location", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo Nuevo".into() }))).await.unwrap();
    reply(&mut client, "new-location").await;
    release_tx.send(()).unwrap();
    loop {
        client.send(&Envelope::new("new-get", "control", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
        let Message::ControlTimeZoneResult(r) = reply(&mut client, "new-get").await.message else { panic!("expected zone") };
        assert_ne!(r.effective, "Europe/Lisbon");
        if r.location.as_deref() == Some("America/Mexico_City") { assert_eq!(r.source, "location"); break; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
    serve::set_location_zone_lookup_for_test(None);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn retry_series_child() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], Utc::now().timestamp()).unwrap();
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","default_location":"Ejemplo"}"#).unwrap();
    static DELAYS: &[Duration] = &[Duration::from_millis(200), Duration::from_millis(200), Duration::from_secs(3600)];
    serve::set_location_zone_delays_for_test(Some(DELAYS));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(move |_| if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 { Err(()) } else { Ok(Some(chrono_tz::America::Mexico_City)) })));
    let store = Store::open(dir.join("core.db")).unwrap();
    let started = std::time::Instant::now();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = control(&dir, &store, &server, "retry", 22).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            client.send(&Envelope::new("get", "retry", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
            let Message::ControlTimeZoneResult(r) = reply(&mut client, "get").await.message else { panic!("expected zone") };
            if r.source == "location" { assert_eq!(r.effective, "America/Mexico_City"); break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(started.elapsed() >= Duration::from_millis(400));
    // Deny the first cache write, then restore permissions before retry.
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let write_count = writes.clone();
    let state_path = dir.clone();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(move |_| {
        if write_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            use std::os::unix::fs::PermissionsExt;
            let original = std::fs::metadata(&state_path).unwrap().permissions();
            std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o500)).unwrap();
            let path = state_path.clone();
            std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(75)); std::fs::set_permissions(path, original).unwrap(); });
        }
        Ok(Some(chrono_tz::America::Mexico_City))
    })));
    client.send(&Envelope::new("write-fail", "retry", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo Escritura".into() }))).await.unwrap();
    reply(&mut client, "write-fail").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::time::sleep(Duration::from_millis(30)).await;
            if writes.load(std::sync::atomic::Ordering::SeqCst) >= 2 {
                client.send(&Envelope::new("write-get", "retry", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
                let Message::ControlTimeZoneResult(r) = reply(&mut client, "write-get").await.message else { panic!("expected zone") };
                if r.source == "location" { assert_eq!(r.effective, "America/Mexico_City"); break; }
            }
        }
    }).await.unwrap();
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 2);
    // Force a new failing series, then stop while its long retry delay is pending.
    let failures = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failure_count = failures.clone();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(move |_| { failure_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst); Err(()) })));
    client.send(&Envelope::new("fail", "retry", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo Fallo".into() }))).await.unwrap();
    reply(&mut client, "fail").await;
    tokio::time::timeout(Duration::from_secs(5), async { while failures.load(std::sync::atomic::Ordering::SeqCst) < 3 { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), server.shutdown()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn startup_recalculation_retry_child() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], Utc::now().timestamp()).unwrap();
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","time_zone":"America/Mexico_City"}"#).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    let now = Utc::now();
    let madrid = next_daily(now, chrono_tz::Europe::Madrid).timestamp();
    let mexico = next_daily(now, chrono_tz::America::Mexico_City).timestamp();
    let task = ScheduledTask { id: "retry".into(), name: "name".into(), instruction: "instruction".into(), cron: "30 7 * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: now.timestamp(), updated_at: now.timestamp(), last_run_at: None, next_run_at: Some(madrid) };
    store.create_scheduled_task(&task).unwrap();
    let db = rusqlite::Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_zone_update BEFORE UPDATE ON scheduled_tasks BEGIN SELECT RAISE(FAIL, 'injected recalculation failure'); END;").unwrap();
    static DELAYS: &[Duration] = &[Duration::from_millis(300)];
    serve::set_location_zone_delays_for_test(Some(DELAYS));
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    assert_eq!(store.get_scheduled_task("retry").unwrap().next_run_at, Some(madrid));
    db.execute_batch("DROP TRIGGER reject_zone_update;").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while store.get_scheduled_task("retry").unwrap().next_run_at != Some(mexico) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("startup failure must be retried by follower");

    let mut client = control(&dir, &store, &server, "retry-apply", 22).await;
    store.set_setting("approvals.device.retry-apply", "1").unwrap();
    db.execute_batch("CREATE TRIGGER reject_zone_update BEFORE UPDATE ON scheduled_tasks BEGIN SELECT RAISE(FAIL, 'injected recalculation failure'); END;").unwrap();
    client.send(&Envelope::new("fail-apply", "retry-apply", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "Europe/Madrid".into() }))).await.unwrap();
    assert!(matches!(reply(&mut client, "fail-apply").await.message, Message::ControlTimeZoneResult(r) if r.effective == "Europe/Madrid"));
    assert_eq!(store.get_scheduled_task("retry").unwrap().next_run_at, Some(mexico));
    db.execute_batch("DROP TRIGGER reject_zone_update;").unwrap();
    client.send(&Envelope::new("retry-apply", "retry-apply", None, Message::ControlTimeZoneSet(nova_proto::ControlTimeZoneSet { setting: "Europe/Madrid".into() }))).await.unwrap();
    assert!(matches!(reply(&mut client, "retry-apply").await.message, Message::ControlTimeZoneResult(r) if r.effective == "Europe/Madrid"));
    assert_eq!(store.get_scheduled_task("retry").unwrap().next_run_at, Some(madrid));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn unknown_and_manual_announcement_child() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], Utc::now().timestamp()).unwrap();
    std::fs::write(dir.join("settings.json"), r#"{"persona":"gentleman","default_location":"Ejemplo"}"#).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(move |_| { count.fetch_add(1, Ordering::SeqCst); Ok(None) })));
    static DELAYS: &[Duration] = &[Duration::from_millis(100)];
    serve::set_location_zone_delays_for_test(Some(DELAYS));
    let store = Store::open(dir.join("core.db")).unwrap();
    let server = serve::start(Config { state_dir: dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut client = control(&dir, &store, &server, "unknown", 22).await;
    store.set_setting("approvals.device.unknown", "1").unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
            if value["location_time_zone"] == serde_json::json!({"location": "Ejemplo", "zone": null}) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    client.send(&Envelope::new("unknown-get", "unknown", None, Message::ControlTimeZoneGet(nova_proto::ControlTimeZoneGet {}))).await.unwrap();
    let Message::ControlTimeZoneResult(r) = reply(&mut client, "unknown-get").await.message else { panic!("expected zone") };
    assert_eq!(r.effective, r.server.clone().unwrap_or_else(|| "Europe/Madrid".into()));
    assert_eq!(r.source, if r.server.is_some() { "server" } else { "default" });
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    client.send(&Envelope::new("new-place", "unknown", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Otro Ejemplo".into() }))).await.unwrap();
    reply(&mut client, "new-place").await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
            if value["location_time_zone"] == serde_json::json!({"location": "Otro Ejemplo", "zone": null}) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.shutdown().await;

    let manual_dir = tmp.path().join("manual");
    init::init(&manual_dir, &["127.0.0.1".into()], Utc::now().timestamp()).unwrap();
    std::fs::write(manual_dir.join("settings.json"), r#"{"persona":"gentleman","time_zone":"Europe/Lisbon"}"#).unwrap();
    serve::set_location_zone_lookup_for_test(Some(Arc::new(|_| Ok(Some(chrono_tz::America::Mexico_City)))));
    let manual_store = Store::open(manual_dir.join("core.db")).unwrap();
    let server = serve::start(Config { state_dir: manual_dir.clone(), listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    let mut sender = control(&manual_dir, &manual_store, &server, "manual-sender", 22).await;
    manual_store.set_setting("approvals.device.manual-sender", "1").unwrap();
    let mut observer = control(&manual_dir, &manual_store, &server, "manual-observer", 22).await;
    let now = Utc::now();
    let deliberately_wrong = now.timestamp() + 7200;
    let task = ScheduledTask { id: "unchanged".into(), name: "name".into(), instruction: "instruction".into(), cron: "30 7 * * *".into(), enabled: true, deliver_ntfy: false, deliver_voice_device: None, voice_targets: vec![], deliver_conversation: false, created_at: now.timestamp(), updated_at: now.timestamp(), last_run_at: None, next_run_at: Some(deliberately_wrong) };
    manual_store.create_scheduled_task(&task).unwrap();
    sender.send(&Envelope::new("manual-location", "manual-sender", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo".into() }))).await.unwrap();
    reply(&mut sender, "manual-location").await;
    let mut announcements = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let event = tokio::time::timeout_at(deadline, observer.next()).await.expect("missing location-only announcement").unwrap();
        if let Event::Message(e) = event {
            if let Message::ControlTimeZoneChanged(r) = e.message {
                assert_eq!((r.effective.as_str(), r.source.as_str(), r.location.as_deref()), ("Europe/Lisbon", "manual", Some("America/Mexico_City")));
                announcements += 1;
                break;
            }
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
    while let Ok(Ok(event)) = tokio::time::timeout_at(deadline, observer.next()).await {
        if matches!(event, Event::Message(Envelope { message: Message::ControlTimeZoneChanged(_), .. })) { announcements += 1; }
    }
    assert_eq!(announcements, 1);
    assert_eq!(manual_store.get_scheduled_task("unchanged").unwrap(), task);
    server.shutdown().await;
}

#[test]
fn unknown_and_manual_announcement() {
    let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", "unknown_and_manual_announcement_child", "--nocapture"]).output().unwrap();
    assert!(output.status.success(), "child failed: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn startup_recalculation_retry() {
    let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", "startup_recalculation_retry_child", "--nocapture"]).output().unwrap();
    assert!(output.status.success(), "child failed: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn retry_series_logs_once() {
    let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--ignored", "--exact", "retry_series_child", "--nocapture"]).output().unwrap();
    assert!(output.status.success(), "child failed: {}", String::from_utf8_lossy(&output.stderr));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.matches("time zone lookup failed; retrying").count(), 3, "{stderr}");
    assert!(!stderr.contains("Ejemplo"), "location leaked in log: {stderr}");
}

