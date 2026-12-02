//! Append-only owner catalogue. It must precede the first managed bytes.
//! Missing historical coverage, unavailable owners and replacement databases
//! are blockers, never permission to collect from the one database still open.
use super::StoreMaintenance;
use crate::utils::files::{directory::Directory, identity::FileIdentity};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const FILE: &str = ".sonata-roots.json";

#[derive(Debug, thiserror::Error)]
#[error("{operation} ({}): {source}", path.display())]
struct CatalogIoError {
    operation: &'static str,
    path: PathBuf,
    #[source]
    source: io::Error,
}

pub(crate) fn io_context(
    operation: &'static str,
    path: impl Into<PathBuf>,
    source: io::Error,
) -> io::Error {
    io::Error::new(
        source.kind(),
        CatalogIoError {
            operation,
            path: path.into(),
            source,
        },
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DatabaseOwner {
    pub identity: String,
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootCatalog {
    version: u32,
    complete: bool,
    owners: Vec<DatabaseOwner>,
}

impl RootCatalog {
    /// A known writer needs no exclusive catalogue rewrite. An incomplete
    /// catalogue already accounts for unknown owners by disabling collection.
    #[cfg(test)]
    pub(crate) fn covers(root: &Path, owner: Option<&DatabaseOwner>) -> io::Result<bool> {
        let root = Directory::open(&root.canonicalize()?)?;
        Self::covers_at(&root, owner)
    }

    pub(crate) fn covers_at(root: &Directory, owner: Option<&DatabaseOwner>) -> io::Result<bool> {
        let catalog = match Self::read_at(root) {
            Ok(catalog) => catalog,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(io_context(
                    "read retention catalogue",
                    root.path().join(FILE),
                    error,
                ));
            }
        };
        Ok(match owner {
            Some(owner) => catalog.owners.contains(owner),
            None => !catalog.complete,
        })
    }

    pub(crate) fn attach(
        maintenance: &StoreMaintenance,
        owner: Option<DatabaseOwner>,
    ) -> io::Result<()> {
        let directory = maintenance.directory();
        let catalog_path = directory.path().join(FILE);
        let mut catalog = match Self::read_at(directory) {
            Ok(catalog) => catalog,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Never declare an old store completely covered just because
                // this is the first upgraded launcher to write a catalogue.
                let mut complete = true;
                let names = directory.entry_names().map_err(|error| {
                    io_context("enumerate retention store", directory.path(), error)
                })?;
                for name in names {
                    if name != ".sonata-access.lock" && name != ".sonata-store.lock" {
                        complete = false;
                    }
                }
                Self {
                    version: 1,
                    complete,
                    owners: Vec::new(),
                }
            }
            Err(error) => {
                return Err(io_context("read retention catalogue", &catalog_path, error));
            }
        };
        if let Some(owner) = owner {
            validate_owner(&owner)?;
            if !catalog.owners.contains(&owner) {
                catalog.owners.push(owner);
            }
        } else {
            // Ephemeral databases cannot be reopened after process exit.
            catalog.complete = false;
        }
        let body = serde_json::to_vec(&catalog).map_err(io::Error::other)?;
        directory
            .write_bytes(std::ffi::OsStr::new(FILE), &body)
            .map_err(|error| io_context("write retention catalogue", catalog_path, error))
    }

    pub(crate) fn owners(maintenance: &StoreMaintenance) -> io::Result<Vec<DatabaseOwner>> {
        let catalog = Self::read_at(maintenance.directory())?;
        if !catalog.complete || catalog.owners.is_empty() {
            return Err(io::Error::other(
                "retention catalogue has unknown or ephemeral owners",
            ));
        }
        Ok(catalog.owners)
    }

    fn read_at(directory: &Directory) -> io::Result<Self> {
        let name = std::ffi::OsStr::new(FILE);
        let file = directory.open_file(name)?;
        let body = read_open_regular(&file, 1024 * 1024)?;
        directory.verify_file(name, FileIdentity::from_handle(&file)?)?;
        Self::decode(&body)
    }

    fn decode(body: &[u8]) -> io::Result<Self> {
        let catalog: Self = serde_json::from_slice(body).map_err(io::Error::other)?;
        if catalog.version != 1 || catalog.owners.len() > 1024 {
            return Err(io::Error::other(
                "unsupported or oversized retention catalogue",
            ));
        }
        for owner in &catalog.owners {
            validate_owner(owner)?;
        }
        Ok(catalog)
    }
}

fn validate_owner(owner: &DatabaseOwner) -> io::Result<()> {
    if !crate::utils::files::hash_valid(&owner.identity, 32) || !owner.path.is_absolute() {
        return Err(io::Error::other("invalid retention database owner"));
    }
    Ok(())
}

pub(crate) fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::Error::other(
            "retention metadata is not a bounded regular file",
        ));
    }
    read_open_regular(&fs::File::open(path)?, limit)
}

pub(crate) fn read_open_regular(file: &fs::File, limit: u64) -> io::Result<Vec<u8>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::Error::other(
            "retention metadata is not a bounded regular file",
        ));
    }
    let mut body = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut body)?;
    if body.len() as u64 > limit {
        return Err(io::Error::other("retention metadata grew beyond limit"));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::object_store::ObjectStore;
    use std::error::Error as _;

    #[test]
    fn catalog_errors_preserve_kind_and_report_operation_and_path() {
        let temp = tempfile::tempdir().unwrap();
        let store = ObjectStore::new(temp.path().join("store"));
        let maintenance = store.try_maintenance().unwrap();
        let corrupt_path = maintenance.directory().path().join(FILE);
        fs::write(&corrupt_path, b"{not-json").unwrap();

        let read_err = RootCatalog::covers_at(maintenance.directory(), None).unwrap_err();
        let read_msg = read_err.to_string();
        assert!(read_msg.contains("read retention catalogue"), "{read_msg}");
        assert!(
            read_msg.contains(&corrupt_path.display().to_string()),
            "{read_msg}"
        );
        assert!(read_err.source().is_some());

        let attach_err = RootCatalog::attach(&maintenance, None).unwrap_err();
        let attach_msg = attach_err.to_string();
        assert!(
            attach_msg.contains("read retention catalogue"),
            "{attach_msg}"
        );
        assert!(
            attach_msg.contains(&corrupt_path.display().to_string()),
            "{attach_msg}"
        );

        let wrapped = io_context(
            "enumerate retention store",
            maintenance.directory().path(),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert_eq!(wrapped.kind(), io::ErrorKind::PermissionDenied);
        assert!(wrapped.to_string().contains("enumerate retention store"));
    }
}
