use nova_control_app::{age, kind_label, screen_state, settings, tray_state, ScreenState};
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
fn tray_count_and_labels() {
    assert_eq!(tray_state(0), (false, "Nova — ⚑ 0 pendientes".into()));
    assert_eq!(tray_state(3), (true, "Nova — ⚑ 3 pendientes".into()));
    for (kind, label) in [
        ("needs_you", "Te necesita"),
        ("failed", "Falló"),
        ("finished", "Terminó"),
        ("notice", "Aviso"),
        ("other", "other"),
    ] {
        assert_eq!(kind_label(kind), label);
    }
}

#[test]
fn ages_are_saturating_and_span_units() {
    assert_eq!(age(1000, 1000), "hace 0 s");
    assert_eq!(age(1000, 0), "hace 0 s");
    assert_eq!(age(0, 59_000), "hace 59 s");
    assert_eq!(age(0, 60_000), "hace 1 min");
    assert_eq!(age(0, 3_600_000), "hace 1 h");
    assert_eq!(age(0, 86_400_000), "hace 1 d");
}
