//! Immutable archive bytes, separate from package provenance and extracted homes.
//! No published Java archive/home collection is enabled without domain roots and
//! process gates. An Archive retains CAS admission through blocking extraction.
use super::{extract, storage, ManagedJavaError, ManagedJavaPackage, Result};
use crate::utils::{
    cancellation::Cancellation,
    files::{
        self,
        digest::digest_open_file,
        directory::{Directory, FileObservation},
    },
    object_store::{ObjectStore, StoreAccess},
};
use std::{
    io::{self, Seek},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct Archive {
    pub path: PathBuf,
    access: StoreAccess,
}

impl Archive {
    pub(super) fn extract(
        &self,
        package: &ManagedJavaPackage,
        destination: &Arc<Directory>,
        cancel: &Cancellation,
    ) -> Result<PathBuf> {
        let root = self.access.directory();
        let relative = self.path.strip_prefix(root.path()).map_err(storage)?;
        let parent = root.open_entry_parent(relative).map_err(storage)?;
        let name = relative
            .file_name()
            .ok_or_else(|| storage("Java archive has no file name"))?;
        let mut file = parent.open_file(name).map_err(storage)?;
        let observation = FileObservation::read(&file).map_err(storage)?;
        let (digests, _) = digest_open_file(&file, cancel, |_, _| Ok(())).map_err(error)?;
        if !digests.sha256.eq_ignore_ascii_case(&package.sha256)
            || digests.size_bytes != package.size
        {
            return Err(ManagedJavaError::new(
                "checksum",
                "Java archive no longer matches the package SHA-256 and size",
            ));
        }
        observation.verify(&parent, name, &file).map_err(storage)?;
        file.rewind().map_err(storage)?;
        let home = extract::extract_in(&self.path, &file, destination, package.format, cancel)?;
        observation.verify(&parent, name, &file).map_err(storage)?;
        Ok(home)
    }
}

fn error(error: io::Error) -> ManagedJavaError {
    ManagedJavaError::caused_by(
        match error.kind() {
            io::ErrorKind::Interrupted => "cancelled",
            io::ErrorKind::InvalidData => "checksum",
            _ => "storage",
        },
        error,
    )
}

fn store(root: &Path) -> Result<ObjectStore> {
    ObjectStore::beneath(root, Path::new(".managed/bytes")).map_err(storage)
}

fn layout(root: &Arc<Directory>) -> io::Result<()> {
    for path in ["staging", "objects/sha256", "aliases/sha1"] {
        root.open_optional(Path::new(path))?;
    }
    Ok(())
}

fn package(package: &ManagedJavaPackage) -> Result<()> {
    if !files::hash_valid(&package.sha256, 64) || package.size == 0 {
        return Err(ManagedJavaError::new(
            "checksum",
            "invalid Java archive SHA-256/size",
        ));
    }
    Ok(())
}

pub(super) async fn cached(
    root_path: &Path,
    wanted: &ManagedJavaPackage,
    cancel: &Cancellation,
) -> Result<Option<Archive>> {
    package(wanted)?;
    let access = store(root_path)?.access(cancel).await.map_err(error)?;
    let wanted = wanted.clone();
    let cancel = cancel.clone();
    async_std::task::spawn_blocking(move || {
        layout(access.directory()).map_err(error)?;
        let object = access.find_sha256(&wanted.sha256, &cancel).map_err(error)?;
        Ok(object
            .filter(|object| object.digests.size_bytes == wanted.size)
            .map(|object| Archive {
                path: object.path,
                access,
            }))
    })
    .await
}

pub(super) async fn import(
    root_path: &Path,
    source: PathBuf,
    wanted: &ManagedJavaPackage,
    cancel: &Cancellation,
) -> Result<Archive> {
    package(wanted)?;
    let access = store(root_path)?.access(cancel).await.map_err(error)?;
    let wanted = wanted.clone();
    let cancel = cancel.clone();
    async_std::task::spawn_blocking(move || {
        layout(access.directory()).map_err(error)?;
        let object = access.import_checked(&source, &cancel, |digests| -> io::Result<()> {
            if !digests.sha256.eq_ignore_ascii_case(&wanted.sha256) || digests.size_bytes != wanted.size {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("Java archive bytes differ: expected {} / {} bytes, actual {} / {} bytes", wanted.sha256, wanted.size, digests.sha256, digests.size_bytes)));
            }
            // Reject escaping sharded/alias ancestors before immutable publication.
            let objects = PathBuf::from("objects/sha256").join(&digests.sha256[..2]);
            for (relative, name) in [(objects.as_path(), digests.sha256.as_str()), (Path::new("aliases/sha1"), digests.sha1.as_str())] {
                if let Some(parent) = access.directory().open_optional(relative)? {
                    parent.require_regular_or_missing(std::ffi::OsStr::new(name))?;
                }
            }
            Ok(())
        }).map_err(error)?;
        #[cfg(test)]
        super::tests::ownership_checkpoint(root_path_for_hook(access.root()), "archive-imported");
        Ok(Archive { path: object.path, access })
    }).await
}

#[cfg(test)]
fn root_path_for_hook(root: &Path) -> &Path {
    root.parent().unwrap().parent().unwrap()
}
