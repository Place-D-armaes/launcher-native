use super::{read_open_regular, DeleteIntent, CAPTURE, INTENTS};
use crate::utils::files::{self, directory::Directory, identity::FileIdentity};
use std::{ffi::OsStr, fs, io, path::Path, sync::Arc};

pub(super) const BINDINGS: &str = ".bindings";

pub(in crate::utils::object_store) fn prepare_reimport(
    root: &Arc<Directory>,
    staged: &Directory,
    name: &OsStr,
    digests: &files::digest::FileDigests,
    identity: FileIdentity,
) -> io::Result<()> {
    let Some(intents) = root.open_optional(Path::new(INTENTS))? else {
        return Ok(());
    };
    let Some((intent, record)) = open_intent(&intents, &digests.sha256)? else {
        return Ok(());
    };
    if intent.sha1 != digests.sha1 || intent.size != digests.size_bytes {
        return Err(io::Error::other(
            "reimport bytes differ from the CAS deletion intent",
        ));
    }
    bind(&intents, &intent, &record, staged, name, identity)
}

pub(super) fn bind(
    intents: &Arc<Directory>,
    intent: &DeleteIntent,
    record: &fs::File,
    source: &Directory,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    let key = binding_key(intent, record)?;
    let bindings = private_child(&private_child(intents, CAPTURE)?, BINDINGS)?;
    let slot = format!("{}_{key}_{}", intent.sha256, identity_key(identity));
    let slot = OsStr::new(&slot);
    let name_in_journal = format!("{}.json", intent.sha256);
    verify_record(intents, OsStr::new(&name_in_journal), intent, record)?;
    source.verify_file(name, identity)?;
    match source.link_file(name, &bindings, slot) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    // The link keeps the authorized inode live even when publication has not
    // finished or its canonical name has moved into the GC quarantine.
    bindings.verify_file(slot, identity)?;
    verify_record(intents, OsStr::new(&name_in_journal), intent, record)
}

pub(super) fn matches(
    intents: &Arc<Directory>,
    intent: &DeleteIntent,
    identity: FileIdentity,
) -> io::Result<bool> {
    let Some(bindings) = intents.open_optional(&Path::new(CAPTURE).join(BINDINGS))? else {
        return Ok(false);
    };
    #[cfg(unix)]
    bindings.require_private()?;
    let Some((recorded, record)) = open_intent(intents, &intent.sha256)? else {
        return Ok(false);
    };
    if recorded != *intent {
        return Err(io::Error::other("CAS deletion intent changed"));
    }
    let key = binding_key(intent, &record)?;
    let slot = format!("{}_{key}_{}", intent.sha256, identity_key(identity));
    let slot = OsStr::new(&slot);
    match bindings.open_file(slot) {
        Ok(file) if FileIdentity::from_handle(&file)? == identity => {
            bindings.verify_file(slot, identity)?;
            verify_record(
                intents,
                OsStr::new(&format!("{}.json", intent.sha256)),
                intent,
                &record,
            )?;
            Ok(true)
        }
        Ok(_) => Err(io::Error::other("CAS deletion binding identity changed")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn validate(intents: &Arc<Directory>) -> io::Result<()> {
    let Some(bindings) = intents.open_optional(&Path::new(CAPTURE).join(BINDINGS))? else {
        return Ok(());
    };
    #[cfg(unix)]
    bindings.require_private()?;
    for name in bindings.entry_names()? {
        let (hash, key, object) = parse_name(&name)?;
        let file = bindings.open_file(&name)?;
        let identity = FileIdentity::from_handle(&file)?;
        if identity_key(identity) != object {
            return Err(io::Error::other("unconfirmed CAS deletion binding"));
        }
        let Some((intent, journal)) = open_intent(intents, hash)? else {
            return Err(io::Error::other(
                "CAS deletion binding lacks its original intent",
            ));
        };
        if binding_key(&intent, &journal)? != key {
            return Err(io::Error::other(
                "CAS deletion binding refers to a different intent",
            ));
        }
    }
    Ok(())
}

pub(super) fn has_any(intents: &Arc<Directory>, hash: &str) -> io::Result<bool> {
    let Some(bindings) = intents.open_optional(&Path::new(CAPTURE).join(BINDINGS))? else {
        return Ok(false);
    };
    let prefix = format!("{hash}_");
    Ok(bindings
        .entry_names()?
        .iter()
        .any(|name| name.as_encoded_bytes().starts_with(prefix.as_bytes())))
}

pub(super) fn discard(
    intents: &Arc<Directory>,
    intent: &DeleteIntent,
    record: &fs::File,
) -> io::Result<()> {
    let Some(bindings) = intents.open_optional(&Path::new(CAPTURE).join(BINDINGS))? else {
        return Ok(());
    };
    #[cfg(unix)]
    bindings.require_private()?;
    let key = binding_key(intent, record)?;
    for name in bindings.entry_names()? {
        let (hash, bound_record, object) = parse_name(&name)?;
        if hash != intent.sha256 {
            continue;
        }
        if bound_record != key {
            return Err(io::Error::other(
                "CAS deletion binding refers to a different intent",
            ));
        }
        bindings.remove_verified_file(&name, |file| {
            if identity_key(FileIdentity::from_handle(file)?) != object {
                return Err(io::Error::other("CAS deletion binding identity changed"));
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn open_intent(intents: &Directory, hash: &str) -> io::Result<Option<(DeleteIntent, fs::File)>> {
    let name = format!("{hash}.json");
    let name = OsStr::new(&name);
    let file = match intents.open_file(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let intent: DeleteIntent =
        serde_json::from_slice(&read_open_regular(&file, 4096)?).map_err(io::Error::other)?;
    intent.validate()?;
    if intent.sha256 != hash {
        return Err(io::Error::other("CAS deletion intent filename mismatch"));
    }
    intents.verify_file(name, FileIdentity::from_handle(&file)?)?;
    Ok(Some((intent, file)))
}

fn verify_record(
    intents: &Directory,
    name: &OsStr,
    intent: &DeleteIntent,
    record: &fs::File,
) -> io::Result<()> {
    let expected = FileIdentity::from_handle(record)?;
    let current = intents.open_file(name)?;
    let persisted: DeleteIntent =
        serde_json::from_slice(&read_open_regular(&current, 4096)?).map_err(io::Error::other)?;
    if persisted != *intent || FileIdentity::from_handle(&current)? != expected {
        return Err(io::Error::other("CAS deletion intent changed"));
    }
    intents.verify_file(name, expected)
}

fn binding_key(intent: &DeleteIntent, record: &fs::File) -> io::Result<String> {
    let mut identity = FileIdentity::from_handle(record)?
        .storage_key()
        .into_bytes();
    identity.extend_from_slice(&serde_json::to_vec(intent).map_err(io::Error::other)?);
    Ok(files::sha256(&identity))
}

fn identity_key(identity: FileIdentity) -> String {
    identity.storage_key().replace(':', "-")
}

fn parse_name(name: &OsStr) -> io::Result<(&str, &str, &str)> {
    let invalid = || io::Error::other("unknown CAS deletion binding");
    let (hash, suffix) = name
        .to_str()
        .and_then(|name| name.split_once('_'))
        .ok_or_else(invalid)?;
    let (key, object) = suffix.split_once('_').ok_or_else(invalid)?;
    let (volume, file) = object.split_once('-').ok_or_else(invalid)?;
    if !files::hash_valid(hash, 64)
        || !files::hash_valid(key, 64)
        || !files::hash_valid(volume, 16)
        || !files::hash_valid(file, 32)
    {
        return Err(invalid());
    }
    Ok((hash, key, object))
}

fn private_child(parent: &Arc<Directory>, name: &str) -> io::Result<Arc<Directory>> {
    let directory = match parent.open_optional(Path::new(name))? {
        Some(directory) => directory,
        None => match parent.create_private_child(OsStr::new(name)) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                parent.open_relative(Path::new(name))?
            }
            Err(error) => return Err(error),
        },
    };
    #[cfg(unix)]
    directory.require_private()?;
    Ok(directory)
}
