use nova_control_core::{ConnState, ControlClient, Platform, Status};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager};

pub struct Bridge {
    snapshot: Mutex<Value>,
    client: Mutex<Option<Arc<ControlClient>>>,
}
impl Default for Bridge {
    fn default() -> Self {
        Self {
            snapshot: Mutex::new(json!({"screen":"loading", "connection":"Conectando"})),
            client: Mutex::new(None),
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
