use nova_core::brain::client::{BrainClient, BrainError};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

type Input = BufReader<ReadHalf<DuplexStream>>;
fn setup() -> (BrainClient, Input, WriteHalf<DuplexStream>) {
    let (client, brain) = tokio::io::duplex(16384);
    let (r, w) = tokio::io::split(client);
    let (br, bw) = tokio::io::split(brain);
    (BrainClient::new(r, w), BufReader::new(br), bw)
}
async fn recv(r: &mut Input) -> Value {
    let mut line = String::new();
    assert_ne!(r.read_line(&mut line).await.unwrap(), 0);
    serde_json::from_str(&line).unwrap()
}
async fn send(w: &mut WriteHalf<DuplexStream>, v: Value) {
    w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
}
async fn response(w: &mut WriteHalf<DuplexStream>, cmd: &Value, data: Value) {
    send(w, json!({"type":"response", "id":cmd["id"], "command":cmd["type"], "success":true, "data":data})).await;
}
async fn bounded<F: std::future::Future>(f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(20), f)
        .await
        .unwrap()
}
#[tokio::test]
async fn model_set_restores_previous_selection_on_level_failure() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let task = tokio::spawn(async move { client.apply_model("new", "model", "high").await });
        let idle = recv(&mut r).await; assert_eq!(idle["type"], "get_state");
        response(&mut w, &idle, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"model":{"provider":"old","id":"model"},"thinkingLevel":"low"})).await;
        let model = recv(&mut r).await; assert_eq!(model["type"], "set_model");
        response(&mut w, &model, json!({})).await;
        let level = recv(&mut r).await; assert_eq!(level["type"], "set_thinking_level");
        send(&mut w, json!({"type":"response","id":level["id"],"success":false,"error":"unsupported"})).await;
        let restore = recv(&mut r).await;
        assert_eq!(restore["type"], "set_model"); assert_eq!(restore["provider"], "old"); assert_eq!(restore["modelId"], "model");
        response(&mut w, &restore, json!({})).await;
        let restore_level = recv(&mut r).await;
        assert_eq!(restore_level["type"], "set_thinking_level"); assert_eq!(restore_level["level"], "low");
        response(&mut w, &restore_level, json!({})).await;
        assert!(matches!(task.await.unwrap(), Err(BrainError::Command(_))));
    }).await
}

#[tokio::test]
async fn model_set_restores_previous_selection_on_post_apply_state_failure() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let task = tokio::spawn(async move { client.apply_model("new", "model", "high").await });
        let idle = recv(&mut r).await;
        response(&mut w, &idle, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"model":{"provider":"old","id":"model"},"thinkingLevel":"low"})).await;
        for kind in ["set_model", "set_thinking_level"] {
            let command = recv(&mut r).await; assert_eq!(command["type"], kind);
            response(&mut w, &command, json!({})).await;
        }
        let state = recv(&mut r).await; assert_eq!(state["type"], "get_state");
        send(&mut w, json!({"type":"response","id":state["id"],"success":false,"error":"state failed"})).await;
        let restore = recv(&mut r).await; assert_eq!(restore["type"], "set_model"); assert_eq!(restore["provider"], "old");
        response(&mut w, &restore, json!({})).await;
        let level = recv(&mut r).await; assert_eq!(level["type"], "set_thinking_level"); assert_eq!(level["level"], "low");
        response(&mut w, &level, json!({})).await;
        assert!(task.await.unwrap().is_err());
    }).await
}

#[tokio::test]
async fn model_set_non_control_waits_for_briefly_held_lock() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let ask_client = client.clone();
        let ask = tokio::spawn(async move { ask_client.ask("hello", Duration::from_secs(120)).await });
        let prompt = recv(&mut r).await;
        response(&mut w, &prompt, json!({"disposition":"started"})).await;
        let task = tokio::spawn(async move { client.apply_model("p", "m", "high").await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!task.is_finished(), "non-control model set must wait for the lock");
        send(&mut w, json!({"type":"agent_settled","aborted":false})).await;
        let last = recv(&mut r).await; assert_eq!(last["type"], "get_last_assistant_text");
        response(&mut w, &last, json!({"text":"done"})).await;
        assert_eq!(ask.await.unwrap().unwrap().text, "done");
        for (kind, data) in [
            ("get_state", json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"model":{"provider":"old","id":"m"},"thinkingLevel":"low"})),
            ("set_model", json!({})), ("set_thinking_level", json!({})),
            ("get_state", json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"high"})),
        ] { let command = recv(&mut r).await; assert_eq!(command["type"], kind); response(&mut w, &command, data).await; }
        assert_eq!(task.await.unwrap().unwrap()["model"]["provider"], "p");
    }).await
}

#[tokio::test]
async fn abandoned_model_set_before_mutation_is_not_applied() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let task = tokio::spawn(async move { client.apply_model("p", "m", "high").await });
        let state = recv(&mut r).await;
        assert_eq!(state["type"], "get_state");
        task.abort(); let _ = task.await;
        response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"model":{"provider":"old","id":"model"},"thinkingLevel":"low"})).await;
        assert!(tokio::time::timeout(Duration::from_millis(150), recv(&mut r)).await.is_err(), "abandoned request must not mutate");
    }).await
}

#[tokio::test]
async fn conversation_operations_without_supervised_directory_fail_closed() {
    bounded(async {
        let (client, mut r, _w) = setup();
        assert!(client.conversation_list(None).await.is_err());
        assert!(client.conversation_switch("../../other.jsonl".into()).await.is_err());
        assert!(tokio::time::timeout(Duration::from_millis(50), recv(&mut r)).await.is_err());
    }).await
}

#[tokio::test]
async fn compaction_override_or_invalid_state_keeps_chat_available() {
    bounded(async {
        for actual in [json!(false), Value::Null] {
            let (client, mut r, mut w) = setup();
            let peer = tokio::spawn(async move {
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state");
                response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":false})).await;
                let enable = recv(&mut r).await;
                assert_eq!(enable["type"], "set_auto_compaction");
                response(&mut w, &enable, Value::Null).await;
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state", "setter success must be verified");
                response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":actual})).await;
                let new = recv(&mut r).await;
                assert_eq!(new["type"], "new_session");
                response(&mut w, &new, json!({"cancelled":false})).await;
                let state = recv(&mut r).await;
                assert_eq!(state["type"], "get_state");
                response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"sessionId":"new"})).await;
                let prompt = recv(&mut r).await;
                assert_eq!(prompt["message"], "still available");
                response(&mut w, &prompt, json!({"disposition":"handled"})).await;
                let last = recv(&mut r).await;
                assert_eq!(last["type"], "get_last_assistant_text");
                response(&mut w, &last, json!({"text":"ok"})).await;
            });
            assert_eq!(client.conversation_new().await.unwrap(), json!({"id":"new"}));
            assert_eq!(client.ask("still available", Duration::from_secs(2)).await.unwrap().text, "ok");
            peer.await.unwrap();
        }
    }).await
}

#[tokio::test]
async fn conversation_new_enables_compaction_and_rejects_cancellation() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":false})).await;
            let enable = recv(&mut r).await;
            assert_eq!(enable["type"], "set_auto_compaction"); assert_eq!(enable["enabled"], true);
            response(&mut w, &enable, Value::Null).await;
            let verified = recv(&mut r).await; assert_eq!(verified["type"], "get_state");
            response(&mut w, &verified, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
            let new = recv(&mut r).await; assert_eq!(new["type"], "new_session");
            response(&mut w, &new, json!({"cancelled":true})).await;
            assert!(tokio::time::timeout(Duration::from_millis(50), recv(&mut r)).await.is_err());
        });
        assert!(client.conversation_new().await.is_err());
        peer.await.unwrap();
    }).await
}

#[tokio::test]
async fn conversation_new_uses_native_rpc_and_reports_id() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let peer = tokio::spawn(async move {
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            response(&mut w, &state, json!({"isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true,"sessionId":"old"})).await;
            let new = recv(&mut r).await;
            assert_eq!(new["type"], "new_session");
            response(&mut w, &new, json!({"cancelled":false})).await;
            let state = recv(&mut r).await;
            assert_eq!(state["type"], "get_state");
            response(&mut w, &state, json!({"sessionId":"new","isStreaming":false,"isCompacting":false,"autoCompactionEnabled":true})).await;
        });
        assert_eq!(client.conversation_new().await.unwrap(), json!({"id":"new"}));
        peer.await.unwrap();
    }).await
}

#[tokio::test]
async fn command_roundtrip_and_failure() {
    bounded(async {
    let (client, mut r, mut w) = setup();
    let peer = tokio::spawn(async move {
        let c = recv(&mut r).await; assert_eq!(c["type"], "hello");
        response(&mut w, &c, json!({"ok":1})).await;
        let c = recv(&mut r).await;
        send(&mut w, json!({"type":"response","id":c["id"],"command":"bad","success":false,"error":"oops"})).await;
    });
    assert_eq!(client.command(json!({"type":"hello"})).await.unwrap(), json!({"ok":1}));
    assert!(matches!(client.command(json!({"type":"bad"})).await, Err(BrainError::Command(s)) if s == "oops"));
    peer.await.unwrap();
}).await
}
#[tokio::test]
async fn ask_started_and_handled() {
    bounded(async {
    let (client, mut r, mut w) = setup();
    let peer = tokio::spawn(async move {
        let c = recv(&mut r).await; assert_eq!(c["message"], "hello");
        response(&mut w, &c, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"fallback"}})).await;
        send(&mut w, json!({"type":"tool_execution_start","toolName":"read"})).await;
        send(&mut w, json!({"type":"agent_settled","aborted":false})).await;
        let c = recv(&mut r).await; assert_eq!(c["type"], "get_last_assistant_text"); response(&mut w, &c, json!({"text":"answer"})).await;
        let c = recv(&mut r).await; response(&mut w, &c, json!({"disposition":"handled"})).await;
        let c = recv(&mut r).await; assert_eq!(c["type"], "get_last_assistant_text"); response(&mut w, &c, json!({"text":null})).await;
    });
    let result = client.ask("hello", Duration::from_secs(2)).await.unwrap();
    assert_eq!(result.text, "answer"); assert_eq!(result.tools, ["read"]); assert!(!result.aborted);
    let result = client.ask("handled", Duration::from_secs(2)).await.unwrap(); assert_eq!(result.text, "");
    peer.await.unwrap();
}).await
}
#[tokio::test]
async fn model_failures_and_last_assistant_message() {
    bounded(async {
        for (events, expected) in [
            (vec![json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"model unavailable"}})], Some("model unavailable")),
            (vec![json!({"type":"auto_retry_end","success":false,"finalError":"retry exhausted"})], Some("retry exhausted")),
            (vec![json!({"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"transient"}}), json!({"type":"message_end","message":{"role":"assistant","stopReason":"stop"}}), json!({"type":"message_end","message":{"role":"user","stopReason":"error","errorMessage":"ignore"}})], None),
        ] {
            let (client, mut r, mut w) = setup();
            let peer = tokio::spawn(async move {
                let prompt = recv(&mut r).await;
                response(&mut w, &prompt, json!({"disposition":"started"})).await;
                for event in events { send(&mut w, event).await; }
                send(&mut w, json!({"type":"agent_settled","aborted":false})).await;
                if expected.is_none() {
                    let next = recv(&mut r).await;
                    assert_eq!(next["type"], "get_last_assistant_text");
                    response(&mut w, &next, json!({"text":"answer"})).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            });
            let result = client.ask("hello", Duration::from_secs(2)).await;
            if let Some(message) = expected {
                assert_eq!(format!("{:?}", result.unwrap_err()), format!("Model({message:?})"));
            } else {
                assert_eq!(result.unwrap().text, "answer");
            }
            peer.await.unwrap();
        }
    }).await
}

#[tokio::test]
async fn dialog_is_broadcast_and_cancelled() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let mut events = client.subscribe();
        send(
            &mut w,
            json!({"type":"extension_ui_request","id":"dialog","method":"confirm"}),
        )
        .await;
        assert_eq!(events.recv().await.unwrap()["id"], "dialog");
        assert_eq!(
            recv(&mut r).await,
            json!({"type":"extension_ui_response","id":"dialog","cancelled":true})
        );
    })
    .await
}
#[tokio::test]
async fn timeout_sends_abort() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let peer = tokio::spawn(async move {
            let c = recv(&mut r).await;
            response(&mut w, &c, json!({"disposition":"started"})).await;
            let c = recv(&mut r).await;
            assert_eq!(c["type"], "abort");
        });
        assert!(matches!(
            client.ask("wait", Duration::from_millis(50)).await,
            Err(BrainError::Timeout)
        ));
        peer.await.unwrap();
    })
    .await
}
#[tokio::test]
async fn dropped_run_is_aborted_and_next_ask_waits_for_settle() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.ask("first", Duration::from_secs(5)).await }
        });
        let prompt = recv(&mut r).await;
        response(&mut w, &prompt, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"agent_start"})).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        first.abort();
        assert_eq!(recv(&mut r).await["type"], "abort");
        let second =
            tokio::spawn(async move { client.ask("second", Duration::from_secs(5)).await });
        assert_eq!(recv(&mut r).await["type"], "abort");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), recv(&mut r))
                .await
                .is_err()
        );
        send(&mut w, json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"first answer"}})).await;
        send(&mut w, json!({"type":"agent_settled"})).await;
        let prompt = recv(&mut r).await;
        assert_eq!(prompt["message"], "second");
        response(&mut w, &prompt, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"agent_settled"})).await;
        let last = recv(&mut r).await;
        assert_eq!(last["type"], "get_last_assistant_text");
        response(&mut w, &last, json!({"text":"second answer"})).await;
        assert_eq!(second.await.unwrap().unwrap().text, "second answer");
    })
    .await
}

#[tokio::test]
async fn rejected_prompt_does_not_block_next_ask() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let peer = tokio::spawn(async move {
            let first = recv(&mut r).await;
            send(&mut w, json!({"type":"response","id":first["id"],"success":false,"error":"rejected","data":{"disposition":"started"}})).await;
            assert_eq!(recv(&mut r).await["type"], "abort");
            let second = recv(&mut r).await;
            assert_eq!(second["message"], "second");
            response(&mut w, &second, json!({"disposition":"started"})).await;
            send(&mut w, json!({"type":"agent_settled"})).await;
            let last = recv(&mut r).await;
            assert_eq!(last["type"], "get_last_assistant_text");
            response(&mut w, &last, json!({"text":"second answer"})).await;
        });
        assert!(matches!(client.ask("first", Duration::from_secs(1)).await, Err(BrainError::Command(s)) if s == "rejected"));
        assert_eq!(client.ask("second", Duration::from_secs(1)).await.unwrap().text, "second answer");
        peer.await.unwrap();
    }).await
}

#[tokio::test]
async fn timeout_waits_for_settle() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let task = tokio::spawn({
            let client = client.clone();
            async move { client.ask("wait", Duration::from_millis(100)).await }
        });
        let prompt = recv(&mut r).await;
        response(&mut w, &prompt, json!({"disposition":"started"})).await;
        assert_eq!(recv(&mut r).await["type"], "abort");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!task.is_finished(), "timeout returned before settlement");
        send(&mut w, json!({"type":"agent_settled"})).await;
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap(),
            Err(BrainError::Timeout)
        ));
    })
    .await
}
async fn pre_ack_abandonment(timeout_first: bool) {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.ask("first", if timeout_first { Duration::from_millis(80) } else { Duration::from_secs(5) }).await }
        });
        let prompt = recv(&mut r).await;
        assert_eq!(prompt["message"], "first");
        if !timeout_first { first.abort(); }
        assert_eq!(recv(&mut r).await["type"], "abort");
        let second = tokio::spawn(async move { client.ask("second", Duration::from_secs(3)).await });
        if !timeout_first { assert_eq!(recv(&mut r).await["type"], "abort"); }
        assert!(tokio::time::timeout(Duration::from_millis(50), recv(&mut r)).await.is_err(), "second prompt sent before old run settled");
        response(&mut w, &prompt, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"agent_start"})).await;
        send(&mut w, json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"old"}})).await;
        send(&mut w, json!({"type":"agent_settled"})).await;
        if timeout_first { assert!(matches!(first.await.unwrap(), Err(BrainError::Timeout))); }
        let next = loop { let c = recv(&mut r).await; if c["type"] != "abort" { break c; } };
        assert_eq!(next["message"], "second");
        response(&mut w, &next, json!({"disposition":"started"})).await;
        send(&mut w, json!({"type":"agent_settled"})).await;
        let last = recv(&mut r).await;
        assert_eq!(last["type"], "get_last_assistant_text");
        response(&mut w, &last, json!({"text":"new"})).await;
        assert_eq!(second.await.unwrap().unwrap().text, "new");
    }).await
}

#[tokio::test]
async fn dropped_before_prompt_ack_waits_for_old_run() {
    pre_ack_abandonment(false).await
}

#[tokio::test]
async fn timeout_before_prompt_ack_waits_for_old_run() {
    pre_ack_abandonment(true).await
}

#[tokio::test]
async fn unanswered_prompt_bounds_next_gate() {
    bounded(async {
        let (client, mut r, _w) = setup();
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.ask("first", Duration::from_secs(5)).await }
        });
        assert_eq!(recv(&mut r).await["message"], "first");
        first.abort();
        assert_eq!(recv(&mut r).await["type"], "abort");
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            client.ask("second", Duration::from_millis(80)),
        )
        .await
        .expect("gate hung");
        assert!(matches!(result, Err(BrainError::Timeout)));
        assert_eq!(recv(&mut r).await["type"], "abort");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), recv(&mut r))
                .await
                .is_err()
        );
    })
    .await
}

#[tokio::test]
async fn unknown_prompt_dispositions_do_not_block_next_ask() {
    bounded(async {
        for data in [json!({}), json!({"disposition":"mystery"})] {
            let (client, mut r, mut w) = setup();
            let first = tokio::spawn({
                let client = client.clone();
                async move { client.ask("first", Duration::from_secs(2)).await }
            });
            let prompt = recv(&mut r).await;
            response(&mut w, &prompt, data).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            first.abort();
            assert_eq!(recv(&mut r).await["type"], "abort");
            let second =
                tokio::spawn(async move { client.ask("second", Duration::from_millis(300)).await });
            let prompt = recv(&mut r).await;
            assert_eq!(prompt["message"], "second");
            response(&mut w, &prompt, json!({"disposition":"handled"})).await;
            let last = recv(&mut r).await;
            response(&mut w, &last, json!({"text":"answer"})).await;
            assert_eq!(second.await.unwrap().unwrap().text, "answer");
        }
    })
    .await
}

#[tokio::test]
async fn unanswered_run_recovers_after_inactivity() {
    bounded(async {
        let (client_io, brain) = tokio::io::duplex(16384);
        let (r, w) = tokio::io::split(client_io);
        let (br, mut bw) = tokio::io::split(brain);
        let mut br = BufReader::new(br);
        let client =
            BrainClient::with_timeouts(r, w, Duration::from_millis(150), Duration::from_millis(50));
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.ask("first", Duration::from_secs(2)).await }
        });
        assert_eq!(recv(&mut br).await["message"], "first");
        first.abort();
        assert_eq!(recv(&mut br).await["type"], "abort");
        assert!(matches!(
            client.ask("gated", Duration::from_millis(30)).await,
            Err(BrainError::Timeout)
        ));
        assert_eq!(recv(&mut br).await["type"], "abort");
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(matches!(
            client.ask("reset", Duration::from_millis(30)).await,
            Err(BrainError::Timeout)
        ));
        assert_eq!(recv(&mut br).await["type"], "abort");
        let next = tokio::spawn(async move { client.ask("next", Duration::from_secs(1)).await });
        let prompt = recv(&mut br).await;
        assert_eq!(prompt["message"], "next");
        response(&mut bw, &prompt, json!({"disposition":"handled"})).await;
        let last = recv(&mut br).await;
        response(&mut bw, &last, json!({"text":"answer"})).await;
        assert_eq!(next.await.unwrap().unwrap().text, "answer");
    })
    .await
}

#[tokio::test]
async fn unknown_disposition_after_start_keeps_gate_closed() {
    bounded(async {
        let (client, mut r, mut w) = setup();
        let first = tokio::spawn({
            let client = client.clone();
            async move { client.ask("first", Duration::from_secs(2)).await }
        });
        let prompt = recv(&mut r).await;
        send(&mut w, json!({"type":"agent_start"})).await;
        response(&mut w, &prompt, json!({"disposition":"unknown"})).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        first.abort();
        assert_eq!(recv(&mut r).await["type"], "abort");
        assert!(matches!(
            client.ask("second", Duration::from_millis(50)).await,
            Err(BrainError::Timeout)
        ));
        assert_eq!(recv(&mut r).await["type"], "abort");
        send(&mut w, json!({"type":"agent_settled"})).await;
    })
    .await
}

#[tokio::test]
async fn eof_closes_pending() {
    bounded(async {
        let (client, mut r, w) = setup();
        let peer = tokio::spawn(async move {
            let _ = recv(&mut r).await;
            drop(w);
        });
        assert!(matches!(
            client.command(json!({"type":"x"})).await,
            Err(BrainError::Closed)
        ));
        peer.await.unwrap();
    })
    .await
}
#[tokio::test]
async fn unicode_separator_is_not_a_line_break() {
    bounded(async {
        let (client, _r, mut w) = setup();
        let mut events = client.subscribe();
        w.write_all("{\"type\":\"event\",\"text\":\"a\u{2028}b\"}\r\n".as_bytes())
            .await
            .unwrap();
        assert_eq!(events.recv().await.unwrap()["text"], "a\u{2028}b");
    })
    .await
}
