use nova_control_app::{pairing_ipv4, tailscale_ipv4};
use std::net::Ipv4Addr;

fn entries(values: &[(&str, &str)]) -> Vec<(String, Ipv4Addr)> {
    values.iter().map(|(name, ip)| ((*name).into(), ip.parse().unwrap())).collect()
}

#[test]
fn real_iphone_interfaces_prefer_wifi_then_tailnet() {
    for internal in ["ipsec0", "utun3"] {
        let ips = entries(&[("pdp_ip0", "10.187.103.202"), (internal, "192.0.0.6"), ("en0", "192.0.2.160"), ("utun4", "100.64.0.2")]);
        assert_eq!(pairing_ipv4(&ips), Some("192.0.2.160".parse().unwrap()));
        assert_eq!(tailscale_ipv4(&ips), Some("100.64.0.2".parse().unwrap()));
        let without_wifi: Vec<_> = ips.into_iter().filter(|(name, _)| name != "en0").collect();
        assert_eq!(pairing_ipv4(&without_wifi), Some("100.64.0.2".parse().unwrap()));
    }
}

#[test]
fn prefers_en0_then_other_en_then_lan_and_rejects_unusable() {
    let ips = entries(&[("utun4", "100.64.0.1"), ("bridge0", "10.0.0.2"), ("en1", "192.0.2.2"), ("en0", "192.0.2.3")]);
    assert_eq!(pairing_ipv4(&ips), Some("192.0.2.3".parse().unwrap()));
    assert_eq!(pairing_ipv4(&ips[..3]), Some("192.0.2.2".parse().unwrap()));
    assert_eq!(pairing_ipv4(&ips[..2]), Some("10.0.0.2".parse().unwrap()));
    let rejected = entries(&[("pdp_ip0", "10.187.103.202"), ("en0", "169.254.1.1"), ("lo0", "127.0.0.1"), ("en1", "192.0.0.6"), ("en2", "0.0.0.0")]);
    assert_eq!(pairing_ipv4(&rejected), None);
    assert_eq!(tailscale_ipv4(&rejected), None);
}
