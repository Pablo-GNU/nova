use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::test]
async fn daemon_merges_registration_without_overwriting_user_entries() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join(".gentle-shell/agent");
        std::fs::create_dir_all(&agent).unwrap();
        let config_path = agent.join("mcp.json");
        let executable = nova_client::registration_path::normal_executable_path(env!("CARGO_BIN_EXE_nova-client"));
        let managed = json!({"command":executable,"args":["mcp"]});
        let custom = json!({"command":"custom","args":["mcp"],"user_owned":true});
        for (initial, expected) in [
            (json!({"extra":true,"mcpServers":{"other":{"command":"keep"}}}), managed.clone()),
            (json!({"extra":true,"mcpServers":{"other":{"command":"keep"},"nova-desktop":{"command":"old/path","args":["mcp"]}}}), managed.clone()),
            (json!({"extra":true,"mcpServers":{"other":{"command":"keep"},"nova-desktop":custom}}), custom.clone()),
            (json!({"extra":true,"mcpServers":{"other":{"command":"keep"},"nova-desktop":{"command":"custom","args":["mcp","--caller","me"]}}}), json!({"command":"custom","args":["mcp","--caller","me"]})),
        ] {
            std::fs::write(&config_path, serde_json::to_vec(&initial).unwrap()).unwrap();
            let state = tempfile::tempdir().unwrap();
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
                .arg("--state-dir").arg(state.path()).arg("run")
                .env("HOME", home.path()).env("USERPROFILE", home.path())
                .stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).await.unwrap();
            assert!(line.starts_with("pairing: "), "{line}");
            let after: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
            assert_eq!(after["extra"], true);
            assert_eq!(after["mcpServers"]["other"], json!({"command":"keep"}));
            assert_eq!(after["mcpServers"]["nova-desktop"], expected);
            child.kill().await.unwrap();
            child.wait().await.unwrap();
        }
    }).await.unwrap();
}
