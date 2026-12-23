//! Single-flight access-token renewal through the host's identity provider.
//!
//! This is the only place core mints a session's access token.
//! `AccountService::access` comes here whenever the live token is inside
//! [`REFRESH_MARGIN`] or gone, and one account has one renewal in flight: a
//! caller that arrives while a renewal is running waits for it and takes the
//! token it produced, so a host that asks twice does not call its provider
//! twice.
//!
//! The worker is admitted as `"account token refresh"`, so
//! `GlobalState::shutdown()` seals it and awaits its answer. A failure is a
//! session outcome, never a half-renewed session: `TemporarilyUnavailable` is
//! retried once and then ends the session `Expired`, `CredentialRejected` ends
//! it at once, and in both cases the stored refresh credential stays where it
//! is until the host signs out.
use std::{sync::Arc, time::Duration};

use async_std::sync::Mutex;
use chrono::Utc;

use crate::{
    account::{
        error::{AccountError, AccountResult},
        event::{AccountEvent, AccountEventKind},
        model::{AccessGrant, AccountId, AccountProfile, BanStatus, SessionKind, SessionState},
        provider::{IdentityProvider, ProviderError},
        registry::AccountRegistry,
        storage::DbAccountStore,
        vault::{CredentialKind, CredentialVault},
    },
    bus::EventBus,
    data::registry::operation::OperationRegistry,
    operations::TaskError,
    utils::{cancellation::Cancellation, secret::SecretString},
};

/// An access token with less than this left is renewed rather than handed out:
/// handing it over means the caller may be given a token the provider has
/// already stopped accepting.
pub(crate) const REFRESH_MARGIN: Duration = Duration::from_secs(30);

/// The longest core waits before retrying a refresh the identity service
/// deferred. A provider asking for longer is retried after this cap instead —
/// a launcher that is being used does not sit idle for an hour waiting for a
/// token it needs now.
const RETRY_WAIT_LIMIT: Duration = Duration::from_secs(30);

/// Why a renewal started. It is traced, never put on the bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshReason {
    /// The session holds a token that is about to be over.
    MarginExpired,
    /// The host asked for a token and this process holds none.
    HostRequested,
    /// The identity service deferred the attempt core is repeating.
    ProviderRetried,
}

/// A provider answer core has accepted, in the shapes core owns.
struct Renewal {
    profile: AccountProfile,
    grant: AccessGrant,
    refresh: Option<SecretString>,
}

enum RefreshAnswer {
    Authenticated(Renewal),
    Blocked {
        profile: AccountProfile,
        refresh: Option<SecretString>,
    },
}

#[derive(Clone)]
pub(crate) struct RefreshCoordinator {
    registry: Arc<AccountRegistry>,
    store: Arc<DbAccountStore>,
    vault: Arc<dyn CredentialVault>,
    provider: Option<Arc<dyn IdentityProvider>>,
    gate: Arc<Mutex<()>>,
    flight: Arc<Mutex<()>>,
    bus: EventBus,
    operations: Arc<OperationRegistry>,
}

impl RefreshCoordinator {
    pub(crate) fn new(
        registry: Arc<AccountRegistry>,
        store: Arc<DbAccountStore>,
        vault: Arc<dyn CredentialVault>,
        provider: Option<Arc<dyn IdentityProvider>>,
        gate: Arc<Mutex<()>>,
        bus: EventBus,
        operations: Arc<OperationRegistry>,
    ) -> Self {
        Self {
            registry,
            store,
            vault,
            provider,
            gate,
            flight: Arc::new(Mutex::new(())),
            bus,
            operations,
        }
    }

    /// The session's access token, renewed through the configured provider when
    /// this process cannot still use the one it holds.
    pub(crate) async fn acquire(&self, reason: RefreshReason) -> AccountResult<AccessGrant> {
        if let Some(grant) = self.registry.live_access(Utc::now(), REFRESH_MARGIN) {
            return Ok(grant);
        }

        let _flight = self.flight.lock().await;
        // A renewal that started before this caller waited is already this
        // session's token.
        if let Some(grant) = self.registry.live_access(Utc::now(), REFRESH_MARGIN) {
            return Ok(grant);
        }

        let renewing = match (self.provider.clone(), self.registry.account()) {
            (Some(provider), Some(account)) => {
                let stored = self
                    .vault
                    .load(account, CredentialKind::RefreshToken)
                    .await?;

                stored.map(|refresh| (provider, account, refresh))
            }
            _ => None,
        };

        let Some((provider, account, refresh)) = renewing else {
            // Nothing to renew with. A token core cannot renew is still the
            // session's own until that token is over, and after that the session
            // is expired rather than tokenless.
            if let Some(grant) = self.registry.live_access(Utc::now(), Duration::ZERO) {
                return Ok(grant);
            }

            return Err(self.expire_and_refuse().await);
        };

        let reason = match (self.registry.state(), self.registry.access()) {
            (SessionState::Authenticated { .. }, Some(_)) => RefreshReason::MarginExpired,
            _ => reason,
        };
        tracing::debug!(account = account.get(), ?reason, "renewing an access token");

        let cancel = Cancellation::new();
        let token = cancel.clone();
        let worker = self.clone();
        let handle =
            self.operations
                .tasks
                .spawn("account token refresh", Some(cancel), async move {
                    worker
                        .renew(provider, account, refresh, reason, token)
                        .await
                })?;

        handle.await.map_err(AccountError::Task)?
    }

    /// One attempt, and for a deferral the provider named exactly one more.
    async fn renew(
        &self,
        provider: Arc<dyn IdentityProvider>,
        account: AccountId,
        refresh: SecretString,
        reason: RefreshReason,
        cancel: Cancellation,
    ) -> AccountResult<AccessGrant> {
        let mut reason = reason;

        loop {
            let error = match self.attempt(&provider, &refresh).await {
                Ok(RefreshAnswer::Authenticated(renewal)) => {
                    return self.apply(account, renewal).await
                }
                Ok(RefreshAnswer::Blocked { profile, refresh }) => {
                    return self.apply_blocked(account, profile, refresh).await
                }
                Err(error) => error,
            };

            // A provider that named a wait is worth waiting for once. A refusal,
            // a transport failure, or a second deferral ends the session.
            let delay = match &error {
                ProviderError::TemporarilyUnavailable(delay)
                    if reason != RefreshReason::ProviderRetried =>
                {
                    Some(*delay)
                }
                _ => None,
            };

            let Some(delay) = delay else {
                return Err(self.give_up(account, error).await);
            };
            if cancel.is_cancelled() || !wait_until(delay, &cancel).await {
                // Core was told to stop: expiring a session nobody will read is
                // not an outcome.
                return Err(AccountError::Task(TaskError::ShuttingDown));
            }

            tracing::debug!(
                account = account.get(),
                reason = ?RefreshReason::ProviderRetried,
                "retrying a deferred token refresh once"
            );
            reason = RefreshReason::ProviderRetried;
        }
    }

    /// Calls the host's provider and keeps only an answer that is a usable
    /// session for the account core holds.
    async fn attempt(
        &self,
        provider: &Arc<dyn IdentityProvider>,
        refresh: &SecretString,
    ) -> Result<RefreshAnswer, ProviderError> {
        let update = provider.refresh(refresh).await?;

        if update.kind == SessionKind::Blocked {
            if let Some(held) = self.registry.profile() {
                if held.external_ref != update.profile.external_ref {
                    return Err(ProviderError::Transport(
                        "the identity provider answered for another account".into(),
                    ));
                }
            }
            return Ok(RefreshAnswer::Blocked {
                profile: update.profile,
                refresh: update.refresh,
            });
        }

        if update.kind != SessionKind::Authenticated {
            return Err(ProviderError::Transport(
                "the identity provider did not answer with a session".into(),
            ));
        }
        let (Some(token), Some(expires_at)) = (update.access.clone(), update.access_expires_at)
        else {
            return Err(ProviderError::Transport(
                "the identity provider answered without an access token".into(),
            ));
        };
        if token.is_empty() {
            return Err(ProviderError::Transport(
                "the identity provider answered with an empty access token".into(),
            ));
        }
        // A token that is already over is the credential's own failure, however
        // the service packaged it.
        if expires_at <= Utc::now() {
            return Err(ProviderError::CredentialRejected);
        }
        if let Some(held) = self.registry.profile() {
            if held.external_ref != update.profile.external_ref {
                return Err(ProviderError::Transport(
                    "the identity provider answered for another account".into(),
                ));
            }
        }

        Ok(RefreshAnswer::Authenticated(Renewal {
            profile: update.profile,
            grant: AccessGrant { token, expires_at },
            refresh: update.refresh,
        }))
    }

    /// Commits a provider reported account block and refuses the access request.
    async fn apply_blocked(
        &self,
        account: AccountId,
        mut profile: AccountProfile,
        refresh: Option<SecretString>,
    ) -> AccountResult<AccessGrant> {
        let _session = self.gate.lock().await;
        let state = self.registry.state();
        if self.registry.account() != Some(account)
            || !matches!(
                state.kind(),
                SessionKind::Authenticated | SessionKind::Expired
            )
        {
            return Err(AccountError::AccountMismatch {
                expected: account,
                found: self.registry.account(),
            });
        }

        profile.id = account;
        if matches!(&profile.ban, BanStatus::NotBanned) {
            profile.ban = BanStatus::Banned { reason: None };
        }
        let reason = profile.ban.clone();
        self.registry.set_profile(&profile);
        self.registry.clear_access();
        self.registry.set_state(SessionState::Blocked {
            account,
            reason: reason.clone(),
        });
        self.bus.publish(AccountEvent::Blocked {
            account,
            reason: reason.clone(),
        });

        self.store
            .upsert_profile(&profile, SessionKind::Blocked, None, refresh.is_some())
            .await?;
        if let Some(rotated) = refresh.as_ref() {
            // A failed vault rotation keeps the previous credential, while the
            // in-memory and database states continue to refuse access.
            self.store_credential(account, rotated).await?;
        }

        Err(AccountError::Transition {
            from: SessionKind::Blocked,
            to: SessionKind::Authenticated,
            reason: "a blocked account has no access token",
        })
    }

    /// Claims a renewed token as core's session: the recorded row, the rotated
    /// credential, the live grant, and the `TokenRefreshed` event move together,
    /// in the order that never leaves a session core cannot renew.
    async fn apply(&self, account: AccountId, renewal: Renewal) -> AccountResult<AccessGrant> {
        let _session = self.gate.lock().await;

        // The provider was answering while the session could move. A sign-out or
        // a block that happened in the meantime is not overwritten by a token.
        let state = self.registry.state();
        if self.registry.account() != Some(account)
            || !matches!(
                state.kind(),
                SessionKind::Authenticated | SessionKind::Expired
            )
        {
            return Err(AccountError::AccountMismatch {
                expected: account,
                found: self.registry.account(),
            });
        }

        let expires_at = renewal.grant.expires_at;
        let mut profile = renewal.profile;
        // Core's own ID, never the one a provider answer carried.
        profile.id = account;

        self.store
            .upsert_profile(
                &profile,
                SessionKind::Authenticated,
                Some(expires_at),
                renewal.refresh.is_some(),
            )
            .await?;

        if let Some(rotated) = renewal.refresh.as_ref() {
            if let Err(error) = self.store_credential(account, rotated).await {
                // The rotation did not land, so the renewed session is not
                // claimed: a session core cannot renew is one core does not
                // hold. What the credential store already has stays where it is,
                // for the host to sign out from.
                if let Err(recorded) = self
                    .store
                    .upsert_profile(&profile, SessionKind::Expired, None, true)
                    .await
                {
                    tracing::warn!(
                        error = %recorded,
                        "a refused credential left a session recorded"
                    );
                }
                self.registry.clear_access();
                self.registry.set_state(SessionState::Expired { account });
                self.bus.publish(AccountEvent::Expired { account });

                return Err(error);
            }
        }

        self.registry.set_profile(&profile);
        self.registry.set_state(SessionState::Authenticated {
            account,
            expires_at,
        });
        self.registry.set_access(renewal.grant.clone());
        self.bus.publish(AccountEvent::TokenRefreshed {
            account,
            expires_at,
        });

        Ok(renewal.grant)
    }

    /// Ends the session after a refresh that did not produce a token: the live
    /// token is gone, the record says `expired`, and the stored credential is
    /// left where it is for the host to sign out from.
    async fn give_up(&self, account: AccountId, error: ProviderError) -> AccountError {
        let kind = match error {
            ProviderError::CredentialRejected => AccountEventKind::Rejected,
            ProviderError::TemporarilyUnavailable(_) | ProviderError::Transport(_) => {
                AccountEventKind::Unavailable
            }
        };
        let _session = self.gate.lock().await;

        if self.registry.account() == Some(account) {
            let profile = self.registry.profile();
            self.registry.clear_access();

            if self.registry.state().kind() != SessionKind::Expired {
                self.registry.set_state(SessionState::Expired { account });
                self.bus.publish(AccountEvent::Expired { account });
            }

            if let Some(profile) = profile {
                if let Err(error) = self
                    .store
                    .upsert_profile(&profile, SessionKind::Expired, None, true)
                    .await
                {
                    tracing::warn!(
                        error = %error,
                        "a failed refresh left the recorded session as it was"
                    );
                }
            }
        }

        self.bus
            .publish(AccountEvent::RefreshFailed { account, kind });
        // The shape of the failure, never its text: a transport string is
        // host-supplied and core does not repeat host text into a log.
        tracing::debug!(
            account = account.get(),
            kind = event_shape(kind),
            "an access token refresh failed"
        );

        AccountError::Provider(error)
    }

    /// A session this process cannot renew is expired, once: the state, the
    /// event, and the refusal move together, under the same session gate an
    /// `adopt` takes.
    async fn expire_and_refuse(&self) -> AccountError {
        let _session = self.gate.lock().await;
        let from = self.registry.state().kind();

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
            "stored a rotated refresh credential"
        );

        Ok(())
    }
}

/// Waits the delay the identity service asked for, and reports whether the
/// retry may happen at all: `false` when core was told to stop first.
async fn wait_until(delay: Duration, cancel: &Cancellation) -> bool {
    async_std::future::timeout(delay.min(RETRY_WAIT_LIMIT), cancel.cancelled())
        .await
        .is_err()
}

const fn event_shape(kind: AccountEventKind) -> &'static str {
    match kind {
        AccountEventKind::Expired => "expired",
        AccountEventKind::Unavailable => "unavailable",
        AccountEventKind::Rejected => "rejected",
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
