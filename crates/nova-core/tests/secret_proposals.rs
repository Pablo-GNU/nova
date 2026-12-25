#![cfg(unix)]
use nova_core::{
    daemon::{
        init,
        serve::{self, Config},
    },
    secret_store::SecretStore,
    storage::{McpStore, Store},
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
};

async fn trusted_brain_turn(server: &serve::ServeHandle, dir: &std::path::Path) -> (tokio::net::UnixStream, tokio::io::DuplexStream) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (stream, mut peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(stream);
    server.set_brain_for_test(nova_core::brain::client::BrainClient::new(reader, writer));
    let mut ask = tokio::net::UnixStream::connect(dir.join("operator.sock")).await.unwrap();
    ask.write_all(b"{\"id\":1,\"op\":\"brain.ask\",\"message\":\"fixture\"}\n").await.unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(&mut peer).read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["type"], "prompt");
    (ask, peer)
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_cancellation_and_proposal_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let db = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&db, &dir)
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .await
    .unwrap();
    let (_ask, _peer) = trusted_brain_turn(&server, &dir).await;
    let request = |v: serde_json::Value| {
        let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
        writeln!(stream, "{v}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let list = request(serde_json::json!({"id":0,"op":"secret.list"}));
    assert_eq!(list["ok"], true);
    assert_eq!(
        list["secrets"][0],
        serde_json::json!({"name":"TOKEN","destinations":[],"servers":[],"last_used_at":null})
    );
    assert!(!list.to_string().contains("private-value"));
    let proposal = serde_json::json!({"id":1,"op":"secret.propose","kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"});
    let a = request(proposal.clone())["attention_id"].as_i64().unwrap();
    let first = db.get_attention(a).unwrap();
    let b = request(proposal.clone())["attention_id"].as_i64().unwrap();
    let c = request(proposal.clone())["attention_id"].as_i64().unwrap();
    for attempt in [
        serde_json::json!({"id":7,"op":"attention","action":"answer","attention_id":a,"value":"Permitir"}),
        serde_json::json!({"id":8,"op":"session","action":"answer","node":"core","session":first.session,"question":first.question_id,"value":"Permitir"}),
    ] {
        assert_eq!(request(attempt)["ok"], false);
        assert!(db.get_attention(a).unwrap().resolved_at.is_none());
        assert!(SecretStore::new(&db, &dir)
            .get("TOKEN")
            .unwrap()
            .destinations
            .is_empty());
    }
    assert_eq!(db.get_attention(a).unwrap().detail, first.detail);
    assert_eq!(request(proposal.clone())["ok"], false);
    for (id, action) in [(a, "resolve"), (b, "dismiss")] {
        let value = serde_json::json!({"id":9,"op":"attention","action":action,"attention_id":id});
        assert_eq!(request(value.clone())["ok"], false);
        assert!(db.get_attention(id).unwrap().resolved_at.is_none());
        let mut operator = UnixStream::connect(dir.join("operator.sock")).unwrap();
        writeln!(operator, "{value}").unwrap();
        let mut line = String::new();
        BufReader::new(operator).read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["ok"], true);
        assert!(nova_core::daemon::secret_proposals::answer(
            &db,
            &dir,
            id,
            "Permitir",
            "control:test",
            10
        )
        .is_err());
    }
    assert!(request(proposal)["attention_id"].is_number());
    assert!(SecretStore::new(&db, &dir)
        .get("TOKEN")
        .unwrap()
        .destinations
        .is_empty());
    assert!(db.get_attention(c).unwrap().resolved_at.is_none());
    server.shutdown().await;
}

#[test]
fn expired_pending_proposals_do_not_count_toward_limit() {
    use nova_core::daemon::secret_proposals::propose;
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    SecretStore::new(&db, tmp.path()).create("TOKEN", "private-value", vec![], "test", 1).unwrap();
    let proposal = serde_json::json!({"kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"});
    for _ in 0..3 { propose(&db, tmp.path(), &proposal, 1).unwrap(); }
    assert!(propose(&db, tmp.path(), &proposal, 86400).is_err());
    assert!(propose(&db, tmp.path(), &proposal, 86401).is_ok());
    assert_eq!(db.list_attention(true).unwrap().len(), 4);
}

#[test]
fn durable_proposals_reject_stale_and_double_answers() {
    use nova_core::daemon::secret_proposals::{answer, expire, propose, Outcome};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    let db = Store::open(&path).unwrap();
    let vault = SecretStore::new(&db, tmp.path());
    let old = nova_core::secret_store::Destination::parse("https://old.example").unwrap();
    vault
        .create(
            "TOKEN",
            "private-value",
            vec![old.clone()],
            "control:test",
            1,
        )
        .unwrap();
    let v = serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":"Bearer ${secret:TOKEN}"},"purpose":"Acceso"});
    let id = propose(&db, tmp.path(), &v, 2).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    assert!(answer(&db, tmp.path(), id, "Permitir", "mcp", 3).is_err());
    drop(vault);
    drop(db);
    let db = Store::open(&path).unwrap();
    let vault = SecretStore::new(&db, tmp.path());
    assert_eq!(
        answer(&db, tmp.path(), id, "Permitir", "control:test", 3).unwrap(),
        Outcome::Allowed
    );
    let servers = McpStore::new(&db, tmp.path()).list().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "home");
    assert_eq!(servers[0].url.as_deref(), Some("https://example.com/mcp"));
    assert_eq!(
        vault.get("TOKEN").unwrap().destinations,
        vec![
            nova_core::secret_store::Destination::parse("https://example.com").unwrap(),
            old
        ]
    );
    assert!(answer(&db, tmp.path(), id, "Permitir", "control:test", 4).is_err());
    assert!(!format!("{:?}", db.list_audit().unwrap()).contains("private-value"));
    let d = serde_json::json!({"kind":"destination","secret":"TOKEN","destination":"https://another.example","purpose":"Acceso"});
    let stale = propose(&db, tmp.path(), &d, 5).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    vault
        .update("TOKEN", None, Some(vec![]), "control:test", 6)
        .unwrap();
    assert_eq!(
        answer(&db, tmp.path(), stale, "Permitir", "control:test", 7).unwrap(),
        Outcome::Stale
    );
    assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    assert_eq!(
        db.get_attention(stale).unwrap().resolution.as_deref(),
        Some("stale")
    );
    let rejected = propose(&db, tmp.path(), &d, 8).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        answer(&db, tmp.path(), rejected, "Rechazar", "control:test", 9).unwrap(),
        Outcome::Rejected
    );
    assert!(answer(&db, tmp.path(), rejected, "Permitir", "control:test", 10).is_err());
    let expired = propose(&db, tmp.path(), &d, 11).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    assert_eq!(expire(&db, 86411).unwrap(), vec![expired]);
    assert_eq!(
        db.get_attention(expired).unwrap().resolution.as_deref(),
        Some("expired")
    );
    assert!(answer(&db, tmp.path(), expired, "Permitir", "control:test", 86412).is_err());
}

#[test]
fn proposal_name_matches_normal_mcp_validation_and_remains_editable() {
    use nova_core::daemon::secret_proposals::{answer, propose};
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let dir = tmp.path();
    SecretStore::new(&db, dir)
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    let mut input = nova_core::storage::McpInput {
        id: "normal".into(),
        name: "bad name".into(),
        kind: "remote".into(),
        description: String::new(),
        enabled: true,
        command: None,
        args: vec![],
        url: Some("https://example.com/mcp".into()),
        env: Default::default(),
        headers: Default::default(),
        network: true,
        binds: vec![],
        created_at: 1,
        updated_at: 1,
    };
    assert!(McpStore::new(&db, dir).create(&input).is_err());
    let mut proposal = serde_json::json!({"kind":"mcp","name":"bad name","url":"https://example.com/mcp","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    assert!(propose(&db, dir, &proposal, 2).is_err());
    assert!(db.list_attention(true).unwrap().is_empty());
    proposal["name"] = "good-name".into();
    let id = propose(&db, dir, &proposal, 2).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    answer(&db, dir, id, "Permitir", "control:test", 3).unwrap();
    let server = McpStore::new(&db, dir).list().unwrap().pop().unwrap();
    input.id = server.id;
    input.name = server.name;
    input.description = "updated".into();
    assert_eq!(
        McpStore::new(&db, dir).update(&input).unwrap().description,
        "updated"
    );
}

#[test]
fn proposal_detail_fields_are_printable_ascii() {
    use nova_core::daemon::secret_proposals::propose;
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let dir = tmp.path();
    SecretStore::new(&db, dir)
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    for bad in ["\n", "\r", "\t", "\u{202e}", "é", " "] {
        let values = [
            serde_json::json!({"kind":"mcp","name":"home","url":format!("https://example.com/{bad}"),"headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"}),
            serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{format!("X{bad}"):"${secret:TOKEN}"},"purpose":"Acceso"}),
            serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":format!("${{secret:TOKEN}}{bad}")},"purpose":"Acceso"}),
        ];
        for v in values {
            assert!(propose(&db, dir, &v, 2).is_err(), "accepted {v}");
            assert!(db.list_attention(true).unwrap().is_empty());
        }
    }
}

#[test]
fn proposal_exact_bounds_and_payload_privacy() {
    use nova_core::daemon::secret_proposals::{answer, propose};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    let db = Store::open(&path).unwrap();
    let dir = tmp.path();
    SecretStore::new(&db, dir)
        .create("TOKEN", "private-value-384", vec![], "test", 1)
        .unwrap();
    let base = serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    for (field, good, bad) in [
        (
            "url",
            serde_json::json!(format!("https://example.com/{}", "x".repeat(480))),
            serde_json::json!(format!("https://example.com/{}", "x".repeat(481))),
        ),
        (
            "purpose",
            serde_json::json!("x".repeat(200)),
            serde_json::json!("x".repeat(201)),
        ),
        (
            "headers",
            serde_json::json!({"Authorization":format!("${{secret:TOKEN}}{}","x".repeat(185))}),
            serde_json::json!({"Authorization":format!("${{secret:TOKEN}}{}","x".repeat(186))}),
        ),
        (
            "headers",
            serde_json::json!({"A":"${secret:TOKEN}","B":"${secret:TOKEN}","C":"${secret:TOKEN}","D":"${secret:TOKEN}","E":"${secret:TOKEN}","F":"${secret:TOKEN}","G":"${secret:TOKEN}","H":"${secret:TOKEN}"}),
            serde_json::json!({"A":"${secret:TOKEN}","B":"${secret:TOKEN}","C":"${secret:TOKEN}","D":"${secret:TOKEN}","E":"${secret:TOKEN}","F":"${secret:TOKEN}","G":"${secret:TOKEN}","H":"${secret:TOKEN}","I":"${secret:TOKEN}"}),
        ),
    ] {
        let mut good_v = base.clone();
        good_v[field] = good;
        let id = propose(&db, dir, &good_v, 2).unwrap()["attention_id"]
            .as_i64()
            .unwrap();
        let raw = rusqlite::Connection::open(&path).unwrap();
        let payload: String = raw
            .query_row(
                "SELECT payload_json FROM pending_secret_proposals WHERE attention_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!payload.contains("private-value-384"));
        assert!(!db
            .get_attention(id)
            .unwrap()
            .detail
            .unwrap()
            .contains("private-value-384"));
        answer(&db, dir, id, "Rechazar", "control:test", 3).unwrap();
        let mut bad_v = base.clone();
        bad_v[field] = bad;
        assert!(!propose(&db, dir, &bad_v, 4)
            .unwrap_err()
            .to_string()
            .contains("private-value-384"));
    }
    assert!(!format!("{:?}", db.list_audit().unwrap()).contains("private-value-384"));
}

#[test]
fn proposal_purpose_rejects_non_ascii_whitespace() {
    use nova_core::daemon::secret_proposals::propose;
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let dir = tmp.path();
    SecretStore::new(&db, dir)
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    for bad in ['\u{2028}', '\u{2029}', '\u{00a0}', '\u{2003}'] {
        let v = serde_json::json!({"kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":format!("a{bad}b")});
        assert!(propose(&db, dir, &v, 2).is_err(), "accepted {bad:?}");
        assert!(db.list_attention(true).unwrap().is_empty());
    }
}

#[test]
fn failed_acceptance_rolls_back_all_changes() {
    use nova_core::daemon::secret_proposals::{answer, propose};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    let db = Store::open(&path).unwrap();
    let vault = SecretStore::new(&db, tmp.path());
    vault
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    let v = serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    let id = propose(&db, tmp.path(), &v, 2).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    let raw = rusqlite::Connection::open(path).unwrap();
    raw.execute_batch("CREATE TRIGGER reject_proposal_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no'); END;").unwrap();
    assert!(answer(&db, tmp.path(), id, "Permitir", "control:test", 3).is_err());
    assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    assert!(McpStore::new(&db, tmp.path()).list().unwrap().is_empty());
    assert!(db.get_attention(id).unwrap().resolved_at.is_none());
}

#[test]
fn proposal_becomes_stale_after_secret_recreation_or_server_name_collision() {
    use nova_core::daemon::secret_proposals::{answer, propose, Outcome};
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let vault = SecretStore::new(&db, tmp.path());
    let mcp = McpStore::new(&db, tmp.path());
    vault
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    let proposal = serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    let first = propose(&db, tmp.path(), &proposal, 2).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    vault.delete("TOKEN", "control:test", 3).unwrap();
    vault
        .create("TOKEN", "new-private", vec![], "control:test", 4)
        .unwrap();
    assert_eq!(
        answer(&db, tmp.path(), first, "Permitir", "control:test", 5).unwrap(),
        Outcome::Stale
    );
    assert!(mcp.list().unwrap().is_empty());
    assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    let second = propose(&db, tmp.path(), &proposal, 6).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    mcp.create(&nova_core::storage::McpInput {
        id: "existing".into(),
        name: "home".into(),
        kind: "remote".into(),
        description: String::new(),
        enabled: true,
        command: None,
        args: vec![],
        url: Some("https://other.example/mcp".into()),
        env: Default::default(),
        headers: Default::default(),
        network: true,
        binds: vec![],
        created_at: 7,
        updated_at: 7,
    })
    .unwrap();
    assert_eq!(
        answer(&db, tmp.path(), second, "Permitir", "control:test", 8).unwrap(),
        Outcome::Stale
    );
    assert_eq!(mcp.list().unwrap().len(), 1);
    assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    assert_eq!(
        db.get_attention(first).unwrap().resolution.as_deref(),
        Some("stale")
    );
    assert_eq!(
        db.get_attention(second).unwrap().resolution.as_deref(),
        Some("stale")
    );
}

#[test]
fn proposal_validation_bounds_and_missing_secret() {
    use nova_core::daemon::secret_proposals::{answer, propose};
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    let vault = SecretStore::new(&db, tmp.path());
    vault
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    let base = serde_json::json!({"kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"Authorization":"${secret:TOKEN}"},"purpose":"Acceso"});
    let mut cases = Vec::new();
    for (field, val) in [
        ("name", serde_json::json!("")),
        ("name", serde_json::json!("x".repeat(61))),
        ("purpose", serde_json::json!("")),
        ("purpose", serde_json::json!("x".repeat(201))),
        ("purpose", serde_json::json!("«falso»")),
        (
            "url",
            serde_json::json!(format!("https://example.com/{}", "x".repeat(501))),
        ),
        ("url", serde_json::json!("http://example.com")),
        ("headers", serde_json::json!({"Authorization":"literal"})),
        (
            "headers",
            serde_json::json!({"Authorization":format!("${{secret:TOKEN}}{}","x".repeat(201))}),
        ),
        (
            "headers",
            serde_json::json!({"Authorization":"${secret:MISSING}"}),
        ),
        ("value", serde_json::json!("private-value")),
    ] {
        let mut v = base.clone();
        v[field] = val;
        cases.push(v);
    }
    let mut too_many = base.clone();
    too_many["headers"] = serde_json::json!({"A":"${secret:TOKEN}","B":"${secret:TOKEN}","C":"${secret:TOKEN}","D":"${secret:TOKEN}","E":"${secret:TOKEN}","F":"${secret:TOKEN}","G":"${secret:TOKEN}","H":"${secret:TOKEN}","I":"${secret:TOKEN}"});
    cases.push(too_many);
    for v in cases {
        let err = propose(&db, tmp.path(), &v, 2).unwrap_err().to_string();
        assert!(!err.contains("private-value"));
        assert!(db.list_attention(true).unwrap().is_empty());
        assert!(McpStore::new(&db, tmp.path()).list().unwrap().is_empty());
        assert!(vault.get("TOKEN").unwrap().destinations.is_empty());
    }
    let missing = serde_json::json!({"kind":"destination","secret":"MISSING","destination":"https://example.com","purpose":"Acceso"});
    assert!(propose(&db, tmp.path(), &missing, 2)
        .unwrap_err()
        .to_string()
        .contains("El secreto MISSING no existe"));
    let mut maximum = base.clone();
    maximum["name"] = serde_json::json!("x".repeat(40));
    maximum["purpose"] = serde_json::json!("y".repeat(200));
    maximum["headers"]["Authorization"] =
        serde_json::json!(format!("${{secret:TOKEN}}{}", "z".repeat(185)));
    let id = propose(&db, tmp.path(), &maximum, 3).unwrap()["attention_id"]
        .as_i64()
        .unwrap();
    answer(&db, tmp.path(), id, "Rechazar", "control:test", 4).unwrap();
    vault
        .update(
            "TOKEN",
            None,
            Some(vec![nova_core::secret_store::Destination::parse(
                "https://example.com",
            )
            .unwrap()]),
            "test",
            5,
        )
        .unwrap();
    let approved = serde_json::json!({"kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":"Acceso"});
    assert!(propose(&db, tmp.path(), &approved, 6).is_err());
}

#[test]
fn proposal_rejects_invisible_and_control_characters_before_trimming() {
    use nova_core::daemon::secret_proposals::propose;
    let tmp = tempfile::tempdir().unwrap();
    let db = Store::open_in_memory().unwrap();
    SecretStore::new(&db, tmp.path())
        .create("TOKEN", "private-value", vec![], "test", 1)
        .unwrap();
    for purpose in [
        "\nAcceso",
        "Acceso\n",
        "Ac\u{034f}ceso",
        "Ac\u{00ad}ceso",
        "Ac\u{180e}ceso",
        "Ac\u{202e}ceso",
    ] {
        let v = serde_json::json!({"kind":"destination","secret":"TOKEN","destination":"https://example.com","purpose":purpose});
        assert!(
            propose(&db, tmp.path(), &v, 2).is_err(),
            "accepted {purpose:?}"
        );
        assert!(db.list_attention(true).unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn brain_proposal_is_deferred_and_shows_exact_details() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    init::init(&dir, &["127.0.0.1".into()], 100).unwrap();
    let store = Store::open(dir.join("core.db")).unwrap();
    SecretStore::new(&store, &dir)
        .create("TOKEN", "private-value", vec![], "control:test", 1)
        .unwrap();
    let server = serve::start(Config {
        state_dir: dir.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
    })
    .await
    .unwrap();
    let (_ask, _peer) = trusted_brain_turn(&server, &dir).await;
    let mut stream = UnixStream::connect(dir.join("brain/ipc/operator.sock")).unwrap();
    writeln!(stream, "{}", serde_json::json!({"id":1,"op":"secret.propose","kind":"mcp","name":"home","url":"https://example.com/mcp","headers":{"URL":"${secret:TOKEN}","Servidor":"${secret:TOKEN}","Authorization":"Bearer ${secret:TOKEN}"},"purpose":"Acceso"})).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["ok"], true, "{response}");
    let item = store
        .get_attention(response["attention_id"].as_i64().unwrap())
        .unwrap();
    assert_eq!(item.detail.as_deref(), Some("Servidor: home\nURL: https://example.com/mcp\nCabecera Authorization: Bearer ${secret:TOKEN}\nCabecera Servidor: ${secret:TOKEN}\nCabecera URL: ${secret:TOKEN}\nSecreto TOKEN: https://example.com:443\nMotivo según Nova: «Acceso»"));
    assert!(McpStore::new(&store, &dir).list().unwrap().is_empty());
    assert!(SecretStore::new(&store, &dir)
        .get("TOKEN")
        .unwrap()
        .destinations
        .is_empty());
    server.shutdown().await;
}
