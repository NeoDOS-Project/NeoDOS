//! Hash, Ed25519 and hex helpers shared by packages, indexes and bundles.

use alloc::string::String;
use alloc::vec::Vec;

pub const SHA256_LEN: usize = 32;
pub const PUBLIC_KEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;
pub const SEED_LEN: usize = 32;

pub fn crc32(data: &[u8]) -> u32 {
    libnlt::crc32(data)
}

pub fn sha256(data: &[u8]) -> [u8; SHA256_LEN] {
    libcrypto::Sha256::digest(data)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    use core::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

pub fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn decode_key_hex(text: &str) -> Option<[u8; PUBLIC_KEY_LEN]> {
    let bytes = hex_decode(text)?;
    if bytes.len() != PUBLIC_KEY_LEN {
        return None;
    }
    let mut key = [0u8; PUBLIC_KEY_LEN];
    key.copy_from_slice(&bytes);
    Some(key)
}

/// Stable key id: CRC32 of the raw Ed25519 public key.
pub fn key_id(public_key: &[u8; PUBLIC_KEY_LEN]) -> u32 {
    crc32(public_key)
}

pub fn ed25519_verify(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    libcrypto::ed25519::verify(public_key, message, signature)
}

pub fn ed25519_sign(seed: &[u8; SEED_LEN], message: &[u8], out: &mut [u8; SIGNATURE_LEN]) -> bool {
    libcrypto::ed25519::sign(seed, message, out)
}

pub fn public_from_seed(seed: &[u8; SEED_LEN]) -> Option<[u8; PUBLIC_KEY_LEN]> {
    libcrypto::ed25519::public_from_seed(seed)
}
