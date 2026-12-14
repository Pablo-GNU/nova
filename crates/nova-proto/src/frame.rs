//! Binary stream frames (design nova-control §5.2), carried in WebSocket
//! binary messages. Layout, big endian:
//!
//! ```text
//! kind u8 | flags u8 | stream_id u32 | seq u32 | payload
//! ```
//!
//! The whole frame, header included, must be `<= max_frame_bytes`.

/// Header size in bytes.
pub const FRAME_HEADER_LEN: usize = 10;
/// Default `max_frame_bytes`; a device may declare less.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 4096;

const FLAG_LAST: u8 = 0x01;

/// What a frame carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// `0x01`: one codec frame.
    Audio,
    /// `0x02`: avatar package data.
    Blob,
    /// Any other kind byte. Receivers drop these; they cannot be encoded.
    Unknown(u8),
}

impl FrameKind {
    fn to_byte(self) -> u8 {
        match self {
            FrameKind::Audio => 0x01,
            FrameKind::Blob => 0x02,
            FrameKind::Unknown(b) => b,
        }
    }

    fn from_byte(b: u8) -> Self {
        match b {
            0x01 => FrameKind::Audio,
            0x02 => FrameKind::Blob,
            other => FrameKind::Unknown(other),
        }
    }
}

/// A decoded binary frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    /// Flag bit0 `LAST`: final frame of the stream. Other bits are reserved and ignored.
    pub last: bool,
    /// Allocated by core only.
    pub stream_id: u32,
    /// Per stream, from 0.
    pub seq: u32,
    pub payload: Vec<u8>,
}

/// Frame codec errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// Shorter than the 10-byte header.
    #[error("frame truncated: {len} bytes, header needs {FRAME_HEADER_LEN}")]
    Truncated { len: usize },
    /// Total length above `max_frame_bytes`.
    #[error("frame too large: {len} bytes, max {max}")]
    TooLarge { len: usize, max: usize },
    /// Tried to encode a frame of unknown kind.
    #[error("cannot encode unknown frame kind {0:#04x}")]
    UnknownKind(u8),
}

/// Encode a frame; the total length must be `<= max_frame_bytes`.
pub fn encode_binary_frame(f: &Frame, max_frame_bytes: usize) -> Result<Vec<u8>, FrameError> {
    if let FrameKind::Unknown(b) = f.kind {
        return Err(FrameError::UnknownKind(b));
    }
    let len = FRAME_HEADER_LEN.saturating_add(f.payload.len());
    if len > max_frame_bytes {
        return Err(FrameError::TooLarge {
            len,
            max: max_frame_bytes,
        });
    }
    let mut out = Vec::with_capacity(len);
    out.push(f.kind.to_byte());
    out.push(if f.last { FLAG_LAST } else { 0 });
    out.extend_from_slice(&f.stream_id.to_be_bytes());
    out.extend_from_slice(&f.seq.to_be_bytes());
    out.extend_from_slice(&f.payload);
    Ok(out)
}

/// Decode a frame; the total length must be `<= max_frame_bytes`. Unknown kinds
/// decode as [`FrameKind::Unknown`] so the receiver can drop and count them.
pub fn decode_binary_frame(b: &[u8], max_frame_bytes: usize) -> Result<Frame, FrameError> {
    if b.len() > max_frame_bytes {
        return Err(FrameError::TooLarge {
            len: b.len(),
            max: max_frame_bytes,
        });
    }
    if b.len() < FRAME_HEADER_LEN {
        return Err(FrameError::Truncated { len: b.len() });
    }
    let u32_at = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    Ok(Frame {
        kind: FrameKind::from_byte(b[0]),
        last: b[1] & FLAG_LAST != 0,
        stream_id: u32_at(2),
        seq: u32_at(6),
        payload: b[FRAME_HEADER_LEN..].to_vec(),
    })
}
