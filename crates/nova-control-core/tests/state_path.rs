use nova_control_core::{state_path, Platform};
use std::path::{Path, PathBuf};

#[test]
fn windows_uses_local_appdata() {
    assert_eq!(
        state_path(
            Platform::Windows,
            Some(Path::new("C:/Local")),
            Some(Path::new("/xdg")),
            Some(Path::new("/home/user"))
        ),
        Some(PathBuf::from("C:/Local/nova-control"))
    );
    assert_eq!(state_path(Platform::Windows, None, None, None), None);
}

#[test]
fn unix_uses_xdg_or_home_default() {
    assert_eq!(
        state_path(
            Platform::Other,
            None,
            Some(Path::new("/state")),
            Some(Path::new("/home/user"))
        ),
        Some(PathBuf::from("/state/nova-control"))
    );
    assert_eq!(
        state_path(Platform::Other, None, None, Some(Path::new("/home/user"))),
        Some(PathBuf::from("/home/user/.local/state/nova-control"))
    );
    assert_eq!(state_path(Platform::Other, None, None, None), None);
}
