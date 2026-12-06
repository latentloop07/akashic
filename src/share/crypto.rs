//! Envelope encryption for share bundles.
//!
//! A bundle is sealed with XChaCha20-Poly1305 under a fresh random 256-bit key. The key never
//! goes to the storage backend: it travels only inside the share code, so whoever stores the
//! ciphertext (a GitHub gist, a file on Slack) cannot read it.
//!
//! Envelope layout: `MAGIC (8) | nonce (24) | ciphertext+tag`.

use anyhow::{Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::aead::{Aead, Generate, Key, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

const MAGIC: &[u8; 8] = b"AKASHIC1";
const NONCE_LEN: usize = 24;
pub const KEY_LEN: usize = 32;

#[derive(Clone, PartialEq, Eq)]
pub struct ShareKey(pub [u8; KEY_LEN]);

impl std::fmt::Debug for ShareKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShareKey(..)")
    }
}

impl ShareKey {
    pub fn generate() -> Self {
        let key = Key::<XChaCha20Poly1305>::generate();
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(key.as_slice());
        Self(out)
    }

    pub fn to_text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    pub fn from_text(s: &str) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD
            .decode(s.trim())
            .map_err(|_| anyhow::anyhow!("the share key is not valid base64url"))?;
        if bytes.len() != KEY_LEN {
            bail!("the share key has the wrong length");
        }
        let mut out = [0u8; KEY_LEN];
        out.copy_from_slice(&bytes);
        Ok(Self(out))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Key::<XChaCha20Poly1305>::from(self.0))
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
    }
}
