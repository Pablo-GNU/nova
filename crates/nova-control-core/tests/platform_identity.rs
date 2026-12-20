#[test]
fn platform_identity_keeps_desktop_and_distinguishes_ios() {
    assert_eq!(nova_control_core::identity_for_os("windows"), "nova-control");
    assert_eq!(nova_control_core::identity_for_os("linux"), "nova-control");
    assert_eq!(nova_control_core::identity_for_os("ios"), "nova-control-ios");
    assert_eq!(nova_control_core::identity(), nova_control_core::identity_for_os(std::env::consts::OS));
}
