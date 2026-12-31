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
    let server = serve::start(Config { state_dir: dir, listen: "127.0.0.1:0".parse().unwrap() }).await.unwrap();
    task.next_run_at = Some(mexico.timestamp());
    assert_eq!(store.get_scheduled_task("one").unwrap(), task);
    server.shutdown().await;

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
    serve::set_location_zone_lookup_for_test(Some(Arc::new(|_| Some(chrono_tz::America::Mexico_City))));
    client.send(&Envelope::new("location", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "Ejemplo".into() }))).await.unwrap();
    let mut announced = false;
    while !announced { if let Event::Message(e) = next(&mut second).await { if let Message::ControlTimeZoneChanged(r) = e.message { if r.source == "location" { assert_eq!(r.effective, "America/Mexico_City"); announced = true; } } } }
    assert_eq!(store.get_scheduled_task("one").unwrap().next_run_at, Some(next_daily(Utc::now(), chrono_tz::America::Mexico_City).timestamp()));
    client.send(&Envelope::new("clear", "control", None, Message::ControlLocationSet(nova_proto::ControlLocationSet { location: "".into() }))).await.unwrap();
    loop { if let Event::Message(e) = next(&mut second).await { if let Message::ControlTimeZoneChanged(r) = e.message { if r.source == "server" || r.source == "default" { break; } } } }
    server.shutdown().await;
    serve::set_location_zone_lookup_for_test(None);
}
