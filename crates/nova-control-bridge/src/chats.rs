use crate::transcript;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const UNCERTAIN_REASON: &str = "No se pudo confirmar la conversación activa. Elegí una conversación o iniciá una nueva antes de enviar mensajes.";

#[derive(Default)]
pub struct Chats {
    pub transcript: nova_control_app::Transcript,
    pub turns: nova_control_app::TurnTranscript,
    pub streams: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    pub asks: HashMap<String, Vec<Value>>,
    pub resolved: HashSet<i64>,
    pub in_flight: HashSet<i64>,
    pub version: u64,
    pub choices: transcript::Choices,
    pub retained_pushes: Vec<Value>,
    pub history: Vec<Value>,
    pub conversation_id: Option<String>,
    pub conversation_revision: u64,
    pub mutation_in_progress: bool,
    pub history_watermark: Option<u64>,
    pub included_local: HashSet<u64>,
    pub conversation_uncertain: bool,
    pub gate: transcript::Gate,
}
impl Chats {
    pub fn add_event_messages(&self, value: &mut Value) {
        if self.version % 64 == 0 || !matches!(value["kind"].as_str(), Some("delta" | "tool" | "queued")) {
            value["messages"] = self.messages();
        }
    }
    pub fn begin_conversation(&mut self) -> bool {
        if !self.gate.start_mutation() { return false; }
        self.conversation_uncertain = true;
        self.mutation_in_progress = true;
        self.conversation_revision += 1;
        true
    }
    pub fn start_chat(&mut self) -> Result<(), &'static str> {
        if self.conversation_uncertain { return Err(UNCERTAIN_REASON); }
        if !self.gate.start_chat() { return Err("Hay una conversación en curso"); }
        Ok(())
    }
    pub fn resolve(&mut self, id: i64) {
        self.resolved.insert(id);
        for asks in self.asks.values_mut() {
            asks.retain(|ask| ask["attention_id"].as_i64() != Some(id));
        }
    }
    pub fn messages(&self) -> Value {
        let mut messages = json!(self.transcript.messages());
        messages.as_array_mut().unwrap().extend(self.turns.to_messages().into_iter().map(|message| json!(message)));
        if let Some(messages) = messages.as_array_mut() {
            for message in messages.iter_mut() {
                if message["origin"] == "push" {
                    if let Some(asks) = message["chat_id"].as_str().and_then(|id| self.asks.get(id))
                    {
                        message["asks"] = json!(asks);
                    }
                }
            }
            self.choices.insert_into(
                messages,
                |choice| json!({"role":"user", "origin":"choice", "text":choice, "lines":[]}),
            );
            let retained = self.retained_pushes.iter().filter_map(|message| {
                let mut message = message.clone();
                let asks = message["chat_id"].as_str().and_then(|id| self.asks.get(id))?;
                if asks.is_empty() { return None; }
                message["asks"] = json!(asks);
                Some(message)
            });
            messages.splice(0..0, retained);
            messages.splice(0..0, self.history.iter().cloned());
        }
        messages
    }
    pub fn apply_conversation(&mut self, result: &mut Value, switched: bool) -> Result<(), String> {
        let history = if switched {
            let items = result.get("messages").and_then(Value::as_array)
                .ok_or_else(|| "La conversación no incluye historial".to_string())?;
            items.iter().map(|message| {
                let role = message.get("role").and_then(Value::as_str)
                    .filter(|role| *role == "user" || *role == "assistant")
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                let text = message.get("text").and_then(Value::as_str)
                    .ok_or_else(|| "Historial de conversación inválido".to_string())?;
                Ok(json!({"role":role, "origin":"history", "text":text, "lines":[]}))
            }).collect::<Result<Vec<_>, String>>()?
        } else {
            Vec::new()
        };
        for (id, turn) in &self.turns.turns {
            if turn.local && !turn.finished { self.included_local.insert(*id); }
        }
        self.reset_transcript();
        self.history = history;
        self.conversation_id = result.get("id").and_then(Value::as_str).map(str::to_owned);
        self.conversation_revision += 1;
        self.history_watermark = None;
        result["messages"] = self.messages();
        result["transcript_version"] = json!(self.version);
        self.conversation_uncertain = false;
        Ok(())
    }
    pub fn apply_changed(&mut self, value: &Value) -> Result<(), String> {
        let mut result = value.clone();
        self.apply_conversation(&mut result, true)
    }
    pub fn apply_history(&mut self, value: &Value) -> Result<(), String> {
        let watermark = value.get("last_turn_id").and_then(Value::as_u64)
            .ok_or_else(|| "Historial de conversación inválido".to_string())?;
        let id = value.get("id").and_then(Value::as_str)
            .ok_or_else(|| "Historial de conversación inválido".to_string())?;
        let same = self.conversation_id.as_deref().is_none_or(|old| old == id);
        // Validate before touching live turns.
        let mut validated = Chats::default();
        validated.apply_changed(value)?;
        let mut turns = std::mem::take(&mut self.turns);
        for (id, turn) in &turns.turns {
            let terminal = matches!(turn.state, nova_control_app::TurnState::Done | nova_control_app::TurnState::Cancelled | nova_control_app::TurnState::Error);
            if turn.local && !turn.finished {
                if same && *id <= watermark && terminal {
                    self.included_local.remove(id);
                    self.gate.finish_chat();
                    self.streams.remove(&id.to_string());
                } else if !same {
                    self.included_local.insert(*id);
                }
            }
        }
        turns.turns.retain(|id, turn| same && (*id > watermark || (!turn.finished && matches!(turn.state, nova_control_app::TurnState::Queued | nova_control_app::TurnState::Running))));
        if let Some(running) = value.get("running_turn_id").and_then(Value::as_u64) {
            for (id, turn) in &mut turns.turns {
                if *id <= watermark && *id != running && matches!(turn.state, nova_control_app::TurnState::Running) {
                    turn.state = nova_control_app::TurnState::Done;
                    turn.position = None;
                    if turn.local && !turn.finished {
                        turn.finished = true;
                        self.included_local.remove(id);
                        self.gate.finish_chat();
                        self.streams.remove(&id.to_string());
                    }
                }
            }
        }
        self.apply_changed(value)?;
        self.turns = turns;
        self.history_watermark = Some(watermark);
        Ok(())
    }
    pub fn discard_included_turn(&self, id: u64) -> bool {
        self.history_watermark.is_some_and(|watermark| id <= watermark) && !self.turns.turns.contains_key(&id)
    }
    pub fn reset_transcript(&mut self) {
        self.retained_pushes = self.messages().as_array().unwrap().iter()
            .filter(|message| message["origin"] == "push"
                && message["asks"].as_array().is_some_and(|asks| !asks.is_empty()))
            .cloned().collect();
        self.transcript = Default::default();
        self.turns.reset();
        self.history.clear();
        self.choices = Default::default();
        self.version += 1;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nova_control_core::ChatEvent;

    #[test]
    fn incremental_payloads_and_periodic_snapshots() {
        let mut chats = Chats::default();
        chats.version = 1;
        let mut delta = json!({"kind":"delta"});
        chats.add_event_messages(&mut delta);
        assert!(delta.get("messages").is_none());
        let mut final_event = json!({"kind":"final"});
        chats.add_event_messages(&mut final_event);
        assert!(final_event["messages"].is_array());
        for kind in ["queued", "tool"] {
            let mut value = json!({"kind":kind});
            chats.add_event_messages(&mut value);
            assert!(value.get("messages").is_none());
        }
        chats.version = 64;
        chats.add_event_messages(&mut delta);
        assert!(delta["messages"].is_array());
    }

    #[test]
    fn history_snapshot_discards_included_turns_and_keeps_newer() {
        let mut chats = Chats::default();
        for id in [4, 5, 6] {
            let event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"user","text":format!("turn {id}")})).unwrap();
            chats.turns.apply_event(&event);
            if id <= 5 {
                let final_event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"final","text":"done"})).unwrap();
                chats.turns.apply_event(&final_event);
            }
        }
        chats.apply_history(&json!({"id":"a","messages":[{"role":"user","text":"history"}],"last_turn_id":5})).unwrap();
        assert_eq!(chats.conversation_id.as_deref(), Some("a"));
        assert_eq!(chats.messages()[0]["text"], "history");
        assert_eq!(chats.turns.turns.keys().copied().collect::<Vec<_>>(), vec![6]);
        assert_eq!(chats.version, 1);
    }

    #[test]
    fn history_reconciles_remote_live_turns_against_running_id() {
        for (running, expected) in [(6, nova_control_app::TurnState::Done), (5, nova_control_app::TurnState::Running)] {
            let mut chats = Chats::default();
            for id in [5, 7] {
                let event = serde_json::from_value(json!({"turn_id":id,"origin":"other","kind":"started"})).unwrap();
                chats.turns.apply_event(&event);
            }
            chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":running})).unwrap();
            assert_eq!(chats.turns.turns[&5].state, expected);
            assert_eq!(chats.turns.turns[&7].state, nova_control_app::TurnState::Running);
        }
    }

    #[test]
    fn history_keeps_local_queued_turn_and_stream() {
        let mut chats = Chats::default();
        let started = serde_json::from_value(json!({"turn_id":5,"origin":"other","kind":"started"})).unwrap();
        chats.turns.apply_event(&started);
        chats.start_chat().unwrap();
        chats.turns.register_local(6, "queued");
        let queued = serde_json::from_value(json!({"turn_id":6,"origin":"local","kind":"queued","position":1})).unwrap();
        chats.turns.apply_event(&queued);
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        chats.streams.insert("6".into(), sender);
        chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":5})).unwrap();
        assert_eq!(chats.turns.turns[&5].state, nova_control_app::TurnState::Running);
        assert_eq!(chats.turns.turns[&6].state, nova_control_app::TurnState::Queued);
        assert!(!chats.turns.turns[&6].finished);
        assert!(chats.streams.contains_key("6"));
        assert!(matches!(receiver.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
        assert!(!chats.begin_conversation());
    }

    #[test]
    fn partial_reconcile_clears_previously_included_local_before_late_reply() {
        let mut chats = Chats::default();
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(5, "local");
        chats.apply_changed(&json!({"id":"b","messages":[]})).unwrap();
        assert!(chats.included_local.contains(&5));
        // A delayed local registration can recreate a turn after the change.
        chats.turns.register_local(5, "local");
        chats.turns.turns.get_mut(&5).unwrap().state = nova_control_app::TurnState::Done;
        chats.apply_history(&json!({"id":"b","messages":[],"last_turn_id":5})).unwrap();
        assert!(!chats.included_local.contains(&5), "late reply must not release the same chat twice");
        assert!(chats.start_chat().is_ok());
        assert!(!chats.begin_conversation(), "the newly active chat must keep the gate closed");
    }

    #[test]
    fn history_finishes_lost_local_turn_once_and_removes_stream() {
        let mut chats = Chats::default();
        chats.start_chat().unwrap();
        chats.turns.register_local(5, "local");
        let event = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"started"})).unwrap();
        chats.turns.apply_event(&event);
        let (sender, _receiver) = tokio::sync::oneshot::channel();
        chats.streams.insert("5".into(), sender);
        let snapshot = json!({"id":"a","messages":[],"last_turn_id":6,"running_turn_id":6});
        chats.apply_history(&snapshot).unwrap();
        assert_eq!(chats.turns.turns[&5].state, nova_control_app::TurnState::Done);
        assert!(chats.turns.turns[&5].finished);
        assert!(!chats.streams.contains_key("5"));
        chats.start_chat().unwrap();
        chats.apply_history(&snapshot).unwrap();
        assert!(!chats.begin_conversation());
    }

    #[test]
    fn history_preserves_live_turn_below_watermark_and_finishes_stale_local() {
        let mut chats = Chats::default();
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(5, "live");
        let started = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"started"})).unwrap();
        chats.turns.apply_event(&started);
        assert!(chats.start_chat().is_ok());
        chats.turns.register_local(4, "stale");
        chats.turns.turns.get_mut(&4).unwrap().state = nova_control_app::TurnState::Done;
        let remote = serde_json::from_value(json!({"turn_id":3,"origin":"other","kind":"started"})).unwrap();
        chats.turns.apply_event(&remote);
        chats.apply_history(&json!({"id":"a","messages":[],"last_turn_id":5})).unwrap();
        assert!(chats.turns.turns.contains_key(&5));
        assert!(chats.turns.turns.contains_key(&3));
        assert!(!chats.discard_included_turn(3));
        assert!(!chats.included_local.contains(&5));
        assert!(!chats.turns.turns.contains_key(&4));
        assert!(!chats.included_local.contains(&4));
        assert!(!chats.discard_included_turn(5));
        assert!(chats.discard_included_turn(4));
        let delta = serde_json::from_value(json!({"turn_id":5,"origin":"local","kind":"delta","text":"more"})).unwrap();
        if !chats.discard_included_turn(5) { chats.turns.apply_event(&delta); }
        assert_eq!(chats.turns.turns[&5].assistant, "more");
        assert!(!chats.begin_conversation());
        chats.gate.finish_chat();
        assert!(chats.begin_conversation());
    }

    #[test]
    fn changed_push_replaces_id_history_and_turns() {
        let mut chats = Chats::default();
        chats.turns.register_local(1, "old");
        chats.apply_changed(&json!({"id":"b","messages":[{"role":"assistant","text":"new"}]})).unwrap();
        assert_eq!(chats.conversation_id.as_deref(), Some("b"));
        assert!(chats.turns.turns.is_empty());
        assert_eq!(chats.messages()[0]["text"], "new");
        assert_eq!(chats.version, 1);
    }

    #[test]
    fn uncertain_mutation_blocks_chat_until_confirmed_new_or_switch() {
        let mut chats = Chats::default();
        assert!(chats.begin_conversation());
        chats.gate.finish_mutation(); // lost acknowledgement / reconnect
        assert_eq!(chats.start_chat(), Err(UNCERTAIN_REASON));
        assert!(chats.begin_conversation());
        chats.apply_conversation(&mut json!({"id":"new"}), false).unwrap();
        chats.gate.finish_mutation();
        assert!(chats.start_chat().is_ok());
        chats.gate.finish_chat();
        assert!(chats.begin_conversation());
        assert!(chats.apply_conversation(&mut json!({"id":"old"}), true).is_err());
        chats.gate.finish_mutation();
        assert_eq!(chats.start_chat(), Err(UNCERTAIN_REASON));
        assert!(chats.begin_conversation());
        chats.apply_conversation(&mut json!({"id":"old","messages":[]}), true).unwrap();
        chats.gate.finish_mutation();
        assert!(chats.start_chat().is_ok());
    }

    #[test]
    fn switch_restores_history_across_new_and_later_snapshots() {
        let mut chats = Chats::default();
        chats.transcript.start("old", "old local turn");
        chats.transcript.apply_push("pending", &ChatEvent::Final { text: "question".into(), aborted: false });
        chats.asks.insert("pending".into(), vec![json!({"attention_id": 7})]);
        let history = json!([{"role":"user","text":"A question"}, {"role":"assistant","text":"A answer"}]);
        let mut switched = json!({"id":"A", "messages":history});
        chats.apply_conversation(&mut switched, true).unwrap();
        let a = switched["messages"].clone();
        assert_eq!(a[0]["role"], "user");
        assert_eq!(a[0]["text"], "A question");
        assert_eq!(a[1]["text"], "A answer");
        assert_eq!(a[2]["asks"][0]["attention_id"], 7);
        assert_eq!(chats.messages(), a);
        let mut new = json!({"id":"B"});
        chats.apply_conversation(&mut new, false).unwrap();
        assert_eq!(new["messages"].as_array().unwrap().len(), 1);
        assert_eq!(new["messages"][0]["asks"][0]["attention_id"], 7);
        chats.transcript.start("b", "B question");
        chats.transcript.apply("b", &ChatEvent::Final { text: "B answer".into(), aborted: false });
        let mut switched_again = json!({"id":"A", "messages":history});
        chats.apply_conversation(&mut switched_again, true).unwrap();
        assert_eq!(switched_again["messages"], a);
        chats.transcript.start("later", "later question");
        chats.transcript.apply("later", &ChatEvent::Final { text: "later answer".into(), aborted: false });
        let later = chats.messages();
        assert_eq!(later[0]["text"], "A question");
        assert_eq!(later[1]["text"], "A answer");
        assert_eq!(later[2]["asks"][0]["attention_id"], 7);
        assert_eq!(later[3]["text"], "later question");
        assert_eq!(later[4]["text"], "later answer");
        let version = chats.version;
        let mut missing = json!({"id":"A"});
        assert!(chats.apply_conversation(&mut missing, true).is_err());
        assert_eq!(chats.messages(), later);
        assert_eq!(chats.version, version);
        let mut malformed = json!({"id":"A", "messages":[{"role":"tool","text":"x"}]});
        assert!(chats.apply_conversation(&mut malformed, true).is_err());
        assert_eq!(chats.messages(), later);
        assert_eq!(chats.version, version);
    }

    #[test]
    fn switch_resets_shared_turns_and_preserves_history() {
        let mut chats = Chats::default();
        let event: nova_control_app::ControlTurnEvent = serde_json::from_value(json!({"turn_id": 9, "origin": "other", "kind": "user", "text": "old shared"})).unwrap();
        chats.turns.apply_event(&event);
        assert_eq!(chats.messages()[0]["text"], "old shared");
        let mut switched = json!({"id":"A", "messages":[{"role":"user","text":"history"}]});
        chats.apply_conversation(&mut switched, true).unwrap();
        assert_eq!(chats.messages().as_array().unwrap().len(), 1);
        assert_eq!(chats.messages()[0]["text"], "history");
        let mut later = event;
        later.turn_id = 10;
        later.text = Some("new shared".into());
        chats.turns.apply_event(&later);
        assert_eq!(chats.messages()[1]["text"], "new shared");
    }

    #[test]
    fn reset_keeps_only_pending_pushes_and_tracks_resolution() {
        let mut chats = Chats::default();
        chats.transcript.start("reply", "old chat");
        chats.choices.record(2, "old choice".into());
        chats.transcript.apply_push("pending", &ChatEvent::Final { text: "question".into(), aborted: false });
        chats.transcript.apply_push("done", &ChatEvent::Final { text: "old notification".into(), aborted: false });
        chats.asks.insert("pending".into(), vec![json!({"attention_id": 7})]);
        chats.version = 4;
        chats.reset_transcript();
        let messages = chats.messages();
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["chat_id"], "pending");
        assert_eq!(messages[0]["asks"][0]["attention_id"], 7);
        assert_eq!(chats.version, 5);
        chats.reset_transcript();
        assert_eq!(chats.messages().as_array().unwrap().len(), 1);
        chats.resolve(7);
        assert_eq!(chats.messages(), json!([]));
    }
}
