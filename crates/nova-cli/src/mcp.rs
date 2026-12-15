use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

pub fn serve() -> Result<i32, Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let response = match serde_json::from_str::<Value>(&line) {
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
            Ok(value) => handle(value),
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

fn handle(request: Value) -> Option<Value> {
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
    let id = id?; // Notifications have no response, including unknown notifications.
    let result = match method {
        "initialize" => {
            json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"nova","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":[]}),
        "tools/call" => return Some(error(id, -32602, "Unknown tool")),
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
