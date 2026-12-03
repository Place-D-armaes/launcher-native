//! What core reports about a session, and nothing else.
//!
//! These are the facts a host presents or reacts to. They name an account or a
//! backend; no credential, and no part of the protocol that produced them,
//! travels in an `AccountEvent`.
use chrono::{DateTime, Utc};

use crate::account::model::{AccountId, BanStatus};

/// Why a refresh failed. Core reports the shape of the failure, not the answer
/// its host's provider received.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum AccountEventKind {
    Expired,
    Unavailable,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountEvent {
    SignedIn {
        account: AccountId,
    },
    Expired {
        account: AccountId,
    },
    SignedOut {
        account: AccountId,
    },
    SecondFactorRequired {
        account: AccountId,
        expires_at: DateTime<Utc>,
    },
    TokenRefreshed {
        account: AccountId,
        expires_at: DateTime<Utc>,
    },
    RefreshFailed {
        account: AccountId,
        kind: AccountEventKind,
    },
    Blocked {
        account: AccountId,
        reason: BanStatus,
    },
    CredentialStoreUnavailable {
        backend: &'static str,
    },
}
