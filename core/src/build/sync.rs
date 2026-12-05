//! Proving a client directory against the manifest that owns it.
//!
//! Every file a build declares is hashed from the handle core opened for it and
//! compared with the digest the manifest stated for that path. Nothing in the
//! database stands in for that proof: a recorded pass says what core saw at one
//! moment, and a launch asks what the directory holds now. So every pass re-derives
//! the answer from bytes, which is also why the download phase is told that no
//! file is already cached.
//!
//! The order of the reads is the discipline `instance::launch::resolved` uses for
//! installed libraries: open the entry through the held directory, take its
//! identity and stamp, hash that same open file, then re-read the identity from the
//! handle and confirm the directory still points at it. A file swapped between the
//! hash and the answer is therefore refused rather than reported.
//!
//! A declared path that is absent is `Missing`; one whose bytes answer another
//! digest is `Mismatched`. Both are data for the download phase, not failures of
//! this one. What is a failure is a declared path held by something core cannot
//! hash — a folder or a symbolic link — because the manifest calls it a file and
//! core does not follow links out of the directory it holds.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use async_trait::async_trait;

use crate::{
    build::{
        error::{BuildError, BuildResult},
        model::{BuildFile, BuildManifest, VerifiedFile},
    },
    data::{
        db::DbError,
        registry::operation::{
            handle::OperationHandle,
            message::{
                stage::{OperationStage, StageResult},
                status::Outcome,
            },
        },
    },
    instance::{download::sync::SyncStore, model::InstanceId},
    utils::{
        cancellation::Cancellation,
        download::{Downloadable, HashAlgorithm},
        files::{
            self as files,
            directory::{Directory, EntryKind, FileObservation},
            FileError,
        },
    },
};

/// What one pass found, file by file.
#[derive(Debug)]
pub(crate) struct Verification {
    /// Declared files whose bytes are what their manifest stated.
    pub(crate) verified: Vec<VerifiedFile>,
    /// Declared files the download phase has to account for.
    pub(crate) incomplete: Vec<Incomplete>,
}

/// A declared file that is not in place, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Incomplete {
    Missing { file: BuildFile },
    Mismatched { file: BuildFile, actual: String },
}

impl Incomplete {
    /// The declaration this phase has to download.
    pub(crate) fn file(&self) -> &BuildFile {
        match self {
            Self::Missing { file } | Self::Mismatched { file, .. } => file,
        }
    }
}

/// Hashes every declared file and sorts it into the two sets.
///
/// Progress is counters on the operation stage: `current` is how many declared
/// files this pass has answered for, and a file that needs no network still counts
/// as progress, because reading it is what proved it.
pub(crate) fn verify(
    instance: InstanceId,
    client: &Arc<Directory>,
    manifest: &BuildManifest,
    op: &OperationHandle,
    stage: OperationStage,
    cancel: &Cancellation,
) -> BuildResult<Verification> {
    op.start_stage_determinable(stage.clone());
    let started = Instant::now();

    let mut verified: Vec<VerifiedFile> = Vec::with_capacity(manifest.files.len());
    let mut incomplete: Vec<Incomplete> = Vec::new();

    for (index, file) in manifest.files.iter().enumerate() {
        cancelled(cancel, instance)?;
        match observe(instance, client, file)? {
            Observed::Verified(proved) => verified.push(proved),
            Observed::Incomplete(state) => incomplete.push(state),
        }
        op.update_stage(stage.clone(), index + 1, manifest.files.len(), None);
    }

    op.complete_stage(StageResult {
        status: Outcome::Completed,
        stage,
        duration_secs: started.elapsed().as_secs_f64(),
        error: None,
    });

    Ok(Verification {
        verified,
        incomplete,
    })
}

enum Observed {
    Verified(VerifiedFile),
    Incomplete(Incomplete),
}

/// The one read of one declared path: hash it or say why it is not in place.
fn observe(
    instance: InstanceId,
    client: &Arc<Directory>,
    file: &BuildFile,
) -> BuildResult<Observed> {
    let relative = Path::new(file.path.as_str());
    let parent = match client.open_entry_parent(relative) {
        Ok(parent) => parent,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Observed::Incomplete(Incomplete::Missing {
                file: file.clone(),
            }))
        }
        Err(error) => return Err(file_error(error)),
    };
    let name = relative
        .file_name()
        .ok_or_else(|| invalid_path(file.path.as_str()))?;

    match parent.entry_kind(name) {
        Ok(EntryKind::Regular) => {}
        // The manifest calls this path a file. A folder or a link there is not a
        // file core could hash, and a link is not something core follows.
        Ok(_) => return Err(BuildError::DirConflict { instance }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Observed::Incomplete(Incomplete::Missing {
                file: file.clone(),
            }))
        }
        Err(error) => return Err(file_error(error)),
    }

    let opened = parent.open_file(name).map_err(file_error)?;
    let observation = FileObservation::read(&opened).map_err(file_error)?;
    let actual = files::sha256_open_file(&opened).map_err(file_error)?;
    observation
        .verify(parent.as_ref(), name, &opened)
        .map_err(file_error)?;

    if !actual.eq_ignore_ascii_case(&file.sha256) {
        return Ok(Observed::Incomplete(Incomplete::Mismatched {
            file: file.clone(),
            actual,
        }));
    }

    Ok(Observed::Verified(VerifiedFile {
        path: file.path.clone(),
        sha256: actual.to_ascii_lowercase(),
        size: file.size,
    }))
}

fn invalid_path(path: &str) -> BuildError {
    BuildError::Invalid {
        reason: format!("{path:?} names no file inside a client directory"),
    }
}

fn file_error(error: std::io::Error) -> BuildError {
    BuildError::File(FileError::Io(error))
}

fn cancelled(cancel: &Cancellation, instance: InstanceId) -> BuildResult<()> {
    cancel
        .check()
        .map_err(|_| BuildError::Cancelled { instance })
}

/// One declared file the download phase has to fetch.
///
/// `cache_key` names the destination, not the digest: v1 keeps one authoritative
/// copy per client path, and two paths that happen to hold equal bytes are still
/// two files a manifest declared. Keying on the digest would let the scheduler
/// deduplicate one of them away.
#[derive(Debug, Clone)]
pub(crate) struct DownloadTarget {
    name: String,
    sha256: String,
    url: String,
    relative: PathBuf,
    size: u64,
}

impl DownloadTarget {
    pub(crate) fn new(file: &BuildFile) -> Self {
        Self {
            name: file.path.as_str().to_string(),
            sha256: file.sha256.clone(),
            url: file.url.clone(),
            relative: PathBuf::from(file.path.as_str()),
            size: file.size,
        }
    }

    pub(crate) fn relative(&self) -> &Path {
        &self.relative
    }
}

impl Downloadable for DownloadTarget {
    fn get_name(&self) -> &String {
        &self.name
    }

    fn get_hash(&self) -> &String {
        &self.sha256
    }

    fn get_url(&self) -> &String {
        &self.url
    }

    fn hash_algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::Sha256
    }

    fn expected_size(&self) -> Option<u64> {
        Some(self.size)
    }

    fn cache_key(&self) -> String {
        self.relative.to_string_lossy().into_owned()
    }
}

/// A sync store for the build path: nothing is trusted from the database.
///
/// The pass proves each file by hashing it, so `cached` answers "nothing" and
/// the transfer layer fetches every file the first proof found incomplete. The
/// verified set is written once, after the second proof, by `record_verified`;
/// recording rows per download would only state what a commit is about to
/// replace.
pub(crate) struct DownloadOnlyStore;

#[async_trait]
impl SyncStore<DownloadTarget> for DownloadOnlyStore {
    async fn cached(&self, _wanted: &[DownloadTarget]) -> Result<HashSet<String>, DbError> {
        Ok(HashSet::new())
    }

    async fn register(&self, _items: &[DownloadTarget]) -> Result<(), DbError> {
        Ok(())
    }
}
