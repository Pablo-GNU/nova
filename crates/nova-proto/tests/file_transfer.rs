use nova_proto::*;
use serde_json::json;

#[test]
fn file_messages_round_trip() {
    let party = json!({"kind":"node", "id":"n"});
    let cases = [
        ("file.fetch", json!({"transfer_id":"t","path":"/tmp/a.pdf","to":{"kind":"core"},"dest_path":"/tmp/b.pdf"})),
        ("file.offer", json!({"transfer_id":"t","name":"a.pdf","size":3,"sha256":"a".repeat(64),"mime":"application/pdf","from":party,"to":{"kind":"core"},"path":null,"conversation":null})),
        ("file.accept", json!({"transfer_id":"t","offset":2})),
        ("file.reject", json!({"transfer_id":"t","code":"no","message":"no"})),
        ("file.chunk", json!({"transfer_id":"t","offset":0,"data":"YWJj"})),
        ("file.ack", json!({"transfer_id":"t","offset":3})),
        ("file.done", json!({"transfer_id":"t"})),
        ("file.result", json!({"transfer_id":"t","ok":true,"path":"/tmp/a","error":null})),
        ("file.cancel", json!({"transfer_id":"t","reason":"stop"})),
        ("file.status", json!({"transfer_id":"t","state":"received","path":null,"error":null})),
    ];
    for (kind, payload) in cases {
        let wire = json!({"v":1,"id":"id","node":"n","type":kind,"payload":payload}).to_string();
        let env = decode_frame(&wire).unwrap();
        assert!(!matches!(env.message, Message::Unknown(_)), "{kind}");
        assert_eq!(decode_frame(&encode_frame(&env).unwrap()).unwrap(), env);
        assert_eq!(env.refusal(), None);
    }
}

#[test]
fn file_validation_boundaries() {
    assert!(valid_file_size(100 * 1024 * 1024));
    assert!(!valid_file_size(100 * 1024 * 1024 + 1));
    assert!(valid_file_sha256(&"aF".repeat(32)));
    assert!(!valid_file_sha256(&"g".repeat(64)));
    assert!(!valid_file_sha256(&"a".repeat(63)));
    assert!(valid_file_name(&"a".repeat(255)));
    for bad in ["", ".", "../a", "a/b", "a\\b", "a\0b", &"a".repeat(256)] { assert!(!valid_file_name(bad), "{bad:?}"); }
    for good in ["/tmp/file", "C:\\Users\\file"] { assert!(valid_file_path(good), "{good}"); }
    for bad in ["relative", "/tmp/../file", "C:\\a\\..\\b", "C:relative", "/a\0b", &format!("/{}", "a".repeat(4096))] { assert!(!valid_file_path(bad), "{bad:?}"); }
    assert!(valid_file_chunk_size(256 * 1024));
    assert!(!valid_file_chunk_size(256 * 1024 + 1));
    assert!(valid_file_party(&FileParty { kind: FilePartyKind::Core, id: None }));
    assert!(!valid_file_party(&FileParty { kind: FilePartyKind::Node, id: None }));
    assert!(!valid_file_party(&FileParty { kind: FilePartyKind::Control, id: Some(String::new()) }));
}
