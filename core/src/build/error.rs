//! Typed failure of the build subsystem.
//!
//! An error names a build or an instance. The strings here are reasons a human
//! can read — host-supplied where a host supplied them — and never a credential:
//! a build subsystem has no credential to carry.
use thiserror::Error;

use crate::{
    build::{model::BuildKey, verify::VerifyError},
    data::db::DbError,
    instance::model::InstanceId,
    operations::TaskError,
    utils::files::FileError,
};

#[derive(Error, Debug)]
pub enum BuildError {
    /// `Config::manifest_verification` is `None`: the host never chose a
    /// verification mode, so no manifest is acceptable.
    #[error("no manifest verification is configured for this launcher")]
    VerifierNotConfigured,

    #[error("a build manifest is not usable: {reason}")]
    Invalid { reason: String },

    #[error("instance {instance} was installed with {expected}, the build now requires {found}")]
    RequirementChanged {
        instance: InstanceId,
        expected: String,
        found: String,
    },

    #[error("instance {instance} already has a client directory this build cannot claim")]
    DirConflict { instance: InstanceId },

    #[error(transparent)]
    Verify(#[from] VerifyError),

    #[error("build sync failed: {0}")]
    Sync(String),

    /// A strict cleanup pass found something it must not delete on its own: a
    /// symbolic link, or two entries that differ only in case. The path is the
    /// one a host can show, relative to the client directory.
    #[error("instance {instance} cannot be reconciled at {path}: {reason}")]
    Unreconcilable {
        instance: InstanceId,
        path: String,
        reason: String,
    },

    #[error("build sync for instance {instance} was cancelled")]
    Cancelled { instance: InstanceId },

    #[error(transparent)]
    File(#[from] FileError),

    #[error("no build manifest for {0}")]
    NotFound(BuildKey),

    #[error(transparent)]
    Db(#[from] DbError),

    #[error(transparent)]
    Instance(#[from] crate::instance::error::InstanceError),

    #[error(transparent)]
    Task(#[from] TaskError),
}

pub type BuildResult<T> = Result<T, BuildError>;
