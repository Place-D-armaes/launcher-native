// Error DTOs stay nameable even though lifecycle implementations are private.
pub use super::{
    download::{
        artifacts::error::{ArtifactError, ArtifactVerificationPhase},
        assets::AssetSyncError,
        error::DownloadError,
        manifest::ManifestError,
        sync::SyncError,
    },
    init::error::InitError,
};
use crate::{
    data::db::DbError,
    instance::{launch::LaunchError, model::InstanceId},
    java::error::JavaError,
    modloader::error::ModloaderError,
    utils::files::FileError,
    version::error::VersionError,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum InstanceError {
    #[error("instance {0} is busy")]
    Busy(InstanceId),

    #[error(transparent)]
    Task(#[from] crate::utils::jobs::supervisor::TaskError),

    #[error("instance worker did not deliver a result: {0}")]
    WorkerResult(#[from] async_channel::RecvError),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Manifest(#[from] crate::instance::download::manifest::ManifestError),
    #[error("Failed to create new instance: {0}")]
    CreationFailed(String),

    #[error("Failed to run instance: {0}")]
    RunFailed(String),

    #[error("Instance {0} has an unfinished content installation and requires recovery")]
    ContentRecoveryPending(InstanceId),

    #[error("could not verify installed mods for instance {id}: {source}")]
    ContentInventory {
        id: InstanceId,
        #[source]
        source: crate::instance::content::error::ContentError,
    },

    #[error("could not list mods in {}: {source}", path.display())]
    ModInventory {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid effective memory range: minimum {min_mib} MiB, maximum {max_mib} MiB")]
    InvalidMemoryRange { min_mib: i64, max_mib: i64 },

    #[error("invalid JVM arguments: unclosed quotes or trailing escape")]
    InvalidJvmArguments,

    #[error("rename failed: {0}")]
    RenameFailed(String),

    #[error("Instance id not found: {0}")]
    NotFound(InstanceId),

    #[error("Instance {0} has no completed installation; install or repair it before launch")]
    NotInstalled(InstanceId),

    #[error("Failed to register instance: {0}")]
    RegistrationFailed(String),

    #[error("Name of the instance is already taken")]
    NameTaken,

    #[error("Failed to generate manifest for instance: {0}")]
    ManifestGenerationFailed(String),

    #[error("Failed to create instance directory: {0}")]
    DirCreationFailed(String),

    #[error("Failed to get home direcory")]
    HomeDirNotFound,

    #[error("Paths is not initialized")]
    PathsNotInitialized,

    #[error("Failed to retrieve instance version")]
    VersionNotAvailable,

    #[error("No java runtime selected for instance {0}")]
    JavaRuntimeNotSelected(InstanceId),

    #[error("Java runtime {0} is not registered or no longer exists")]
    JavaRuntimeMissing(i64),

    #[error("Failed to convert into JSON: {0}")]
    JSONConstructionFailed(#[from] serde_json::Error),

    #[error(transparent)]
    Java(#[from] JavaError),

    #[error(transparent)]
    Version(#[from] VersionError),

    #[error(transparent)]
    Launch(#[from] LaunchError),

    /// A [`launch::gate::LaunchGate`] refused this instance. The reason is the
    /// refusal as its author stated it: core adds no judgement of its own here,
    /// and a launch that nothing refuses never reaches this variant.
    #[error("instance {id} is not safe to launch: {reason}")]
    LaunchRefused { id: InstanceId, reason: String },

    #[error("Instance {0} is already running")]
    AlreadyRunning(InstanceId),

    #[error("Instance {0} is not running")]
    NotRunning(InstanceId),

    #[error(transparent)]
    DB(#[from] DbError),

    #[error(transparent)]
    Modloader(#[from] ModloaderError),

    #[error(transparent)]
    File(#[from] FileError),

    #[error(transparent)]
    Download(#[from] DownloadError),

    #[error(transparent)]
    Init(#[from] InitError),
}

pub type Result<T> = std::result::Result<T, InstanceError>;
