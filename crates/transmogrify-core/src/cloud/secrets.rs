//! Where the keys for online voices are kept: the system keyring (GNOME
//! Keyring, KWallet) through the Secret Service, one item per service.
//!
//! `TRANSMOGRIFY_SECRETS` names a plain TOML file to use instead, for tests
//! and machines without a keyring.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};

use super::{Credentials, Provider};

fn file() -> Option<PathBuf> {
    std::env::var_os("TRANSMOGRIFY_SECRETS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn read_file(path: &PathBuf) -> BTreeMap<String, Credentials> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

fn entry(provider: Provider) -> Result<keyring::Entry> {
    keyring::Entry::new(crate::APP_ID, provider.id()).context("the keyring cannot be used")
}

/// The saved key and settings for `provider`, if there are any.
pub fn load(provider: Provider) -> Result<Option<Credentials>> {
    if let Some(path) = file() {
        return Ok(read_file(&path).remove(provider.id()));
    }
    match entry(provider)?.get_password() {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("the keyring cannot be read"),
    }
}

/// Saves the key and settings for `provider`.
pub fn store(provider: Provider, credentials: &Credentials) -> Result<()> {
    if let Some(path) = file() {
        let mut all = read_file(&path);
        all.insert(provider.id().to_string(), credentials.clone());
        return std::fs::write(&path, toml::to_string(&all)?)
            .with_context(|| format!("cannot write {}", path.display()));
    }
    let entry = entry(provider)?;
    entry
        .set_password(&serde_json::to_string(credentials)?)
        .context("the keyring cannot be written to")
}

/// Removes what is saved for `provider`.
pub fn forget(provider: Provider) -> Result<()> {
    if let Some(path) = file() {
        let mut all = read_file(&path);
        all.remove(provider.id());
        return Ok(std::fs::write(&path, toml::to_string(&all)?)?);
    }
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("the keyring cannot be written to"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a Secret Service, such as an unlocked GNOME Keyring.
    #[test]
    #[ignore]
    fn the_keyring_keeps_keys() {
        let key: Credentials = [("key".to_string(), "sk-test".to_string())].into();
        store(Provider::Uberduck, &key).unwrap();
        assert_eq!(load(Provider::Uberduck).unwrap(), Some(key));
        forget(Provider::Uberduck).unwrap();
        assert_eq!(load(Provider::Uberduck).unwrap(), None);
        forget(Provider::Uberduck).unwrap();
    }
}
