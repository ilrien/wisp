//! Bounded incremental framing and deterministic plugin-side dispatch.
use crate::{
    decode_frame, Frame, FrameError, FrameKind, Payload, RpcError, MAX_FRAME_BYTES,
    PROTOCOL_VERSION,
};

/// Fixed v0 per-call decoded success-output cap. Error markers are separately 1 KiB.
pub const MAX_CALL_OUTPUT_BYTES: usize = 64 * 1024;

/// One line buffered, no hidden output queue; caller drains frames one at a time.
/// Any framing error poisons this decoder. A fresh connection needs a new decoder.
#[derive(Default, Debug)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
    failed: bool,
}
impl FrameDecoder {
    /// Feed until one frame completes or input ends. Returns bytes consumed and
    /// at most one frame; re-submit the unconsumed suffix (including on coalescing).
    pub fn feed(&mut self, input: &[u8]) -> Result<(usize, Option<Frame>), FrameError> {
        if self.failed {
            return Err(FrameError::Closed);
        }
        for (index, &byte) in input.iter().enumerate() {
            // Reserve one byte for LF; reject an unterminated cap-sized prefix.
            if self.buffer.len() >= MAX_FRAME_BYTES as usize - 1 && byte != b'\n' {
                self.failed = true;
                self.buffer.clear();
                return Err(FrameError::Oversize(MAX_FRAME_BYTES as usize));
            }
            if self.buffer.len() == self.buffer.capacity() {
                let next = (self.buffer.capacity().max(128) * 2).min(MAX_FRAME_BYTES as usize);
                self.buffer.reserve_exact(next - self.buffer.len());
            }
            self.buffer.push(byte);
            if byte == b'\n' {
                let frame = decode_frame(&self.buffer);
                self.buffer.clear();
                match frame {
                    Ok(frame) => return Ok((index + 1, Some(frame))),
                    Err(error) => {
                        self.failed = true;
                        return Err(error);
                    }
                }
            }
        }
        Ok((input.len(), None))
    }
    /// EOF is terminal, including a clean EOF. A partial last line is malformed.
    pub fn finish(&mut self) -> Result<(), FrameError> {
        if self.failed {
            return Err(FrameError::Closed);
        }
        self.failed = true;
        if self.buffer.is_empty() {
            Ok(())
        } else {
            self.buffer.clear();
            Err(FrameError::Malformed)
        }
    }
    /// Buffered input length, always below the wire cap between calls.
    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
    }
}

/// Checked accounting primitive for one call's output; overflow is sticky and
/// never wraps or silently truncates. Supervision must stop output after failure.
#[derive(Debug, Default)]
pub struct CallOutputBudget {
    used: usize,
    failed: bool,
}
impl CallOutputBudget {
    pub fn charge(&mut self, bytes: usize) -> Result<(), RpcError> {
        if self.failed || bytes > MAX_CALL_OUTPUT_BYTES - self.used {
            self.failed = true;
            return Err(RpcError::call_output_limit());
        }
        self.used += bytes;
        Ok(())
    }
    pub fn used(&self) -> usize {
        self.used
    }
}

/// Plugin-side ordering state. Host timeouts/process ownership are EVE-16;
/// this type performs no I/O and does not promise to preempt application code.
#[derive(Debug, Default)]
pub struct PluginProtocol {
    ready: bool,
    closed: bool,
}
impl PluginProtocol {
    /// Respond immediately to unsupported requests without invoking the handler.
    /// Known notifications are advisory at v0, ignored without a response. No
    /// calls are accepted before handshake or after a protocol violation.
    pub fn receive<F>(
        &mut self,
        frame: &Frame,
        supported: &[&str],
        handler: F,
    ) -> Result<Option<Frame>, FrameError>
    where
        F: FnOnce(&str, &[u8]) -> Result<Vec<u8>, RpcError>,
    {
        if self.closed {
            return Err(FrameError::Closed);
        }
        // Revalidate public fields and the encoded byte cap before dispatch.
        if let Err(error) = crate::encode_frame(frame) {
            self.closed = true;
            return Err(error);
        }
        match &frame.payload {
            Payload::Handshake { id, protocol }
                if frame.kind == FrameKind::HandshakeRequest && !self.ready =>
            {
                // Build the response first: an unknown protocol makes
                // `Frame::new` fail with `VersionMismatch`, and the
                // connection must not be left claiming readiness for a
                // handshake it never completed.
                let reply = Frame::new(
                    FrameKind::HandshakeResponse,
                    Payload::Handshake {
                        id: id.clone(),
                        protocol: protocol.clone(),
                    },
                )?;
                self.ready = true;
                Ok(Some(reply))
            }
            Payload::Call { id, method, params } if self.ready => {
                let outcome = if !supported.contains(&method.as_str()) {
                    Err(RpcError::unknown_method())
                } else {
                    match handler(method, params) {
                        Ok(bytes) => CallOutputBudget::default()
                            .charge(bytes.len())
                            .map(|()| bytes),
                        Err(error) => Err(error),
                    }
                };
                let reply = Frame::new(
                    FrameKind::Response,
                    Payload::Result {
                        id: id.clone(),
                        outcome,
                    },
                );
                match reply {
                    Ok(reply) => Ok(Some(reply)),
                    // Bad handler output must still settle the correlated call.
                    Err(_) => Ok(Some(Frame::new(
                        FrameKind::Response,
                        Payload::Result {
                            id: id.clone(),
                            outcome: Err(RpcError::invalid_handler_output()),
                        },
                    )?)),
                }
            }
            Payload::Event { .. } if self.ready => Ok(None),
            _ => {
                self.closed = true;
                Err(FrameError::InvalidValue("handshake_order"))
            }
        }
    }
}

/// Host-side handshake correlation check. Calls may begin only after success.
/// A mismatch is terminal; no retries on this connection.
#[derive(Debug)]
pub struct HostHandshake {
    id: String,
    state: u8,
}
impl HostHandshake {
    pub fn begin(id: &str) -> Result<(Self, Frame), FrameError> {
        let request = Frame::new(
            FrameKind::HandshakeRequest,
            Payload::Handshake {
                id: id.into(),
                protocol: PROTOCOL_VERSION.into(),
            },
        )?;
        Ok((
            Self {
                id: id.into(),
                state: 0,
            },
            request,
        ))
    }
    pub fn accept(&mut self, frame: &Frame) -> Result<(), FrameError> {
        if self.state != 0 {
            return Err(FrameError::Closed);
        }
        self.state = 2;
        crate::encode_frame(frame)?;
        if frame.kind == FrameKind::HandshakeResponse {
            if let Payload::Handshake { id, .. } = &frame.payload {
                if id == &self.id {
                    self.state = 1;
                    return Ok(());
                }
            }
        }
        Err(FrameError::InvalidValue("handshake_response"))
    }
    pub fn ready(&self) -> bool {
        self.state == 1
    }
}
