use crate::{
    Connection, VaultError,
    crypto::{Envelope, KdfParams, Key, derive, hex, new_salt},
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize, Default)]
struct Content {
    connections: Vec<Connection>,
}

struct Open {
    key: Key,
    salt: String,
    kdf: KdfParams,
    connections: Vec<Connection>,
}

/// The user's vault. While locked, neither key nor connections are in memory.
pub struct Vault {
    file: PathBuf,
    open: Option<Open>,
    /// The file as we read or wrote it last.
    seen: Vec<u8>,
    last_used: Instant,
    /// `None` never locks by itself.
    pub timeout: Option<Duration>,
}

fn decode(b: &[u8]) -> Result<Vec<Connection>, VaultError> {
    serde_json::from_slice::<Content>(b)
        .map(|c| c.connections)
        .map_err(|e| VaultError::Format(e.to_string()))
}

fn encode(c: &[Connection]) -> Zeroizing<Vec<u8>> {
    #[derive(Serialize)]
    struct Ref<'a> {
        connections: &'a [Connection],
    }
    Zeroizing::new(serde_json::to_vec(&Ref { connections: c }).expect("plain data"))
}

impl Vault {
    pub fn new(file: PathBuf) -> Self {
        Self { file, open: None, seen: Vec::new(), last_used: Instant::now(), timeout: None }
    }

    pub fn exists(&self) -> bool {
        self.file.exists()
    }

    /// First use. Refuses to replace an existing vault.
    pub fn create(&mut self, password: &str, kdf: KdfParams) -> Result<(), VaultError> {
        if self.exists() {
            return Err(VaultError::Io(std::io::ErrorKind::AlreadyExists.into()));
        }
        let salt = new_salt();
        let key = derive(password, &salt, kdf)?;
        self.seen.clear();
        self.open = Some(Open { key, salt, kdf, connections: Vec::new() });
        self.touch();
        self.save().inspect_err(|_| self.open = None)
    }

    pub fn unlock(&mut self, password: &str) -> Result<(), VaultError> {
        let data = std::fs::read(&self.file)?;
        let e = Envelope::parse(&data)?;
        let key = derive(password, &e.salt, e.kdf)?;
        self.open_with(data, e, key)
    }

    /// With the key kept in the system keychain.
    pub fn unlock_with_key(&mut self, hex_key: &str) -> Result<(), VaultError> {
        let data = std::fs::read(&self.file)?;
        let e = Envelope::parse(&data)?;
        // By hand, as the general function leaves copies in memory.
        let mut key = Key::default();
        let (digits, rest) = hex_key.trim().as_bytes().as_chunks::<2>();
        if digits.len() != key.len() || !rest.is_empty() {
            return Err(VaultError::WrongPassword);
        }
        for (b, d) in key.iter_mut().zip(digits) {
            let digit = |c: u8| (c as char).to_digit(16).ok_or(VaultError::WrongPassword);
            *b = (digit(d[0])? << 4 | digit(d[1])?) as u8;
        }
        self.open_with(data, e, key)
    }

    fn open_with(&mut self, data: Vec<u8>, e: Envelope, key: Key) -> Result<(), VaultError> {
        let connections = decode(&e.open(&key)?)?;
        self.open = Some(Open { key, salt: e.salt, kdf: e.kdf, connections });
        self.seen = data;
        self.touch();
        Ok(())
    }

    pub fn key_for_keychain(&self) -> Result<Zeroizing<String>, VaultError> {
        Ok(Zeroizing::new(hex(&*self.open.as_ref().ok_or(VaultError::Locked)?.key)))
    }

    pub fn lock(&mut self) {
        self.open = None;
    }

    pub fn is_locked(&self) -> bool {
        self.open.is_none()
    }

    pub fn touch(&mut self) {
        self.last_used = Instant::now();
    }

    /// Call from a timer. Returns true when it has just locked the vault.
    pub fn lock_if_idle(&mut self) -> bool {
        let idle = self.timeout.is_some_and(|t| self.last_used.elapsed() >= t);
        idle && self.open.take().is_some()
    }

    pub fn connections(&self) -> Result<&[Connection], VaultError> {
        Ok(&self.open.as_ref().ok_or(VaultError::Locked)?.connections)
    }

    /// Change the list and save it. When `f` refuses or saving fails nothing has
    /// changed.
    pub fn update<T, E>(
        &mut self,
        f: impl FnOnce(&mut Vec<Connection>) -> Result<T, E>,
    ) -> Result<Result<T, E>, VaultError> {
        self.touch();
        let o = self.open.as_mut().ok_or(VaultError::Locked)?;
        let old = o.connections.clone();
        let r = f(&mut o.connections);
        if r.is_err() || o.connections == old {
            o.connections = old;
            return Ok(r);
        }
        if let Err(e) = self.save() {
            if let Some(o) = &mut self.open {
                o.connections = old;
            }
            return Err(e);
        }
        Ok(r)
    }

    pub fn change_password(&mut self, password: &str) -> Result<(), VaultError> {
        let o = self.open.as_mut().ok_or(VaultError::Locked)?;
        let salt = new_salt();
        let key = derive(password, &salt, o.kdf)?;
        let old = (std::mem::replace(&mut o.key, key), std::mem::replace(&mut o.salt, salt));
        self.save().inspect_err(|_| {
            if let Some(o) = &mut self.open {
                (o.key, o.salt) = old;
            }
        })
    }

    fn save(&mut self) -> Result<(), VaultError> {
        let o = self.open.as_ref().ok_or(VaultError::Locked)?;
        let _one = uc_core::config::lock(&self.file);
        // A second running instance: writing our list would drop its changes.
        match std::fs::read(&self.file) {
            Ok(now) if now != self.seen => return Err(VaultError::Changed),
            // Somebody has removed or moved the file; do not bring it back.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !self.seen.is_empty() => {
                return Err(VaultError::Changed);
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let data = Envelope::seal(&o.key, &o.salt, o.kdf, &encode(&o.connections)).to_bytes();
        uc_core::config::write_atomic(&self.file, &data, true)?;
        self.seen = data;
        Ok(())
    }
}

/// `.ucvault` with its own password, independent of the master password.
pub fn export_encrypted(
    c: &[Connection],
    password: &str,
    kdf: KdfParams,
) -> Result<Vec<u8>, VaultError> {
    let salt = new_salt();
    let key = derive(password, &salt, kdf)?;
    Ok(Envelope::seal(&key, &salt, kdf, &encode(c)).to_bytes())
}

/// Readable list of servers for sharing; contains no secret.
pub fn export_plain(c: &[Connection]) -> Vec<u8> {
    let c: Vec<_> = c.iter().map(Connection::without_secrets).collect();
    encode(&c).to_vec()
}

/// Reads both export formats. `password` is needed for the encrypted one.
pub fn import(data: &[u8], password: Option<&str>) -> Result<Vec<Connection>, VaultError> {
    match Envelope::parse(data) {
        Ok(e) => {
            let p = password.ok_or(VaultError::Locked)?;
            decode(&e.open(&derive(p, &e.salt, e.kdf)?)?)
        }
        Err(e) => decode(data).map_err(|_| e),
    }
}
