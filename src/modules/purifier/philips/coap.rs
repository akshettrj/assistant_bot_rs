//! The subset of CoAP (RFC 7252, with Observe from RFC 7641) the purifiers
//! speak: requests and responses with a token, Uri-Path, Observe and
//! Max-Age options, and a payload.

/// The options used here, by number.
pub mod option {
    pub const OBSERVE: u16 = 6;
    pub const URI_PATH: u16 = 11;
    pub const MAX_AGE: u16 = 14;
}

/// Method and response codes, as `class << 5 | detail`.
pub mod code {
    pub const EMPTY: u8 = 0;
    pub const GET: u8 = 1;
    pub const POST: u8 = 2;
    pub const CONTENT: u8 = 2 << 5 | 5;
}

const VERSION: u8 = 1;
const PAYLOAD_MARKER: u8 = 0xFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Confirmable,
    NonConfirmable,
    Acknowledgement,
    Reset,
}

impl Kind {
    fn bits(self) -> u8 {
        match self {
            Self::Confirmable => 0,
            Self::NonConfirmable => 1,
            Self::Acknowledgement => 2,
            Self::Reset => 3,
        }
    }

    fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0 => Self::Confirmable,
            1 => Self::NonConfirmable,
            2 => Self::Acknowledgement,
            _ => Self::Reset,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CoapError {
    #[error("the message is truncated")]
    Truncated,

    #[error("unsupported CoAP version {0}")]
    Version(u8),

    #[error("malformed message: {0}")]
    Malformed(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: Kind,
    pub code: u8,
    pub id: u16,
    /// Up to 8 bytes.
    pub token: Vec<u8>,
    /// By number; repeated options (Uri-Path) keep their order.
    pub options: Vec<(u16, Vec<u8>)>,
    pub payload: Vec<u8>,
}

impl Message {
    /// A non-confirmable request for `path` (e.g. `/sys/dev/status`).
    pub fn request(code: u8, id: u16, token: Vec<u8>, path: &str) -> Self {
        let options = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| (option::URI_PATH, segment.as_bytes().to_vec()))
            .collect();
        Self {
            kind: Kind::NonConfirmable,
            code,
            id,
            token,
            options,
            payload: Vec::new(),
        }
    }

    /// The empty acknowledgement of the confirmable message `id`.
    pub fn ack(id: u16) -> Self {
        Self {
            kind: Kind::Acknowledgement,
            code: code::EMPTY,
            id,
            token: Vec::new(),
            options: Vec::new(),
            payload: Vec::new(),
        }
    }

    pub fn with_payload(mut self, payload: impl Into<Vec<u8>>) -> Self {
        self.payload = payload.into();
        self
    }

    pub fn with_uint(mut self, number: u16, value: u32) -> Self {
        self.options.push((number, encode_uint(value)));
        self
    }

    pub fn uint(&self, number: u16) -> Option<u32> {
        self.options
            .iter()
            .find(|(option, _)| *option == number)
            .map(|(_, value)| decode_uint(value))
    }

    /// The request's path, from its Uri-Path options.
    pub fn path(&self) -> String {
        self.options
            .iter()
            .filter(|(option, _)| *option == option::URI_PATH)
            .map(|(_, segment)| format!("/{}", String::from_utf8_lossy(segment)))
            .collect()
    }

    pub fn encode(&self) -> Vec<u8> {
        let token_len = self.token.len().min(8);
        let mut bytes = vec![
            VERSION << 6 | self.kind.bits() << 4 | token_len as u8,
            self.code,
        ];
        bytes.extend_from_slice(&self.id.to_be_bytes());
        bytes.extend_from_slice(&self.token[..token_len]);

        // Options go in order of their numbers, as deltas; the sort is
        // stable, so repeated options keep their order.
        let mut options: Vec<_> = self.options.iter().collect();
        options.sort_by_key(|(number, _)| *number);
        let mut previous = 0;
        for (number, value) in options {
            let (delta, delta_ext) = nibble(number - previous);
            let (length, length_ext) = nibble(value.len() as u16);
            bytes.push(delta << 4 | length);
            bytes.extend(delta_ext);
            bytes.extend(length_ext);
            bytes.extend_from_slice(value);
            previous = *number;
        }

        if !self.payload.is_empty() {
            bytes.push(PAYLOAD_MARKER);
            bytes.extend_from_slice(&self.payload);
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, CoapError> {
        let mut reader = Reader(bytes);
        let [first, code] = reader.take::<2>()?;
        let id = u16::from_be_bytes(reader.take::<2>()?);
        if first >> 6 != VERSION {
            return Err(CoapError::Version(first >> 6));
        }
        let token_len = usize::from(first & 0x0F);
        if token_len > 8 {
            return Err(CoapError::Malformed("token longer than 8 bytes"));
        }
        let token = reader.slice(token_len)?.to_vec();

        let mut options = Vec::new();
        let mut number: u16 = 0;
        let mut payload = Vec::new();
        while let Some(byte) = reader.byte() {
            if byte == PAYLOAD_MARKER {
                if reader.0.is_empty() {
                    return Err(CoapError::Malformed("payload marker without payload"));
                }
                payload = reader.0.to_vec();
                break;
            }
            let delta = reader.extended(byte >> 4)?;
            let length = reader.extended(byte & 0x0F)?;
            number = number
                .checked_add(delta)
                .ok_or(CoapError::Malformed("option number overflow"))?;
            options.push((number, reader.slice(usize::from(length))?.to_vec()));
        }

        Ok(Self {
            kind: Kind::from_bits(first >> 4),
            code,
            id,
            token,
            options,
            payload,
        })
    }
}

/// A delta or length as its 4-bit nibble and its extended bytes.
fn nibble(value: u16) -> (u8, Vec<u8>) {
    match value {
        0..=12 => (value as u8, Vec::new()),
        13..=268 => (13, vec![(value - 13) as u8]),
        _ => (14, (value - 269).to_be_bytes().to_vec()),
    }
}

/// An unsigned option value: big-endian, without leading zeros.
fn encode_uint(value: u32) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(4);
    bytes[first..].to_vec()
}

fn decode_uint(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .take(4)
        .fold(0, |value, byte| value << 8 | u32::from(*byte))
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }

    fn slice(&mut self, len: usize) -> Result<&[u8], CoapError> {
        if self.0.len() < len {
            return Err(CoapError::Truncated);
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], CoapError> {
        Ok(self.slice(N)?.try_into().expect("sliced to N"))
    }

    /// A delta or length from its nibble and extended bytes.
    fn extended(&mut self, nibble: u8) -> Result<u16, CoapError> {
        match nibble {
            0..=12 => Ok(u16::from(nibble)),
            13 => Ok(u16::from(self.take::<1>()?[0]) + 13),
            14 => u16::from_be_bytes(self.take::<2>()?)
                .checked_add(269)
                .ok_or(CoapError::Malformed("option too large")),
            _ => Err(CoapError::Malformed("reserved option nibble")),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn encodes_an_observe_request() {
        let request = Message::request(code::GET, 0x1234, vec![0xAB, 0xCD], "/sys/dev/status")
            .with_uint(option::OBSERVE, 0);
        assert_eq!(
            request.encode(),
            [
                [0x52, 0x01, 0x12, 0x34, 0xAB, 0xCD].as_slice(),
                // Observe (6), empty: the value 0 has no bytes.
                &[0x60],
                // Uri-Path (delta 5) "sys", "dev", "status".
                &[0x53, b's', b'y', b's'],
                &[0x03, b'd', b'e', b'v'],
                &[0x06, b's', b't', b'a', b't', b'u', b's'],
            ]
            .concat()
        );
    }

    #[test]
    fn decodes_a_notification() {
        // NON 2.05, id 7, token 01 02, Observe 3, Max-Age 60, payload "hi".
        let bytes = [
            0x52, 0x45, 0x00, 0x07, 0x01, 0x02, 0x61, 0x03, 0x81, 0x3C, 0xFF, b'h', b'i',
        ];
        let message = Message::decode(&bytes).unwrap();
        assert_eq!(message.kind, Kind::NonConfirmable);
        assert_eq!(message.code, code::CONTENT);
        assert_eq!(message.id, 7);
        assert_eq!(message.token, [1, 2]);
        assert_eq!(message.uint(option::OBSERVE), Some(3));
        assert_eq!(message.uint(option::MAX_AGE), Some(60));
        assert_eq!(message.payload, b"hi");
    }

    #[test]
    fn long_options_use_extended_lengths() {
        let path = format!("/{}/{}", "a".repeat(20), "b".repeat(300));
        let request = Message::request(code::POST, 1, vec![], &path);
        let decoded = Message::decode(&request.encode()).unwrap();
        assert_eq!(decoded.path(), path);
    }

    #[test]
    fn malformed_messages_are_rejected() {
        assert_eq!(Message::decode(&[0x50, 0x01]), Err(CoapError::Truncated));
        assert_eq!(
            Message::decode(&[0x90, 0x01, 0, 0]),
            Err(CoapError::Version(2))
        );
        assert!(Message::decode(&[0x59, 0x01, 0, 0]).is_err(), "token of 9");
        assert!(Message::decode(&[0x50, 0x01, 0, 0, 0xFF]).is_err());
        assert!(Message::decode(&[0x50, 0x01, 0, 0, 0xF0]).is_err());
    }

    #[test]
    fn acks_are_empty() {
        assert_eq!(Message::ack(0x0102).encode(), [0x60, 0x00, 0x01, 0x02]);
    }

    fn message() -> impl Strategy<Value = Message> {
        (
            prop_oneof![
                Just(Kind::Confirmable),
                Just(Kind::NonConfirmable),
                Just(Kind::Acknowledgement),
                Just(Kind::Reset),
            ],
            any::<u8>(),
            any::<u16>(),
            prop::collection::vec(any::<u8>(), 0..=8),
            prop::collection::vec(
                (0u16..2000, prop::collection::vec(any::<u8>(), 0..300)),
                0..5,
            ),
            prop::collection::vec(any::<u8>(), 0..100),
        )
            .prop_map(|(kind, code, id, token, mut options, payload)| {
                options.sort_by_key(|(number, _)| *number);
                Message {
                    kind,
                    code,
                    id,
                    token,
                    options,
                    payload,
                }
            })
    }

    proptest! {
        #[test]
        fn messages_round_trip(message in message()) {
            prop_assert_eq!(Message::decode(&message.encode()), Ok(message));
        }
    }
}
