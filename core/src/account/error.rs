//! Typed failure of the account subsystem and of the credential vault behind it.
//!
//! An error names an account or a backend; it never carries a credential, and
//! nothing here wraps a platform error whose payload could hold secret bytes.
use thiserror::Error;

use crate::{
    account::{
        model::{AccountId, SessionKind},
        provider::ProviderError,
    },
    data::db::DbError,
    operations::TaskError,
};

#[derive(Error, Debug)]
pub enum VaultError {
    #[error("no system credential store is available on this host ({backend})")]
    NoBackend { backend: &'static str },

    #[error("stored credential for account {account} is corrupt")]
    Corrupt { account: AccountId },

    #[error("credential store access denied for account {account}")]
    Denied { account: AccountId },

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Error, Debug)]
pub enum AccountError {
    #[error("illegal session transition {from:?} -> {to:?}: {reason}")]
    Transition {
        from: SessionKind,
        to: SessionKind,
        reason: &'static str,
    },

    #[error("session update names account {expected}, current session is {found:?}")]
    AccountMismatch {
        expected: AccountId,
        found: Option<AccountId>,
    },

    #[error("no stored refresh credential for account {0}")]
    NoRefreshCredential(AccountId),

    #[error(transparent)]
    Vault(#[from] VaultError),

    #[error(transparent)]
    Provider(#[from] ProviderError),

    #[error(transparent)]
    Db(#[from] DbError),

    #[error(transparent)]
    Task(#[from] TaskError),
}

pub type AccountResult<T> = Result<T, AccountError>;
pub type VaultResult<T> = Result<T, VaultError>;
