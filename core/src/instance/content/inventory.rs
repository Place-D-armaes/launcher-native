use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::error::Result;
use crate::utils::files::{
    self,
    digest::FileStamp,
    directory::{Directory, EntryKind},
    identity::FileIdentity,
};

pub use crate::instance::content::model::ContentKind;

#[derive(Debug)]
pub enum ObservedType {
    Archive(FileStamp),
    LocalDirectory,
    SymbolicLink,
}

#[derive(Debug)]
pub struct ObservedEntry {
    pub name: OsString,
    pub relative_path: PathBuf,
    pub kind: ContentKind,
    pub mod_enabled: Option<bool>,
    pub entry_type: ObservedType,
}

#[derive(Debug)]
pub struct InventoryScope {
    pub entries: Vec<ObservedEntry>,
    pub directory_exists: bool,
}

pub(super) fn scope_name(kind: ContentKind) -> &'static Path {
    Path::new(match kind {
        ContentKind::Mod => "mods",
        ContentKind::ResourcePack => "resourcepacks",
        ContentKind::ShaderPack => "shaderpacks",
    })
}

#[cfg(test)]
pub fn inventory_scope(instance_root: &Path, kind: ContentKind) -> io::Result<InventoryScope> {
    let relative_directory = scope_name(kind);
    let result = inventory_directory(
        &instance_root.join(relative_directory),
        relative_directory,
        kind,
    )?;
    if !result.directory_exists {
        fs::metadata(instance_root)?;
    }
    Ok(result)
}

pub(in crate::instance) fn inventory_directory(
    directory: &Path,
    relative_directory: &Path,
    kind: ContentKind,
) -> io::Result<InventoryScope> {
    let directory_metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(InventoryScope {
                entries: Vec::new(),
                directory_exists: false,
            });
        }
        Err(e) => return Err(e),
    };

    if !directory_metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "content directory is not regular",
        ));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let relative_path = relative_directory.join(&name);
        let metadata = fs::symlink_metadata(entry.path())?;
        let file_type = metadata.file_type();

        if file_type.is_symlink() {
            entries.push(ObservedEntry {
                name,
                relative_path,
                kind,
                mod_enabled: None,
                entry_type: ObservedType::SymbolicLink,
            });

            continue;
        }

        if file_type.is_dir() && kind != ContentKind::Mod {
            entries.push(ObservedEntry {
                name,
                relative_path,
                kind,
                mod_enabled: None,
                entry_type: ObservedType::LocalDirectory,
            });

            continue;
        }

        let Some(mod_enabled) = archive_mode(Path::new(&name), kind) else {
            continue;
        };

        if file_type.is_file() {
            entries.push(ObservedEntry {
                name,
                relative_path,
                kind,
                mod_enabled,
                entry_type: ObservedType::Archive(FileStamp::from_metadata(&metadata)),
            });
        }
    }

    Ok(InventoryScope {
        entries,
        directory_exists: true,
    })
}

pub(super) fn archive_mode(name: &Path, kind: ContentKind) -> Option<Option<bool>> {
    let extension = name.extension()?;
    if kind != ContentKind::Mod {
        return extension.eq_ignore_ascii_case("zip").then_some(None);
    }
    if extension.eq_ignore_ascii_case("jar") {
        return Some(Some(true));
    }
    let disabled = extension.eq_ignore_ascii_case("disabled")
        && name
            .file_stem()
            .and_then(|stem| Path::new(stem).extension())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jar"));
    disabled.then_some(Some(false))
}

pub(super) async fn snapshot(root: PathBuf) -> Result<ModSnapshot> {
    let directory = async_std::task::spawn_blocking(move || {
        Directory::open_child_of(&root, false)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    })
    .await?;
    snapshot_in(directory).await
}

/// Hash the files opened through the instance capability and keep their
/// witnesses for any reconciliation that uses the resulting observation.
pub(super) async fn snapshot_in(root: Arc<Directory>) -> Result<ModSnapshot> {
    async_std::task::spawn_blocking(move || {
        use sha2::{Digest, Sha256};

        let relative = Path::new("mods");
        let directory = root.open_optional(relative)?;
        let mut digest = Sha256::new();
        let mut archives = std::collections::HashMap::new();
        let mut observed = std::collections::HashSet::new();
        let mut names = Vec::new();
        let mut evidence = Vec::new();
        if let Some(directory) = &directory {
            names = directory.entry_names()?;
            names.sort();
            for name in &names {
                let path = relative.join(name);
                let (identity, stamp) = match directory.entry_kind(name)? {
                    EntryKind::Directory => continue,
                    EntryKind::Link => {
                        let identity = directory.entry_identity(name)?;
                        digest_name(&mut digest, name);
                        digest.update([1]);
                        digest.update(identity.storage_key().as_bytes());
                        (identity, None)
                    }
                    EntryKind::Regular => {
                        if archive_mode(Path::new(name), ContentKind::Mod).is_none() {
                            continue;
                        }
                        let file = directory.open_file(name)?;
                        let identity = FileIdentity::from_handle(&file)?;
                        let stamp = FileStamp::from_metadata(&file.metadata()?);
                        let sha256 = files::sha256_open_file(&file)?;
                        verify_archive(directory, name, &file, identity, &stamp)?;
                        digest_name(&mut digest, name);
                        digest.update([0]);
                        digest.update(sha256.as_bytes());
                        archives.insert(path.clone(), sha256);
                        (identity, Some(stamp))
                    }
                };
                observed.insert(path);
                evidence.push((name.clone(), identity, stamp));
            }
        }
        let snapshot = ModSnapshot {
            signature: format!("{:x}", digest.finalize()),
            archives,
            observed,
            root,
            directory,
            names,
            evidence,
        };
        snapshot.verify()?;
        Ok(snapshot)
    })
    .await
}

fn digest_name(digest: &mut sha2::Sha256, name: &std::ffi::OsStr) {
    use sha2::Digest;

    let name = name.as_encoded_bytes();
    digest.update((name.len() as u64).to_le_bytes());
    digest.update(name);
}

fn verify_archive(
    directory: &Directory,
    name: &std::ffi::OsStr,
    file: &fs::File,
    identity: FileIdentity,
    stamp: &FileStamp,
) -> io::Result<()> {
    if FileIdentity::from_handle(file)? != identity
        || &FileStamp::from_metadata(&file.metadata()?) != stamp
    {
        return Err(io::Error::other("mod changed while planning"));
    }
    directory.verify_file(name, identity)
}

pub(super) struct ModSnapshot {
    pub signature: String,
    pub archives: std::collections::HashMap<PathBuf, String>,
    pub observed: std::collections::HashSet<PathBuf>,
    root: Arc<Directory>,
    directory: Option<Arc<Directory>>,
    names: Vec<OsString>,
    evidence: Vec<(OsString, FileIdentity, Option<FileStamp>)>,
}

impl ModSnapshot {
    pub(super) fn verify(&self) -> io::Result<()> {
        self.root.verify_location()?;
        let Some(directory) = &self.directory else {
            return match self.root.entry_identity(std::ffi::OsStr::new("mods")) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
                Ok(_) => Err(io::Error::other(
                    "mods appeared during inventory verification",
                )),
            };
        };
        let mut current = directory.entry_names()?;
        current.sort();
        if current != self.names {
            return Err(io::Error::other(
                "mods entries changed during inventory verification",
            ));
        }
        for (name, identity, stamp) in &self.evidence {
            if let Some(stamp) = stamp {
                let file = directory.open_file(name)?;
                verify_archive(directory, name, &file, *identity, stamp)?;
            } else {
                directory.verify_file(name, *identity)?;
                if directory.entry_kind(name)? != EntryKind::Link {
                    return Err(io::Error::other("inventory link changed"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) async fn signature(root: PathBuf) -> Result<String> {
    Ok(snapshot(root).await?.signature)
}
