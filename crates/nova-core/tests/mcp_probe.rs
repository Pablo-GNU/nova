#[path = "../src/services/mcp_probe.rs"]
mod mcp_probe;
use mcp_probe::{probe_http, probe_stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn python_available() -> bool {
    let available = std::process::Command::new("python3").arg("--version").output().is_ok();
    if !available { eprintln!("skipping: python3 is unavailable"); }
    available
}

#[tokio::test]
async fn stdio_ignores_requests_and_other_ids() {
    if !python_available() { return; }
    let script = r#"import json,sys
r=json.loads(input())
print(json.dumps({'jsonrpc':'2.0','id':99,'result':{}}),flush=True)
print(json.dumps({'jsonrpc':'2.0','id':42,'method':'ping'}),flush=True)
assert json.loads(input()) == {'jsonrpc':'2.0','id':42,'result':{}}
print(json.dumps({'jsonrpc':'2.0','id':1,'result':{}}),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if r.get('method')=='tools/list': print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':{'tools':[]}}),flush=True)
"#;
    assert!(probe_stdio("python3", &["-c".into(),script.into()], &[], Duration::from_secs(2)).await.unwrap().is_empty());
}

#[tokio::test]
async fn stdio_line_limit() {
    if !python_available() { return; }
    let script = "import sys; sys.stdin.readline(); print('x'*(4*1024*1024+1),flush=True)";
    let error = probe_stdio("python3", &["-c".into(),script.into()], &[], Duration::from_secs(3)).await.unwrap_err();
    assert_eq!(error.to_string(), "Respuesta inválida del servidor: mensaje demasiado grande");
}

#[tokio::test]
async fn reserved_headers_are_rejected() {
    for name in ["Host", "Content-Length", "Content-Type", "Accept", "Connection", "Transfer-Encoding", "Mcp-Session-Id"] {
        let error = probe_http("http://127.0.0.1:1/", &[(name.to_ascii_lowercase(),"value".into())], Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.to_string(), "Cabecera no permitida");
    }
}

#[tokio::test]
async fn overlapping_and_short_secrets() {
    if !python_available() { return; }
    let error = probe_stdio("python3", &["-c".into(),"import sys; print('abcdef abc xyz',file=sys.stderr)".into()], &[("A".into(),"abcd".into()),("B".into(),"abcdef".into()),("C".into(),"xyz".into())], Duration::from_secs(2)).await.unwrap_err();
    assert_eq!(error.to_string(), "El servidor terminó: [redactado] abc xyz");
}

#[tokio::test]
async fn stdio_pagination() {
    if !python_available() { return; }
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
    if !python_available() { return; }
    let err = probe_stdio("python3", &["-c".into(), "import sys; print('gone',file=sys.stderr)".into()], &[], Duration::from_secs(2)).await.unwrap_err();
    assert_eq!(err.to_string(), "El servidor terminó: gone");
    let err = probe_stdio("python3", &["-c".into(), "import time; time.sleep(10)".into()], &[], Duration::from_millis(150)).await.unwrap_err();
    assert_eq!(err.to_string(), "El servidor no respondió a tiempo");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn timeout_kills_child() {
    if !python_available() { return; }
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("pid");
    let script = "import os,sys,time; open(sys.argv[1], 'w').write(str(os.getpid())); time.sleep(10)";
    let err = probe_stdio("python3", &["-c".into(), script.into(), pid_path.to_string_lossy().into_owned()], &[], Duration::from_millis(300)).await.unwrap_err();
    assert_eq!(err.to_string(), "El servidor no respondió a tiempo");
    let pid = std::fs::read_to_string(pid_path).unwrap();
    let proc_path = format!("/proc/{}", pid.trim());
    tokio::time::timeout(Duration::from_secs(2), async { while std::path::Path::new(&proc_path).exists() { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.expect("child still exists");
}

#[tokio::test]
async fn tool_cap_and_secret_errors() {
    if !python_available() { return; }
    for (count, success) in [(500, true), (501, false)] {
        let script = format!(r#"import sys,json
for line in sys.stdin:
 r=json.loads(line)
 if r['method']=='initialize': result={{}}
 elif r['method']=='tools/list': result={{'tools':[{{'name':str(i)}} for i in range({count})]}}
 else: continue
 print(json.dumps({{'jsonrpc':'2.0','id':r['id'],'result':result}}),flush=True)
"#);
        let response = probe_stdio("python3", &["-c".into(), script], &[], Duration::from_secs(2)).await;
        if success { assert_eq!(response.unwrap().len(), 500); } else { assert_eq!(response.unwrap_err().to_string(), "Respuesta inválida del servidor: demasiadas herramientas"); }
    }
    let secret = "env-secret-987";
    let err = probe_stdio("python3", &["-c".into(), "import os,sys; print('failure '+os.environ['PROBE_SECRET'],file=sys.stderr)".into()], &[("PROBE_SECRET".into(),secret.into())], Duration::from_secs(2)).await.unwrap_err().to_string();
    assert_eq!(err, "El servidor terminó: failure [redactado]");
    assert!(!err.contains(secret));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap(); let mut b=[0;4096]; let n=socket.read(&mut b).await.unwrap();
        let request=String::from_utf8_lossy(&b[..n]); assert!(request.contains("header-secret-654"));
        let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"failure header-secret-654"}}"#;
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    });
    let err = probe_http(&format!("http://{addr}/"), &[("Authorization".into(), "header-secret-654".into())], Duration::from_secs(2)).await.unwrap_err().to_string();
    assert_eq!(err,"Error del servidor: -1 failure [redactado]"); assert!(!err.contains("header-secret-654")); server.await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stdio_kills_grandchild() {
    if !python_available() { return; }
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("pid");
    let script = r#"import json,sys
for line in sys.stdin:
 r=json.loads(line); method=r.get('method')
 if method=='initialize': result={}
 elif method=='tools/list': result={'tools':[]}
 else: continue
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':result}),flush=True)
"#;
    let shell = format!("sleep 30 & echo $! > \"$1\"; exec python3 -c \"$2\"");
    probe_stdio("sh", &["-c".into(),shell,"sh".into(),pid_path.to_string_lossy().into_owned(),script.into()], &[], Duration::from_secs(3)).await.unwrap();
    let pid = std::fs::read_to_string(pid_path).unwrap();
    let stat = format!("/proc/{}/stat",pid.trim());
    tokio::time::timeout(Duration::from_secs(2), async { loop { match std::fs::read_to_string(&stat) { Err(_) => break, Ok(s) if s.split_whitespace().nth(2) == Some("Z") => break, _ => tokio::time::sleep(Duration::from_millis(10)).await } } }).await.expect("grandchild still running");
}

#[tokio::test]
async fn http_limits() {
    for response in [format!("HTTP/1.1 200 {}\r\n\r\n", "x".repeat(8192)), format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "x".repeat(8192)), format!("HTTP/1.1 200 OK\r\n{}\r\n", "X: a\r\n".repeat(101)), "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n".into()] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { let (mut socket, _) = listener.accept().await.unwrap(); let mut b=[0;4096]; let _ = socket.read(&mut b).await; socket.write_all(response.as_bytes()).await.unwrap(); });
        let error = probe_http(&format!("http://{addr}/"), &[], Duration::from_secs(2)).await.unwrap_err();
        assert!(error.to_string().contains("demasiad"), "{error}"); server.await.unwrap();
    }
}

#[tokio::test]
async fn sse_open_stream_matching_id_with_http_framing() {
    for framing in ["chunked", "length"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap(); let addr=listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap(); let mut data=Vec::new();
                loop { let mut buf=[0;4096]; let n=socket.read(&mut buf).await.unwrap(); assert!(n>0); data.extend_from_slice(&buf[..n]);
                    if let Some(pos)=data.windows(4).position(|w| w==b"\r\n\r\n") {
                        let head=String::from_utf8_lossy(&data[..pos]).to_lowercase();
                        let len:usize=head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v|v.trim().parse().unwrap())).unwrap();
                        if data.len()<pos+4+len {continue;}
                        let request:serde_json::Value=serde_json::from_slice(&data[pos+4..pos+4+len]).unwrap();
                        if step==1 { socket.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").await.unwrap(); break; }
                        let result=if step==0 {serde_json::json!({})} else {serde_json::json!({"tools":[{"name":"ok"}]})};
                        let event=format!("data: {{\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{{}}}}\n\ndata: {}\n\n",serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
                        if framing=="chunked" {
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
                            for part in event.as_bytes().chunks(7) { socket.write_all(format!("{:x}\r\n",part.len()).as_bytes()).await.unwrap(); socket.write_all(part).await.unwrap(); socket.write_all(b"\r\n").await.unwrap(); }
                        } else { socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{event}",event.len()+100).as_bytes()).await.unwrap(); }
                        // The client must close this response instead of waiting for EOF or the remaining body.
                        let mut byte=[0;1]; let closed=tokio::time::timeout(Duration::from_millis(700),socket.read(&mut byte)).await.expect("client waited for stream end").unwrap(); assert_eq!(closed,0); break;
                    }
                }
            }
        });
        let tools=tokio::time::timeout(Duration::from_secs(1),probe_http(&format!("http://{addr}/"),&[],Duration::from_secs(4))).await.expect("probe waited for SSE end").unwrap();
        assert_eq!(tools[0].name,"ok"); server.await.unwrap();
    }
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
