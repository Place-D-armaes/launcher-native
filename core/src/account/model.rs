//! Provider-independent account forms and the session state machine.
//!
//! A host maps whatever its identity service returns onto these forms; core
//! never sees a request, a response, or a field name. `role` and
//! `donate_tier` are opaque strings core only displays, and `external_ref` is
//! an opaque provider account reference.
//!
//! `SessionState` is the only session fact core reports and
//! `validate_transition` is the only way it changes. A `SessionUpdate` is the
//! one form that moves it: the access token in it stays in process memory and
//! the refresh token goes to the vault, never to SQLite.
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    account::error::{AccountError, AccountResult},
    utils::secret::SecretString,
};

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(transparent)]
#[sqlx(transparent)]
pub struct AccountId(i64);

impl AccountId {
    pub fn get(self) -> i64 {
        self.0
    }
}

impl From<i64> for AccountId {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

/// Whether the provider has blocked the account, plus the reason it gave.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BanStatus {
    #[default]
    NotBanned,
    Banned {
        reason: Option<String>,
    },
}

/// What a host resolved an account to, flattened into core's own shape.
#[derive(Debug, Clone)]
pub struct AccountProfile {
    pub id: AccountId,
    pub external_ref: String,
    pub username: String,
    pub uuid: Uuid,
    pub role: String,
    pub donate_tier: Option<String>,
    pub avatar_url: Option<String>,
    pub ban: BanStatus,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum SessionKind {
    Anonymous,
    AwaitingSecondFactor,
    Authenticated,
    Expired,
    Blocked,
}

/// A live access token plus the expiry it was issued with.
#[derive(Debug, Clone)]
pub struct AccessGrant {
    pub token: SecretString,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Anonymous,
    AwaitingSecondFactor {
        account: AccountId,
        expires_at: DateTime<Utc>,
    },
    Authenticated {
        account: AccountId,
        expires_at: DateTime<Utc>,
    },
    Expired {
        account: AccountId,
    },
    Blocked {
        account: AccountId,
        reason: BanStatus,
    },
}

impl SessionState {
    pub fn kind(&self) -> SessionKind {
        match self {
            Self::Anonymous => SessionKind::Anonymous,
            Self::AwaitingSecondFactor { .. } => SessionKind::AwaitingSecondFactor,
            Self::Authenticated { .. } => SessionKind::Authenticated,
            Self::Expired { .. } => SessionKind::Expired,
            Self::Blocked { .. } => SessionKind::Blocked,
        }
    }

    /// `Anonymous` has no account, which is why a session update can name one
    /// without contradicting the current state.
    pub fn account(&self) -> Option<AccountId> {
        match self {
            Self::Anonymous => None,
            Self::AwaitingSecondFactor { account, .. }
            | Self::Authenticated { account, .. }
            | Self::Expired { account }
            | Self::Blocked { account, .. } => Some(*account),
        }
    }
}

/// One resolved login, second-factor, or refresh outcome. `kind` says which
/// state the host is claiming; the tokens say what core may hold.
#[derive(Debug, Clone)]
pub struct SessionUpdate {
    pub profile: AccountProfile,
    pub kind: SessionKind,
    pub access: Option<SecretString>,
    pub access_expires_at: Option<DateTime<Utc>>,
    pub refresh: Option<SecretString>,
}

/// The session transition table. Every state change core makes passes through
/// here first, including a state repeating itself, which is not a transition.
pub fn validate_transition(from: SessionKind, to: SessionKind) -> AccountResult<()> {
    if allowed_transition(from, to) {
        return Ok(());
    }
    Err(AccountError::Transition {
        from,
        to,
        reason: refusal_reason(from),
    })
}

fn allowed_transition(from: SessionKind, to: SessionKind) -> bool {
    match from {
        SessionKind::Anonymous => matches!(
            to,
            SessionKind::AwaitingSecondFactor | SessionKind::Authenticated | SessionKind::Blocked
        ),
        SessionKind::AwaitingSecondFactor => matches!(
            to,
            SessionKind::Authenticated | SessionKind::Anonymous | SessionKind::Blocked
        ),
        SessionKind::Authenticated => matches!(
            to,
            SessionKind::Expired | SessionKind::Blocked | SessionKind::Anonymous
        ),
        SessionKind::Expired => matches!(
            to,
            SessionKind::Authenticated | SessionKind::Blocked | SessionKind::Anonymous
        ),
        SessionKind::Blocked => to == SessionKind::Anonymous,
    }
}

fn refusal_reason(from: SessionKind) -> &'static str {
    match from {
        SessionKind::Anonymous => "an anonymous session can only gain an account or be blocked",
        SessionKind::AwaitingSecondFactor => {
            "a second-factor challenge resolves, is abandoned, or ends in a block"
        }
        SessionKind::Authenticated => {
            "an authenticated session expires, is blocked, or is signed out"
        }
        SessionKind::Expired => "an expired session is refreshed, blocked, or signed out",
        SessionKind::Blocked => "a blocked account can only be signed out",
    }
}
