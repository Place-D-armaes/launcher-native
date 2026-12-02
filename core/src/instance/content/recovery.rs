//! Восстановление add-only установки идёт вперёд из проверенного CAS.
//! Чужие файлы не удаляются: несовпадение hash останавливает восстановление.
use super::{
    file_evidence::FileEvidence,
    journal::{self, Placement},
    storage::{self, PendingPublication},
};
use crate::{
    data::{db::Database, layout::LauncherPaths, ownership::LayoutLease},
    instance::content::{
        error::{ContentError, Result},
        store::ObjectStore,
    },
    instance::{model::InstanceId, registry::InstanceRegistry},
    utils::{
        cancellation::Cancellation,
        files::{
            self,
            digest::{digest_open_file, FileStamp},
            identity::FileIdentity,
            owned_directory::OwnedDirectory,
        },
    },
};
use std::{ffi::OsStr, io, io::Write};

pub(super) struct RecoveryFailure {
    pub operation: String,
    pub instance: InstanceId,
    pub error: ContentError,
}

#[cfg(test)]
pub(super) async fn recover(
    db: &Database,
    paths: &LauncherPaths,
    instances: &InstanceRegistry,
    filter: Option<InstanceId>,
) -> Result<Vec<RecoveryFailure>> {
    let store = match db.layout_lease.as_deref() {
        Some(lease) => lease.content_store(),
        None => ObjectStore::beneath(paths.root(), std::path::Path::new("content-store"))?,
    };
    recover_at(
        db,
        paths,
        instances,
        filter,
        &store,
        db.layout_lease.as_deref(),
    )
    .await
}

pub(super) async fn recover_at(
    db: &Database,
    paths: &LauncherPaths,
    instances: &InstanceRegistry,
    filter: Option<InstanceId>,
    store: &ObjectStore,
    lease: Option<&LayoutLease>,
) -> Result<Vec<RecoveryFailure>> {
    let store = store.access(&Cancellation::default()).await?;
    let mut failures = Vec::new();
    let mut blocked_instance = None;
    for pending in storage::pending(db, filter).await? {
        if blocked_instance == Some(pending.instance_id) {
            continue;
        }
        if let Err(error) = recover_one(db, paths, instances, &store, &pending, lease).await {
            blocked_instance = Some(pending.instance_id);
            failures.push(RecoveryFailure {
                operation: pending.id,
                instance: pending.instance_id,
                error,
            });
        }
    }
    Ok(failures)
}

async fn recover_one(
    db: &Database,
    paths: &LauncherPaths,
    instances: &InstanceRegistry,
    store: &crate::utils::object_store::StoreAccess,
    pending: &PendingPublication,
    lease: Option<&LayoutLease>,
) -> Result<()> {
    let instance = pending.instance_id;
    let id = uuid::Uuid::parse_str(&pending.id)
        .ok()
        .filter(|id| id.to_string() == pending.id)
        .ok_or_else(|| ContentError::InvalidJournalId(pending.id.clone()))?;
    let mut expected_files = journal::decode(&pending.recovery_json)?;
    let leased_objects = storage::leased_objects(db, id).await?;
    // Validate the full file list before publishing any entry.
    let mut names = std::collections::HashSet::new();
    for file in &expected_files {
        files::portable_name::validate_file_name(&file.name)?;
        store.path_for(&file.sha256)?;
        if !names.insert(file.name.to_lowercase())
            || !leased_objects
                .get(&file.object_id)
                .is_some_and(|hash| hash.eq_ignore_ascii_case(&file.sha256))
        {
            return Err(ContentError::Invalid(
                "invalid file entry in content journal".into(),
            ));
        }
    }
    let record = instances.get(instance).await.map_err(ContentError::from)?;
    let relative = std::path::Path::new(&record.dir);
    files::relative(relative)?;
    let root = paths.instances().join(relative);
    let instance_directory = crate::data::ownership::ensure_instance_directory(lease, &root)?;
    let mods_directory = instance_directory.create_child(std::ffi::OsStr::new("mods"))?;
    let stage = OwnedDirectory::create_in(&instance_directory, super::staging::RECOVERY_PREFIX)?;
    let staged_directory = stage
        .directory()
        .create_private_child(std::ffi::OsStr::new("files"))?;
    let mut evidence = Vec::with_capacity(expected_files.len());
    for file in &mut expected_files {
        let name = OsStr::new(&file.name);
        let existing = match mods_directory.open_file(name) {
            Ok(opened) => Some(opened),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let to = mods_directory.clone();
        let name = file.name.clone();
        let expected = file.sha256.clone();
        if let Some(opened) = existing {
            let relative = std::path::Path::new("mods").join(&name);
            storage::guard_binding_aliases(db, instance, &instance_directory, &relative, None)
                .await?;
            let verified = async_std::task::spawn_blocking(move || -> Result<_> {
                let (actual, stamp) =
                    digest_open_file(&opened, &Cancellation::default(), |_, _| Ok(()))?;
                if !actual.sha256.eq_ignore_ascii_case(&expected) {
                    return Err(ContentError::RecoveryConflict { name });
                }
                Ok(FileEvidence::new(to, name, opened, stamp)?)
            })
            .await?;
            evidence.push(verified);
            // Matching bytes do not tell us how this entry was placed.
            file.placement = Placement::External;
            continue;
        }
        if file.placement == Placement::External {
            return Err(ContentError::RecoveryConflict { name });
        }
        let reader = store.clone();
        let from = staged_directory.clone();
        let published = async_std::task::spawn_blocking(move || -> Result<_> {
            let entry = OsStr::new(&name);
            let source = reader.open_object(&expected)?;
            let mut staged = from.create_file(entry)?;
            let (bytes, _) = digest_open_file(&source, &Cancellation::default(), |chunk, _| {
                staged.write_all(chunk)
            })?;
            if !bytes.sha256.eq_ignore_ascii_case(&expected) {
                return Err(ContentError::Invalid(
                    "content byte object is corrupt".into(),
                ));
            }
            staged.sync_all()?;
            let identity = FileIdentity::from_handle(&staged)?;
            from.verify_file(entry, identity)?;
            from.publish(entry, &to, entry)?;
            to.verify_file(entry, identity)?;
            let stamp = FileStamp::from_metadata(&staged.metadata()?);
            Ok(FileEvidence::new(to, name, staged, stamp)?)
        })
        .await?;
        evidence.push(published);
        file.placement = Placement::Copy;
    }
    #[cfg(test)]
    super::install::checkpoints::wait(id, "recovering").await;
    storage::complete_checked(db, id, instance, &expected_files, || {
        mods_directory.verify_location()?;
        for file in &evidence {
            file.verify()?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}
