//! The wire format, as `include/protocol.h` in seatd defines it.
//!
//! Every message is a 4-byte header, `{u16 opcode, u16 size}` in the host's
//! byte order (both ends are C structs on the same machine), followed by
//! `size` bytes of payload. `int` fields are `i32`. Server opcodes are the
//! client opcodes with bit 15 set.

/// Longest device path the server accepts, counting the NUL.
pub(crate) const MAX_PATH_LEN: usize = 256;
/// Longest seat name the server sends, counting the NUL.
pub(crate) const MAX_SEAT_LEN: usize = 64;

pub(crate) const HEADER_LEN: usize = 4;

const SERVER: u16 = 1 << 15;

pub(crate) const CLIENT_OPEN_SEAT: u16 = 1;
pub(crate) const CLIENT_CLOSE_SEAT: u16 = 2;
pub(crate) const CLIENT_OPEN_DEVICE: u16 = 3;
pub(crate) const CLIENT_CLOSE_DEVICE: u16 = 4;
pub(crate) const CLIENT_DISABLE_SEAT: u16 = 5;
pub(crate) const CLIENT_SWITCH_SESSION: u16 = 6;
pub(crate) const CLIENT_PING: u16 = 7;

pub(crate) const SERVER_SEAT_OPENED: u16 = SERVER | 1;
pub(crate) const SERVER_SEAT_CLOSED: u16 = SERVER | 2;
pub(crate) const SERVER_DEVICE_OPENED: u16 = SERVER | 3;
pub(crate) const SERVER_DEVICE_CLOSED: u16 = SERVER | 4;
pub(crate) const SERVER_DISABLE_SEAT: u16 = SERVER | 5;
pub(crate) const SERVER_ENABLE_SEAT: u16 = SERVER | 6;
pub(crate) const SERVER_PONG: u16 = SERVER | 7;
pub(crate) const SERVER_SESSION_SWITCHED: u16 = SERVER | 8;
pub(crate) const SERVER_SEAT_DISABLED: u16 = SERVER | 9;
pub(crate) const SERVER_ERROR: u16 = SERVER | 0x7FFF;

/// A message header, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub opcode: u16,
    pub size: u16,
}

impl Header {
    /// Decodes the first four bytes of `bytes`, or `None` if fewer arrived.
    pub(crate) fn peek(bytes: &[u8]) -> Option<Self> {
        let head = bytes.get(..HEADER_LEN)?;
        Some(Self {
            opcode: u16::from_ne_bytes([head[0], head[1]]),
            size: u16::from_ne_bytes([head[2], head[3]]),
        })
    }

    pub(crate) fn encode(self) -> [u8; HEADER_LEN] {
        let [o0, o1] = self.opcode.to_ne_bytes();
        let [s0, s1] = self.size.to_ne_bytes();
        [o0, o1, s0, s1]
    }
}

/// A whole outgoing message: header plus payload.
pub(crate) fn message(opcode: u16, payload: &[u8]) -> Vec<u8> {
    let size = u16::try_from(payload.len()).expect("payload length is validated before encoding");
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&Header { opcode, size }.encode());
    out.extend_from_slice(payload);
    out
}

/// Reads a native-endian `i32` from the start of `bytes`.
pub(crate) fn read_i32(bytes: &[u8]) -> Option<i32> {
    let b = bytes.get(..4)?;
    Some(i32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
}

/// Reads a native-endian `u16` from the start of `bytes`.
pub(crate) fn read_u16(bytes: &[u8]) -> Option<u16> {
    let b = bytes.get(..2)?;
    Some(u16::from_ne_bytes([b[0], b[1]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips() {
        let h = Header {
            opcode: SERVER_DEVICE_OPENED,
            size: 4,
        };
        assert_eq!(Header::peek(&h.encode()), Some(h));
        assert_eq!(Header::peek(&[1, 2, 3]), None);
    }

    #[test]
    fn opcodes_match_protocol_h() {
        assert_eq!(SERVER_ERROR, 0x7FFF + (1 << 15));
        assert_eq!(SERVER_SEAT_DISABLED, 9 + (1 << 15));
        assert_eq!(CLIENT_PING, 7);
    }
}
