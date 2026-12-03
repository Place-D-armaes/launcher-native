//! The session core owns: profiles, live state, and where a credential goes.
//!
//! `AccountService` is the only way any of that changes. The access token stays
//! in this process, the refresh credential goes to the vault, and the database
//! records only which state the last session was in: core never claims an
//! authenticated session from rows, so `restore` reports what an earlier process
//! left behind as `Expired`.
//!
//! Every refusal here is typed. `Blocked` has no access token, a second factor
//! that is still outstanding has none either, and an update that names a
//! different account than the live session is refused before anything is
//! written.
use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};

use crate::{
    account::{
        error::{AccountError, AccountResult, VaultError},
        event::AccountEvent,
        model::{
            validate_transition, AccessGrant, AccountId, AccountProfile, BanStatus, SessionKind,
            SessionState, SessionUpdate,
        },
        registry::AccountRegistry,
        storage::DbAccountStore,
        vault::{CredentialKind, CredentialVault},
    },
    bus::EventBus,
    data::{db::Database, registry::operation::OperationRegistry},
    utils::secret::SecretString,
};

pub struct AccountService {
    store: Arc<DbAccountStore>,
    registry: Arc<AccountRegistry>,
    vault: Arc<dyn CredentialVault>,
    gate: Arc<async_std::sync::Mutex<()>>,
    bus: EventBus,
    operations: Arc<OperationRegistry>,
}

impl AccountService {
    pub(crate) fn new(
        db: Arc<Database>,
        bus: EventBus,
        operations: Arc<OperationRegistry>,
        vault: Arc<dyn CredentialVault>,
    ) -> Self {
        Self {
            store: Arc::new(DbAccountStore::new(db)),
            registry: Arc::new(AccountRegistry::new()),
            vault,
            gate: Arc::new(async_std::sync::Mutex::new(())),
            bus,
            operations,
        }
    }

    /// The session as this process understands it right now.
    pub async fn state(&self) -> SessionState {
        self.registry.state()
    }

    pub fn profile(&self) -> Option<AccountProfile> {
        self.registry.profile()
    }

    /// Re-adopts the profile the previous session left behind, as `Expired`.
    ///
    /// A stored profile with a stored refresh credential is a session core can
    /// renew, not a session it holds: this process has no access token, so no
    /// stored row can produce `Authenticated`.
    pub async fn restore(&self) -> AccountResult<Option<AccountProfile>> {
        let _session = self.gate.lock().await;

        let Some(profile) = self.store.last_profile().await? else {
            return Ok(None);
        };

        self.registry.set_profile(&profile);
        self.registry.set_state(SessionState::Expired {
            account: profile.id,
        });
        self.registry.clear_access();
        self.bus.publish(AccountEvent::Expired {
            account: profile.id,
        });
        tracing::debug!(account = profile.id.get(), "restored a session as expired");

        Ok(Some(profile))
    }

    /// Asks the credential store whether it is reachable, and reports
    /// [`AccountEvent::CredentialStoreUnavailable`] when it is not.
    pub async fn vault_status(&self) -> AccountResult<()> {
        match self.vault.probe().await {
            Ok(()) => Ok(()),
            Err(error) => {
                if let VaultError::NoBackend { backend } = &error {
                    self.bus
                        .publish(AccountEvent::CredentialStoreUnavailable { backend });
                }

                Err(error.into())
            }
        }
    }

    /// Takes one resolved login, challenge, expiry, block, or sign-out from the
    /// host and makes it core's session.
    ///
    /// The refresh credential it carries goes to the vault before the session is
    /// claimed: a session core cannot renew is not a session core adopts.
    pub async fn adopt(&self, update: SessionUpdate) -> AccountResult<SessionState> {
        let _ticket = self.operations.tasks.admit("adopt session", None)?;
        let _session = self.gate.lock().await;

        let from = self.registry.state();
        validate_transition(from.kind(), update.kind)?;
        let known = self.guard_account(&update.profile).await?;

        if update.kind == SessionKind::Anonymous {
            let account = known
                .map(|profile| profile.id)
                .or_else(|| self.registry.account());
            self.end_session(account).await?;

            return Ok(SessionState::Anonymous);
        }

        if update.kind == SessionKind::Authenticated
            && (update.access.is_none() || update.access_expires_at.is_none())
        {
            return Err(AccountError::Transition {
                from: from.kind(),
                to: update.kind,
                reason: "an authenticated session needs the access token and its expiry",
            });
        }

        let deadline = match update.kind {
            SessionKind::Blocked => None,
            _ => update.access_expires_at,
        };
        let (account, state) = self.record(&update, deadline).await?;

        if update.kind == SessionKind::Authenticated {
            if let (Some(token), Some(expires_at)) =
                (update.access.clone(), update.access_expires_at)
            {
                self.registry.set_access(AccessGrant { token, expires_at });
                self.bus.publish(AccountEvent::SignedIn { account });
            }
        }

        Ok(state)
    }

    /// Opens a second-factor challenge for a profile and records its deadline.
    /// The code itself belongs to the host: core keeps only the fact that a
    /// challenge is outstanding and until when.
    pub async fn begin_second_factor(
        &self,
        profile: &AccountProfile,
        ttl: Duration,
    ) -> AccountResult<()> {
        let _ticket = self.operations.tasks.admit("begin second factor", None)?;
        let _session = self.gate.lock().await;

        let from = self.registry.state();
        validate_transition(from.kind(), SessionKind::AwaitingSecondFactor)?;
        self.guard_account(profile).await?;

        // A TTL too large to represent as a timestamp makes the challenge
        // already over, rather than silently outstanding forever.
        let expires_at = Utc::now()
            .checked_add_signed(chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::zero()))
            .unwrap_or_else(Utc::now);
        let mut named = profile.clone();

        let account = self
            .store
            .upsert_profile(
                profile,
                SessionKind::AwaitingSecondFactor,
                Some(expires_at),
                false,
            )
            .await?;
        named.id = account;

        self.registry.set_profile(&named);
        self.registry.set_state(SessionState::AwaitingSecondFactor {
            account,
            expires_at,
        });
        self.registry.clear_access();
        self.bus.publish(AccountEvent::SecondFactorRequired {
            account,
            expires_at,
        });

        Ok(())
    }

    /// The live access token for the current session.
    ///
    /// A session that names an account but holds no live token is moved to
    /// `Expired` and this call is refused: minting a token is the refresh
    /// coordinator's work, not something `access` invents.
    pub async fn access(&self) -> AccountResult<AccessGrant> {
        let state = self.registry.state();
        if let Some(reason) = refusal_for(state.kind()) {
            return Err(AccountError::Transition {
                from: state.kind(),
                to: SessionKind::Authenticated,
                reason,
            });
        }

        // Nothing here refreshes a token, so a token that has not expired is
        // still the session's own.
        if let Some(grant) = self.registry.live_access(Utc::now(), Duration::ZERO) {
            return Ok(grant);
        }

        Err(self.expire_session(state.kind()))
    }

    /// Ends the session: the live access token, the recorded session, and the
    /// stored refresh credential.
    ///
    /// The local part always happens. A credential store that refused to answer
    /// is still reported, because a host has to say the stored credential may
    /// remain.
    pub async fn sign_out(&self) -> AccountResult<()> {
        let _ticket = self.operations.tasks.admit("sign out", None)?;
        let _session = self.gate.lock().await;

        let account = self.registry.account();
        self.end_session(account).await
    }

    /// A session that names an account but holds no live token is expired, and
    /// the record and the `Expired` event follow it once: a caller that asks
    /// twice does not hear the same fact twice.
    fn expire_session(&self, from: SessionKind) -> AccountError {
        if let Some(account) = self.registry.account() {
            if from != SessionKind::Expired {
                self.registry.set_state(SessionState::Expired { account });
                self.bus.publish(AccountEvent::Expired { account });
            }

            return AccountError::Transition {
                from,
                to: SessionKind::Authenticated,
                reason: "this session holds no live access token",
            };
        }

        AccountError::Transition {
            from,
            to: SessionKind::Authenticated,
            reason: "there is no session to take an access token from",
        }
    }

    /// The account this database already knows for a profile, if it knows one.
    ///
    /// A live session naming another account is refused before any write: an
    /// update cannot silently switch accounts. A profile core has never seen has
    /// no core ID yet, so the ID the update itself names is what the refusal
    /// reports.
    async fn guard_account(
        &self,
        profile: &AccountProfile,
    ) -> AccountResult<Option<AccountProfile>> {
        let known = self
            .store
            .profile_by_external_ref(&profile.external_ref)
            .await?;
        let expected = known.as_ref().map_or(profile.id, |known| known.id);

        if let Some(current) = self.registry.account() {
            if current != expected {
                return Err(AccountError::AccountMismatch {
                    expected,
                    found: Some(current),
                });
            }
        }

        Ok(known)
    }

    /// Writes the profile and its session state, stores the refresh credential
    /// it carries, and only then moves the live session.
    ///
    /// The ID the database answers with replaces the one in the profile: core's
    /// session, vault entry, and challenge are keyed by it, never by an ID a host
    /// made up.
    async fn record(
        &self,
        update: &SessionUpdate,
        access_expires_at: Option<DateTime<Utc>>,
    ) -> AccountResult<(AccountId, SessionState)> {
        let mut profile = update.profile.clone();
        let account = self
            .store
            .upsert_profile(
                &profile,
                update.kind,
                access_expires_at,
                update.refresh.is_some(),
            )
            .await?;
        profile.id = account;

        if let Some(refresh) = update.refresh.as_ref() {
            if let Err(error) = self.store_credential(account, refresh).await {
                if let Err(cleared) = self.store.clear_session(account).await {
                    tracing::warn!(
                        error = %cleared,
                        "a refused credential left a session recorded"
                    );
                }

                return Err(error);
            }
        }

        let state = match update.kind {
            SessionKind::Anonymous => SessionState::Anonymous,
            SessionKind::AwaitingSecondFactor => SessionState::AwaitingSecondFactor {
                account,
                // A challenge the host gave no deadline for is already over.
                expires_at: access_expires_at.unwrap_or_else(Utc::now),
            },
            SessionKind::Authenticated => SessionState::Authenticated {
                account,
                expires_at: access_expires_at.unwrap_or_else(Utc::now),
            },
            SessionKind::Expired => SessionState::Expired { account },
            SessionKind::Blocked => SessionState::Blocked {
                account,
                reason: match &profile.ban {
                    BanStatus::Banned { reason } => BanStatus::Banned {
                        reason: reason.clone(),
                    },
                    // A host that claims a block has one, even when the profile
                    // it handed over does not say why.
                    BanStatus::NotBanned => BanStatus::Banned { reason: None },
                },
            },
        };

        self.registry.set_profile(&profile);
        self.registry.set_state(state.clone());
        self.registry.clear_access();
        self.publish_for(&state);

        Ok((account, state))
    }

    async fn store_credential(
        &self,
        account: AccountId,
        value: &SecretString,
    ) -> AccountResult<()> {
        self.vault
            .store(account, CredentialKind::RefreshToken, value)
            .await?;
        tracing::debug!(
            account = account.get(),
            credential_len = value.len(),
            "stored a refresh credential"
        );

        Ok(())
    }

    async fn end_session(&self, account: Option<AccountId>) -> AccountResult<()> {
        self.registry.end_session();

        let Some(account) = account else {
            return Ok(());
        };

        self.store.clear_session(account).await?;
        let cleared = self
            .vault
            .clear(account, CredentialKind::RefreshToken)
            .await;
        self.bus.publish(AccountEvent::SignedOut { account });

        cleared.map_err(Into::into)
    }

    fn publish_for(&self, state: &SessionState) {
        match state {
            SessionState::AwaitingSecondFactor {
                account,
                expires_at,
            } => self.bus.publish(AccountEvent::SecondFactorRequired {
                account: *account,
                expires_at: *expires_at,
            }),
            SessionState::Expired { account } => self
                .bus
                .publish(AccountEvent::Expired { account: *account }),
            SessionState::Blocked { account, reason } => self.bus.publish(AccountEvent::Blocked {
                account: *account,
                reason: reason.clone(),
            }),
            // `SignedIn` is `adopt`'s to report: it knows whether an update
            // produced a session or only recorded one.
            SessionState::Anonymous | SessionState::Authenticated { .. } => {}
        }
    }
}

fn refusal_for(kind: SessionKind) -> Option<&'static str> {
    match kind {
        SessionKind::Blocked => Some("a blocked account has no access token"),
        SessionKind::Anonymous => Some("there is no session to take an access token from"),
        SessionKind::AwaitingSecondFactor => Some("the second factor is still outstanding"),
        SessionKind::Authenticated | SessionKind::Expired => None,
    }
}
