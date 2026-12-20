use nova_control_core::installation_id;

#[test]
fn fresh_installation_ids_are_stable_unique_and_platform_specific() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let id = installation_id(first.path(), "ios").unwrap();
    assert_eq!(id, installation_id(first.path(), "ios").unwrap());
    let suffix = id.strip_prefix("nova-control-ios-").unwrap();
    assert_eq!(suffix.len(), 6);
    assert!(suffix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_ne!(id, installation_id(second.path(), "ios").unwrap());
    for os in ["windows", "macos", "linux"] {
        let dir = tempfile::tempdir().unwrap();
        assert!(installation_id(dir.path(), os).unwrap().starts_with(&format!("nova-control-{os}-")));
    }
}
