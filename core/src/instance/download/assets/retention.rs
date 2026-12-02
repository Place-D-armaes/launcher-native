//! Asset CAS retention. Minecraft never executes/reads these canonical objects:
//! it reads isolated SHA-1 placements, which this collector never deletes.
//! Conservative roots include every asset DB row, index checksum and placement.
use super::{index::Index, storage::bytes_error};
use crate::{
    data::db::{retention::LockedDatabases, Database, DbError},
    utils::{
        cancellation::Cancellation,
        files::{self, directory::Directory, identity::FileIdentity},
        object_store::{
            catalog::{read_open_regular, RootCatalog},
            collection::{Collection, Roots},
            ObjectStore,
        },
    },
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

type Result<T> = std::result::Result<T, DbError>;

pub(super) async fn attach(
    db: Arc<Database>,
    objects: &Arc<Directory>,
    cancel: Cancellation,
) -> Result<()> {
    let objects = objects.clone();
    async_std::task::spawn(async move {
        let root = async_std::task::spawn_blocking(move || {
            objects.create_relative(Path::new(".sonata-cas"))
        })
        .await?;
        let store = ObjectStore::at(root);
        let access = store.access(&cancel).await?;
        let owner = db.retention_owner().await.ok().flatten();
        if RootCatalog::covers_at(access.directory(), owner.as_ref())? {
            return Ok(());
        }
        drop(access);
        let maintenance = store.maintenance(&cancel).await?;
        let owner = match db.retention_owner().await {
            Ok(owner) => owner,
            Err(error) => {
                tracing::warn!(%error, "unknown asset database owner disables collection");
                None
            }
        };
        RootCatalog::attach(&maintenance, owner)?;
        Ok(())
    })
    .await
    .map_err(bytes_error)
}

pub(crate) async fn collect(assets: PathBuf, minimum_age: Duration) -> Result<usize> {
    async_std::task::spawn(async move {
        let assets = Directory::open_beneath(&assets, Path::new(""), false)
            .and_then(|root| root.ok_or_else(|| io::ErrorKind::NotFound.into()))
            .map_err(bytes_error)?;
        let cas = assets
            .open_relative(Path::new("objects/.sonata-cas"))
            .map_err(bytes_error)?;
        let maintenance = Arc::new(
            ObjectStore::at(cas.clone())
                .try_maintenance()
                .map_err(bytes_error)?,
        );
        let mut databases = LockedDatabases::open(maintenance.clone()).await?;
        let mut roots = Roots::default();
        for tx in &mut databases.transactions {
            let hashes: Vec<String> = sqlx::query_scalar("SELECT hash FROM assets")
                .fetch_all(&mut **tx)
                .await?;
            for hash in hashes {
                add_hash(&mut roots, &hash).map_err(bytes_error)?;
            }
        }
        #[cfg(test)]
        tests::snapshot_checkpoint(maintenance.root()).await;
        let collection = Collection::new(maintenance).map_err(bytes_error)?;
        #[cfg(test)]
        let collection = collection.with_test_hook(tests::checkpoint);
        #[cfg(test)]
        let checkpoint_root = cas.path().to_owned();
        let result = async_std::task::spawn_blocking(move || {
            placement_roots(&assets, &cas, &mut roots)?;
            let plan = collection.plan(&roots, minimum_age)?;
            let mut removed = 0;
            for intent in &plan {
                removed += usize::from(collection.unlink(intent)?);
            }
            collection.clear_finished_intents(&plan)?;
            #[cfg(test)]
            tests::checkpoint(&checkpoint_root, "cleaned");
            Ok(removed)
        })
        .await
        .map_err(bytes_error);
        databases.close().await;
        result
    })
    .await
}

fn add_hash(roots: &mut Roots, hash: &str) -> io::Result<()> {
    if !files::hash_valid(hash, 40) {
        return Err(io::Error::other("invalid asset root SHA-1"));
    }
    roots.sha1.insert(hash.to_ascii_lowercase());
    Ok(())
}

fn placement_roots(
    assets: &Arc<Directory>,
    cas: &Arc<Directory>,
    roots: &mut Roots,
) -> io::Result<()> {
    use crate::utils::download::sweep::completed_cleanup_scope;

    assets.recover_cleanup()?;
    for name in assets.entry_names()? {
        if completed_cleanup_scope(assets, &name)? {
            continue;
        }
        match name.to_str() {
            Some("objects" | "indexes") => {
                assets.open_relative(Path::new(&name))?;
            }
            // Legacy projections have unknown ownership and cannot authorize collection.
            _ => return Err(io::Error::other("unknown asset layout blocks collection")),
        }
    }
    if let Some(indexes) = assets.open_optional(Path::new("indexes"))? {
        indexes.recover_cleanup()?;
        for name in indexes.entry_names()? {
            if completed_cleanup_scope(&indexes, &name)? {
                continue;
            }
            let file = indexes.open_file(&name)?;
            let body = read_open_regular(&file, crate::utils::download::MAX_MANIFEST_BYTES as u64)?;
            indexes.verify_file(&name, FileIdentity::from_handle(&file)?)?;
            let index: Index = serde_json::from_slice(&body).map_err(io::Error::other)?;
            for (_, object) in index.objects {
                add_hash(roots, &object.hash)?;
            }
        }
        indexes.verify_location()?;
    }
    let objects = assets.open_relative(Path::new("objects"))?;
    objects.recover_cleanup()?;
    for shard in objects.entry_names()? {
        if completed_cleanup_scope(&objects, &shard)? {
            continue;
        }
        if shard == ".sonata-cas" {
            objects.verify_file(&shard, cas.identity()?)?;
            verify_cas_layout(cas)?;
            continue;
        }
        let prefix = shard
            .to_str()
            .ok_or_else(|| io::Error::other("non-Unicode asset shard"))?;
        if !files::hash_valid(prefix, 2) || prefix != prefix.to_ascii_lowercase() {
            return Err(io::Error::other("unknown asset shard blocks collection"));
        }
        let directory = objects.open_relative(Path::new(prefix))?;
        directory.recover_cleanup()?;
        for name in directory.entry_names()? {
            if completed_cleanup_scope(&directory, &name)? {
                continue;
            }
            let hash = name
                .to_str()
                .ok_or_else(|| io::Error::other("non-Unicode asset placement"))?;
            if !files::hash_valid(hash, 40)
                || !hash.starts_with(prefix)
                || hash != hash.to_ascii_lowercase()
            {
                return Err(io::Error::other(
                    "unknown asset placement blocks collection",
                ));
            }
            let file = directory.open_file(&name)?;
            directory.verify_file(&name, FileIdentity::from_handle(&file)?)?;
            // Even a corrupt placement names a checksum that may need repair.
            add_hash(roots, hash)?;
        }
        directory.verify_location()?;
    }
    objects.verify_location()?;
    cas.verify_location()
}

fn verify_cas_layout(cas: &Arc<Directory>) -> io::Result<()> {
    cas.recover_cleanup()?;
    for name in cas.entry_names()? {
        if crate::utils::download::sweep::completed_cleanup_scope(cas, &name)? {
            continue;
        }
        match name.to_str() {
            Some(".sonata-access.lock" | ".sonata-store.lock" | ".sonata-roots.json") => {
                cas.open_file(&name)?;
            }
            Some("objects" | "aliases" | ".sonata-gc") => {
                cas.open_relative(Path::new(&name))?;
            }
            Some("staging")
                if cas
                    .open_relative(Path::new(&name))?
                    .entry_names()?
                    .is_empty() => {}
            _ => return Err(io::Error::other("unknown or pending asset CAS layout")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
