use nova_core::{daemon::skill_proposals::{answer, expire, is_proposal, propose, Outcome, skills::{self, Skill}}, storage::Store};
use serde_json::{json, Value};
use std::path::Path;

fn setup() -> (tempfile::TempDir, Store) { let t = tempfile::tempdir().unwrap(); std::fs::create_dir(t.path().join("brain")).unwrap(); (t, Store::open_in_memory().unwrap()) }
fn proposal(name: &str) -> Value { json!({"name":name,"description":"Cuándo usarla","instructions":"Paso uno\nPaso dos","reason":"Hace falta"}) }
fn id(db: &Store, dir: &Path, p: &Value, now: i64) -> i64 { propose(db,dir,p,now).unwrap()["attention_id"].as_i64().unwrap() }
fn skill(name: &str) -> Skill { Skill { name:name.into(),description:"Cuándo usarla".into(),instructions:"Paso uno\nPaso dos".into() } }

#[test]
fn retry_already_installed_and_damaged_proposal() {
 let (t,db)=setup(); let n=id(&db,t.path(),&proposal("uno"),1);
 skills::install(t.path(),&skill("uno")).unwrap();
 assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",2).unwrap(),Outcome::Allowed);
 assert_eq!(db.get_attention(n).unwrap().resolution.as_deref(),Some("allowed"));
 assert!(db.list_audit().unwrap().iter().any(|e| e.action == "skill.proposal_allowed" && e.actor == "control:test"));
 std::fs::create_dir_all(t.path().join("brain/skills/broken")).unwrap();
 std::fs::write(t.path().join("brain/skills/broken/SKILL.md"),"bad").unwrap();
 assert!(propose(&db,t.path(),&proposal("broken"),3).unwrap_err().to_string().contains("Hay una skill dañada con ese nombre; bórrala antes en Ajustes"));
}

#[test]
fn approval_and_rejection() {
 let (t,db)=setup(); let p=proposal("uno"); let result=propose(&db,t.path(),&p,1).unwrap(); assert_eq!(result["message"],"Pendiente de tu confirmación en la app"); let n=result["attention_id"].as_i64().unwrap(); let a=db.get_attention(n).unwrap(); assert!(is_proposal(&a.session)); assert_eq!(a.question_id.as_deref(),Some(a.session.as_str())); assert_eq!(a.kind,"needs_you"); assert_eq!(a.title,"Nova propone aprender «uno»"); assert_eq!(a.detail.as_deref(),Some("Motivo según Nova: «Hace falta»\n\nCuándo se usa: Cuándo usarla\n\nInstrucciones:\nPaso uno\nPaso dos")); assert!(skills::list(t.path()).unwrap().is_empty());
 assert!(answer(&db,t.path(),n,"Permitir","control:",2).is_err()); assert!(answer(&db,t.path(),n,"sí","control:test",2).is_err()); assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",2).unwrap(),Outcome::Allowed); assert_eq!(skills::get(t.path(),"uno").unwrap().unwrap().skill,skill("uno")); assert!(propose(&db,t.path(),&p,3).unwrap_err().to_string().contains("Nova ya tiene esa skill igual"));
 let n=id(&db,t.path(),&proposal("dos"),4); assert_eq!(answer(&db,t.path(),n,"Rechazar","control:test",5).unwrap(),Outcome::Rejected); assert!(skills::get(t.path(),"dos").unwrap().is_none());
}
#[test]
fn validation_limits_and_expiry() {
 let (t,db)=setup(); for (key,val) in [("reason",json!("")),("reason",json!("x".repeat(201))),("reason",json!("«x»")),("reason",json!("x\n")),("other",json!(true)),("name",json!("BAD"))] { let mut p=proposal("uno"); p[key]=val; assert!(propose(&db,t.path(),&p,1).is_err()); assert!(db.list_attention(true).unwrap().is_empty()); }
 let n=id(&db,t.path(),&proposal("uno"),1); assert!(propose(&db,t.path(),&proposal("uno"),1).unwrap_err().to_string().contains("Ya hay una propuesta pendiente para esa skill")); id(&db,t.path(),&proposal("dos"),1); id(&db,t.path(),&proposal("tres"),1); assert!(propose(&db,t.path(),&proposal("cuatro"),1).is_err()); assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",86401).unwrap(),Outcome::Expired); assert_eq!(expire(&db,86401).unwrap().len(),2); assert!(skills::list(t.path()).unwrap().is_empty());
}
#[test]
fn baseline_changes_and_full_details() {
 let (t,db)=setup(); let mut old=skill("uno"); old.instructions="a".repeat(skills::MAX_BYTES-skills::render(&old).len()+old.instructions.len()); skills::install(t.path(),&old).unwrap(); skills::set_enabled(t.path(),"uno",false).unwrap(); let mut new=old.clone(); new.instructions="b".repeat(old.instructions.len()); let p=json!({"name":new.name,"description":new.description,"instructions":new.instructions,"reason":"cambio"}); let n=id(&db,t.path(),&p,1); let a=db.get_attention(n).unwrap(); assert_eq!(a.title,"Nova propone cambiar la skill «uno»"); let detail=a.detail.unwrap(); assert!(detail.contains("(desactivada)")); assert!(detail.contains(&old.instructions)); assert!(detail.contains(&new.instructions)); assert!(detail.len()<=nova_proto::MAX_ATTENTION_DETAIL_BYTES);
 skills::set_enabled(t.path(),"uno",true).unwrap(); assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",2).unwrap(),Outcome::Stale); assert_eq!(skills::get(t.path(),"uno").unwrap().unwrap().skill,old);
 let n=id(&db,t.path(),&p,3); assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",4).unwrap(),Outcome::Allowed); assert_eq!(skills::get(t.path(),"uno").unwrap().unwrap().skill,new);
}
#[test]
fn fifty_skill_limit_and_failed_install_remains_pending() {
 let (t,db)=setup(); for i in 0..50 { skills::install(t.path(),&skill(&format!("s{i}"))).unwrap(); } assert!(propose(&db,t.path(),&proposal("extra"),1).is_err());
 let (t,db)=setup(); let n=id(&db,t.path(),&proposal("new"),1); std::fs::rename(t.path().join("brain"),t.path().join("brain-away")).unwrap(); assert!(answer(&db,t.path(),n,"Permitir","control:test",2).is_err()); assert!(db.get_attention(n).unwrap().resolved_at.is_none()); std::fs::rename(t.path().join("brain-away"),t.path().join("brain")).unwrap(); assert_eq!(answer(&db,t.path(),n,"Permitir","control:test",3).unwrap(),Outcome::Allowed);
}
