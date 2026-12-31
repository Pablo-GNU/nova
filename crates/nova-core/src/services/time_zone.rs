use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, sync::RwLock};

static CURRENT: RwLock<Tz> = RwLock::new(chrono_tz::Europe::Madrid);

pub fn parse(name: &str) -> Result<Tz, String> {
    name.parse().map_err(|_| "Zona horaria no válida".to_owned())
}
pub fn current() -> Tz { *CURRENT.read().unwrap_or_else(|e| e.into_inner()) }
pub fn set(zone: Tz) { *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = zone; }

#[cfg(not(test))]
pub fn server_zone() -> Option<Tz> { server_zone_at(Path::new("/")) }
#[cfg(test)]
pub fn server_zone() -> Option<Tz> { None }
fn server_zone_at(root: &Path) -> Option<Tz> {
    let localtime = || {
        let target = fs::read_link(root.join("etc/localtime")).ok()?;
        let components: Vec<_> = target.components().collect();
        let index = components.iter().rposition(|c| c.as_os_str() == "zoneinfo")?;
        let name = components[index + 1..].iter().map(|c| c.as_os_str().to_str()).collect::<Option<Vec<_>>>()?.join("/");
        parse(&name).ok()
    };
    localtime().or_else(|| fs::read_to_string(root.join("etc/timezone")).ok()
        .and_then(|s| s.lines().next().and_then(|line| parse(line).ok())))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source { Manual, Location, Server, Default }

pub fn resolve(state_dir: &Path) -> (Tz, Source) {
    resolve_with_server(state_dir, server_zone())
}
#[cfg(test)]
fn resolve_at(state_dir: &Path, root: &Path) -> (Tz, Source) {
    resolve_with_server(state_dir, server_zone_at(root))
}
fn resolve_with_server(state_dir: &Path, server: Option<Tz>) -> (Tz, Source) {
    if let Ok(Some(zone)) = super::settings::get_time_zone(state_dir) { return (zone, Source::Manual); }
    if super::settings::get_location(state_dir).ok().flatten().is_some() {
        match super::settings::cached_location_answer(state_dir) {
            Some(Some(zone)) => return (zone, Source::Location),
            Some(None) => {},
            None => {
                let previous = super::settings::location_zone_cache(state_dir).and_then(|(_, zone)| zone);
                if let Ok(Some(zone)) = super::settings::get_last_time_zone(state_dir) {
                    let source = if previous == Some(zone) { Source::Location } else if server == Some(zone) { Source::Server } else { Source::Default };
                    return (zone, source);
                }
                return previous.map(|zone| (zone, Source::Location))
                    .or_else(|| server.filter(|zone| {
                        let name = zone.name().strip_prefix("Etc/").unwrap_or(zone.name());
                        !matches!(name, "UTC" | "UCT" | "Zulu" | "Universal" | "GMT" | "Greenwich" | "GMT0" | "GMT+0" | "GMT-0")
                    }).map(|zone| (zone, Source::Server)))
                    .unwrap_or((chrono_tz::Europe::Madrid, Source::Default));
            },
        }
    }
    if let Some(zone) = server { return (zone, Source::Server); }
    (chrono_tz::Europe::Madrid, Source::Default)
}

pub fn posix_rule(zone: Tz) -> Option<String> { posix_rule_at(zone, Path::new("/usr/share/zoneinfo")) }
fn posix_rule_at(zone: Tz, directory: &Path) -> Option<String> {
    let data = fs::read(directory.join(zone.name())).ok()?;
    if data.len() < 5 || &data[..4] != b"TZif" || !matches!(data[4], b'2' | b'3' | b'4') || data.last() != Some(&b'\n') { return None; }
    let end = data.len() - 1;
    let start = data[..end].iter().rposition(|b| *b == b'\n')? + 1;
    let rule = &data[start..end];
    if rule.is_empty() || rule.len() > 48 || !rule.iter().all(|b| (0x20..=0x7e).contains(b)) { return None; }
    String::from_utf8(rule.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_zone_parse_resolve_and_footer() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert_eq!(parse("Europe/Madrid"), Ok(chrono_tz::Europe::Madrid));
        assert_eq!(parse(" europe/madrid"), Err("Zona horaria no válida".into()));
        assert_eq!(resolve_at(root, root), (chrono_tz::Europe::Madrid, Source::Default));
        fs::create_dir(root.join("etc")).unwrap();
        fs::write(root.join("etc/timezone"), "America/Mexico_City\nignored\n").unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::America::Mexico_City, Source::Server));
        super::super::settings::set_location(root, "Ejemplo").unwrap();
        super::super::settings::set_location_zone(root, "Ejemplo", chrono_tz::UTC).unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::UTC, Source::Location));
        super::super::settings::set_time_zone(root, Some("Europe/Madrid")).unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::Europe::Madrid, Source::Manual));
        assert_eq!(serde_json::to_string(&Source::Location).unwrap(), "\"location\"");
        let dir = root.join("zones/Europe"); fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Madrid");
        for (contents, expected) in [(b"TZif2data\nCET-1\n".as_slice(), Some("CET-1")), (b"TZif\0data\nCET-1\n", None), (b"TZif2data\n\n", None), (b"TZif2data\nCET\x01\n", None), (b"TZif2data\nCET", None)] {
            fs::write(&file, contents).unwrap();
            assert_eq!(posix_rule_at(chrono_tz::Europe::Madrid, &root.join("zones")).as_deref(), expected);
        }
        fs::write(&file, format!("TZif2data\n{}\n", "a".repeat(49))).unwrap();
        assert_eq!(posix_rule_at(chrono_tz::Europe::Madrid, &root.join("zones")), None);
    }
    #[test]
    fn time_zone_pending_location_keeps_previous_zone() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("etc")).unwrap();
        fs::write(root.join("etc/timezone"), "America/Mexico_City\n").unwrap();
        super::super::settings::set_location(root, "Ejemplo").unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::America::Mexico_City, Source::Server));
        fs::write(root.join("etc/timezone"), "Etc/GMT+5").unwrap();
        assert_eq!(resolve_at(root, root), (parse("Etc/GMT+5").unwrap(), Source::Server));
        for name in ["UTC", "Etc/UTC", "UCT", "Zulu", "Universal", "GMT", "Greenwich", "GMT0", "GMT+0", "GMT-0", "Etc/Greenwich", "Etc/GMT0", "Etc/GMT+0", "Etc/GMT-0"] {
            fs::write(root.join("etc/timezone"), name).unwrap();
            assert_eq!(resolve_at(root, root), (chrono_tz::Europe::Madrid, Source::Default), "{name}");
        }
        fs::write(root.join("etc/timezone"), "UTC\n").unwrap();
        super::super::settings::set_last_time_zone(root, chrono_tz::UTC).unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::UTC, Source::Server));
        super::super::settings::set_location_zone(root, "Ejemplo", chrono_tz::America::Mexico_City).unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::America::Mexico_City, Source::Location));
        super::super::settings::set_last_time_zone(root, chrono_tz::America::Mexico_City).unwrap();
        super::super::settings::set_location(root, "Otro Ejemplo").unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::America::Mexico_City, Source::Location));
        fs::write(root.join("etc/timezone"), "Europe/Lisbon\n").unwrap();
        assert_eq!(resolve_at(root, root), (chrono_tz::America::Mexico_City, Source::Location));
        fs::write(root.join("etc/timezone"), "UTC\n").unwrap();
        super::super::settings::set_location_zone(root, "Otro Ejemplo", None).unwrap();
        assert_eq!(super::super::settings::cached_location_answer(root), Some(None));
        assert_eq!(resolve_at(root, root), (chrono_tz::UTC, Source::Server));
    }
    #[cfg(unix)]
    #[test]
    fn time_zone_server_symlink_fallback() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap(); fs::create_dir(tmp.path().join("etc")).unwrap();
        fs::write(tmp.path().join("etc/timezone"), "America/Mexico_City\n").unwrap();
        symlink("/usr/share/zoneinfo/Europe/Madrid", tmp.path().join("etc/localtime")).unwrap();
        assert_eq!(server_zone_at(tmp.path()), Some(chrono_tz::Europe::Madrid));
        let fallback = tempfile::tempdir().unwrap();
        fs::create_dir(fallback.path().join("etc")).unwrap();
        fs::write(fallback.path().join("etc/timezone"), "America/Mexico_City\n").unwrap();
        assert_eq!(server_zone_at(fallback.path()), Some(chrono_tz::America::Mexico_City));
    }
    #[test]
    fn time_zone_system_footers() {
        if Path::new("/usr/share/zoneinfo/Europe/Madrid").exists() {
            assert_eq!(posix_rule(chrono_tz::Europe::Madrid).as_deref(), Some("CET-1CEST,M3.5.0,M10.5.0/3"));
        }
        if Path::new("/usr/share/zoneinfo/America/Mexico_City").exists() {
            assert_eq!(posix_rule(chrono_tz::America::Mexico_City).as_deref(), Some("CST6"));
        }
    }
}
