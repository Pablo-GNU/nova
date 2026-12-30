use nova_proto::{decode_frame, encode_frame, ErrorCode, DEFAULT_MAX_FRAME_BYTES};
use serde_json::{json, Value};

fn envelope(kind: &str, payload: Value) -> nova_proto::Envelope {
    decode_frame(&json!({"v":1,"id":"a","node":"n","type":kind,"payload":payload}).to_string()).unwrap()
}
fn question() -> Value { json!({"options":["A"],"question":{"multi":false,"free_text":false,"descriptions":["detail"],"checked":[false]}}) }
fn event() -> Value { json!({"session":"s","kind":"needs_you","title":"t","cwd":"/tmp","since":1,"options":["A"],"question":{"multi":false,"free_text":false,"descriptions":[null],"checked":[false],"position":1,"total":2,"following":[question()]}}) }

#[test]
fn questions_roundtrip_and_refusals() {
    let payload = event();
    let e = envelope("attention.event", payload.clone());
    assert_eq!(e.refusal(), None);
    assert_eq!(serde_json::from_str::<Value>(&encode_frame(&e).unwrap()).unwrap()["payload"], payload);
    let mut max = event(); max["question"]["total"] = json!(16); max["question"]["following"] = json!(vec![question();15]); assert_eq!(envelope("attention.event",max).refusal(),None);
    let mut variants = vec![];
    let mut p = event(); p["question"]["following"] = json!(vec![question();16]); variants.push(p);
    for (field, value) in [("position",json!(2)),("total",json!(3))] { let mut p=event(); p["question"][field]=value; variants.push(p); }
    for (field, value) in [("options",json!([])),("options",json!(vec!["a";17])),("options",json!(["x".repeat(201)]))] { let mut p=event(); p["question"]["following"][0][field]=value; variants.push(p); }
    for (field, value) in [("descriptions",json!([])),("descriptions",json!(["x".repeat(501)])),("checked",json!([])),("header",json!("x".repeat(81))), ("text",json!("x".repeat(16385))), ("following",json!([question()]))] { let mut p=event(); p["question"]["following"][0]["question"][field]=value; variants.push(p); }
    for p in variants { assert_eq!(envelope("attention.event",p.clone()).refusal(),Some(ErrorCode::Invalid),"{p}"); }
}

#[test]
fn answers_compatibility_and_refusals() {
    for (kind, base) in [("session.answer",json!({"session":"s","question":"q","value":"A"})),("session.answer.verified",json!({"session":"s","question":"q","value":"A"})),("control.session.answer",json!({"node":"n","session":"s","question":"q","value":"A"})),("control.attention.answer",json!({"attention_id":1,"value":"A"}))] {
        let e=envelope(kind,base.clone());
        assert_eq!(serde_json::from_str::<Value>(&encode_frame(&e).unwrap()).unwrap()["payload"],base);
        let mut p=base.clone(); p["following"]=json!([{"values":["B"],"value":"text"}]);
        let mut e=envelope(kind,p.clone()); e.crit=Some(vec!["following".into()]); assert_eq!(e.refusal(),None); assert_eq!(serde_json::from_str::<Value>(&encode_frame(&e).unwrap()).unwrap()["payload"],p);
        let mut max=base.clone(); max["following"]=json!(vec![json!({"value":"x"});15]); assert_eq!(envelope(kind,max).refusal(),None);
        for invalid in [json!([{}]),json!([{"values":[],"value":""}]),json!([{"values":["a","a"]}]),json!([{"values":vec!["a";17]}]),json!([{"values":["x".repeat(201)]}]),json!(vec![json!({"value":"x"});16])] { let mut p=base.clone(); p["following"]=invalid; assert_eq!(envelope(kind,p).refusal(),Some(ErrorCode::Invalid),"{kind}"); }
        if kind != "control.attention.answer" { for field in ["confirmed","cancelled"] { let mut p=base.clone(); p.as_object_mut().unwrap().remove("value"); p[field]=json!(true); p["following"]=json!([{"value":"x"}]); assert_eq!(envelope(kind,p).refusal(),Some(ErrorCode::Invalid)); } let mut p=base.clone(); p.as_object_mut().unwrap().remove("value"); p["following"]=json!([{"value":"x"}]); assert_eq!(envelope(kind,p).refusal(),Some(ErrorCode::Invalid)); }
    }
}

#[test]
fn realistic_questionnaire_fits_frame() {
    let mut p=event(); let q=json!({"options":["Red","Blue","Green","Yellow"],"question":{"text":"Which colour do you prefer?","descriptions":["A warm colour","A cool colour","A natural colour","A bright colour"],"checked":[false,false,false,false]}}); p["options"]=q["options"].clone(); p["question"]["descriptions"]=q["question"]["descriptions"].clone(); p["question"]["checked"]=q["question"]["checked"].clone(); p["question"]["total"]=json!(4); p["question"]["following"]=json!([q.clone(),q.clone(),q]); let e=envelope("attention.event",p); assert_eq!(e.refusal(),None); assert!(encode_frame(&e).unwrap().len() < DEFAULT_MAX_FRAME_BYTES);
}
