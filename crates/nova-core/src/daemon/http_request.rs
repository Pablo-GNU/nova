use crate::services::{
    mcp_store,
    secret_store::{parse_references, Destination, Part},
};
use hyper::{header::HeaderName, Method};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

pub(crate) struct Request {
    pub(crate) method: Method,
    pub(crate) url: String,
    pub(crate) origin: Destination,
    pub(crate) headers: Vec<(HeaderName, String)>,
    pub(crate) body: Option<String>,
    pub(crate) timeout: Duration,
}

pub(crate) fn parse(v: &Value) -> Result<Request, String> {
    let bad = |field: &str| format!("Petición HTTP inválida: {field}");
    let obj = v.as_object().ok_or_else(|| bad("campo desconocido"))?;
    if obj.keys().any(|k| {
        ![
            "id",
            "op",
            "actor",
            "method",
            "url",
            "headers",
            "body",
            "timeout_secs",
        ]
        .contains(&k.as_str())
    }) {
        return Err(bad("campo desconocido"));
    }
    let method = match v["method"].as_str() {
        Some("GET") => Method::GET,
        Some("HEAD") => Method::HEAD,
        Some("POST") => Method::POST,
        Some("PUT") => Method::PUT,
        Some("PATCH") => Method::PATCH,
        Some("DELETE") => Method::DELETE,
        _ => return Err(bad("method")),
    };
    let url = v["url"].as_str().ok_or_else(|| bad("url"))?;
    if url.len() > 500
        || !super::secret_proposals::printable(url)
        || url.contains("${secret:")
        || !mcp_store::valid_remote_url(url)
    {
        return Err(bad("url"));
    }
    let origin = Destination::of_url(url).map_err(|_| bad("url"))?;
    let body = match obj.get("body") {
        None => None,
        Some(Value::String(s))
            if s.len() <= 32768
                && !s.contains("${secret:")
                && method != Method::GET
                && method != Method::HEAD =>
        {
            Some(s.clone())
        }
        _ => return Err(bad("body")),
    };
    let timeout = match obj.get("timeout_secs") {
        None => 30,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=120).contains(n))
            .ok_or_else(|| bad("timeout_secs"))?,
    };
    let input = v["headers"].as_object().ok_or_else(|| bad("headers"))?;
    if input.len() > 16 {
        return Err(bad("headers"));
    }
    let mut headers = Vec::new();
    let mut seen = BTreeSet::new();
    let mut has_secret = false;
    for (name, value) in input {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad("headers"))?;
        let n = name.as_str();
        if !seen.insert(n.to_owned())
            || n.starts_with("proxy-")
            || matches!(
                n,
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "keep-alive"
                    | "te"
                    | "trailer"
                    | "upgrade"
                    | "expect"
                    | "accept-encoding"
            )
        {
            return Err(bad("headers"));
        }
        let value = value.as_str().ok_or_else(|| bad("headers"))?;
        if value.len() > 200 || !super::secret_proposals::printable(value) {
            return Err(bad("headers"));
        }
        has_secret |= parse_references(value)
            .map_err(|_| bad("headers"))?
            .iter()
            .any(|p| matches!(p, Part::Reference(_)));
        headers.push((name, value.to_owned()));
    }
    if !has_secret {
        return Err("Ninguna cabecera usa un secreto".into());
    }
    Ok(Request {
        method,
        url: url.to_owned(),
        origin,
        headers,
        body,
        timeout: Duration::from_secs(timeout),
    })
}

pub(crate) fn audit(shared: &super::serve::Shared, dir: &std::path::Path, request: &Request, actor: &str, outcome: &str, used: bool) {
    let names: Vec<String> = request.headers.iter().flat_map(|(_, value)| parse_references(value).unwrap_or_default()).filter_map(|part| match part { Part::Reference(name) => Some(name.to_owned()), _ => None }).collect::<BTreeSet<_>>().into_iter().collect();
    if let Ok(guard) = shared.lock() {
        let vault = crate::services::secret_store::SecretStore::new(&guard.0, dir);
        if used { for name in &names { if vault.mark_used(name, super::serve::now()).is_err() { eprintln!("secret http: no se pudo registrar el uso"); } } }
        if guard.0.append_audit(&crate::storage::NewAuditEntry { ts: super::serve::now(), actor: actor.into(), action: "secret.http_request".into(), target_node: None, params_json: serde_json::json!({"names":names,"method":request.method.as_str(),"origin":request.origin.to_string()}).to_string(), outcome: outcome.into() }).is_err() { eprintln!("secret http: no se pudo registrar auditoría"); }
    } else { eprintln!("secret http: no se pudo registrar auditoría"); }
}

pub(crate) struct Resolved {
    pub(crate) headers: Vec<(HeaderName, hyper::header::HeaderValue)>,
    pub(crate) secret_values: Vec<String>,
    pub(crate) names: Vec<String>,
}
#[derive(Debug)]
pub(crate) enum Refused {
    Denied(String),
    Internal(String),
}
pub(crate) fn resolve(
    store: &crate::storage::Store,
    dir: &std::path::Path,
    r: &Request,
) -> Result<Resolved, Refused> {
    use crate::services::secret_store::SecretStore;
    use std::collections::BTreeMap;
    let vault = SecretStore::new(store, dir);
    let mut names = BTreeSet::new();
    for (_, template) in &r.headers {
        for part in parse_references(template).map_err(Refused::Internal)? {
            if let Part::Reference(name) = part {
                names.insert(name.to_owned());
            }
        }
    }
    let mut values = BTreeMap::new();
    for name in names {
        let (info, value) = vault.open(&name).map_err(|e| {
            if e == "Secreto no encontrado" {
                Refused::Denied(format!("El secreto {name} no existe"))
            } else {
                Refused::Internal(e)
            }
        })?;
        if !info.destinations.contains(&r.origin) {
            return Err(Refused::Denied(format!(
                "El secreto {name} no está aprobado para {}",
                r.origin
            )));
        }
        if value.expose().len() < 4 {
            return Err(Refused::Denied(format!(
                "El secreto {name} es demasiado corto para usarlo en peticiones"
            )));
        }
        values.insert(name, value.expose().to_owned());
    }
    let mut headers = Vec::new();
    for (name, template) in &r.headers {
        let mut result = String::new();
        for part in parse_references(template).map_err(Refused::Internal)? {
            match part {
                Part::Text(text) => result.push_str(text),
                Part::Reference(name) => result.push_str(
                    values
                        .get(name)
                        .ok_or_else(|| Refused::Internal("No se pudo abrir el secreto".into()))?,
                ),
            }
        }
        let mut value = hyper::header::HeaderValue::from_str(&result)
            .map_err(|_| Refused::Internal("Valor de cabecera inválido".into()))?;
        value.set_sensitive(true);
        headers.push((name.clone(), value));
    }
    let (names, secret_values) = values.into_iter().unzip();
    Ok(Resolved {
        headers,
        secret_values,
        names,
    })
}

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: std::collections::BTreeMap<String, String>,
    pub(crate) body: String,
    pub(crate) encoding: &'static str,
    pub(crate) truncated: bool,
}
#[derive(Debug)]
pub(crate) enum Failure {
    Connect(crate::services::mcp_probe::ConnectKind),
    Unknown,
    Timeout { sent: bool },
    Encoding(u16),
}
impl Failure {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Connect(kind) => match kind {
                crate::services::mcp_probe::ConnectKind::Dns => "No se pudo conectar con el destino (DNS)",
                crate::services::mcp_probe::ConnectKind::Connect => "No se pudo conectar con el destino (conexión rechazada o inaccesible)",
                crate::services::mcp_probe::ConnectKind::Tls => "No se pudo conectar con el destino (certificado o TLS no válido)",
                crate::services::mcp_probe::ConnectKind::Other => "No se pudo conectar con el destino",
            }.into(),
            Self::Timeout { sent: false } => "No se pudo conectar con el destino a tiempo".into(),
            Self::Unknown | Self::Timeout { sent: true } => {
                "No se sabe si la petición se completó. Compruébalo antes de repetirla.".into()
            }
            Self::Encoding(status) => format!("El destino respondió con el código {status} en un formato comprimido no admitido. La petición se envió: compruébalo antes de repetirla."),
        }
    }
}
pub(crate) async fn execute(r: &Request, s: Resolved, sent: &std::sync::atomic::AtomicBool) -> Result<Reply, Failure> {
    execute_bounded(r, s, sent, 262144).await
}

pub(crate) async fn execute_bounded(
    r: &Request,
    s: Resolved,
    sent: &std::sync::atomic::AtomicBool,
    limit: usize,
) -> Result<Reply, Failure> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Bytes, header::{HeaderValue, ACCEPT_ENCODING, CONTENT_ENCODING, HOST}};
    use hyper_util::rt::TokioIo;
    struct Driver(tokio::task::JoinHandle<()>);
    impl Drop for Driver {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let operation = async {
        let (endpoint, socket) = crate::services::mcp_probe::connect_typed(&r.url)
            .await
            .map_err(|(kind, _)| Failure::Connect(kind))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| Failure::Connect(crate::services::mcp_probe::ConnectKind::Other))?;
        let _driver = Driver(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut builder = hyper::Request::builder()
            .method(r.method.clone())
            .uri(&endpoint.path);
        let headers = builder.headers_mut().ok_or(Failure::Connect(crate::services::mcp_probe::ConnectKind::Other))?;
        headers.insert(
            HOST,
            HeaderValue::from_str(&endpoint.authority).map_err(|_| Failure::Connect(crate::services::mcp_probe::ConnectKind::Other))?,
        );
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        for (name, value) in &s.headers {
            headers.insert(name, value.clone());
        }
        let request = builder
            .body(Full::new(Bytes::from(r.body.clone().unwrap_or_default())))
            .map_err(|_| Failure::Connect(crate::services::mcp_probe::ConnectKind::Other))?;
        sent.store(true, std::sync::atomic::Ordering::Relaxed);
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Failure::Unknown)?;
        if response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(Failure::Encoding(response.status().as_u16()));
        }
        let secrets: Vec<Vec<u8>> = s
            .secret_values
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let mask = |input: &[u8]| {
            let mut m = super::mcp_proxy::Masker::new(secrets.clone());
            let mut out = m.push(input);
            out.extend(m.finish());
            out
        };
        let mut result_headers = std::collections::BTreeMap::new();
        for name in [
            "content-type",
            "location",
            "retry-after",
            "www-authenticate",
        ] {
            let mut values = Vec::new();
            for value in response.headers().get_all(name) {
                let value = mask(value.as_bytes());
                values.push(String::from_utf8_lossy(&value).into_owned());
            }
            if !values.is_empty() {
                result_headers.insert(name.to_owned(), values.join(", "));
            }
        }
        let status = response.status().as_u16();
        let mut body = response.into_body();
        let mut bytes = Vec::new();
        let cap = if limit == 65536 { limit } else { limit.saturating_add(secrets.iter().map(Vec::len).max().unwrap_or(0).max(1)) };
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| Failure::Unknown)?;
            if let Ok(data) = frame.into_data() {
                let n = data.len().min(cap - bytes.len());
                bytes.extend_from_slice(&data[..n]);
                if bytes.len() == cap {
                    break;
                }
            }
        }
        let truncated = bytes.len() > limit || (limit == 65536 && bytes.len() == limit);
        let mut masked = mask(&bytes);
        if truncated {
            masked.truncate(limit);
            for secret in &secrets {
                let max = secret.len().saturating_sub(1).min(masked.len());
                for n in (1..=max).rev() {
                    if masked.ends_with(&secret[..n]) {
                        masked.truncate(masked.len() - n);
                        break;
                    }
                }
            }
        }
        let (body, encoding) = match String::from_utf8(masked) {
            Ok(text) => (text, "utf-8"),
            Err(error) if truncated && error.utf8_error().error_len().is_none() => {
                let valid = error.utf8_error().valid_up_to();
                let mut bytes = error.into_bytes();
                bytes.truncate(valid);
                (
                    String::from_utf8(bytes).expect("validated UTF-8 prefix"),
                    "utf-8",
                )
            }
            Err(error) => (STANDARD.encode(error.into_bytes()), "base64"),
        };
        Ok(Reply {
            status,
            headers: result_headers,
            body,
            encoding,
            truncated,
        })
    };
    match tokio::time::timeout(r.timeout, operation).await {
        Ok(result) => result,
        Err(_) => Err(Failure::Timeout { sent: sent.load(std::sync::atomic::Ordering::Relaxed) }),
    }
}

/// Resolve each cover state within one bounded deadline; uncertainty is not safe.
pub(crate) async fn safe_cover_classes(store: &crate::daemon::serve::Shared, dir: &std::path::Path, request: &Request) -> bool {
    let body = match request.body.as_deref().and_then(|body| serde_json::from_str::<Value>(body).ok()) { Some(body) => body, None => return false };
    let entities: Vec<&str> = match &body["entity_id"] {
        Value::String(id) => vec![id],
        Value::Array(ids) => match ids.iter().map(Value::as_str).collect::<Option<Vec<_>>>() { Some(ids) => ids, None => return false },
        _ => return false,
    };
    if entities.is_empty() || entities.len() > 20 { return false; }
    let check = async {
        let mut safe = true;
        for id in entities {
            if !id.starts_with("cover.") || !id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.') { return false; }
            let state_request = Request { method: Method::GET, url: format!("{}/api/states/{id}", request.origin), origin: request.origin.clone(), headers: request.headers.clone(), body: None, timeout: Duration::from_secs(5) };
            let resolved = match store.lock().ok().and_then(|guard| resolve(&guard.0, dir, &state_request).ok()) { Some(resolved) => resolved, None => return false };
            let sent = std::sync::atomic::AtomicBool::new(false);
            let reply = match execute_bounded(&state_request, resolved, &sent, 65536).await { Ok(reply) if reply.status == 200 && !reply.truncated && reply.encoding == "utf-8" => reply, _ => return false };
            let body: Value = match serde_json::from_str(&reply.body) { Ok(body) => body, Err(_) => return false };
            safe &= matches!(body["attributes"]["device_class"].as_str(), Some("blind" | "curtain" | "shade" | "shutter" | "awning"));
        }
        safe
    };
    tokio::time::timeout(Duration::from_secs(5), check).await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid() -> Value {
        json!({"id":1,"op":"http.request","method":"POST","url":"https://example.test/","headers":{"Authorization":"Bearer ${secret:TOKEN}"},"body":"test","timeout_secs":30})
    }
    fn request_for(url: String, method: &str) -> (Request, Resolved) {
        let mut v = valid();
        v["url"] = json!(url.replace("127.0.0.1", "localhost"));
        v["method"] = json!(method);
        if method == "GET" || method == "HEAD" {
            v.as_object_mut().unwrap().remove("body");
        }
        let r = parse(&v).unwrap();
        let mut value = hyper::header::HeaderValue::from_static("Bearer secret-one");
        value.set_sensitive(true);
        (
            r,
            Resolved {
                headers: vec![(hyper::header::AUTHORIZATION, value)],
                secret_values: vec!["secret-one".into()],
                names: vec!["TOKEN".into()],
            },
        )
    }
    async fn server(response: Vec<u8>) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n")
                    && (data.windows(14).any(|w| w == b"content-length") == false
                        || data.ends_with(b"test"))
                {
                    break;
                }
            }
            let _ = socket.write_all(&response).await;
            data
        });
        (format!("http://{address}/target?private=1"), task)
    }
    #[tokio::test]
    async fn execute_http_masking_and_request() {
        let (url,task)=server(b"HTTP/1.1 302 Found\r\nLocation: /secret-one\r\nX-Hidden: secret-one\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nsecret\r\n4\r\n-one\r\n0\r\n\r\n".to_vec()).await;
        let (r, s) = request_for(url, "POST");
        let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
        let received = String::from_utf8(task.await.unwrap())
            .unwrap()
            .to_ascii_lowercase();
        assert!(received.starts_with("post /target?private=1 http/1.1"));
        assert!(received.contains("authorization: bearer secret-one"));
        assert!(received.contains("accept-encoding: identity"));
        assert!(received.ends_with("test"));
        assert_eq!(reply.status, 302);
        assert_eq!(reply.headers.len(), 1);
        assert_eq!(reply.headers["location"], "/**********");
        assert_eq!(reply.body, "**********");
        assert_eq!(reply.encoding, "utf-8");
        assert!(!reply.truncated);
    }
    #[tokio::test]
    async fn redirects_are_returned_without_contacting_next_origin() {
        let next = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = next.local_addr().unwrap().port();
        let response=format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/secret-one\r\nContent-Type: secret-one\r\nRetry-After: secret-one\r\nWWW-Authenticate: secret-one\r\nX-Private: secret-one\r\nContent-Length: 0\r\n\r\n");
        let (url, task) = server(response.into_bytes()).await;
        let (r, s) = request_for(url, "GET");
        let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
        task.await.unwrap();
        assert_eq!(reply.status, 302);
        assert_eq!(reply.headers.len(), 4);
        for value in reply.headers.values() {
            assert!(!value.contains("secret-one"));
            assert!(value.contains("**********"));
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), next.accept())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn truncated_utf8_boundary_and_binary() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        for binary in [false, true] {
            let mut body = vec![b'a'; 262143];
            if binary {
                body[0] = 0xff;
            }
            body.extend_from_slice("ééé".as_bytes());
            let mut response =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
            response.extend_from_slice(&body);
            let (url, task) = server(response).await;
            let (r, s) = request_for(url, "GET");
            let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
            task.await.unwrap();
            assert!(reply.truncated);
            if binary {
                assert_eq!(reply.encoding, "base64");
                assert_eq!(STANDARD.decode(reply.body).unwrap(), &body[..262144]);
            } else {
                assert_eq!(reply.encoding, "utf-8");
                assert_eq!(reply.body, "a".repeat(262143));
            }
        }
    }
    #[tokio::test]
    async fn execute_limits_binary_and_encoding() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        for extra in [0, 1] {
            let body = vec![b'a'; 262144 + extra];
            let mut response =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
            response.extend(body);
            let (url, task) = server(response).await;
            let (r, s) = request_for(url, "GET");
            let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
            assert_eq!(reply.body.len(), 262144);
            assert_eq!(reply.truncated, extra == 1);
            task.await.unwrap();
        }
        let mut body = vec![b'a'; 262140];
        body.extend_from_slice(b"secret-one");
        let mut response =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        response.extend(body);
        let (url, task) = server(response).await;
        let (r, s) = request_for(url, "GET");
        let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
        assert!(reply.truncated);
        assert!(!reply.body.ends_with("secr"));
        task.await.unwrap();
        let (url, task) =
            server(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n\xffsecret-one".to_vec()).await;
        let (r, s) = request_for(url, "GET");
        let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
        assert_eq!(reply.encoding, "base64");
        assert_eq!(STANDARD.decode(reply.body).unwrap(), b"\xff**********");
        task.await.unwrap();
        let (url, task) = server(
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n".to_vec(),
        )
        .await;
        let (r, s) = request_for(url, "GET");
        let error = match execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await { Err(error) => error, Ok(_) => panic!("compressed response accepted") };
        assert!(matches!(error, Failure::Encoding(200)));
        assert_eq!(error.message(), "El destino respondió con el código 200 en un formato comprimido no admitido. La petición se envió: compruébalo antes de repetirla.");
        task.await.unwrap();
        let (url, task) = server(b"HTTP/1.1 200 OK\r\nContent-Length: 123\r\n\r\n".to_vec()).await;
        let (r, s) = request_for(url, "HEAD");
        let reply = execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await.unwrap();
        assert_eq!(reply.body, "");
        task.await.unwrap();
    }
    #[tokio::test]
    async fn execute_deadline_and_connection_refusal() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for body_stalls in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (release, wait) = tokio::sync::oneshot::channel::<()>();
            let task = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut b = [0; 4096];
                s.read(&mut b).await.unwrap();
                if body_stalls {
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nx")
                        .await
                        .unwrap();
                }
                let _ = wait.await;
            });
            let (mut r, s) = request_for(format!("http://{address}/"), "GET");
            r.timeout = Duration::from_secs(1);
            assert!(matches!(
                execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await,
                Err(Failure::Timeout { sent: true })
            ));
            let _ = release.send(());
            task.await.unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let (r, s) = request_for(format!("http://{address}/"), "GET");
        assert!(matches!(execute(&r, s, &std::sync::atomic::AtomicBool::new(false)).await, Err(Failure::Connect(crate::services::mcp_probe::ConnectKind::Connect))));
        assert_eq!(
            Failure::Connect(crate::services::mcp_probe::ConnectKind::Other).message(),
            "No se pudo conectar con el destino"
        );
        assert_eq!(
            Failure::Timeout { sent: true }.message(),
            "No se sabe si la petición se completó. Compruébalo antes de repetirla."
        );
    }
    #[test]
    fn resolve_approvals_missing_short_and_multiple() {
        use crate::services::secret_store::SecretStore;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::Store::open_in_memory().unwrap();
        let vault = SecretStore::new(&db, dir.path());
        let dest = Destination::of_url("https://example.test/").unwrap();
        vault
            .create("TOKEN", "secret-one", vec![dest.clone()], "test", 1)
            .unwrap();
        vault
            .create("OTHER", "secret-two", vec![dest.clone()], "test", 1)
            .unwrap();
        vault.create("SHORT", "abc", vec![dest], "test", 1).unwrap();
        vault
            .create("DENIED", "long-value", vec![], "test", 1)
            .unwrap();
        let mut v = valid();
        v["headers"]["Authorization"] = json!("Bearer ${secret:TOKEN}/${secret:OTHER}");
        let resolved = resolve(&db, dir.path(), &parse(&v).unwrap()).ok().unwrap();
        assert_eq!(
            resolved.headers[0].1.as_bytes(),
            b"Bearer secret-one/secret-two"
        );
        assert!(resolved.headers[0].1.is_sensitive());
        assert_eq!(resolved.names, vec!["OTHER", "TOKEN"]);
        assert_eq!(resolved.secret_values, vec!["secret-two", "secret-one"]);
        for (name, expected) in [
            ("MISSING", "El secreto MISSING no existe"),
            (
                "DENIED",
                "El secreto DENIED no está aprobado para https://example.test:443",
            ),
            (
                "SHORT",
                "El secreto SHORT es demasiado corto para usarlo en peticiones",
            ),
        ] {
            v["headers"]["Authorization"] = json!(format!("${{secret:{name}}}"));
            match resolve(&db, dir.path(), &parse(&v).unwrap()) {
                Err(Refused::Denied(message)) => assert_eq!(message, expected),
                _ => panic!("expected denial for {name}"),
            }
        }
    }
    #[test]
    fn parse_errors_identify_fields_without_echoing_input() {
        for (field, value, expected) in [
            ("method", json!("bad-private"), "method"),
            ("url", json!("bad-private"), "url"),
            ("headers", json!({"X":"${wrong}"}), "headers"),
            ("body", json!(false), "body"),
            ("timeout_secs", json!(121), "timeout_secs"),
            ("private-field", json!(true), "campo desconocido"),
        ] {
            let mut v = valid();
            v[field] = value;
            assert_eq!(
                parse(&v).err().unwrap(),
                format!("Petición HTTP inválida: {expected}")
            );
        }
    }
    #[test]
    fn parse_rules_and_boundaries() {
        let v = valid();
        assert!(parse(&v).is_ok());
        for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"] {
            let mut v = valid();
            v["method"] = json!(method);
            if method == "GET" || method == "HEAD" {
                v.as_object_mut().unwrap().remove("body");
            }
            assert!(parse(&v).is_ok(), "{method}");
        }
        for (field, value) in [
            ("method", json!("OPTIONS")),
            ("url", json!("http://example.test/")),
            ("url", json!("https://example.test/${secret:TOKEN}")),
            ("body", json!("${secret:TOKEN}")),
            ("timeout_secs", json!(0)),
            ("timeout_secs", json!(121)),
            ("unknown", json!(true)),
            ("headers", json!({"X":"plain"})),
            ("headers", json!({"X":"${wrong}"})),
            ("headers", json!({"bad name":"${secret:TOKEN}"})),
            ("headers", json!({"X":" ${secret:TOKEN}"})),
            ("headers", json!({"X":"${secret:TOKEN} "})),
            ("headers", json!({"X":5})),
            ("headers", json!({"X":"${secret:TOKEN}","x":"ok"})),
        ] {
            let mut v = valid();
            v[field] = value;
            let expected = if field == "unknown" {
                "Petición HTTP inválida: campo desconocido".to_owned()
            } else if field == "headers" && v["headers"] == json!({"X":"plain"}) {
                "Ninguna cabecera usa un secreto".to_owned()
            } else {
                format!("Petición HTTP inválida: {field}")
            };
            assert_eq!(parse(&v).err().unwrap(), expected);
        }
        for name in [
            "Host",
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Keep-Alive",
            "Proxy-Authorization",
            "TE",
            "Trailer",
            "Upgrade",
            "Expect",
            "Accept-Encoding",
        ] {
            let mut v = valid();
            v["headers"][name] = json!("x");
            assert_eq!(
                parse(&v).err().unwrap(),
                "Petición HTTP inválida: headers",
                "{name}"
            );
        }
        for method in ["GET", "HEAD"] {
            let mut v = valid();
            v["method"] = json!(method);
            assert_eq!(parse(&v).err().unwrap(), "Petición HTTP inválida: body");
        }
        for (field, max) in [("url", 500), ("body", 32768)] {
            let mut v = valid();
            let prefix = if field == "url" {
                "https://example.test/"
            } else {
                ""
            };
            v[field] = json!(format!("{}{}", prefix, "a".repeat(max - prefix.len())));
            assert!(parse(&v).is_ok(), "{field} max");
            v[field] = json!(format!("{}{}", prefix, "a".repeat(max + 1 - prefix.len())));
            assert_eq!(
                parse(&v).err().unwrap(),
                format!("Petición HTTP inválida: {field}")
            );
        }
        let mut v = valid();
        v["headers"]["Authorization"] = json!(format!("${{secret:TOKEN}}{}", "a".repeat(185)));
        assert!(parse(&v).is_ok());
        v["headers"]["Authorization"] = json!(format!("${{secret:TOKEN}}{}", "a".repeat(186)));
        assert_eq!(parse(&v).err().unwrap(), "Petición HTTP inválida: headers");
        for n in [16, 17] {
            let mut v = valid();
            for i in 1..n {
                v["headers"][format!("X-{i}")] = json!("v");
            }
            assert_eq!(parse(&v).is_ok(), n == 16);
        }
        for n in [1, 120] {
            let mut v = valid();
            v["timeout_secs"] = json!(n);
            assert!(parse(&v).is_ok());
        }
        let mut v = valid();
        v["headers"] = json!({"X":"plain"});
        assert_eq!(parse(&v).err().unwrap(), "Ninguna cabecera usa un secreto");
    }
}
