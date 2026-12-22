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
    rejects(|i,_| i.binds[0].path="/".into(), "Esa carpeta contiene el estado del core");
    rejects(|i,dir| i.binds[0].path=dir.parent().unwrap().to_string_lossy().into(), "Esa carpeta contiene el estado del core");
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
fn strict_headers_controls_and_ids() {
    for key in ["", "bad name", "bad:header", "á", "Host", "content-length", "CONTENT-TYPE", "accept", "Connection", "Transfer-Encoding", "mCp-SeSsIoN-iD"] {
        rejects(|i,_| {i.headers.insert(key.into(),Some("value".into()));}, &format!("Cabecera no permitida: {key}"));
    }
    for id in ["", "bad/id", "á", &"a".repeat(65)] { rejects(|i,_| i.id=id.into(), "Identificador inválido"); }
    for value in ["x\r", "x\n", "x\u{7f}", "x\u{1}"] {
        for field in ["env", "header", "arg", "command", "url"] {
            rejects(|i,_| match field {
                "env" => {i.env.insert("VALUE".into(),Some(value.into()));},
                "header" => {i.headers.insert("X-Test".into(),Some(value.into()));},
                "arg" => i.args.push(value.into()),
                "command" => i.command=Some(value.into()),
                _ => {i.kind="remote".into(); i.command=None; i.url=Some(format!("https://example.com/{value}"));},
            }, "No se permiten caracteres de control");
        }
    }
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    let mut i=input(); i.id="a_9-Z".into(); i.kind="remote".into(); i.command=None; i.url=Some("https://example.com/mcp".into());
    i.headers.insert("!#$%&'*+.^_`|~0-9A-Za-z".into(),Some("ok".into()));
    assert_eq!(store.create(&i).unwrap().url, i.url);
}

#[test]
fn missing_update_and_rename_collision_leave_data_unchanged() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,dir.path());
    let first=input(); store.create(&first).unwrap();
    let mut second=input(); second.id="two".into(); second.name="another".into(); store.create(&second).unwrap();
    let before=serde_json::to_value(store.list().unwrap()).unwrap();
    let mut missing=first.clone(); missing.id="missing".into(); assert_eq!(store.update(&missing).unwrap_err(),"Servidor MCP no encontrado");
    second.name="MY_SERVER".into(); assert_eq!(store.update(&second).unwrap_err(),"Ya existe un servidor con ese nombre");
    assert_eq!(serde_json::to_value(store.list().unwrap()).unwrap(),before);
    assert_eq!(store.resolved("one").unwrap().env["TOKEN"],"secret-env");
}

#[test]
fn legacy_aad_is_migrated_on_open() {
    use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Nonce};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::os::unix::fs::PermissionsExt;
    let dir=tempfile::tempdir().unwrap(); let key=[7u8;32]; let key_path=dir.path().join("secrets.key");
    std::fs::write(&key_path,key).unwrap(); std::fs::set_permissions(&key_path,std::fs::Permissions::from_mode(0o600)).unwrap();
    let cipher=ChaCha20Poly1305::new((&key).into());
    let seal=|plaintext:&[u8],aad:&[u8]| {let nonce=[0u8;12]; let mut out=nonce.to_vec(); out.extend(cipher.encrypt(&Nonce::from(nonce),Payload{msg:plaintext,aad}).unwrap()); STANDARD.encode(out)};
    let path=dir.path().join("core.db"); let db=Store::open(&path).unwrap(); let store=McpStore::new(&db,dir.path());
    let mut i=input(); i.headers.insert("X-Test".into(),Some("header-secret".into())); store.create(&i).unwrap();
    let raw=rusqlite::Connection::open(&path).unwrap();
    let env=serde_json::json!({"TOKEN":{"sealed":seal(b"secret-env",b"one:env:TOKEN")}}).to_string();
    let headers=serde_json::json!({"X-Test":{"sealed":seal(b"header-secret",b"one:header:X-Test")}}).to_string();
    raw.execute("UPDATE mcp_servers SET env_json=?1,headers_json=?2 WHERE id='one'", [&env,&headers]).unwrap();
    let read_only=Store::open_read_only(&path).unwrap();
    let resolved=McpStore::new(&read_only,dir.path()).resolved("one").unwrap(); assert_eq!(resolved.env["TOKEN"],"secret-env"); assert_eq!(resolved.headers["X-Test"],"header-secret");
    let unchanged:(String,String)=raw.query_row("SELECT env_json,headers_json FROM mcp_servers WHERE id='one'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap(); assert_eq!(unchanged, (env.clone(), headers.clone()));
    let resolved=store.resolved("one").unwrap(); assert_eq!(resolved.env["TOKEN"],"secret-env"); assert_eq!(resolved.headers["X-Test"],"header-secret");
    let (env,headers):(String,String)=raw.query_row("SELECT env_json,headers_json FROM mcp_servers WHERE id='one'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    for (json,key,aad) in [(&env,"TOKEN","3:one|3:env|5:TOKEN"),(&headers,"X-Test","3:one|6:header|6:X-Test")] {
        let value:serde_json::Value=serde_json::from_str(json).unwrap(); let sealed=value[key]["sealed"].as_str().unwrap();
        let bytes=STANDARD.decode(sealed).unwrap(); assert!(cipher.decrypt(&Nonce::try_from(&bytes[..12]).unwrap(),Payload{msg:&bytes[12..],aad:aad.as_bytes()}).is_ok());
    }
}

#[cfg(unix)]
#[test]
fn launch_revalidates_binds_after_symlink_changes() {
    use std::os::unix::fs::symlink;
    let root=tempfile::tempdir().unwrap(); let state=root.path().join("state"); std::fs::create_dir(&state).unwrap();
    let db=Store::open_in_memory().unwrap(); let store=McpStore::new(&db,&state);
    let mut i=input(); let path=root.path().join("grant"); i.binds[0].path=path.to_string_lossy().into();
    let server=store.create(&i).unwrap(); assert!(server.validate_binds_for_launch(&state).is_ok());
    symlink(&state,&path).unwrap();
    assert_eq!(server.validate_binds_for_launch(&state).unwrap_err(),"Esa carpeta contiene el estado del core");
}

#[test]
fn remote_headers_roundtrip() {
    let dir=tempfile::tempdir().unwrap(); let db=Store::open_in_memory().unwrap(); let s=McpStore::new(&db,dir.path()); let mut i=input(); i.kind="remote".into(); i.command=None; i.url=Some("http://localhost:3000/mcp".into()); i.headers.insert("Authorization".into(),Some("secret-header".into())); s.create(&i).unwrap(); assert_eq!(s.resolved("one").unwrap().headers["Authorization"],"secret-header"); assert!(!serde_json::to_string(&s.get("one").unwrap()).unwrap().contains("secret-header"));
}
