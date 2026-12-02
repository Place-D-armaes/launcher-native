use super::{is_partial, OWNER_EXTENSION};
use crate::utils::{
    files::{directory::Directory, identity::FileIdentity},
    object_store::StoreLock,
};
use std::{ffi::OsStr, fs::File, io, path::Path, sync::Arc};

pub(super) const PREFIX: &str = ".sonata-partial-gc-";
const LOCK: &str = ".lock";

fn scope_name(parent: &Directory) -> io::Result<String> {
    Ok(format!(
        "{PREFIX}{}",
        parent.identity()?.storage_key().replace(':', "_")
    ))
}

fn scope(parent: &Arc<Directory>, create: bool) -> io::Result<Option<(Arc<Directory>, File)>> {
    let name = scope_name(parent)?;
    let directory = match parent.open_optional(Path::new(&name))? {
        Some(directory) => directory,
        None if create => match parent.create_private_child(OsStr::new(&name)) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                parent.open_relative(Path::new(&name))?
            }
            Err(error) => return Err(error),
        },
        None => return Ok(None),
    };
    directory.require_private()?;
    let lock = directory.open_lock(OsStr::new(LOCK))?;
    Ok(Some((directory, lock)))
}

pub(super) fn is_scope(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(PREFIX.as_bytes())
}

pub(super) fn completed(parent: &Arc<Directory>, name: &OsStr) -> io::Result<bool> {
    if !is_scope(name) {
        return Ok(false);
    }
    if name != scope_name(parent)?.as_str() {
        return Err(io::Error::other("download cleanup capture parent changed"));
    }
    let directory = parent.open_relative(Path::new(name))?;
    directory.require_private()?;
    let lock = directory.open_file(OsStr::new(LOCK))?;
    lock.try_lock_shared().map_err(lock_error)?;
    let result = (|| {
        directory.verify_file(OsStr::new(LOCK), FileIdentity::from_handle(&lock)?)?;
        if directory.entry_names()? != [OsStr::new(LOCK)] {
            return Err(io::Error::other("pending download cleanup capture"));
        }
        Ok(true)
    })();
    lock.unlock()?;
    result
}

fn lock_error(error: std::fs::TryLockError) -> io::Error {
    match error {
        std::fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
        std::fs::TryLockError::Error(error) => error,
    }
}

#[cfg(test)]
pub(super) fn create_test_scope(parent: &Arc<Directory>) -> io::Result<Arc<Directory>> {
    scope(parent, true)?
        .map(|(directory, _lock)| directory)
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

pub(super) fn restore(parent: &Arc<Directory>) -> io::Result<()> {
    let Some((directory, lock)) = scope(parent, false)? else {
        return Ok(());
    };
    let _lock = StoreLock::blocking_exclusive(lock)?;
    recover_locked(parent, &directory)
}

fn recover_locked(parent: &Directory, directory: &Directory) -> io::Result<()> {
    for name in directory.entry_names()? {
        if name == LOCK {
            continue;
        }
        let path = Path::new(&name);
        let marker = path.extension() == Some(OsStr::new(OWNER_EXTENSION))
            && path
                .file_stem()
                .is_some_and(|stem| is_partial(Path::new(stem)));
        if !is_partial(path) && !marker {
            return Err(io::Error::other("unknown download cleanup capture"));
        }
        directory.move_file_exclusive(&name, parent, &name)?;
    }
    Ok(())
}

pub(super) fn remove(
    parent: &Arc<Directory>,
    name: &OsStr,
    identity: FileIdentity,
    verify: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    with_entry(parent, name, identity, |directory, file| {
        verify(file)?;
        directory.verify_file(name, identity)?;
        directory.unlink(name)
    })
}

pub(super) fn remove_owned(
    parent: &Arc<Directory>,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    remove(parent, name, identity, |_| Ok(()))
}

pub(super) fn publish(
    parent: &Arc<Directory>,
    source: &OsStr,
    identity: FileIdentity,
    destination: &OsStr,
) -> io::Result<()> {
    with_entry(parent, source, identity, |directory, _file| {
        parent.require_regular_or_missing(destination)?;
        directory.replace_file_into(source, parent, destination)
    })
}

fn with_entry(
    parent: &Arc<Directory>,
    name: &OsStr,
    identity: FileIdentity,
    action: impl FnOnce(&Directory, &File) -> io::Result<()>,
) -> io::Result<()> {
    parent.verify_file(name, identity)?;
    let (directory, lock) = scope(parent, true)?.ok_or(io::ErrorKind::NotFound)?;
    let lock_identity = FileIdentity::from_handle(&lock)?;
    let _lock = StoreLock::blocking_exclusive(lock)?;
    directory.verify_file(OsStr::new(LOCK), lock_identity)?;
    recover_locked(parent, &directory)?;
    parent.verify_file(name, identity)?;
    parent.move_file_exclusive(name, &directory, name)?;
    #[cfg(test)]
    super::tests::capture_checkpoint(parent.path(), name);
    let result = (|| {
        let file = directory.open_file(name)?;
        if FileIdentity::from_handle(&file)? != identity {
            return Err(io::Error::other(
                "download cleanup capture identity changed",
            ));
        }
        action(&directory, &file)
    })();
    if let Err(error) = result {
        directory
            .move_file_exclusive(name, parent, name)
            .map_err(|restore| {
                io::Error::other(format!(
                    "could not restore download cleanup capture ({error}): {restore}"
                ))
            })?;
        return Err(error);
    }
    Ok(())
}
