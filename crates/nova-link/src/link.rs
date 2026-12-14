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
        buf: Vec<u8>,
    },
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
        }
    }

    pub(crate) fn is_ws(&self) -> bool {
        matches!(self, Link::Ws(_))
    }

    /// Read the next message. `Err(Oversize)` when it exceeds `max` bytes (the WebSocket
    /// layer is configured with the same cap, so it never buffers more).
    pub(crate) async fn read(&mut self, max: usize) -> Result<Raw, LinkError> {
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
                // `buf` keeps partial data, so this loop is cancellation safe.
                let room = (max + 2).saturating_sub(buf.len()) as u64;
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
                    let body = line.strip_suffix(b"\n").unwrap_or(&line);
                    let body = body.strip_suffix(b"\r").unwrap_or(body);
                    if body.len() > max {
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

    pub(crate) async fn write_text(&mut self, s: String) -> Result<(), LinkError> {
        match self {
            Link::Ws(ws) => ws.send(Ws::text(s)).await.map_err(io),
            Link::Lines { w, .. } => {
                w.write_all(s.as_bytes()).await.map_err(io)?;
                w.flush().await.map_err(io)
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
