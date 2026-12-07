//! Env values are stored sealed with AES-256-GCM under a key file only the
//! panel's user can read. Error messages never carry plaintext.

use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

use aes_gcm::{
    aead::{Aead, Generate, Key, KeyInit},
    Aes256Gcm, Nonce,
};

const NONCE_LEN: usize = 12;

/// The panel's key: seals values, and derives keys for other uses (the
/// backups' one) so the recovery key alone opens everything.
#[derive(Clone)]
pub struct SecretKey(Aes256Gcm, [u8; 32]);

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("secret key file {0}: {1}")]
    Io(String, std::io::Error),
    #[error("secret key file {0} must have mode 0600, found {1:o}")]
    Permissions(String, u32),
    #[error("secret key file {0} must hold exactly 32 bytes")]
    Length(String),
    #[error("sealed value could not be opened")]
    Open,
}

impl SecretKey {
    /// Load the key at `path`, or create a new random one with mode 0600.
    ///
    /// # Errors
    /// I/O failure, a key file readable by others, or a file of the wrong size.
    pub fn load_or_create(path: &Path) -> Result<Self, SecretError> {
        let shown = path.display().to_string();
        let io = |e| SecretError::Io(shown.clone(), e);
        if !path.exists() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(io)?;
            }
            let key = Key::<Aes256Gcm>::generate();
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .and_then(|mut f| f.write_all(&key))
                .map_err(io)?;
        }
        Self::load(path)
    }

    /// Load the key at `path`; never creates one.
    ///
    /// # Errors
    /// A missing file, a key file readable by others, or a file of the wrong size.
    pub fn load(path: &Path) -> Result<Self, SecretError> {
        let shown = path.display().to_string();
        let io = |e| SecretError::Io(shown.clone(), e);
        let mode = std::fs::metadata(path).map_err(io)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(SecretError::Permissions(shown, mode));
        }
        let bytes = std::fs::read(path).map_err(io)?;
        Self::from_bytes(&bytes).map_err(|_| SecretError::Length(shown))
    }

    /// The key from its 32 bytes, as the recovery key holds them.
    ///
    /// # Errors
    /// Anything but 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SecretError> {
        let raw: [u8; 32] = bytes
            .try_into()
            .map_err(|_| SecretError::Length("key".into()))?;
        let cipher =
            Aes256Gcm::new_from_slice(&raw).map_err(|_| SecretError::Length("key".into()))?;
        Ok(Self(cipher, raw))
    }

    /// A key of its own for `purpose`: HMAC-SHA256 of the purpose under
    /// this key. Different purposes never share a key.
    #[must_use]
    pub fn derive(&self, purpose: &str) -> [u8; 32] {
        use hmac::Mac;
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&self.1)
            .expect("HMAC takes a key of any length");
        mac.update(purpose.as_bytes());
        mac.finalize().into_bytes().into()
    }

    /// A fresh 12-byte nonce followed by the ciphertext and tag.
    #[must_use]
    pub fn seal(&self, plaintext: &str) -> Vec<u8> {
        let nonce = Nonce::generate();
        let ct = self
            .0
            .encrypt(&nonce, plaintext.as_bytes())
            .expect("AES-GCM encryption of an in-memory buffer cannot fail");
        [nonce.as_slice(), &ct].concat()
    }

    /// # Errors
    /// A wrong key, a tampered value, or bytes that are not UTF-8.
    pub fn open(&self, sealed: &[u8]) -> Result<String, SecretError> {
        if sealed.len() < NONCE_LEN {
            return Err(SecretError::Open);
        }
        let (nonce, ct) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| SecretError::Open)?;
        let pt = self.0.decrypt(&nonce, ct).map_err(|_| SecretError::Open)?;
        String::from_utf8(pt).map_err(|_| SecretError::Open)
    }
}
