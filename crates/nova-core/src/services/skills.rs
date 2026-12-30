use std::{collections::BTreeMap, io, path::Path, time::UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use crate::brain_fs::BrainRoot;

pub const MAX_BYTES: usize = 7168;
const ACTIVE: &str = "skills";
const DISABLED: &str = "skills-disabled";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill { pub name: String, pub description: String, pub instructions: String }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo { #[serde(flatten)] pub skill: Skill, pub enabled: bool, pub updated_at: i64, pub damaged: bool }

pub fn normalize(mut skill: Skill) -> Skill {
    fn clean(s: &str) -> String { s.replace("\r\n", "\n").replace('\t', "    ").trim().to_owned() }
    skill.name = clean(&skill.name); skill.description = clean(&skill.description); skill.instructions = clean(&skill.instructions); skill
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with("gentle") && !name.starts_with('-') && !name.ends_with('-') && !name.contains("--") && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn check_name(name: &str) -> Result<(), String> { if valid_name(name) { Ok(()) } else { Err("Nombre de skill inválido".into()) } }

pub fn validate(skill: &Skill) -> Result<(), String> {
    check_name(&skill.name)?;
    if skill.description.is_empty() || skill.description.chars().count() > 1024 || skill.description.contains('\n') || !crate::daemon::secret_proposals::safe_text(&skill.description) { return Err("Descripción de skill inválida".into()); }
    if skill.instructions.trim().is_empty() || !skill.instructions.split('\n').all(crate::daemon::secret_proposals::safe_text) { return Err("Instrucciones de skill inválidas".into()); }
    if render(skill).len() > MAX_BYTES { return Err("La skill es demasiado grande".into()); }
    Ok(())
}

pub fn render(skill: &Skill) -> String {
    format!("---\nname: {}\ndescription: {}\nmetadata:\n  author: nova\n---\n\n{}\n", serde_json::to_string(&skill.name).expect("serialize string"), serde_json::to_string(&skill.description).expect("serialize string"), skill.instructions)
}
pub fn parse(text: &str) -> Result<Skill, String> {
    let bad = || "Formato de skill inválido".to_owned();
    let text_without_end = text.strip_suffix('\n').ok_or_else(bad)?;
    let body = text_without_end.strip_prefix("---\nname: ").ok_or_else(bad)?;
    let (name, body) = body.split_once("\ndescription: ").ok_or_else(bad)?;
    let (description, instructions) = body.split_once("\nmetadata:\n  author: nova\n---\n\n").ok_or_else(bad)?;
    let skill = Skill { name: serde_json::from_str(name).map_err(|_| bad())?, description: serde_json::from_str(description).map_err(|_| bad())?, instructions: instructions.into() };
    validate(&skill)?;
    if render(&skill) != text { return Err(bad()); }
    Ok(skill)
}
fn err(e: io::Error) -> String { format!("Error al acceder a las skills: {e}") }
fn root(state: &Path) -> io::Result<BrainRoot> { BrainRoot::open(&state.join("brain")) }
fn rel(group: &str, name: &str) -> std::path::PathBuf { Path::new(group).join(name).join("SKILL.md") }
fn read_one(root: &BrainRoot, group: &str, name: &str, enabled: bool) -> Option<SkillInfo> {
    let path = rel(group, name);
    if root.read_link(&Path::new(group).join(name)).is_ok() || root.read_link(&path).is_ok() { return None; }
    let mut file = root.open_file(&path).ok()?;
    let modified = file.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs().min(i64::MAX as u64) as i64;
    use std::io::Read;
    let mut bytes = Vec::new(); (&mut file).take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes).ok()?;
    if bytes.len() > MAX_BYTES { return None; }
    let skill = parse(std::str::from_utf8(&bytes).ok()?).ok()?;
    if skill.name != name { return None; }
    Some(SkillInfo { skill, enabled, updated_at: modified, damaged: false })
}
pub fn list(state_dir: &Path) -> Result<Vec<SkillInfo>, String> {
    let root = match root(state_dir) { Ok(r) => r, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()), Err(e) => return Err(err(e)) };
    let mut items = BTreeMap::new();
    for (group, enabled) in [(DISABLED, false), (ACTIVE, true)] {
        let names = match root.list(Path::new(group)) { Ok(n) => n, Err(e) if e.kind() == io::ErrorKind::NotFound => continue, Err(e) => return Err(err(e)) };
        for name in names { if let Some(name) = name.to_str() { if valid_name(name) {
            let dir = Path::new(group).join(name);
            let info = read_one(&root, group, name, enabled).or_else(|| {
                let present = match root.list(&dir) { Ok(entries) => entries.iter().any(|e| e == "SKILL.md"), Err(_) => root.read_link(&dir).is_ok() || root.list(&dir).is_err_and(|e| e.kind() != io::ErrorKind::NotFound) };
                present.then(|| SkillInfo { skill: Skill { name: name.into(), description: "Archivo dañado: solo se puede borrar".into(), instructions: String::new() }, enabled, updated_at: 0, damaged: true })
            });
            if let Some(info) = info { items.insert(name.to_owned(), info); }
        } } }
    }
    Ok(items.into_values().collect())
}
pub fn get(state_dir: &Path, name: &str) -> Result<Option<SkillInfo>, String> { check_name(name)?; Ok(list(state_dir)?.into_iter().find(|i| i.skill.name == name)) }
fn write_skill(root: &BrainRoot, group: &str, skill: &Skill) -> Result<(), String> {
    let group = root.private_dir(Path::new(group)).map_err(err)?;
    let dir = group.private_dir(Path::new(&skill.name)).map_err(err)?;
    dir.write_atomic(Path::new("SKILL.md"), render(skill).as_bytes(), 0o600).map_err(err)
}
#[cfg(unix)]
fn remove_dir(state: &Path, group: &str, name: &str) -> io::Result<()> {
    use rustix::fs::{self, AtFlags, Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let brain = fs::open(state.join("brain"), flags, Mode::empty())?;
    let parent = fs::openat(&brain, group, flags, Mode::empty())?;
    fs::unlinkat(&parent, name, AtFlags::REMOVEDIR).map_err(Into::into)
}
#[cfg(not(unix))]
fn remove_dir(state: &Path, group: &str, name: &str) -> io::Result<()> { std::fs::remove_dir(state.join("brain").join(group).join(name)) }
fn remove_copy(state: &Path, root: &BrainRoot, group: &str, name: &str) -> Result<(), String> {
    let dir = Path::new(group).join(name);
    if root.read_link(&dir).is_ok() { return root.remove_file(&dir).map_err(err); }
    match root.remove_file(&rel(group, name)) { Ok(()) => (), Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()), Err(e) => return Err(err(e)) }
    match remove_dir(state, group, name) { Ok(()) => Ok(()), Err(e) if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()), Err(e) => Err(err(e)) }
}
pub fn install(state_dir: &Path, skill: &Skill) -> Result<(), String> {
    validate(skill)?;
    let all = list(state_dir)?;
    if all.len() >= 50 && !all.iter().any(|i| i.skill.name == skill.name) { return Err("Hay demasiadas skills".into()); }
    let root = root(state_dir).map_err(err)?;
    write_skill(&root, ACTIVE, skill)?;
    if let Err(e) = remove_copy(state_dir, &root, DISABLED, &skill.name) { eprintln!("skill disabled copy removal failed: {e}"); }
    Ok(())
}
pub fn set_enabled(state_dir: &Path, name: &str, enabled: bool) -> Result<(), String> {
    check_name(name)?;
    let info = get(state_dir, name)?.ok_or_else(|| "No existe esa skill".to_owned())?;
    if info.damaged { return Err("La skill está dañada: solo se puede borrar".into()); }
    let root = root(state_dir).map_err(err)?;
    let (target, other) = if enabled { (ACTIVE, DISABLED) } else { (DISABLED, ACTIVE) };
    write_skill(&root, target, &info.skill)?;
    remove_copy(state_dir, &root, other, name)
}
pub fn delete(state_dir: &Path, name: &str) -> Result<(), String> {
    check_name(name)?;
    if get(state_dir, name)?.is_none() { return Err("No existe esa skill".into()); }
    let root = root(state_dir).map_err(err)?;
    remove_copy(state_dir, &root, ACTIVE, name)?;
    remove_copy(state_dir, &root, DISABLED, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn skill(name: &str) -> Skill { Skill { name: name.into(), description: "Citas \"sí\": acción".into(), instructions: "Hazlo bien".into() } }
    fn state() -> tempfile::TempDir { let t = tempfile::tempdir().unwrap(); fs::create_dir(t.path().join("brain")).unwrap(); t }

    #[test]
    fn roundtrip_normalization_and_validation() {
        let s = skill("example");
        assert_eq!(parse(&render(&s)).unwrap(), s);
        for name in ["123", "true", "null"] { let s = skill(name); assert!(render(&s).contains(&format!("name: \"{name}\"\n"))); assert_eq!(parse(&render(&s)).unwrap(), s); }
        assert!(parse(&(render(&s) + "extra")).is_err());
        let n = normalize(Skill { name: " abc ".into(), description: " x ".into(), instructions: " a\r\n\tb ".into() });
        assert_eq!(n.instructions, "a\n    b");
        for name in ["", "-x", "x-", "x--y", "gentle-one", "A", "a/b"] { assert!(validate(&skill(name)).is_err(), "{name}"); }
        let mut bad = skill("ok"); bad.description = "a\nb".into(); assert!(validate(&bad).is_err());
        bad.description = "a\u{200b}b".into(); assert!(validate(&bad).is_err());
    }

    #[test]
    fn exact_size_limit() {
        let mut s = skill("x"); s.instructions = "x".into();
        let overhead = render(&s).len() - 1;
        s.instructions = "x".repeat(MAX_BYTES - overhead);
        assert_eq!(render(&s).len(), MAX_BYTES); assert!(validate(&s).is_ok());
        s.instructions.push('x'); assert!(validate(&s).is_err());
    }

    #[test]
    fn lifecycle_and_limit() {
        let t = state(); let p = t.path();
        assert!(list(p).unwrap().is_empty());
        install(p, &skill("b")).unwrap(); install(p, &skill("a")).unwrap();
        assert_eq!(list(p).unwrap().iter().map(|x| x.skill.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        set_enabled(p, "a", false).unwrap(); set_enabled(p, "a", false).unwrap(); assert!(!get(p, "a").unwrap().unwrap().enabled);
        install(p, &skill("a")).unwrap(); assert!(get(p, "a").unwrap().unwrap().enabled);
        delete(p, "a").unwrap(); assert!(get(p, "a").unwrap().is_none());
        assert_eq!(delete(p, "a").unwrap_err(), "No existe esa skill");
        for i in 0..49 { install(p, &skill(&format!("s{i}"))).unwrap(); }
        assert_eq!(install(p, &skill("overflow")).unwrap_err(), "Hay demasiadas skills");
        install(p, &skill("b")).unwrap();
        assert!(get(p, "../bad").is_err()); assert!(set_enabled(p, "../bad", true).is_err()); assert!(delete(p, "../bad").is_err());
    }

    #[test]
    fn damaged_entries_are_visible_and_deletable() {
        let t = state(); let p = t.path();
        for (name, data) in [("bad", "bad".to_owned()), ("large", "x".repeat(MAX_BYTES + 1)), ("wrong", render(&skill("other")))] {
            let dir = p.join("brain/skills").join(name); fs::create_dir_all(&dir).unwrap(); fs::write(dir.join("SKILL.md"), data).unwrap();
            let info = get(p, name).unwrap().unwrap(); assert_eq!(info.skill.description, "Archivo dañado: solo se puede borrar"); assert!(info.skill.instructions.is_empty()); assert!(info.enabled);
            assert_eq!(set_enabled(p, name, false).unwrap_err(), "La skill está dañada: solo se puede borrar"); delete(p, name).unwrap(); assert!(get(p, name).unwrap().is_none());
        }
        fs::create_dir_all(p.join("brain/skills/empty")).unwrap(); assert!(get(p, "empty").unwrap().is_none());
        let disabled = p.join("brain/skills-disabled/winner/SKILL.md"); fs::create_dir_all(disabled.parent().unwrap()).unwrap(); fs::write(&disabled, "bad").unwrap();
        install(p, &skill("winner")).unwrap(); let info = get(p, "winner").unwrap().unwrap(); assert!(!info.damaged && info.enabled);
        fs::create_dir_all(p.join("brain/skills-disabled/failure/SKILL.md")).unwrap();
        install(p, &skill("failure")).unwrap(); assert_eq!(get(p, "failure").unwrap().unwrap().skill, skill("failure"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_confined() {
        use std::os::unix::fs::symlink;
        let t = state(); let p = t.path(); let outside = p.join("outside"); fs::create_dir(&outside).unwrap(); fs::write(outside.join("SKILL.md"), render(&skill("evil"))).unwrap();
        fs::create_dir(p.join("brain/skills")).unwrap(); symlink(&outside, p.join("brain/skills/evil")).unwrap();
        assert!(get(p, "evil").unwrap().unwrap().damaged); assert!(install(p, &skill("evil")).is_err()); delete(p, "evil").unwrap();
        assert_eq!(fs::read_to_string(outside.join("SKILL.md")).unwrap(), render(&skill("evil")));
        fs::create_dir(p.join("brain/skills/linkfile")).unwrap(); symlink(outside.join("SKILL.md"), p.join("brain/skills/linkfile/SKILL.md")).unwrap();
        assert!(get(p, "linkfile").unwrap().unwrap().damaged);
        delete(p, "linkfile").unwrap();
        assert_eq!(fs::read_to_string(outside.join("SKILL.md")).unwrap(), render(&skill("evil")));
    }
}
