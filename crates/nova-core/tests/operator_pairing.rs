#![cfg(unix)]
use nova_core::daemon::{
    init,
    serve::{self, Config},
};
use nova_pair::{Announcement, Announcer, App, ClientInfo, PairingClient, State};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Noop;
impl Announcer for Noop {
    fn announce(&self, _: &Announcement) -> std::io::Result<()> {
        Ok(())
    }
    fn withdraw(&self) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_add_approve_and_refuse_changed_fingerprint() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("core");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        init::init(&dir, &["127.0.0.1".into()], now).unwrap();
        let server = serve::start(Config {
            state_dir: dir.clone(),
            listen: "127.0.0.1:0".parse().unwrap(),
        })
        .await
        .unwrap();
        let client = PairingClient::open(
            &tmp.path().join("client"),
            App::Client,
            ClientInfo {
                name: "Desk".into(),
                os: "linux".into(),
                user: "user".into(),
            },
        )
        .unwrap();
        let listening = client
            .start(Arc::new(Noop), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let stream = tokio::net::UnixStream::connect(dir.join("operator.sock"))
            .await
            .unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader).lines();
        async fn request(
            writer: &mut tokio::net::unix::OwnedWriteHalf,
            reader: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
            req: Value,
        ) -> Value {
            writer
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
            serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap()
        }
        let added = request(
            &mut writer,
            &mut reader,
            json!({"id":1,"op":"node.add","address":listening.endpoint.to_string()}),
        )
        .await;
        assert_eq!(added["ok"], true, "{added}");
        let pending = &added["pending_node"];
        assert_eq!(
            (
                &pending["id"],
                &pending["name"],
                &pending["address"],
                &pending["os"],
                &pending["user"],
                &pending["fingerprint"]
            ),
            (
                &json!("desk"),
                &json!("Desk"),
                &json!("127.0.0.1"),
                &json!("linux"),
                &json!("user"),
                &json!(client.fingerprint())
            )
        );
        let refused = request(
            &mut writer,
            &mut reader,
            json!({"id":2,"op":"node.approve","node_id":"desk","fingerprint":"0".repeat(96)}),
        )
        .await;
        assert_eq!(
            refused["error"]["message"],
            "pending fingerprint for desk changed; review it again"
        );
        let empty = request(&mut writer, &mut reader, json!({"id":3,"op":"node.list"})).await;
        assert_eq!(empty["nodes"], json!([]));
        assert_eq!(client.state(), State::Announcing);
        let approved = request(
            &mut writer,
            &mut reader,
            json!({"id":4,"op":"node.approve","node_id":"desk","fingerprint":client.fingerprint()}),
        )
        .await;
        assert_eq!(approved["node"], json!({"id":"desk","role":"node"}));
        listening.wait().await;
        assert_eq!(client.state(), State::Bound);
        let listed = request(&mut writer, &mut reader, json!({"id":5,"op":"node.list"})).await;
        assert_eq!(listed["nodes"][0]["id"], "desk");
        server.shutdown().await;
    })
    .await
    .unwrap();
}
