//! What a strict folder loses, and what no folder may reach.
//!
//! A [`crate::build::model::CleanupRule`] marked `strict` makes a build
//! authoritative over one folder of a client directory: every entry the manifest
//! does not declare is removed there, which is what keeps a managed client
//! directory *this build* rather than whatever its previous content left behind.
//! Three limits keep that authority narrow, and this module is where all three
//! are enforced:
//!
//! * only `EntryKind::Regular` is unlinked. A folder core does not declare is
//!   left where it is: removing a tree is a decision no manifest stated.
//! * a symbolic link is refused and never followed. Core removes bytes it can
//!   name inside the directory it holds; a link names something past that
//!   boundary, so the pass stops instead of reaching through it.
//! * core's own markers — `.sonata-*` staging, native and detached-capture
//!   directories, staged `*.part` downloads, the layout lock — are not cleanup's
//!   to take. `utils::download::sweep` and instance content staging own their
//!   recovery, and removing their state would corrupt a job this pass never saw.
//!
//! A rule marked `strict: false` names a folder a build contributes files to but
//! is not authoritative over, so nothing here touches it.
//!
//! Enumeration and removal both run through one held [`Directory`]:
//! `open_relative` refuses `..`, an absolute path, and a parent that moved while
//! its child was being decided about, so no manifest path reaches outside the
//! client directory it was written for. Progress is counters on the operation
//! stage: a destructive phase must be visible, and an entry removed is not a
//! status a host needs to name.

use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io,
    path::Path,
    sync::Arc,
    time::Instant,
};

use crate::{
    build::{
        error::{BuildError, BuildResult},
        model::BuildManifest,
    },
    data::registry::operation::{
        handle::OperationHandle,
        message::{
            stage::{OperationStage, StageResult},
            status::Outcome,
        },
    },
    instance::model::InstanceId,
    utils::{
        cancellation::Cancellation,
        download::sweep::is_partial,
        files::{
            directory::{Directory, EntryKind},
            FileError,
        },
    },
};

/// Names directly under `folder` that the manifest declares as its files.
///
/// A declared path deeper than one segment marks only its first segment: the
/// folder below `folder` is a folder, and a folder is never this pass's to remove.
fn declared_under(manifest: &BuildManifest, folder: &str) -> HashSet<String> {
    let prefix = format!("{folder}/");

    manifest
        .files
        .iter()
        .filter_map(|file| {
            let rest = file.path.as_str().strip_prefix(prefix.as_str())?;
            Some(
                rest.split('/')
                    .next()
                    .unwrap_or(rest)
                    .to_string(),
            )
        })
        .collect()
}

/// Entries of one strict folder that this build does not declare, in the
/// directory that holds them.
///
/// The folder is opened relative to the client directory and a folder a manifest
/// names but the client does not have answers nothing: there is nothing there to
/// remove. A case-fold collision or a symbolic link is refused here, before any
/// entry is removed, because both mean this pass cannot know what it would be
/// deleting.
fn undeclared(
    instance: InstanceId,
    client: &Arc<Directory>,
    manifest: &BuildManifest,
) -> BuildResult<Vec<(Arc<Directory>, OsString)>> {
    let mut foreign: Vec<(Arc<Directory>, OsString)> = Vec::new();

    for rule in manifest.cleanup.iter().filter(|rule| rule.strict) {
        let folder = match client.open_optional(Path::new(rule.folder.as_str()))
            .map_err(file_error)?
        {
            Some(folder) => folder,
            None => continue,
        };
        let declared = declared_under(manifest, rule.folder.as_str());

        let mut folded: HashMap<String, OsString> = HashMap::new();
        for name in folder.entry_names().map_err(file_error)? {
            let shown = format!("{}/{}", rule.folder, name.to_string_lossy());
            let fold = name.to_string_lossy().to_ascii_lowercase();
            if let Some(other) = folded.get(&fold) {
                return Err(unreconcilable(
                    instance,
                    shown,
                    format!(
                        "{other} and {name} collide once case is folded",
                        other = other.to_string_lossy(),
                        name = name.to_string_lossy()
                    ),
                ));
            }
            folded.insert(fold, name.clone());

            match folder.entry_kind(name.as_os_str()).map_err(file_error)? {
                EntryKind::Directory => continue,
                EntryKind::Link => {
                    return Err(unreconcilable(
                        instance,
                        shown,
                        "a symbolic link stands where this build is authoritative".to_string(),
                    ))
                }
                EntryKind::Regular => {}
            }

            if declared.contains(name.to_string_lossy().as_ref()) || core_owned(name.as_os_str()) {
                continue;
            }
            foreign.push((folder.clone(), name));
        }
    }

    Ok(foreign)
}

/// Removes every entry the manifest does not declare from each strict folder and
/// reports how many went.
pub(crate) fn reconcile(
    instance: InstanceId,
    client: &Arc<Directory>,
    manifest: &BuildManifest,
    op: &OperationHandle,
    stage: OperationStage,
    cancel: &Cancellation,
) -> BuildResult<usize> {
    op.start_stage_determinable(stage.clone());
    let started = Instant::now();
    let foreign = undeclared(instance, client, manifest)?;
    let total = foreign.len();

    let mut removed = 0usize;
    for (folder, name) in foreign {
        cancelled(cancel, instance)?;
        folder.unlink(name.as_os_str()).map_err(file_error)?;
        removed += 1;
        op.update_stage(stage.clone(), removed, total, None);
    }

    op.complete_stage(StageResult {
        status: Outcome::Completed,
        stage,
        duration_secs: started.elapsed().as_secs_f64(),
        error: None,
    });

    Ok(removed)
}

/// Core's own markers, which no build declares and no build pass removes.
fn core_owned(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();

    bytes.starts_with(b".sonata-")
        || bytes == b".launcher-content.lock"
        || is_partial(Path::new(name))
}

fn unreconcilable(instance: InstanceId, path: String, reason: String) -> BuildError {
    BuildError::Unreconcilable {
        instance,
        path,
        reason,
    }
}

fn file_error(error: io::Error) -> BuildError {
    BuildError::File(FileError::Io(error))
}

fn cancelled(cancel: &Cancellation, instance: InstanceId) -> BuildResult<()> {
    cancel.check().map_err(|_| BuildError::Cancelled { instance })
}
