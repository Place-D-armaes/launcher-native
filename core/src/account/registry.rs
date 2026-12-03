//! The session as it lives in this process.
//!
//! Crate-private exactly like `instance/registry.rs`: the state, the last
//! profile, and the live access grant are held here and reached from nowhere
//! else in core. The access grant is the only credential core keeps in memory,
//! and it is never written to the database.
use std::{sync::Mutex, time::Duration};

use chrono::{DateTime, Utc};

use crate::account::model::{AccessGrant, AccountId, AccountProfile, SessionState};

pub(crate) struct AccountRegistry {
    state: Mutex<SessionState>,
    profile: Mutex<Option<AccountProfile>>,
    access: Mutex<Option<AccessGrant>>,
}

impl AccountRegistry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(SessionState::Anonymous),
            profile: Mutex::new(None),
            access: Mutex::new(None),
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_state(&self, state: SessionState) {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    }

    pub fn account(&self) -> Option<AccountId> {
        self.state().account()
    }

    pub fn profile(&self) -> Option<AccountProfile> {
        self.profile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_profile(&self, profile: &AccountProfile) {
        *self
            .profile
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(profile.clone());
    }

    pub fn access(&self) -> Option<AccessGrant> {
        self.access
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_access(&self, grant: AccessGrant) {
        *self
            .access
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(grant);
    }

    pub fn clear_access(&self) {
        *self
            .access
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// The live grant, while it is still further than `margin` from its expiry.
    /// A grant that is about to expire is not live: using it means the caller
    /// is handed a token the provider may already refuse.
    pub fn live_access(&self, now: DateTime<Utc>, margin: Duration) -> Option<AccessGrant> {
        if !matches!(self.state(), SessionState::Authenticated { .. }) {
            return None;
        }

        let grant = self.access()?;
        (grant.expires_at > now + chrono::Duration::from_std(margin).ok()?).then_some(grant)
    }

    /// Sign-out, from the registry's side: no session, no access token. The
    /// last profile is kept — a sign-out does not erase what the provider said
    /// about the account.
    pub fn end_session(&self) {
        self.set_state(SessionState::Anonymous);
        self.clear_access();
    }
}

impl Default for AccountRegistry {
    fn default() -> Self {
        Self::new()
    }
}
