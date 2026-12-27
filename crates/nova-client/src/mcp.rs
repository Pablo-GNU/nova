//! Local desktop MCP server. The daemon owns the authenticated core connection.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{io::{self, BufRead, Write}, path::Path, time::{Duration, Instant}};

const EXEC_TIMEOUT_MAX: u64 = 3600;
const MAX_LINE: u64 = 1024 * 1024;

pub fn serve(dir: &Path, caller: &str) -> Result<(), String> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|e| e.to_string())? == 0 { break; }
        let response = match serde_json::from_slice::<Value>(&line) {
            Ok(value) => handle(value, dir, caller),
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
        };
        if let Some(response) = response {
            writeln!(output, "{response}").map_err(|e| e.to_string())?;
            output.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn tools() -> Value {
    let node = json!({"type":"string","description":"Node ID, including child IDs such as win-desktop/wsl."});
    let token = json!({"type":"string","description":"Token returned by desktop_open or desktop_wait."});
    let string = json!({"type":"string"});
    let integer = json!({"type":"integer"});
    let strings = json!({"type":"array","items":{"type":"string"}});
    let mut list = Vec::new();
    for (name, description, properties, required) in [
        ("desktop_open", "Request human confirmation. If queued, use desktop_wait with the returned ticket; otherwise use the returned token.", json!({"node":node,"purpose":string}), json!(["node","purpose"])),
        ("desktop_wait", "Wait up to 10 minutes for a queued desktop request; call again with the same ticket if still queued.", json!({"ticket":string}), json!(["ticket"])),
        ("desktop_screenshot", "Capture the screen as a PNG or JPEG image.", json!({"node":node,"token":token,"max_dim":{"type":"integer","minimum":1},"display":{"type":"integer","minimum":0}}), json!(["node","token"])),
        ("desktop_click", "Move to coordinates and click; the two actions are not atomic.", json!({"node":node,"token":token,"x":integer,"y":integer,"button":{"type":"string","enum":["left","middle","right"]},"count":{"type":"integer","minimum":1,"maximum":10}}), json!(["node","token","x","y"])),
        ("desktop_move", "Move the pointer.", json!({"node":node,"token":token,"x":integer,"y":integer}), json!(["node","token","x","y"])),
        ("desktop_scroll", "Scroll the pointer by x and y.", json!({"node":node,"token":token,"x":{"type":"integer","minimum":-100,"maximum":100},"y":{"type":"integer","minimum":-100,"maximum":100}}), json!(["node","token","x","y"])),
        ("desktop_key", "Press a key with optional modifiers.", json!({"node":node,"token":token,"key":string,"modifiers":{"type":"array","items":{"type":"string","enum":["shift","control","alt","meta"]}}}), json!(["node","token","key"])),
        ("desktop_type", "Type text.", json!({"node":node,"token":token,"text":string}), json!(["node","token","text"])),
        ("desktop_launch", "Launch a program.", json!({"node":node,"token":token,"program":string,"args":strings}), json!(["node","token","program"])),
        ("desktop_exec", "Execute a command inside the confirmed desktop session.", json!({"node":node,"token":token,"argv":{"type":"array","items":{"type":"string"},"minItems":1},"cwd":string,"timeout_secs":{"type":"integer","minimum":1,"maximum":EXEC_TIMEOUT_MAX}}), json!(["node","token","argv"])),
        ("desktop_close", "Close the desktop session.", json!({"node":node,"token":token}), json!(["node","token"])),
    ] {
        let mut properties = properties;
        let mut description = description.to_owned();
        if capture_action(name) {
            properties["screenshot"] = json!({"type":"boolean"});
            properties["max_dimension"] = json!({"type":"integer","minimum":1});
            properties["settle_ms"] = json!({"type":"integer","minimum":0,"maximum":2000});
            description.push_str(" Add screenshot: true to see the result in the same answer.");
        }
        if name == "desktop_exec" {
            description.push_str(concat!(" For commands and files; do not use it to open ",
                "windows: use desktop_launch."));
        }
        list.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
    }
    json!(list)
}

fn handle(request: Value, dir: &Path, caller: &str) -> Option<Value> {
    let id = request.get("id").cloned();
    if !request.is_object() || request["jsonrpc"] != "2.0" || !request["method"].is_string()
        || id.as_ref().is_some_and(|id| !(id.is_string() || id.is_number())) {
        return Some(error(Value::Null, -32600, "Invalid Request"));
    }
    let method = request["method"].as_str().unwrap();
    let id = id?;
    let result = match method {
        "initialize" => json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"nova-desktop","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}),
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or("");
            if !tools().as_array().unwrap().iter().any(|tool| tool["name"] == name) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            let empty = json!({});
            let args = request["params"].get("arguments").unwrap_or(&empty);
            desktop_answer(dir, name, args, caller)
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn capture_action(name: &str) -> bool {
    matches!(name, "desktop_click" | "desktop_move" | "desktop_scroll" | "desktop_key"
        | "desktop_type" | "desktop_launch")
}

fn screenshot_content(data: &Value) -> Result<(Value, String), String> {
    let png = data["png"].as_str().ok_or("invalid screenshot result")?;
    let width = data["width"].as_u64().ok_or("invalid screenshot result")?;
    let height = data["height"].as_u64().ok_or("invalid screenshot result")?;
    if png.len() > nova_proto::MAX_DESKTOP_SCREENSHOT_BASE64_BYTES {
        return Err("invalid screenshot result".into());
    }
    let bytes = STANDARD.decode(png).map_err(|_| "invalid screenshot result")?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
        else if bytes.starts_with(&[0xff, 0xd8, 0xff]) { "image/jpeg" }
        else { return Err("invalid screenshot result".into()); };
    let text = format!("{width} × {height}\nIn a script, return the image block or pass it to \
        image().");
    Ok((json!({"type":"image","data":png,"mimeType":mime}), text))
}

fn desktop_answer(dir: &Path, name: &str, args: &Value, caller: &str) -> Value {
    let result = (|| -> Result<Value, String> {
        let mut action_args = args.clone();
        let mut capture = false;
        let mut settle = 150;
        let mut max_dimension = None;
        if capture_action(name) {
            let object = action_args.as_object_mut().ok_or("arguments must be an object")?;
            if let Some(value) = object.remove("screenshot") {
                capture = value.as_bool().ok_or("invalid argument: screenshot")?;
            }
            if let Some(value) = object.remove("settle_ms") {
                settle = value.as_u64().filter(|v| *v <= 2000)
                    .ok_or("invalid argument: settle_ms")?;
            }
            if let Some(value) = object.remove("max_dimension") {
                if !value.as_u64().is_some_and(|v| v > 0 && u32::try_from(v).is_ok()) {
                    return Err("invalid argument: max_dimension".into());
                }
                max_dimension = Some(value);
            }
        }
        if capture_action(name) && !capture {
            for key in ["settle_ms", "max_dimension"] {
                if args.get(key).is_some() {
                    return Err(format!("{key} requires screenshot: true"));
                }
            }
        }
        let (data, notice) = match desktop_call(dir, name, &action_args, caller) {
            Ok(data) => (data, None),
            Err(error) if name == "desktop_launch"
                && nova_proto::launch_unverified(
                    error.strip_prefix("internal: ").unwrap_or(&error)) => {
                (Value::Null, Some(format!("{}; do not launch it again",
                    error.strip_prefix("internal: ").unwrap_or(&error))))
            }
            Err(error) => return Err(error),
        };
        if name == "desktop_screenshot" {
            let (image, text) = screenshot_content(&data)?;
            return Ok(json!({"content":[image,{"type":"text","text":text}]}));
        }
        if !capture {
            if let Some(notice) = notice {
                return Ok(json!({"isError":false,"content":[{"type":"text","text":notice}]}));
            }
            return Ok(json!({"content":[{"type":"text","text":data.to_string()}],
                "structuredContent":data}));
        }
        std::thread::sleep(Duration::from_millis(settle));
        let mut capture_args = json!({"node":args["node"],"token":args["token"]});
        if let Some(value) = max_dimension { capture_args["max_dim"] = value; }
        let image = desktop_call(dir, "desktop_screenshot", &capture_args, caller)
            .and_then(|data| screenshot_content(&data));
        match image {
            Ok((image, text)) => {
                let unverified = notice.is_some();
                let mut result = json!({"content":[{"type":"text","text":format!("{}\n{text}",
                    notice.unwrap_or_else(|| data.to_string()))}, image]});
                if unverified { result["isError"] = json!(false); }
                Ok(result)
            },
            Err(reason) => Ok(json!({"isError":false,"content":[{"type":"text",
                "text":format!("{} The capture failed: {reason}.",
                    notice.unwrap_or_else(|| "Action done.".into()))}]})),
        }
    })();
    result.unwrap_or_else(|message| {
        json!({"content":[{"type":"text","text":message}],"isError":true})
    })
}

fn desktop_call(dir: &Path, name: &str, args: &Value, caller: &str) -> Result<Value, String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    let (required, optional): (&[&str], &[&str]) = match name {
        "desktop_open" => (&["node", "purpose"], &[]),
        "desktop_wait" => (&["ticket"], &[]),
        "desktop_close" => (&["node", "token"], &[]),
        "desktop_screenshot" => (&["node", "token"], &["display", "max_dim"]),
        "desktop_click" => (&["node", "token", "x", "y"], &["button", "count"]),
        "desktop_move" | "desktop_scroll" => (&["node", "token", "x", "y"], &[]),
        "desktop_key" => (&["node", "token", "key"], &["modifiers"]),
        "desktop_type" => (&["node", "token", "text"], &[]),
        "desktop_launch" => (&["node", "token", "program"], &["args"]),
        "desktop_exec" => (&["node", "token", "argv"], &["cwd", "timeout_secs"]),
        _ => return Err("unknown desktop tool".into()),
    };
    for key in args.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) { return Err(format!("unknown argument: {key}")); }
    }
    if name == "desktop_click" && args.get("count").is_some_and(|v| !v.as_u64().is_some_and(|n| (1..=10).contains(&n))) {
        return Err("argument count must be between 1 and 10".into());
    }
    if name == "desktop_scroll" {
        for key in ["x", "y"] {
            if args.get(key).is_some_and(|v| !v.as_i64().is_some_and(|n| (-100..=100).contains(&n))) { return Err(format!("argument {key} must be between -100 and 100")); }
        }
    }
    for key in required.iter().chain(optional) {
        let Some(value) = args.get(*key) else {
            if required.contains(key) { return Err(format!("missing argument: {key}")); }
            continue;
        };
        let valid = match *key {
            "x" | "y" => value.as_i64().is_some_and(|v| i32::try_from(v).is_ok()),
            "display" => value.as_u64().is_some_and(|v| u32::try_from(v).is_ok()),
            "max_dim" | "count" => value.as_u64().is_some_and(|v| v > 0 && u32::try_from(v).is_ok()),
            "timeout_secs" => value.as_u64().is_some_and(|v| (1..=EXEC_TIMEOUT_MAX).contains(&v)),
            "node" | "token" | "ticket" | "key" | "program" => value.as_str().is_some_and(|v| !v.is_empty()),
            "button" => value.as_str().is_some_and(|v| matches!(v, "left" | "middle" | "right")),
            "modifiers" => value.as_array().is_some_and(|a| a.iter().all(|v| v.as_str().is_some_and(|s| matches!(s,"shift" | "control" | "alt" | "meta")))),
            "args" | "argv" => value.as_array().is_some_and(|a| (*key != "argv" || !a.is_empty()) && a.iter().all(Value::is_string)),
            _ => value.is_string(),
        };
        if !valid { return Err(format!("invalid argument: {key}")); }
    }
    let node = args.get("node").unwrap_or(&Value::Null);
    let (op, payload) = match name {
        "desktop_open" => {
            let clean: String = args["purpose"].as_str().unwrap().chars().filter(|c| !c.is_control()).collect();
            let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
            let clean: String = clean.chars().take(120).collect();
            let clean = clean.trim_end();
            if clean.is_empty() { return Err("invalid argument: purpose".into()); }
            ("open", json!({"node":node,"controller":format!("{caller} — {clean}")}))
        },
        "desktop_wait" => ("wait", json!({"ticket":args["ticket"]})),
        "desktop_close" => ("close", json!({"node":node,"token":args["token"]})),
        _ => {
            let (kind, payload) = match name {
                "desktop_screenshot" => ("desktop.screenshot", json!({"display":args.get("display").cloned().unwrap_or(json!(0)),"max_dimension":args.get("max_dim").cloned().unwrap_or(Value::Null)})),
                "desktop_move" | "desktop_click" => ("desktop.pointer.move", json!({"x":args["x"],"y":args["y"]})),
                "desktop_scroll" => ("desktop.pointer.scroll", json!({"x":args["x"],"y":args["y"]})),
                "desktop_key" => ("desktop.key", json!({"key":args["key"],"modifiers":args.get("modifiers").cloned().unwrap_or(json!([]))})),
                "desktop_type" => ("desktop.type", json!({"text":args["text"]})),
                "desktop_launch" => ("desktop.launch", json!({"program":args["program"],"args":args.get("args").cloned().unwrap_or(json!([]))})),
                "desktop_exec" => { let argv = args["argv"].as_array().unwrap(); ("desktop.exec", json!({"request":{"command":{"kind":"argv","program":argv[0],"args":&argv[1..]},"cwd":args.get("cwd"),"env":{},"stdin":false,"timeout_secs":args.get("timeout_secs"),"max_output_bytes":null}})) },
                _ => unreachable!(),
            };
            ("act", json!({"node":node,"token":args["token"],"request":{"type":kind,"payload":payload}}))
        }
    };
    let result = if name == "desktop_wait" {
        wait_with_deadline(Duration::from_secs(600), |remaining| ipc_call(dir, caller, op, payload.clone(), Some(remaining)))?
    } else {
        ipc_call(dir, caller, op, payload.clone(), None)?
    };
    if name == "desktop_click" {
        return ipc_call(dir, caller, "act", json!({"node":node,"token":args["token"],"request":{"type":"desktop.pointer.click","payload":{"button":args.get("button").cloned().unwrap_or(json!("left")),"count":args.get("count").cloned().unwrap_or(json!(1))}}}), None);
    }
    Ok(result)
}

fn wait_with_deadline(timeout: Duration, mut call: impl FnMut(Duration) -> Result<Value, String>) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    let mut position = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Ok(wait_retry(position, false)); }
        match call(remaining) {
            Ok(result) if result["queued"] != true => return Ok(result),
            Ok(result) => position = result["position"].as_u64().or(position),
            Err(_) if Instant::now() >= deadline => return Ok(wait_retry(position, false)),
            Err(error) if error == "timeout: desktop call timed out" => {},
            Err(error) if error.starts_with("IPC local no disponible:") || error.starts_with("offline:") => return Ok(wait_retry(position, true)),
            Err(error) => return Err(error),
        }
        std::thread::sleep(Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())));
    }
}

fn wait_retry(position: Option<u64>, disconnected: bool) -> Value {
    let position_text = position.map(|n| n.to_string()).unwrap_or_else(|| "desconocida".into());
    let prefix = if disconnected { "conexión interrumpida; " } else { "" };
    json!({"queued":true,"position":position,"message":format!("{prefix}sigues en cola (posición {position_text}); vuelve a llamar a desktop_wait con el mismo ticket")})
}

#[cfg(unix)]
fn ipc_call(dir: &Path, caller: &str, op: &str, args: Value, remaining: Option<Duration>) -> Result<Value, String> {
    use std::{io::Read, os::unix::net::UnixStream};
    let mut stream = UnixStream::connect(dir.join("desktop.sock")).map_err(|e| format!("IPC local no disponible: {e}"))?;
    configure_stream(&stream, op, &args)?;
    if let Some(remaining) = remaining {
        stream.set_read_timeout(Some(remaining.min(nova_client::desktop_ipc::call_timeout(op, &args) + Duration::from_secs(5)))).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(remaining.min(Duration::from_secs(10)))).map_err(|e| e.to_string())?;
    }
    writeln!(stream, "{}", json!({"caller":caller,"op":op,"args":args})).map_err(|e| format!("IPC local no disponible: {e}"))?;
    let mut line = Vec::new();
    io::BufReader::new(stream).take(MAX_LINE + 1).read_until(b'\n', &mut line).map_err(|e| format!("IPC local no disponible: {e}"))?;
    if line.is_empty() { return Err("IPC local no disponible: daemon disconnected".into()); }
    if line.len() as u64 > MAX_LINE || line.last() != Some(&b'\n') { return Err("invalid daemon response".into()); }
    let response: Value = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
    parse_response(response)
}

#[cfg(unix)]
fn configure_stream(stream: &std::os::unix::net::UnixStream, op: &str, args: &Value) -> Result<(), String> {
    use std::time::Duration;
    let deadline = nova_client::desktop_ipc::call_timeout(op, args) + Duration::from_secs(5);
    stream.set_read_timeout(Some(deadline)).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    Ok(())
}

fn parse_response(response: Value) -> Result<Value, String> {
    if response["ok"] == true { return response.get("result").cloned().ok_or_else(|| "missing desktop result".into()); }
    let code = response["error"]["code"].as_str().unwrap_or("internal");
    let message = response["error"]["message"].as_str().unwrap_or("desktop request failed");
    Err(match code { "busy" if message == "too many desktop calls" => "demasiadas llamadas de escritorio; reintenta en un momento".into(), "busy" => "otra captura en curso; reintenta en un momento".into(), "no_session" => "la sesión de escritorio ya no está activa".into(), _ => format!("{code}: {message}") })
}

#[cfg(windows)]
fn ipc_call(dir: &Path, caller: &str, op: &str, args: Value, remaining: Option<Duration>) -> Result<Value, String> {
    let deadline = (nova_client::desktop_ipc::call_timeout(op, &args) + Duration::from_secs(5)).min(remaining.unwrap_or(Duration::MAX));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let response = runtime.block_on(nova_client::desktop_ipc::windows::exchange(dir, json!({"caller":caller,"op":op,"args":args}), deadline)).map_err(|e| format!("IPC local no disponible: {e}"))?;
    parse_response(response)
}

#[cfg(not(any(unix, windows)))]
fn ipc_call(_dir: &Path, _caller: &str, _op: &str, _args: Value, _remaining: Option<Duration>) -> Result<Value, String> {
    Err("desktop IPC is unsupported on this platform".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixStream, time::Duration};

    #[test]
    fn wait_deadline_and_disconnect_are_retryable() {
        let result = wait_with_deadline(Duration::from_millis(5), |_| Ok(json!({"queued":true,"position":3}))).unwrap();
        assert_eq!(result["message"], "sigues en cola (posición 3); vuelve a llamar a desktop_wait con el mismo ticket");
        assert_eq!(result["position"], 3);
        let mut calls = 0;
        let result = wait_with_deadline(Duration::from_secs(2), |_| {
            calls += 1;
            if calls == 1 { Ok(json!({"queued":true,"position":2})) } else { Err("offline: core disconnected".into()) }
        }).unwrap();
        assert_eq!(result["message"], "conexión interrumpida; sigues en cola (posición 2); vuelve a llamar a desktop_wait con el mismo ticket");
        assert_eq!(parse_response(json!({"ok":false,"error":{"code":"busy","message":"too many desktop calls"}})).unwrap_err(), "demasiadas llamadas de escritorio; reintenta en un momento");
    }

    #[test]
    fn ipc_read_deadline_matches_each_call() {
        let (stream, _) = UnixStream::pair().unwrap();
        for (op, args, expected) in [
            ("wait", json!({"ticket":"t"}), 125),
            ("act", json!({"request":{"type":"desktop.exec","payload":{"request":{"timeout_secs":3600}}}}), 3620),
            ("act", json!({"request":{"type":"desktop.exec","payload":{"request":{"timeout_secs":null}}}}), 80),
            ("open", json!({}), 155),
        ] {
            configure_stream(&stream, op, &args).unwrap();
            assert_eq!(stream.read_timeout().unwrap(), Some(Duration::from_secs(expected)));
        }
    }
}
