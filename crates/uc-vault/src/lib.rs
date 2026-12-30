//! Encrypted store for connections.
//!
//! Argon2id derives a key from the master password, XChaCha20-Poly1305
//! encrypts and authenticates the content together with the file header. The
//! same format serves the local vault and `.ucvault` exports.

mod connection;
mod crypto;
pub mod keychain;
mod vault;

pub use connection::{Connection, Jump, Protocol, Proxy, ProxyKind, Secret};
pub use crypto::{KdfParams, VaultError};
pub use vault::{Vault, export_encrypted, export_plain, import};
