//! Ed25519 signatures (RFC 8032).
//!
//! Enabled with the `ed25519` feature, which pulls the self-contained
//! `no_std` [`ed25519-compact`] implementation. The NXE loader uses it to
//! verify the signature TLV of `.note.neodos`; host tooling (`nxesig`) uses
//! the same code to produce it, so signer and verifier cannot drift.
//!
//! Key material is a 32-byte secret **seed** (the RFC 8032 "private key").
//! Public keys are 32 bytes and signatures 64 bytes.
//!
//! [`ed25519-compact`]: https://crates.io/crates/ed25519-compact

use ed25519_compact::{KeyPair, PublicKey, Seed, Signature};

/// Size of an Ed25519 signature in bytes.
pub const SIGNATURE_SIZE: usize = 64;
/// Size of an Ed25519 public key in bytes.
pub const PUBLIC_KEY_SIZE: usize = 32;
/// Size of an Ed25519 secret seed in bytes.
pub const SEED_SIZE: usize = 32;

/// Derive the public key for a 32-byte secret seed.
pub fn public_from_seed(seed: &[u8; SEED_SIZE]) -> Option<[u8; PUBLIC_KEY_SIZE]> {
    let seed = Seed::from_slice(seed).ok()?;
    let kp = KeyPair::try_from_seed(seed).ok()?;
    let mut pk = [0u8; PUBLIC_KEY_SIZE];
    pk.copy_from_slice(&*kp.pk);
    Some(pk)
}

/// Sign `message` with a 32-byte secret seed, writing 64 bytes to `out`.
///
/// Ed25519 is deterministic: the same seed and message always produce the
/// same signature. Returns `false` for an invalid seed.
pub fn sign(seed: &[u8; SEED_SIZE], message: &[u8], out: &mut [u8; SIGNATURE_SIZE]) -> bool {
    let seed = match Seed::from_slice(seed) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let kp = match KeyPair::try_from_seed(seed) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let sig = kp.sk.sign(message, None);
    out.copy_from_slice(sig.as_ref());
    true
}

/// Verify an Ed25519 signature over `message`.
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_SIZE],
    message: &[u8],
    signature: &[u8; SIGNATURE_SIZE],
) -> bool {
    let pk = match PublicKey::from_slice(public_key) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let sig = match Signature::from_slice(signature) {
        Ok(s) => s,
        Err(_) => return false,
    };
    pk.verify(message, &sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        assert_eq!(s.len(), N * 2);
        let mut out = [0u8; N];
        for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
            let hi = (chunk[0] as char).to_digit(16).unwrap() as u8;
            let lo = (chunk[1] as char).to_digit(16).unwrap() as u8;
            out[i] = (hi << 4) | lo;
        }
        out
    }

    #[test]
    fn rfc8032_test_vector_1() {
        // RFC 8032 §7.1 TEST 1 (empty message).
        let seed: [u8; 32] =
            hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let expected_pk: [u8; 32] =
            hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        assert_eq!(public_from_seed(&seed).unwrap(), expected_pk);

        let mut sig = [0u8; SIGNATURE_SIZE];
        assert!(sign(&seed, b"", &mut sig));
        let expected_sig: [u8; 64] = hex(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        assert_eq!(sig, expected_sig);
        assert!(verify(&expected_pk, b"", &sig));
    }

    #[test]
    fn roundtrip_and_tamper() {
        let seed = [7u8; 32];
        let pk = public_from_seed(&seed).unwrap();
        let mut sig = [0u8; SIGNATURE_SIZE];
        assert!(sign(&seed, b"NXE bytes", &mut sig));
        assert!(verify(&pk, b"NXE bytes", &sig));
        assert!(!verify(&pk, b"NXE byteS", &sig));
        assert!(!verify(&pk, b"NXE bytes", &[0u8; SIGNATURE_SIZE]));
    }

    #[test]
    fn signature_is_deterministic() {
        let seed = [9u8; 32];
        let mut a = [0u8; SIGNATURE_SIZE];
        let mut b = [0u8; SIGNATURE_SIZE];
        assert!(sign(&seed, b"same input", &mut a));
        assert!(sign(&seed, b"same input", &mut b));
        assert_eq!(a, b);
    }
}
