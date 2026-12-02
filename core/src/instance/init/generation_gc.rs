//! Generation deletion is a replayable rename-to-quarantine protocol. Only
//! generations with a matching durable owner record are candidates; old/unknown
//! generations are never inferred from their directory name alone.
use super::{error::Result, retention};
use crate::{
    data::layout::LauncherPaths,
    utils::{
        files::{self, directory::Directory, identity::FileIdentity},
        object_store::catalog::{read_open_regular, RootCatalog},
        process, process_pin,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RECORD: &str = ".sonata-generation.json";
const OWNER: &str = ".sonata-owner";
const QUEUE: &str = ".sonata-runtime-gc/generations";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GenerationOwner {
    version: u32,
    instance: i64,
    generation: uuid::Uuid,
    database: Option<String>,
    pid: u32,
    created: u64,
}

impl GenerationOwner {
    pub(super) fn new(
        database: Option<String>,
        instance: i64,
        generation: uuid::Uuid,
    ) -> io::Result<Self> {
        Ok(Self {
            version: 1,
            instance,
            generation,
            database,
            pid: std::process::id(),
            created: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs(),
        })
    }

    fn relative(&self) -> PathBuf {
        PathBuf::from("instances")
            .join(self.instance.to_string())
            .join(self.generation.to_string())
    }

    fn validate(&self) -> io::Result<()> {
        if self.version != 1
            || self.pid == 0
            || self
                .database
                .as_ref()
                .is_some_and(|identity| !files::hash_valid(identity, 32))
        {
            return Err(io::Error::other("invalid generation ownership record"));
        }
        Ok(())
    }

    #[cfg(test)]
    fn write(&self, root: &Path) -> io::Result<()> {
        let root = crate::utils::files::directory::Directory::ensure_path(root)?;
        self.write_in(&root)
    }

    pub(super) fn write_in(&self, root: &Directory) -> io::Result<()> {
        let body = serde_json::to_vec(self).map_err(io::Error::other)?;
        root.write_bytes(std::ffi::OsStr::new(RECORD), &body)
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    version: u32,
    owner: GenerationOwner,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
}

impl Intent {
    fn verify_directory(&self, directory: &Directory) -> io::Result<()> {
        directory.verify_location()?;
        let actual = directory.identity()?.storage_key();
        if self.identity.as_deref() != Some(actual.as_str()) {
            return Err(io::Error::other(
                "generation directory identity changed since deletion intent",
            ));
        }
        Ok(())
    }
}

/// The entire snapshot/rename/remove protocol is owned, including SQL locks.
pub(crate) async fn collect(paths: Arc<LauncherPaths>, minimum_age: Duration) -> Result<usize> {
    async_std::task::spawn(async move {
        let snapshot = retention::snapshot(&paths).await?;
        tracing::debug!(
            roots = snapshot.generations.len(),
            hashes = snapshot.sha1.len(),
            "runtime generation roots gate validated"
        );
        #[cfg(test)]
        tests::checkpoint(snapshot.maintenance.root(), "snapshot").await;
        let worker = snapshot.maintenance.clone();
        let roots = snapshot.generations.clone();
        let owners: HashSet<_> = RootCatalog::owners(&worker)?
            .into_iter()
            .map(|owner| owner.identity)
            .collect();
        let removed = async_std::task::spawn_blocking(move || {
            collect_files(worker.directory(), &roots, &owners, minimum_age)
        })
        .await?;
        snapshot.databases.close().await;
        Ok(removed)
    })
    .await
}

fn read_entry(directory: &Directory, name: &OsStr, limit: u64) -> io::Result<Vec<u8>> {
    let file = directory.open_file(name)?;
    let bytes = read_open_regular(&file, limit)?;
    directory.verify_file(name, FileIdentity::from_handle(&file)?)?;
    Ok(bytes)
}

fn has_owner_pid(directory: &Directory, expected: u32) -> io::Result<bool> {
    let bytes = read_entry(directory, OsStr::new(OWNER), 10)?;
    Ok(process::read_owner_from(bytes.as_slice()) == Some(expected))
}

fn record(directory: &Directory) -> io::Result<GenerationOwner> {
    let owner: GenerationOwner =
        serde_json::from_slice(&read_entry(directory, OsStr::new(RECORD), 4096)?)
            .map_err(io::Error::other)?;
    owner.validate()?;
    if !has_owner_pid(directory, owner.pid)? {
        return Err(io::Error::other("generation owner PID mismatch"));
    }
    Ok(owner)
}

fn walk_files(
    mut directories: Vec<Arc<Directory>>,
    mut visit: impl FnMut(&std::fs::File) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut inspected = 0usize;
    while let Some(directory) = directories.pop() {
        directory.recover_cleanup()?;
        for name in directory.entry_names()? {
            if crate::utils::download::sweep::completed_cleanup_scope(&directory, &name)? {
                continue;
            }
            inspected += 1;
            if inspected > 1_000_000 {
                return Err(io::Error::other("generation roots scan exceeds bound"));
            }
            if directory.entry_is_directory(&name)? {
                directories.push(directory.open_relative(Path::new(&name))?);
            } else {
                let file = directory.open_file(&name)?;
                let more = visit(&file)?;
                directory.verify_file(&name, FileIdentity::from_handle(&file)?)?;
                if !more {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn old_tree(directory: &Arc<Directory>, minimum_age: Duration) -> io::Result<bool> {
    walk_files(vec![directory.clone()], |file| {
        Ok(file
            .metadata()?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age >= minimum_age))
    })
}

fn known_tree(directory: &Arc<Directory>) -> io::Result<bool> {
    directory.recover_cleanup()?;
    for name in directory.entry_names()? {
        if crate::utils::download::sweep::completed_cleanup_scope(directory, &name)? {
            continue;
        }
        match name.to_str() {
            Some(RECORD | OWNER) => {
                directory.open_file(&name)?;
            }
            Some("maven" | "work" | ".sonata-processes") => {
                directory.open_relative(Path::new(&name))?;
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn eligible(
    directory: &Arc<Directory>,
    owner: &GenerationOwner,
    owners: &HashSet<String>,
    minimum_age: Duration,
) -> io::Result<bool> {
    Ok(owner
        .database
        .as_ref()
        .is_some_and(|identity| owners.contains(identity))
        && !process::may_be_alive(owner.pid)
        && UNIX_EPOCH
            .checked_add(Duration::from_secs(owner.created))
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age >= minimum_age)
        && process_pin::allows_cleanup_in(directory)?
        && known_tree(directory)?
        && old_tree(directory, minimum_age)?)
}

fn collect_files(
    base: &Arc<Directory>,
    current: &HashSet<PathBuf>,
    owners: &HashSet<String>,
    age: Duration,
) -> io::Result<usize> {
    base.verify_location()?;
    let root = base.path();
    let queue_relative = Path::new(QUEUE);
    let mut queue_directory = base.open_optional(queue_relative)?;
    let mut pending = HashMap::new();
    if let Some(queue) = &queue_directory {
        queue.recover_cleanup()?;
        let names = queue.entry_names()?;
        for entry in &names {
            let name = entry;
            let name = name
                .to_str()
                .ok_or_else(|| io::Error::other("unknown generation deletion entry"))?;
            if !name.ends_with(".json") {
                continue;
            } // data dirs are validated below
            let intent: Intent = serde_json::from_slice(&read_entry(queue, entry, 4096)?)
                .map_err(io::Error::other)?;
            intent.owner.validate()?;
            if intent.version == 1 && intent.identity.is_none() {
                return Err(io::Error::other(
                    "historical generation deletion intent has no file identity",
                ));
            }
            if intent.version != 2
                || intent.identity.as_deref().is_none_or(|identity| {
                    !identity.split_once(':').is_some_and(|(device, file)| {
                        files::hash_valid(device, 16) && files::hash_valid(file, 32)
                    })
                })
                || name != format!("{}.json", intent.owner.generation)
                || !intent
                    .owner
                    .database
                    .as_ref()
                    .is_some_and(|identity| owners.contains(identity))
            {
                return Err(io::Error::other("unknown generation deletion intent"));
            }
            pending.insert(intent.owner.generation, intent);
        }
        // An unowned quarantine directory must not be silently ignored.
        for entry in &names {
            let name = entry;
            let name = name
                .to_str()
                .ok_or_else(|| io::Error::other("unknown generation deletion entry"))?;
            if name.ends_with(".json") {
                continue;
            }
            let id = uuid::Uuid::parse_str(name).map_err(io::Error::other)?;
            if id.to_string() != name || !pending.contains_key(&id) {
                return Err(io::Error::other("unowned generation quarantine"));
            }
            queue.open_relative(Path::new(entry))?;
        }
    }
    if let Some(instances) = base.open_optional(Path::new("instances"))? {
        for instance_name in instances.entry_names()? {
            let instance = match instances.open_relative(Path::new(&instance_name)) {
                Ok(directory) => directory,
                Err(error) if error.kind() == io::ErrorKind::NotADirectory => continue,
                Err(error) => return Err(error),
            };
            instance.recover_cleanup()?;
            for entry in instance.entry_names()? {
                let relative = Path::new("instances").join(&instance_name).join(&entry);
                if current.contains(&relative) {
                    continue;
                }
                let generation = match instance.open_relative(Path::new(&entry)) {
                    Ok(directory) => directory,
                    Err(error) if error.kind() == io::ErrorKind::NotADirectory => continue,
                    Err(error) => return Err(error),
                };
                let Ok(owner) = record(&generation) else {
                    continue;
                }; // historical/unknown preserved
                if let Err(error) =
                    crate::utils::process_confinement::sweep_generation_sandboxes(&generation)
                {
                    tracing::debug!(
                        path = %generation.path().display(),
                        %error,
                        "deferred orphaned sandbox cleanup before generation retention"
                    );
                }
                if relative != owner.relative() || !eligible(&generation, &owner, owners, age)? {
                    continue;
                }
                if let Some(previous) = pending.get(&owner.generation) {
                    if previous.owner != owner {
                        return Err(io::Error::other("generation owner changed during deletion"));
                    }
                    previous.verify_directory(&generation)?;
                } else {
                    if queue_directory.is_none() {
                        queue_directory = Some(base.create_relative(queue_relative)?);
                    }
                    let directory = queue_directory.as_ref().ok_or(io::ErrorKind::NotFound)?;
                    let intent = Intent {
                        version: 2,
                        owner: owner.clone(),
                        identity: Some(generation.identity()?.storage_key()),
                    };
                    directory.write_bytes(
                        OsStr::new(&format!("{}.json", owner.generation)),
                        &serde_json::to_vec(&intent).map_err(io::Error::other)?,
                    )?;
                    checkpoint(root, "intent");
                    pending.insert(owner.generation, intent);
                }
            }
        }
    }
    let mut removed = 0;
    let Some(queue_directory) = queue_directory else {
        return Ok(0);
    };
    for plan in pending.into_values() {
        let owner = &plan.owner;
        // Replay validates every original ancestor as well as quarantine. A
        // linked instance directory must not redirect a previously valid intent.
        let relative = owner.relative();
        let relative_parent = relative.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let generation = owner.generation.to_string();
        let name = OsStr::new(&generation);
        let original_parent = base.open_optional(relative_parent)?;
        let original = match &original_parent {
            Some(parent) => parent.open_optional(Path::new(name))?,
            None => None,
        };
        let mut tombstone = queue_directory.open_optional(Path::new(name))?;
        if let Some(tombstone) = &tombstone {
            tombstone.recover_cleanup()?;
        }
        for directory in [original.as_ref(), tombstone.as_ref()]
            .into_iter()
            .flatten()
        {
            plan.verify_directory(directory)?;
        }
        let intent = format!("{}.json", owner.generation);
        if current.contains(&owner.relative()) {
            if let Some(tombstone) = tombstone {
                if original.is_some() {
                    return Err(io::Error::other(
                        "new generation root conflicts with quarantine",
                    ));
                }
                if record(&tombstone)? != *owner
                    || !known_tree(&tombstone)?
                    || !old_tree(&tombstone, Duration::ZERO)?
                {
                    return Err(io::Error::other(
                        "unknown quarantined bytes cannot be restored as a current generation",
                    ));
                }
                let parent = original_parent.ok_or(io::ErrorKind::NotFound)?;
                queue_directory.move_child_to(tombstone, &parent, name)?;
            }
            clear_intent(&queue_directory, OsStr::new(&intent), &plan)?;
            continue;
        }
        if let Some(original) = original {
            if tombstone.is_some() || record(&original)? != *owner {
                return Err(io::Error::other(
                    "generation replaced during deletion replay",
                ));
            }
            if !eligible(&original, owner, owners, age)? {
                continue;
            }
            let parent = original_parent.ok_or(io::ErrorKind::NotFound)?;
            tombstone = Some(parent.move_child_to(original, &queue_directory, name)?);
            checkpoint(root, "rename");
        }
        if let Some(tombstone) = tombstone {
            tombstone.verify_location()?;
            match record(&tombstone) {
                Ok(record) if record == *owner => {
                    if !eligible(&tombstone, owner, owners, age)? {
                        continue;
                    }
                }
                Ok(_) => return Err(io::Error::other("quarantined generation owner changed")),
                Err(_) => {
                    // Ownership metadata is removed last. A crash here may only
                    // leave one or both exact metadata files, never outputs.
                    for name in tombstone.entry_names()? {
                        match name.to_str() {
                            Some(RECORD) => {
                                let record: GenerationOwner =
                                    serde_json::from_slice(&read_entry(&tombstone, &name, 4096)?)
                                        .map_err(io::Error::other)?;
                                if record != *owner {
                                    return Err(io::Error::other(
                                        "partial generation owner changed",
                                    ));
                                }
                            }
                            Some(OWNER) if has_owner_pid(&tombstone, owner.pid)? => {}
                            _ => {
                                return Err(io::Error::other(
                                    "unknown partial generation quarantine",
                                ))
                            }
                        }
                    }
                }
            }
            for name in ["maven", "work", ".sonata-processes"] {
                if let Some(child) = tombstone.open_optional(Path::new(name))? {
                    tombstone.remove_child_tree(child)?;
                }
                checkpoint(root, "outputs");
            }
            for name in [RECORD, OWNER] {
                match tombstone.remove_captured_file(OsStr::new(name), |file| {
                    if name == OWNER {
                        if crate::utils::process::read_owner_from(file) != Some(owner.pid) {
                            return Err(io::Error::other("generation PID marker changed"));
                        }
                    } else {
                        let record: GenerationOwner = serde_json::from_slice(
                            &crate::utils::object_store::catalog::read_open_regular(file, 4096)?,
                        )?;
                        if record != *owner {
                            return Err(io::Error::other("generation owner record changed"));
                        }
                    }
                    Ok(())
                }) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                checkpoint(root, "metadata");
            }
            queue_directory.remove_empty_child(tombstone)?;
            removed += 1;
            checkpoint(root, "removed");
        }
        clear_intent(&queue_directory, OsStr::new(&intent), &plan)?;
        checkpoint(root, "cleaned");
    }
    Ok(removed)
}

fn clear_intent(queue: &Directory, name: &OsStr, expected: &Intent) -> io::Result<()> {
    queue.remove_captured_file(name, |file| {
        let intent: Intent =
            serde_json::from_slice(&read_open_regular(file, 4096)?).map_err(io::Error::other)?;
        if &intent != expected {
            return Err(io::Error::other("generation deletion intent changed"));
        }
        Ok(())
    })
}

fn checkpoint(_root: &Path, _phase: &'static str) {
    #[cfg(test)]
    async_std::task::block_on(tests::checkpoint(_root, _phase));
}

/// A complete blob snapshot cannot guess unmaterialized inputs of a surviving
/// preparation. Unknown legacy directories, generations and quarantine block
/// this collector rather than interpreting a partial filesystem scan as roots.
pub(super) fn blob_roots(
    root: &Arc<Directory>,
    owners: &HashSet<String>,
    hashes: &mut HashSet<String>,
) -> io::Result<()> {
    for name in root.entry_names()? {
        if crate::utils::download::sweep::completed_cleanup_scope(root, &name)? {
            continue;
        }
        if ![
            "blobs",
            "instances",
            ".sonata-runtime-gc",
            ".sonata-processes",
            ".sonata-roots.json",
            ".sonata-access.lock",
        ]
        .iter()
        .any(|known| name == *known)
        {
            return Err(io::Error::other(
                "unknown library ownership blocks runtime blob collection",
            ));
        }
    }
    if let Some(quarantine) = root.open_optional(Path::new(".sonata-runtime-gc"))? {
        for name in quarantine.entry_names()? {
            if name != "generations" {
                return Err(io::Error::other("unknown runtime quarantine"));
            }
        }
        if let Some(queue) = quarantine.open_optional(Path::new("generations"))? {
            if !queue.entry_names()?.is_empty() {
                return Err(io::Error::other(
                    "pending generation deletion keeps runtime blobs",
                ));
            }
        }
    }
    let Some(instances) = root.open_optional(Path::new("instances"))? else {
        return Ok(());
    };
    let cancel = crate::utils::cancellation::Cancellation::default();
    for name in instances.entry_names()? {
        let instance = instances.open_relative(Path::new(&name))?;
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("unknown library instance name"))?;
        if name
            .parse::<i64>()
            .map_or(true, |id| id.to_string() != name)
        {
            return Err(io::Error::other("noncanonical library instance ownership"));
        }
        for name in instance.entry_names()? {
            let directory = instance.open_relative(Path::new(&name))?;
            let owner = record(&directory)?;
            if directory.path() != root.path().join(owner.relative())
                || !eligible(&directory, &owner, owners, Duration::ZERO)?
            {
                return Err(io::Error::other(
                    "live or unknown generation preparation keeps runtime blobs",
                ));
            }
            let mut outputs = Vec::new();
            for name in ["maven", "work"] {
                if let Some(child) = directory.open_optional(Path::new(name))? {
                    outputs.push(child);
                }
            }
            walk_files(outputs, |file| {
                hashes.insert(files::sha1_open_file(file, &cancel)?);
                Ok(true)
            })?;
        }
    }
    root.verify_location()
}

#[cfg(test)]
use std::fs;

#[cfg(test)]
mod tests;
