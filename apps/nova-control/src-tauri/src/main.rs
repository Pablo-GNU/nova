#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod transcript;
mod tray;

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tauri_plugin_notification::NotificationExt;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, WindowEvent,
};
#[cfg(test)]
mod avatar_position_tests {
    use super::{avatar_position, clamp_avatar_size, ignore_placement_error, load_avatar_visibility, save_avatar_visibility_in, startup_avatar_visibility};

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
    fn startup_show_failure_is_nonfatal_and_label_uses_outcome() {
        let mut errors = Vec::new();
        assert!(!startup_avatar_visibility(true, || Err("show failed"), |e| errors.push(e)));
        assert_eq!(errors, ["show failed"]);
        assert!(startup_avatar_visibility(true, || Ok::<_, &str>(()), |_| panic!()));
        assert!(!startup_avatar_visibility(false, || -> Result<(), &str> { panic!() }, |_| panic!()));
    }

    #[test]
    fn placement_failure_is_reported_without_aborting_setup() {
        let mut errors = Vec::new();
        ignore_placement_error(Err::<(), _>("monitor failed"), |error| errors.push(error));
        assert_eq!(errors, ["monitor failed"]);
        ignore_placement_error(Ok::<_, &str>(()), |error| errors.push(error));
        assert_eq!(errors, ["monitor failed"]);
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

fn clamp_avatar_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(64, 800), height.clamp(64, 900))
}

fn avatar_position(origin: (i32, i32), area: (u32, u32), window: (u32, u32)) -> (i32, i32) {
    (origin.0.saturating_add(area.0.saturating_sub(window.0).min(i32::MAX as u32) as i32),
     origin.1.saturating_add(area.1.saturating_sub(window.1).min(i32::MAX as u32) as i32))
}

#[tauri::command]
fn avatar_resize(window: tauri::WebviewWindow, width: u32, height: u32) -> Result<(), String> {
    let result = (|| -> Result<(), String> {
        if window.label() != "avatar" {
            return Err("Solo la ventana avatar puede cambiar su tamaño".into());
        }
        let monitor = window.primary_monitor().map_err(|error| error.to_string())?
            .ok_or_else(|| "No se encontró el monitor principal".to_string())?;
        let (width, height) = clamp_avatar_size(width, height);
        window.set_size(tauri::LogicalSize::new(width, height)).map_err(|error| error.to_string())?;
        let size = window.outer_size().map_err(|error| error.to_string())?;
        let work = monitor.work_area();
        let (x, y) = avatar_position((work.position.x, work.position.y), (work.size.width, work.size.height), (size.width, size.height));
        window.set_position(tauri::PhysicalPosition::new(x, y)).map_err(|error| error.to_string())?;
        Ok(())
    })();
    if let Err(error) = &result { eprintln!("No se pudo cambiar el tamaño del avatar: {error}"); }
    result
}

fn ignore_placement_error<E>(result: Result<(), E>, report: impl FnOnce(E)) {
    if let Err(error) = result { report(error); }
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

fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        clear_unseen(app);
    }
}

fn load_avatar_visibility(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("avatar-visibility.json"))
        .map(|json| tray::parse_avatar_visibility(&json))
        .unwrap_or(true)
}

fn startup_avatar_visibility<E>(visible: bool, show: impl FnOnce() -> Result<(), E>, report: impl FnOnce(E)) -> bool {
    if !visible { return false; }
    match show() {
        Ok(()) => true,
        Err(error) => { report(error); false }
    }
}

fn save_avatar_visibility_in(dir: &Path, visible: bool) -> std::io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let (path, mut file) = loop {
        let path = dir.join(format!(".avatar-visibility-{}-{}.tmp", std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed)));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(tray::serialize_avatar_visibility(visible).as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&path, dir.join("avatar-visibility.json"))
    })();
    if result.is_err() { let _ = std::fs::remove_file(&path); }
    result
}

fn save_avatar_visibility(visible: bool) -> Result<(), String> {
    let dir = bridge::state_dir()?;
    save_avatar_visibility_in(&dir, visible).map_err(|error| error.to_string())
}

// T6b can update the tray as attention state changes.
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

fn main() {
    tauri::Builder::default()
        .manage(bridge::Bridge::default())
        .invoke_handler(tauri::generate_handler![
            bridge::bridge_snapshot,
            bridge::conversation_list,
            bridge::conversation_new,
            bridge::conversation_switch,
            bridge::chat_send,
            bridge::chat_cancel,
            bridge::answer_ask,
            bridge::resolve_ask,
            bridge::presence,
            avatar_resize
        ])
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_main(app)
        }))
        .setup(|app| {
            let saved_visible = bridge::state_dir().map(|dir| load_avatar_visibility(&dir)).unwrap_or(true);
            let mut visible = false;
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
                ignore_placement_error(placement, |error| eprintln!("No se pudo posicionar el avatar: {error}"));
                visible = startup_avatar_visibility(saved_visible, || window.show(), |error| eprintln!("No se pudo mostrar el avatar: {error}"));
                match window.is_visible() {
                    Ok(actual) => visible = actual,
                    Err(error) => eprintln!("No se pudo consultar la visibilidad del avatar: {error}"),
                }
            }
            let open = MenuItem::with_id(app, "open", "Abrir", true, None::<&str>)?;
            let avatar = MenuItem::with_id(app, "avatar", tray::avatar_label(visible), true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Cerrar app", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &avatar, &quit])?;
            TrayIconBuilder::with_id("main-tray")
                .icon(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/tray.png"
                ))?)
                .tooltip("Nova")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match tray::menu_action(event.id().as_ref()) {
                    Some(tray::Action::Open) => show_main(app),
                    Some(tray::Action::ToggleAvatar) => {
                        if let Some(window) = app.get_webview_window("avatar") {
                            let result = window.is_visible().and_then(|visible| {
                                if visible { window.hide()?; } else { window.show()?; }
                                Ok(!visible)
                            });
                            match result {
                                Ok(visible) => {
                                    if let Err(error) = avatar.set_text(tray::avatar_label(visible)) {
                                        eprintln!("No se pudo actualizar el menú del avatar: {error}");
                                    }
                                    if let Err(error) = save_avatar_visibility(visible) {
                                        eprintln!("No se pudo guardar la visibilidad del avatar: {error}");
                                        if let Err(notification_error) = app.notification().builder().title("Nova").body("No se pudo guardar la preferencia de visibilidad del avatar.").show() {
                                            eprintln!("No se pudo mostrar la notificación: {notification_error}");
                                        }
                                    }
                                }
                                Err(error) => eprintln!("No se pudo cambiar la visibilidad del avatar: {error}"),
                            }
                        } else {
                            eprintln!("No se encontró la ventana del avatar");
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
                                let _ = window.hide();
                            } else {
                                show_main(app);
                            }
                        }
                    }
                })
                .build(app)?;
            set_attention(app.handle(), false)?;
            tauri::async_runtime::spawn(bridge::start(app.handle().clone()));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::Focused(true) = event {
                clear_unseen(window.app_handle());
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                if tray::hide_on_close() {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error running Nova");
}
