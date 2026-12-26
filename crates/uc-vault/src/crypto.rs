use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::Zeroizing;

#[derive(Debug)]
pub enum VaultError {
    /// Wrong password or a modified file; the two cannot be told apart.
    WrongPassword,
    Locked,
    Format(String),
    Io(std::io::Error),
    Keychain(String),
    /// Another running instance has saved the vault meanwhile.
    Changed,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongPassword => f.write_str("wrong password, or the file is damaged"),
            Self::Locked => f.write_str("the vault is locked"),
            Self::Format(s) => write!(f, "not a valid vault: {s}"),
            Self::Io(e) => e.fmt(f),
            Self::Keychain(s) => write!(f, "system keychain: {s}"),
            Self::Changed => {
                f.write_str("the vault was changed by another program, unlock it again")
            }
        }
    }
}
impl std::error::Error for VaultError {}
impl From<std::io::Error> for VaultError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub(crate) type Key = Zeroizing<[u8; 32]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// KiB
    pub memory: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Default for KdfParams {
    /// Second recommendation of RFC 9106.
    fn default() -> Self {
        Self { memory: 64 * 1024, passes: 3, lanes: 4 }
    }
}

impl KdfParams {
    /// A manipulated file must not make us allocate all memory, nor quietly
    /// lower the protection of the next save to nothing.
    fn check(&self) -> Result<(), VaultError> {
        let ok = (8..=1024 * 1024).contains(&self.memory)
            && (1..=64).contains(&self.passes)
            && (1..=16).contains(&self.lanes);
        if ok { Ok(()) } else { Err(VaultError::Format("unreasonable parameters".into())) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Envelope {
    format: String,
    version: u32,
    pub kdf: KdfParams,
    pub salt: String,
    nonce: String,
    data: String,
}

const FORMAT: &str = "ucvault";

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system random generator failed");
    b
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex(s: &str) -> Result<Vec<u8>, VaultError> {
    uc_core::viewer::parse_hex(s).ok_or_else(|| VaultError::Format("damaged field".into()))
}

pub(crate) fn new_salt() -> String {
    hex(&random::<16>())
}

pub(crate) fn derive(password: &str, salt: &str, p: KdfParams) -> Result<Key, VaultError> {
    p.check()?;
    let params = Params::new(p.memory, p.passes, p.lanes, Some(32))
        .map_err(|e| VaultError::Format(e.to_string()))?;
    let mut key = Key::default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &unhex(salt)?, &mut *key)
        .map_err(|e| VaultError::Format(e.to_string()))?;
    Ok(key)
}

impl Envelope {
    /// Everything readable is authenticated too.
    fn header(&self) -> String {
        let k = self.kdf;
        format!("{FORMAT}:{}:{}:{}:{}:{}", self.version, k.memory, k.passes, k.lanes, self.salt)
    }

    pub fn seal(key: &Key, salt: &str, kdf: KdfParams, plain: &[u8]) -> Self {
        // 192 random bits never repeat in practice, so no counter is needed.
        let nonce = random::<24>();
        let mut e = Self {
            format: FORMAT.into(),
            version: 1,
            kdf,
            salt: salt.into(),
            nonce: hex(&nonce),
            data: String::new(),
        };
        let aad = e.header();
        let data = XChaCha20Poly1305::new((&**key).into())
            .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad: aad.as_bytes() })
            .expect("encryption of a small buffer");
        e.data = hex(&data);
        e
    }

    pub fn parse(b: &[u8]) -> Result<Self, VaultError> {
        let e: Self = serde_json::from_slice(b).map_err(|e| VaultError::Format(e.to_string()))?;
        if e.format != FORMAT || e.version != 1 {
            return Err(VaultError::Format("unknown version".into()));
        }
        e.kdf.check()?;
        Ok(e)
    }

    pub fn open(&self, key: &Key) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let nonce: [u8; 24] = unhex(&self.nonce)?
            .try_into()
            .map_err(|_| VaultError::Format("damaged field".into()))?;
        let data = unhex(&self.data)?;
        XChaCha20Poly1305::new((&**key).into())
            .decrypt(&XNonce::from(nonce), Payload { msg: &data, aad: self.header().as_bytes() })
            .map(Zeroizing::new)
            .map_err(|_| VaultError::WrongPassword)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("plain data")
    }
}
