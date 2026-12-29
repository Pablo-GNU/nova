#![cfg(unix)]
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn desktop_tools_forward_to_fake_daemon() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            for (op, expected, result) in [
                ("open", json!({"node":"win","controller":"agent — test"}), json!({"queued":true,"ticket":"t","position":2})),
                ("wait", json!({"ticket":"t"}), json!({"__timeout":true})),
                ("wait", json!({"ticket":"t"}), json!({"queued":true,"ticket":"t","position":2})),
                ("wait", json!({"ticket":"t"}), json!({"queued":true,"ticket":"t","position":1})),
                ("wait", json!({"ticket":"t"}), json!({"token":"s"})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.screenshot","payload":{"display":0,"max_dimension":null}}}), json!({"png":"iVBORw0KGgo=","width":1,"height":2})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.screenshot","payload":{"display":0,"max_dimension":null}}}), json!({"png":"/9j/","width":1,"height":2})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.pointer.move","payload":{"x":1,"y":2}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.pointer.click","payload":{"button":"left","count":1}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.pointer.move","payload":{"x":3,"y":4}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.pointer.scroll","payload":{"x":-100,"y":100}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.key","payload":{"key":"a","modifiers":["control"]}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.type","payload":{"text":"hi"}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.launch","payload":{"program":"app","args":[]}}}), json!({"ok":true})),
                ("act", json!({"node":"win","token":"s","request":{"type":"desktop.exec","payload":{"request":{"command":{"kind":"argv","program":"echo","args":["hi"]},"cwd":null,"env":{},"stdin":false,"timeout_secs":3600,"max_output_bytes":null}}}}), json!({"exit_code":0})),
                ("close", json!({"node":"win","token":"s"}), json!({"closed":true})),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                BufReader::new(r).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request, json!({"caller":"agent","op":op,"args":expected}));
                let reply = if result["__timeout"] == true { json!({"ok":false,"error":{"code":"timeout","message":"desktop call timed out"}}) } else { json!({"ok":true,"result":result}) };
                w.write_all(format!("{}\n", reply).as_bytes()).await.unwrap();
            }
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .env("HOME", dir.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        async fn request(input: &mut tokio::process::ChildStdin, output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, id: u64, method: &str, params: Value) -> Value {
            input.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response["id"], id);
            response["result"].clone()
        }
        let init = request(&mut input, &mut output, 1, "initialize", json!({})).await;
        assert_eq!(init["protocolVersion"], "2025-06-18");
        let list = request(&mut input, &mut output, 2, "tools/list", json!({})).await;
        let names: Vec<_> = list["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["desktop_nodes", "desktop_open", "desktop_wait", "desktop_screenshot", "desktop_click", "desktop_move", "desktop_scroll", "desktop_key", "desktop_type", "desktop_launch", "desktop_exec", "desktop_close", "desktop_steps"]);
        let steps = list["tools"].as_array().unwrap().iter()
            .find(|tool| tool["name"] == "desktop_steps").unwrap();
        assert!(steps["description"].as_str().unwrap().contains("unverified window"));
        let schema = &steps["inputSchema"];
        assert_eq!(schema["required"], json!(["node", "token", "steps"]));
        let steps = &schema["properties"]["steps"];
        assert_eq!(steps["minItems"], 1);
        assert_eq!(steps["maxItems"], 20);
        assert_eq!((nova_proto::DESKTOP_STEPS_MAX, nova_proto::DESKTOP_STEPS_WAIT_MAX_MS,
            nova_proto::DESKTOP_STEPS_WAIT_TOTAL_MAX_MS,
            nova_proto::DESKTOP_STEPS_START_LIMIT_SECS), (20, 2000, 10000, 35));
        assert_eq!(steps["items"], json!({"type":"object","required":["action"],
            "additionalProperties":false,"properties":{
                "action":{"type":"string","enum":["move","click","scroll","key",
                    "type","launch","wait"]},
                "x":{"type":"integer","description":"Move, click or scroll x."},
                "y":{"type":"integer","description":"Move, click or scroll y."},
                "button":{"type":"string","enum":["left","middle","right"]},
                "count":{"type":"integer","minimum":1,"maximum":10},
                "key":{"type":"string"},"modifiers":{"type":"array","items":{
                    "type":"string","enum":["shift","control","alt","meta"]}},
                "text":{"type":"string"},"program":{"type":"string"},
                "args":{"type":"array","items":{"type":"string"}},
                "ms":{"type":"integer","minimum":0,"maximum":2000}}}));
        assert_eq!(steps["items"]["properties"]["action"]["enum"],
            json!(["move", "click", "scroll", "key", "type", "launch", "wait"]));
        for name in ["desktop_click", "desktop_move", "desktop_scroll", "desktop_key",
            "desktop_type", "desktop_launch"] {
            let tool = list["tools"].as_array().unwrap().iter()
                .find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["inputSchema"]["properties"]["settle_ms"]["maximum"], 2000);
            assert_eq!(tool["inputSchema"]["properties"]["screenshot"]["type"], "boolean");
            assert!(tool["description"].as_str().unwrap().contains("Add screenshot: true"));
        }
        let open = request(&mut input, &mut output, 3, "tools/call", json!({"name":"desktop_open","arguments":{"node":"win","purpose":"test"}})).await;
        assert_eq!(open["structuredContent"], json!({"queued":true,"ticket":"t","position":2}));
        let wait = request(&mut input, &mut output, 4, "tools/call", json!({"name":"desktop_wait","arguments":{"ticket":"t"}})).await;
        assert_eq!(wait["structuredContent"], json!({"token":"s"}));
        let screenshot = request(&mut input, &mut output, 5, "tools/call", json!({"name":"desktop_screenshot","arguments":{"node":"win","token":"s"}})).await;
        assert_eq!(screenshot["content"], json!([{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"},{"type":"text","text":"1 × 2\nIn a script, return the image block or pass it to image()."}]));
        let jpeg = request(&mut input, &mut output, 50, "tools/call", json!({"name":"desktop_screenshot","arguments":{"node":"win","token":"s"}})).await;
        assert_eq!(jpeg["content"], json!([{"type":"image","data":"/9j/","mimeType":"image/jpeg"},{"type":"text","text":"1 × 2\nIn a script, return the image block or pass it to image()."}]));
        let click = request(&mut input, &mut output, 6, "tools/call", json!({"name":"desktop_click","arguments":{"node":"win","token":"s","x":1,"y":2}})).await;
        assert_eq!(click, json!({"content":[{"type":"text","text":"{\"ok\":true}"}],
            "structuredContent":{"ok":true}}));
        for (index, (name, arguments)) in [
            ("desktop_move", json!({"node":"win","token":"s","x":3,"y":4})),
            ("desktop_scroll", json!({"node":"win","token":"s","x":-100,"y":100})),
            ("desktop_key", json!({"node":"win","token":"s","key":"a","modifiers":["control"]})),
            ("desktop_type", json!({"node":"win","token":"s","text":"hi"})),
            ("desktop_launch", json!({"node":"win","token":"s","program":"app"})),
            ("desktop_exec", json!({"node":"win","token":"s","argv":["echo","hi"],"timeout_secs":3600})),
            ("desktop_close", json!({"node":"win","token":"s"})),
        ].into_iter().enumerate() {
            let response = request(&mut input, &mut output, 10 + index as u64, "tools/call", json!({"name":name,"arguments":arguments})).await;
            assert_ne!(response["isError"], true, "{name}: {response}");
        }
        for (id, name, arguments, message) in [
            (30, "desktop_scroll", json!({"node":"win","token":"s","x":101,"y":0}), "argument x must be between -100 and 100"),
            (31, "desktop_click", json!({"node":"win","token":"s","x":1,"y":2,"count":11}), "argument count must be between 1 and 10"),
            (32, "desktop_exec", json!({"node":"win","token":"s","argv":["echo"],"timeout_secs":3601}), "invalid argument: timeout_secs"),
            (33, "desktop_open", json!({"node":"win","purpose":"  "}), "invalid argument: purpose"),
            (34, "desktop_steps", json!({"node":"win","token":"s","screenshot":false,
                "steps":[{"action":"move","x":0,"y":0},
                    {"action":"scroll","x":101,"y":0}]}),
                "step 2: argument x must be between -100 and 100"),
        ] {
            let invalid = request(&mut input, &mut output, id, "tools/call", json!({"name":name,"arguments":arguments})).await;
            assert_eq!(invalid["isError"], true);
            assert_eq!(invalid["content"][0]["text"], message);
        }
        fake.await.unwrap();
        drop(input);
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_nodes_schema_forwarding_and_missing_node_hint() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            for (op, args, reply) in [
                ("nodes", json!({}), json!({"ok":true,"result":{"nodes":[{"id":"win-desktop","os":null,"online":false}]}})),
                ("open", json!({"node":"missing","controller":"agent — test"}), json!({"ok":false,"error":{"code":"not_found","message":"node not found: missing"}})),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                BufReader::new(r).read_line(&mut line).await.unwrap();
                assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"caller":"agent","op":op,"args":args}));
                w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .env("HOME", dir.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        async fn request(input: &mut tokio::process::ChildStdin, output: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, id: u64, method: &str, params: Value) -> Value {
            input.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response["id"], id);
            response["result"].clone()
        }
        let list = request(&mut input, &mut output, 1, "tools/list", json!({})).await;
        let nodes = list["tools"].as_array().unwrap().iter().find(|t| t["name"] == "desktop_nodes").unwrap();
        assert_eq!(nodes["inputSchema"], json!({"type":"object","properties":{},"required":[],"additionalProperties":false}));
        let open = list["tools"].as_array().unwrap().iter().find(|t| t["name"] == "desktop_open").unwrap();
        assert!(open["description"].as_str().unwrap().contains("desktop_nodes"));
        assert!(open["description"].as_str().unwrap().contains("core"));
        assert!(open["inputSchema"]["properties"]["node"]["description"].as_str().unwrap().contains("desktop_nodes"));
        let invalid = request(&mut input, &mut output, 2, "tools/call", json!({"name":"desktop_nodes","arguments":{"extra":true}})).await;
        assert_eq!(invalid["isError"], true);
        assert_eq!(invalid["content"][0]["text"], "unknown argument: extra");
        let nodes = request(&mut input, &mut output, 3, "tools/call", json!({"name":"desktop_nodes","arguments":{}})).await;
        assert_eq!(nodes["structuredContent"], json!({"nodes":[{"id":"win-desktop","os":null,"online":false}]}));
        let missing = request(&mut input, &mut output, 4, "tools/call", json!({"name":"desktop_open","arguments":{"node":"missing","purpose":"test"}})).await;
        assert_eq!(missing["isError"], true);
        assert_eq!(missing["content"][0]["text"], "not_found: node not found: missing; call desktop_nodes to discover node IDs");
        fake.await.unwrap();
        drop(input);
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_steps_execute_and_stop() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            let ok = json!({"ok":true,"result":{"ok":true}});
            let image = json!({"ok":true,"result":{
                "png":"iVBORw0KGgo=","width":1,"height":2}});
            let bad = json!({"ok":false,"error":{"code":"invalid","message":"bad"}});
            let closed = json!({"ok":false,"error":{"code":"no_session","message":"closed"}});
            let launch = json!({"ok":false,"error":{"code":"internal",
                "message":"application started but no window was verified in front"}});
            for (kind, payload, response) in [
                ("desktop.pointer.move", json!({"x":1,"y":2}), ok.clone()),
                ("desktop.pointer.move", json!({"x":3,"y":4}), ok.clone()),
                ("desktop.pointer.click", json!({"button":"right","count":2}), ok.clone()),
                ("desktop.type", json!({"text":"hi"}), ok.clone()),
                ("desktop.key", json!({"key":"a","modifiers":["control"]}), ok.clone()),
                ("desktop.screenshot", json!({"display":0,"max_dimension":null}), image.clone()),
                ("desktop.pointer.move", json!({"x":1,"y":2}), ok.clone()),
                ("desktop.type", json!({"text":"hi"}), bad.clone()),
                ("desktop.screenshot", json!({"display":0,"max_dimension":null}), image),
                ("desktop.launch", json!({"program":"app","args":[]}), launch.clone()),
                ("desktop.launch", json!({"program":"app","args":[]}), launch.clone()),
                ("desktop.launch", json!({"program":"app","args":[]}), launch.clone()),
                ("desktop.launch", json!({"program":"app","args":[]}), launch),
                ("desktop.launch", json!({"program":"app","args":[]}),
                    json!({"ok":false,"error":{"code":"internal",
                        "message":"application opened but the window may not accept input yet"}})),
                ("desktop.screenshot", json!({"display":0,"max_dimension":null}),
                    json!({"ok":true,"result":{"png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.pointer.move", json!({"x":1,"y":2}), ok.clone()),
                ("desktop.type", json!({"text":"hi"}), closed),
                ("desktop.type", json!({"text":"hi"}), ok.clone()),
                ("desktop.type", json!({"text":"hi"}), ok),
                ("desktop.screenshot", json!({"display":0,"max_dimension":null}), bad),
                ("desktop.pointer.move", json!({"x":1,"y":2}),
                    json!({"ok":true,"result":{"ok":true}})),
                ("desktop.pointer.click", json!({"button":"left","count":1}),
                    json!({"ok":false,"error":{"code":"timeout",
                        "message":"desktop call timed out"}})),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request, json!({"caller":"agent","op":"act","args":{
                    "node":"n","token":"s","request":{"type":kind,"payload":payload}}}));
                write.write_all(format!("{response}\n").as_bytes()).await.unwrap();
            }
            assert!(tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await.is_err());
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let cases = [
            (json!({"node":"n","token":"s","settle_ms":0,"steps":[
                {"action":"move","x":1,"y":2},
                {"action":"click","x":3,"y":4,"button":"right","count":2},
                {"action":"type","text":"hi"},
                {"action":"key","key":"a","modifiers":["control"]},
                {"action":"wait","ms":0}]}),
                false, concat!("5 steps done.\n1 × 2\n",
                    "In a script, return the image block or pass it to image()."), true),
            (json!({"node":"n","token":"s","settle_ms":0,"steps":[
                {"action":"move","x":1,"y":2},{"action":"type","text":"hi"},
                {"action":"key","key":"a"}]}),
                true, concat!("1 of 3 steps done. Step 2 (type) failed: invalid: bad. ",
                    "Not run: 3.\n1 × 2\nIn a script, return the image block or pass it to ",
                    "image()."), true),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"launch","program":"app"},{"action":"type","text":"hi"}]}),
                true, concat!("1 of 2 steps done. application started but no window was ",
                    "verified in front; do not launch it again Not run: 2."), false),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"launch","program":"app"},{"action":"wait","ms":0},
                {"action":"type","text":"hi"}]}),
                true, concat!("2 of 3 steps done. application started but no window was ",
                    "verified in front; do not launch it again Not run: 3."), false),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"launch","program":"app"},{"action":"wait","ms":0}]}),
                false, concat!("2 steps done.\napplication started but no window was verified ",
                    "in front; do not launch it again"), false),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"launch","program":"app"}]}),
                false, concat!("1 steps done.\napplication started but no window was verified ",
                    "in front; do not launch it again"), false),
            (json!({"node":"n","token":"s","settle_ms":0,"steps":[
                {"action":"launch","program":"app"},{"action":"type","text":"hi"}]}),
                true, concat!("1 of 2 steps done. application opened but the window may not ",
                    "accept input yet; do not launch it again Not run: 2.\n1 × 2\n",
                    "In a script, return the image block or pass it to image()."), true),
            (json!({"node":"n","token":"s","steps":[{"action":"move","x":1,"y":2},
                {"action":"type","text":"hi"},{"action":"key","key":"a"}]}),
                true, concat!("1 of 3 steps done. Step 2 (type) failed: ",
                    "la sesión de escritorio ya no está activa. Not run: 3."), false),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"type","text":"hi"}]}), false, "1 steps done.", false),
            (json!({"node":"n","token":"s","settle_ms":0,"steps":[
                {"action":"type","text":"hi"}]}),
                false, "1 steps done.\nscreenshot failed: invalid: bad", false),
            (json!({"node":"n","token":"s","screenshot":false,"steps":[
                {"action":"click","x":1,"y":2},{"action":"key","key":"a"}]}),
                true, concat!("0 of 2 steps done. Step 1 (click) may have been done but its ",
                    "result is unknown; look at the screen before repeating it. Not run: 2."),
                false),
        ];
        for (index, (args, is_error, text, image)) in cases.into_iter().enumerate() {
            let request = json!({"jsonrpc":"2.0","id":index + 1,"method":"tools/call",
                "params":{"name":"desktop_steps","arguments":args}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap())
                .unwrap();
            let result = &response["result"];
            assert_eq!(result["isError"], is_error);
            assert_eq!(result["content"][0]["text"], text);
            if image {
                assert_eq!(result["content"][1], json!({"type":"image","mimeType":"image/png",
                    "data":"iVBORw0KGgo="}));
            } else { assert_eq!(result["content"].as_array().unwrap().len(), 1); }
        }
        fake.await.unwrap();
        drop(input);
        let out = child.wait_with_output().await.unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_launch_unverified_still_captures() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            for message in ["application started but no window was verified in front",
                "application opened but could not be brought to the front",
                "application started but no window was verified in front \
                 (the program ended with code 1)",
                "No such file or directory"] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["args"]["request"]["type"], "desktop.launch");
                let error = json!({"ok":false,"error":{"code":"internal","message":message}});
                write.write_all(format!("{error}\n").as_bytes()).await.unwrap();
                if message == "No such file or directory" { continue; }
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["args"]["request"]["type"], "desktop.screenshot");
                let image = json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}});
                write.write_all(format!("{image}\n").as_bytes()).await.unwrap();
            }
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        for (id, message) in [(1, "application started but no window was verified in front"),
            (2, "application opened but could not be brought to the front"),
            (3, "application started but no window was verified in front \
                (the program ended with code 1)"),
            (4, "No such file or directory")] {
            let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"desktop_launch","arguments":{"node":"n","token":"s",
                "program":"app","screenshot":true,"settle_ms":0}}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let line = output.next_line().await.unwrap().unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            let result = &response["result"];
            assert_eq!(result["isError"], id == 4);
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(message));
            if id != 4 {
                assert!(text.contains("do not launch it again"));
                assert_eq!(result["content"][1]["mimeType"], "image/png");
            }
        }
        fake.await.unwrap();
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_click_with_capture() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            for (kind, reply) in [
                ("desktop.pointer.move", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.pointer.click", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.pointer.move", json!({"ok":false,"error":{
                    "code":"invalid","message":"Maple"}})),
                ("desktop.pointer.move", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.pointer.click", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":false,"error":{
                    "code":"invalid","message":"Magnet"}})),
                ("desktop.pointer.move", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.pointer.scroll", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.key", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.type", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
                ("desktop.launch", json!({"ok":true,"result":{"ok":true}})),
                ("desktop.screenshot", json!({"ok":true,"result":{
                    "png":"iVBORw0KGgo=","width":1,"height":2}})),
            ] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["args"]["request"]["type"], kind);
                if kind == "desktop.screenshot" {
                    assert_eq!(request["args"]["request"]["payload"]["max_dimension"], 400);
                }
                write.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        for id in 1..=3 {
            let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"desktop_click","arguments":{"node":"n","token":"s",
                "x":1,"y":2,"screenshot":true,"max_dimension":400,"settle_ms":0}}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap())
                .unwrap();
            let result = &response["result"];
            match id {
                1 => {
                    assert_eq!(result["content"].as_array().unwrap().len(), 2);
                    assert_eq!(result["content"][0]["type"], "text");
                    assert!(result["content"][0]["text"].as_str().unwrap().contains("1 × 2"));
                    assert_eq!(result["content"][1]["mimeType"], "image/png");
                }
                2 => assert_eq!(result["isError"], true),
                _ => {
                    assert_eq!(result["isError"], false);
                    assert_eq!(result["content"], json!([{"type":"text",
                        "text":"Action done. The capture failed: invalid: Magnet."}]));
                }
            }
        }
        for (index, (name, mut args)) in [
            ("desktop_move", json!({"x":1,"y":2})),
            ("desktop_scroll", json!({"x":1,"y":2})),
            ("desktop_key", json!({"key":"a"})),
            ("desktop_type", json!({"text":"Maple"})),
            ("desktop_launch", json!({"program":"Magnet"})),
        ].into_iter().enumerate() {
            args["node"] = json!("n");
            args["token"] = json!("s");
            args["screenshot"] = json!(true);
            args["settle_ms"] = json!(0);
            args["max_dimension"] = json!(400);
            let request = json!({"jsonrpc":"2.0","id":index + 4,"method":"tools/call",
                "params":{"name":name,"arguments":args}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap())
                .unwrap();
            assert_eq!(response["result"]["content"][1]["mimeType"], "image/png");
        }
        for (key, value) in [("screenshot", json!(1)), ("settle_ms", json!(2001)),
            ("max_dimension", json!(0))] {
            let mut args = json!({"node":"n","token":"s","x":1,"y":2});
            args[key] = value;
            let request = json!({"jsonrpc":"2.0","id":20,"method":"tools/call",
                "params":{"name":"desktop_move","arguments":args}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap())
                .unwrap();
            assert_eq!(response["result"]["isError"], true);
            assert_eq!(response["result"]["content"][0]["text"],
                format!("invalid argument: {key}"));
        }
        fake.await.unwrap();
        for (key, value) in [("settle_ms", json!(0)), ("max_dimension", json!(400))] {
            for screenshot in [None, Some(false)] {
                let mut args = json!({"node":"n","token":"s","x":1,"y":2});
                args[key] = value.clone();
                if let Some(value) = screenshot { args["screenshot"] = json!(value); }
                let request = json!({"jsonrpc":"2.0","id":30,"method":"tools/call",
                    "params":{"name":"desktop_move","arguments":args}});
                input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
                let line = output.next_line().await.unwrap().unwrap();
                let response: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(response["result"]["isError"], true);
                assert_eq!(response["result"]["content"][0]["text"],
                    format!("{key} requires screenshot: true"));
            }
        }
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.unwrap();
}

struct Capture;
impl nova_pair::Announcer for Capture {
    fn announce(&self, _: &nova_pair::Announcement) -> std::io::Result<()> { Ok(()) }
    fn withdraw(&self) {}
}

#[tokio::test]
async fn default_caller_uses_paired_node_id() {
    use nova_pair::{App, ClientInfo, PairingClient};
    use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};
    tokio::time::timeout(Duration::from_secs(20), async {
        let dir = tempfile::tempdir().unwrap();
        let client = PairingClient::open(dir.path(), App::Client, ClientInfo { name: "node".into(), os: "test".into(), user: "user".into() }).unwrap();
        let listener = client.start(Arc::new(Capture), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let ca = nova_pki::Ca::generate(now).unwrap();
        let mut contact = nova_pair::connect(&listener.endpoint.to_string(), None).await.unwrap();
        let csr = contact.fetch_csr().await.unwrap();
        let cert = ca.issue_client(&csr, "linux-1", App::Client.role(), now).unwrap();
        let bundle = nova_pair::Bundle { node_id: "linux-1".into(), role: "node".into(), nonce: contact.hello.nonce.clone(), core_addrs: vec!["127.0.0.1:7443".into()], ca_cert: nova_pair::hex(ca.cert_der()), client_cert: nova_pair::hex(&cert.der) };
        contact.send_bundle(&bundle.sign(&ca).unwrap()).await.unwrap();
        listener.wait().await;
        drop(client);
        let socket = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            let (stream, _) = socket.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut line = String::new();
            BufReader::new(r).read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["caller"], "gentle-shell linux-1");
            assert_eq!(request["args"]["controller"], "gentle-shell linux-1 — testing");
            w.write_all(b"{\"ok\":true,\"result\":{\"token\":\"s\"}}\n").await.unwrap();
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .arg("--state-dir").arg(dir.path()).arg("mcp").env("HOME", dir.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"desktop_open","arguments":{"node":"win","purpose":"testing"}}})).as_bytes()).await.unwrap();
        drop(input);
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let response: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(response["result"]["structuredContent"]["token"], "s");
        assert!(result.stderr.is_empty());
        fake.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn desktop_errors_preserve_spanish_messages() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let fake = tokio::spawn(async move {
            for (code, message) in [("busy", "failure"), ("no_session", "failure"), ("busy", "too many desktop calls"), ("offline", "core disconnected")] {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                BufReader::new(r).read_line(&mut line).await.unwrap();
                w.write_all(format!("{}\n", json!({"ok":false,"error":{"code":code,"message":message}})).as_bytes()).await.unwrap();
            }
        });
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-client"))
            .args(["--state-dir", dir.path().to_str().unwrap(), "mcp", "--caller", "agent"])
            .env("HOME", dir.path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        for (id, message) in [(1, "otra captura en curso; reintenta en un momento"), (2, "la sesión de escritorio ya no está activa"), (3, "demasiadas llamadas de escritorio; reintenta en un momento")] {
            input.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"desktop_screenshot","arguments":{"node":"win","token":"s"}}})).as_bytes()).await.unwrap();
            let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(response["result"]["isError"], true);
            assert_eq!(response["result"]["content"][0]["text"], message);
        }
        input.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"desktop_wait","arguments":{"ticket":"t"}}})).as_bytes()).await.unwrap();
        let response: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert_ne!(response["result"]["isError"], true);
        assert_eq!(response["result"]["structuredContent"]["message"], "conexión interrumpida; sigues en cola (posición desconocida); vuelve a llamar a desktop_wait con el mismo ticket");
        fake.await.unwrap();
        drop(input);
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success());
        assert!(result.stderr.is_empty());
    }).await.unwrap();
}
