use std::path::PathBuf;
use thiserror::Error;

use crate::{
    instance::{download::error::DownloadError, rules::RuleError},
    utils::{files::FileError, maven::MavenCoordinateError},
};

pub type Result<T> = std::result::Result<T, ArtifactError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ArtifactVerificationPhase {
    #[error("open library root")]
    OpenRoot,
    #[error("open parent directory")]
    OpenParent,
    #[error("open file")]
    OpenFile,
    #[error("observe file identity")]
    Observe,
    #[error("read file checksum")]
    Checksum,
    #[error("revalidate file identity")]
    Revalidate,
}

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("invalid artifact metadata: {0}")]
    Invalid(String),

    #[error("unsupported artifact metadata: {0}")]
    Unsupported(String),

    #[error("checksum mismatch for {}: expected {expected}, got {actual}", path.display())]
    ChecksumMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    #[error("cannot {phase} for artifact {}: {source}", path.display())]
    Verification {
        path: PathBuf,
        phase: ArtifactVerificationPhase,
        #[source]
        source: std::io::Error,
    },

    #[error(transparent)]
    Download(#[from] DownloadError),

    #[error(transparent)]
    File(#[from] FileError),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Maven(#[from] MavenCoordinateError),

    #[error(transparent)]
    Rules(#[from] RuleError),
}

impl From<crate::utils::cancellation::Cancelled> for ArtifactError {
    fn from(error: crate::utils::cancellation::Cancelled) -> Self {
        Self::Download(error.into())
    }
}

impl ArtifactError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Download(error) if error.is_cancelled())
    }
}
