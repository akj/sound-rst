//! The frames a server sends on one connection, as one deflate stream: a
//! frame is compressed against the frames before it, which it mostly
//! repeats. A frame alone would shrink far less.
//!
//! Each frame ends with a flush, so the client reads it whole as soon as it
//! comes. The four bytes that every flush ends with are not sent, as in the
//! WebSocket's own compression (RFC 7692), which our library does not have.
//!
//! A stream belongs to one connection: it holds only what that client was
//! sent, so the size of a frame tells nothing of another player's game. The
//! lobby's messages, which hold what other people typed, stay out of it.

use std::io::Write;

use flate2::write::DeflateEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};

use super::MAX_FRAME_BYTES;
use crate::Invalid;

/// What a flush ends with: an empty block.
const FLUSH_END: [u8; 4] = [0, 0, 0xff, 0xff];

/// Room made for what is decompressed, and made again when it is full.
const CHUNK: usize = 4096;

/// The server's end of a connection's stream. It takes about 400 KB.
pub struct Deflater(DeflateEncoder<Vec<u8>>);

impl Default for Deflater {
    fn default() -> Deflater {
        Deflater(DeflateEncoder::new(Vec::new(), Compression::default()))
    }
}

impl Deflater {
    /// An encoded frame ([`encode_frame`](super::encode_frame)) as it is
    /// sent. Every frame made must be sent, in order.
    pub fn deflate(&mut self, frame: &[u8]) -> Result<Vec<u8>, Invalid> {
        self.0
            .write_all(frame)
            .and_then(|()| self.0.flush())
            .map_err(|e| Invalid(format!("cannot compress: {e}")))?;
        let mut sent = std::mem::take(self.0.get_mut());
        if !sent.ends_with(&FLUSH_END) {
            return Err(Invalid("the compressed frame has no end".into()));
        }
        sent.truncate(sent.len().saturating_sub(FLUSH_END.len()));
        Ok(sent)
    }
}

/// The client's end of a connection's stream. It reads bytes from a
/// stranger: a frame that would be larger than [`MAX_FRAME_BYTES`]
/// is refused while it is decompressed. The stream cannot go on after a
/// frame is refused: the connection must end.
pub struct Inflater(Box<Decompress>);

impl Default for Inflater {
    fn default() -> Inflater {
        Inflater(Box::new(Decompress::new(false)))
    }
}

impl Inflater {
    /// The encoded frame, from what was sent.
    pub fn inflate(&mut self, sent: &[u8]) -> Result<Vec<u8>, Invalid> {
        let mut out = Vec::new();
        for part in [sent, &FLUSH_END] {
            let mut rest = part;
            while !rest.is_empty() || out.len() == out.capacity() {
                out.reserve(CHUNK);
                let before = self.0.total_in();
                let status = self
                    .0
                    .decompress_vec(rest, &mut out, FlushDecompress::Sync)
                    .map_err(|e| Invalid(format!("cannot decompress: {e}")))?;
                rest = after(rest, self.0.total_in(), before);
                // There was room, so bytes left mean that it is stuck.
                if status == Status::StreamEnd || (status == Status::BufError && !rest.is_empty()) {
                    return Err(Invalid("the compressed stream ends".into()));
                }
                if out.len() > MAX_FRAME_BYTES {
                    return Err(Invalid("the frame is too long".into()));
                }
            }
        }
        Ok(out)
    }
}

/// What is left of `rest` when the stream has taken `now - before` bytes of
/// it.
fn after(rest: &[u8], now: u64, before: u64) -> &[u8] {
    let taken = usize::try_from(now.saturating_sub(before)).unwrap_or(usize::MAX);
    rest.get(taken..).unwrap_or_default()
}
