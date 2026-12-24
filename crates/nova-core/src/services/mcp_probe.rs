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
fn redact(mut error: ProbeError, secrets: &[(String,String)], extra:&[String]) -> ProbeError {
    let mut values: Vec<&str> = secrets.iter().map(|(_, v)| v.as_str()).chain(extra.iter().map(String::as_str)).filter(|v| v.len() >= 4).collect();
    values.sort_unstable_by_key(|v| std::cmp::Reverse(v.len()));
    for value in values { error.0 = error.0.replace(value, "[redactado]"); } error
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

async fn bounded_line<R: AsyncBufReadExt + Unpin>(r: &mut R, limit: usize, error: &str) -> Result<Vec<u8>, ProbeError> {
    let mut line = Vec::new();
    loop {
        let buf = r.fill_buf().await.map_err(|_| invalid("lectura"))?;
        if buf.is_empty() { return Ok(line); }
        let n = buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1);
        if line.len().checked_add(n).filter(|&n| n <= limit).is_none() { return Err(invalid(error)); }
        let done = buf[n-1] == b'\n';
        line.extend_from_slice(&buf[..n]); r.consume(n);
        if done { return Ok(line); }
    }
}

#[cfg(unix)]
pub(crate) struct ProcessGroup(rustix::process::Pid);
#[cfg(unix)]
impl ProcessGroup {
    pub(crate) fn new(id: u32) -> Self { Self(rustix::process::Pid::from_raw(id as i32).unwrap()) }
}
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) { let _ = rustix::process::kill_process_group(self.0, rustix::process::Signal::KILL); }
}

pub async fn probe_stdio(program: &str, args: &[String], env: &[(String,String)], timeout: Duration) -> Result<Vec<ProbeTool>, ProbeError> {
    let run = async {
        let mut command = Command::new(program);
        command.args(args).envs(env.iter().map(|(k,v)| (k,v))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|e| ProbeError(format!("No se pudo iniciar el servidor: {e}")))?;
        #[cfg(unix)]
        let group = ProcessGroup::new(child.id().unwrap());
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut stderr = child.stderr.take().unwrap();
        let tail = Arc::new(std::sync::Mutex::new(Vec::<u8>::new())); let tail_task = tail.clone();
        let reader = tokio::spawn(async move { let mut buf = [0;1024]; while let Ok(n) = stderr.read(&mut buf).await { if n == 0 { break; } let mut t = tail_task.lock().unwrap(); t.extend_from_slice(&buf[..n]); let excess = t.len().saturating_sub(4096); t.drain(..excess); } });
        async fn send(w: &mut tokio::process::ChildStdin, v: Value) -> std::io::Result<()> { w.write_all(format!("{v}\n").as_bytes()).await }
        async fn receive(r: &mut BufReader<tokio::process::ChildStdout>, w: &mut tokio::process::ChildStdin, id: u64) -> Result<Value, ProbeError> {
            loop { let line = bounded_line(r, 4*1024*1024, "mensaje demasiado grande").await?; if line.is_empty() { return Err(ProbeError("EOF".into())); }
                let v: Value = serde_json::from_slice(&line).map_err(|_| invalid("JSON"))?;
                if let Some(method) = v.get("method") {
                    if method.as_str() == Some("ping") { if let Some(request_id) = v.get("id") { send(w, json!({"jsonrpc":"2.0","id":request_id,"result":{}})).await.map_err(|_| ProbeError("EOF".into()))?; } }
                    continue;
                }
                if v.get("id").and_then(Value::as_u64) != Some(id) { continue; } return result(v,id);
            }
        }
        let outcome = async {
            send(&mut stdin, init()).await.map_err(|_| ProbeError("EOF".into()))?;
            receive(&mut stdout, &mut stdin, 1).await?;
            send(&mut stdin, notification()).await.map_err(|_| ProbeError("EOF".into()))?;
            let mut tools = Vec::new(); let mut cursor = None; let mut seen = HashSet::new(); let mut id = 2;
            loop { send(&mut stdin, list(id, &cursor)).await.map_err(|_| ProbeError("EOF".into()))?; let p = receive(&mut stdout, &mut stdin,id).await?; cursor = page(p,&mut tools)?; match &cursor { None => break, Some(c) if !seen.insert(c.clone()) => return Err(invalid("cursor repetido")), _ => {} } id += 1; }
            Ok(tools)
        }.await;
        if outcome.is_ok() { drop(stdin); let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await; }
        if matches!(&outcome, Err(e) if e.0 == "EOF") { let _ = child.wait().await; }
        #[cfg(unix)]
        drop(group);
        let _ = child.kill().await;
        if matches!(&outcome, Err(e) if e.0 == "EOF") { let _ = reader.await; return Err(ProbeError(format!("El servidor terminó: {}", String::from_utf8_lossy(&tail.lock().unwrap()).trim()))); }
        reader.abort(); outcome
    };
    tokio::time::timeout(timeout, run).await.unwrap_or_else(|_| Err(ProbeError("El servidor no respondió a tiempo".into()))).map_err(|e| redact(e,env,&[]))
}

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {} impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub(crate) struct Endpoint { host: String, pub(crate) authority: String, port: u16, pub(crate) path: String, tls: bool }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectKind { Dns, Connect, Tls, Other }

pub(crate) async fn connect(url: &str) -> Result<(Endpoint, Box<dyn Io>), ProbeError> {
    connect_typed(url).await.map_err(|(_, error)| error)
}
pub(crate) async fn connect_typed(url: &str) -> Result<(Endpoint, Box<dyn Io>), (ConnectKind, ProbeError)> {
    let ep = endpoint(url).map_err(|e| (ConnectKind::Other, e))?;
    let addresses = tokio::net::lookup_host((ep.host.as_str(), ep.port)).await
        .map_err(|_| (ConnectKind::Dns, ProbeError("No se pudo iniciar el servidor: conexión".into())))?;
    let mut tcp = None;
    for address in addresses {
        if let Ok(stream) = TcpStream::connect(address).await { tcp = Some(stream); break; }
    }
    let tcp = tcp.ok_or_else(|| (ConnectKind::Connect, ProbeError("No se pudo iniciar el servidor: conexión".into())))?;
    let stream: Box<dyn Io> = if ep.tls {
        let provider = rustls::crypto::ring::default_provider();
        let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions().map_err(|_| (ConnectKind::Other, invalid("TLS")))?.with_root_certificates(roots).with_no_client_auth();
        let name = ServerName::try_from(ep.host.clone()).map_err(|_| (ConnectKind::Tls, invalid("TLS")))?;
        Box::new(TlsConnector::from(Arc::new(config)).connect(name, tcp).await.map_err(|error| {
            let kind = if matches!(error.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof) { ConnectKind::Connect } else { ConnectKind::Tls };
            (kind, ProbeError("No se pudo iniciar el servidor: TLS".into()))
        })?)
    } else { Box::new(tcp) };
    Ok((ep, stream))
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
            if decoder.size.checked_add(n).filter(|&size| size <= 4*1024*1024).is_none() { return Err(invalid("respuesta demasiado grande")); }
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
async fn http_request(url: &str, headers: &[(String,String)], session: &mut Option<String>, body: Value, expect: bool) -> Result<Option<Value>,ProbeError> {
    let expected_id = body.get("id").and_then(Value::as_u64);
    for (name, _) in headers { if ["host", "content-length", "content-type", "accept", "connection", "transfer-encoding", "mcp-session-id"].iter().any(|reserved| name.eq_ignore_ascii_case(reserved)) { return Err(ProbeError("Cabecera no permitida".into())); } }
    let (ep, mut stream) = connect(url).await?;
    let body = body.to_string(); let mut request = format!("POST {} HTTP/1.1\r\nHost: {}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", ep.path,ep.authority,body.len());
    for (k,v) in headers { if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) || v.contains(['\r','\n']) { return Err(invalid("cabecera")); } request.push_str(&format!("{k}: {v}\r\n")); }
    if let Some(s) = session.as_ref() { request.push_str(&format!("Mcp-Session-Id: {s}\r\n")); }
    request.push_str("\r\n"); request.push_str(&body); stream.write_all(request.as_bytes()).await.map_err(|_| invalid("escritura HTTP"))?;
    let mut r = BufReader::new(stream); let mut line = String::from_utf8(bounded_line(&mut r, 8192, "cabecera HTTP demasiado grande").await?).map_err(|_| invalid("HTTP"))?;
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| invalid("HTTP"))?;
    let mut content_type = String::new(); let mut length = None; let mut chunked = false;
    let mut header_count = 0;
    loop { line = String::from_utf8(bounded_line(&mut r, 8192, "cabecera HTTP demasiado grande").await?).map_err(|_| invalid("HTTP"))?; if line.is_empty() { return Err(invalid("HTTP")); } if line == "\r\n" { break; } header_count += 1; if header_count > 100 { return Err(invalid("demasiadas cabeceras HTTP")); } let (k,v) = line.trim_end().split_once(':').ok_or_else(|| invalid("cabecera HTTP"))?; let v = v.trim(); if k.eq_ignore_ascii_case("content-type") { content_type = v.to_ascii_lowercase(); } if k.eq_ignore_ascii_case("content-length") { length = Some(v.parse::<usize>().map_err(|_| invalid("longitud HTTP"))?); } if k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked") { chunked = true; } if k.eq_ignore_ascii_case("mcp-session-id") { if v.contains(['\r','\n']) { return Err(invalid("sesión HTTP")); } *session = Some(v.to_owned()); } }
    if !(200..300).contains(&status) { return Err(ProbeError(format!("HTTP {status}"))); } if !expect { return Ok(None); }
    if content_type.starts_with("text/event-stream") {
        return Ok(Some(read_sse(&mut r, chunked, length, expected_id.ok_or_else(|| invalid("JSON-RPC"))?).await?));
    }
    let mut data = Vec::new();
    if chunked { loop { line.clear(); r.read_line(&mut line).await.map_err(|_| invalid("chunk HTTP"))?; let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""),16).map_err(|_| invalid("chunk HTTP"))?; if n == 0 { break; } let end_size = data.len().checked_add(n).filter(|&size| size <= 4*1024*1024).ok_or_else(|| invalid("respuesta demasiado grande"))?; let start = data.len(); data.resize(end_size,0); r.read_exact(&mut data[start..]).await.map_err(|_| invalid("chunk HTTP"))?; let mut end=[0;2]; r.read_exact(&mut end).await.map_err(|_| invalid("chunk HTTP"))?; if end != *b"\r\n" { return Err(invalid("chunk HTTP")); } } }
    else if let Some(n) = length { if n > 4*1024*1024 { return Err(invalid("respuesta demasiado grande")); } data.resize(n,0); r.read_exact(&mut data).await.map_err(|_| invalid("HTTP"))?; }
    else { r.take(4*1024*1024+1).read_to_end(&mut data).await.map_err(|_| invalid("HTTP"))?; if data.len()>4*1024*1024 { return Err(invalid("respuesta demasiado grande")); } }
    Ok(Some(serde_json::from_slice(&data).map_err(|_| invalid("JSON"))?))
}
pub async fn probe_http(url: &str, headers: &[(String,String)], timeout: Duration) -> Result<Vec<ProbeTool>, ProbeError> {
    probe_http_with_secrets(url,headers,&[],timeout).await
}
pub(crate) async fn probe_http_with_secrets(url: &str, headers: &[(String,String)], secret_values:&[String], timeout: Duration) -> Result<Vec<ProbeTool>, ProbeError> {
    let run = async { let mut session = None;
        result(http_request(url,headers,&mut session,init(),true).await?.ok_or_else(|| invalid("HTTP"))?,1)?;
        http_request(url,headers,&mut session,notification(),false).await?;
        let mut tools = Vec::new(); let mut cursor = None; let mut seen = HashSet::new(); let mut id = 2;
        loop { let v = http_request(url,headers,&mut session,list(id,&cursor),true).await?.ok_or_else(|| invalid("HTTP"))?; cursor = page(result(v,id)?,&mut tools)?; match &cursor { None => break, Some(c) if !seen.insert(c.clone()) => return Err(invalid("cursor repetido")), _ => {} } id += 1; } Ok(tools)
    };
    tokio::time::timeout(timeout,run).await.unwrap_or_else(|_| Err(ProbeError("El servidor no respondió a tiempo".into()))).map_err(|e| redact(e,headers,secret_values))
}
