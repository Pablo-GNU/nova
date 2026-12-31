use crate::services::quiet::{self, Kind, QuietConfig, QuietSchedule, Source, Target};
use crate::services::ServiceError;
use crate::storage::{NewAuditEntry, Node, NodeStatus, Role, Store};
use chrono::DateTime;
use chrono_tz::Tz;
use nova_proto::{
    QuietKind, QuietManualRule, QuietScheduleWire, QuietSkip, QuietSnapshot, QuietSource,
    QuietState, QuietTarget,
};
use serde::{Deserialize, Serialize};

const KEY: &str = "quiet.config";

fn change_sender() -> &'static tokio::sync::broadcast::Sender<()> {
    static CHANGES: std::sync::OnceLock<tokio::sync::broadcast::Sender<()>> =
        std::sync::OnceLock::new();
    CHANGES.get_or_init(|| tokio::sync::broadcast::channel(16).0)
}

pub(crate) fn subscribe_changes() -> tokio::sync::broadcast::Receiver<()> {
    change_sender().subscribe()
}

pub(crate) fn notify_change() {
    let _ = change_sender().send(());
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    revision: u64,
    config: QuietConfig,
}

fn error(code: &str, message: &str) -> ServiceError {
    ServiceError { code: code.into(), message: message.into() }
}

pub(crate) fn load(store: &Store) -> Result<(u64, QuietConfig), ServiceError> {
    match store.get_setting(KEY)? {
        None => Ok((0, QuietConfig {
            version: 1, schedules: vec![], manual: vec![], skips: vec![],
        })),
        Some(value) => {
            let stored: Stored = serde_json::from_str(&value).map_err(|_| {
                error("internal", "La configuración de no molestar está dañada")
            })?;
            Ok((stored.revision, stored.config))
        }
    }
}

pub(crate) fn kind_of(node: &Node) -> Option<Kind> {
    if node.role != Role::Control || node.status == NodeStatus::Revoked {
        return None;
    }
    if node.os.eq_ignore_ascii_case("esp32") {
        Some(Kind::Terminal)
    } else if node.os.eq_ignore_ascii_case("ios") || node.os.eq_ignore_ascii_case("android") {
        Some(Kind::Phone)
    } else {
        Some(Kind::Desktop)
    }
}

pub(crate) fn is_quiet(store: &Store, device_id: &str, now: DateTime<Tz>) -> bool {
    let result = store.get_node(device_id).map_err(ServiceError::from).and_then(|node| {
        let kind = kind_of(&node).ok_or_else(|| error("invalid", "Dispositivo desconocido"))?;
        let (_, config) = load(store)?;
        Ok(quiet::status(&config, device_id, kind, now).active)
    });
    match result {
        Ok(active) => active,
        Err(err) => {
            eprintln!("quiet lookup {device_id}: {}", err.message);
            false
        }
    }
}

pub(crate) fn devices(store: &Store) -> Result<Vec<(String, Kind)>, ServiceError> {
    Ok(store.list_nodes()?.into_iter().filter_map(|node| {
        kind_of(&node).map(|kind| (node.id, kind))
    }).collect())
}

fn change<T>(
    store: &Store,
    actor: &str,
    what: &str,
    now: DateTime<Tz>,
    edit: impl FnOnce(&mut QuietConfig, &[(String, Kind)]) -> Result<T, String>,
) -> Result<T, ServiceError> {
    let result = store.transaction(|store| {
        let (revision, mut config) = match load(store) {
            Ok(value) => value,
            Err(err) => return Ok(Err(err)),
        };
        let devices = match devices(store) {
            Ok(value) => value,
            Err(err) => return Ok(Err(err)),
        };
        let before = config.clone();
        let value = match edit(&mut config, &devices) {
            Ok(value) => value,
            Err(message) => {
                let message = if message == "schedule not found" {
                    "Ese horario no existe"
                } else if message == "unknown device" {
                    "No conozco ese dispositivo"
                } else if message == "limit" {
                    "Demasiados horarios o reglas"
                } else {
                    "Horario no válido"
                };
                return Ok(Err(error("invalid", message)));
            }
        };
        if config != before {
            let Some(revision) = revision.checked_add(1) else {
                return Ok(Err(error("internal", "Revisión de no molestar agotada")));
            };
            let serialized = match serde_json::to_string(&Stored { revision, config }) {
                Ok(value) => value,
                Err(err) => return Ok(Err(error("internal", &err.to_string()))),
            };
            store.set_setting(KEY, &serialized)?;
            store.append_audit(&NewAuditEntry {
                ts: now.timestamp(), actor: actor.into(), action: "settings.quiet.set".into(),
                target_node: None, params_json: serde_json::json!({"change": what}).to_string(),
                outcome: "ok".into(),
            })?;
        }
        Ok(Ok(value))
    })?;
    result
}

pub(crate) fn set_manual(
    store: &Store, targets: &[Target], on: bool, actor: &str, now: DateTime<Tz>,
) -> Result<(), ServiceError> {
    change(store, actor, "manual", now, |config, devices| {
        if targets.is_empty() || targets.iter().any(|target| match target {
            Target::Device(id) => !devices.iter().any(|(known, _)| known == id),
            _ => false,
        }) {
            return Err("unknown device".into());
        }
        quiet::set_manual(config, targets, on, now, devices).map_err(|err| {
            if config.manual.len() + targets.len() > 50 ||
                config.skips.len() + config.schedules.len() * targets.len() > 100 {
                "limit".into()
            } else {
                err
            }
        })
    })
}

pub(crate) fn save_schedule(
    store: &Store, schedule: QuietSchedule, actor: &str, now: DateTime<Tz>,
) -> Result<String, ServiceError> {
    change(store, actor, "schedule", now, |config, devices| {
        let previous = config.schedules.iter().find(|old| old.id == schedule.id);
        if schedule.devices.iter().any(|target| match target {
            Target::Device(id) => !devices.iter().any(|(known, _)| known == id)
                && !previous.is_some_and(|old| old.devices.contains(target)),
            _ => false,
        }) {
            return Err("unknown device".into());
        }
        if schedule.id.is_empty() {
            if config.schedules.len() >= 20 {
                return Err("limit".into());
            }
            quiet::add_schedule(config, schedule, now)
        } else {
            let id = schedule.id.clone();
            quiet::update_schedule(config, &id, schedule, now)?;
            Ok(id)
        }
    })
}

pub(crate) fn remove_schedule(
    store: &Store, id: &str, actor: &str, now: DateTime<Tz>,
) -> Result<(), ServiceError> {
    change(store, actor, "remove", now, |config, _| quiet::remove_schedule(config, id, now))
}

impl From<Target> for QuietTarget {
    fn from(target: Target) -> Self {
        match target {
            Target::All => Self::All,
            Target::Device(id) => Self::Device(id),
            Target::Kind(kind) => Self::Kind(match kind {
                Kind::Terminal => QuietKind::Terminal,
                Kind::Desktop => QuietKind::Desktop,
                Kind::Phone => QuietKind::Phone,
            }),
        }
    }
}

impl TryFrom<QuietTarget> for Target {
    type Error = ServiceError;

    fn try_from(target: QuietTarget) -> Result<Self, Self::Error> {
        match target {
            QuietTarget::All => Ok(Self::All),
            QuietTarget::Device(id) => Ok(Self::Device(id)),
            QuietTarget::Kind(QuietKind::Terminal) => Ok(Self::Kind(Kind::Terminal)),
            QuietTarget::Kind(QuietKind::Desktop) => Ok(Self::Kind(Kind::Desktop)),
            QuietTarget::Kind(QuietKind::Phone) => Ok(Self::Kind(Kind::Phone)),
            _ => Err(error("invalid", "Destino no válido")),
        }
    }
}

pub(crate) fn parse_target(text: &str) -> Target {
    match text {
        "all" => Target::All,
        "terminals" => Target::Kind(Kind::Terminal),
        "computers" => Target::Kind(Kind::Desktop),
        "phones" => Target::Kind(Kind::Phone),
        _ => Target::Device(text.into()),
    }
}

pub(crate) fn snapshot(
    store: &Store, device_id: &str, kind: Kind, now: DateTime<Tz>,
) -> Result<QuietSnapshot, ServiceError> {
    snapshot_in_zone(store, device_id, kind, now, now.timezone())
}

fn snapshot_in_zone(
    store: &Store, device_id: &str, kind: Kind, now: DateTime<Tz>, zone: Tz,
) -> Result<QuietSnapshot, ServiceError> {
    let (revision, config) = load(store)?;
    let now = now.with_timezone(&zone);
    let status = quiet::status(&config, device_id, kind, now);
    let (source, schedule_name) = match status.source {
        Source::Manual => (QuietSource::Manual, None),
        Source::Schedule(name) => (QuietSource::Schedule, Some(name)),
        Source::None => (QuietSource::None, None),
    };
    let tz_posix = crate::services::time_zone::posix_rule(zone);
    if tz_posix.is_none() {
        static WARNED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<Tz>>> = std::sync::OnceLock::new();
        let mut warned = WARNED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if warned.insert(zone) { eprintln!("no POSIX rule for {zone}: install tzdata; the boards keep their present zone"); }
    }
    Ok(QuietSnapshot {
        revision,
        version: config.version,
        tz: zone.name().into(),
        tz_posix,
        schedules: config.schedules.into_iter().map(|s| QuietScheduleWire {
            id: s.id, name: s.name, days: s.days, start: s.start, end: s.end,
            devices: s.devices.into_iter().map(Into::into).collect(), enabled: s.enabled,
        }).collect(),
        manual: config.manual.into_iter().map(|r| QuietManualRule {
            target: r.target.into(), on: r.on,
        }).collect(),
        skips: config.skips.into_iter().map(|s| QuietSkip {
            target: s.target.into(), schedule_id: s.schedule_id,
            until_ms: s.until.saturating_mul(1000).max(0) as u64,
        }).collect(),
        state: QuietState {
            active: status.active, source, schedule_name,
            until_ms: status.until.map(|t| t.timestamp_millis().max(0) as u64),
        },
    })
}

pub(crate) fn broadcast(state: &mut super::serve::SharedState, now: DateTime<Tz>) {
    for control in state.7.values_mut().filter(|c| c.minor >= nova_proto::QUIET_MINOR) {
        let result = state.0.get_node(&control.id).map_err(ServiceError::from)
            .and_then(|node| {
                kind_of(&node).ok_or_else(|| error("forbidden", "Dispositivo no disponible"))
            })
            .and_then(|kind| snapshot(&state.0, &control.id, kind, now));
        match result {
            Ok(snapshot) => {
                let key = (snapshot.revision, snapshot.state.active);
                if control.quiet_last == Some(key) {
                    continue;
                }
                let event = nova_proto::Envelope::new(
                    "quiet-changed", "core", None,
                    nova_proto::Message::ControlQuietChanged(nova_proto::ControlQuietChanged {
                        snapshot,
                    }),
                );
                if control.sender.try_send(event).is_ok() {
                    control.quiet_last = Some(key);
                }
            }
            Err(err) => eprintln!("control {}: quiet snapshot: {}", control.id, err.message),
        }
    }
}

pub(crate) fn control(
    shared: &super::serve::Shared, id: &str, message: nova_proto::Message,
) -> nova_proto::ControlQuietResult {
    let result = (|| -> Result<_, ServiceError> {
        let mut guard = shared.lock()
            .map_err(|_| error("internal", "Almacenamiento no disponible"))?;
        if !guard.7.get(id).is_some_and(|c| c.minor >= nova_proto::QUIET_MINOR) {
            return Err(error("unsupported", "unsupported control operation"));
        }
        let node = guard.0.get_node(id)?;
        let kind = kind_of(&node).ok_or_else(|| error("forbidden", "Dispositivo no disponible"))?;
        let now = chrono::Utc::now().with_timezone(&crate::services::time_zone::current());
        let actor = crate::services::Actor::Control(id.into()).as_audit();
        let changed = match message {
            nova_proto::Message::ControlQuietGet(_) => false,
            nova_proto::Message::ControlQuietSetManual(request) => {
                let targets = request.targets.into_iter().map(TryInto::try_into)
                    .collect::<Result<Vec<_>, _>>()?;
                set_manual(&guard.0, &targets, request.on, &actor, now)?;
                true
            }
            nova_proto::Message::ControlQuietScheduleSave(request) => {
                if kind == Kind::Terminal {
                    return Err(error("forbidden", "Cambia los horarios desde el móvil o el PC"));
                }
                let wire = request.schedule;
                let schedule = QuietSchedule {
                    id: wire.id, name: wire.name, days: wire.days, start: wire.start,
                    end: wire.end,
                    devices: wire.devices.into_iter().map(TryInto::try_into)
                        .collect::<Result<Vec<_>, _>>()?,
                    enabled: wire.enabled,
                };
                save_schedule(&guard.0, schedule, &actor, now)?;
                true
            }
            nova_proto::Message::ControlQuietScheduleRemove(request) => {
                if kind == Kind::Terminal {
                    return Err(error("forbidden", "Cambia los horarios desde el móvil o el PC"));
                }
                remove_schedule(&guard.0, &request.id, &actor, now)?;
                true
            }
            _ => return Err(error("unsupported", "unsupported control operation")),
        };
        let result = snapshot(&guard.0, id, kind, now)?;
        if changed {
            notify_change();
            broadcast(&mut guard, now);
        }
        Ok(result)
    })();
    match result {
        Ok(snapshot) => nova_proto::ControlQuietResult {
            ok: true, snapshot: Some(snapshot), code: None, message: None,
        },
        Err(err) => nova_proto::ControlQuietResult {
            ok: false, snapshot: None, code: Some(err.code), message: Some(err.message),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::Europe::Madrid;
    use crate::storage::{NodeStatus, Role};

    fn time(day: u32) -> DateTime<Tz> {
        Madrid.with_ymd_and_hms(2027, 1, day, 1, 0, 0).unwrap()
    }

    fn store() -> Store {
        let store = Store::open_in_memory().unwrap();
        for (id, os, role, status) in [
            ("terminal", "ESP32", Role::Control, NodeStatus::Online),
            ("pc", "linux", Role::Control, NodeStatus::Offline),
            ("phone", "iOS", Role::Control, NodeStatus::Online),
            ("revoked", "android", Role::Control, NodeStatus::Revoked),
            ("node", "linux", Role::Node, NodeStatus::Online),
        ] {
            store.insert_node(&Node {
                id: id.into(), display_name: id.into(), parent_id: None, os: os.into(),
                user: "user".into(), host: "host".into(), fingerprint: id.into(), role, status,
                bound_at: 0, last_seen: None, client_version: None, inventory_json: None,
            }).unwrap();
        }
        store
    }

    fn schedule(name: &str, days: Vec<u8>, target: Target) -> QuietSchedule {
        QuietSchedule {
            id: String::new(), name: name.into(), days, start: "00:00".into(),
            end: "07:30".into(), devices: vec![target], enabled: true,
        }
    }

    #[test]
    fn reviewer_schedule_rejects_new_unknown_devices() {
        let s = store();
        let before = load(&s).unwrap();
        let err = save_schedule(&s, schedule("x", vec![1], Target::Device("missing".into())),
            "test", time(4)).unwrap_err();
        assert_eq!((err.code.as_str(), err.message.as_str()),
            ("invalid", "No conozco ese dispositivo"));
        assert_eq!(load(&s).unwrap(), before);
        let id = save_schedule(&s, schedule("x", vec![1], Target::Device("pc".into())),
            "test", time(4)).unwrap();
        let mut existing = load(&s).unwrap().1.schedules[0].clone();
        existing.devices.push(Target::Device("missing".into()));
        let before = load(&s).unwrap();
        assert!(save_schedule(&s, existing.clone(), "test", time(4)).is_err());
        assert_eq!(load(&s).unwrap(), before);
        existing.devices.pop();
        existing.name = "renamed".into();
        assert_eq!(save_schedule(&s, existing, "test", time(4)).unwrap(), id);
    }

    #[test]
    fn schedule_retains_revoked_device_only_until_removed() {
        let s = store();
        let pc = Target::Device("pc".into());
        let phone = Target::Device("phone".into());
        let mut schedule = schedule("original", vec![1], pc.clone());
        schedule.devices.push(phone.clone());
        let id = save_schedule(&s, schedule, "test", time(4)).unwrap();
        s.set_node_status("pc", NodeStatus::Revoked).unwrap();
        assert!(!devices(&s).unwrap().iter().any(|(id, _)| id == "pc"));

        let mut edited = load(&s).unwrap().1.schedules[0].clone();
        edited.name = "renamed".into();
        assert_eq!(save_schedule(&s, edited.clone(), "test", time(4)).unwrap(), id);
        assert_eq!(load(&s).unwrap().1.schedules[0].devices, vec![pc.clone(), phone.clone()]);

        let before = s.get_setting(KEY).unwrap();
        edited.devices.push(Target::Device("missing".into()));
        let err = save_schedule(&s, edited.clone(), "test", time(4)).unwrap_err();
        assert_eq!((err.code.as_str(), err.message.as_str()),
            ("invalid", "No conozco ese dispositivo"));
        assert_eq!(s.get_setting(KEY).unwrap(), before);

        edited.devices = vec![phone];
        save_schedule(&s, edited.clone(), "test", time(4)).unwrap();
        let before = s.get_setting(KEY).unwrap();
        edited.devices.push(pc);
        let err = save_schedule(&s, edited, "test", time(4)).unwrap_err();
        assert_eq!((err.code.as_str(), err.message.as_str()),
            ("invalid", "No conozco ese dispositivo"));
        assert_eq!(s.get_setting(KEY).unwrap(), before);
    }

    #[test]
    fn quiet_lookup_fails_open_for_unknown_and_corrupt_settings() {
        let s = store();
        set_manual(&s, &[Target::All], true, "test", time(4)).unwrap();
        assert!(is_quiet(&s, "terminal", time(4)));
        assert!(!is_quiet(&s, "unknown", time(4)));
        assert!(!is_quiet(&s, "revoked", time(4)));
        s.set_setting(KEY, "broken").unwrap();
        assert!(!is_quiet(&s, "terminal", time(4)));
    }

    #[test]
    fn quiet_storage_and_errors() {
        let s = store();
        assert_eq!(load(&s).unwrap().0, 0);
        assert_eq!(devices(&s).unwrap(), vec![("pc".into(), Kind::Desktop),
            ("phone".into(), Kind::Phone), ("terminal".into(), Kind::Terminal)]);
        set_manual(&s, &[Target::All], false, "test", time(4)).unwrap();
        assert_eq!(load(&s).unwrap().0, 0);
        set_manual(&s, &[Target::All], true, "test", time(4)).unwrap();
        assert_eq!(load(&s).unwrap().0, 1);
        let before = s.get_setting(KEY).unwrap();
        for targets in [vec![], vec![Target::Device("revoked".into())]] {
            let err = set_manual(&s, &targets, true, "test", time(4)).unwrap_err();
            assert_eq!((err.code.as_str(), err.message.as_str()),
                ("invalid", "No conozco ese dispositivo"));
            assert_eq!(s.get_setting(KEY).unwrap(), before);
        }
        let err = remove_schedule(&s, "missing", "test", time(4)).unwrap_err();
        assert_eq!(err.message, "Ese horario no existe");
        assert_eq!(s.get_setting(KEY).unwrap(), before);
        let err = save_schedule(&s, schedule("", vec![1], Target::All), "test", time(4))
            .unwrap_err();
        assert_eq!(err.message, "Horario no válido");
        assert_eq!(s.get_setting(KEY).unwrap(), before);
        s.set_setting(KEY, "broken").unwrap();
        let err = load(&s).unwrap_err();
        assert_eq!((err.code.as_str(), err.message.as_str()),
            ("internal", "La configuración de no molestar está dañada"));
        assert!(set_manual(&s, &[Target::All], true, "test", time(4)).is_err());
        assert_eq!(s.get_setting(KEY).unwrap().as_deref(), Some("broken"));
    }

    #[test]
    fn quiet_schedules_snapshots_and_audit() {
        let s = store();
        let pc = save_schedule(&s, schedule("private pc", vec![1, 3, 5],
            Target::Kind(Kind::Desktop)), "test", time(4)).unwrap();
        save_schedule(&s, schedule("private terminal", vec![6, 7],
            Target::Kind(Kind::Terminal)), "test", time(4)).unwrap();
        for (day, pc_on, terminal_on) in [(4, true, false), (9, false, true)] {
            assert_eq!(snapshot(&s, "pc", Kind::Desktop, time(day)).unwrap().state.active, pc_on);
            assert_eq!(snapshot(&s, "terminal", Kind::Terminal, time(day)).unwrap().state.active,
                terminal_on);
        }
        let snap = snapshot(&s, "pc", Kind::Desktop, time(4)).unwrap();
        assert_eq!(snap.tz, "Europe/Madrid");
        assert_eq!(snap.state.until_ms, Some(Madrid.with_ymd_and_hms(2027, 1, 4, 7, 30, 0)
            .unwrap().timestamp_millis() as u64));
        assert_eq!(snap.schedules[0].id, pc);
        set_manual(&s, &[Target::All], true, "test", time(4)).unwrap();
        set_manual(&s, &[Target::Device("pc".into())], false, "test", time(4)).unwrap();
        assert!(!snapshot(&s, "pc", Kind::Desktop, time(4)).unwrap().state.active);
        assert!(snapshot(&s, "terminal", Kind::Terminal, time(4)).unwrap().state.active);
        for audit in s.list_audit().unwrap() {
            assert_eq!(audit.action, "settings.quiet.set");
            assert!(!audit.params_json.contains("private"));
        }
    }

    #[test]
    fn quiet_snapshot_zone_matches_until() {
        let s = store();
        save_schedule(&s, schedule("night", vec![1], Target::All), "test", time(4)).unwrap();
        let zone = chrono_tz::America::Mexico_City;
        let now = zone.with_ymd_and_hms(2027, 1, 4, 1, 0, 0).unwrap().with_timezone(&Madrid);
        let snap = snapshot_in_zone(&s, "pc", Kind::Desktop, now, zone).unwrap();
        assert!(snap.state.active);
        assert_eq!(snap.tz, zone.name());
        assert_eq!(snap.tz_posix, crate::services::time_zone::posix_rule(zone));
        assert_eq!(snap.state.until_ms, Some(zone.with_ymd_and_hms(2027, 1, 4, 7, 30, 0).unwrap().timestamp_millis() as u64));
    }

    #[test]
    fn quiet_limit_error_preserves_setting() {
        let s = store();
        for _ in 0..20 {
            save_schedule(&s, schedule("name", vec![1], Target::All), "test", time(4)).unwrap();
        }
        let before = s.get_setting(KEY).unwrap();
        let err = save_schedule(&s, schedule("name", vec![1], Target::All), "test", time(4))
            .unwrap_err();
        assert_eq!((err.code.as_str(), err.message.as_str()),
            ("invalid", "Demasiados horarios o reglas"));
        assert_eq!(s.get_setting(KEY).unwrap(), before);
    }
}
