use std::collections::BTreeMap;
use nova_core::storage::{Store, McpStore, McpInput, Bind};

fn input() -> McpInput {
    McpInput { id:"one".into(), name:"my-server".into(), kind:"local".into(), description:"test".into(), enabled:true, command:Some("tool".into()), args:vec!["arg".into()], url:None, env:BTreeMap::from([("TOKEN".into(),Some("secret-env".into()))]), headers:BTreeMap::new(), network:true, binds:vec![Bind { path:"/usr".into(), writable:false }], created_at:1, updated_at:2 }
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
fn rejects(mutator: impl FnOnce(&mut McpInput, &std::path::Path), expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let store = McpStore::new(&db, dir.path());
    let mut existing = input();
    existing.id = "existing".into(); existing.name = "existing".into();
    store.create(&existing).unwrap();
    let before = serde_json::to_value(store.list().unwrap()).unwrap();
    let mut candidate = input();
    mutator(&mut candidate, dir.path());
    assert_eq!(store.create(&candidate).unwrap_err(), expected);
    assert_eq!(serde_json::to_value(store.list().unwrap()).unwrap(), before);
    assert_eq!(store.resolved("existing").unwrap().env["TOKEN"], "secret-env");
}

#[test]
fn invalid_names_are_rejected() {
    for name in ["", "bad name", "á", &"a".repeat(41)] {
        rejects(|i,_| i.name=name.into(), "Nombre inválido: usa letras, números, - o _");
    }
}
#[test]
fn collisions_ignore_case_and_hyphen_underscore() {
    for name in ["EXISTING", "EXISTING_NAME"] {
        let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
        let mut first=input(); first.name=if name.contains('_') {"existing-name"} else {"existing"}.into(); store.create(&first).unwrap();
        let mut second=input(); second.id="two".into(); second.name=name.into();
        assert_eq!(store.create(&second).unwrap_err(), "Ya existe un servidor con ese nombre");
        assert_eq!(store.list().unwrap().len(),1);
    }
}
#[test]
fn each_reserved_name_is_rejected() {
    for name in ["nova", "engram", "nova-desktop", "NOVA_DESKTOP"] {
        rejects(|i,_| i.name=name.into(), "Ese nombre está reservado");
    }
}
#[test]
fn local_url_is_rejected() {
    rejects(|i,_| i.url=Some("https://example.com".into()), "Comando local inválido");
}
#[test]
fn remote_command_is_rejected() {
    rejects(|i,_| {i.kind="remote".into(); i.url=Some("https://example.com".into());}, "URL remota inválida");
}
#[test]
fn plaintext_http_requires_localhost() {
    rejects(|i,_| {i.kind="remote".into(); i.command=None; i.url=Some("http://example.com/mcp".into());}, "URL remota inválida");
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    let mut i=input(); i.kind="remote".into(); i.command=None; i.url=Some("http://localhost:3000/mcp".into());
    assert_eq!(store.create(&i).unwrap().url, i.url);
}
#[test]
fn expansions_in_every_value_category_are_rejected() {
    for value in ["prefix${NAME}", "!command"] {
        for field in ["env", "header", "arg"] {
            rejects(|i,_| match field {
                "env" => {i.env.insert("VALUE".into(),Some(value.into()));},
                "header" => {i.headers.insert("Authorization".into(),Some(value.into()));},
                _ => i.args.push(value.into()),
            }, "No se permiten expansiones (${…} o !comando)");
        }
    }
}
#[test]
fn invalid_env_keys_are_rejected() {
    for key in ["", "lower", "1NAME", "BAD-NAME"] {
        rejects(|i,_| {i.env.insert(key.into(),Some("value".into()));}, "Nombre de variable inválido");
    }
}
#[test]
fn relative_bind_is_rejected() {
    rejects(|i,_| i.binds[0].path="relative/path".into(), "Ruta de carpeta inválida");
}
#[test]
fn bind_containing_state_dir_is_rejected_without_writes() {
    for path in ["/", "/tmp"] {
        rejects(|i,_| i.binds[0].path=path.into(), "Esa carpeta contiene el estado del core");
    }
    rejects(|i,dir| i.binds[0].path=dir.to_string_lossy().into(), "Esa carpeta contiene el estado del core");
}
#[test]
fn bind_inside_state_dir_is_rejected() {
    rejects(|i,dir| i.binds[0].path=dir.join("private").to_string_lossy().into(), "Ruta de carpeta inválida");
}
#[test]
fn omitted_and_empty_env_and_header_updates() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    let mut i=input(); i.headers.insert("Authorization".into(),Some("header-secret".into())); store.create(&i).unwrap();
    i.env.clear(); i.headers.clear(); store.update(&i).unwrap();
    let resolved=store.resolved("one").unwrap(); assert_eq!(resolved.env["TOKEN"],"secret-env"); assert_eq!(resolved.headers["Authorization"],"header-secret");
    i.env.insert("TOKEN".into(),Some(String::new())); i.headers.insert("Authorization".into(),Some(String::new())); store.update(&i).unwrap();
    let resolved=store.resolved("one").unwrap(); assert!(resolved.env.is_empty()); assert!(resolved.headers.is_empty());
    let view=store.get("one").unwrap(); assert!(view.env.is_empty()); assert!(view.headers.is_empty());
}
#[test]
fn list_and_get_never_serialize_secret_values() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    let mut i=input(); i.headers.insert("Authorization".into(),Some("header-secret".into())); store.create(&i).unwrap();
    for value in [serde_json::to_value(store.get("one").unwrap()).unwrap(), serde_json::to_value(store.list().unwrap()).unwrap()[0].clone()] {
        let json=value.to_string(); assert!(!json.contains("secret-env")); assert!(!json.contains("header-secret"));
        assert_eq!(value["env"],serde_json::json!([{"name":"TOKEN","has_value":true}]));
        assert_eq!(value["headers"],serde_json::json!([{"name":"Authorization","has_value":true}]));
    }
}
#[test]
fn copied_sealed_value_cannot_open_under_another_server_id() {
    let dir=tempfile::tempdir().unwrap(); let path=dir.path().join("core.db"); let db=Store::open(&path).unwrap(); let store=McpStore::new(&db,dir.path());
    let first=input(); store.create(&first).unwrap(); let mut second=input(); second.id="two".into(); second.name="another".into(); second.env.insert("TOKEN".into(),Some("other-secret".into())); store.create(&second).unwrap();
    let raw=rusqlite::Connection::open(&path).unwrap();
    assert_eq!(raw.execute("UPDATE mcp_servers SET env_json=(SELECT env_json FROM mcp_servers WHERE id='one') WHERE id='two'",[]).unwrap(),1);
    assert_eq!(store.resolved("one").unwrap().env["TOKEN"],"secret-env");
    assert!(matches!(store.resolved("two"), Err(e) if e == "No se pudo descifrar el secreto"));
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
