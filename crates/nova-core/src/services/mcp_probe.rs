//! Minimal MCP tool-list probe. The caller owns sandbox construction.
use std::{collections::HashSet, fmt, process::Stdio, sync::Arc, time::Duration};
use serde_json::{json, Value};
use tokio::{io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader}, net::TcpStream, process::Command};
use tokio_rustls::{rustls::{self, pki_types::ServerName}, TlsConnector};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTool { pub name: String, pub description: String }
#[derive(Debug)]
pub struct ProbeError(String);
impl fmt::Display for ProbeError { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) } }
impl std::error::Error for ProbeError {}
fn invalid(s: &str) -> ProbeError { ProbeError(format!("Respuesta inválida del servidor: {s}")) }
fn redact(mut error: ProbeError, secrets: &[(String,String)]) -> ProbeError {
    for (_, value) in secrets { if !value.is_empty() { error.0 = error.0.replace(value, "[redactado]"); } } error
}
fn result(v: Value, id: u64) -> Result<Value, ProbeError> {
    if v.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || v.get("id").and_then(Value::as_u64) != Some(id) { return Err(invalid("JSON-RPC")); }
    if let Some(e) = v.get("error") {
        return Err(ProbeError(format!("Error del servidor: {} {}", e.get("code").and_then(Value::as_i64).ok_or_else(|| invalid("código"))?, e.get("message").and_then(Value::as_str).ok_or_else(|| invalid("mensaje"))?)));
    }
    v.get("result").cloned().ok_or_else(|| invalid("falta result"))
}
fn page(v: Value, tools: &mut Vec<ProbeTool>) -> Result<Option<String>, ProbeError> {
    for t in v.get("tools").and_then(Value::as_array).ok_or_else(|| invalid("falta tools"))? {
        let name = t.get("name").and_then(Value::as_str).ok_or_else(|| invalid("nombre"))?;
        let description = match t.get("description") { None => "", Some(v) => v.as_str().ok_or_else(|| invalid("descripción"))? };
        if tools.len() >= 500 { return Err(invalid("demasiadas herramientas")); }
        tools.push(ProbeTool { name: name.into(), description: description.into() });
    }
    match v.get("nextCursor") { None | Some(Value::Null) => Ok(None), Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())), _ => Err(invalid("cursor")) }
}
fn init() -> Value { json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"nova-core","version":env!("CARGO_PKG_VERSION")}}}) }
fn notification() -> Value { json!({"jsonrpc":"2.0","method":"notifications/initialized"}) }
fn list(id: u64, cursor: &Option<String>) -> Value { let mut v = json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{}}); if let Some(c) = cursor { v["params"]["cursor"] = json!(c); } v }

pub async fn probe_stdio(program: &str, args: &[String], env: &[(String,String)], timeout: Duration) -> Result<Vec<ProbeTool>, ProbeError> {
    let run = async {
        let mut child = Command::new(program).args(args).envs(env.iter().map(|(k,v)| (k,v))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| ProbeError(format!("No se pudo iniciar el servidor: {e}")))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        let tail = Arc::new(std::sync::Mutex::new(Vec::<u8>::new())); let tail_task = tail.clone();
        let reader = tokio::spawn(async move { let mut buf = [0;1024]; while let Ok(n) = stderr.read(&mut buf).await { if n == 0 { break; } let mut t = tail_task.lock().unwrap(); t.extend_from_slice(&buf[..n]); let excess = t.len().saturating_sub(4096); t.drain(..excess); } });
        async fn send(w: &mut tokio::process::ChildStdin, v: Value) -> std::io::Result<()> { w.write_all(format!("{v}\n").as_bytes()).await }
        async fn receive(r: &mut BufReader<tokio::process::ChildStdout>, id: u64) -> Result<Value, ProbeError> {
            loop { let mut line = String::new(); if r.read_line(&mut line).await.map_err(|_| invalid("lectura"))? == 0 { return Err(ProbeError("EOF".into())); }
                let v: Value = serde_json::from_str(&line).map_err(|_| invalid("JSON"))?;
                if v.get("id").is_none() { continue; } return result(v,id);
            }
        }
        let outcome = async {
            send(&mut stdin, init()).await.map_err(|_| ProbeError("EOF".into()))?;
            receive(&mut stdout, 1).await?;
            send(&mut stdin, notification()).await.map_err(|_| ProbeError("EOF".into()))?;
            let mut tools = Vec::new(); let mut cursor = None; let mut seen = HashSet::new(); let mut id = 2;
            loop { send(&mut stdin, list(id, &cursor)).await.map_err(|_| ProbeError("EOF".into()))?; let p = receive(&mut stdout,id).await?; cursor = page(p,&mut tools)?; match &cursor { None => break, Some(c) if !seen.insert(c.clone()) => return Err(invalid("cursor repetido")), _ => {} } id += 1; }
            Ok(tools)
        }.await;
        if matches!(&outcome, Err(e) if e.0 == "EOF") { let _ = child.wait().await; let _ = reader.await; return Err(ProbeError(format!("El servidor terminó: {}", String::from_utf8_lossy(&tail.lock().unwrap()).trim()))); }
        let _ = child.kill().await; reader.abort(); outcome
    };
    tokio::time::timeout(timeout, run).await.unwrap_or_else(|_| Err(ProbeError("El servidor no respondió a tiempo".into()))).map_err(|e| redact(e,env))
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {} impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
struct Endpoint { host: String, authority: String, port: u16, path: String, tls: bool }
fn endpoint(url: &str) -> Result<Endpoint,ProbeError> {
    let (tls, rest) = if let Some(s) = url.strip_prefix("https://") { (true,s) } else if let Some(s) = url.strip_prefix("http://") { (false,s) } else { return Err(invalid("URL")); };
    let n = rest.find(['/', '?', '#']).unwrap_or(rest.len()); let authority = &rest[..n];
    if authority.is_empty() || authority.contains('@') || authority.contains(['\r','\n']) || rest[n..].contains('#') { return Err(invalid("URL")); }
    let (host, port) = if let Some(s) = authority.strip_prefix('[') { let end = s.find(']').ok_or_else(|| invalid("URL"))?; let suffix = &s[end+1..]; (s[..end].to_string(), if suffix.is_empty() { if tls {443} else {80} } else { suffix.strip_prefix(':').and_then(|v| v.parse().ok()).ok_or_else(|| invalid("URL"))? }) } else if let Some((h,p)) = authority.rsplit_once(':') { (h.to_string(),p.parse().map_err(|_| invalid("URL"))?) } else { (authority.to_string(), if tls {443} else {80}) };
    if host.is_empty() { return Err(invalid("URL")); }
    let path = if rest[n..].is_empty() { "/".into() } else if rest[n..].starts_with('?') { format!("/{}", &rest[n..]) } else { rest[n..].to_string() };
    if path.contains(['\r','\n',' ']) { return Err(invalid("URL")); }
    Ok(Endpoint { host, authority: authority.into(), port, path, tls })
}
// SSE events may span HTTP chunks and contain multiple data fields.
#[derive(Default)]
struct SseDecoder { line: Vec<u8>, event: String, size: usize }
impl SseDecoder {
    fn feed(&mut self, data: &[u8], id: u64) -> Result<Option<Value>, ProbeError> {
        self.size = self.size.checked_add(data.len()).ok_or_else(|| invalid("respuesta demasiado grande"))?;
        if self.size > 4 * 1024 * 1024 { return Err(invalid("respuesta demasiado grande")); }
        for &byte in data {
            if byte != b'\n' { self.line.push(byte); continue; }
            if self.line.last() == Some(&b'\r') { self.line.pop(); }
            let line = std::str::from_utf8(&self.line).map_err(|_| invalid("SSE"))?;
            if line.is_empty() {
                if !self.event.is_empty() {
                    if let Ok(value) = serde_json::from_str::<Value>(&self.event) {
                        if value.get("id").and_then(Value::as_u64) == Some(id) { return Ok(Some(value)); }
                    }
                    self.event.clear();
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                if !self.event.is_empty() { self.event.push('\n'); }
                self.event.push_str(value.strip_prefix(' ').unwrap_or(value));
            }
            self.line.clear();
        }
        Ok(None)
    }
}
async fn read_sse(r: &mut BufReader<Box<dyn Io>>, chunked: bool, length: Option<usize>, id: u64) -> Result<Value, ProbeError> {
    let mut decoder = SseDecoder::default(); let mut remaining = length.unwrap_or(usize::MAX); let mut line = String::new(); let mut buf = [0; 4096];
    loop {
        let mut part = if chunked {
            line.clear();
            if r.read_line(&mut line).await.map_err(|_| invalid("chunk HTTP"))? == 0 { return Err(invalid("chunk HTTP")); }
            let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""),16).map_err(|_| invalid("chunk HTTP"))?;
            if n == 0 { return Err(invalid("SSE")); }
            n
        } else { remaining };
        if part == 0 { return Err(invalid("SSE")); }
        while part > 0 {
            let cap = part.min(buf.len());
            let n = r.read(&mut buf[..cap]).await.map_err(|_| invalid("HTTP"))?;
            if n == 0 { return Err(invalid("SSE")); }
            if let Some(v) = decoder.feed(&buf[..n], id)? { return Ok(v); }
            part -= n;
            if !chunked { remaining -= n; }
            if !chunked && length.is_none() { break; }
        }
        if chunked { let mut end = [0;2]; r.read_exact(&mut end).await.map_err(|_| invalid("chunk HTTP"))?; if end != *b"\r\n" { return Err(invalid("chunk HTTP")); } }
        else if remaining == 0 { return Err(invalid("SSE")); }
    }
}
async fn http_request(ep: &Endpoint, headers: &[(String,String)], session: &mut Option<String>, body: Value, expect: bool) -> Result<Option<Value>,ProbeError> {
    let expected_id = body.get("id").and_then(Value::as_u64);
    let tcp = TcpStream::connect((ep.host.as_str(),ep.port)).await.map_err(|_| ProbeError("No se pudo iniciar el servidor: conexión".into()))?;
    let mut stream: Box<dyn Io> = if ep.tls {
        let provider = rustls::crypto::ring::default_provider();
        let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions().map_err(|_| invalid("TLS"))?.with_root_certificates(roots).with_no_client_auth();
        let name = ServerName::try_from(ep.host.clone()).map_err(|_| invalid("TLS"))?;
        Box::new(TlsConnector::from(Arc::new(config)).connect(name,tcp).await.map_err(|_| ProbeError("No se pudo iniciar el servidor: TLS".into()))?)
    } else { Box::new(tcp) };
    let body = body.to_string(); let mut request = format!("POST {} HTTP/1.1\r\nHost: {}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", ep.path,ep.authority,body.len());
    for (k,v) in headers { if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) || v.contains(['\r','\n']) { return Err(invalid("cabecera")); } request.push_str(&format!("{k}: {v}\r\n")); }
    if let Some(s) = session.as_ref() { request.push_str(&format!("Mcp-Session-Id: {s}\r\n")); }
    request.push_str("\r\n"); request.push_str(&body); stream.write_all(request.as_bytes()).await.map_err(|_| invalid("escritura HTTP"))?;
    let mut r = BufReader::new(stream); let mut line = String::new(); r.read_line(&mut line).await.map_err(|_| invalid("HTTP"))?;
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| invalid("HTTP"))?;
    let mut content_type = String::new(); let mut length = None; let mut chunked = false;
    loop { line.clear(); if r.read_line(&mut line).await.map_err(|_| invalid("HTTP"))? == 0 { return Err(invalid("HTTP")); } if line == "\r\n" { break; } let (k,v) = line.trim_end().split_once(':').ok_or_else(|| invalid("cabecera HTTP"))?; let v = v.trim(); if k.eq_ignore_ascii_case("content-type") { content_type = v.to_ascii_lowercase(); } if k.eq_ignore_ascii_case("content-length") { length = Some(v.parse::<usize>().map_err(|_| invalid("longitud HTTP"))?); } if k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked") { chunked = true; } if k.eq_ignore_ascii_case("mcp-session-id") { if v.contains(['\r','\n']) { return Err(invalid("sesión HTTP")); } *session = Some(v.to_owned()); } }
    if !(200..300).contains(&status) { return Err(ProbeError(format!("HTTP {status}"))); } if !expect { return Ok(None); }
    if content_type.starts_with("text/event-stream") {
        return Ok(Some(read_sse(&mut r, chunked, length, expected_id.ok_or_else(|| invalid("JSON-RPC"))?).await?));
    }
    let mut data = Vec::new();
    if chunked { loop { line.clear(); r.read_line(&mut line).await.map_err(|_| invalid("chunk HTTP"))?; let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""),16).map_err(|_| invalid("chunk HTTP"))?; if n == 0 { break; } if data.len()+n > 4*1024*1024 { return Err(invalid("respuesta demasiado grande")); } let start = data.len(); data.resize(start+n,0); r.read_exact(&mut data[start..]).await.map_err(|_| invalid("chunk HTTP"))?; let mut end=[0;2]; r.read_exact(&mut end).await.map_err(|_| invalid("chunk HTTP"))?; if end != *b"\r\n" { return Err(invalid("chunk HTTP")); } } }
    else if let Some(n) = length { if n > 4*1024*1024 { return Err(invalid("respuesta demasiado grande")); } data.resize(n,0); r.read_exact(&mut data).await.map_err(|_| invalid("HTTP"))?; }
    else { r.take(4*1024*1024+1).read_to_end(&mut data).await.map_err(|_| invalid("HTTP"))?; if data.len()>4*1024*1024 { return Err(invalid("respuesta demasiado grande")); } }
    Ok(Some(serde_json::from_slice(&data).map_err(|_| invalid("JSON"))?))
}
pub async fn probe_http(url: &str, headers: &[(String,String)], timeout: Duration) -> Result<Vec<ProbeTool>, ProbeError> {
    let run = async { let ep = endpoint(url)?; let mut session = None;
        result(http_request(&ep,headers,&mut session,init(),true).await?.ok_or_else(|| invalid("HTTP"))?,1)?;
        http_request(&ep,headers,&mut session,notification(),false).await?;
        let mut tools = Vec::new(); let mut cursor = None; let mut seen = HashSet::new(); let mut id = 2;
        loop { let v = http_request(&ep,headers,&mut session,list(id,&cursor),true).await?.ok_or_else(|| invalid("HTTP"))?; cursor = page(result(v,id)?,&mut tools)?; match &cursor { None => break, Some(c) if !seen.insert(c.clone()) => return Err(invalid("cursor repetido")), _ => {} } id += 1; } Ok(tools)
    };
    tokio::time::timeout(timeout,run).await.unwrap_or_else(|_| Err(ProbeError("El servidor no respondió a tiempo".into()))).map_err(|e| redact(e,headers))
}
