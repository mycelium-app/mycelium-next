use std::fmt;

use chacha20poly1305::{
    Key, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, Payload},
};

use crate::voter::{RowId, Sealed};

const NONCE_LENGTH: usize = 24;

/// Opens every fact and secret. Every control plane node has it, and the
/// arbiter never does.
#[derive(Clone, PartialEq, Eq)]
pub struct LedgerKey([u8; 32]);

#[derive(Debug, thiserror::Error)]
#[error("the ledger's key does not open this value")]
pub struct WrongKey;

impl fmt::Debug for LedgerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LedgerKey")
    }
}

impl LedgerKey {
    pub fn generate() -> Self {
        Self(Key::generate().into())
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// For passing the key to a new control plane node, or storing it.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) fn row_id(&self, name: &[u8]) -> RowId {
        let naming_key = blake3::derive_key("mycelium runtime 2026 ledger row names", &self.0);
        RowId(*blake3::keyed_hash(&naming_key, name).as_bytes())
    }

    pub(crate) fn seal(&self, id: &RowId, value: &[u8]) -> Result<Sealed, WrongKey> {
        let nonce = XNonce::generate();
        let payload = Payload {
            msg: value,
            aad: &id.0,
        };
        let sealed = self
            .cipher()
            .encrypt(&nonce, payload)
            .map_err(|_| WrongKey)?;
        Ok(Sealed([nonce.as_slice(), &sealed].concat()))
    }

    pub(crate) fn open(&self, id: &RowId, sealed: &Sealed) -> Result<Vec<u8>, WrongKey> {
        let (nonce, sealed) = sealed.0.split_at_checked(NONCE_LENGTH).ok_or(WrongKey)?;
        let nonce = XNonce::try_from(nonce).map_err(|_| WrongKey)?;
        let payload = Payload {
            msg: sealed,
            aad: &id.0,
        };
        self.cipher().decrypt(&nonce, payload).map_err(|_| WrongKey)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.0.into())
    }
}
