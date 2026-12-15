use nova_client::Handler;
use nova_proto::{decode_frame, encode_frame, Message};
use std::time::Duration;
use tokio::sync::mpsc;

#[tokio::test]
async fn inventory_is_plausible_and_round_trips() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (sender, _receiver) = mpsc::channel(1);
        let envelope = Handler::new("test-node", sender)
            .inventory_report()
            .await
            .unwrap();
        assert_eq!(envelope.node, "test-node");
        assert_eq!(envelope.r#ref, None);
        let Message::InventoryReport(report) = &envelope.message else {
            panic!("wrong message")
        };
        assert!(!report.hostname.is_empty());
        assert!(!report.os.is_empty());
        assert!(!report.os_version.is_empty());
        assert!(!report.arch.is_empty());
        assert!(!report.user.is_empty());
        assert!(report.cpu_cores >= 1);
        #[cfg(target_os = "linux")]
        {
            assert!(report.ram_total_bytes > 0);
            assert!(report.disk_total_bytes > 0);
        }
        assert_eq!(
            decode_frame(&encode_frame(&envelope).unwrap()).unwrap(),
            envelope
        );
    })
    .await
    .unwrap();
}
