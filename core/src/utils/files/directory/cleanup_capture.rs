use super::{Directory, EntryKind, FileIdentity, StagedFile};
use crate::utils::object_store::StoreLock;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, TryLockError},
    io::{self, Write},
    path::Path,
    sync::Arc,
};

const PREFIX: &str = ".sonata-cleanup-";
const LOCK: &str = ".lock";
const PREPARING: &str = ".preparing";
const RECORD: &str = ".record";
const PAYLOAD: &str = ".payload";
const EMPTY_READY: &str = ".empty-ready";
const REPLACEMENT: &str = ".replacement";
const STAGED: &str = ".staged";
const STAGED_OWNER: &str = ".staged-owner";
const STAGED_PREPARING: &str = ".staged-preparing";

#[cfg(unix)]
type NativeName = Vec<u8>;
#[cfg(windows)]
type NativeName = Vec<u16>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    name: NativeName,
    identity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replacement: Option<String>,
}

/// Isolate the entry before mutating it and keep its original name available
/// for replay. Only the holder of the scope lock can act on the private name.
#[cfg(unix)]
pub(super) fn run(
    parent: &Directory,
    name: &OsStr,
    identity: FileIdentity,
    action: impl FnOnce(&Arc<Directory>, &OsStr) -> io::Result<()>,
) -> io::Result<()> {
    transact(parent, name, identity, None, |scope, payload, _| {
        action(scope, payload)
    })
}

pub(super) fn with_staged<W, T, E: From<io::Error>>(
    parent: &Directory,
    write: impl FnOnce(&mut File) -> Result<W, E>,
    publish: impl FnOnce(StagedFile<'_>, W) -> Result<T, E>,
) -> Result<T, E> {
    let scope = open(parent, true)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let _lock = lock(&scope)?;
    recover_locked(parent, &scope)?;
    let name = OsStr::new(STAGED);
    let preparing = OsStr::new(STAGED_PREPARING);
    let mut file = scope.create_staged_file(preparing)?;
    let identity = FileIdentity::from_handle(&file)?;
    let mut proof = scope.create_private_file(OsStr::new(STAGED_OWNER))?;
    proof.write_all(identity.storage_key().as_bytes())?;
    proof.sync_all()?;
    drop(proof);
    scope.move_cleanup_entry(preparing, identity, &scope, name)?;
    let result = write(&mut file).and_then(|value| {
        scope.verify_file(name, identity)?;
        checkpoint(parent, "staged");
        publish(
            StagedFile {
                directory: &scope,
                name,
                identity,
            },
            value,
        )
    });
    drop(file);
    if let Err(error) = recover_staged(&scope) {
        if result.is_ok() {
            return Err(error.into());
        }
        tracing::warn!(parent = %parent.path().display(), %error, "kept unconfirmed staged file");
    }
    result
}

fn recover_staged(scope: &Directory) -> io::Result<()> {
    let name = OsStr::new(STAGED);
    let preparing = OsStr::new(STAGED_PREPARING);
    if present(scope, STAGED)? {
        if present(scope, STAGED_PREPARING)? {
            return Err(io::Error::other("conflicting staged files"));
        }
        let marker = OsStr::new(STAGED_OWNER);
        let proof = scope.open_file(marker)?;
        let observation = super::FileObservation::read(&proof)?;
        let expected = crate::utils::object_store::catalog::read_open_regular(&proof, 49)?;
        scope.remove_verified_file(name, |file| {
            if FileIdentity::from_handle(file)?.storage_key().as_bytes() != expected {
                return Err(io::Error::other("staged file ownership changed"));
            }
            observation.verify(scope, marker, &proof)
        })?;
    } else if present(scope, STAGED_PREPARING)? {
        scope.remove_verified_file(preparing, |file| {
            if file.metadata()?.len() != 0 {
                return Err(io::Error::other("unconfirmed staged file has data"));
            }
            Ok(())
        })?;
    }
    unlink_optional(scope, STAGED_OWNER)
}

pub(super) fn replace_record(
    parent: &Directory,
    name: &OsStr,
    identity: FileIdentity,
    bytes: &[u8],
    verify: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    transact(
        parent,
        name,
        identity,
        Some(bytes),
        |scope, payload, replacement_identity| {
            let original = scope.open_staged_file(payload)?;
            if FileIdentity::from_handle(&original)? != identity {
                return Err(io::Error::other("record changed before replacement"));
            }
            let observation = super::FileObservation::read(&original)?;
            verify(&original)?;
            observation.verify(scope, payload, &original)?;
            let replacement = OsStr::new(REPLACEMENT);
            let file = scope.open_staged_file(replacement)?;
            let new_identity = FileIdentity::from_handle(&file)?;
            let observation = super::FileObservation::read(&file)?;
            if Some(new_identity) != replacement_identity
                || crate::utils::object_store::catalog::read_open_regular(&file, 1024 * 1024)?
                    != bytes
            {
                return Err(io::Error::other("staged record changed before publication"));
            }
            observation.verify(scope, replacement, &file)?;
            scope.move_cleanup_entry(replacement, new_identity, parent, name)?;
            checkpoint(parent, "replaced");
            scope.remove_verified_file(payload, |file| {
                if FileIdentity::from_handle(file)? != identity {
                    return Err(io::Error::other("record changed before cleanup"));
                }
                Ok(())
            })
        },
    )
}

fn transact(
    parent: &Directory,
    name: &OsStr,
    identity: FileIdentity,
    replacement: Option<&[u8]>,
    action: impl FnOnce(&Arc<Directory>, &OsStr, Option<FileIdentity>) -> io::Result<()>,
) -> io::Result<()> {
    parent.verify_file(name, identity)?;
    let scope = open(parent, true)?.ok_or(io::ErrorKind::NotFound)?;
    let _lock = lock(&scope)?;
    recover_locked(parent, &scope)?;
    parent.verify_file(name, identity)?;

    let replacement = replacement
        .map(|bytes| -> io::Result<_> {
            let mut file = scope.create_private_file(OsStr::new(REPLACEMENT))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            FileIdentity::from_handle(&file)
        })
        .transpose()?;
    #[cfg(unix)]
    let native = name.as_bytes().to_vec();
    #[cfg(windows)]
    let native = name.encode_wide().collect();
    let record = Record {
        name: native,
        identity: identity.storage_key(),
        replacement: replacement.map(|identity| identity.storage_key()),
    };
    let preparing = OsStr::new(PREPARING);
    let mut body = scope.create_private_file(preparing)?;
    body.write_all(&serde_json::to_vec(&record)?)?;
    body.sync_all()?;
    let record_identity = FileIdentity::from_handle(&body)?;
    drop(body);
    scope.move_cleanup_entry(preparing, record_identity, &scope, OsStr::new(RECORD))?;

    let payload = OsStr::new(PAYLOAD);
    parent.move_cleanup_entry(name, identity, &scope, payload)?;
    checkpoint(parent, "captured");
    let result = scope
        .verify_file(payload, identity)
        .and_then(|()| action(&scope, payload, replacement));
    if let Err(error) = result {
        recover_locked(parent, &scope).map_err(|restore| {
            io::Error::other(format!(
                "could not restore cleanup capture ({error}): {restore}"
            ))
        })?;
        return Err(error);
    }
    if present(&scope, PAYLOAD)? {
        return Err(io::Error::other(
            "cleanup capture still contains its payload",
        ));
    }
    clear_record(&scope)
}

pub(super) fn recover(parent: &Directory) -> io::Result<()> {
    let Some(scope) = open(parent, false)? else {
        return Ok(());
    };
    let _lock = lock(&scope)?;
    recover_locked(parent, &scope)
}

pub(super) fn completed(parent: &Directory, name: &OsStr) -> io::Result<bool> {
    if !name.as_encoded_bytes().starts_with(PREFIX.as_bytes())
        || name != scope_name(parent)?.as_str()
    {
        return Ok(false);
    }
    let Some(scope) = open(parent, false)? else {
        return Ok(false);
    };
    let lock = match scope.open_file(OsStr::new(LOCK)) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match lock.try_lock_shared() {
        Ok(()) => (),
        Err(TryLockError::WouldBlock) => return Ok(false),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let result = (|| {
        scope.verify_file(OsStr::new(LOCK), FileIdentity::from_handle(&lock)?)?;
        Ok(scope.raw_entry_names()? == [OsStr::new(LOCK)])
    })();
    lock.unlock()?;
    result
}

#[cfg(unix)]
pub(super) fn prepared_to_remove_empty(scope: &Directory) -> io::Result<()> {
    scope
        .create_private_file(OsStr::new(EMPTY_READY))?
        .sync_all()
}

fn recover_locked(parent: &Directory, scope: &Arc<Directory>) -> io::Result<()> {
    for name in scope.raw_entry_names()? {
        if ![
            LOCK,
            PREPARING,
            RECORD,
            PAYLOAD,
            EMPTY_READY,
            REPLACEMENT,
            STAGED,
            STAGED_OWNER,
            STAGED_PREPARING,
        ]
        .contains(&name.to_str().unwrap_or(""))
        {
            return Err(io::Error::other("unknown private cleanup layout"));
        }
    }
    let Some(record) = read_record(scope)? else {
        if present(scope, PAYLOAD)? || present(scope, EMPTY_READY)? {
            return Err(io::Error::other(
                "cleanup payload lacks its original record",
            ));
        }
        recover_staged(scope)?;
        unlink_optional(scope, REPLACEMENT)?;
        return unlink_optional(scope, PREPARING);
    };
    if present(scope, PREPARING)?
        || present(scope, STAGED)?
        || present(scope, STAGED_OWNER)?
        || present(scope, STAGED_PREPARING)?
    {
        return Err(io::Error::other("conflicting cleanup records"));
    }
    let payload = OsStr::new(PAYLOAD);
    #[cfg(unix)]
    let name = OsString::from_vec(record.name);
    #[cfg(windows)]
    let name = OsString::from_wide(&record.name);
    if Path::new(&name).file_name() != Some(name.as_os_str()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }

    if present(scope, PAYLOAD)? {
        let captured = scope.entry_identity(payload)?;
        if let Some(replacement) = record.replacement.as_ref() {
            match parent.open_file(&name) {
                Ok(file) if FileIdentity::from_handle(&file)?.storage_key() == *replacement => {
                    if captured.storage_key() != record.identity {
                        return Err(io::Error::other("replaced record cleanup identity changed"));
                    }
                    scope.remove_verified_file(payload, |file| {
                        if FileIdentity::from_handle(file)? != captured {
                            return Err(io::Error::other("replaced record changed before cleanup"));
                        }
                        Ok(())
                    })?;
                    return clear_record(scope);
                }
                Ok(_) => return Err(io::Error::other("replacement record identity changed")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        let ready = match scope.open_file(OsStr::new(EMPTY_READY)) {
            Ok(flag) if flag.metadata()?.len() == 0 => true,
            Ok(_) => return Err(io::Error::other("invalid cleanup finalization record")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if ready && scope.entry_kind(payload)? == EntryKind::Directory {
            let child = scope.child(payload)?;
            if child.identity()?.storage_key() == record.identity
                && child.raw_entry_names()?.is_empty()
            {
                scope.remove_empty_child_direct(child)?;
                return clear_record(scope);
            }
        }
        // Domain ownership and liveness are checked again after replay.
        // If the original name is occupied, leave both entries in place.
        scope.move_cleanup_entry(payload, captured, parent, &name)?;
    }
    clear_record(scope)
}

fn read_record(scope: &Directory) -> io::Result<Option<Record>> {
    let name = OsStr::new(RECORD);
    let file = match scope.open_file(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let bytes = crate::utils::object_store::catalog::read_open_regular(&file, 4096)?;
    scope.verify_file(name, FileIdentity::from_handle(&file)?)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn open(parent: &Directory, create: bool) -> io::Result<Option<Arc<Directory>>> {
    let name = scope_name(parent)?;
    let entry = OsStr::new(&name);
    #[cfg(unix)]
    let scope = match parent.child(entry) {
        Ok(scope) => scope,
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            match parent.mkdir(entry, true) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            parent.child(entry)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    let scope = {
        let parent = Arc::new(Directory {
            handle: parent.handle.try_clone()?,
            path: parent.path.clone(),
            _parent: parent._parent.clone(),
        });
        match parent.open_optional(Path::new(entry))? {
            Some(scope) => scope,
            None if create => match parent.create_private_child(entry) {
                Ok(scope) => scope,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    parent.child(entry)?
                }
                Err(error) => return Err(error),
            },
            None => return Ok(None),
        }
    };
    scope.verify_location()?;
    #[cfg(unix)]
    scope.require_private()?;
    Ok(Some(scope))
}

fn lock(scope: &Directory) -> io::Result<StoreLock> {
    let name = OsStr::new(LOCK);
    let file = scope.open_lock(name)?;
    let identity = FileIdentity::from_handle(&file)?;
    let lock = StoreLock::blocking_exclusive(file)?;
    scope.verify_file(name, identity)?;
    Ok(lock)
}

fn scope_name(parent: &Directory) -> io::Result<String> {
    Ok(format!(
        "{PREFIX}{}",
        parent.identity()?.storage_key().replace(':', "_")
    ))
}

fn clear_record(scope: &Directory) -> io::Result<()> {
    unlink_optional(scope, EMPTY_READY)?;
    unlink_optional(scope, REPLACEMENT)?;
    unlink_optional(scope, RECORD)
}

fn unlink_optional(scope: &Directory, name: &str) -> io::Result<()> {
    match scope.remove_verified_file(OsStr::new(name), |_| Ok(())) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn present(scope: &Directory, name: &str) -> io::Result<bool> {
    match scope.entry_identity(OsStr::new(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(super) fn checkpoint(parent: &Directory, phase: &str) {
    if std::env::var_os("SONATA_TEST_SCRATCH_CLEANUP_ROOT").as_deref()
        == Some(parent.path().as_os_str())
        && std::env::var("SONATA_TEST_SCRATCH_CLEANUP_PHASE")
            .ok()
            .as_deref()
            == Some(phase)
    {
        std::process::exit(76);
    }
}

#[cfg(not(test))]
fn checkpoint(_: &Directory, _: &str) {}
