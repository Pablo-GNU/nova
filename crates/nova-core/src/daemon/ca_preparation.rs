//! Prepare a successor without changing the current certificate authority.
use std::{fs, path::Path, time::Duration};

use nova_pki::Ca;

use super::init::Error;
use crate::storage::{Attention, NewAuditEntry, Store};

const PREPARE_BEFORE: i64 = 3 * 365 * 86_400;

pub(super) fn decide(not_after: i64, now: i64, clock_ok: bool, has_next: bool) -> bool {
    clock_ok && !has_next && not_after.saturating_sub(now) <= PREPARE_BEFORE
}

#[derive(Default)]
pub(super) struct DueGate {
    first: Option<(i64, Duration)>,
    last: Option<(i64, Duration)>,
}

impl DueGate {
    pub(super) fn check(&mut self, due: bool, wall: i64, monotonic: Duration) -> bool {
        if !due {
            if self.first.is_some() { eprintln!("CA preparation wait reset: not due or clock invalid"); }
            self.first = None;
            self.last = None;
            return false;
        }
        if let Some((last_wall, last_mono)) = self.last {
            let wall_step = wall.checked_sub(last_wall).filter(|delta| *delta >= 0);
            let mono_step = monotonic.checked_sub(last_mono);
            if !matches!((wall_step, mono_step), (Some(w), Some(m))
                if w as u64 <= m.as_secs().saturating_add(3600))
            {
                let kind = if wall_step.is_none() { "wall clock reversed" }
                    else if mono_step.is_none() { "monotonic clock reversed" }
                    else { "wall clock advanced too far" };
                eprintln!("CA preparation wait reset: {kind}");
                self.first = None;
                self.last = None;
                return false;
            }
        }
        self.last = Some((wall, monotonic));
        let Some((first_wall, first_mono)) = self.first else {
            self.first = Some((wall, monotonic));
            return false;
        };
        let Some(wall_delta) = wall.checked_sub(first_wall).filter(|delta| *delta >= 0) else {
            self.first = None;
            self.last = None;
            return false;
        };
        let Some(mono_delta) = monotonic.checked_sub(first_mono) else {
            self.first = None;
            self.last = None;
            return false;
        };
        if wall_delta as u64 > mono_delta.as_secs().saturating_add(3600) {
            self.first = None;
            self.last = None;
            return false;
        }
        wall_delta >= 86_400 && mono_delta >= Duration::from_secs(86_400)
    }
}

#[cfg(test)]
fn prepare(dir: &Path, now: i64, clock_ok: bool) -> Result<Option<(Ca, bool)>, Error> {
    prepare_with_gate(dir, now, clock_ok, true)
}

pub(super) fn prepare_with_gate(
    dir: &Path, now: i64, clock_ok: bool, may_create: bool,
) -> Result<Option<(Ca, bool)>, Error> {
    let _lock = super::server_cert::lock(dir, false)?;
    let ca_dir = dir.join("ca");
    let current = Ca::load(&ca_dir)?;
    let (not_before, not_after) = nova_pki::cert_validity(current.cert_der())?;
    let due = decide(not_after, now, clock_ok && now >= not_before && now < not_after, false);
    let next_dir = ca_dir.join("next");
    match fs::symlink_metadata(&next_dir) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return Err(nova_pki::Error::InvalidMaterial(
                "next CA is not a directory".into(),
            ).into());
        }
        Ok(_) => {
            let load_error = match Ca::load_next(&ca_dir) {
                Ok(next) => {
                    let (not_before, _) = nova_pki::cert_validity(next.cert_der())?;
                    if !clock_ok || not_before <= now.saturating_add(86_400) {
                        recover_records(dir, &next_dir, now, Some(&next))?;
                        if clock_ok {
                            return Ok(Some((next, false)));
                        }
                        return Ok(None);
                    }
                    nova_pki::Error::InvalidMaterial("future next CA".into())
                }
                Err(error) => error,
            };
            let key = next_dir.join("ca.key");
            let cert = next_dir.join("ca.crt");
            let exists = |path: &Path| -> Result<bool, std::io::Error> {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.file_type().is_file() => Ok(true),
                    Ok(_) => Err(std::io::Error::other("invalid next CA file type")),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            };
            let has_key = exists(&key)?;
            let has_cert = exists(&cert)?;
            let incomplete = matches!(
                &load_error,
                nova_pki::Error::IncompleteCa(_) | nova_pki::Error::InvalidMaterial(_)
            ) || matches!(
                &load_error,
                nova_pki::Error::Io(error)
                    if matches!(error.kind(), std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::InvalidData)
            );
            if !incomplete {
                return Err(load_error.into());
            }
            let kind = match &load_error {
                nova_pki::Error::Io(error) => format!("{:?}", error.kind()),
                nova_pki::Error::IncompleteCa(_) => "IncompleteCa".into(),
                _ => "InvalidMaterial".into(),
            };
            if has_key {
                quarantine(&key, now)?;
            }
            if has_cert {
                quarantine(&cert, now)?;
            }
            if has_key || has_cert {
                eprintln!("next CA quarantined: {kind}");
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    recover_records(dir, &next_dir, now, None)?;
    if !due || !may_create {
        return Ok(None);
    }
    let next = Ca::generate_next(now, &current)?;
    next.save_next(&ca_dir)?;
    Ok(Some((next, true)))
}

fn recover_records(
    dir: &Path, next_dir: &Path, now: i64, current: Option<&Ca>,
) -> Result<(), Error> {
    let entries = match fs::read_dir(next_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if (name.starts_with("ca.key.damaged-") || name.starts_with("ca.crt.damaged-"))
            && entry.file_type()?.is_file()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    if names.is_empty() {
        return Ok(());
    }
    let store = Store::open(dir.join("core.db"))?;
    let fingerprint = current.map(|ca| nova_pki::sha384_hex(ca.cert_der()));
    store.transaction(|store| {
        let mut query = store.conn.prepare(
            "SELECT DISTINCT fingerprint FROM trust_confirmations \
             WHERE ?1 IS NULL OR fingerprint <> ?1 ORDER BY fingerprint",
        )?;
        let missing = query.query_map([&fingerprint], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for name in &names {
            let params = serde_json::json!({"file": name}).to_string();
            if store.has_audit("ca.next.quarantined", &params)? {
                continue;
            }
            store.append_audit(&NewAuditEntry {
                ts: now, actor: "core".into(), action: "ca.next.quarantined".into(),
                target_node: None, params_json: params, outcome: "ok".into(),
            })?;
        }
        for lost in missing {
            let session = format!("nova.ca.rotation:{lost}");
            let recorded: bool = store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM attention \
                 WHERE node='core' AND session=?1 AND kind='notice')",
                [&session], |row| row.get(0),
            )?;
            if !recorded {
                let text = "El certificado principal nuevo se ha estropeado. Estoy preparando \
                    otro y los equipos lo recibirán solos.";
                store.upsert_attention(&Attention { question: None,
                    id: 0, node: "core".into(), session, kind: "notice".into(),
                    title: text.into(), cwd: String::new(), detail: None,
                    question_id: None, options: None, since: now, created_at: now,
                    updated_at: now, resolved_at: None, resolution: None,
                })?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

fn quarantine(path: &Path, now: i64) -> Result<(), Error> {
    let name = path.file_name().ok_or_else(|| std::io::Error::other("missing filename"))?;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("missing directory"))?;
    let base = format!("{}.damaged-{now}", name.to_string_lossy());
    let mut counter = 0u64;
    loop {
        let suffix = if counter == 0 { base.clone() } else { format!("{base}-{counter}") };
        let target = dir.join(suffix);
        match fs::symlink_metadata(&target) {
            Ok(_) => counter = counter.checked_add(1)
                .ok_or_else(|| std::io::Error::other("quarantine names exhausted"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::rename(path, target)?;
                fs::File::open(dir)?.sync_all()?;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_confirmed_incidents_have_distinct_notices() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let at = expiry - PREPARE_BEFORE;
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&crate::storage::Node {
            id: "maple".into(), display_name: "Maple".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "fingerprint".into(), role: crate::storage::Role::Node,
            status: crate::storage::NodeStatus::Offline, bound_at: now,
            last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        let first = Ca::generate_next(at, &current).unwrap();
        first.save_next(&ca_dir).unwrap();
        store.confirm_trust("maple", &nova_pki::sha384_hex(first.cert_der()), at).unwrap();
        fs::write(ca_dir.join("next/ca.key"), b"damaged A").unwrap();
        let second = prepare(&dir, at, true).unwrap().unwrap().0;
        let notices = store.list_attention(false).unwrap();
        assert_eq!(notices.len(), 1);
        prepare(&dir, at, true).unwrap();
        assert_eq!(store.list_attention(false).unwrap().len(), 1);
        store.resolve_attention(notices[0].id, "cleared", at).unwrap();
        store.confirm_trust("maple", &nova_pki::sha384_hex(second.cert_der()), at + 1).unwrap();
        fs::write(ca_dir.join("next/ca.key"), b"damaged B").unwrap();
        let third = prepare(&dir, at + 1, true).unwrap().unwrap().0;
        assert_eq!(store.list_attention(false).unwrap().len(), 2);
        assert_eq!(notices[0].title,
            "El certificado principal nuevo se ha estropeado. Estoy preparando otro y \
             los equipos lo recibirán solos.");
        prepare(&dir, at + 1, true).unwrap();
        assert_eq!(store.list_attention(false).unwrap().len(), 2);
        store.confirm_trust("maple", &nova_pki::sha384_hex(third.cert_der()), at + 2).unwrap();
        fs::write(ca_dir.join("next/ca.key"), b"damaged C").unwrap();
        prepare(&dir, at + 2, true).unwrap();
        assert_eq!(store.list_attention(false).unwrap().len(), 3);
    }

    #[test]
    fn quarantine_outside_window_and_recover_missing_records() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let next = dir.join("ca/next");
        fs::create_dir(&next).unwrap();
        fs::write(next.join("ca.key"), b"damaged").unwrap();
        assert!(prepare_with_gate(&dir, now, true, false).unwrap().is_none());
        let quarantined = next.join(format!("ca.key.damaged-{now}"));
        assert_eq!(fs::read(&quarantined).unwrap(), b"damaged");
        let store = Store::open(dir.join("core.db")).unwrap();
        let count = || store.list_audit().unwrap().iter()
            .filter(|entry| entry.action == "ca.next.quarantined").count();
        assert_eq!(count(), 1);
        fs::write(next.join(format!("ca.crt.damaged-{now}")), b"crash artifact").unwrap();
        assert!(prepare_with_gate(&dir, now, true, false).unwrap().is_none());
        assert_eq!(count(), 2);
        assert!(prepare_with_gate(&dir, now, true, false).unwrap().is_none());
        assert_eq!(count(), 2);
        assert!(!next.join("ca.key").exists());
    }

    #[test]
    fn future_successor_is_quarantined_outside_window() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let future = Ca::generate_next(now + 2 * 86_400, &current).unwrap();
        future.save_next(&ca_dir).unwrap();
        assert!(prepare_with_gate(&dir, now, true, false).unwrap().is_none());
        assert!(Ca::load_next(&ca_dir).is_err());
        assert!(ca_dir.join(format!("next/ca.key.damaged-{now}")).exists());
        assert!(ca_dir.join(format!("next/ca.crt.damaged-{now}")).exists());
        let store = Store::open(dir.join("core.db")).unwrap();
        assert_eq!(store.list_audit().unwrap().iter()
            .filter(|entry| entry.action == "ca.next.quarantined").count(), 2);
    }

    #[test]
    fn recovers_each_quarantine_crash_point_without_duplicates() {
        for stage in 0..3 {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("core");
            let now = 1_800_000_000;
            super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
            let ca_dir = dir.join("ca");
            let current = Ca::load(&ca_dir).unwrap();
            let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
            let at = expiry - PREPARE_BEFORE;
            let next = ca_dir.join("next");
            fs::create_dir(&next).unwrap();
            let name = format!("ca.key.damaged-{at}");
            fs::write(next.join(&name), b"preserved").unwrap();
            let store = Store::open(dir.join("core.db")).unwrap();
            store.insert_node(&crate::storage::Node {
                id: "maple".into(), display_name: "Maple".into(), parent_id: None,
                os: "linux".into(), user: "user".into(), host: "host".into(),
                fingerprint: "fingerprint".into(), role: crate::storage::Role::Node,
                status: crate::storage::NodeStatus::Offline, bound_at: now,
                last_seen: None, client_version: None, inventory_json: None,
            }).unwrap();
            store.confirm_trust("maple", "old-fingerprint", at).unwrap();
            if stage >= 1 {
                store.append_audit(&NewAuditEntry {
                    ts: at, actor: "core".into(), action: "ca.next.quarantined".into(),
                    target_node: None,
                    params_json: serde_json::json!({"file": name}).to_string(),
                    outcome: "ok".into(),
                }).unwrap();
            }
            let existing = if stage == 2 {
                let ca = Ca::generate_next(at, &current).unwrap();
                ca.save_next(&ca_dir).unwrap();
                Some(ca)
            } else {
                None
            };
            let recovered = prepare_with_gate(&dir, at, true, true).unwrap().unwrap().0;
            if let Some(existing) = existing {
                assert_eq!(recovered.cert_der(), existing.cert_der());
            }
            prepare_with_gate(&dir, at, true, true).unwrap();
            let audits = store.list_audit().unwrap();
            assert_eq!(audits.iter().filter(|e| e.action == "ca.next.quarantined").count(), 1);
            assert_eq!(store.list_attention(false).unwrap().len(), 1);
            assert_eq!(fs::read(next.join(&name)).unwrap(), b"preserved");
        }
    }

    #[test]
    fn due_gate_requires_both_clocks_and_resets_on_jumps() {
        let mut gate = DueGate::default();
        let base = 1_800_000_000;
        assert!(!gate.check(true, base, Duration::ZERO));
        assert!(!gate.check(true, base + 86_400, Duration::from_secs(86_399)));
        assert!(gate.check(true, base + 86_400, Duration::from_secs(86_400)));
        assert!(!gate.check(false, base + 86_400, Duration::from_secs(86_400)));
        assert!(!gate.check(true, base, Duration::ZERO));
        assert!(!gate.check(true, base + 8 * 365 * 86_400, Duration::from_secs(7200)));
        assert!(!gate.check(true, base + 7200, Duration::from_secs(7200)));
        assert!(!gate.check(true, base + 7100, Duration::from_secs(7300)));
        assert!(!gate.check(true, base + 7300, Duration::from_secs(7400)));
        assert!(gate.check(true, base + 93_700, Duration::from_secs(93_800)));
    }

    #[test]
    fn damaged_files_are_quarantined_without_changing_contents() {
        for (key, cert) in [(true, false), (false, true), (true, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("core");
            let now = 1_800_000_000;
            super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
            let ca_dir = dir.join("ca");
            let current = Ca::load(&ca_dir).unwrap();
            let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
            let at = expiry - PREPARE_BEFORE;
            let next = ca_dir.join("next");
            fs::create_dir(&next).unwrap();
            if key {
                fs::write(next.join("ca.key"), b"damaged key").unwrap();
            }
            if cert {
                fs::write(next.join("ca.crt"), b"damaged certificate").unwrap();
            }
            prepare(&dir, at, true).unwrap();
            if key {
                assert_eq!(fs::read(next.join(format!("ca.key.damaged-{at}"))).unwrap(),
                    b"damaged key");
            }
            if cert {
                assert_eq!(fs::read(next.join(format!("ca.crt.damaged-{at}"))).unwrap(),
                    b"damaged certificate");
            }
            assert_eq!(Ca::load(&ca_dir).unwrap().cert_der(), current.cert_der());
            assert!(Ca::load_next(&ca_dir).is_ok());
            let store = Store::open(dir.join("core.db")).unwrap();
            assert_eq!(store.list_audit().unwrap().iter()
                .filter(|entry| entry.action == "ca.next.quarantined").count(),
                usize::from(key) + usize::from(cert));
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directory_preserves_damaged_files() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().as_raw() == 0 {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let current = Ca::load(&dir.join("ca")).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let next = dir.join("ca/next");
        fs::create_dir(&next).unwrap();
        fs::write(next.join("ca.key"), b"damaged key").unwrap();
        fs::write(next.join("ca.crt"), b"damaged cert").unwrap();
        fs::set_permissions(&next, fs::Permissions::from_mode(0o500)).unwrap();
        let result = prepare(&dir, expiry - PREPARE_BEFORE, true);
        fs::set_permissions(&next, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(next.join("ca.key")).unwrap(), b"damaged key");
        assert_eq!(fs::read(next.join("ca.crt")).unwrap(), b"damaged cert");
    }

    #[test]
    fn future_successor_is_not_offered_and_is_quarantined() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let at = expiry - PREPARE_BEFORE;
        let future = Ca::generate_next(at + 2 * 86_400, &current).unwrap();
        future.save_next(&ca_dir).unwrap();
        let node = crate::storage::Node {
            id: "magnet".into(), display_name: "Magnet".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "fingerprint".into(), role: crate::storage::Role::Node,
            status: crate::storage::NodeStatus::Offline, bound_at: now,
            last_seen: None, client_version: None, inventory_json: None,
        };
        let trust = super::super::trust::TrustState::load(&dir, &current, at);
        assert!(trust.offer_for(17, &node).is_none());
        assert!(prepare_with_gate(&dir, at, true, false).unwrap().is_none());
        let next = prepare_with_gate(&dir, at, true, true).unwrap().unwrap().0;
        assert_ne!(next.cert_der(), future.cert_der());
        assert!(ca_dir.join(format!("next/ca.key.damaged-{at}")).exists());
        assert!(ca_dir.join(format!("next/ca.crt.damaged-{at}")).exists());
    }

    #[test]
    fn quarantines_both_files_when_one_is_damaged() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let at = expiry - PREPARE_BEFORE;
        let previous = Ca::generate_next(at, &current).unwrap();
        previous.save_next(&ca_dir).unwrap();
        let store = Store::open(dir.join("core.db")).unwrap();
        store.insert_node(&crate::storage::Node {
            id: "maple".into(), display_name: "Maple".into(), parent_id: None,
            os: "linux".into(), user: "user".into(), host: "host".into(),
            fingerprint: "fingerprint".into(), role: crate::storage::Role::Node,
            status: crate::storage::NodeStatus::Offline, bound_at: now,
            last_seen: None, client_version: None, inventory_json: None,
        }).unwrap();
        store.confirm_trust("maple", &nova_pki::sha384_hex(previous.cert_der()), at).unwrap();
        let next_dir = ca_dir.join("next");
        let certificate = fs::read(next_dir.join("ca.crt")).unwrap();
        fs::write(next_dir.join("ca.key"), b"damaged key").unwrap();
        prepare(&dir, at, true).unwrap();
        assert_eq!(fs::read(next_dir.join(format!("ca.key.damaged-{at}"))).unwrap(),
            b"damaged key");
        assert_eq!(fs::read(next_dir.join(format!("ca.crt.damaged-{at}"))).unwrap(),
            certificate);
        assert_ne!(Ca::load_next(&ca_dir).unwrap().cert_der(), previous.cert_der());
        let notices = store.list_attention(false).unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].title,
            "El certificado principal nuevo se ha estropeado. Estoy preparando otro y \
             los equipos lo recibirán solos.");
    }

    #[test]
    fn concurrent_and_incomplete_preparations() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = 1_800_000_000;
        super::super::init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let ca_dir = dir.join("ca");
        let current = Ca::load(&ca_dir).unwrap();
        let (_, expiry) = nova_pki::cert_validity(current.cert_der()).unwrap();
        let at = expiry - PREPARE_BEFORE;
        fs::create_dir(ca_dir.join("next")).unwrap();
        fs::write(ca_dir.join("next/ca.key"), b"incomplete").unwrap();
        assert!(Ca::load_next(&ca_dir).is_err());
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| prepare(&dir, at, true));
            let second = scope.spawn(|| prepare(&dir, at, true));
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|result| {
            matches!(result, Ok(Some((_, true))))
        }).count(), 1);
        let next = Ca::load_next(&ca_dir).unwrap();
        for result in results {
            match result {
                Ok(Some((loaded, _))) => assert_eq!(loaded.cert_der(), next.cert_der()),
                Err(Error::RenewalBusy) => (),
                _ => panic!("unexpected preparation result"),
            }
        }
        assert_eq!(Ca::load(&ca_dir).unwrap().cert_der(), current.cert_der());
        assert!(!prepare(&dir, at, true).unwrap().unwrap().1);
    }

    #[test]
    fn wrong_clock_does_not_create() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        super::super::init::init(&dir, &["127.0.0.1".into()], 1_800_000_000).unwrap();
        assert!(prepare(&dir, i64::MAX, false).unwrap().is_none());
        assert!(!dir.join("ca/next").exists());
    }

    #[test]
    fn threshold_and_guards() {
        let expiry = 2_000_000_000;
        assert!(!decide(expiry, expiry - PREPARE_BEFORE - 86_400, true, false));
        assert!(decide(expiry, expiry - PREPARE_BEFORE, true, false));
        assert!(!decide(expiry, expiry - PREPARE_BEFORE, false, false));
        assert!(!decide(expiry, expiry - PREPARE_BEFORE, true, true));
    }
}
