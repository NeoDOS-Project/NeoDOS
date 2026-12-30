//! Shared 78-byte Ed25519 signature block used by NXP, NXI and NXB1.

use crate::crypto::{ed25519_sign, key_id, public_from_seed, PUBLIC_KEY_LEN, SIGNATURE_LEN};
use crate::error::Error;
use crate::trust::TrustStore;

pub const BLOCK_SIZE: usize = 78;

fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

fn wr_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Write the signature block at `out[sig_off..sig_off + 78]` after signing
/// `out[..sig_off]`.
pub fn write_signature_block(
    out: &mut [u8],
    sig_off: usize,
    seed: &[u8; 32],
) -> Result<[u8; PUBLIC_KEY_LEN], Error> {
    if sig_off
        .checked_add(BLOCK_SIZE)
        .map_or(true, |e| e > out.len())
    {
        return Err(Error::BufferTooSmall);
    }
    let pk = public_from_seed(seed).ok_or(Error::BadSignature)?;
    let kid = key_id(&pk);
    let (signed, rest) = out.split_at_mut(sig_off);
    let mut sig = [0u8; SIGNATURE_LEN];
    if !ed25519_sign(seed, signed, &mut sig) {
        return Err(Error::BadSignature);
    }
    let block = &mut rest[..BLOCK_SIZE];
    block.fill(0);
    wr_u32(block, 0, BLOCK_SIZE as u32);
    wr_u16(block, 4, 0);
    wr_u32(block, 6, kid);
    wr_u32(block, 10, 14);
    block[14..78].copy_from_slice(&sig);
    Ok(pk)
}

/// Parse a signature block at `data[sig_off..sig_off + 78]`.
pub fn parse_signature_block(
    data: &[u8],
    sig_off: usize,
) -> Result<(u32, &[u8; SIGNATURE_LEN]), Error> {
    let end = sig_off
        .checked_add(BLOCK_SIZE)
        .ok_or(Error::BadSignatureBlock)?;
    if end > data.len() {
        return Err(Error::BadSignatureBlock);
    }
    let block = &data[sig_off..end];
    if rd_u32(block, 0) != Some(BLOCK_SIZE as u32) {
        return Err(Error::BadSignatureBlock);
    }
    if rd_u16(block, 4) != Some(0) {
        return Err(Error::BadSignatureBlock);
    }
    let kid = rd_u32(block, 6).ok_or(Error::BadSignatureBlock)?;
    let inner_off = rd_u32(block, 10).ok_or(Error::BadSignatureBlock)? as usize;
    if inner_off != 14 {
        return Err(Error::BadSignatureBlock);
    }
    let sig: &[u8; SIGNATURE_LEN] = block[14..78]
        .try_into()
        .map_err(|_| Error::BadSignatureBlock)?;
    Ok((kid, sig))
}

/// Verify the signature block at `sig_off` over `data[..sig_off]`.
pub fn verify_signature_block(
    data: &[u8],
    sig_off: usize,
    trust: &TrustStore,
) -> Result<u32, Error> {
    if sig_off > data.len() || sig_off.checked_add(BLOCK_SIZE) != Some(data.len()) {
        return Err(Error::BadSignatureBlock);
    }
    let (kid, sig) = parse_signature_block(data, sig_off)?;
    trust.verify(kid, &data[..sig_off], sig)?;
    Ok(kid)
}
