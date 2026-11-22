//! The encryption of Philips' CoAP payloads (ported from `aioairctrl`).
//!
//! A frame is `counter + ciphertext + digest`, all uppercase hex:
//! - `counter`: 8 hex digits, the 32-bit counter agreed on at sync and
//!   incremented before each frame the client sends;
//! - `ciphertext`: the JSON payload, AES-128-CBC with PKCS#7 padding, under a
//!   key and IV derived from the counter alone (see [`key_and_iv`]);
//! - `digest`: SHA-256 of `counter + ciphertext`, 64 hex digits.
//!
//! There is no secret per device: the "encryption" only obfuscates, and the
//! digest only detects corruption.

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use md5::{Digest, Md5};
use sha2::Sha256;

/// Mixed into every key; the same for every device.
const SECRET: &str = "JiangPan";

const COUNTER_LEN: usize = 8;
const DIGEST_LEN: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("the frame is too short")]
    TooShort,

    #[error("the frame's digest doesn't match (corrupted)")]
    Digest,

    #[error("the frame isn't hex")]
    Hex,

    #[error("the frame doesn't decrypt")]
    Padding,

    #[error("the payload isn't UTF-8")]
    Utf8,
}

/// The counter as it appears in frames.
pub fn format_counter(counter: u32) -> String {
    format!("{counter:08X}")
}

/// Parses a counter: the device's answer to a sync, or a frame's first
/// 8 hex digits.
pub fn parse_counter(text: &str) -> Result<u32, FrameError> {
    let text = text.trim();
    if text.len() != COUNTER_LEN {
        return Err(FrameError::Hex);
    }
    u32::from_str_radix(text, 16).map_err(|_| FrameError::Hex)
}

/// The AES key and IV for `counter`: the two halves of
/// `MD5(SECRET + counter)` as uppercase hex, used as ASCII bytes (not
/// decoded).
pub fn key_and_iv(counter: &str) -> ([u8; 16], [u8; 16]) {
    let hash = hex::encode_upper(Md5::digest(format!("{SECRET}{counter}").as_bytes()));
    let (key, iv) = hash.as_bytes().split_at(16);
    (
        key.try_into().expect("MD5 is 32 hex digits"),
        iv.try_into().expect("MD5 is 32 hex digits"),
    )
}

fn digest(counter: &str, ciphertext: &str) -> String {
    hex::encode_upper(Sha256::digest(format!("{counter}{ciphertext}").as_bytes()))
}

/// Encrypts `payload` as a frame under `counter`.
pub fn encrypt(counter: u32, payload: &str) -> String {
    let counter = format_counter(counter);
    let (key, iv) = key_and_iv(&counter);
    let ciphertext = cbc::Encryptor::<Aes128>::new(&key.into(), &iv.into())
        .encrypt_padded_vec::<Pkcs7>(payload.as_bytes());
    let ciphertext = hex::encode_upper(ciphertext);
    let digest = digest(&counter, &ciphertext);
    format!("{counter}{ciphertext}{digest}")
}

/// Checks and decrypts a frame, with the counter it carries.
pub fn decrypt(frame: &str) -> Result<String, FrameError> {
    let frame = frame.trim();
    if frame.len() < COUNTER_LEN + DIGEST_LEN || !frame.is_ascii() {
        return Err(FrameError::TooShort);
    }
    let (counter, rest) = frame.split_at(COUNTER_LEN);
    let (ciphertext, digest_hex) = rest.split_at(rest.len() - DIGEST_LEN);
    if !digest(counter, ciphertext).eq_ignore_ascii_case(digest_hex) {
        return Err(FrameError::Digest);
    }

    let ciphertext = hex::decode(ciphertext).map_err(|_| FrameError::Hex)?;
    let (key, iv) = key_and_iv(counter);
    let plaintext = cbc::Decryptor::<Aes128>::new(&key.into(), &iv.into())
        .decrypt_padded_vec::<Pkcs7>(&ciphertext)
        .map_err(|_| FrameError::Padding)?;
    String::from_utf8(plaintext).map_err(|_| FrameError::Utf8)
}

/// 8 random uppercase hex digits, for a sync request.
pub fn sync_token() -> String {
    format_counter(super::random_u32())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    // Computed with coreutils' md5sum and sha256sum and OpenSSL's
    // `enc -aes-128-cbc`, independently of this code.
    const COUNTER: u32 = 0x29E4_F0A1;
    const PAYLOAD: &str =
        r#"{"state":{"desired":{"CommandType":"app","DeviceId":"","EnduserId":"","D03102":1}}}"#;
    const CIPHERTEXT: &str = "449242D77967E0D1FC7316D5DCB21F5E1B9932CC7CB411983AA67F7DD7F74D7D\
                              D99A2C83EF6B32D830D82F390E0A6ACE3F2A84145BF0405B6436D750B3502FAD\
                              7CD9FB990F1608253B29EED418BD8FD076A5040619A89D48790346DF8190DE7C";
    const DIGEST: &str = "4BC1BCF5F1DDEE58A3E6EDFF378A66D583E84D0829667C4904EAAC57E5AB305F";

    fn frame() -> String {
        format!("29E4F0A1{CIPHERTEXT}{DIGEST}")
    }

    #[test]
    fn keys_are_derived_from_the_counter() {
        assert_eq!(
            key_and_iv("29E4F0A1"),
            (*b"8BD49137614FC486", *b"F1B98596EBD2E7AD")
        );
    }

    #[test]
    fn encrypts_like_the_reference() {
        assert_eq!(encrypt(COUNTER, PAYLOAD), frame());
    }

    #[test]
    fn decrypts_the_reference() {
        assert_eq!(decrypt(&frame()).as_deref(), Ok(PAYLOAD));
    }

    #[test]
    fn corrupted_frames_are_rejected() {
        let mut corrupted = frame().into_bytes();
        corrupted[20] = if corrupted[20] == b'A' { b'B' } else { b'A' };
        let corrupted = String::from_utf8(corrupted).unwrap();
        assert_eq!(decrypt(&corrupted), Err(FrameError::Digest));

        assert_eq!(decrypt("29E4F0A1"), Err(FrameError::TooShort));
        let empty = format!("29E4F0A1{}", digest("29E4F0A1", ""));
        assert_eq!(decrypt(&empty), Err(FrameError::Padding));
    }

    #[test]
    fn counters_are_8_hex_digits() {
        assert_eq!(format_counter(0xA), "0000000A");
        assert_eq!(parse_counter("0000000A\n"), Ok(0xA));
        assert_eq!(parse_counter("FFFFFFFF"), Ok(u32::MAX));
        assert_eq!(parse_counter("123"), Err(FrameError::Hex));
        assert_eq!(parse_counter("XYZXYZXY"), Err(FrameError::Hex));
        assert_eq!(sync_token().len(), 8);
    }

    proptest! {
        #[test]
        fn frames_round_trip(counter: u32, payload in "\\PC{0,200}") {
            prop_assert_eq!(decrypt(&encrypt(counter, &payload)), Ok(payload));
        }
    }
}
