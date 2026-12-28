//! Optional, isolated HTTP publisher for control attention items.
use crate::{daemon::serve::Shared, storage::Store};
use std::sync::Arc;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpStream, sync::watch};
use super::notice_engine::{self, Destination, Notice, Sent};
pub(crate) use super::notice_engine::event_key;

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

fn phones_quiet(store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool {
    let Ok(nodes) = store.list_nodes() else {
        return false;
    };
    let phones: Vec<_> = nodes.iter().filter(|node| {
        crate::daemon::quiet_ops::kind_of(node) == Some(crate::services::quiet::Kind::Phone)
    }).collect();
    !phones.is_empty() && phones.iter().all(|node| {
        crate::daemon::quiet_ops::is_quiet(store, &node.id, now)
    })
}

impl Destination for Config {
    fn prefix(&self) -> &str { "ntfy" }
    fn quiet(&self, store: &Store, now: chrono::DateTime<chrono_tz::Tz>) -> bool {
        phones_quiet(store, now)
    }
    async fn send(&self, notice: Notice) -> Sent {
        let title: String = notice.node.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let (priority, tags) = if notice.kind == "needs_you" { ("high", "question") }
            else if notice.kind == "failed" { ("default", "x") }
            else { ("default", "white_check_mark") };
        let priority = if notice.silent { "min" } else { priority };
        let tags = if notice.silent { "" } else { tags };
        if send_request(self, &title, &notice.body, priority, tags).await.is_ok() {
            Sent::Done
        } else { Sent::Failed }
    }
}

pub(crate) async fn run(shared: Shared, shutdown: watch::Receiver<bool>) {
    let config = match Config::load() { Ok(Some(config)) => Arc::new(config), Ok(None) => return,
        Err(error) => { eprintln!("ntfy config: {error}"); return; } };
    notice_engine::run(shared, config, shutdown).await;
}

async fn send_request(
    config: &Config, title: &str, body: &str, priority: &str, tags: &str,
) -> std::io::Result<()> {
    let address = if config.host.contains(':') {
        config.host.clone()
    } else {
        format!("{}:80", config.host)
    };
    let mut stream = TcpStream::connect(address).await?;
    let tags = if tags.is_empty() { String::new() } else { format!("Tags: {tags}\r\n") };
    let request = format!(
        concat!("POST /{} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n",
            "Title: Nova · {}\r\nPriority: {}\r\n{}Click: nova://notifications\r\n",
            "Content-Length: {}\r\nConnection: close\r\n\r\n{}"),
        config.topic, config.host, config.token, title, priority, tags, body.len(), body,
    );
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
