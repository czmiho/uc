//! Optional: keep the vault key in macOS Keychain, Linux Secret Service or
//! Windows Credential Manager. Calls may block while the system asks the user.

use crate::VaultError;
use zeroize::Zeroizing;

fn entry() -> Result<keyring::Entry, VaultError> {
    keyring::Entry::new("win.miho.ultimatecommander", "vault").map_err(err)
}

fn err(e: keyring::Error) -> VaultError {
    VaultError::Keychain(e.to_string())
}

pub fn store(key: &str) -> Result<(), VaultError> {
    entry()?.set_password(key).map_err(err)
}

pub fn load() -> Result<Zeroizing<String>, VaultError> {
    entry()?.get_password().map(Zeroizing::new).map_err(err)
}

pub fn forget() -> Result<(), VaultError> {
    entry()?.delete_credential().map_err(err)
}
