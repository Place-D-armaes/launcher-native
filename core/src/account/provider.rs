//! The one thing core asks of a host's identity service.
//!
//! Core keeps the refresh credential and the session state; the host owns the
//! protocol that turns a stored credential into a new access token. A provider
//! receives that credential and answers with the same `SessionUpdate` a resolved
//! login produces: no transport, no provider field names, and no part of the
//! exchange beyond the session forms.
//!
//! A host adapter maps its own failure onto these three shapes. An expired,
//! revoked, or refused credential is `CredentialRejected`, never a transport
//! string: core ends the session on a refusal and retries only an unavailability
//! the service itself named. A transport string is host-supplied text, so it
//! carries the reason a human can read and never a credential.
use std::time::Duration;

use async_trait::async_trait;

use crate::{account::model::SessionUpdate, utils::secret::SecretString};

#[derive(Debug, Clone, thiserror::Error)]
pub enum ProviderError {
    #[error("credential rejected by the identity service")]
    CredentialRejected,

    #[error("identity service unavailable, retry after {0:?}")]
    TemporarilyUnavailable(Duration),

    #[error("identity provider transport failure: {0}")]
    Transport(String),
}

#[async_trait]
pub trait IdentityProvider: Send + Sync {
    /// Trades the stored refresh credential for a new session.
    ///
    /// The answer is `Authenticated`, with the access token and its expiry, and
    /// the next refresh credential whenever the service rotated it. The profile
    /// it names is the account core already holds: core keeps its own account ID
    /// and never follows a provider to another account.
    async fn refresh(&self, refresh: &SecretString) -> Result<SessionUpdate, ProviderError>;
}
