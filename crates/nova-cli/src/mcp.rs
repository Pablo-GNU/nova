use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

const MAX_READ: u64 = 1024 * 1024;

pub fn serve(dir: &Path) -> Result<i32, Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let response = match serde_json::from_str::<Value>(&line) {
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
            Ok(value) => handle(value, dir),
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

fn tools() -> Value {
    let node =
        json!({"type":"string","description":"Node ID, including child IDs such as win-desktop/wsl."});
    let path = json!({"type":"string","description":"Path on the node."});
    json!([
        {"name":"node_list","description":"List approved nodes or pending nodes.","inputSchema":{"type":"object","properties":{"pending":{"type":"boolean","description":"List pending instead of approved nodes; default false."}},"additionalProperties":false}},
        {"name":"inventory","description":"Get stored inventory and its update time, optionally refreshing it.","inputSchema":{"type":"object","properties":{"node":node,"refresh":{"type":"boolean","description":"Refresh from the node; default false."}},"required":["node"],"additionalProperties":false}},
        {"name":"fs_list","description":"List entries in a node directory.","inputSchema":{"type":"object","properties":{"node":node,"path":path},"required":["node","path"],"additionalProperties":false}},
        {"name":"fs_stat","description":"Get node file metadata.","inputSchema":{"type":"object","properties":{"node":node,"path":path},"required":["node","path"],"additionalProperties":false}},
        {"name":"fs_read","description":"Read a bounded range of a node file as UTF-8 or base64.","inputSchema":{"type":"object","properties":{"node":node,"path":path,"offset":{"type":"integer","minimum":0,"description":"Byte offset; default 0."},"length":{"type":"integer","minimum":1,"maximum":MAX_READ,"description":"Maximum bytes to read; default and maximum 1048576 (1 MiB)."}},"required":["node","path"],"additionalProperties":false}}
    ])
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
        return Err("argument length must be between 1 and 1048576 bytes".into());
    }
    let mut request = json!({"id":1,"op":match name {"node_list"=>"node.list", "inventory"=>"inventory", _=>"fs"}});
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
    // MCP must preserve operator error text verbatim, unlike the terminal-oriented CLI reader.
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
    if response["ok"] == false || (response["ok"].is_null() && response["event"].is_null()) {
        return Err(format!(
            "{}: {}",
            response["error"]["code"].as_str().unwrap_or("internal"),
            response["error"]["message"]
                .as_str()
                .unwrap_or("operator request failed")
        ));
    }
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
            json!({"content":content,"encoding":encoding,"eof":(bytes.len() as u64) < length,"size":bytes.len()}),
        )
    } else if name == "inventory" {
        Ok(
            json!({"inventory":value,"updated_at":response.get("updated_at").unwrap_or(&Value::Null)}),
        )
    } else {
        Ok(json!({field:value}))
    }
}

fn handle(request: Value, dir: &Path) -> Option<Value> {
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
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or("");
            if !matches!(
                name,
                "node_list" | "inventory" | "fs_list" | "fs_stat" | "fs_read"
            ) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            let args = request["params"].get("arguments").unwrap_or(&Value::Null);
            match call(dir, name, args) {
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
