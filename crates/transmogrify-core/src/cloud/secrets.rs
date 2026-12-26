//! Where the keys for online voices are kept: the system keyring (GNOME
//! Keyring, KWallet) through the Secret Service, one item per service.
//!
//! `TRANSMOGRIFY_SECRETS` names a plain TOML file to use instead, for tests
//! and machines without a keyring.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};

use super::{Credentials, Field, Provider};

/// Something with a key kept here: an online voice or translation service.
pub trait Account: Copy + Send + 'static {
    /// The name of its item in the keyring; never changes.
    fn secret_id(self) -> &'static str;
    /// Its name, which is not translated.
    fn name(self) -> &'static str;
    /// What has to be filled in, in order.
    fn fields(self) -> &'static [Field];
    /// Where its account and keys are managed.
    fn keys_page(self) -> &'static str;
}

impl Account for Provider {
    fn secret_id(self) -> &'static str {
        self.id()
    }
    fn name(self) -> &'static str {
        Provider::name(self)
    }
    fn fields(self) -> &'static [Field] {
        Provider::fields(self)
    }
    fn keys_page(self) -> &'static str {
        Provider::keys_page(self)
    }
}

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

fn entry(provider: impl Account) -> Result<keyring::Entry> {
    keyring::Entry::new(crate::APP_ID, provider.secret_id()).context("the keyring cannot be used")
}

/// The saved key and settings for `provider`, if there are any.
pub fn load(provider: impl Account) -> Result<Option<Credentials>> {
    if let Some(path) = file() {
        return Ok(read_file(&path).remove(provider.secret_id()));
    }
    match entry(provider)?.get_password() {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("the keyring cannot be read"),
    }
}

/// Saves the key and settings for `provider`.
pub fn store(provider: impl Account, credentials: &Credentials) -> Result<()> {
    if let Some(path) = file() {
        let mut all = read_file(&path);
        all.insert(provider.secret_id().to_string(), credentials.clone());
        return std::fs::write(&path, toml::to_string(&all)?)
            .with_context(|| format!("cannot write {}", path.display()));
    }
    let entry = entry(provider)?;
    entry
        .set_password(&serde_json::to_string(credentials)?)
        .context("the keyring cannot be written to")
}

/// Removes what is saved for `provider`.
pub fn forget(provider: impl Account) -> Result<()> {
    if let Some(path) = file() {
        let mut all = read_file(&path);
        all.remove(provider.secret_id());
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
