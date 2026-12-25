#[cfg(desktop)]
mod avatar_geometry;
mod bridge;
#[cfg_attr(desktop, allow(dead_code))]
mod quiet;
mod settings;
mod transcript;
#[cfg(desktop)]
mod tray;
mod voice;
mod voice_state;
#[cfg(target_os = "ios")]
mod ios_audio;
#[cfg(any(target_os = "ios", test))]
mod audio_session_refs;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use nova_control_core::save_json_in;
use tauri_plugin_notification::NotificationExt;
#[cfg(desktop)]
use tauri::{menu::{Menu, MenuItem}, tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent}, WindowEvent};
use tauri::{Emitter, Manager};
#[cfg(all(test, desktop))]
mod avatar_position_tests {
    use super::{avatar_position, clamp_avatar_size, ignore_setup_error, load_avatar_visibility, save_avatar_visibility_in};

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nova-avatar-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) { std::fs::remove_dir_all(&self.0).unwrap(); }
    }

    #[test]
    fn avatar_visibility_file_defaults_and_round_trips() {
        let dir = Scratch::new();
        let path = dir.0.join("avatar-visibility.json");
        assert!(load_avatar_visibility(&dir.0));
        std::fs::create_dir(&path).unwrap(); // reading a directory is an error
        assert!(load_avatar_visibility(&dir.0));
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "invalid json").unwrap();
        assert!(load_avatar_visibility(&dir.0));
        save_avatar_visibility_in(&dir.0, false).unwrap();
        assert!(!load_avatar_visibility(&dir.0));
        save_avatar_visibility_in(&dir.0, true).unwrap();
        assert!(load_avatar_visibility(&dir.0));
    }

    #[test]
    fn placement_failure_is_reported_without_aborting_setup() {
        let mut errors = Vec::new();
        ignore_setup_error(Err::<(), _>("monitor failed"), |error| errors.push(error));
        assert_eq!(errors, ["monitor failed"]);
        ignore_setup_error(Ok::<_, &str>(()), |error| errors.push(error));
        assert_eq!(errors, ["monitor failed"]);
    }

    #[test]
    fn notification_registration_failure_is_reported_without_aborting_setup() {
        let mut errors = Vec::new();
        ignore_setup_error(Err::<(), _>("registration failed"), |error| errors.push(error));
        assert_eq!(errors, ["registration failed"]);
        ignore_setup_error(Ok::<_, &str>(()), |error| errors.push(error));
        assert_eq!(errors, ["registration failed"]);
    }

    #[test]
    fn resize_clamps_each_dimension() {
        assert_eq!(clamp_avatar_size(0, 0), (64, 64));
        assert_eq!(clamp_avatar_size(180, 200), (180, 200));
        assert_eq!(clamp_avatar_size(u32::MAX, u32::MAX), (800, 900));
        assert_eq!(clamp_avatar_size(64, 900), (64, 900));
    }

    #[test]
    fn positions_at_bottom_right_of_work_area() {
        assert_eq!(avatar_position((0, 0), (1920, 1040), (509, 420)), (1411, 620));
        assert_eq!(avatar_position((-1920, -50), (1920, 1000), (600, 500)), (-600, 450));
        assert_eq!(avatar_position((10, 20), (300, 200), (509, 420)), (10, 20));
    }
}

#[cfg(desktop)]
fn clamp_avatar_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(64, 800), height.clamp(64, 900))
}

#[cfg(desktop)]
fn avatar_position(origin: (i32, i32), area: (u32, u32), window: (u32, u32)) -> (i32, i32) {
    (origin.0.saturating_add(area.0.saturating_sub(window.0).min(i32::MAX as u32) as i32),
     origin.1.saturating_add(area.1.saturating_sub(window.1).min(i32::MAX as u32) as i32))
}

#[cfg(desktop)]
#[tauri::command]
fn avatar_resize(window: tauri::WebviewWindow, width: u32, height: u32) -> Result<(), String> {
    let result = (|| -> Result<(), String> {
        if window.label() != "avatar" {
            return Err("Solo la ventana avatar puede cambiar su tamaño".into());
        }
        static GEOMETRY: std::sync::Mutex<avatar_geometry::Geometry> = std::sync::Mutex::new(avatar_geometry::Geometry::new());
        let mut geometry = GEOMETRY.lock().map_err(|error| error.to_string())?;
        let position = window.outer_position().map_err(|error| error.to_string())?;
        let old_size = window.outer_size().map_err(|error| error.to_string())?;
        let monitor = match window.current_monitor().map_err(|error| error.to_string())? {
            Some(monitor) => Some(monitor),
            None => window.primary_monitor().map_err(|error| error.to_string())?,
        }.ok_or_else(|| "No se encontró el monitor principal".to_string())?;
        let (width, height) = clamp_avatar_size(width, height);
        window.set_size(tauri::LogicalSize::new(width, height)).map_err(|error| error.to_string())?;
        let size = window.outer_size().map_err(|error| error.to_string())?;
        let work = monitor.work_area();
        let mut next = *geometry;
        let (x, y) = next.place((position.x, position.y), (old_size.width, old_size.height), (size.width, size.height), avatar_geometry::Rect {
            x: work.position.x, y: work.position.y, width: work.size.width, height: work.size.height,
        });
        window.set_position(tauri::PhysicalPosition::new(x, y)).map_err(|error| error.to_string())?;
        *geometry = next;
        Ok(())
    })();
    if let Err(error) = &result { eprintln!("No se pudo cambiar el tamaño del avatar: {error}"); }
    result
}

fn ignore_setup_error<E>(result: Result<(), E>, report: impl FnOnce(E)) {
    if let Err(error) = result { report(error); }
}

static WIDGET_ENABLED: AtomicBool = AtomicBool::new(true);
#[cfg(desktop)]
static WIDGET_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(desktop)]
struct WidgetMenu(MenuItem<tauri::Wry>);

#[cfg(desktop)]
fn apply_widget_then_persist(enabled: bool, apply: impl FnOnce(bool), persist: impl FnOnce(bool) -> Result<(), String>) -> Result<(), String> {
    apply(enabled);
    persist(enabled).map_err(|_| "No se pudo guardar la preferencia del widget.".to_string())
}

#[cfg(desktop)]
fn set_widget(app: &tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let _guard = WIDGET_LOCK.lock().map_err(|_| "No se pudo guardar la preferencia del widget.".to_string())?;
    apply_widget_then_persist(enabled, |enabled| {
    WIDGET_ENABLED.store(enabled, Ordering::SeqCst);
    if let Some(menu) = app.try_state::<WidgetMenu>() {
        if let Err(error) = menu.0.set_text(tray::avatar_label(enabled)) { eprintln!("No se pudo actualizar el menú del widget: {error}"); }
    }
    sync_widget(app);
    if let Err(error) = app.emit_to("main", "widget-changed", enabled) { eprintln!("No se pudo comunicar el cambio del widget: {error}"); }
    }, save_avatar_visibility)
}

#[cfg(all(test, desktop))]
#[test]
fn widget_applies_before_failed_persistence() {
    let value = std::cell::Cell::new(false);
    let result = apply_widget_then_persist(true, |v| value.set(v), |v| {
        assert!(v && value.get());
        Err("disk".into())
    });
    assert!(value.get());
    assert_eq!(result.unwrap_err(), "No se pudo guardar la preferencia del widget.");
}
static PENDING: AtomicBool = AtomicBool::new(false);
static UNSEEN: AtomicBool = AtomicBool::new(false);

fn refresh_attention(app: &tauri::AppHandle) {
    let _ = set_attention(
        app,
        PENDING.load(Ordering::SeqCst) || UNSEEN.load(Ordering::SeqCst),
    );
}
fn set_pending_attention(app: &tauri::AppHandle, attention: bool) {
    PENDING.store(attention, Ordering::SeqCst);
    refresh_attention(app);
}
fn set_unseen(app: &tauri::AppHandle) {
    UNSEEN.store(true, Ordering::SeqCst);
    refresh_attention(app);
}
fn clear_unseen(app: &tauri::AppHandle) {
    UNSEEN.store(false, Ordering::SeqCst);
    refresh_attention(app);
}

#[cfg(desktop)]
fn sync_widget(app: &tauri::AppHandle) {
    let Some(main) = app.get_webview_window("main") else {
        eprintln!("No se encontró la ventana principal");
        return;
    };
    let Some(avatar) = app.get_webview_window("avatar") else {
        eprintln!("No se encontró la ventana del avatar");
        return;
    };
    let main_visible = main.is_visible().map_err(|error| {
        eprintln!("No se pudo consultar la visibilidad de la ventana principal: {error}");
    }).ok();
    let minimized = main.is_minimized().unwrap_or_else(|error| {
        eprintln!("No se pudo consultar si la ventana principal está minimizada: {error}");
        false
    });
    let (show_widget, _) = tray::proactive_delivery(main_visible, minimized, WIDGET_ENABLED.load(Ordering::SeqCst));
    let result = if show_widget {
        let was_visible = avatar.is_visible().unwrap_or(false);
        let result = avatar.show();
        if result.is_ok() && !was_visible {
            if let Err(error) = app.emit_to("avatar", "widget-visible", ()) { eprintln!("No se pudo actualizar el widget: {error}"); }
        }
        result
    } else {
        if main_visible == Some(true) && !minimized { let _ = app.emit_to("avatar", "main-visible", ()); }
        avatar.hide()
    }; 
    if let Err(error) = result { eprintln!("No se pudo cambiar la visibilidad del widget: {error}"); }
}

#[cfg(desktop)]
fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.show() { eprintln!("No se pudo mostrar la ventana principal: {error}"); }
        if let Err(error) = window.unminimize() { eprintln!("No se pudo restaurar la ventana principal: {error}"); }
        if let Err(error) = window.set_focus() { eprintln!("No se pudo enfocar la ventana principal: {error}"); }
        #[cfg(desktop)]
        sync_widget(app);
        clear_unseen(app);
    }
}

fn notification_activation(action: &str, open: impl FnOnce()) {
    if action == "tap" { open(); }
}

fn require_avatar(label: &str) -> Result<(), String> {
    if label == "avatar" { Ok(()) } else { Err("Solo la ventana avatar puede abrir Nova".into()) }
}

#[cfg(test)]
#[test]
fn notification_tap_opens_main() {
    let opened = std::cell::Cell::new(0);
    notification_activation("tap", || opened.set(opened.get() + 1));
    notification_activation("dismiss", || opened.set(opened.get() + 1));
    assert_eq!(opened.get(), 1);
}

#[cfg(test)]
#[test]
fn open_main_requires_avatar_label() {
    assert!(require_avatar("avatar").is_ok());
    for label in ["main", "", "avatar-other"] {
        assert_eq!(require_avatar(label).unwrap_err(), "Solo la ventana avatar puede abrir Nova");
    }
}

#[cfg(desktop)]
#[tauri::command]
fn avatar_open_main(window: tauri::WebviewWindow) -> Result<(), String> {
    require_avatar(window.label())?;
    show_main(window.app_handle());
    Ok(())
}

#[cfg(desktop)]
fn hide_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window.hide() { eprintln!("No se pudo ocultar la ventana principal: {error}"); }
        sync_widget(app);
    }
}

#[cfg(desktop)]
fn load_avatar_visibility(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("avatar-visibility.json"))
        .map(|json| tray::parse_avatar_visibility(&json))
        .unwrap_or(true)
}

#[cfg(desktop)]
fn save_avatar_visibility_in(dir: &Path, visible: bool) -> std::io::Result<()> {
    save_json_in(dir, "avatar-visibility.json", &tray::serialize_avatar_visibility(visible))
}

#[cfg(desktop)]
fn save_avatar_visibility(visible: bool) -> Result<(), String> {
    let dir = bridge::state_dir()?;
    save_avatar_visibility_in(&dir, visible).map_err(|error| error.to_string())
}

// T6b can update the tray as attention state changes.
#[cfg(desktop)]
fn set_attention(app: &tauri::AppHandle, attention: bool) -> tauri::Result<()> {
    let bytes: &[u8] = if attention {
        include_bytes!("../icons/tray-attention.png")
    } else {
        include_bytes!("../icons/tray.png")
    };
    if let Some(tray) = app.tray_by_id("main-tray") {
        tray.set_icon(Some(tauri::image::Image::from_bytes(bytes)?))?;
    }
    Ok(())
}

#[cfg(mobile)]
fn set_attention(_: &tauri::AppHandle, _: bool) -> tauri::Result<()> { Ok(()) }

#[cfg(mobile)]
#[tauri::command]
fn avatar_resize(window: tauri::WebviewWindow, width: u32, height: u32) -> Result<(), String> { let _ = (window, width, height); Err("No disponible en esta plataforma.".into()) }
#[cfg(mobile)]
#[tauri::command]
fn avatar_open_main(window: tauri::WebviewWindow) -> Result<(), String> { let _ = window; Err("No disponible en esta plataforma.".into()) }
#[cfg(mobile)]
fn set_widget(_: &tauri::AppHandle, _: bool) -> Result<(), String> { Err("No disponible en esta plataforma.".into()) }

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .manage(bridge::Bridge::default())
        .manage(voice::VoiceState::default())
        .invoke_handler(tauri::generate_handler![
            bridge::bridge_snapshot,
            bridge::attention_list,
            bridge::attention_answer,
            bridge::attention_dismiss,
            bridge::desktop_answer,
            bridge::desktop_stop,
            bridge::desktop_dequeue,
            bridge::desktop_snapshot,
            bridge::mcp_list,
            bridge::mcp_upsert,
            bridge::mcp_delete,
            bridge::mcp_test,
            bridge::secret_list,
            bridge::secret_upsert,
            bridge::secret_delete,
            bridge::email_accounts,
            bridge::email_upsert,
            bridge::email_delete,
            bridge::email_test,
            bridge::files_pick,
            bridge::file_send,
            bridge::file_save_as,
            bridge::attachment_preview,
            bridge::files_received,
            bridge::files_targets,
            bridge::files_sessions,
            bridge::files_outgoing,
            bridge::file_delete,
            bridge::schedule_list,
            bridge::schedule_upsert,
            bridge::schedule_delete,
            bridge::schedule_enable,
            bridge::schedule_run_now,
            bridge::schedule_runs,
            bridge::conversation_list,
            bridge::conversation_new,
            bridge::conversation_switch,
            bridge::chat_send,
            bridge::chat_cancel,
            bridge::answer_ask,
            bridge::resolve_ask,
            bridge::presence,
            bridge::settings_get,
            bridge::settings_set_core_alternative,
            bridge::settings_set_widget,
            bridge::settings_set_autostart,
            bridge::settings_set_voice,
            bridge::persona_get,
            bridge::persona_set,
            bridge::style_get,
            bridge::style_set,
            bridge::quiet_get,
            bridge::quiet_set,
            bridge::quiet_schedule_save,
            bridge::quiet_schedule_remove,
            bridge::brain_options_get,
            bridge::brain_model_set,
            voice::voice_devices,
            voice::voice_test_tone,
            voice::voice_test_microphone,
            voice::settings_set_voice_input,
            voice::settings_set_voice_output,
            voice::voice_listen_start,
            voice::voice_listen_stop,
            voice::voice_listen_cancel,
            avatar_resize,
            avatar_open_main
        ]);
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| show_main(app)));
    let builder = builder.plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            std::fs::create_dir_all(app.path().app_data_dir()?.join("files"))?;
            bridge::prune_previews_at_startup(app.handle());
            #[cfg(windows)]
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                if let Err(error) = app.deep_link().register_all() { eprintln!("No se pudo registrar el enlace de Nova: {error}"); }
            }
            #[cfg(mobile)]
            bridge::init_state_dir(app.handle())?;
            #[cfg(target_os = "ios")]
            if settings::voice().unwrap_or(false) {
                if let Err(error) = ios_audio::set_voice_enabled(true) { eprintln!("iOS audio session: {error}"); }
            }
            #[cfg(desktop)]
            {
            let saved_visible = bridge::state_dir().map(|dir| load_avatar_visibility(&dir)).unwrap_or(true);
            WIDGET_ENABLED.store(saved_visible, Ordering::SeqCst);
            if let Some(window) = app.get_webview_window("avatar") {
                let placement = (|| -> tauri::Result<()> {
                    if let Some(monitor) = window.primary_monitor()? {
                        let work = monitor.work_area();
                        let size = window.outer_size()?;
                        let (x, y) = avatar_position((work.position.x, work.position.y), (work.size.width, work.size.height), (size.width, size.height));
                        window.set_position(tauri::PhysicalPosition::new(x, y))?;
                    }
                    Ok(())
                })();
                ignore_setup_error(placement, |error| eprintln!("No se pudo posicionar el avatar: {error}"));
            }
            sync_widget(app.handle());
            let handle = app.handle().clone();
            ignore_setup_error(app.notification().on_action(move |action| notification_activation(action.action_id(), || show_main(&handle))),
                |error| eprintln!("No se pudo registrar la acción de notificación: {error}"));
            let open = MenuItem::with_id(app, "open", "Abrir", true, None::<&str>)?;
            let avatar = MenuItem::with_id(app, "avatar", tray::avatar_label(saved_visible), true, None::<&str>)?;
            let settings = MenuItem::with_id(app, "settings", "Ajustes…", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Cerrar app", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &settings, &avatar, &quit])?;
            app.manage(WidgetMenu(avatar));
            TrayIconBuilder::with_id("main-tray")
                .icon(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/tray.png"
                ))?)
                .tooltip("Nova")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match tray::menu_action(event.id().as_ref()) {
                    Some(tray::Action::Open) => show_main(app),
                    Some(tray::Action::Settings) => {
                        show_main(app);
                        if let Err(error) = app.emit_to("main", "open-settings", ()) { eprintln!("No se pudieron abrir los ajustes: {error}"); }
                    }
                    Some(tray::Action::ToggleAvatar) => {
                        let enabled = !WIDGET_ENABLED.load(Ordering::SeqCst);
                        if let Err(error) = set_widget(app, enabled) {
                            eprintln!("{error}");
                            if let Err(notification_error) = app.notification().builder().title("Nova").body(&error).show() {
                                eprintln!("No se pudo mostrar la notificación: {notification_error}");
                            }
                        }
                    }
                    Some(tray::Action::Quit) => app.exit(0),
                    None => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            if window.is_visible().unwrap_or(false) {
                                hide_main(app);
                            } else {
                                show_main(app);
                            }
                        }
                    }
                })
                .build(app)?;
            set_attention(app.handle(), false)?;
            }
            tauri::async_runtime::spawn(bridge::start(app.handle().clone()));
            Ok(())
        })
        ;
    #[cfg(desktop)]
    let builder = builder.on_window_event(|window, event| {
            if let WindowEvent::Focused(true) = event {
                clear_unseen(window.app_handle());
                if window.label() == "main" { sync_widget(window.app_handle()); }
            }
            if window.label() == "main" && matches!(event, WindowEvent::Resized(_) | WindowEvent::Focused(false)) {
                sync_widget(window.app_handle());
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                if tray::hide_on_close() {
                    api.prevent_close();
                    if window.label() == "main" {
                        hide_main(window.app_handle());
                    } else if let Err(error) = window.hide() {
                        eprintln!("No se pudo ocultar la ventana: {error}");
                    }
                }
            }
        });
    builder.run(tauri::generate_context!())
        .expect("error running Nova");
}
