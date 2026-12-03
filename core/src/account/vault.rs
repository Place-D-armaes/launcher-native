//! Where a credential lives: the OS credential store, never a file.
//!
//! Core has no plaintext vault and no fallback. When the platform store is
//! unreachable every credential-touching call reports
//! [`VaultError::NoBackend`] and the host presents it; nothing is written
//! anywhere else in the meantime. `MemoryVault` is an in-memory fixture a
//! host injects through `Config`, not a storage option.
//!
//! ## The store each platform answers through
//!
//! keyring 3.6.3, one backend per OS, picked by the feature set declared in
//! `core/Cargo.toml`:
//!
//! - Linux: `async-secret-service` + `crypto-rust` + `async-io`, i.e. the
//!   D-Bus Secret Service driven by zbus 4 with secrets encrypted on the bus.
//!   The whole path is pure Rust: `cargo tree -p keyring --target
//!   x86_64-unknown-linux-gnu` lists `secret-service 4.0.0` and `zbus 4.4.0`
//!   and nothing C-backed, so a launcher build links no system library beyond
//!   the dbus session bus itself.
//! - macOS: `apple-native` (Keychain), Windows: `windows-native` (the Windows
//!   Credential Store). Both are unchanged: they are the only backends keyring
//!   offers there and nothing about this investigation said otherwise.
//!
//! `sync-secret-service` was tried and rejected. It pulls
//! `dbus-secret-service 4.1.0` -> `dbus 0.9.12` -> `libdbus-sys 0.2.7`, a
//! pkg-config link against the C `libdbus-1` — a build dependency the async
//! feature set does not have. And it changed nothing at runtime: with that
//! feature set the probe read answered in 43 ms and a `set_password` on an
//! entry with a non-default target still never answered, while the same three
//! calls through the async feature set answered in 95 ms / 36 ms / 39 ms. The
//! blocking call keyring makes is `secret_service::blocking::SecretService`,
//! which is the API `secret-service` documents for use off an async runtime, so
//! running it on a blocking thread is what that API expects — and keyring's API
//! is blocking on every platform, which is why each call below runs on a
//! blocking thread instead of on core's executor.
//!
//! ## Why entries carry no keyring target
//!
//! On the Secret Service a target string is not a detail of one credential: it
//! names a *collection* — a whole keyring. keyring resolves an unknown target by
//! calling `CreateCollection` and, if that needs a prompt, `Prompt`;
//! gnome-keyring answers that by starting `/usr/lib/gcr-prompter`, which asks a
//! person for a passphrase for the new keyring. Nothing in a test run, a CI job,
//! or an unattended launcher dismisses that dialog, so the call blocks forever.
//! Measured on a host with `gnome-keyring-daemon --components=secrets` running
//! and only the `login` and `session` collections present: reading an entry with
//! target `refresh-token` returned `NoEntry` in 35 ms, but *writing* to it hung
//! past 12 s with `CreateCollection(Label="refresh-token")` followed by
//! `Prompt` on `/org/freedesktop/secrets/prompt/p4` unanswered on the bus.
//! Writing the same credential to the default collection — `Entry::new`, i.e.
//! target `default`, the already-unlocked `login` keyring — answered in 95 ms,
//! read back in 36 ms, cleared in 39 ms. So core names the credential kind in
//! the entry's *user* identity instead (see [`entry_identity`]), which separates
//! kinds on every backend, where a target does not: on macOS a target only
//! selects a keychain and is not part of the identity at all, and on Windows the
//! target *is* the sole identity, so a shared target string would make every
//! account's refresh token collide.
//!
//! ## Running against a live store
//!
//! Ordinary test runs never touch a real store. The end-to-end round trip is
//! `#[ignore]`d in `vault_tests.rs`; run it explicitly with
//! `cargo test --locked --workspace -- --ignored` on a machine with an unlocked
//! default collection. It writes one entry under the test service id and removes
//! it again.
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
    /// Names the credential inside its store identity. See [`entry_identity`]:
    /// the name travels in the entry's user field, which every backend treats as
    /// part of the identity, so a future credential kind can never share an
    /// entry with a stored refresh token.
    fn qualifier(self) -> &'static str {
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

/// Read-only identity used to ask a store whether it is there. Like every real
/// entry it lives in the default collection, and no account's identity looks
/// like this one.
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

/// The identity a store keys one credential by: the kind, then the account, in
/// the user field of the platform's default collection.
///
/// The kind is named here rather than as keyring's `target` because the Secret
/// Service reads a target as the name of a collection it has to create first,
/// and creating a collection waits on a passphrase prompt nobody is there to
/// answer. On macOS a target does not separate credentials at all, and on
/// Windows it is the whole identity, so a shared target string would make every
/// account's refresh token the same credential. The module docs carry the
/// measurement.
fn entry_identity(account: AccountId, kind: CredentialKind) -> String {
    format!("{}:{}", kind.qualifier(), account.get())
}

fn entry(service: &str, account: AccountId, kind: CredentialKind) -> VaultResult<keyring::Entry> {
    require_backend()?;
    keyring::Entry::new(service, &entry_identity(account, kind))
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
    /// usable, so it all reports the same absence. The question is a read of the
    /// default collection, which is the one collection no store has to create.
    async fn probe(&self) -> VaultResult<()> {
        let service = self.service.clone();

        task::spawn_blocking(move || {
            require_backend()?;
            let backend = backend_name();
            let Ok(entry) = keyring::Entry::new(&service, PROBE_USER) else {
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
