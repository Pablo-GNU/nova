use nova_control_app::{screen_state, settings, tray_state, ScreenState};
use nova_control_core::Status;

#[test]
fn status_maps_to_screen() {
    assert_eq!(screen_state(&Status::Unpaired), ScreenState::Pairing);
    assert_eq!(
        screen_state(&Status::Pending {
            fingerprint: "abc".into()
        }),
        ScreenState::Pairing
    );
    assert_eq!(
        screen_state(&Status::Paired {
            id: "n".into(),
            core_addr: "a".into()
        }),
        ScreenState::Main
    );
}

#[test]
fn settings_default_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        settings(dir.path()).unwrap().nodes,
        ["linux-1", "linux-2", "win-desktop", "win-desktop/wsl"]
    );
    assert_eq!(
        settings(dir.path()).unwrap().listen.to_string(),
        "0.0.0.0:7447"
    );
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"listen":"127.0.0.1:1234"}"#,
    )
    .unwrap();
    assert_eq!(
        settings(dir.path()).unwrap().listen.to_string(),
        "127.0.0.1:1234"
    );
    std::fs::write(dir.path().join("settings.json"), r#"{"nodes":["custom"]}"#).unwrap();
    assert_eq!(settings(dir.path()).unwrap().nodes, ["custom"]);
    assert_eq!(
        settings(dir.path()).unwrap().listen.to_string(),
        "0.0.0.0:7447"
    );
    std::fs::write(dir.path().join("settings.json"), "{bad").unwrap();
    assert!(settings(dir.path()).is_err());
    std::fs::write(dir.path().join("settings.json"), r#"{"listen":"invalid"}"#).unwrap();
    assert!(settings(dir.path()).is_err());
}

#[test]
fn tray_count() {
    assert_eq!(tray_state(0), (false, "Nova — ⚑ 0 pendientes".into()));
    assert_eq!(tray_state(1), (true, "Nova — ⚑ 1 pendientes".into()));
    assert_eq!(tray_state(2), (true, "Nova — ⚑ 2 pendientes".into()));
    assert_eq!(tray_state(3), (true, "Nova — ⚑ 3 pendientes".into()));
    assert_eq!(tray_state(0), (false, "Nova — ⚑ 0 pendientes".into()));
}
