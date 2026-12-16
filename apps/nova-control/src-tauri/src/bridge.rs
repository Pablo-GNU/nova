use futures_util::StreamExt;
use nova_control_core::{ChatEvent, ConnState, ControlClient, Platform, Status};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager};

pub struct Bridge {
    snapshot: Mutex<Value>,
    client: Mutex<Option<Arc<ControlClient>>>,
    chats: Mutex<Chats>,
    next_chat: AtomicU64,
}
#[derive(Default)]
struct Chats {
    transcript: nova_control_app::Transcript,
    streams: HashMap<String, tokio::sync::oneshot::Sender<()>>,
}
impl Default for Bridge {
    fn default() -> Self {
        Self {
            snapshot: Mutex::new(json!({"screen":"loading", "connection":"Conectando"})),
            client: Mutex::new(None),
            chats: Mutex::new(Chats::default()),
            next_chat: AtomicU64::new(1),
        }
    }
}
fn publish(app: &tauri::AppHandle, event: &str, value: Value) {
    let state = app.state::<Bridge>();
    state.snapshot.lock().unwrap()[event] = value.clone();
    let _ = app.emit(event, value);
}
fn state_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    nova_control_core::state_path(
        if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Other
        },
        local.as_deref(),
        xdg.as_deref(),
        home.as_deref(),
    )
    .ok_or_else(|| "No se encuentra el directorio de estado".into())
}
fn fail(app: &tauri::AppHandle, error: String) {
    publish(
        app,
        "conn-state",
        json!({"state":"Sin conexión", "reason":error}),
    );
}
pub async fn start(app: tauri::AppHandle) {
    if let Err(e) = run(app.clone()).await {
        fail(&app, e);
    }
}
async fn run(app: tauri::AppHandle) -> Result<(), String> {
    let dir = state_dir()?;
    let status = nova_control_core::status(&dir).map_err(|e| e.to_string())?;
    if nova_control_app::screen_state(&status) == nova_control_app::ScreenState::Pairing {
        let settings = nova_control_app::settings(&dir)?;
        let fingerprint = match status {
            Status::Pending { fingerprint } => fingerprint,
            _ => nova_control_core::fingerprint(&dir).map_err(|e| e.to_string())?,
        };
        publish(
            &app,
            "pairing",
            json!({"active":true,"fingerprint":fingerprint,"endpoint":settings.listen.to_string()}),
        );
        let handle = app.clone();
        nova_control_core::pair(&dir, settings.listen, "nova-control", move |announcement| {
            publish(&handle, "pairing", json!({"active":true,"fingerprint":announcement.fingerprint,"endpoint":announcement.endpoint}));
        }).await.map_err(|e| e.to_string())?;
    }
    publish(&app, "pairing", json!({"active":false}));
    let client = Arc::new(
        ControlClient::connect(&dir)
            .await
            .map_err(|e| e.to_string())?,
    );
    let mut changes = client.subscribe_attention();
    let mut connection = client.connection_state();
    *app.state::<Bridge>().client.lock().unwrap() = Some(client.clone());
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let current = connection.borrow().clone();
            let payload = match current {
                ConnState::Connected => json!({"state":"Conectado"}),
                ConnState::Connecting => json!({"state":"Conectando"}),
                ConnState::Offline { reason } => json!({"state":"Sin conexión", "reason":reason}),
            };
            publish(&handle, "conn-state", payload);
            if connection.changed().await.is_err() {
                break;
            }
        }
    });
    loop {
        match changes.recv().await {
            Ok(change) => {
                let (attention, tooltip) = nova_control_app::tray_state(change.counts.attention);
                let _ = super::set_attention(&app, attention);
                if let Some(tray) = app.tray_by_id("main-tray") {
                    let _ = tray.set_tooltip(Some(tooltip));
                }
                publish(&app, "attention-changed", json!(change));
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                publish(&app, "attention-changed", json!({}));
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    Ok(())
}
fn client(app: &tauri::AppHandle) -> Result<Arc<ControlClient>, String> {
    app.state::<Bridge>()
        .client
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| "Sin conexión".into())
}
#[tauri::command]
pub fn bridge_snapshot(app: tauri::AppHandle) -> Value {
    app.state::<Bridge>().snapshot.lock().unwrap().clone()
}
fn chat_event(app: &tauri::AppHandle, id: &str, event: ChatEvent) -> bool {
    let state = app.state::<Bridge>();
    let mut chats = state.chats.lock().unwrap();
    let (mut value, done) = match &event {
        ChatEvent::Tool { name } => (json!({"kind":"tool", "tool":name}), false),
        ChatEvent::Delta { text } => (json!({"kind":"delta", "text":text}), false),
        ChatEvent::Final { text, aborted } => (
            json!({"kind":"final", "text":text, "aborted":aborted}),
            true,
        ),
        ChatEvent::Error { code, message } => (
            json!({"kind":"error", "code":code, "message":message}),
            true,
        ),
    };
    chats.transcript.apply(id, &event);
    if done {
        chats.streams.remove(id);
    }
    value["chat_id"] = json!(id);
    value["messages"] = json!(chats.transcript.messages());
    let _ = app.emit("chat-event", value);
    done
}

#[tauri::command]
pub async fn chat_send(app: tauri::AppHandle, text: String) -> Result<String, String> {
    nova_control_app::validate_chat(&text).map_err(str::to_string)?;
    let client = client(&app)?;
    let state = app.state::<Bridge>();
    let id = state.next_chat.fetch_add(1, Ordering::Relaxed).to_string();
    let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
    {
        let mut chats = state.chats.lock().unwrap();
        chats.transcript.start(&id, &text);
        chats.streams.insert(id.clone(), cancel);
    }
    let task_id = id.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut stream = tokio::select! {
            stream = client.ask(&text, None) => stream,
            _ = &mut cancelled => {
                chat_event(&handle, &task_id, ChatEvent::Error { code: "cancelled".into(), message: "cancelled".into() });
                return;
            }
        };
        loop {
            let event = tokio::select! {
                event = stream.next() => event,
                _ = &mut cancelled => {
                    drop(stream);
                    chat_event(&handle, &task_id, ChatEvent::Error { code: "cancelled".into(), message: "cancelled".into() });
                    return;
                }
            };
            match event {
                Some(event) if chat_event(&handle, &task_id, event.clone()) => return,
                Some(_) => {}
                None => {
                    chat_event(
                        &handle,
                        &task_id,
                        ChatEvent::Error {
                            code: "offline".into(),
                            message: "Conexión perdida".into(),
                        },
                    );
                    return;
                }
            }
        }
    });
    Ok(id)
}

#[tauri::command]
pub fn chat_cancel(app: tauri::AppHandle, chat_id: String) {
    if let Some(cancel) = app
        .state::<Bridge>()
        .chats
        .lock()
        .unwrap()
        .streams
        .remove(&chat_id)
    {
        let _ = cancel.send(());
    }
}

#[tauri::command]
pub async fn attention_list(app: tauri::AppHandle) -> Result<Value, String> {
    let list = client(&app)?
        .attention_list(false)
        .await
        .map_err(|e| e.to_string())?;
    let (attention, tooltip) = nova_control_app::tray_state(list.counts.attention);
    let _ = super::set_attention(&app, attention);
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some(tooltip));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    let mut value = serde_json::to_value(&list).map_err(|e| e.to_string())?;
    if let Some(items) = value["items"].as_array_mut() {
        for (item, original) in items.iter_mut().zip(&list.items) {
            item["kind_label"] = json!(nova_control_app::kind_label(&original.kind));
            item["age"] = json!(nova_control_app::age(
                if original.since > 0 {
                    original.since
                } else {
                    original.created_at
                },
                now
            ));
        }
    }
    Ok(value)
}
#[tauri::command]
pub async fn nodes_list(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    let configured = nova_control_app::settings(&state_dir()?)?.nodes;
    let attention = client(&app)?
        .attention_list(true)
        .await
        .map_err(|e| e.to_string())?;
    let nodes = attention
        .items
        .into_iter()
        .map(|item| item.node)
        .collect::<Vec<_>>();
    Ok(nova_control_app::merge_nodes(&configured, &nodes))
}

#[tauri::command]
pub async fn session_list(app: tauri::AppHandle, node: String) -> Result<Value, String> {
    let result = client(&app)?
        .session_list(&node)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!(result))
}

#[tauri::command]
pub async fn session_read(
    app: tauri::AppHandle,
    node: String,
    session: String,
    since: Option<u64>,
) -> Result<Value, String> {
    let result = client(&app)?
        .session_read(&node, &session, since, None)
        .await
        .map_err(|e| e.to_string())?;
    let lines: Vec<_> = result
        .records
        .iter()
        .flat_map(|entry| nova_control_app::render_session_record(&entry.record))
        .collect();
    let questions: Vec<_> = result
        .questions
        .iter()
        .flat_map(nova_control_app::render_session_record)
        .collect();
    let mut cursor = nova_control_app::SessionCursor::default();
    if let Some(since) = since {
        cursor.advance(since);
    }
    cursor.advance(result.seq);
    Ok(
        json!({"state": result.state, "cursor": cursor.since(), "lines": lines, "questions": questions}),
    )
}

#[tauri::command]
pub async fn session_send(
    app: tauri::AppHandle,
    node: String,
    session: String,
    text: String,
) -> Result<Value, String> {
    Ok(json!(client(&app)?
        .session_send(&node, &session, &text)
        .await
        .map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn session_answer(
    app: tauri::AppHandle,
    node: String,
    session: String,
    question_id: String,
    answer: String,
    value: Option<String>,
) -> Result<Value, String> {
    let answer = nova_control_app::parse_session_answer(&answer, value).map_err(str::to_owned)?;
    Ok(json!(client(&app)?
        .session_answer(&node, &session, &question_id, answer)
        .await
        .map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn session_open(
    app: tauri::AppHandle,
    node: String,
    cwd: String,
    title: Option<String>,
    prompt: Option<String>,
) -> Result<Value, String> {
    Ok(json!(client(&app)?
        .session_open(&node, &cwd, title, prompt)
        .await
        .map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn session_close(
    app: tauri::AppHandle,
    node: String,
    session: String,
) -> Result<Value, String> {
    Ok(json!(client(&app)?
        .session_close(&node, &session)
        .await
        .map_err(|e| e.to_string())?))
}

#[tauri::command]
pub async fn attention_resolve(
    app: tauri::AppHandle,
    id: i64,
    note: Option<String>,
    dismiss: bool,
) -> Result<(), String> {
    client(&app)?
        .attention_resolve(id, note, dismiss)
        .await
        .map_err(|e| e.to_string())
}
