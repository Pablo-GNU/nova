use std::collections::BTreeMap;
use nova_core::secret_store::{Destination, SecretStore};
use nova_core::storage::{McpInput, McpStore, Store};

fn remote(value:&str) -> McpInput {
    McpInput { id:"one".into(), name:"one".into(), kind:"remote".into(), description:String::new(), enabled:true, command:None, args:vec![], url:Some("https://example.com/mcp".into()), env:BTreeMap::new(), headers:BTreeMap::from([("Authorization".into(),Some(value.into()))]), network:true, binds:vec![], created_at:1, updated_at:1 }
}
fn local(value:&str) -> McpInput {
    let mut i=remote(""); i.kind="local".into(); i.command=Some("tool".into()); i.url=None; i.headers.clear(); i.env.insert("TOKEN".into(),Some(value.into())); i
}
fn create(vault:&SecretStore<'_>,name:&str,value:&str) { vault.create(name,value,vec![Destination::parse("https://example.com").unwrap()],"test",1).unwrap(); }
fn error(result:Result<nova_core::storage::McpServer,String>)->String { result.expect_err("expected error") }
fn resolve_error(store:&McpStore<'_>)->String { store.resolved("one").err().expect("expected error") }

#[test]
fn whole_and_embedded_references() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value");
    let mut i=remote("${secret:TOKEN}"); store.create(&i).unwrap(); let r=store.resolved("one").unwrap(); assert_eq!(r.headers["Authorization"],"private-value"); assert_eq!(r.used_secrets,["TOKEN"]); assert_eq!(r.secret_values,["private-value"]);
    i.headers.insert("Authorization".into(),Some("prefix-${secret:TOKEN}-suffix".into())); store.update(&i).unwrap(); assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"prefix-private-value-suffix");
}
#[test]
fn two_references_and_unique_sorted_metadata() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"A","first"); create(&vault,"B","second");
    store.create(&remote("${secret:B}-${secret:A}-${secret:B}")).unwrap(); let r=store.resolved("one").unwrap(); assert_eq!(r.headers["Authorization"],"second-first-second"); assert_eq!(r.used_secrets,["A","B"]); assert_eq!(r.secret_values,["first","second"]); assert_eq!(r.server.headers[0].refs,["A","B"]);
}
#[test]
fn inserted_reference_text_is_literal() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","${secret:OTHER}");
    store.create(&remote("x${secret:TOKEN}y")).unwrap(); assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"x${secret:OTHER}y");
}
#[test]
fn forbidden_expansions_and_commands() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    for mut i in [local("safe"),remote("safe"),local("${bad}"),local("!bad")] {
        match i.env.get("TOKEN").and_then(|v|v.as_deref()) { Some("${bad}" | "!bad")=>{}, _ if i.kind=="remote"=>i.url=Some("https://example.com/${secret:TOKEN}".into()), _ if i.args.is_empty() && i.command.as_deref()==Some("tool")=>i.args.push("${secret:TOKEN}".into()), _=>unreachable!() }
        assert!(store.create(&i).is_err()); assert!(store.list().unwrap().is_empty());
    }
    let mut i=local("safe"); i.command=Some("${secret:TOKEN}".into()); assert!(store.create(&i).is_err()); assert!(store.list().unwrap().is_empty());
}
#[test]
fn unknown_secret_refused_without_write() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    assert_eq!(error(store.create(&remote("${secret:MISSING}"))),"El secreto MISSING no existe"); assert!(store.list().unwrap().is_empty());
}
#[test]
fn approval_checked_on_create_update_and_use() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value");
    let mut i=remote("${secret:TOKEN}"); i.url=Some("https://other.example/mcp".into()); assert_eq!(error(store.create(&i)),"El secreto TOKEN no está aprobado para https://other.example:443"); assert!(store.list().unwrap().is_empty());
    i.url=Some("https://example.com/mcp".into()); store.create(&i).unwrap(); let before=serde_json::to_value(store.get("one").unwrap()).unwrap(); i.url=Some("https://other.example/mcp".into()); i.headers.clear(); assert_eq!(error(store.update(&i)),"El secreto TOKEN no está aprobado para https://other.example:443"); assert_eq!(serde_json::to_value(store.get("one").unwrap()).unwrap(),before);
    vault.update("TOKEN",None,Some(vec![]),"test",2).unwrap(); let err=resolve_error(&store); assert_eq!(err,"El secreto TOKEN no está aprobado para https://example.com:443"); assert!(!err.contains("private-value"));
}
#[test]
fn withdrawn_destination_allows_disabling_but_not_use_or_reenabling() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value");
    let mut i=remote("${secret:TOKEN}"); store.create(&i).unwrap(); vault.update("TOKEN",None,Some(vec![]),"test",2).unwrap();
    i.enabled=false; i.headers.clear(); store.update(&i).unwrap(); assert!(!store.get("one").unwrap().enabled);
    let refused="El secreto TOKEN no está aprobado para https://example.com:443"; assert_eq!(resolve_error(&store),refused);
    i.enabled=true; assert_eq!(error(store.update(&i)),refused); assert!(!store.get("one").unwrap().enabled);
    vault.update("TOKEN",None,Some(vec![Destination::parse("https://example.com").unwrap()]),"test",3).unwrap(); store.update(&i).unwrap(); assert!(store.get("one").unwrap().enabled); assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"private-value");
    let mut missing=remote("${secret:MISSING}"); missing.id="missing".into(); missing.name="missing".into(); missing.enabled=false; assert_eq!(error(store.create(&missing)),"El secreto MISSING no existe"); assert_eq!(store.list().unwrap().len(),1);
}
#[test]
fn localhost_is_not_numeric_loopback() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); vault.create("TOKEN","private-value",vec![Destination::parse("https://localhost:3000").unwrap()],"test",1).unwrap();
    let mut i=remote("${secret:TOKEN}"); i.url=Some("https://127.0.0.1:3000/mcp".into()); assert_eq!(error(store.create(&i)),"El secreto TOKEN no está aprobado para https://127.0.0.1:3000"); i.url=Some("https://localhost:3000/mcp".into()); store.create(&i).unwrap(); assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"private-value");
}
#[test]
fn local_environment_needs_no_destination_and_updates_value() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); vault.create("TOKEN","old-value",vec![],"test",1).unwrap();
    store.create(&local("env-${secret:TOKEN}")).unwrap(); assert_eq!(store.resolved("one").unwrap().env["TOKEN"],"env-old-value"); vault.update("TOKEN",Some("new-value"),None,"test",2).unwrap(); assert_eq!(store.resolved("one").unwrap().env["TOKEN"],"env-new-value");
}
#[test]
fn deletion_refuses_enabled_and_disabled_users_then_succeeds() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value");
    let mut one=remote("${secret:TOKEN}"); store.create(&one).unwrap(); let mut two=one.clone(); two.id="two".into(); two.name="two".into(); two.enabled=false; store.create(&two).unwrap(); let audit=db.list_audit().unwrap().len();
    assert_eq!(vault.delete("TOKEN","test",2).unwrap_err(),"El secreto TOKEN está en uso por: one, two"); assert_eq!(db.list_audit().unwrap().len(),audit); assert!(vault.get("TOKEN").is_ok());
    one.headers.insert("Authorization".into(),Some(String::new())); two.headers=one.headers.clone(); store.update(&one).unwrap(); store.update(&two).unwrap(); vault.delete("TOKEN","test",3).unwrap(); assert!(vault.get("TOKEN").is_err());
}
#[test]
fn old_literal_row_and_metadata_disagreement() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db"); let db=Store::open(&path).unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"X","private-value"); store.create(&remote("literal-${secret:X}")).unwrap();
    let raw=rusqlite::Connection::open(&path).unwrap(); let json:String=raw.query_row("SELECT headers_json FROM mcp_servers WHERE id='one'",[],|r|r.get(0)).unwrap(); let mut data:serde_json::Value=serde_json::from_str(&json).unwrap(); data["Authorization"].as_object_mut().unwrap().remove("refs"); raw.execute("UPDATE mcp_servers SET headers_json=?1 WHERE id='one'",[data.to_string()]).unwrap();
    assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"literal-${secret:X}"); data["Authorization"]["refs"]=serde_json::json!(["X","X"]); raw.execute("UPDATE mcp_servers SET headers_json=?1 WHERE id='one'",[data.to_string()]).unwrap(); assert_eq!(resolve_error(&store),"Referencias guardadas inválidas");
}
#[test]
fn invalid_header_never_leaks_value() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private\u{1}value"); store.create(&remote("${secret:TOKEN}")).unwrap(); let err=resolve_error(&store); assert_eq!(err,"Valor no válido para la cabecera Authorization"); assert!(!err.contains("private"));
}
#[test]
fn server_json_contains_only_reference_names() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value"); store.create(&remote("surrounding-${secret:TOKEN}-text")).unwrap(); let json=serde_json::to_string(&store.list().unwrap()).unwrap(); assert!(json.contains("\"refs\":[\"TOKEN\"]")); assert!(!json.contains("private-value")); assert!(!json.contains("surrounding"));
}
#[test]
fn read_only_resolution_works() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db"); let db=Store::open(&path).unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value"); store.create(&remote("${secret:TOKEN}")).unwrap(); let readonly=Store::open_read_only(&path).unwrap(); assert_eq!(McpStore::new(&readonly,dir.path()).resolved("one").unwrap().headers["Authorization"],"private-value");
}
#[test]
fn legacy_aad_migration_preserves_references_and_read_only_resolution() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db"); let db=Store::open(&path).unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value"); store.create(&remote("prefix-${secret:TOKEN}")).unwrap();
    let key=std::fs::read(dir.path().join("secrets.key")).unwrap(); let cipher=ChaCha20Poly1305::new_from_slice(&key).unwrap(); let nonce=[0u8;12]; let mut sealed=nonce.to_vec(); sealed.extend(cipher.encrypt(&Nonce::from(nonce),Payload{msg:b"prefix-${secret:TOKEN}",aad:b"one:header:Authorization"}).unwrap());
    let raw=rusqlite::Connection::open(&path).unwrap(); let legacy=serde_json::json!({"Authorization":{"sealed":STANDARD.encode(sealed),"refs":["TOKEN"]}}).to_string(); raw.execute("UPDATE mcp_servers SET headers_json=?1 WHERE id='one'",[&legacy]).unwrap();
    let readonly=Store::open_read_only(&path).unwrap(); assert_eq!(McpStore::new(&readonly,dir.path()).resolved("one").unwrap().headers["Authorization"],"prefix-private-value"); let unchanged:String=raw.query_row("SELECT headers_json FROM mcp_servers WHERE id='one'",[],|r|r.get(0)).unwrap(); assert_eq!(unchanged,legacy);
    assert_eq!(store.resolved("one").unwrap().headers["Authorization"],"prefix-private-value"); let migrated:String=raw.query_row("SELECT headers_json FROM mcp_servers WHERE id='one'",[],|r|r.get(0)).unwrap(); assert_ne!(migrated,legacy); assert_eq!(serde_json::from_str::<serde_json::Value>(&migrated).unwrap()["Authorization"]["refs"],serde_json::json!(["TOKEN"])); assert_eq!(store.secret_users("TOKEN").unwrap(),["one"]);
}
#[test]
fn corrupt_mcp_row_prevents_deletion() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("db"); let db=Store::open(&path).unwrap(); let vault=SecretStore::new(&db,dir.path()); let store=McpStore::new(&db,dir.path()); create(&vault,"TOKEN","private-value"); store.create(&remote("literal")).unwrap(); let raw=rusqlite::Connection::open(&path).unwrap(); raw.execute("UPDATE mcp_servers SET headers_json='{' WHERE id='one'",[]).unwrap(); let count=db.list_audit().unwrap().len(); assert!(vault.delete("TOKEN","test",2).is_err()); assert_eq!(db.list_audit().unwrap().len(),count); assert!(vault.get("TOKEN").is_ok());
}
