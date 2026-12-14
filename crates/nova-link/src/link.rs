//! Transport: WebSocket (text = JSON envelope, binary = frame) or newline-delimited JSON.

use futures_util::{SinkExt, StreamExt};
use tokio::io::{
    split, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
    ReadHalf, WriteHalf,
};
use tokio_tungstenite::tungstenite::Message as Ws;
use tokio_tungstenite::WebSocketStream;

use crate::LinkError;

/// Any byte stream a link can run over (TLS stream, Unix socket, duplex, stdio pair).
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}
pub type BoxIo = Box<dyn Io>;

pub(crate) enum Raw {
    /// One JSON object (WebSocket text frame, or a line including its terminator).
    Text(String),
    Binary(Vec<u8>),
    /// Bytes that are not UTF-8.
    Invalid,
}

pub(crate) enum Link {
    Ws(Box<WebSocketStream<BoxIo>>),
    Lines {
        r: BufReader<ReadHalf<BoxIo>>,
        w: WriteHalf<BoxIo>,
        /// Partial incoming line (kept across cancelled reads).
        buf: Vec<u8>,
        /// Outgoing bytes not yet written. A write that was cancelled (or timed out) leaves
        /// its remainder here and the next write finishes it first, so a line is never torn.
        out: Vec<u8>,
    },
}

/// A line without its actual terminator (`\n`, or `\r\n`); nothing else is stripped.
pub(crate) fn line_body(line: &[u8]) -> &[u8] {
    let body = line.strip_suffix(b"\n").unwrap_or(line);
    body.strip_suffix(b"\r").unwrap_or(body)
}

async fn drain(w: &mut WriteHalf<BoxIo>, out: &mut Vec<u8>) -> Result<(), LinkError> {
    while !out.is_empty() {
        let n = w.write(out).await.map_err(io)?;
        if n == 0 {
            return Err(LinkError::Closed);
        }
        out.drain(..n);
    }
    w.flush().await.map_err(io)
}

fn io(e: impl std::fmt::Display) -> LinkError {
    LinkError::Io(e.to_string())
}

impl Link {
    pub(crate) fn lines(io: BoxIo) -> Self {
        let (r, w) = split(io);
        Link::Lines {
            r: BufReader::new(r),
            w,
            buf: Vec::new(),
            out: Vec::new(),
        }
    }

    pub(crate) fn is_ws(&self) -> bool {
        matches!(self, Link::Ws(_))
    }

    /// Read the next message. `Err(Oversize)` when it exceeds the cap: for a line, `max_line`
    /// bytes of body (terminator not counted); a WebSocket message is capped by the library
    /// (see `ws_config`), so it never buffers more. Cancellation safe.
    pub(crate) async fn read(&mut self, max_line: usize) -> Result<Raw, LinkError> {
        match self {
            Link::Ws(ws) => loop {
                match ws.next().await {
                    None => return Err(LinkError::Closed),
                    Some(Err(e)) => {
                        use tokio_tungstenite::tungstenite::Error as E;
                        return Err(match e {
                            E::Capacity(_) => LinkError::Oversize,
                            E::ConnectionClosed | E::AlreadyClosed => LinkError::Closed,
                            e => io(e),
                        });
                    }
                    Some(Ok(Ws::Text(t))) => return Ok(Raw::Text(t.as_str().to_owned())),
                    Some(Ok(Ws::Binary(b))) => return Ok(Raw::Binary(b.to_vec())),
                    Some(Ok(Ws::Close(_))) => return Err(LinkError::Closed),
                    Some(Ok(_)) => continue, // ping/pong are answered by the library
                }
            },
            Link::Lines { r, buf, .. } => loop {
                // `buf` keeps partial data, so this loop is cancellation safe. Room for the
                // body plus a CRLF; the exact check is on the body once the line is complete.
                let room = (max_line + 2).saturating_sub(buf.len()) as u64;
                if room == 0 {
                    return Err(LinkError::Oversize);
                }
                let n = (&mut *r)
                    .take(room)
                    .read_until(b'\n', buf)
                    .await
                    .map_err(io)?;
                if buf.ends_with(b"\n") {
                    let line = std::mem::take(buf);
                    if line_body(&line).len() > max_line {
                        return Err(LinkError::Oversize);
                    }
                    return Ok(String::from_utf8(line).map_or(Raw::Invalid, Raw::Text));
                }
                if n == 0 {
                    return Err(LinkError::Closed);
                }
            },
        }
    }

    /// Write one text message. Cancellation safe: bytes already accepted for a line stay queued
    /// and are written before anything else, so a dropped future never leaves a torn line
    /// followed by another message (the cancelled message itself is still delivered later).
    pub(crate) async fn write_text(&mut self, s: String) -> Result<(), LinkError> {
        match self {
            Link::Ws(ws) => ws.send(Ws::text(s)).await.map_err(io),
            Link::Lines { w, out, .. } => {
                drain(w, out).await?;
                out.extend_from_slice(s.as_bytes());
                drain(w, out).await
            }
        }
    }

    pub(crate) async fn write_binary(&mut self, b: Vec<u8>) -> Result<(), LinkError> {
        match self {
            Link::Ws(ws) => ws.send(Ws::binary(b)).await.map_err(io),
            Link::Lines { .. } => Err(LinkError::BinaryUnsupported),
        }
    }
}
