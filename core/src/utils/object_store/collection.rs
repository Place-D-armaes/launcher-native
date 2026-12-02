//! Replayable byte deletion, independent of domain roots and SQL metadata.
//! Admission and a complete domain snapshot are required before constructing
//! this capability; aliases are hints, never roots supplied by this module.
use super::{catalog::read_open_regular, ObjectStore, StoreMaintenance};
use crate::utils::files::{self, directory::Directory, identity::FileIdentity};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    path::Path,
    sync::Arc,
    time::Duration,
};

mod intent_binding;
pub(super) use intent_binding::prepare_reimport;

#[cfg(unix)]
mod metadata_capture;

pub(crate) const INTENTS: &str = ".sonata-gc";
pub(crate) const CAPTURE: &str = ".captured";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteIntent {
    pub(crate) version: u32,
    pub(crate) sha256: String,
    pub(crate) sha1: String,
    pub(crate) size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) identity: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PlannedDeletion {
    intent: DeleteIntent,
    journal: FileIdentity,
}

impl std::ops::Deref for PlannedDeletion {
    type Target = DeleteIntent;

    fn deref(&self) -> &Self::Target {
        &self.intent
    }
}

impl DeleteIntent {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let valid_identity = match (self.version, self.identity.as_deref()) {
            (1, None) => true,
            (2, Some(identity)) => identity.split_once(':').is_some_and(|(device, file)| {
                files::hash_valid(device, 16) && files::hash_valid(file, 32)
            }),
            _ => false,
        };
        if !valid_identity
            || !files::hash_valid(&self.sha256, 64)
            || !files::hash_valid(&self.sha1, 40)
            || self.sha256 != self.sha256.to_ascii_lowercase()
            || self.sha1 != self.sha1.to_ascii_lowercase()
        {
            return Err(io::Error::other("invalid object deletion intent"));
        }
        Ok(())
    }
}

/// Imports must keep a pending deletion's canonical name vacant until replay
/// can restore or retire the captured entry.
pub(super) fn require_no_capture(root: &Arc<Directory>, hash: &str) -> io::Result<()> {
    let Some(intents) = root.open_optional(Path::new(INTENTS))? else {
        return Ok(());
    };
    let Some(capture) = intents.open_optional(Path::new(CAPTURE))? else {
        return Ok(());
    };
    match capture.entry_identity(OsStr::new(hash)) {
        Ok(_) => Err(io::Error::other("object has pending deletion capture")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// An interrupted collector can own the alias or intent name as well as the
/// object name. Preserve those names until maintenance has replayed the move.
pub(super) fn require_no_import_captures(
    root: &Arc<Directory>,
    digests: &files::digest::FileDigests,
) -> io::Result<()> {
    let Some(capture) = root.open_optional(&Path::new(INTENTS).join(CAPTURE))? else {
        return Ok(());
    };
    let alias = format!("alias-{}-", digests.sha1);
    let intent = format!("intent-{}-", digests.sha256);
    if capture.entry_names()?.iter().any(|name| {
        name == digests.sha256.as_str()
            || name.as_encoded_bytes().starts_with(alias.as_bytes())
            || name.as_encoded_bytes().starts_with(intent.as_bytes())
    }) {
        return Err(io::Error::other(
            "CAS import conflicts with a pending deletion capture",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum MetadataEntry<'a> {
    Alias(&'a str),
    Intent(&'a str),
}

impl MetadataEntry<'_> {
    fn name(self) -> String {
        match self {
            Self::Alias(hash) => hash.to_owned(),
            Self::Intent(hash) => format!("{hash}.json"),
        }
    }
}

#[derive(Default)]
pub(crate) struct Roots {
    pub(crate) sha256: HashSet<String>,
    /// Checksums from durable profiles/placements or verified retained bytes,
    /// not values read from digest/URL aliases.
    pub(crate) sha1: HashSet<String>,
}

impl Roots {
    fn retains(&self, intent: &DeleteIntent) -> bool {
        self.sha256.contains(&intent.sha256) || self.sha1.contains(&intent.sha1)
    }
}

#[derive(Clone)]
pub(crate) struct Collection {
    maintenance: Arc<StoreMaintenance>,
    directory: Arc<Directory>,
    #[cfg(test)]
    hook: fn(&Path, &'static str),
}

impl Collection {
    pub(crate) fn new(maintenance: Arc<StoreMaintenance>) -> io::Result<Self> {
        maintenance.directory.verify_location()?;
        let directory = maintenance.directory.clone();
        Ok(Self {
            maintenance,
            directory,
            #[cfg(test)]
            hook: |_, _| {},
        })
    }

    #[cfg(test)]
    pub(crate) fn with_test_hook(mut self, hook: fn(&Path, &'static str)) -> Self {
        self.hook = hook;
        self
    }

    fn checkpoint(&self, _phase: &'static str) {
        #[cfg(test)]
        (self.hook)(self.maintenance.root(), _phase);
    }

    pub(crate) fn plan(&self, retained: &Roots, age: Duration) -> io::Result<Vec<PlannedDeletion>> {
        let mut plan = HashMap::new();
        if let Some(intents) = self.directory.open_optional(Path::new(INTENTS))? {
            intents.recover_cleanup()?;
            let capture = intents.open_optional(Path::new(CAPTURE))?;
            #[cfg(unix)]
            if let Some(capture) = &capture {
                self.restore_metadata_captures(&intents, capture)?;
            }
            intent_binding::validate(&intents)?;
            let names = intents.entry_names()?;
            if let Some(capture) = &capture {
                #[cfg(unix)]
                capture.require_private()?;
                let journal_names: HashSet<_> = names.iter().map(|name| name.as_os_str()).collect();
                for name in capture.entry_names()? {
                    if name == intent_binding::BINDINGS {
                        continue;
                    }
                    let hash = name.to_str().filter(|hash| files::hash_valid(hash, 64));
                    if !hash.is_some_and(|hash| {
                        journal_names.contains(OsStr::new(&format!("{hash}.json")))
                    }) {
                        return Err(io::Error::other("unowned object deletion capture"));
                    }
                }
            }
            for name in names {
                if name == CAPTURE {
                    continue;
                }
                let file = intents.open_file(&name)?;
                let intent: DeleteIntent = serde_json::from_slice(&read_open_regular(&file, 4096)?)
                    .map_err(io::Error::other)?;
                let identity = FileIdentity::from_handle(&file)?;
                intents.verify_file(&name, identity)?;
                intent.validate()?;
                if name != format!("{}.json", intent.sha256).as_str() {
                    return Err(io::Error::other("deletion intent filename mismatch"));
                }
                let keep = retained.retains(&intent);
                let intent = PlannedDeletion {
                    intent,
                    journal: identity,
                };
                if let Some(capture) = &capture {
                    if self.plan_captured(capture, &intent, keep, age)? {
                        if !keep {
                            plan.insert(intent.sha256.clone(), intent);
                            continue;
                        }
                    }
                }
                if keep {
                    if intent_binding::has_any(&intents, &intent.sha256)? {
                        continue;
                    }
                    self.remove_metadata(
                        &intents,
                        MetadataEntry::Intent(&intent.sha256),
                        |opened| {
                            if FileIdentity::from_handle(opened)? != identity {
                                return Err(io::Error::other("retained deletion intent changed"));
                            }
                            Ok(())
                        },
                    )?;
                    continue;
                }
                if let Some((parent, candidate)) = self.open_object(&intent.sha256)? {
                    if !old_enough(&candidate, age)? {
                        continue;
                    }
                    let object_identity = FileIdentity::from_handle(&candidate)?;
                    if !self.intent_matches_identity(&intent, object_identity)? {
                        if intent.identity.is_some()
                            || intent_binding::has_any(&intents, &intent.sha256)?
                        {
                            return Err(io::Error::other("deletion candidate identity changed"));
                        }
                        // Upgrade a legacy intent without changing the old record.
                        verify_bytes(&candidate, &intent)?;
                        intent_binding::bind(
                            &intents,
                            &intent,
                            &file,
                            &parent,
                            OsStr::new(&intent.sha256),
                            object_identity,
                        )?;
                    }
                }
                plan.insert(intent.sha256.clone(), intent);
            }
            intents.verify_location()?;
        }
        let Some(objects) = self.directory.open_optional(Path::new("objects/sha256"))? else {
            return Ok(plan.into_values().collect());
        };
        for shard in objects.entry_names()? {
            let Some(prefix) = shard.to_str() else {
                continue;
            };
            if !files::hash_valid(prefix, 2) || prefix != prefix.to_ascii_lowercase() {
                continue;
            }
            let directory = objects.open_relative(Path::new(prefix))?;
            for entry in directory.entry_names()? {
                let Some(hash) = entry.to_str().map(str::to_owned) else {
                    continue;
                };
                if !files::hash_valid(&hash, 64)
                    || !hash.starts_with(prefix)
                    || hash != hash.to_ascii_lowercase()
                    || retained.sha256.contains(&hash)
                    || plan.contains_key(&hash)
                {
                    continue;
                }
                let name = OsStr::new(&hash);
                let file = directory.open_file(name)?;
                if !old_enough(&file, age)? {
                    continue;
                }
                let digests = files::digest::retention_digests(&file)?;
                if digests.sha256 != hash || retained.sha1.contains(&digests.sha1) {
                    continue;
                }
                let identity = FileIdentity::from_handle(&file)?;
                directory.verify_file(name, identity)?;
                let intent = DeleteIntent {
                    version: 2,
                    sha256: hash.clone(),
                    sha1: digests.sha1,
                    size: digests.size_bytes,
                    identity: Some(identity.storage_key()),
                };
                let intents = self.directory.create_relative(Path::new(INTENTS))?;
                let bytes = serde_json::to_vec(&intent).map_err(io::Error::other)?;
                let name = format!("{hash}.json");
                intents.with_staged_file(
                    |file| {
                        use std::io::Write;
                        file.write_all(&bytes)?;
                        file.sync_all()
                    },
                    |staged, ()| staged.publish(&intents, OsStr::new(&name)),
                )?;
                self.checkpoint("intent");
                let record = intents.open_file(OsStr::new(&name))?;
                let journal = FileIdentity::from_handle(&record)?;
                let intent = PlannedDeletion { intent, journal };
                self.verify_plan_record(&intent)?;
                plan.insert(hash, intent);
            }
            directory.verify_location()?;
        }
        objects.verify_location()?;
        Ok(plan.into_values().collect())
    }

    pub(crate) fn unlink(&self, intent: &PlannedDeletion) -> io::Result<bool> {
        intent.validate()?;
        self.verify_plan_record(intent)?;
        #[cfg(unix)]
        let removed = self.unlink_captured(intent)?;
        #[cfg(not(unix))]
        let removed = self.unlink_open(intent)?;
        if let Some(directory) = self.directory.open_optional(Path::new("aliases/sha1"))? {
            let name = OsStr::new(&intent.sha1);
            match directory.open_file(name) {
                Ok(file) => {
                    if read_open_regular(&file, 64)? == intent.sha256.as_bytes() {
                        let identity = FileIdentity::from_handle(&file)?;
                        self.remove_metadata(
                            &directory,
                            MetadataEntry::Alias(&intent.sha1),
                            |opened| {
                                if FileIdentity::from_handle(opened)? != identity
                                    || read_open_regular(opened, 64)? != intent.sha256.as_bytes()
                                {
                                    return Err(io::Error::other(
                                        "CAS alias changed before removal",
                                    ));
                                }
                                Ok(())
                            },
                        )?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        self.checkpoint("alias");
        Ok(removed)
    }

    #[cfg(not(unix))]
    fn unlink_open(&self, intent: &PlannedDeletion) -> io::Result<bool> {
        let name = OsStr::new(&intent.sha256);
        if let Some((directory, opened)) = self.open_object(&intent.sha256)? {
            let identity = FileIdentity::from_handle(&opened)?;
            directory
                .remove_verified_file(name, |file| {
                    if FileIdentity::from_handle(file)? != identity {
                        return Err(io::Error::other("deletion candidate identity changed"));
                    }
                    self.verify_object(file, intent)
                })
                .map_err(|error| {
                    io::Error::other(format!(
                        "could not verify CAS removal for {}: {error}",
                        intent.sha256
                    ))
                })?;
            self.checkpoint("unlink");
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn plan_captured(
        &self,
        directory: &Directory,
        intent: &PlannedDeletion,
        keep: bool,
        age: Duration,
    ) -> io::Result<bool> {
        let file = match directory.open_file(OsStr::new(&intent.sha256)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            if self.open_object(&intent.sha256)?.is_some() {
                return Err(io::Error::other(
                    "canonical object conflicts with deletion capture",
                ));
            }
            let observed = FileIdentity::from_handle(&file)?;
            if let Err(error) = self.verify_object(&file, intent) {
                self.restore_capture(directory, intent, observed)?;
                return Err(error);
            }
            if keep || !old_enough(&file, age)? {
                self.restore_capture(directory, intent, observed)?;
                return Ok(keep);
            }
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let _ = (file, keep, age);
            Err(io::Error::other(
                "object capture awaits recovery on its original platform",
            ))
        }
    }

    #[cfg(unix)]
    fn unlink_captured(&self, intent: &PlannedDeletion) -> io::Result<bool> {
        let name = OsStr::new(&intent.sha256);
        let mut quarantine = self
            .directory
            .open_optional(&Path::new(INTENTS).join(CAPTURE))?;
        let existing = match &quarantine {
            Some(directory) => match directory.entry_identity(name) {
                Ok(_) => true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            },
            None => false,
        };
        if !existing {
            let Some((parent, opened)) = self.open_object(&intent.sha256)? else {
                return Ok(false);
            };
            self.verify_object(&opened, intent)?;
            let observed = FileIdentity::from_handle(&opened)?;
            if quarantine.is_none() {
                let intents = self.directory.open_relative(Path::new(INTENTS))?;
                quarantine = Some(intents.create_private_child(OsStr::new(CAPTURE))?);
            }
            let destination = quarantine.as_ref().ok_or(io::ErrorKind::NotFound)?;
            destination.require_private()?;
            parent.verify_file(name, observed)?;
            self.checkpoint("before-capture");
            parent.move_file_exclusive(name, destination, name)?;
            self.checkpoint("captured");
        }
        let quarantine = quarantine.ok_or(io::ErrorKind::NotFound)?;
        quarantine.require_private()?;
        let file = quarantine.open_file(name)?;
        let identity = FileIdentity::from_handle(&file)?;
        if let Err(error) = self.verify_object(&file, intent) {
            self.restore_capture(&quarantine, intent, identity)?;
            return Err(error);
        }
        if self.open_object(&intent.sha256)?.is_some() {
            return Err(io::Error::other(
                "canonical object conflicts with deletion capture",
            ));
        }
        quarantine.remove_verified_file(name, |file| {
            if identity != FileIdentity::from_handle(file)? {
                return Err(io::Error::other("object deletion capture changed"));
            }
            self.verify_object(file, intent)
        })?;
        self.checkpoint("unlink");
        Ok(true)
    }

    #[cfg(unix)]
    fn restore_capture(
        &self,
        directory: &Directory,
        intent: &DeleteIntent,
        identity: FileIdentity,
    ) -> io::Result<()> {
        let name = OsStr::new(&intent.sha256);
        directory.verify_file(name, identity)?;
        let parent = self.object_parent(&intent.sha256)?;
        directory.move_file_exclusive(name, &parent, name)
    }

    /// Called only after every domain metadata commit has completed. Removing
    /// bytes never removes identity/provenance or semantic placements here.
    pub(crate) fn clear_finished_intents(&self, completed: &[PlannedDeletion]) -> io::Result<()> {
        let Some(directory) = self.directory.open_optional(Path::new(INTENTS))? else {
            return Ok(());
        };
        for intent in completed {
            intent.validate()?;
            require_no_capture(&self.directory, &intent.sha256)?;
            if self.open_object(&intent.sha256)?.is_none() {
                self.remove_metadata(&directory, MetadataEntry::Intent(&intent.sha256), |file| {
                    let persisted: DeleteIntent =
                        serde_json::from_slice(&read_open_regular(file, 4096)?)
                            .map_err(io::Error::other)?;
                    if persisted != intent.intent
                        || FileIdentity::from_handle(file)? != intent.journal
                    {
                        return Err(io::Error::other("object deletion intent changed"));
                    }
                    intent_binding::discard(&directory, intent, file)
                })?;
            }
        }
        // Keep the empty private capture directory available for future
        // maintenance. It is infrastructure, with no pending entries.
        Ok(())
    }

    #[cfg(not(unix))]
    fn remove_metadata(
        &self,
        directory: &Directory,
        entry: MetadataEntry<'_>,
        verify: impl FnOnce(&fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        directory.remove_verified_file(OsStr::new(&entry.name()), verify)
    }

    pub(crate) fn verify_completed(&self, plan: &[PlannedDeletion]) -> io::Result<()> {
        for intent in plan {
            self.verify_plan_record(intent)?;
            require_no_capture(&self.directory, &intent.sha256)?;
            if self.open_object(&intent.sha256)?.is_some() {
                return Err(io::Error::other(
                    "deleted object was replaced before commit",
                ));
            }
        }
        Ok(())
    }

    fn verify_plan_record(&self, intent: &PlannedDeletion) -> io::Result<()> {
        let directory = self.directory.open_relative(Path::new(INTENTS))?;
        let name = format!("{}.json", intent.sha256);
        let name = OsStr::new(&name);
        let file = directory.open_file(name)?;
        let persisted: DeleteIntent =
            serde_json::from_slice(&read_open_regular(&file, 4096)?).map_err(io::Error::other)?;
        if persisted != intent.intent || FileIdentity::from_handle(&file)? != intent.journal {
            return Err(io::Error::other("object deletion intent changed"));
        }
        directory.verify_file(name, intent.journal)
    }

    fn intent_matches_identity(
        &self,
        intent: &DeleteIntent,
        identity: FileIdentity,
    ) -> io::Result<bool> {
        if intent.identity.as_deref() == Some(identity.storage_key().as_str()) {
            return Ok(true);
        }
        let intents = self.directory.open_relative(Path::new(INTENTS))?;
        intent_binding::matches(&intents, intent, identity)
    }

    fn verify_object(&self, file: &fs::File, intent: &PlannedDeletion) -> io::Result<()> {
        self.verify_plan_record(intent)?;
        if !self.intent_matches_identity(intent, FileIdentity::from_handle(file)?)? {
            return Err(io::Error::other("deletion candidate identity changed"));
        }
        verify_bytes(file, intent)
    }

    fn open_object(&self, hash: &str) -> io::Result<Option<(Arc<Directory>, fs::File)>> {
        let parent = self.object_parent(hash).and_then(|parent| {
            parent
                .open_file(OsStr::new(hash))
                .map(|file| (parent, file))
        });
        match parent {
            Ok((parent, file)) => Ok(Some((parent, file))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn object_parent(&self, hash: &str) -> io::Result<Arc<Directory>> {
        let path = ObjectStore::new(self.maintenance.root().to_owned()).path_for(hash)?;
        let relative = path
            .strip_prefix(self.maintenance.root())
            .map_err(io::Error::other)?;
        self.directory.open_entry_parent(relative)
    }
}

fn old_enough(file: &fs::File, minimum_age: Duration) -> io::Result<bool> {
    Ok(file
        .metadata()?
        .modified()?
        .elapsed()
        .is_ok_and(|age| age >= minimum_age))
}

fn verify_bytes(file: &fs::File, intent: &DeleteIntent) -> io::Result<()> {
    let digests = files::digest::retention_digests(file)?;
    if digests.sha256 != intent.sha256
        || digests.sha1 != intent.sha1
        || digests.size_bytes != intent.size
    {
        return Err(io::Error::other("object changed since deletion intent"));
    }
    Ok(())
}
