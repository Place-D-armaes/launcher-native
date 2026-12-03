//! Where a credential lives: the OS credential store, never a file.
//!
//! Core has no plaintext vault and no fallback. When the platform store is
//! unreachable every credential-touching call reports
//! [`VaultError::NoBackend`] and the host presents it; nothing is written
//! anywhere else in the meantime. `MemoryVault` is an in-memory fixture a
//! host injects through `Config`, not a storage option.
//!
//! keyring 3.6 is a blocking API, so each call runs on a blocking thread.
use async_std::task;
use async_trait::async_trait;
use std::{collections::HashMap, sync::Mutex};

use crate::{
    account::error::{VaultError, VaultResult},
    account::model::AccountId,
    utils::secret::SecretString,
};

/// Credential kinds core keeps. Only a refresh credential outlives a session:
/// an access token stays in process memory and is never written here.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum CredentialKind {
    RefreshToken,
}

impl CredentialKind {
    /// Third element of a keyring entry identity. Naming the kind keeps a
    /// future credential from colliding with a stored refresh token.
    fn target(self) -> &'static str {
        match self {
            Self::RefreshToken => "refresh-token",
        }
    }
}

#[async_trait]
pub trait CredentialVault: Send + Sync {
    async fn store(
        &self,
        account: AccountId,
        kind: CredentialKind,
        value: &SecretString,
    ) -> VaultResult<()>;

    async fn load(
        &self,
        account: AccountId,
        kind: CredentialKind,
    ) -> VaultResult<Option<SecretString>>;

    async fn clear(&self, account: AccountId, kind: CredentialKind) -> VaultResult<()>;

    /// Reported by `AccountService::vault_status()`; never used to pick a
    /// fallback, because there is none.
    async fn probe(&self) -> VaultResult<()>;
}

/// Store keyring was built against on this platform, or `None` where core has
/// no credential store to reach at all.
#[cfg(target_os = "linux")]
const BACKEND: Option<&'static str> = Some("secret-service");
#[cfg(target_os = "macos")]
const BACKEND: Option<&'static str> = Some("keychain");
#[cfg(target_os = "windows")]
const BACKEND: Option<&'static str> = Some("windows-credential");
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
const BACKEND: Option<&'static str> = None;

const UNSUPPORTED: &str = "unsupported";

/// Read-only identity used to ask a store whether it is there.
const PROBE_TARGET: &str = "probe";
const PROBE_USER: &str = "credential-store-probe";

fn backend_name() -> &'static str {
    match BACKEND {
        Some(backend) => backend,
        None => UNSUPPORTED,
    }
}

fn require_backend() -> VaultResult<()> {
    match BACKEND {
        Some(_) => Ok(()),
        None => Err(VaultError::NoBackend {
            backend: backend_name(),
        }),
    }
}

/// Translate a keyring failure into core's own, dropping the platform error
/// with it: some keyring variants carry the stored bytes. `NoEntry` is handled
/// by the callers that read or clear, so it never lands here.
fn map_error(error: keyring::Error, account: AccountId) -> VaultError {
    match error {
        keyring::Error::PlatformFailure(_) => VaultError::NoBackend {
            backend: backend_name(),
        },
        keyring::Error::NoStorageAccess(_)
        | keyring::Error::TooLong(_, _)
        | keyring::Error::Invalid(_, _) => VaultError::Denied { account },
        keyring::Error::BadEncoding(_) | keyring::Error::Ambiguous(_) => {
            VaultError::Corrupt { account }
        }
        // keyring 3.6's enum is non-exhaustive: an answer core does not know
        // is still a refusal about this account, never a payload.
        _ => VaultError::Denied { account },
    }
}

fn entry(service: &str, account: AccountId, kind: CredentialKind) -> VaultResult<keyring::Entry> {
    require_backend()?;
    keyring::Entry::new_with_target(kind.target(), service, &account.get().to_string())
        .map_err(|error| map_error(error, account))
}

/// A missing entry is not a failure: it means nothing is stored for that
/// account. Everywhere else the store answered, so the answer is kept.
fn read_password(
    result: keyring::Result<String>,
    account: AccountId,
) -> VaultResult<Option<SecretString>> {
    match result {
        Ok(password) => Ok(Some(SecretString::new(password))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(map_error(error, account)),
    }
}

pub struct KeyringVault {
    service: String,
}

impl KeyringVault {
    pub(crate) fn open(service_id: &str) -> Self {
        Self {
            service: service_id.to_string(),
        }
    }
}

#[async_trait]
impl CredentialVault for KeyringVault {
    async fn store(
        &self,
        account: AccountId,
        kind: CredentialKind,
        value: &SecretString,
    ) -> VaultResult<()> {
        let service = self.service.clone();
        let value = value.clone();

        task::spawn_blocking(move || {
            let entry = entry(&service, account, kind)?;
            entry
                .set_password(value.expose())
                .map_err(|error| map_error(error, account))
        })
        .await
    }

    async fn load(
        &self,
        account: AccountId,
        kind: CredentialKind,
    ) -> VaultResult<Option<SecretString>> {
        let service = self.service.clone();

        task::spawn_blocking(move || {
            let entry = entry(&service, account, kind)?;
            read_password(entry.get_password(), account)
        })
        .await
    }

    async fn clear(&self, account: AccountId, kind: CredentialKind) -> VaultResult<()> {
        let service = self.service.clone();

        task::spawn_blocking(move || {
            let entry = entry(&service, account, kind)?;
            match entry.delete_credential() {
                // Nothing stored is already the state `clear` asks for.
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(map_error(error, account)),
            }
        })
        .await
    }

    /// `probe` asks one question: is a credential store reachable from here?
    /// Any answer other than "a credential, or none, is there" means it is not
    /// usable, so it all reports the same absence.
    async fn probe(&self) -> VaultResult<()> {
        let service = self.service.clone();

        task::spawn_blocking(move || {
            require_backend()?;
            let backend = backend_name();
            let Ok(entry) = keyring::Entry::new_with_target(PROBE_TARGET, &service, PROBE_USER)
            else {
                return Err(VaultError::NoBackend { backend });
            };
            match entry.get_password() {
                Ok(_) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err(VaultError::NoBackend { backend }),
            }
        })
        .await
    }
}

/// Test fixture a host injects through `Config`. It holds credentials in
/// process memory and writes nothing, anywhere.
#[doc(hidden)]
#[derive(Default)]
pub struct MemoryVault {
    entries: Mutex<HashMap<(AccountId, CredentialKind), SecretString>>,
}

#[async_trait]
impl CredentialVault for MemoryVault {
    async fn store(
        &self,
        account: AccountId,
        kind: CredentialKind,
        value: &SecretString,
    ) -> VaultResult<()> {
        let mut entries = self.entries.lock().expect("memory vault lock");
        entries.insert((account, kind), value.clone());
        Ok(())
    }

    async fn load(
        &self,
        account: AccountId,
        kind: CredentialKind,
    ) -> VaultResult<Option<SecretString>> {
        let entries = self.entries.lock().expect("memory vault lock");
        Ok(entries.get(&(account, kind)).cloned())
    }

    async fn clear(&self, account: AccountId, kind: CredentialKind) -> VaultResult<()> {
        let mut entries = self.entries.lock().expect("memory vault lock");
        entries.remove(&(account, kind));
        Ok(())
    }

    async fn probe(&self) -> VaultResult<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "vault_tests.rs"]
mod vault_tests;
