//! Provider keys at rest (the owner's `fmea-automation` design, ADR-026).
//!
//! A key the person types into Settings is stored encrypted: Fernet (AES-128-CBC with an HMAC),
//! written as `enc:v1:<token>`, with the secret taken from `WORKBENCH_SECRET_KEY`. The format is
//! the same as that repository's, so a value made by one can be read by the other. With no secret
//! key set, values are stored as they are and [`Vault::storage`] says `Plaintext`, so the UI can
//! warn: acceptable for a local trial, not for anything shared.
//!
//! The secret key itself is never printed, logged or returned.

use std::fmt;

use fernet::Fernet;

/// Marks a stored value as encrypted.
pub const PREFIX: &str = "enc:v1:";
/// The environment variable that holds the secret key.
pub const SECRET_VAR: &str = "WORKBENCH_SECRET_KEY";

/// How keys are kept on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Encrypted,
    Plaintext,
}

impl Storage {
    pub fn as_str(self) -> &'static str {
        match self {
            Storage::Encrypted => "encrypted",
            Storage::Plaintext => "plaintext",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// `WORKBENCH_SECRET_KEY` is set but is not a Fernet key.
    InvalidSecretKey,
    /// A stored value is encrypted but there is no secret key.
    NoSecretKey,
    /// A stored value cannot be opened with the current secret key (it changed, or the value is damaged).
    WrongSecretKey,
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSecretKey => write!(
                f,
                "{SECRET_VAR} is not a valid key. Generate one with `cargo run -p server --bin generate-secret-key`"
            ),
            Self::NoSecretKey => write!(f, "a stored key is encrypted but {SECRET_VAR} is not set"),
            Self::WrongSecretKey => write!(
                f,
                "a stored key could not be decrypted: {SECRET_VAR} has changed, or the value is damaged"
            ),
        }
    }
}

impl std::error::Error for SecretError {}

/// Encrypts and decrypts stored values.
pub struct Vault {
    fernet: Option<Fernet>,
}

impl fmt::Debug for Vault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Vault")
            .field("storage", &self.storage().as_str())
            .finish()
    }
}

impl Vault {
    /// `secret` is the value of `WORKBENCH_SECRET_KEY`, if any. Blank counts as not set.
    pub fn new(secret: Option<&str>) -> Result<Vault, SecretError> {
        let secret = secret.map(str::trim).filter(|s| !s.is_empty());
        let fernet = match secret {
            None => None,
            Some(s) => Some(Fernet::new(s).ok_or(SecretError::InvalidSecretKey)?),
        };
        Ok(Vault { fernet })
    }

    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Vault, SecretError> {
        Vault::new(lookup(SECRET_VAR).as_deref())
    }

    /// A new secret key, suitable for `WORKBENCH_SECRET_KEY`.
    pub fn generate_key() -> String {
        Fernet::generate_key()
    }

    pub fn storage(&self) -> Storage {
        if self.fernet.is_some() {
            Storage::Encrypted
        } else {
            Storage::Plaintext
        }
    }

    /// The value to store: encrypted when there is a secret key, otherwise as it is.
    pub fn encrypt(&self, value: &str) -> Result<String, SecretError> {
        Ok(match &self.fernet {
            Some(f) => format!("{PREFIX}{}", f.encrypt(value.as_bytes())),
            None => value.to_owned(),
        })
    }

    /// The plain value of a stored one. A value without the prefix is plain already.
    pub fn decrypt(&self, stored: &str) -> Result<String, SecretError> {
        let Some(token) = stored.strip_prefix(PREFIX) else {
            return Ok(stored.to_owned());
        };
        let f = self.fernet.as_ref().ok_or(SecretError::NoSecretKey)?;
        let bytes = f.decrypt(token).map_err(|_| SecretError::WrongSecretKey)?;
        String::from_utf8(bytes).map_err(|_| SecretError::WrongSecretKey)
    }
}
