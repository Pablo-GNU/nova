use std::{io, time::Duration};
use serde_json::{json, Value};
use tokio::{io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt}, net::TcpStream};
use super::error;
use crate::services::ServiceError;

pub struct Event { pub kind: String, pub data: Value, pub payload: Vec<u8> }
pub async fn read_event<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Event> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() { return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated header")); }
        let count = buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1);
        if line.len() + count > 8192 { return Err(io::Error::new(io::ErrorKind::InvalidData, "header too large")); }
        line.extend_from_slice(&buf[..count]); let done = buf[count-1] == b'\n'; reader.consume(count);
        if done { break; }
    }
    let header: Value = serde_json::from_slice(&line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let kind = header.get("type").and_then(Value::as_str).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing type"))?.to_owned();
    let length = |key| -> io::Result<usize> { match header.get(key) { None => Ok(0), Some(v) => { let n = v.as_u64().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid length"))?; if n > 65536 { Err(io::Error::new(io::ErrorKind::InvalidData, "event too large")) } else { Ok(n as usize) } } } };
    let (dl, pl) = (length("data_length")?, length("payload_length")?);
    let mut data = header.get("data").cloned().unwrap_or_else(|| json!({}));
    if !data.is_object() { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid data")); }
    if dl > 0 { let mut bytes = vec![0; dl]; reader.read_exact(&mut bytes).await?; let extra: Value = serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?; let obj = extra.as_object().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid data"))?; data.as_object_mut().unwrap().extend(obj.clone()); }
    let mut payload = vec![0; pl]; reader.read_exact(&mut payload).await?;
    Ok(Event { kind, data, payload })
}
pub async fn write_event<W: AsyncWrite + Unpin>(writer: &mut W, kind: &str, data: Value, payload: &[u8]) -> io::Result<()> {
    let header = json!({"type":kind,"data":data,"payload_length":payload.len()});
    let mut line = serde_json::to_vec(&header).map_err(io::Error::other)?; line.push(b'\n'); writer.write_all(&line).await?; writer.write_all(payload).await
}
pub async fn connect(endpoint: &str) -> Result<TcpStream, ServiceError> {
    let addr = endpoint.strip_prefix("tcp://").ok_or_else(|| error("invalid", "invalid endpoint"))?;
    tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(addr)).await.map_err(|_| error("unavailable", "connection timed out"))?.map_err(|e| error("unavailable", e))
}
