//! Envelope encryption for share bundles.
//!
//! A bundle is sealed with XChaCha20-Poly1305 under a 256-bit key derived from a fresh 128-bit
//! random seed. The seed never goes to the storage backend: it travels only inside the share link,
//! so whoever stores the ciphertext (a GitHub gist, a file on Slack) cannot read it.
//!
//! Envelope layout: `MAGIC (8) | nonce (24) | ciphertext+tag`.

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, Generate, Key, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

const MAGIC: &[u8; 8] = b"AKASHIC1";
const NONCE_LEN: usize = 24;
pub const KEY_LEN: usize = 32;
/// Random secret carried in a share link; the encryption key is derived from it.
pub const SEED_LEN: usize = 16;

/// The key that seals a share. New shares carry a 128-bit seed (short enough for a tidy link)
/// from which the 256-bit key is derived; older shares carried the full 256-bit key.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareKey {
    key: [u8; KEY_LEN],
    seed: Option<[u8; SEED_LEN]>,
}

impl std::fmt::Debug for ShareKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShareKey(..)")
    }
}

fn derive(seed: &[u8; SEED_LEN]) -> [u8; KEY_LEN] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"akashic share key v1\0");
    h.update(seed);
    h.finalize().into()
}

impl ShareKey {
    pub fn generate() -> Self {
        let mut seed = [0u8; SEED_LEN];
        getrandom::fill(&mut seed).expect("the OS random number generator failed");
        Self::from_seed(seed)
    }

    pub fn from_seed(seed: [u8; SEED_LEN]) -> Self {
        Self {
            key: derive(&seed),
            seed: Some(seed),
        }
    }

    /// A full 256-bit key, as older shares used.
    pub fn from_key(key: [u8; KEY_LEN]) -> Self {
        Self { key, seed: None }
    }

    pub fn seed(&self) -> Option<&[u8; SEED_LEN]> {
        self.seed.as_ref()
    }

    /// Base58 seed for new keys (22 characters); base64url for older full keys.
    pub fn to_text(&self) -> String {
        match &self.seed {
            Some(seed) => crate::util::base58_encode(seed),
            None => URL_SAFE_NO_PAD.encode(self.key),
        }
    }

    pub fn from_text(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.len() >= 40 {
            let bytes = URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| anyhow::anyhow!("the share key is not valid"))?;
            let key: [u8; KEY_LEN] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("the share key has the wrong length"))?;
            return Ok(Self::from_key(key));
        }
        let bytes = crate::util::base58_decode(s).context("the share key is not valid")?;
        let seed: [u8; SEED_LEN] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("the share key has the wrong length"))?;
        Ok(Self::from_seed(seed))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Key::<XChaCha20Poly1305>::from(self.key))
    }
}

pub fn seal(key: &ShareKey, plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce = XNonce::generate();
    let ct = key
        .cipher()
        .encrypt(&nonce, plaintext)
        .map_err(|_| anyhow::anyhow!("encryption failed"))?;
    let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ct.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(nonce.as_slice());
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn open(key: &ShareKey, envelope: &[u8]) -> Result<Vec<u8>> {
    if envelope.len() < MAGIC.len() + NONCE_LEN || &envelope[..MAGIC.len()] != MAGIC {
        bail!("this is not an akashic share (bad header)");
    }
    let (nonce, ct) = envelope[MAGIC.len()..].split_at(NONCE_LEN);
    let nonce = XNonce::try_from(nonce).map_err(|_| anyhow::anyhow!("bad nonce"))?;
    key.cipher().decrypt(&nonce, ct).map_err(|_| {
        anyhow::anyhow!("could not decrypt the share: wrong key, or the data was altered")
    })
}

pub fn is_envelope(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let key = ShareKey::generate();
        let sealed = seal(&key, b"hello world").unwrap();
        assert_eq!(open(&key, &sealed).unwrap(), b"hello world");
        assert_eq!(ShareKey::from_text(&key.to_text()).unwrap(), key);

        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(open(&key, &bad).is_err());
        assert!(open(&ShareKey::generate(), &sealed).is_err());
        assert!((20..=22).contains(&key.to_text().len()));
        // Older full-length keys still parse.
        let old = ShareKey::from_key([7; KEY_LEN]);
        assert_eq!(ShareKey::from_text(&old.to_text()).unwrap(), old);
        let sealed_old = seal(&old, b"x").unwrap();
        assert_eq!(
            open(&ShareKey::from_text(&old.to_text()).unwrap(), &sealed_old).unwrap(),
            b"x"
        );
    }
}
