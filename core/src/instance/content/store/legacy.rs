//! Detach files published by the old hardlink installer.
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::super::{file_evidence::FileEvidence, storage};
use crate::{
    data::{db::Database, layout::LauncherPaths, ownership::LayoutLease},
    instance::{
        activity::InstanceActivity,
        content::{error::Result, inventory, journal::Placement, model::ContentKind},
        model::InstanceId,
    },
    utils::files::{self, digest::FileStamp, directory::Directory, identity::FileIdentity},
    utils::{
        cancellation::Cancellation,
        jobs::supervisor::Tasks,
        object_store::{ObjectStore, StoreAccess},
    },
};

#[derive(sqlx::FromRow, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct LegacyPlacement {
    id: i64,
    object_id: i64,
    instance_id: InstanceId,
    dir: String,
    relative_path: String,
    path_key: Vec<u8>,
    sha256: String,
    kind: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DetachIntent {
    original: LegacyPlacement,
    destination: String,
    witness: uuid::Uuid,
    file_identity: String,
    sha256: String,
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<DetachCapture>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DetachCapture {
    directory_identity: String,
    previous_identity: String,
}

const CAPTURE_DIRECTORY: &str = ".sonata-legacy-detach";

impl DetachIntent {
    fn previous_name(&self) -> String {
        format!("{}.previous", self.witness)
    }

    fn witness_name(&self) -> String {
        format!(".sonata-detach-{}.pending", self.witness)
    }
}

pub(in crate::instance::content) async fn detach_registered_links(
    db: Arc<Database>,
    paths: Arc<LauncherPaths>,
    activity: Arc<InstanceActivity>,
    store: Arc<ObjectStore>,
    ownership: Arc<LayoutLease>,
    tasks: &Tasks,
) -> Result<()> {
    tasks
        .spawn("legacy hardlink migration", None, async move {
            // Already admitted migration owns lifetime locks, CAS access, blocking
            // copies and SQL completion even if its bootstrap caller disappears.
            let access = store.access(&Cancellation::new()).await?;
            let result = migrate(&db, &paths, &activity, &access, &ownership).await;
            if let Err(error) = &result {
                tracing::warn!(%error, "legacy hardlink migration failed");
            }
            result
        })?
        .await?
}

async fn migrate(
    db: &Database,
    paths: &LauncherPaths,
    activity: &InstanceActivity,
    store: &StoreAccess,
    ownership: &LayoutLease,
) -> Result<()> {
    let placements: Vec<LegacyPlacement> = sqlx::query_as(
        "SELECT content.id, content.object_id, content.instance_id, instance.dir,
                content.relative_path, content.path_key, object.sha256, content.kind
         FROM instance_content AS content
         JOIN instances AS instance ON instance.id=content.instance_id
         JOIN content_objects AS object ON object.id=content.object_id
         WHERE content.placement=?",
    )
    .bind(Placement::Hardlink)
    .fetch_all(&db.pool)
    .await?;

    for placement in placements {
        let _activity = match activity.reserve_content_change(placement.instance_id) {
            Ok(guard) => guard,
            Err(error) => {
                tracing::warn!(instance = %placement.instance_id, %error, "legacy mod copy deferred");
                continue;
            }
        };
        let id = placement.id;
        let instance = match files::relative(Path::new(&placement.dir)) {
            Ok(()) => paths.instances().join(&placement.dir),
            Err(error) => {
                tracing::warn!(content_id = id, %error, "legacy content copy deferred");
                continue;
            }
        };
        let instance_directory = match ownership.open_instance_directory(&instance) {
            Ok(directory) => directory,
            Err(error) => {
                tracing::warn!(content_id = id, %error, "legacy instance directory unavailable");
                continue;
            }
        };
        if let Some(body) = sqlx::query_scalar::<_, String>(
            "SELECT intent_json FROM legacy_detach_intents WHERE binding_id=?",
        )
        .bind(id)
        .fetch_optional(&db.pool)
        .await?
        {
            let intent: DetachIntent = match serde_json::from_str(&body) {
                Ok(intent) => intent,
                Err(error) => {
                    tracing::warn!(content_id = id, %error, "corrupt legacy detach intent; skipping placement");
                    continue;
                }
            };
            if intent.original != placement {
                tracing::warn!(
                    content_id = id,
                    "legacy binding changed; previous migration deferred"
                );
                continue;
            }
            match publication_witness(&instance_directory, &intent) {
                Ok(Some(proof)) => {
                    if let Err(error) =
                        finish_detach(db, &instance_directory, &intent, &proof).await
                    {
                        tracing::warn!(content_id = id, %error, "legacy detach finalization deferred");
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(content_id = id, %error, "legacy publication witness unavailable; skipping placement");
                    continue;
                }
            }
            if intent.capture.is_some() {
                if let Err(error) = resume_publication(&instance_directory, &intent).await {
                    tracing::warn!(content_id = id, %error, "legacy publication recovery deferred");
                } else {
                    match publication_witness(&instance_directory, &intent) {
                        Ok(Some(proof)) => {
                            if let Err(error) =
                                finish_detach(db, &instance_directory, &intent, &proof).await
                            {
                                tracing::warn!(content_id = id, %error, "legacy detach finalization deferred");
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::warn!(content_id = id, %error, "legacy publication witness unavailable after resume");
                        }
                    }
                }
                continue;
            }
            // Older intents without a capture require independent proof of an
            // original hardlink before starting a fresh migration.
        }
        let root = instance_directory.clone();
        let recorded = PathBuf::from(&placement.relative_path);
        let expected = placement.sha256.clone();
        let kind = match placement.kind.as_str() {
            "mod" => ContentKind::Mod,
            "resource_pack" => ContentKind::ResourcePack,
            "shader_pack" => ContentKind::ShaderPack,
            _ => {
                tracing::warn!(content_id = id, kind = %placement.kind, "unknown legacy content kind");
                continue;
            }
        };
        let access = store.clone();
        let plan = async_std::task::spawn_blocking(move || {
            find_placement(&root, &recorded, &expected, kind, &access)
        })
        .await;
        let plan = match plan {
            Ok(Some(plan)) => plan,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(content_id = id, %error, "legacy mod copy deferred");
                continue;
            }
        };
        let Some(relative) = plan.relative_path.to_str().map(str::to_owned) else {
            continue; // SQL cannot represent this name; do not invent a lossy path.
        };
        let relocated = plan.relative_path != Path::new(&placement.relative_path);
        if relocated {
            // One inode alias is still ambiguous if several historical bindings
            // could claim it. Do not assign it to the first row returned by SQL.
            let claims: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM instance_content
                 WHERE instance_id=? AND object_id=? AND kind=? AND placement=?",
            )
            .bind(placement.instance_id)
            .bind(placement.object_id)
            .bind(&placement.kind)
            .bind(Placement::Hardlink)
            .fetch_one(&db.pool)
            .await?;
            if claims != 1 {
                continue;
            }
        }
        if let Err(error) = storage::guard_binding_aliases(
            db,
            placement.instance_id,
            &instance_directory,
            &plan.relative_path,
            Some(id),
        )
        .await
        {
            tracing::warn!(content_id = id, %error, "legacy binding deferred");
            continue;
        }
        #[cfg(test)]
        crate::instance::content::install::checkpoints::wait(
            checkpoint(paths.instances(), &placement.dir),
            "legacy-identified",
        )
        .await;
        let enabled = plan.mod_enabled;
        let name = plan
            .relative_path
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)
            .map_err(io::Error::from)?
            .to_owned();
        let directory = instance_directory.open_entry_parent(&plan.relative_path)?;
        let entry = name.clone();
        let outcome =
            async_std::task::spawn_blocking(move || stage_detach(&entry, plan, directory)).await;
        match outcome {
            Ok(Some(staged)) => {
                let intent = DetachIntent {
                    original: placement,
                    destination: relative,
                    witness: uuid::Uuid::new_v4(),
                    file_identity: FileIdentity::from_handle(&staged.file)?.storage_key(),
                    sha256: staged.sha256.clone(),
                    enabled,
                    capture: Some(DetachCapture {
                        directory_identity: staged.directory.identity()?.storage_key(),
                        previous_identity: staged.previous_identity.storage_key(),
                    }),
                };
                let source = OsStr::new(&staged.name);
                staged.verify()?;
                staged
                    .directory
                    .hard_link(source, std::ffi::OsStr::new(&intent.witness_name()))?;
                sqlx::query(
                    "INSERT INTO legacy_detach_intents(binding_id,intent_json) VALUES(?,?)
                     ON CONFLICT(binding_id) DO UPDATE SET intent_json=excluded.intent_json",
                )
                .bind(id)
                .bind(serde_json::to_string(&intent)?)
                .execute(&db.pool)
                .await?;
                drop(staged);
                let published = resume_publication(&instance_directory, &intent).await;
                if let Err(error) = published {
                    tracing::warn!(content_id = id, %error, "legacy mod publication deferred");
                    continue;
                }
                #[cfg(test)]
                migration_checkpoint(instance_directory.path(), "legacy-sql").await;
                if let Some(proof) = publication_witness(&instance_directory, &intent)? {
                    finish_detach(db, &instance_directory, &intent, &proof).await?;
                } else {
                    tracing::warn!(
                        content_id = id,
                        "legacy publication identity is unknown; completion deferred"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(content_id = id, %error, "legacy mod copy deferred"),
        }
    }
    Ok(())
}

fn create_capture_directory(parent: &Arc<Directory>) -> io::Result<Arc<Directory>> {
    let directory = match parent.create_private_child(OsStr::new(CAPTURE_DIRECTORY)) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            parent.open_relative(Path::new(CAPTURE_DIRECTORY))?
        }
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    directory.require_private()?;
    Ok(directory)
}

fn intent_directory(parent: &Arc<Directory>, intent: &DetachIntent) -> io::Result<Arc<Directory>> {
    let Some(capture) = &intent.capture else {
        return Ok(parent.clone());
    };
    let directory = parent.open_relative(Path::new(CAPTURE_DIRECTORY))?;
    #[cfg(unix)]
    directory.require_private()?;
    if directory.identity()?.storage_key() != capture.directory_identity {
        return Err(io::Error::other("legacy capture directory changed"));
    }
    Ok(directory)
}

fn verify_previous(
    file: &fs::File,
    intent: &DetachIntent,
    capture: &DetachCapture,
) -> io::Result<()> {
    if FileIdentity::from_handle(file)?.storage_key() != capture.previous_identity
        || files::sha256_open_file(file)? != intent.sha256
    {
        return Err(io::Error::other(
            "legacy predecessor identity or bytes changed",
        ));
    }
    Ok(())
}

fn optional_identity(directory: &Directory, name: &OsStr) -> io::Result<Option<FileIdentity>> {
    match directory.entry_identity(name) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn move_exclusive(
    from: &Directory,
    source: &OsStr,
    to: &Directory,
    name: &OsStr,
) -> io::Result<()> {
    #[cfg(unix)]
    return from.move_file_exclusive(source, to, name);
    #[cfg(not(unix))]
    from.publish(source, to, name)
}

async fn resume_publication(root: &Arc<Directory>, intent: &DetachIntent) -> io::Result<()> {
    let relative = Path::new(&intent.destination);
    let directory = root.open_entry_parent(relative)?;
    let name = relative.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let capture = intent.capture.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
    let private = intent_directory(&directory, intent)?;
    let witness_name = intent.witness_name();
    let witness = private.open_file(OsStr::new(&witness_name))?;
    let stamp = FileStamp::from_metadata(&witness.metadata()?);
    if FileIdentity::from_handle(&witness)?.storage_key() != intent.file_identity
        || files::sha256_open_file(&witness)? != intent.sha256
    {
        return Err(io::Error::other("legacy staged witness changed"));
    }
    let witness = FileEvidence::new(private.clone(), witness_name.clone(), witness, stamp)?;
    let previous_name = intent.previous_name();
    let previous_name = OsStr::new(&previous_name);
    match (
        optional_identity(&directory, name)?,
        optional_identity(&private, previous_name)?,
    ) {
        (Some(identity), None) if identity.storage_key() == capture.previous_identity => {
            #[cfg(test)]
            migration_checkpoint(root.path(), "legacy-before-publish").await;
            move_exclusive(&directory, name, &private, previous_name)?;
            #[cfg(test)]
            migration_checkpoint(root.path(), "legacy-after-capture").await;
        }
        (None, Some(_)) => (),
        _ => {
            return Err(io::Error::other(
                "legacy predecessor location is unconfirmed",
            ))
        }
    }
    let previous = private.open_file(previous_name);
    let verified = previous.and_then(|file| verify_previous(&file, intent, capture));
    if let Err(error) = verified {
        let _ = move_exclusive(&private, previous_name, &directory, name);
        return Err(error);
    }
    let published = witness
        .verify()
        .and_then(|()| private.link_file(OsStr::new(&witness_name), &directory, name));
    if let Err(error) = published {
        let _ = move_exclusive(&private, previous_name, &directory, name);
        return Err(error);
    }
    Ok(())
}

struct DetachEvidence {
    target: FileEvidence,
    witness: FileEvidence,
    directory: Arc<Directory>,
    identity: FileIdentity,
}

impl DetachEvidence {
    fn verify(&self) -> io::Result<()> {
        self.target.verify()?;
        self.witness.verify()
    }
}

fn publication_witness(
    root: &Arc<Directory>,
    intent: &DetachIntent,
) -> io::Result<Option<DetachEvidence>> {
    let target = Path::new(&intent.destination);
    let directory = match root.open_entry_parent(target) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let name = target
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let witness_name = intent.witness_name();
    let witness_directory = intent_directory(&directory, intent)?;
    let (file, witness) = match (
        directory.open_file(OsStr::new(name)),
        witness_directory.open_file(OsStr::new(&witness_name)),
    ) {
        (Ok(file), Ok(witness)) => (file, witness),
        (Err(error), _) | (_, Err(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(None)
        }
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };
    let identity = FileIdentity::from_handle(&file)?;
    if identity != FileIdentity::from_handle(&witness)?
        || identity.storage_key() != intent.file_identity
    {
        return Ok(None);
    }
    let (hashes, stamp) =
        files::digest::digest_open_file(&file, &Cancellation::default(), |_, _| Ok(()))?;
    if hashes.sha256 != intent.sha256 {
        return Ok(None);
    }
    Ok(Some(DetachEvidence {
        target: FileEvidence::new(directory.clone(), name.to_owned(), file, stamp.clone())?,
        witness: FileEvidence::new(witness_directory.clone(), witness_name, witness, stamp)?,
        directory: witness_directory,
        identity,
    }))
}

async fn finish_detach(
    db: &Database,
    root: &Arc<Directory>,
    intent: &DetachIntent,
    proof: &DetachEvidence,
) -> Result<()> {
    let placement = &intent.original;
    let id = placement.id;
    let destination = Path::new(&intent.destination);
    if let Err(error) =
        storage::guard_binding_aliases(db, placement.instance_id, root, destination, Some(id)).await
    {
        tracing::warn!(content_id = id, %error, "legacy completion deferred");
        return Ok(());
    }
    let relocated = destination != Path::new(&placement.relative_path);
    let matches = intent.sha256.eq_ignore_ascii_case(&placement.sha256);
    let mut transaction = db.pool.begin().await?;
    let rows = storage::binding_paths(&mut transaction, placement.instance_id).await?;
    let key = match storage::existing_binding_key(&rows, destination, Some(id)) {
        Ok(key) => key,
        Err(crate::instance::content::error::ContentError::AmbiguousBinding { .. }) => {
            return Ok(())
        }
        Err(error) => return Err(error),
    };
    let updated = sqlx::query(
                    "UPDATE instance_content SET relative_path=?, path_key=?,
                         mod_enabled=COALESCE(?,mod_enabled), presence='present', placement=?,
                         object_id=CASE WHEN ? THEN object_id ELSE NULL END,
                         preferred_provider_file_id=CASE WHEN ? THEN preferred_provider_file_id ELSE NULL END,
                         indexed_fingerprint=NULL, observed_size=NULL, observed_modified=NULL, observed_identity=NULL
                     WHERE id=? AND instance_id=? AND placement=? AND object_id=? AND relative_path=? AND path_key=? AND kind=?
                       AND NOT EXISTS(SELECT 1 FROM instance_content WHERE instance_id=? AND path_key=? AND id<>?)
                       AND (?=0 OR NOT EXISTS(SELECT 1 FROM instance_content
                           WHERE instance_id=? AND object_id=? AND kind=? AND placement=? AND id<>?))",
                )
                .bind(&intent.destination).bind(&key).bind(intent.enabled)
                .bind(if matches { Placement::Copy } else { Placement::External })
                .bind(matches).bind(matches).bind(id).bind(placement.instance_id)
                .bind(Placement::Hardlink).bind(placement.object_id).bind(&placement.relative_path)
                .bind(&placement.path_key).bind(&placement.kind)
                .bind(placement.instance_id).bind(&key).bind(id)
                .bind(relocated).bind(placement.instance_id).bind(placement.object_id)
                .bind(&placement.kind).bind(Placement::Hardlink).bind(id)
                .execute(&mut *transaction)
                .await?;
    if updated.rows_affected() != 1 {
        tracing::warn!(
            content_id = id,
            "legacy binding changed before SQL completion; reconciliation deferred"
        );
        return Ok(());
    }
    sqlx::query("DELETE FROM legacy_detach_intents WHERE binding_id=?")
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    proof.verify()?;
    if let Some(capture) = &intent.capture {
        let previous = intent.previous_name();
        match proof
            .directory
            .remove_verified_file(OsStr::new(&previous), |file| {
                verify_previous(file, intent, capture)
            }) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    proof.verify()?;
    transaction.commit().await?;
    let name = intent.witness_name();
    let cleanup = proof
        .directory
        .remove_verified_file(OsStr::new(&name), |file| {
            if FileIdentity::from_handle(file)? != proof.identity {
                return Err(io::Error::other("legacy migration witness changed"));
            }
            Ok(())
        });
    if let Err(error) = cleanup {
        tracing::warn!(content_id = id, %error, "could not remove legacy migration witness");
    }
    Ok(())
}

struct MigrationPlan {
    relative_path: PathBuf,
    stamp: FileStamp,
    mod_enabled: Option<bool>,
    object_name: std::ffi::OsString,
    object_directory: Arc<Directory>,
    identity: FileIdentity,
    _object_handle: fs::File,
}

fn find_placement(
    instance: &Arc<Directory>,
    recorded: &Path,
    expected: &str,
    kind: ContentKind,
    store: &StoreAccess,
) -> Result<Option<MigrationPlan>> {
    let recorded_file = match instance.open_entry_file(recorded) {
        Ok(file) => Some(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let object = store.path_for(expected)?;
    let relative = object
        .strip_prefix(store.root())
        .map_err(io::Error::other)?;
    let object_name = relative
        .file_name()
        .ok_or(io::Error::from(io::ErrorKind::InvalidInput))?
        .to_owned();
    let (object_directory, object_handle) = match store
        .directory()
        .open_entry_parent(relative)
        .and_then(|directory| {
            directory
                .open_file(&object_name)
                .map(|file| (directory, file))
        }) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let identity = FileIdentity::from_handle(&object_handle)?;
    object_directory.verify_file(&object_name, identity)?;
    if let Some(file) = recorded_file {
        if FileIdentity::from_handle(&file)? != identity {
            return Ok(None);
        }
        return Ok(Some(MigrationPlan {
            relative_path: recorded.to_owned(),
            stamp: FileStamp::from_metadata(&file.metadata()?),
            mod_enabled: None,
            object_directory,
            object_name,
            identity,
            _object_handle: object_handle,
        }));
    }
    let scope_name = inventory::scope_name(kind);
    let Some(scope) = instance.open_optional(scope_name)? else {
        return Ok(None);
    };
    let mut candidates = scope.entry_names()?;
    candidates.sort();
    #[cfg(test)]
    async_std::task::block_on(migration_checkpoint(
        instance.path(),
        "legacy-before-identity",
    ));
    let mut found = None;
    for name in &candidates {
        let Some(enabled) = inventory::archive_mode(Path::new(name), kind) else {
            continue;
        };
        if scope.entry_kind(name)? != files::directory::EntryKind::Regular {
            continue;
        }
        // An entry that became unobservable cannot establish uniqueness.
        let candidate = scope.open_file(name)?;
        if FileIdentity::from_handle(&candidate)? == identity {
            if found.is_some() {
                return Ok(None);
            }
            let stamp = FileStamp::from_metadata(&candidate.metadata()?);
            found = Some((scope_name.join(name), stamp, enabled));
        }
    }
    let mut current = scope.entry_names()?;
    current.sort();
    if candidates != current {
        return Err(io::Error::other("legacy content scope changed during identification").into());
    }
    Ok(
        found.map(|(relative_path, stamp, mod_enabled)| MigrationPlan {
            relative_path,
            stamp,
            mod_enabled,
            object_directory,
            object_name,
            identity,
            _object_handle: object_handle,
        }),
    )
}

#[cfg(test)]
pub(in crate::instance::content) fn same_physical_file(left: &Path, right: &Path) -> bool {
    matches!((FileIdentity::at(left), FileIdentity::at(right)), (Ok(left), Ok(right)) if left == right)
}

#[cfg(test)]
async fn migration_checkpoint(root: &Path, phase: &'static str) {
    if std::env::var_os("SONATA_TEST_LEGACY_CRASH_PHASE").as_deref() == Some(OsStr::new(phase)) {
        std::process::exit(74);
    }
    let key = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &files::path_key(root));
    crate::instance::content::install::checkpoints::wait(key, phase).await;
}

#[cfg(test)]
pub(in crate::instance::content) fn checkpoint(instances: &Path, dir: &str) -> uuid::Uuid {
    let path = instances.join(dir);
    let path = path.canonicalize().unwrap_or(path);
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, &files::path_key(&path))
}

/// Returns whether the isolated bytes still match the registered object.
struct StagedDetach {
    previous_identity: FileIdentity,
    file: fs::File,
    name: String,
    sha256: String,
    directory: Arc<Directory>,
}

impl StagedDetach {
    fn verify(&self) -> io::Result<()> {
        self.directory.verify_file(
            OsStr::new(&self.name),
            FileIdentity::from_handle(&self.file)?,
        )
    }
}

impl Drop for StagedDetach {
    fn drop(&mut self) {
        if let Ok(identity) = FileIdentity::from_handle(&self.file) {
            let _ = self
                .directory
                .remove_verified_file(OsStr::new(&self.name), |file| {
                    if FileIdentity::from_handle(file)? != identity {
                        return Err(io::Error::other("legacy staging entry changed"));
                    }
                    Ok(())
                });
        }
    }
}

fn stage_detach(
    name: &OsStr,
    planned: MigrationPlan,
    directory: Arc<Directory>,
) -> io::Result<Option<StagedDetach>> {
    let mut file = match directory.open_file(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    planned
        .object_directory
        .verify_file(&planned.object_name, planned.identity)?;
    if planned.stamp != FileStamp::from_metadata(&file.metadata()?)
        || FileIdentity::from_handle(&file)? != planned.identity
    {
        return Err(io::Error::other("legacy mod changed before copying"));
    }
    let directory = create_capture_directory(&directory)?;
    let name = format!(".sonata-detach-{}", uuid::Uuid::new_v4());
    let mut staged = StagedDetach {
        previous_identity: planned.identity,
        file: directory.create_private_file(OsStr::new(&name))?,
        name,
        sha256: String::new(),
        directory,
    };
    io::copy(&mut file, &mut staged.file)?;
    staged
        .file
        .set_permissions(file.metadata()?.permissions())?;
    staged.file.sync_all()?;
    let name = OsStr::new(&staged.name);
    let copy = staged.directory.open_file(name)?;
    staged
        .directory
        .verify_file(name, FileIdentity::from_handle(&staged.file)?)?;
    if FileIdentity::from_handle(&copy)? != FileIdentity::from_handle(&staged.file)? {
        return Err(io::Error::other("staged legacy file changed"));
    }
    staged.sha256 = files::sha256_open_file(&copy)?;
    Ok(Some(staged))
}
