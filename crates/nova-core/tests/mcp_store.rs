use std::collections::BTreeMap;
use nova_core::storage::{Store, McpStore, McpInput, Bind};

fn input() -> McpInput {
    McpInput { id:"one".into(), name:"my-server".into(), kind:"local".into(), description:"test".into(), enabled:true, command:Some("tool".into()), args:vec!["arg".into()], url:None, env:BTreeMap::from([("TOKEN".into(),Some("secret-env".into()))]), headers:BTreeMap::new(), network:true, binds:vec![Bind { path:"/tmp".into(), writable:false }], created_at:1, updated_at:2 }
}
#[test]
fn roundtrip_and_update() {
    let dir = tempfile::tempdir().unwrap(); let db = Store::open_in_memory().unwrap(); let s = McpStore::new(&db, dir.path());
    let mut i = input(); s.create(&i).unwrap();
    for json in [serde_json::to_string(&s.get("one").unwrap()).unwrap(), serde_json::to_string(&s.list().unwrap()).unwrap()] { assert!(!json.contains("secret-env")); assert!(json.contains("has_value")); }
    assert_eq!(s.resolved("one").unwrap().env["TOKEN"], "secret-env");
    i.env.insert("TOKEN".into(), None); s.update(&i).unwrap(); assert_eq!(s.resolved("one").unwrap().env["TOKEN"], "secret-env");
    i.env.insert("TOKEN".into(), Some("".into())); s.update(&i).unwrap(); assert!(!s.resolved("one").unwrap().env.contains_key("TOKEN"));
    s.delete("one").unwrap(); assert!(s.list().unwrap().is_empty());
}
#[test]
fn rejects_invalid_inputs_without_writes() {
    let dir = tempfile::tempdir().unwrap(); let db = Store::open_in_memory().unwrap(); let s = McpStore::new(&db, dir.path());
    let mut cases = Vec::new();
    let mut i=input(); i.name="bad name".into(); cases.push((i,"Nombre inválido: usa letras, números, - o _"));
    let mut i=input(); i.name="NOVA_DESKTOP".into(); cases.push((i,"Ese nombre está reservado"));
    let mut i=input(); i.command=Some("bad command".into()); cases.push((i,"Comando local inválido"));
    let mut i=input(); i.url=Some("https://example.com".into()); cases.push((i,"Comando local inválido"));
    let mut i=input(); i.kind="remote".into(); i.command=None; i.url=Some("http://example.com".into()); cases.push((i,"URL remota inválida"));
    let mut i=input(); i.env.insert("bad".into(),Some("x".into())); cases.push((i,"Nombre de variable inválido"));
    let mut i=input(); i.args.push("${BAD}".into()); cases.push((i,"No se permiten expansiones (${…} o !comando)"));
    let mut i=input(); i.env.insert("BAD".into(),Some("!run".into())); cases.push((i,"No se permiten expansiones (${…} o !comando)"));
    let mut i=input(); i.headers.insert("X".into(),Some("${x}".into())); cases.push((i,"No se permiten expansiones (${…} o !comando)"));
    let mut i=input(); i.binds[0].path="relative".into(); cases.push((i,"Ruta de carpeta inválida"));
    let mut i=input(); i.binds[0].path=dir.path().join("secret").to_string_lossy().into(); cases.push((i,"Ruta de carpeta inválida"));
    for (i, error) in cases { assert_eq!(s.create(&i).unwrap_err(),error); assert!(s.list().unwrap().is_empty()); }
    s.create(&input()).unwrap(); let mut i=input(); i.id="two".into(); i.name="MY_SERVER".into(); assert_eq!(s.create(&i).unwrap_err(), "Ya existe un servidor con ese nombre"); assert_eq!(s.list().unwrap().len(),1);
}
#[cfg(unix)]
#[test]
fn missing_shared_key_never_recreated_in_either_direction() {
    use nova_core::storage::{EmailAccount, EmailInput, EmailStore};
    let email_input=EmailInput { account:EmailAccount { id:"mail".into(),name:"mail".into(),address:"a@b".into(),imap_host:"h".into(),imap_port:993,imap_tls:"tls".into(),smtp_host:"h".into(),smtp_port:465,smtp_tls:"tls".into(),username:"a".into(),can_read:true,can_send:false,can_reply:false,can_delete:false,created_at:1,updated_at:1 },password:Some("password".into()) };
    for mcp_first in [true,false] {
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let mcp=McpStore::new(&db,dir.path()); let email=EmailStore::new(&db,dir.path());
        if mcp_first { mcp.create(&input()).unwrap(); } else { email.create(&email_input).unwrap(); }
        std::fs::rename(dir.path().join("secrets.key"),dir.path().join("saved.key")).unwrap();
        let err=if mcp_first { email.create(&email_input).unwrap_err() } else { mcp.create(&input()).unwrap_err() };
        assert!(err.contains("Falta la clave")); assert!(!dir.path().join("secrets.key").exists());
        assert_eq!(mcp.list().unwrap().len(),usize::from(mcp_first)); assert_eq!(email.list().unwrap().len(),usize::from(!mcp_first));
    }
}
#[test]
fn remote_headers_roundtrip() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=McpStore::new(&db,dir.path()); let mut i=input(); i.kind="remote".into(); i.command=None; i.url=Some("http://localhost:3000/mcp".into()); i.headers.insert("Authorization".into(),Some("secret-header".into())); s.create(&i).unwrap(); assert_eq!(s.resolved("one").unwrap().headers["Authorization"],"secret-header"); assert!(!serde_json::to_string(&s.get("one").unwrap()).unwrap().contains("secret-header"));
}
