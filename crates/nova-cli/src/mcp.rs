use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

const MAX_READ: u64 = 1024 * 1024;
const WRITE_CHUNK: usize = 32 * 1024;
const OUTPUT_CAP: usize = 256 * 1024;
const EXEC_TIMEOUT_DEFAULT: u64 = 60;
const EXEC_TIMEOUT_MAX: u64 = 3600;

pub fn serve(
    dir: &Path,
    allow_exec: bool,
    allow_write: bool,
) -> Result<i32, Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    let mut input = stdin.lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let response = match serde_json::from_slice::<Value>(&line) {
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
            Ok(value) => handle(value, dir, allow_exec, allow_write),
        };
        if let Some(response) = response {
            writeln!(output, "{response}").map_err(super::StdoutError)?;
            output.flush().map_err(super::StdoutError)?;
        }
    }
    Ok(0)
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn tools(allow_exec: bool, allow_write: bool) -> Value {
    let node =
        json!({"type":"string","description":"Node ID, including child IDs such as win-desktop/wsl."});
    let path = json!({"type":"string","description":"Path on the node."});
    let mut list = json!([
        {"name":"node_list","description":"List approved nodes or pending nodes.","inputSchema":{"type":"object","properties":{"pending":{"type":"boolean","description":"List pending instead of approved nodes; default false."}},"additionalProperties":false}},
        {"name":"inventory","description":"Get stored inventory and its update time, optionally refreshing it.","inputSchema":{"type":"object","properties":{"node":node,"refresh":{"type":"boolean","description":"Refresh from the node; default false."}},"required":["node"],"additionalProperties":false}},
        {"name":"fs_list","description":"List entries in a node directory.","inputSchema":{"type":"object","properties":{"node":node,"path":path},"required":["node","path"],"additionalProperties":false}},
        {"name":"fs_stat","description":"Get node file metadata.","inputSchema":{"type":"object","properties":{"node":node,"path":path},"required":["node","path"],"additionalProperties":false}},
        {"name":"fs_read","description":"Read a bounded range of a node file as UTF-8 or base64.","inputSchema":{"type":"object","properties":{"node":node,"path":path,"offset":{"type":"integer","minimum":0,"description":"Byte offset; default 0."},"length":{"type":"integer","minimum":1,"maximum":MAX_READ,"description":format!("Maximum bytes to read; default and maximum {MAX_READ} bytes.")}},"required":["node","path"],"additionalProperties":false}}
    ]);
    let list = list.as_array_mut().unwrap();
    if allow_exec {
        list.push(json!({"name":"exec","description":"Execute a command that can modify the node; dispatch is audited.","inputSchema":{"type":"object","properties":{"node":node,"argv":{"type":"array","items":{"type":"string"},"minItems":1},"cwd":{"type":"string"},"timeout_secs":{"type":"integer","minimum":1,"maximum":EXEC_TIMEOUT_MAX,"default":EXEC_TIMEOUT_DEFAULT}},"required":["node","argv"],"additionalProperties":false}}));
    }
    if allow_write {
        list.push(json!({"name":"fs_write","description":"Write a file, modifying the node; dispatch is audited.","inputSchema":{"type":"object","properties":{"node":node,"path":path,"content":{"type":"string"},"encoding":{"type":"string","enum":["utf-8","base64"],"default":"utf-8"},"overwrite":{"type":"boolean","default":false}},"required":["node","path","content"],"additionalProperties":false}}));
    }
    json!(list)
}

fn call(dir: &Path, name: &str, args: &Value) -> Result<Value, String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    let allowed: &[&str] = match name {
        "node_list" => &["pending"],
        "inventory" => &["node", "refresh"],
        "fs_list" | "fs_stat" => &["node", "path"],
        "fs_read" => &["node", "path", "offset", "length"],
        _ => return Err("unknown tool".into()),
    };
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown argument: {key}"));
        }
    }
    for key in ["node", "path"] {
        if allowed.contains(&key) && !args.get(key).is_some_and(Value::is_string) {
            return Err(format!("argument {key} must be a string"));
        }
    }
    for key in ["pending", "refresh"] {
        if args.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(format!("argument {key} must be a boolean"));
        }
    }
    for key in ["offset", "length"] {
        if args.get(key).is_some_and(|v| v.as_u64().is_none()) {
            return Err(format!("argument {key} must be a non-negative integer"));
        }
    }
    let length = args
        .get("length")
        .and_then(Value::as_u64)
        .unwrap_or(MAX_READ);
    if length == 0 || length > MAX_READ {
        return Err(format!(
            "argument length must be between 1 and {MAX_READ} bytes"
        ));
    }
    let mut request = json!({"id":1,"actor":"mcp","op":match name {"node_list"=>"node.list", "inventory"=>"inventory", _=>"fs"}});
    for (key, value) in args {
        request[key] = value.clone();
    }
    match name {
        "fs_list" => request["action"] = json!("list"),
        "fs_stat" => request["action"] = json!("stat"),
        "fs_read" => {
            request["action"] = json!("read");
            request["offset"] = json!(args.get("offset").and_then(Value::as_u64).unwrap_or(0));
            request["length"] = json!(length);
        }
        _ => (),
    }
    let mut operator = super::Operator::connect(dir, &request).map_err(|e| e.to_string())?;
    let response = read_operator(&mut operator)?;
    let field = match name {
        "node_list" if args.get("pending") == Some(&json!(true)) => "pending",
        "node_list" => "nodes",
        "inventory" => "inventory",
        "fs_list" => "entries",
        "fs_stat" => "stat",
        _ => "data_base64",
    };
    let value = response
        .get(field)
        .ok_or_else(|| format!("missing {field}"))?;
    if name == "fs_read" {
        let data = value.as_str().ok_or("invalid read data")?;
        let bytes = STANDARD.decode(data).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > length {
            return Err("read response exceeds requested length".into());
        }
        let (content, encoding) = match std::str::from_utf8(&bytes) {
            Ok(text) => (text.to_owned(), "utf-8"),
            Err(_) => (data.to_owned(), "base64"),
        };
        Ok(
            json!({"content":content,"encoding":encoding,"eof":(bytes.len() as u64) < length,"bytes":bytes.len()}),
        )
    } else if name == "inventory" {
        Ok(
            json!({"inventory":value,"updated_at":response.get("updated_at").unwrap_or(&Value::Null)}),
        )
    } else {
        Ok(json!({field:value}))
    }
}

fn read_operator(operator: &mut super::Operator) -> Result<Value, String> {
    let mut line = String::new();
    if operator
        .reader
        .read_line(&mut line)
        .map_err(|e| e.to_string())?
        == 0
    {
        return Err("core closed the connection".into());
    }
    let response: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    if response["id"] != 1 {
        return Err("operator response id mismatch".into());
    }
    if response.get("error").is_some_and(Value::is_object) {
        return Err(format!(
            "{}: {}",
            response["error"]["code"].as_str().unwrap_or("internal"),
            response["error"]["message"]
                .as_str()
                .unwrap_or("operator request failed")
        ));
    }
    Ok(response)
}

fn mutate(dir: &Path, name: &str, args: &Value) -> Result<Value, String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    let allowed: &[&str] = if name == "exec" {
        &["node", "argv", "cwd", "timeout_secs"]
    } else {
        &["node", "path", "content", "encoding", "overwrite"]
    };
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown argument: {key}"));
        }
    }
    let string = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("argument {key} must be a string"))
    };
    let node = string("node")?;
    if name == "exec" {
        let argv = args
            .get("argv")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
            .ok_or("argument argv must be a non-empty array of strings")?;
        if args.get("cwd").is_some_and(|v| !v.is_string()) {
            return Err("argument cwd must be a string".into());
        }
        let timeout = match args.get("timeout_secs") {
            None => EXEC_TIMEOUT_DEFAULT,
            Some(v) => v
                .as_u64()
                .filter(|v| (1..=EXEC_TIMEOUT_MAX).contains(v))
                .ok_or_else(|| {
                    format!("argument timeout_secs must be between 1 and {EXEC_TIMEOUT_MAX}")
                })?,
        };
        let mut operator = super::Operator::connect(dir, &json!({"id":1,"op":"exec","actor":"mcp","node":node,"argv":argv,"cwd":args.get("cwd"),"timeout_secs":timeout})).map_err(|e| e.to_string())?;
        let (mut stdout, mut stderr, mut truncated) = (String::new(), String::new(), false);
        let mut first = true;
        loop {
            let event = read_operator(&mut operator)?;
            if first {
                operator
                    .reader
                    .get_ref()
                    .set_read_timeout(None)
                    .map_err(|e| e.to_string())?;
                first = false;
            }
            match event["event"].as_str() {
                Some("accepted" | "queued") => (),
                Some("stdout" | "stderr") => {
                    let data = event["data"].as_str().ok_or("missing stream data")?;
                    let target = if event["event"] == "stdout" {
                        &mut stdout
                    } else {
                        &mut stderr
                    };
                    let remaining = OUTPUT_CAP.saturating_sub(target.len());
                    let mut end = remaining.min(data.len());
                    while !data.is_char_boundary(end) {
                        end -= 1;
                    }
                    target.push_str(&data[..end]);
                    truncated |= end < data.len();
                }
                Some("exit") => {
                    return Ok(
                        json!({"exit_code":event["code"],"timed_out":event["timed_out"],"cancelled":event["cancelled"],"stdout":stdout,"stderr":stderr,"truncated":truncated}),
                    )
                }
                _ => return Err("invalid operator event".into()),
            }
        }
    }
    let path = string("path")?;
    let content = string("content")?;
    let bytes = match args.get("encoding") {
        None => content.as_bytes().to_vec(),
        Some(v) if v == "utf-8" => content.as_bytes().to_vec(),
        Some(v) if v == "base64" => STANDARD.decode(content).map_err(|e| e.to_string())?,
        _ => return Err("argument encoding must be utf-8 or base64".into()),
    };
    let overwrite = match args.get("overwrite") {
        None => false,
        Some(v) => v.as_bool().ok_or("argument overwrite must be a boolean")?,
    };
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|e| format!("internal: transfer id generation failed: {e}"))?;
    let transfer: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let count = bytes.len().max(1).div_ceil(WRITE_CHUNK);
    for seq in 0..count {
        let start = seq * WRITE_CHUNK;
        let end = (start + WRITE_CHUNK).min(bytes.len());
        let mut operator = super::Operator::connect(dir, &json!({"id":1,"op":"fs","action":"write","actor":"mcp","node":node,"path":path,"transfer":transfer,"seq":seq,"data_base64":STANDARD.encode(&bytes[start..end]),"last":seq+1 == count,"write_mode":if overwrite {"overwrite"} else {"create"}})).map_err(|e| e.to_string())?;
        read_operator(&mut operator)?;
    }
    Ok(json!({"size":bytes.len()}))
}

fn handle(request: Value, dir: &Path, allow_exec: bool, allow_write: bool) -> Option<Value> {
    let id = request.get("id").cloned();
    if !request.is_object()
        || request["jsonrpc"] != "2.0"
        || !request["method"].is_string()
        || id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_number()))
    {
        return Some(error(Value::Null, -32600, "Invalid Request"));
    }
    let method = request["method"].as_str().unwrap();
    let id = id?;
    let result = match method {
        "initialize" => {
            json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"nova","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools(allow_exec, allow_write)}),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or("");
            if !matches!(
                name,
                "node_list" | "inventory" | "fs_list" | "fs_stat" | "fs_read" | "exec" | "fs_write"
            ) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            let empty = json!({});
            let args = request["params"].get("arguments").unwrap_or(&empty);
            let result = if (name == "exec" && !allow_exec) || (name == "fs_write" && !allow_write)
            {
                Err(format!(
                    "tool {name} is disabled; start nova mcp with {}",
                    if name == "exec" {
                        "--allow-exec"
                    } else {
                        "--allow-write"
                    }
                ))
            } else if name == "exec" || name == "fs_write" {
                mutate(dir, name, args)
            } else {
                call(dir, name, args)
            };
            match result {
                Ok(data) => {
                    json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
                }
                Err(message) => json!({"content":[{"type":"text","text":message}],"isError":true}),
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
