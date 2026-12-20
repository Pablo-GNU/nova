//! Optional, isolated HTTP publisher for control attention items.
use crate::{daemon::serve::Shared, storage::Attention};
use std::{collections::HashSet, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::watch, task::JoinSet};

struct Config { host: String, topic: String, token: String }
impl Config {
    fn load() -> Result<Option<Self>, &'static str> {
        let values = ["NOVA_NTFY_URL", "NOVA_NTFY_TOPIC", "NOVA_NTFY_TOKEN"].map(|key| std::env::var(key).unwrap_or_default());
        if values.iter().all(String::is_empty) { return Ok(None); }
        if values.iter().any(String::is_empty) { return Err("NOVA_NTFY_URL, NOVA_NTFY_TOPIC and NOVA_NTFY_TOKEN must all be set"); }
        let host = values[0].strip_prefix("http://").ok_or("NOVA_NTFY_URL must use http:// (HTTPS is not supported)")?.trim_end_matches('/');
        if host.is_empty() || host.bytes().any(|b| b <= b' ' || b >= 127 || b == b'/' || b == b'@' || b == b'?' || b == b'#') { return Err("invalid NOVA_NTFY_URL authority"); }
        if !values[1].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) { return Err("invalid NOVA_NTFY_TOPIC"); }
        if !values[2].bytes().all(|b| (33..=126).contains(&b)) { return Err("invalid NOVA_NTFY_TOKEN"); }
        Ok(Some(Self { host: host.into(), topic: values[1].clone(), token: values[2].clone() }))
    }
}

pub(crate) async fn run(shared: Shared, mut shutdown: watch::Receiver<bool>) {
    let config = match Config::load() { Ok(Some(config)) => std::sync::Arc::new(config), Ok(None) => return, Err(error) => { eprintln!("ntfy config: {error}"); return; } };
    let mut changes = shared.lock().unwrap_or_else(|e| e.into_inner()).8.subscribe();
    let mut jobs = JoinSet::new();
    let mut started = HashSet::new();
    loop {
        let items = shared.lock().ok().and_then(|g| g.0.list_attention(true).ok()).unwrap_or_default();
        for item in items {
            if !super::attention::visible(&item.kind) || started.contains(&item.id) { continue; }
            let sent = shared.lock().ok().and_then(|g| g.0.get_setting(&format!("ntfy.sent.{}", item.id)).ok()).flatten().is_some();
            if sent { continue; }
            started.insert(item.id);
            let shared = shared.clone(); let config = config.clone(); let stop = shutdown.clone();
            jobs.spawn(async move { publish(shared, config, item.id, stop).await; });
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            result = changes.recv() => if matches!(result, Err(tokio::sync::broadcast::error::RecvError::Closed)) { break },
            Some(result) = jobs.join_next(), if !jobs.is_empty() => if let Err(error) = result { eprintln!("ntfy worker: {error}"); },
        }
    }
    jobs.shutdown().await;
}

async fn publish(shared: Shared, config: std::sync::Arc<Config>, id: i64, mut stop: watch::Receiver<bool>) {
    for attempt in 0..3 {
        let item = shared.lock().ok().and_then(|g| g.0.get_attention(id).ok()).filter(|item| item.resolved_at.is_none() && super::attention::visible(&item.kind));
        let Some(item) = item else { return };
        let result = tokio::select! { _ = stop.changed() => return, result = tokio::time::timeout(Duration::from_secs(5), send(&config, &item)) => result };
        if matches!(result, Ok(Ok(()))) {
            let saved = shared.lock().ok().map(|g| g.0.set_setting(&format!("ntfy.sent.{id}"), "1"));
            if !matches!(saved, Some(Ok(()))) { eprintln!("ntfy publish: could not persist delivery for attention {id}"); }
            return;
        }
        if attempt == 2 { eprintln!("ntfy publish: attention {id} failed after 3 attempts"); return; }
        tokio::select! { _ = stop.changed() => return, _ = tokio::time::sleep(Duration::from_millis(200 << attempt)) => {} }
    }
}

async fn send(config: &Config, item: &Attention) -> std::io::Result<()> {
    let address = if config.host.contains(':') { config.host.clone() } else { format!("{}:80", config.host) };
    let mut stream = TcpStream::connect(address).await?;
    let title: String = item.node.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = item.detail.as_deref().filter(|s| !s.is_empty()).or_else(|| if item.title.is_empty() { None } else { Some(item.title.as_str()) }).unwrap_or("Pregunta no disponible");
    let body: String = text.chars().take(300).collect();
    let (priority, tags) = if item.kind == "needs_you" { ("high", "question") } else if item.kind == "failed" { ("default", "x") } else { ("default", "white_check_mark") };
    let request = format!("POST /{} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nTitle: Nova · {}\r\nPriority: {}\r\nTags: {}\r\nClick: nova://notifications\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", config.topic, config.host, config.token, title, priority, tags, body.len(), body);
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    loop {
        let mut b = [0; 1];
        if stream.read(&mut b).await? == 0 { break; }
        response.push(b[0]);
        if response.ends_with(b"\r\n") || response.len() >= 1024 { break; }
    }
    let status = std::str::from_utf8(&response).ok().and_then(|s| s.split_whitespace().nth(1)).and_then(|s| s.parse::<u16>().ok());
    if status.is_some_and(|s| (200..300).contains(&s)) { Ok(()) } else { Err(std::io::Error::other("ntfy returned an invalid or unsuccessful response")) }
}
