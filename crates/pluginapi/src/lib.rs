//! Wisp plugin API: public contract spoken by subprocess plugins (protocol v0).

/// Wire-protocol version negotiated at handshake.
///
/// v0 (`"0.1.0"`) is the original label; v1 (`"1.0.0"`) is the same
/// framing declared stable (see `docs/design/compat-matrix-v0.md`).
/// The host offers v0 and accepts either label in replies; anything
/// else fails the handshake fast with `VersionMismatch`.
pub const PROTOCOL_V0: &str = "0.1.0";
pub const PROTOCOL_V1: &str = "1.0.0";

/// Default spoken version: v0, understood by every v1 reader.
pub const PROTOCOL_VERSION: &str = PROTOCOL_V0;

/// Maximum frame size in bytes baked into protocol v0 (byte caps precede M6).
pub const MAX_FRAME_BYTES: u32 = 1 << 20;

pub mod approval;
pub mod framing;
mod json;
pub use framing::{decode_frame, encode_frame, Frame, FrameError, FrameKind, Payload, RpcError};
pub mod registry;
pub mod transport;
pub use transport::{
    CallOutputBudget, FrameDecoder, HostHandshake, PluginProtocol, MAX_CALL_OUTPUT_BYTES,
};

#[cfg(test)]
mod tests {
    #[test]
    fn protocol_version_is_semver_like() {
        assert_eq!(super::PROTOCOL_VERSION.split('.').count(), 3);
    }

    #[test]
    fn frame_cap_is_exact_protocol_v0_value() {
        assert_eq!(super::MAX_FRAME_BYTES, 1_048_576);
    }
}
