//! Secure secret storage using the OS credential store (`keyring`) and `secrecy`.
//!
//! Secrets (such as CurseForge API keys and pack owner keys) are NEVER written to config files,
//! logs, error messages, or diagnostics.

use std::collections::HashMap;
use std::sync::Mutex;

use secrecy::{ExposeSecret, SecretString};

use crate::config::APP_DATA_FOLDER_NAME;
use crate::error::{HyxiumError, Result};

/// Keyring account name for the user-provided CurseForge API key.
pub const CURSEFORGE_API_KEY_ACCOUNT: &str = "curseforge_api_key";

/// Where the active CurseForge API key comes from (never exposes the key itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeySource {
    /// Stored by the user in the OS credential store (takes priority).
    UserKeyring,
    /// Provided at release build time via `option_env!("CURSEFORGE_API_KEY")`.
    BuiltIn,
    /// No key is currently configured.
    None,
}

impl ApiKeySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::UserKeyring => "Key saved (user key in OS credential store)",
            Self::BuiltIn => "Using built-in release key",
            Self::None => "No API key configured",
        }
    }

    pub fn has_key(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Abstraction over OS credential storage so unit tests never touch the real keychain.
pub trait SecretStore: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<SecretString>>;
    fn set_secret(&self, account: &str, secret: &SecretString) -> Result<()>;
    fn delete_secret(&self, account: &str) -> Result<()>;
}

/// Production OS credential store backed by `keyring` (`HyxiumLauncher` service name).
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringSecretStore;

impl SecretStore for KeyringSecretStore {
    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        let entry = keyring::Entry::new(APP_DATA_FOLDER_NAME, account)
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        match entry.get_password() {
            Ok(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(SecretString::from(trimmed.to_owned())))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(HyxiumError::SecretStore(err.to_string())),
        }
    }

    fn set_secret(&self, account: &str, secret: &SecretString) -> Result<()> {
        let trimmed = secret.expose_secret().trim();
        if trimmed.is_empty() {
            return Err(HyxiumError::SecretStore(
                "Refusing to store an empty secret.".to_owned(),
            ));
        }
        let entry = keyring::Entry::new(APP_DATA_FOLDER_NAME, account)
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        entry
            .set_password(trimmed)
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        let entry = keyring::Entry::new(APP_DATA_FOLDER_NAME, account)
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(HyxiumError::SecretStore(err.to_string())),
        }
    }
}

/// In-memory secret store for tests (never touches the OS credential store).
#[derive(Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, SecretString>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get_secret(&self, account: &str) -> Result<Option<SecretString>> {
        let guard = self
            .entries
            .lock()
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        Ok(guard.get(account).cloned())
    }

    fn set_secret(&self, account: &str, secret: &SecretString) -> Result<()> {
        let trimmed = secret.expose_secret().trim();
        if trimmed.is_empty() {
            return Err(HyxiumError::SecretStore(
                "Refusing to store an empty secret.".to_owned(),
            ));
        }
        let mut guard = self
            .entries
            .lock()
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        guard.insert(account.to_owned(), SecretString::from(trimmed.to_owned()));
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<()> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|err| HyxiumError::SecretStore(err.to_string()))?;
        guard.remove(account);
        Ok(())
    }
}

/// Reads the optional compile-time CurseForge API key injected only in approved release builds.
/// Source builds have no built-in key and still compile and run normally.
pub fn built_in_curseforge_api_key() -> Option<SecretString> {
    option_env!("CURSEFORGE_API_KEY")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| SecretString::from(s.to_owned()))
}

/// Resolves the effective CurseForge API key with user keyring priority over built-in key.
pub fn resolve_curseforge_api_key(
    store: &dyn SecretStore,
) -> Result<(ApiKeySource, Option<SecretString>)> {
    if let Some(user_key) = store.get_secret(CURSEFORGE_API_KEY_ACCOUNT)? {
        return Ok((ApiKeySource::UserKeyring, Some(user_key)));
    }
    if let Some(builtin) = built_in_curseforge_api_key() {
        return Ok((ApiKeySource::BuiltIn, Some(builtin)));
    }
    Ok((ApiKeySource::None, None))
}

/// Saves a user-supplied CurseForge API key into the OS credential store.
pub fn save_user_curseforge_api_key(store: &dyn SecretStore, key: SecretString) -> Result<()> {
    store.set_secret(CURSEFORGE_API_KEY_ACCOUNT, &key)
}

/// Removes any user-supplied CurseForge API key from the OS credential store.
pub fn remove_user_curseforge_api_key(store: &dyn SecretStore) -> Result<()> {
    store.delete_secret(CURSEFORGE_API_KEY_ACCOUNT)
}

/// Returns only the source/status of the active CurseForge key (never the key itself).
pub fn curseforge_key_source(store: &dyn SecretStore) -> Result<ApiKeySource> {
    let (source, _) = resolve_curseforge_api_key(store)?;
    Ok(source)
}

fn pack_owner_key_account(share_code: &str) -> String {
    format!("pack_owner:{}", share_code.trim().to_ascii_uppercase())
}

/// Saves a shared modpack's secret owner key in the OS credential store (`keyring`).
pub fn save_pack_owner_key(
    store: &dyn SecretStore,
    share_code: &str,
    owner_key: SecretString,
) -> Result<()> {
    store.set_secret(&pack_owner_key_account(share_code), &owner_key)
}

/// Retrieves a shared modpack's secret owner key from the OS credential store, if owned by this user.
pub fn get_pack_owner_key(
    store: &dyn SecretStore,
    share_code: &str,
) -> Result<Option<SecretString>> {
    store.get_secret(&pack_owner_key_account(share_code))
}

/// Removes a shared modpack's secret owner key from the OS credential store.
pub fn remove_pack_owner_key(store: &dyn SecretStore, share_code: &str) -> Result<()> {
    store.delete_secret(&pack_owner_key_account(share_code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_key_takes_priority_and_secret_debug_is_redacted() -> Result<()> {
        let store = MemorySecretStore::new();
        assert_eq!(curseforge_key_source(&store)?, ApiKeySource::None);

        let fake_key = SecretString::from("test-fake-key-12345".to_owned());
        // Verify secrecy never prints raw secret via Debug.
        let dbg = format!("{fake_key:?}");
        assert!(!dbg.contains("test-fake-key-12345"));

        save_user_curseforge_api_key(&store, fake_key)?;
        let (src, resolved) = resolve_curseforge_api_key(&store)?;
        assert_eq!(src, ApiKeySource::UserKeyring);
        assert_eq!(
            resolved.as_ref().map(ExposeSecret::expose_secret),
            Some("test-fake-key-12345")
        );

        remove_user_curseforge_api_key(&store)?;
        assert_eq!(curseforge_key_source(&store)?, ApiKeySource::None);
        Ok(())
    }
}
