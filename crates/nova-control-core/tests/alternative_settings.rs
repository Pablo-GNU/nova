use nova_control_core::{load_core_alternative, save_core_alternative};

#[test]
fn alternative_persistence_validates_trims_and_clears() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert_eq!(load_core_alternative(dir).unwrap(), None);
    save_core_alternative(dir, "  core.example:7443  ").unwrap();
    assert_eq!(load_core_alternative(dir).unwrap().as_deref(), Some("core.example:7443"));
    let before = std::fs::read(dir.join("core-alternative.json")).unwrap();
    assert_eq!(save_core_alternative(dir, "invalid"), Err("Dirección inválida. Usa host:puerto.".into()));
    assert_eq!(std::fs::read(dir.join("core-alternative.json")).unwrap(), before);
    save_core_alternative(dir, "  ").unwrap();
    assert_eq!(load_core_alternative(dir).unwrap(), None);
}

#[test]
fn corrupt_or_invalid_alternative_reports_error() {
    let tmp = tempfile::tempdir().unwrap();
    for input in ["not json", "123", "\"invalid\""] {
        std::fs::write(tmp.path().join("core-alternative.json"), input).unwrap();
        assert!(load_core_alternative(tmp.path()).is_err(), "{input}");
    }
}
