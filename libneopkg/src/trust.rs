//! Trust store: Ed25519 public keys by id plus revocation list.

use alloc::vec::Vec;

use crate::crypto::{hex_encode, key_id, PUBLIC_KEY_LEN, SIGNATURE_LEN};
use crate::error::Error;

/// Keys and revocation state used to authenticate signatures.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    keys: Vec<(u32, [u8; PUBLIC_KEY_LEN])>,
    revoked: Vec<u32>,
    pub allow_unsigned: bool,
}

impl TrustStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_allow_unsigned(mut self, allow: bool) -> Self {
        self.allow_unsigned = allow;
        self
    }

    pub fn add_key(&mut self, public_key: [u8; PUBLIC_KEY_LEN]) -> u32 {
        let id = key_id(&public_key);
        if let Some(slot) = self.keys.iter_mut().find(|(kid, _)| *kid == id) {
            slot.1 = public_key;
        } else {
            self.keys.push((id, public_key));
        }
        id
    }

    pub fn remove_key(&mut self, id: u32) -> bool {
        let before = self.keys.len();
        self.keys.retain(|(kid, _)| *kid != id);
        self.keys.len() != before
    }

    pub fn revoke(&mut self, id: u32) {
        if !self.revoked.contains(&id) {
            self.revoked.push(id);
        }
    }

    pub fn is_revoked(&self, id: u32) -> bool {
        self.revoked.contains(&id)
    }

    pub fn keys(&self) -> &[(u32, [u8; PUBLIC_KEY_LEN])] {
        &self.keys
    }

    pub fn revoked(&self) -> &[u32] {
        &self.revoked
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn fingerprint_hex(public_key: &[u8; PUBLIC_KEY_LEN]) -> alloc::string::String {
        hex_encode(public_key)
    }

    /// Verify a signature with the key selected by `id`.
    pub fn verify(
        &self,
        id: u32,
        message: &[u8],
        signature: &[u8; SIGNATURE_LEN],
    ) -> Result<(), Error> {
        if self.is_revoked(id) {
            return Err(Error::RevokedKey);
        }
        let Some((_, key)) = self.keys.iter().find(|(kid, _)| *kid == id) else {
            return Err(Error::UntrustedKey);
        };
        if crate::crypto::ed25519_verify(key, message, signature) {
            Ok(())
        } else {
            Err(Error::BadSignature)
        }
    }

    /// Parse a list of 64-hex-char public keys.
    pub fn from_hex_list<const N: usize>(hex_keys: &[&str; N]) -> Self {
        let mut store = Self::new();
        for text in hex_keys {
            if let Some(key) = crate::crypto::decode_key_hex(text) {
                store.add_key(key);
            }
        }
        store
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{ed25519_sign, public_from_seed};

    #[test]
    fn verify_roundtrip_and_rejection() {
        let seed = [3u8; 32];
        let pk = public_from_seed(&seed).unwrap();
        let mut msg = *b"package bytes";
        let mut sig = [0u8; SIGNATURE_LEN];
        assert!(ed25519_sign(&seed, &msg, &mut sig));
        let mut store = TrustStore::new();
        let id = store.add_key(pk);
        assert!(store.verify(id, &msg, &sig).is_ok());
        msg[0] ^= 1;
        assert_eq!(store.verify(id, &msg, &sig), Err(Error::BadSignature));
        store.revoke(id);
        assert_eq!(store.verify(id, &msg, &sig), Err(Error::RevokedKey));
        let other = TrustStore::new();
        assert_eq!(other.verify(id, &msg, &sig), Err(Error::UntrustedKey));
    }
}
