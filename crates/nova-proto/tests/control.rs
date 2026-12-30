use nova_proto::*;
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","type":kind,"payload":payload}).to_string())
        .unwrap()
}

#[test]
fn location_wire_and_validation() {
    for (kind, payload) in [
        ("control.location.get", json!({})),
        ("control.location.set", json!({"location":"Villa Ejemplo"})),
        ("control.location.result", json!({"location":""})),
        ("control.location.changed", json!({"location":"Villa Ejemplo"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
    }
    for kind in ["control.location.set", "control.location.result", "control.location.changed"] {
        for value in ["x".repeat(101), "Villa\nEjemplo".into(), "Villa\u{2028}Ejemplo".into()] {
            assert_eq!(envelope(kind, json!({"location":value})).refusal(), Some(ErrorCode::Invalid), "{kind}");
        }
        assert_eq!(envelope(kind, json!({"location":"é".repeat(100)})).refusal(), None);
    }
}

#[test]
fn files_targets_wire_round_trips() {
    for (kind, payload) in [
        ("control.files.targets", json!({})),
        ("control.files.targets.result", json!({"nodes":[{"id":"node","online":true},{"id":"offline","online":false}],"controls":[{"id":"tablet","online":true}]})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
}

#[test]
fn attachment_read_wire_round_trips() {
    for (kind, payload) in [
        ("control.files.attachment.read", json!({"path":"attachments/chat/image.png","offset":262144})),
        ("control.files.attachment.result", json!({"ok":true,"data":"AAE=","size":2,"mime":"image/png"})),
        ("control.files.attachment.result", json!({"ok":false,"error":"Adjunto no disponible"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
}

#[test]
fn mcp_wire_round_trips() {
    let server = json!({"id":"s","name":"Server","kind":"remote","description":"","enabled":true,"command":null,"args":[],"url":"https://example.com","env":[{"name":"TOKEN","has_value":true}],"headers":[],"network":true,"binds":[],"created_at":1,"updated_at":2});
    for (kind, payload) in [
        ("control.mcp.list", json!({})),
        ("control.mcp.upsert", json!({"server":{"name":"Server"}})),
        ("control.mcp.delete", json!({"id":"s"})),
        ("control.mcp.test", json!({"id":"s"})),
        ("control.mcp.result", json!({"ok":true,"servers":[server.clone()]})),
        ("control.mcp.result", json!({"ok":true,"server":server.clone()})),
        ("control.mcp.result", json!({"ok":true,"tools":[{"name":"tool","description":"desc"}]})),
        ("control.mcp.result", json!({"ok":false,"error":{"code":"invalid","message":"bad"}})),
        ("control.mcp.changed", json!({"servers":[server]})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload, "{kind}");
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
}

#[test]
fn email_wire_round_trips() {
    let account = json!({"id":"a","name":"Mail","address":"a@b","imap_host":"imap","imap_port":993,"imap_tls":"tls","smtp_host":"smtp","smtp_port":465,"smtp_tls":"tls","username":"a","has_password":true,"can_read":true,"can_send":false,"can_reply":true,"can_delete":true});
    let mut legacy = account.clone();
    legacy.as_object_mut().unwrap().remove("can_delete");
    assert!(!serde_json::from_value::<EmailAccount>(legacy).unwrap().can_delete);
    for (kind, payload) in [
        ("control.email.accounts", json!({})),
        ("control.email.upsert", json!({"account":{"name":"Mail","password":"secret"}})),
        ("control.email.delete", json!({"id":"a"})),
        ("control.email.test", json!({"id":"a"})),
        ("control.email.result", json!({"ok":true,"accounts":[account.clone()]})),
        ("control.email.result", json!({"ok":true,"account":account.clone()})),
        ("control.email.result", json!({"ok":true,"test":true})),
        ("control.email.result", json!({"ok":false,"error":{"code":"invalid","message":"bad"}})),
        ("control.email.changed", json!({"accounts":[account]})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload, "{kind}");
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
}

#[test]
fn schedule_wire_round_trips() {
    let task = json!({"id":"t1","name":"Noticias","instruction":"Busca noticias","cron":"0 7 * * *","describe_es":"Todos los días","enabled":true,"deliver":{"ntfy":true,"voice_device":"iphone","conversation":false},"next_run_at":{"iso":"2025-01-01T06:00:00+00:00","madrid":"01/01/2025 07:00 CET"},"last_run":{"status":"ok","delayed":false,"finished_at":123,"summary":"Listo"}});
    let run = json!({"id":"r1","due_at":100,"started_at":101,"finished_at":123,"status":"ok","delayed":false,"output":"Listo","error":null});
    for (kind, payload) in [
        ("control.schedule.list", json!({})),
        ("control.schedule.upsert", json!({"task":{"name":"Noticias","instruction":"Busca","cron":"0 7 * * *"}})),
        ("control.schedule.upsert", json!({"task":{"id":"t1","deliver":{"voice_device":null}}})),
        ("control.schedule.delete", json!({"id":"t1"})),
        ("control.schedule.enable", json!({"id":"t1","enabled":false})),
        ("control.schedule.run_now", json!({"id":"t1"})),
        ("control.schedule.runs", json!({"id":"t1","limit":20})),
        ("control.schedule.runs", json!({"id":"t1"})),
        ("control.schedule.result", json!({"ok":true,"tasks":[task.clone()]})),
        ("control.schedule.result", json!({"ok":true,"task":task.clone()})),
        ("control.schedule.result", json!({"ok":true,"runs":[run]})),
        ("control.schedule.result", json!({"ok":false,"error":{"code":"invalid","message":"bad"}})),
        ("control.schedule.changed", json!({"tasks":[task]})),
        ("control.schedule.changed", json!({"tasks":[]})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload, "{kind}");
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
}

#[test]
fn brain_options_fallback_note_round_trips() {
    let payload = json!({"models":[],"current":null,"levels":[],"fallback":"persisted model failed; running with defaults"});
    let e = envelope("control.brain.options.result", payload.clone());
    assert_eq!(e.refusal(), None);
    assert_eq!(serde_json::from_str::<Value>(&encode_frame(&e).unwrap()).unwrap()["payload"], payload);
}

#[test]
fn brain_model_wire_and_validation() {
    for kind in ["control.brain.model.set", "control.brain.model.result", "control.brain.model.changed"] {
        let clear = json!({"provider":"","model":"","level":"off"});
        let e = envelope(kind, clear.clone());
        assert_eq!(e.refusal(), None);
        assert_eq!(serde_json::from_str::<Value>(&encode_frame(&e).unwrap()).unwrap()["payload"], clear);
        assert_eq!(envelope(kind, json!({"provider":"","model":"","level":"high"})).refusal(), Some(ErrorCode::Invalid));
    }
    let selection = json!({"provider":"p","model":"m","level":"high"});
    for (kind, payload) in [
        ("control.brain.options.get", json!({})),
        ("control.brain.options.result", json!({"models":[{"provider":"p","id":"m","name":"Model","reasoning":true}],"current":selection,"levels":["off","high"]})),
        ("control.brain.options.result", json!({"models":[],"current":null,"levels":[]})),
        ("control.brain.options.result", json!({"models":[],"current":null,"selected":null,"levels":[]})),
        ("control.brain.options.result", json!({"models":[],"current":null,"selected":selection,"levels":[]})),
        ("control.brain.model.set", selection.clone()),
        ("control.brain.model.result", selection.clone()),
        ("control.brain.model.changed", selection.clone()),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let wire = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&wire).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&wire).unwrap(), e);
    }
    assert_eq!(envelope("control.brain.options.result", json!({"models":[],"current":null,"selected":{"provider":"","model":"","level":"off"},"levels":[]})).refusal(), Some(ErrorCode::Invalid));
    for kind in ["control.brain.model.set", "control.brain.model.result", "control.brain.model.changed"] {
        for level in ["off","minimal","low","medium","high","xhigh","max"] {
            assert_eq!(envelope(kind, json!({"provider":"p","model":"m","level":level})).refusal(), None);
        }
        for payload in [
            json!({"provider":"","model":"m","level":"high"}),
            json!({"provider":"p","model":"","level":"high"}),
            json!({"provider":"p","model":"m","level":"extreme"}),
        ] {
            assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid), "{kind}");
        }
    }
}

#[test]
fn settings_wire_and_persona_validation() {
    for (kind, payload) in [
        ("control.settings.get", json!({})),
        ("control.settings.set", json!({"persona":"neutral"})),
        ("control.settings.result", json!({"persona":"gentleman"})),
        ("control.settings.changed", json!({"persona":"neutral"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
    for kind in ["control.settings.set", "control.settings.result", "control.settings.changed"] {
        for persona in ["", "gentle", "Gentleman", " neutral"] {
            assert_eq!(envelope(kind, json!({"persona":persona})).refusal(), Some(ErrorCode::Invalid), "{kind} {persona}");
        }
    }
}

#[test]
fn brain_conversations_wire_and_bounds() {
    for (kind, payload) in [
        ("control.brain.list", json!({"cursor":null})),
        ("control.brain.list", json!({"cursor":"opaque"})),
        ("control.brain.new", json!({})),
        ("control.brain.switch", json!({"id":"opaque"})),
        ("control.brain.result", json!({"result":{"id":"opaque"}})),
        ("control.brain.result", json!({"result":{"items":[{"id":"opaque","title":"title","updated_at":42}],"next_cursor":null}})),
    ] {
        let e = envelope(kind, payload);
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
    }
    for (kind, payload) in [
        ("control.brain.list", json!({"cursor":""})),
        ("control.brain.list", json!({"cursor":"x".repeat(4097)})),
        ("control.brain.switch", json!({"id":""})),
        ("control.brain.switch", json!({"id":"x".repeat(4097)})),
        ("control.brain.result", json!({"result":{"items":vec![json!({"id":"i","title":"t","updated_at":1}); 11],"next_cursor":null}})),
        ("control.brain.result", json!({"result":{"items":[{"id":"i","title":"t","updated_at":1,"path":"/secret"}],"next_cursor":null}})),
        ("control.brain.result", json!({"result":{"id":"i","transcript":"secret"}})),
        ("control.brain.result", json!({"result":{"items":[],"next_cursor":""}})),
        ("control.brain.result", json!({"result":{"items":[{"id":"i","title":"t","updated_at":-1}],"next_cursor":null}})),
    ] {
        assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid), "{kind}");
    }
}

#[test]
fn conversation_history_and_changed_wire_and_bounds() {
    for (kind, payload) in [
        ("control.conversation.history", json!({})),
        ("control.conversation.history.result", json!({"id":"i","messages":[],"last_turn_id":0})),
        ("control.conversation.history.result", json!({"id":"i","messages":[],"last_turn_id":2,"running_turn_id":1})),
        ("control.conversation.history.result", json!({"id":"i","messages":vec![json!({"role":"user","text":"é".repeat(1024)});20],"last_turn_id":u64::MAX})),
        ("control.conversation.changed", json!({"id":"i","messages":[]})),
        ("control.conversation.changed", json!({"id":"i","messages":[{"role":"assistant","text":"hello"}],"origin":"control"})),
    ] {
        let e = envelope(kind, payload.clone());
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        let encoded = encode_frame(&e).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), e);
    }
    for (kind, payload) in [
        ("control.conversation.history.result", json!({"id":"","messages":[],"last_turn_id":0})),
        ("control.conversation.history.result", json!({"id":"i","messages":vec![json!({"role":"user","text":"x"});21],"last_turn_id":0})),
        ("control.conversation.history.result", json!({"id":"i","messages":[],"last_turn_id":1,"running_turn_id":0})),
        ("control.conversation.history.result", json!({"id":"i","messages":[],"last_turn_id":1,"running_turn_id":2})),
        ("control.conversation.history.result", json!({"id":"i","messages":[{"role":"assistant","text":"é".repeat(1025)}],"last_turn_id":0})),
        ("control.conversation.changed", json!({"id":"i","messages":[{"role":"tool","text":"x"}]})),
        ("control.conversation.changed", json!({"id":"i","messages":[{"role":"user","text":"x","private":true}]})),
        ("control.conversation.changed", json!({"id":"i","messages":[],"origin":""})),
    ] {
        assert_eq!(envelope(kind, payload).refusal(), Some(ErrorCode::Invalid), "{kind}");
    }
    for payload in [json!({"id":"i","messages":[]}), json!({"id":"i","messages":[],"last_turn_id":-1})] {
        assert!(decode_frame(&json!({"v":1,"id":"a","node":"n","type":"control.conversation.history.result","payload":payload}).to_string()).is_err());
    }
    assert!(!valid_brain_result(&json!({"id":"i","messages":[],"last_turn_id":0})));
    assert_eq!(PROTOCOL_MINOR, 18);
}

#[test]
fn brain_switch_result_shape_and_bounds() {
    let message = json!({"role":"user","text":"é".repeat(1024)});
    for result in [
        json!({"id":"i","messages":[]}),
        json!({"id":"i","messages":vec![message.clone(); 20]}),
        json!({"id":"i","messages":[{"role":"assistant","text":"hello"}]}),
    ] {
        let env = envelope("control.brain.result", json!({"result":result}));
        assert_eq!(env.refusal(), None);
        assert_eq!(decode_frame(&encode_frame(&env).unwrap()).unwrap(), env);
    }
    for result in [
        json!({"id":"i","messages":vec![message; 21]}),
        json!({"id":"i","messages":[{"role":"user","text":"é".repeat(1025)}]}),
        json!({"id":"i","messages":[{"role":"tool","text":"x"}]}),
        json!({"id":"i","messages":[{"role":"assistant","text":1}]}),
        json!({"id":"i","messages":[{"role":"user","text":"x","entries":[]}]}),
        json!({"id":"i","messages":[],"entries":[]}),
        json!({"id":"i","messages":[{"role":"user","text":"x","tools":[]}]}),
        json!({"id":"","messages":[]}),
        json!({"id":"i","messages":null}),
    ] {
        assert_eq!(envelope("control.brain.result", json!({"result":result})).refusal(), Some(ErrorCode::Invalid));
    }
}

#[test]
fn push_asks_round_trip_and_bounds() {
    let ask = json!({"node":"n","session":"s","question_id":"q","title":"t","options":["one","two"],"attention_id":1});
    let mut payload = json!({"chat_id":"c","kind":"final","origin":"nova","asks":[ask.clone()]});
    let event = envelope("control.chat.push", payload.clone());
    assert_eq!(event.refusal(), None);
    let encoded = encode_frame(&event).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap()["payload"]["asks"],
        payload["asks"]
    );
    assert_eq!(decode_frame(&encoded).unwrap(), event);
    payload["asks"] = json!(vec![ask; 9]);
    assert_eq!(
        envelope("control.chat.push", payload).refusal(),
        Some(ErrorCode::Invalid)
    );
}

#[test]
fn control_kinds_round_trip() {
    let item = json!({"id":1,"node":"n","session":"s","kind":"notice","title":"t","cwd":"/","since":1,"created_at":2,"updated_at":3});
    let counts = json!({"needs_you":1,"failed":0,"finished":0,"notice":0,"attention":1});
    for (kind, payload) in [
        (
            "control.text.input",
            json!({"text":"hello","timeout_secs":1}),
        ),
        (
            "control.text.reply",
            json!({"ref":"a","kind":"delta","text":"hi"}),
        ),
        ("control.attention.list", json!({"all":true})),
        (
            "control.attention.list.result",
            json!({"items":[item.clone()],"counts":counts.clone()}),
        ),
        (
            "control.attention.resolve",
            json!({"attention_id":1,"note":"ok","dismiss":true}),
        ),
        ("control.attention.resolve.result", json!({"ok":true})),
        (
            "control.attention.changed",
            json!({"counts":counts,"item":item}),
        ),
        ("control.session.list", json!({"node":"n"})),
        ("control.session.list.result", json!({"sessions":[]})),
        ("control.session.open", json!({"node":"n","cwd":"/"})),
        ("control.session.open.result", json!({"session":"s"})),
        (
            "control.session.send",
            json!({"node":"n","session":"s","message":"hi"}),
        ),
        ("control.session.send.result", json!({"accepted":true})),
        ("control.session.read", json!({"node":"n","session":"s"})),
        (
            "control.session.read.result",
            json!({"state":"idle","seq":0,"records":[],"questions":[]}),
        ),
        (
            "control.session.answer",
            json!({"node":"n","session":"s","question":"q","confirmed":true}),
        ),
        ("control.session.answer.result", json!({"ok":true})),
        ("control.session.close", json!({"node":"n","session":"s"})),
        ("control.session.close.result", json!({"ok":true})),
    ] {
        let e = envelope(kind, payload);
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None, "{kind}");
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
    }
}

#[test]
fn cancel_roundtrip_and_validation() {
    let cancel = envelope("control.text.cancel", json!({"ref":"request"}));
    assert!(!matches!(cancel.message, Message::Unknown(_)));
    assert_eq!(cancel.refusal(), None);
    assert_eq!(
        decode_frame(&encode_frame(&cancel).unwrap()).unwrap(),
        cancel
    );
    assert_eq!(
        envelope("control.text.cancel", json!({"ref":""})).refusal(),
        Some(ErrorCode::Invalid)
    );
    for payload in [json!({"turn_id":42}), json!({"ref":"request","turn_id":42})] {
        let cancel = envelope("control.text.cancel", payload.clone());
        assert_eq!(cancel.refusal(), None);
        let encoded = encode_frame(&cancel).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), cancel);
    }
    assert_eq!(envelope("control.text.cancel", json!({})).refusal(), Some(ErrorCode::Invalid));
    assert_eq!(PROTOCOL_MINOR, 18);
}

#[test]
fn proactive_messages_round_trip() {
    for (kind, payload) in [
        ("control.presence", json!({"active":true})),
        ("control.presence", json!({"active":false})),
        (
            "control.chat.push",
            json!({"chat_id":"c","kind":"delta","text":"hola","origin":"nova"}),
        ),
        (
            "control.chat.push",
            json!({"chat_id":"c","kind":"final","aborted":false,"origin":"nova"}),
        ),
        (
            "control.chat.push",
            json!({"chat_id":"c","kind":"error","code":"internal","message":"error","origin":"nova"}),
        ),
    ] {
        let e = envelope(kind, payload);
        assert!(!matches!(e.message, Message::Unknown(_)), "{kind}");
        assert_eq!(e.refusal(), None);
        assert_eq!(decode_frame(&encode_frame(&e).unwrap()).unwrap(), e);
    }
}

#[test]
fn turn_events_and_reply_turn_ids_round_trip() {
    for (kind, extra) in [
        ("queued", json!({"position":0})),
        ("user", json!({"text":"hello"})),
        ("started", json!({})),
        ("delta", json!({"text":"part"})),
        ("tool", json!({"tool":"search"})),
        ("final", json!({"text":"done","aborted":false})),
        ("error", json!({"code":"internal","message":"failed"})),
        ("cancelled", json!({})),
    ] {
        let mut payload = json!({"turn_id":42,"origin":"client","kind":kind,"conversation_id":"c"});
        payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let event = envelope("control.turn.event", payload.clone());
        assert!(!matches!(event.message, Message::Unknown(_)), "{kind}");
        assert_eq!(event.refusal(), None);
        let encoded = encode_frame(&event).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), event);
    }
    let minimal = json!({"turn_id":0,"origin":"nova","kind":"started"});
    let event = envelope("control.turn.event", minimal.clone());
    assert_eq!(serde_json::from_str::<Value>(&encode_frame(&event).unwrap()).unwrap()["payload"], minimal);
    let bad = json!({"v":1,"id":"a","node":"n","type":"control.turn.event","payload":{"turn_id":1,"origin":"nova","kind":"future"}}).to_string();
    assert!(decode_frame(&bad).is_err());
    for payload in [json!({"ref":"a","kind":"final"}), json!({"ref":"a","kind":"final","turn_id":42})] {
        let reply = envelope("control.text.reply", payload.clone());
        let encoded = encode_frame(&reply).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap()["payload"], payload);
        assert_eq!(decode_frame(&encoded).unwrap(), reply);
    }
}

#[test]
fn control_text_validation_and_error_codes() {
    for text in [String::new(), "x".repeat(48 * 1024 + 1)] {
        assert_eq!(
            envelope("control.text.input", json!({"text":text})).refusal(),
            Some(ErrorCode::Invalid)
        );
    }
    assert_eq!(
        envelope("control.text.input", json!({"text":"x".repeat(48*1024)})).refusal(),
        None
    );
    let bad = json!({"v":1,"id":"a","node":"n","type":"control.text.reply","payload":{"ref":"a","kind":"bad"}}).to_string();
    assert!(decode_frame(&bad).is_err());
    for (code, expected) in [
        ("busy", ErrorCode::Busy),
        ("unauthorized", ErrorCode::Unauthorized),
        ("future", ErrorCode::Unknown),
    ] {
        let e = envelope("error", json!({"code":code,"message":"m","ref":null}));
        assert!(matches!(e.message, Message::Error(p) if p.code == expected));
    }
}
