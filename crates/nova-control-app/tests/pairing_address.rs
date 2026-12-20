use nova_control_app::pairing_ipv4;
use std::net::Ipv4Addr;

#[test]
fn prefers_lan_over_loopback_and_tailnet() {
    let ips = ["127.0.0.1", "100.64.0.1", "192.0.2.23"].map(|s| s.parse::<Ipv4Addr>().unwrap());
    assert_eq!(pairing_ipv4(&ips), Some(ips[2]));
}

#[test]
fn falls_back_to_tailnet_then_loopback_and_ignores_unspecified() {
    let ips = ["0.0.0.0", "127.0.0.1", "100.64.0.1"].map(|s| s.parse::<Ipv4Addr>().unwrap());
    assert_eq!(pairing_ipv4(&ips), Some(ips[2]));
    assert_eq!(pairing_ipv4(&ips[..2]), Some(ips[1]));
    assert_eq!(pairing_ipv4(&ips[..1]), None);
}
