#[path = "../src/services/mcp_probe.rs"]
mod mcp_probe;
use mcp_probe::{probe_http, probe_stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn stdio_pagination() {
    let script = r#"import sys,json
for line in sys.stdin:
 r=json.loads(line); m=r['method']
 if m=='initialize': out={'protocolVersion':'2025-06-18','capabilities':{},'serverInfo':{'name':'fake','version':'1'}}
 elif m=='tools/list':
  out={'tools':[{'name':'second','description':'two'}]} if r.get('params',{}).get('cursor') else {'tools':[{'name':'first','description':'one'}],'nextCursor':'next'}
 else: continue
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':out}),flush=True)
"#;
    let tools = probe_stdio("python3", &["-c".into(), script.into()], &[], Duration::from_secs(2)).await.unwrap();
    assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    assert_eq!(tools[1].description, "two");
}

#[tokio::test]
async fn stdio_exit_and_timeout() {
    let err = probe_stdio("python3", &["-c".into(), "import sys; print('gone',file=sys.stderr)".into()], &[], Duration::from_secs(2)).await.unwrap_err();
    assert!(err.to_string().contains("El servidor terminó: gone"), "{err}");
    let err = probe_stdio("python3", &["-c".into(), "import time; time.sleep(10)".into()], &[], Duration::from_millis(150)).await.unwrap_err();
    assert_eq!(err.to_string(), "El servidor no respondió a tiempo");
}

#[tokio::test]
async fn http_json_sse_and_session() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for step in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            loop {
                let mut buf = [0; 4096]; let n = socket.read(&mut buf).await.unwrap(); assert!(n > 0); data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..pos]).to_lowercase();
                    let len: usize = headers.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap();
                    if data.len() < pos + 4 + len { continue; }
                    if step > 0 { assert!(headers.contains("mcp-session-id: session-1")); }
                    let body: serde_json::Value = serde_json::from_slice(&data[pos+4..pos+4+len]).unwrap();
                    let (status, ty, response) = match step {
                        0 => { assert_eq!(body["method"], "initialize"); ("200 OK", "application/json", format!(r#"{{"jsonrpc":"2.0","id":{},"result":{{}}}}"#, body["id"])) },
                        1 => { assert_eq!(body["method"], "notifications/initialized"); ("202 Accepted", "application/json", String::new()) },
                        _ => { assert_eq!(body["method"], "tools/list"); ("200 OK", "text/event-stream", format!("data: {{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"tools\":[{{\"name\":\"remote\",\"description\":\"ok\"}}]}}}}\n\n",body["id"])) }
                    };
                    let response = format!("HTTP/1.1 {status}\r\nContent-Type: {ty}\r\nMcp-Session-Id: session-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len());
                    socket.write_all(response.as_bytes()).await.unwrap(); break;
                }
            }
        }
    });
    let tools = probe_http(&format!("http://{addr}/mcp"), &[], Duration::from_secs(2)).await.unwrap();
    assert_eq!(tools[0].name, "remote"); assert_eq!(tools[0].description, "ok"); server.await.unwrap();
}
