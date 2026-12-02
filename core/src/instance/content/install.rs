//! Исполнение готового плана. Никакого выбора релизов или wire-DTO API.
use super::{
    file_evidence::FileEvidence,
    journal::{Placement, PublishedFile},
    storage,
};
use crate::{
    data::db::Database,
    instance::content::{
        catalog::types::CatalogRelease,
        error::{ContentError, Result},
        store::ObjectStore,
    },
    instance::model::InstanceId,
    utils::{
        download::{
            destination::Destination,
            transfer::{self, Cancel},
        },
        files::{
            self,
            digest::{digest_open_file, FileStamp},
            identity::FileIdentity,
        },
    },
};
use std::{ffi::OsStr, io, io::Write, path::Path, sync::Arc};
use uuid::Uuid;

#[cfg(test)]
pub(crate) mod checkpoints;

pub(super) struct PlannedRelease {
    pub release: CatalogRelease,
    pub adopt_existing: bool,
}

pub(super) async fn execute(
    db: Arc<Database>,
    store: Arc<ObjectStore>,
    instance: InstanceId,
    root: &Path,
    id: Uuid,
    releases: &[PlannedRelease],
    expected_signature: &str,
    cancel: &Cancel,
    progress: impl Fn(usize, bool),
) -> Result<()> {
    cancel.check()?;
    let access = store.access(cancel).await;
    cancel.check()?;
    let access = access?;
    let identity = access.root_key()?;
    storage::begin_preparation(&db, id, instance, &identity).await?;
    let result = execute_preparing(
        db.clone(),
        access.clone(),
        instance,
        root,
        id,
        releases,
        expected_signature,
        cancel,
        progress,
    )
    .await;
    // On error/cancellation only preparing may be discarded. Once publishing,
    // the durable journal and leases belong to recovery, not the worker future.
    if let Err(error) = storage::discard_preparation(&db, id).await {
        tracing::warn!(%id, %error, "could not release preparation leases");
    }
    result
}

async fn execute_preparing(
    db: Arc<Database>,
    store: crate::utils::object_store::StoreAccess,
    instance: InstanceId,
    root: &Path,
    id: Uuid,
    releases: &[PlannedRelease],
    expected_signature: &str,
    cancel: &Cancel,
    progress: impl Fn(usize, bool),
) -> Result<()> {
    let instance_directory =
        crate::data::ownership::ensure_instance_directory(db.layout_lease.as_deref(), root)?;
    let mods_directory = instance_directory.create_child(std::ffi::OsStr::new("mods"))?;
    // Временные записи лежат вне mods и на том же томе, что назначения.
    let stage = super::staging::ContentStaging::create_in(&instance_directory)?;
    let staged_directory = stage.files_directory();
    let mut prepared = Vec::new();
    let mut evidence = Vec::with_capacity(releases.len());
    for (index, action) in releases.iter().enumerate() {
        let release = &action.release;
        cancel.check()?;
        let file = &release.file;
        file.validate()?;
        let (object_id, sha256, placement) = if action.adopt_existing {
            let target = mods_directory.open_file(OsStr::new(&file.file_name))?;
            let relative = Path::new("mods").join(&file.file_name);
            storage::guard_binding_aliases(&db, instance, &instance_directory, &relative, None)
                .await?;
            let expected = file.clone();
            let token = cancel.clone();
            let directory = mods_directory.clone();
            let (hashes, verified) = async_std::task::spawn_blocking(move || -> Result<_> {
                let (hashes, stamp) = digest_open_file(&target, &token, |_, _| Ok(()))?;
                if !expected.matches(&hashes) {
                    return Err(ContentError::RecoveryConflict {
                        name: expected.file_name,
                    });
                }
                let verified = FileEvidence::new(directory, expected.file_name, target, stamp)?;
                Ok((hashes, verified))
            })
            .await?;
            evidence.push(verified);
            let object_id = super::store::storage::register_leased(&db, &hashes, false, id).await?;
            (object_id, hashes.sha256, Placement::External)
        } else {
            let cached_hash = crate::instance::content::store::storage::cached_hash(
                &db,
                file.sha1.as_deref(),
                file.sha512.as_deref(),
                file.size_bytes,
                id,
            )
            .await?;
            let cached_object = if let Some(hash) = cached_hash {
                let path = store.path_for(&hash)?;
                let token = cancel.clone();
                let expected = file.clone();
                let reader = store.clone();
                async_std::task::spawn_blocking(move || -> Result<_> {
                    let source = match reader.open_object(&hash) {
                        Ok(source) => source,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                        Err(error) => return Err(error.into()),
                    };
                    let (hashes, _) = digest_open_file(&source, &token, |_, _| Ok(()))?;
                    if hashes.sha256 != hash || !expected.matches(&hashes) {
                        return Err(ContentError::Invalid(
                            "shared byte object is corrupt".into(),
                        ));
                    }
                    Ok(Some(crate::instance::content::store::StoredObject {
                        digests: hashes,
                        path,
                    }))
                })
                .await?
            } else {
                None
            };
            let (object, object_id) = if let Some(object) = cached_object {
                let object_id =
                    super::store::storage::register_leased(&db, &object.digests, true, id).await?;
                (object, object_id)
            } else {
                let directory = stage.downloads_directory();
                let name = format!("{index}.jar");
                transfer::download_in_sized(
                    &file.url,
                    Destination::Within(directory.clone(), name.clone().into()),
                    file.sha1.as_deref(),
                    Some(file.size_bytes),
                    cancel,
                )
                .await?;
                let expected = file.clone();
                let downloaded = directory.open_file(OsStr::new(&name))?;
                import_and_register(&db, store.clone(), downloaded, id, cancel, move |hashes| {
                    if !expected.matches(hashes) {
                        return Err(ContentError::Invalid(
                            "downloaded file size or digest differs from provider metadata".into(),
                        ));
                    }
                    Ok(())
                })
                .await?
            };
            #[cfg(test)]
            checkpoints::wait(id, "before-content-copy").await;
            let directory = staged_directory.clone();
            let token = cancel.clone();
            let reader = store.clone();
            let expected = object.digests.clone();
            let name = file.file_name.clone();
            async_std::task::spawn_blocking(move || -> Result<()> {
                let source = reader.open_object(&expected.sha256)?;
                let mut staged = directory.create_file(OsStr::new(&name))?;
                let (actual, _) =
                    digest_open_file(&source, &token, |bytes, _| staged.write_all(bytes))?;
                if actual.sha256 != expected.sha256 || actual.size_bytes != expected.size_bytes {
                    return Err(ContentError::StagedDigestMismatch { name });
                }
                staged.sync_all()?;
                Ok(())
            })
            .await?;
            (object_id, object.digests.sha256, Placement::Copy)
        };
        prepared.push(PublishedFile {
            name: file.file_name.clone(),
            sha256,
            object_id,
            provider: release.key.project.provider,
            project_id: release.key.project.project_id.clone(),
            release_id: release.key.release_id.clone(),
            placement,
            dependencies: Some(release.dependencies.clone()),
        });
        progress(index + 1, false);
    }
    cancel.check()?;
    if super::inventory::snapshot_in(instance_directory.clone())
        .await?
        .signature
        != expected_signature
    {
        return Err(ContentError::StalePlan(
            super::error::StalePlanReason::InventoryChanged,
        ));
    }
    for file in &evidence {
        file.verify()?;
    }
    storage::prepare(&db, id, instance, &prepared).await?;
    progress(releases.len(), true);
    // После сохранения намерения commit не прерывается Cancel. Все назначения
    // новые; persist_noclobber не перезапишет появившийся файл пользователя.
    for file in prepared
        .iter()
        .filter(|file| file.placement != Placement::External)
    {
        let from = staged_directory.clone();
        let to = mods_directory.clone();
        let expected = file.sha256.clone();
        let name = file.name.clone();
        let token = Cancel::default();
        let verified = async_std::task::spawn_blocking(move || -> Result<_> {
            let entry = OsStr::new(&name);
            let source = from.open_file(entry)?;
            let (actual, _) = digest_open_file(&source, &token, |_, _| Ok(()))?;
            if actual.sha256 != expected {
                return Err(ContentError::StagedDigestMismatch { name });
            }
            let identity = FileIdentity::from_handle(&source)?;
            from.verify_file(entry, identity)?;
            from.publish(entry, &to, entry)?;
            let stamp = FileStamp::from_metadata(&source.metadata()?);
            Ok(FileEvidence::new(to, name, source, stamp)?)
        })
        .await?;
        evidence.push(verified);
    }
    #[cfg(test)]
    checkpoints::wait(id, "completing").await;
    storage::complete_checked(&db, id, instance, &prepared, || {
        mods_directory.verify_location()?;
        for file in &evidence {
            file.verify()?;
        }
        Ok(())
    })
    .await?;
    Ok(())
}

/// Keep admission across the filesystem publication -> SQL registration gap.
/// The enclosing installation retains its own clone through placement/completion.
pub(super) async fn import_and_register(
    db: &Database,
    store: crate::utils::object_store::StoreAccess,
    source: std::fs::File,
    operation: Uuid,
    cancel: &Cancel,
    validate: impl FnOnce(&files::digest::FileDigests) -> Result<()> + Send + 'static,
) -> Result<(super::store::StoredObject, i64)> {
    let worker = store.clone();
    let token = cancel.clone();
    let object = async_std::task::spawn_blocking(move || {
        worker.import_open_checked(&source, &token, validate)
    })
    .await?;
    #[cfg(test)]
    checkpoints::wait(operation, "imported").await;
    let object_id =
        super::store::storage::register_leased(db, &object.digests, true, operation).await?;
    Ok((object, object_id))
}
