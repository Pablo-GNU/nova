//! Local desktop MCP server. The daemon owns the authenticated core connection.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{io::{self, BufRead, Write}, path::Path, time::{Duration, Instant}};

const DESKTOP_RESULT_UNKNOWN: &str = "desktop action outcome unknown";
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
    let node = json!({"type":"string","description":"Node ID from desktop_nodes, including child IDs such as win-desktop/wsl."});
    let token = json!({"type":"string","description":"Token returned by desktop_open or desktop_wait."});
    let string = json!({"type":"string"});
    let integer = json!({"type":"integer"});
    let strings = json!({"type":"array","items":{"type":"string"}});
    let mut list = Vec::new();
    for (name, description, properties, required) in [
        ("desktop_nodes", "List approved nodes and their operating system and online status.", json!({}), json!([])),
        ("desktop_open", "Call desktop_nodes first if the node name is unknown; the core itself is not a node. Request human confirmation. If queued, use desktop_wait with the returned ticket; otherwise use the returned token.", json!({"node":node,"purpose":string}), json!(["node","purpose"])),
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
            description.push_str(" Add screenshot: true to see the result in the same answer. Use desktop_steps for multiple actions.");
        }
        if name == "desktop_exec" {
            description.push_str(concat!(" For commands and files; do not use it to open ",
                "windows: use desktop_launch."));
        }
        list.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
    }
    list.push(json!({"name":"desktop_steps","description":concat!(
        "Run several desktop steps in one call, much faster than single calls. ",
        "An unverified window stops further actions. ",
        "Example: [{\"action\":\"type\",\"text\":\"hello\"}]."),
        "inputSchema":{"type":"object","properties":{"node":node,"token":token,
            "steps":{"type":"array","minItems":1,"maxItems":20,
                "description":"Waits total at most 10000 ms.","items":{"type":"object",
                "required":["action"],"additionalProperties":false,"properties":{
                "action":{"type":"string","enum":["move","click","scroll","key","type",
                    "launch","wait"]},
                "x":{"type":"integer","description":"Move, click or scroll x."},
                "y":{"type":"integer","description":"Move, click or scroll y."},
                "button":{"type":"string","enum":["left","middle","right"]},
                "count":{"type":"integer","minimum":1,"maximum":10},
                "key":{"type":"string"},"modifiers":{"type":"array","items":{
                    "type":"string","enum":["shift","control","alt","meta"]}},
                "text":{"type":"string"},"program":{"type":"string"},
                "args":{"type":"array","items":{"type":"string"}},
                "ms":{"type":"integer","minimum":0,"maximum":2000}}}},
            "screenshot":{"type":"boolean","default":true},
            "max_dimension":{"type":"integer","minimum":1},
            "settle_ms":{"type":"integer","minimum":0,"maximum":2000}},
            "required":["node","token","steps"],"additionalProperties":false}}));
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
            if name == "desktop_steps" { desktop_steps(dir, args, caller) }
            else { desktop_answer(dir, name, args, caller) }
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

struct Step {
    name: &'static str,
    args: Value,
    wait: Option<Duration>,
}

fn parse_steps(args: &Value) -> Result<Vec<Step>, String> {
    let object = args.as_object().ok_or("arguments must be an object")?;
    for key in object.keys() {
        if !["node", "token", "steps", "screenshot", "max_dimension", "settle_ms"]
            .contains(&key.as_str()) {
            return Err(format!("unknown argument: {key}"));
        }
    }
    let target = json!({"node":args["node"],"token":args["token"]});
    check_desktop("desktop_close", &target)?;
    if args.get("screenshot").is_some_and(|v| !v.is_boolean()) {
        return Err("invalid argument: screenshot".into());
    }
    if args.get("max_dimension").is_some_and(|v| {
        !v.as_u64().is_some_and(|n| n > 0 && u32::try_from(n).is_ok())
    }) { return Err("invalid argument: max_dimension".into()); }
    if args.get("settle_ms").is_some_and(|v| !v.as_u64().is_some_and(|n| n <= 2000)) {
        return Err("invalid argument: settle_ms".into());
    }
    let steps = args["steps"].as_array().filter(|v| !v.is_empty() && v.len() <= nova_proto::DESKTOP_STEPS_MAX)
        .ok_or("steps must contain between 1 and 20 steps")?;
    let mut result = Vec::new();
    let mut total_wait = 0;
    for (index, step) in steps.iter().enumerate() {
        let parsed = (|| -> Result<Step, String> {
            let fields = step.as_object().ok_or("invalid step")?;
            let name = match step["action"].as_str() {
                Some("move") => "desktop_move", Some("click") => "desktop_click",
                Some("scroll") => "desktop_scroll", Some("key") => "desktop_key",
                Some("type") => "desktop_type", Some("launch") => "desktop_launch",
                Some("wait") => "desktop_wait", _ => return Err("invalid step action".into()),
            };
            let mut action = target.clone();
            for (key, value) in fields {
                if key == "node" || key == "token" {
                    return Err(format!("unknown argument: {key}"));
                }
                if key != "action" { action[key] = value.clone(); }
            }
            let wait = if name == "desktop_wait" {
                if fields.keys().any(|key| key != "action" && key != "ms") {
                    return Err("invalid wait step".into());
                }
                let ms = step["ms"].as_u64().filter(|n| *n <= nova_proto::DESKTOP_STEPS_WAIT_MAX_MS)
                    .ok_or("invalid argument: ms")?;
                total_wait += ms;
                if total_wait > nova_proto::DESKTOP_STEPS_WAIT_TOTAL_MAX_MS {
                    return Err("total wait exceeds 10000 ms".into());
                }
                Some(Duration::from_millis(ms))
            } else {
                check_desktop(name, &action)?;
                None
            };
            Ok(Step { name, args: action, wait })
        })().map_err(|error| format!("step {}: {error}", index + 1))?;
        result.push(parsed);
    }
    Ok(result)
}

fn desktop_steps(dir: &Path, args: &Value, caller: &str) -> Value {
    desktop_steps_with_limit(dir, args, caller,
        Duration::from_secs(nova_proto::DESKTOP_STEPS_START_LIMIT_SECS))
}

fn desktop_steps_with_limit(dir: &Path, args: &Value, caller: &str, limit: Duration) -> Value {
    desktop_steps_with_deadlines(dir, args, caller, limit, Duration::from_secs(45),
        Duration::from_secs(8))
}

fn desktop_steps_with_deadlines(dir: &Path, args: &Value, caller: &str, limit: Duration,
    action_limit: Duration, capture_limit: Duration) -> Value {
    let steps = match parse_steps(args) {
        Ok(steps) => steps,
        Err(message) => return json!({"isError":true,"content":[{"type":"text","text":message}]}),
    };
    let start = Instant::now();
    let mut done = 0;
    let mut failure = None;
    let mut unknown = None;
    let mut notice_stop = None;
    let mut time_stop = None;
    let mut notices = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        if !notices.is_empty() && step.wait.is_none() {
            notice_stop = Some(index);
            break;
        }
        if start.elapsed() >= limit {
            time_stop = Some(index);
            break;
        }
        let result = if let Some(wait) = step.wait {
            std::thread::sleep(wait);
            Ok(Value::Null)
        } else {
            desktop_call_until(dir, step.name, &step.args, caller,
                Some(start + action_limit))
        };
        match result {
            Ok(_) => done += 1,
            Err(error) if step.name == "desktop_launch" && nova_proto::launch_unverified(
                error.strip_prefix("internal: ").unwrap_or(&error)) => {
                done += 1;
                notices.push(format!("{}; do not launch it again",
                    error.strip_prefix("internal: ").unwrap_or(&error)));
            }
            Err(error) if error == DESKTOP_RESULT_UNKNOWN => { unknown = Some(index); break; }
            Err(error) if error == "time limit reached" => { time_stop = Some(index); break; }
            Err(error) => { failure = Some((index, error)); break; }
        }
    }
    let mut text = if let Some(index) = time_stop {
        let remaining = ((index + 1)..=steps.len()).map(|n| n.to_string())
            .collect::<Vec<_>>().join(", ");
        format!("{done} of {} steps done. stopped after the time limit. Not run: {remaining}.",
            steps.len())
    } else if let Some(index) = notice_stop {
        let remaining = ((index + 1)..=steps.len()).map(|n| n.to_string())
            .collect::<Vec<_>>().join(", ");
        format!("{done} of {} steps done. {} Not run: {remaining}.",
            steps.len(), notices.join(" "))
    } else if let Some(index) = unknown {
        let action = steps[index].name.strip_prefix("desktop_").unwrap();
        let remaining = ((index + 2)..=steps.len()).map(|n| n.to_string())
            .collect::<Vec<_>>().join(", ");
        format!("{done} of {} steps done. Step {} ({action}) may have been done but its result \
            is unknown; look at the screen before repeating it. Not run: {}.",
            steps.len(), index + 1, if remaining.is_empty() { "none" } else { &remaining })
    } else if let Some((index, error)) = &failure {
        let action = steps[*index].name.strip_prefix("desktop_").unwrap();
        let remaining = ((*index + 2)..=steps.len()).map(|n| n.to_string())
            .collect::<Vec<_>>().join(", ");
        format!("{done} of {} steps done. Step {} ({action}) failed: {error}. Not run: {}.",
            steps.len(), index + 1, if remaining.is_empty() { "none" } else { &remaining })
    } else { format!("{done} steps done.") };
    if notice_stop.is_none() {
        for notice in notices { text.push_str(&format!("\n{notice}")); }
    }
    let session_closed = failure.as_ref().is_some_and(|(_, error)| {
        error == "la sesión de escritorio ya no está activa"
    });
    if !session_closed && args.get("screenshot").and_then(Value::as_bool).unwrap_or(true) {
        let capture_deadline = Instant::now() + capture_limit;
        std::thread::sleep(Duration::from_millis(
            args.get("settle_ms").and_then(Value::as_u64).unwrap_or(150)));
        let mut capture = json!({"node":args["node"],"token":args["token"]});
        if let Some(max) = args.get("max_dimension") { capture["max_dim"] = max.clone(); }
        match desktop_call_until(dir, "desktop_screenshot", &capture, caller,
            Some(capture_deadline)).and_then(|data| screenshot_content(&data)) {
            Ok((image, detail)) => {
                text.push_str(&format!("\n{detail}"));
                return json!({"isError":failure.is_some() || time_stop.is_some()
                    || notice_stop.is_some() || unknown.is_some(),
                    "content":[{"type":"text","text":text},image]});
            }
            Err(error) => text.push_str(&format!("\nscreenshot failed: {error}")),
        }
    }
    json!({"isError":failure.is_some() || time_stop.is_some() || notice_stop.is_some()
        || unknown.is_some(),
        "content":[{"type":"text","text":text}]})
}

fn check_desktop(name: &str, args: &Value) -> Result<(), String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    let (required, optional): (&[&str], &[&str]) = match name {
        "desktop_nodes" => (&[], &[]),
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
    Ok(())
}

fn desktop_call(dir: &Path, name: &str, args: &Value, caller: &str) -> Result<Value, String> {
    desktop_call_until(dir, name, args, caller, None)
}

fn desktop_call_until(dir: &Path, name: &str, args: &Value, caller: &str,
    deadline: Option<Instant>) -> Result<Value, String> {
    desktop_call_bounded(dir, name, args, caller, deadline).map_err(|error| {
        if name == "desktop_screenshot" && error == DESKTOP_RESULT_UNKNOWN {
            "timeout: desktop screenshot timed out".into()
        } else { error }
    })
}

fn desktop_call_bounded(dir: &Path, name: &str, args: &Value, caller: &str,
    deadline: Option<Instant>) -> Result<Value, String> {
    check_desktop(name, args)?;
    let args = args.as_object().unwrap();
    let node = args.get("node").unwrap_or(&Value::Null);
    let (op, payload) = match name {
        "desktop_nodes" => ("nodes", json!({})),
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
        let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if remaining.is_some_and(|d| d.is_zero()) { return Err("time limit reached".into()); }
        ipc_call(dir, caller, op, payload.clone(), remaining)
            .map_err(|error| {
                let error = bounded_ipc_error(error, deadline.is_some() && name != "desktop_screenshot");
                if name == "desktop_open" && error.starts_with("not_found: node not found: ") {
                    format!("{error}; call desktop_nodes to discover node IDs")
                } else { error }
            })?
    };
    if name == "desktop_click" {
        let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if remaining.is_some_and(|d| d.is_zero()) { return Err("time limit reached".into()); }
        let click = json!({"node":node,"token":args["token"],"request":{
            "type":"desktop.pointer.click","payload":{
                "button":args.get("button").cloned().unwrap_or(json!("left")),
                "count":args.get("count").cloned().unwrap_or(json!(1))}}});
        return ipc_call(dir, caller, "act", click, remaining)
            .map_err(|error| bounded_ipc_error(error, deadline.is_some()));
    }
    Ok(result)
}

fn bounded_ipc_error(error: String, bounded: bool) -> String {
    if bounded && matches!(error.as_str(), "timeout: desktop call timed out"
        | "timeout: desktop action timed out" | "IPC local no disponible: daemon disconnected") {
        DESKTOP_RESULT_UNKNOWN.to_owned()
    } else { error }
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
    let mut stream = UnixStream::connect(dir.join("desktop.sock")).map_err(|e| {
        if remaining.is_some() && matches!(e.kind(), io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock) { DESKTOP_RESULT_UNKNOWN.to_owned() }
        else { format!("IPC local no disponible: {e}") }
    })?;
    configure_stream(&stream, op, &args)?;
    if let Some(remaining) = remaining {
        stream.set_read_timeout(Some(remaining.min(nova_client::desktop_ipc::call_timeout(op, &args) + Duration::from_secs(5)))).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(remaining.min(Duration::from_secs(10)))).map_err(|e| e.to_string())?;
    }
    let io_error = |e: io::Error| {
        if remaining.is_some() && matches!(e.kind(), io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock) { DESKTOP_RESULT_UNKNOWN.to_owned() }
        else { format!("IPC local no disponible: {e}") }
    };
    writeln!(stream, "{}", json!({"caller":caller,"op":op,"args":args})).map_err(io_error)?;
    let mut line = Vec::new();
    io::BufReader::new(stream).take(MAX_LINE + 1).read_until(b'\n', &mut line)
        .map_err(io_error)?;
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
    let request = json!({"caller":caller,"op":op,"args":args});
    let response = runtime.block_on(nova_client::desktop_ipc::windows::exchange(
        dir, request, deadline)).map_err(|e| {
        if remaining.is_some() && e == "desktop IPC timed out" {
            DESKTOP_RESULT_UNKNOWN.to_owned()
        } else { format!("IPC local no disponible: {e}") }
    })?;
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
    fn steps_stop_after_time_limit_without_starting_next_step() {
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"node":"n","token":"s","screenshot":false,"steps":[
            {"action":"wait","ms":500},{"action":"type","text":"hi"}
        ]});
        let result = desktop_steps_with_limit(dir.path(), &args, "agent",
            Duration::from_millis(100));
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"],
            "1 of 2 steps done. stopped after the time limit. Not run: 2.");
    }

    #[test]
    fn steps_timeout_reports_unknown_and_captures() {
        use std::{io::{BufRead, Write}, os::unix::net::UnixListener};
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let server = std::thread::spawn(move || {
            let (first, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&first).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["args"]["request"]["type"], "desktop.type");
            let (mut second, _) = listener.accept().unwrap();
            line.clear();
            std::io::BufReader::new(&second).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["args"]["request"]["type"], "desktop.screenshot");
            writeln!(second, "{}", json!({"ok":true,"result":{
                "png":"iVBORw0KGgo=","width":1,"height":2}})).unwrap();
            drop(first);
        });
        let args = json!({"node":"n","token":"s","settle_ms":0,"steps":[
            {"action":"type","text":"hi"},{"action":"key","key":"a"}
        ]});
        let result = desktop_steps_with_deadlines(dir.path(), &args, "agent",
            Duration::from_secs(2), Duration::from_millis(300), Duration::from_secs(2));
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], concat!("0 of 2 steps done. ",
            "Step 1 (type) may have been done but its result is unknown; look at the screen ",
            "before repeating it. Not run: 2.\n1 × 2\nIn a script, return the image block ",
            "or pass it to image()."));
        assert_eq!(result["content"][1]["mimeType"], "image/png");
        server.join().unwrap();
    }

    #[test]
    fn steps_capture_timeout_keeps_reason() {
        use std::{io::{BufRead, Write}, os::unix::net::UnixListener};
        for silent in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let listener = UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let mut line = String::new();
                std::io::BufReader::new(&socket).read_line(&mut line).unwrap();
                if silent { std::thread::sleep(Duration::from_millis(500)); }
                else { writeln!(socket, "{}", json!({"ok":false,"error":{
                    "code":"timeout","message":"desktop call timed out"}})).unwrap(); }
            });
            let args = json!({"node":"n","token":"s","settle_ms":0,
                "steps":[{"action":"wait","ms":0}]});
            let result = desktop_steps_with_deadlines(dir.path(), &args, "agent",
                Duration::from_secs(2), Duration::from_secs(2), Duration::from_millis(150));
            let reason = if silent { "desktop screenshot timed out" }
                else { "desktop call timed out" };
            assert_eq!(result["isError"], false);
            assert_eq!(result["content"][0]["text"],
                format!("1 steps done.\nscreenshot failed: timeout: {reason}"));
            server.join().unwrap();
        }
    }

    #[test]
    fn steps_disconnect_after_dispatch_is_unknown() {
        use std::{io::BufRead, os::unix::net::UnixListener};
        let dir = tempfile::tempdir().unwrap();
        let socket = UnixListener::bind(dir.path().join("desktop.sock")).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = socket.accept().unwrap();
            std::io::BufReader::new(stream).read_line(&mut String::new()).unwrap();
        });
        let args = json!({"node":"n","token":"s","screenshot":false,
            "steps":[{"action":"type","text":"hi"}]});
        let result = desktop_steps_with_limit(dir.path(), &args, "agent", Duration::from_secs(2));
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], concat!("0 of 1 steps done. ",
            "Step 1 (type) may have been done but its result is unknown; look at the screen ",
            "before repeating it. Not run: none."));
        server.join().unwrap();
    }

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
