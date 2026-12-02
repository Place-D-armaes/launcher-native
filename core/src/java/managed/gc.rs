//! Managed published-home quarantine and immutable archive collection. Every
//! replay reacquires complete SQL roots and managed/archive maintenance; neither
//! package hints nor a missing operation/registration proves absent ownership.
use super::{
    ownership::{HomeOwner, HOME_MARKER},
    retention, storage, Result,
};
use crate::utils::{
    files::{
        self,
        directory::{Directory, EntryKind, FileObservation},
        identity::FileIdentity,
    },
    object_store::{
        catalog::{read_open_regular, RootCatalog},
        collection::{Collection, DeleteIntent, Roots, CAPTURE},
    },
    process, process_pin,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

const QUEUE: &str = ".managed/.sonata-java-gc/homes";

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    version: u32,
    owner: HomeOwner,
    #[serde(default)]
    generation_identity: String,
}

impl Intent {
    fn verify(&self, directory: &Directory) -> Result<()> {
        if directory.identity().map_err(storage)?.storage_key() != self.generation_identity {
            return Err(storage("Java deletion intent generation identity changed"));
        }
        Ok(())
    }
}

pub(crate) async fn collect(root: PathBuf, age: Duration) -> Result<(usize, usize)> {
    async_std::task::spawn(async move {
        let homes = collect_homes(&root, age).await?;
        let archives = collect_archives(&root, age).await?;
        #[cfg(test)]
        tests::checkpoint(&root, "collected").await;
        Ok((homes, archives))
    })
    .await
}

async fn collect_homes(root: &Path, age: Duration) -> Result<usize> {
    let snapshot = retention::snapshot(root).await?;
    #[cfg(test)]
    tests::checkpoint(snapshot.maintenance.root().parent().unwrap(), "snapshot").await;
    let base = snapshot.root.clone();
    let managed = snapshot.maintenance.clone();
    let archives = snapshot.archive_maintenance.clone();
    let rooted = snapshot.homes.clone();
    let owners: HashSet<_> = RootCatalog::owners(&managed)
        .map_err(storage)?
        .into_iter()
        .map(|owner| owner.identity)
        .collect();
    let result = async_std::task::spawn_blocking(move || {
        let _archives = archives;
        layout(&base)?;
        collect_home_files(&base, managed.directory(), &rooted, &owners, age)
    })
    .await;
    snapshot.close().await;
    result
}

async fn collect_archives(root: &Path, age: Duration) -> Result<usize> {
    let snapshot = retention::snapshot(root).await?;
    let base = snapshot.root.clone();
    let managed = snapshot.maintenance.clone();
    let collection = Collection::new(snapshot.archive_maintenance.clone()).map_err(storage)?;
    #[cfg(test)]
    let collection = collection.with_test_hook(tests::archive_checkpoint);
    let roots = Roots {
        sha256: snapshot.archives.clone(),
        ..Roots::default()
    };
    let result = async_std::task::spawn_blocking(move || {
        layout(&base)?;
        let queue_relative = Path::new(QUEUE).strip_prefix(".managed").map_err(storage)?;
        if let Some(queue) = managed
            .directory()
            .open_optional(queue_relative)
            .map_err(storage)?
        {
            if !queue.entry_names().map_err(storage)?.is_empty() {
                return Err(storage("pending Java home quarantine retains archives"));
            }
        }
        let plan = collection.plan(&roots, age).map_err(storage)?;
        let mut removed = 0;
        for intent in &plan {
            removed += usize::from(collection.unlink(intent).map_err(storage)?);
        }
        collection.clear_finished_intents(&plan).map_err(storage)?;
        checkpoint(base.path(), "archive-cleaned");
        Ok(removed)
    })
    .await;
    snapshot.close().await;
    result
}

fn link_stays_within(base: &Path, target: &Path) -> bool {
    if target.as_os_str().is_empty() || target.is_absolute() {
        return false;
    }
    let mut resolved = base.to_owned();
    for component in target.components() {
        match component {
            std::path::Component::Normal(name) => resolved.push(name),
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                if !resolved.pop() {
                    return false;
                }
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return false,
        }
    }
    true
}

/// Reject escaping links/special files/future times throughout the scope before writing
/// any deletion intent. A newer regular output merely defers its generation.
fn old_tree(root: &Arc<Directory>, age: Duration) -> Result<bool> {
    root.recover_cleanup().map_err(storage)?;
    let mut todo = vec![(
        root.entry_names().map_err(storage)?.into_iter(),
        root.clone(),
        PathBuf::new(),
    )];
    let mut old = true;
    let mut inspected = 0;
    while let Some((entries, directory, relative)) = todo.last_mut() {
        let Some(name) = entries.next() else {
            todo.pop();
            continue;
        };
        inspected += 1;
        if inspected > 1_000_000 {
            return Err(storage("Java tree scan exceeds bound"));
        }
        match directory.entry_kind(&name).map_err(storage)? {
            EntryKind::Directory => {
                let child = directory.open_relative(Path::new(&name)).map_err(storage)?;
                child.recover_cleanup().map_err(storage)?;
                let child_relative = relative.join(&name);
                let child_entries = child.entry_names().map_err(storage)?.into_iter();
                todo.push((child_entries, child, child_relative));
            }
            EntryKind::Regular => {
                let file = directory.open_file(&name).map_err(storage)?;
                let observation = FileObservation::read(&file).map_err(storage)?;
                old &= file
                    .metadata()
                    .map_err(storage)?
                    .modified()
                    .map_err(storage)?
                    .elapsed()
                    .map_err(storage)?
                    >= age;
                observation
                    .verify(directory, &name, &file)
                    .map_err(storage)?;
            }
            EntryKind::Link => {
                let (target, identity) = directory.read_link(&name).map_err(storage)?;
                if !link_stays_within(relative, &target) {
                    return Err(storage("managed Java symlink escapes generation"));
                }
                let metadata =
                    fs::symlink_metadata(directory.path().join(&name)).map_err(storage)?;
                if !metadata.file_type().is_symlink() {
                    return Err(storage("managed Java symlink changed during scan"));
                }
                old &= metadata
                    .modified()
                    .map_err(storage)?
                    .elapsed()
                    .map_err(storage)?
                    >= age;
                directory.verify_file(&name, identity).map_err(storage)?;
            }
        }
    }
    Ok(old)
}

fn read_owner(directory: &Directory) -> Result<Option<(HomeOwner, fs::File, FileObservation)>> {
    let name = OsStr::new(HOME_MARKER);
    let marker = match directory.open_file(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage(error)),
    };
    let observed = FileObservation::read(&marker).map_err(storage)?;
    let owner: HomeOwner =
        serde_json::from_slice(&read_open_regular(&marker, 4096).map_err(storage)?)
            .map_err(storage)?;
    owner.validate()?;
    observed.verify(directory, name, &marker).map_err(storage)?;
    Ok(Some((owner, marker, observed)))
}

fn require_owner(directory: &Directory, expected: &HomeOwner) -> Result<()> {
    if read_owner(directory)?.is_none_or(|(owner, _, _)| owner != *expected) {
        return Err(storage("Java generation ownership changed"));
    }
    Ok(())
}

fn eligible(
    generation: &Arc<Directory>,
    owner: &HomeOwner,
    owners: &HashSet<String>,
    age: Duration,
) -> Result<bool> {
    owner.validate()?;
    Ok(owner
        .database
        .as_ref()
        .is_some_and(|identity| owners.contains(identity))
        && !process::may_be_alive(owner.pid)
        && UNIX_EPOCH
            .checked_add(Duration::from_secs(owner.created))
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|elapsed| elapsed >= age)
        && process_pin::allows_cleanup_in(generation).map_err(storage)?
        && old_tree(generation, age)?)
}

fn pending(queue: &Arc<Directory>, owners: &HashSet<String>) -> Result<HashMap<Uuid, Intent>> {
    let mut pending = HashMap::new();
    let names = queue.entry_names().map_err(storage)?;
    for name in &names {
        let name = name
            .to_str()
            .ok_or_else(|| storage("non-Unicode Java quarantine name"))?;
        if !name.ends_with(".json") {
            continue;
        }
        let file = queue.open_file(OsStr::new(name)).map_err(storage)?;
        let observed = FileObservation::read(&file).map_err(storage)?;
        let intent: Intent =
            serde_json::from_slice(&read_open_regular(&file, 4096).map_err(storage)?)
                .map_err(storage)?;
        observed
            .verify(queue, OsStr::new(name), &file)
            .map_err(storage)?;
        intent.owner.validate()?;
        let identity = intent
            .generation_identity
            .split_once(':')
            .is_some_and(|(volume, file)| {
                files::hash_valid(volume, 16) && files::hash_valid(file, 32)
            });
        if intent.version != 2
            || !identity
            || name != format!("{}.json", intent.owner.operation)
            || !intent
                .owner
                .database
                .as_ref()
                .is_some_and(|identity| owners.contains(identity))
        {
            return Err(storage(
                "Java home deletion intent lacks confirmed ownership or generation identity",
            ));
        }
        pending.insert(intent.owner.operation, intent);
    }
    for name in names {
        let name = name
            .to_str()
            .ok_or_else(|| storage("non-Unicode Java quarantine name"))?;
        if name.ends_with(".json") {
            continue;
        }
        let id = Uuid::parse_str(name).map_err(storage)?;
        let intent = pending
            .get(&id)
            .filter(|_| id.to_string() == name)
            .ok_or_else(|| storage("unowned Java home quarantine"))?;
        let directory = queue.open_relative(Path::new(name)).map_err(storage)?;
        intent.verify(&directory)?;
        match read_owner(&directory)? {
            Some((actual, _, _)) if actual == intent.owner => {
                old_tree(&directory, Duration::ZERO)?;
            }
            None if directory.entry_names().map_err(storage)?.is_empty() => (),
            _ => return Err(storage("Java quarantine owner changed")),
        }
    }
    Ok(pending)
}

fn collect_home_files(
    base: &Arc<Directory>,
    control: &Arc<Directory>,
    rooted: &HashSet<PathBuf>,
    owners: &HashSet<String>,
    age: Duration,
) -> Result<usize> {
    let root = base.path();
    base.verify_location().map_err(storage)?;
    control.verify_location().map_err(storage)?;
    let queue_relative = Path::new(QUEUE).strip_prefix(".managed").map_err(storage)?;
    let mut queue_directory = control.open_optional(queue_relative).map_err(storage)?;
    let mut pending = match &queue_directory {
        Some(directory) => {
            directory.recover_cleanup().map_err(storage)?;
            pending(directory, owners)?
        }
        None => HashMap::new(),
    };
    if let Some(managed) = base.open_optional(Path::new("managed")).map_err(storage)? {
        for package_name in managed.entry_names().map_err(storage)? {
            let package = managed
                .open_relative(Path::new(&package_name))
                .map_err(storage)?;
            package.recover_cleanup().map_err(storage)?;
            for name in package.entry_names().map_err(storage)? {
                let generation = package.open_relative(Path::new(&name)).map_err(storage)?;
                let (owner, marker, observed) = read_owner(&generation)?
                    .ok_or_else(|| storage("missing Java generation owner"))?;
                if base.path().join(owner.generation()) != generation.path() {
                    return Err(storage("unexpected Java generation path"));
                }
                if let Some(previous) = pending.get(&owner.operation) {
                    if previous.owner != owner {
                        return Err(storage("Java home replaced during deletion"));
                    }
                    previous.verify(&generation)?;
                    continue;
                }
                if rooted.contains(&owner.generation())
                    || !eligible(&generation, &owner, owners, age)?
                {
                    continue;
                }
                if queue_directory.is_none() {
                    queue_directory =
                        Some(control.create_relative(queue_relative).map_err(storage)?);
                }
                let queue = queue_directory
                    .as_ref()
                    .ok_or_else(|| storage("missing Java quarantine"))?;
                let intent = Intent {
                    version: 2,
                    generation_identity: generation.identity().map_err(storage)?.storage_key(),
                    owner,
                };
                let name = format!("{}.json", intent.owner.operation);
                let body = serde_json::to_vec(&intent).map_err(storage)?;
                observed
                    .verify(&generation, OsStr::new(HOME_MARKER), &marker)
                    .map_err(storage)?;
                queue
                    .with_staged_file(
                        |file| {
                            use std::io::Write;
                            file.write_all(&body)?;
                            file.sync_all()
                        },
                        |staged, ()| staged.publish(queue, OsStr::new(&name)),
                    )
                    .map_err(storage)?;
                checkpoint(root, "home-intent");
                pending.insert(intent.owner.operation, intent);
            }
        }
    }
    let mut removed = 0;
    let Some(queue) = queue_directory else {
        return Ok(0);
    };
    for record in pending.into_values() {
        let owner = &record.owner;
        let relative = owner.generation();
        let relative_parent = relative
            .parent()
            .ok_or_else(|| storage("missing Java generation parent"))?;
        let generation = owner.operation.to_string();
        let name = OsStr::new(&generation);
        let original_parent = base.open_optional(relative_parent).map_err(storage)?;
        let original = match &original_parent {
            Some(parent) => parent.open_optional(Path::new(name)).map_err(storage)?,
            None => None,
        };
        let mut quarantine = queue.open_optional(Path::new(name)).map_err(storage)?;
        if let Some(quarantine) = &quarantine {
            quarantine.recover_cleanup().map_err(storage)?;
        }
        let intent = format!("{}.json", owner.operation);
        for directory in original.iter().chain(quarantine.iter()) {
            record.verify(directory)?;
        }
        if rooted.contains(&owner.generation()) {
            if let Some(quarantine) = quarantine {
                if original.is_some() {
                    return Err(storage("rooted Java home conflicts with quarantine"));
                }
                require_owner(&quarantine, owner)?;
                old_tree(&quarantine, Duration::ZERO)?;
                let parent = match original_parent {
                    Some(parent) => parent,
                    None => base.create_relative(relative_parent).map_err(storage)?,
                };
                queue
                    .move_child_to(quarantine, &parent, name)
                    .map_err(storage)?;
            }
            clear_intent(&queue, OsStr::new(&intent), &record)?;
            continue;
        }
        if let Some(original) = original {
            if quarantine.is_some() {
                return Err(storage("Java home identity changed before quarantine"));
            }
            require_owner(&original, owner)?;
            if !eligible(&original, owner, owners, age)? {
                continue;
            }
            let parent =
                original_parent.ok_or_else(|| storage("missing Java generation parent"))?;
            quarantine = Some(
                parent
                    .move_child_to(original, &queue, name)
                    .map_err(storage)?,
            );
            checkpoint(root, "home-rename");
        }
        if let Some(quarantine) = quarantine {
            record.verify(&quarantine)?;
            if let Some((actual, marker, observed)) = read_owner(&quarantine)? {
                if actual != *owner {
                    return Err(storage("quarantined Java home identity changed"));
                }
                if !eligible(&quarantine, owner, owners, age)? {
                    continue;
                }
                let marker_name = OsStr::new(HOME_MARKER);
                for name in quarantine.entry_names().map_err(storage)? {
                    if name == marker_name {
                        continue;
                    }
                    observed
                        .verify(&quarantine, marker_name, &marker)
                        .map_err(storage)?;
                    match quarantine.entry_kind(&name).map_err(storage)? {
                        EntryKind::Directory => {
                            let child = quarantine
                                .open_relative(Path::new(&name))
                                .map_err(storage)?;
                            quarantine.remove_child_tree(child).map_err(storage)?;
                        }
                        EntryKind::Regular => quarantine
                            .remove_captured_file(&name, |_| Ok(()))
                            .map_err(storage)?,
                        EntryKind::Link => {
                            let (target, identity) =
                                quarantine.read_link(&name).map_err(storage)?;
                            if !link_stays_within(Path::new(""), &target) {
                                return Err(storage("managed Java symlink escapes quarantine"));
                            }
                            quarantine.verify_file(&name, identity).map_err(storage)?;
                            quarantine.unlink(&name).map_err(storage)?;
                        }
                    }
                }
                checkpoint(root, "home-outputs");
                observed
                    .verify(&quarantine, marker_name, &marker)
                    .map_err(storage)?;
                let identity = FileIdentity::from_handle(&marker).map_err(storage)?;
                quarantine
                    .remove_captured_file(marker_name, |file| {
                        let current: HomeOwner =
                            serde_json::from_slice(&read_open_regular(file, 4096)?)?;
                        if FileIdentity::from_handle(file)? != identity || current != *owner {
                            return Err(io::Error::other(
                                "Java home marker changed before cleanup",
                            ));
                        }
                        Ok(())
                    })
                    .map_err(storage)?;
                drop(marker);
                checkpoint(root, "home-metadata");
            } else {
                if !quarantine.entry_names().map_err(storage)?.is_empty() {
                    return Err(storage("unowned partial Java quarantine"));
                }
                if !eligible(&quarantine, owner, owners, age)? {
                    continue;
                }
            }
            queue.remove_empty_child(quarantine).map_err(storage)?;
            removed += 1;
            checkpoint(root, "home-removed");
        }
        clear_intent(&queue, OsStr::new(&intent), &record)?;
        checkpoint(root, "home-cleaned");
    }
    Ok(removed)
}

fn clear_intent(queue: &Directory, name: &OsStr, expected: &Intent) -> Result<()> {
    queue
        .remove_captured_file(name, |file| {
            let intent: Intent = serde_json::from_slice(&read_open_regular(file, 4096)?)
                .map_err(io::Error::other)?;
            if &intent != expected {
                return Err(io::Error::other("Java home deletion intent changed"));
            }
            Ok(())
        })
        .map_err(storage)
}

/// Domain-wide layout preflight; immutable objects are still freshly verified
/// by Collection, and aliases remain hints rather than roots.
fn layout(base: &Arc<Directory>) -> Result<()> {
    entries(base, &["managed", ".managed"], &[])?;
    let Some(scope) = base.open_optional(Path::new(".managed")).map_err(storage)? else {
        return Ok(());
    };
    entries(
        &scope,
        &[
            "operations",
            "staging",
            "bytes",
            ".sonata-processes",
            ".sonata-java-gc",
        ],
        &[".sonata-access.lock", ".sonata-roots.json"],
    )?;
    if let Some(queue) = scope
        .open_optional(Path::new(".sonata-java-gc"))
        .map_err(storage)?
    {
        entries(&queue, &["homes"], &[])?;
    }
    if let Some(locks) = scope
        .open_optional(Path::new("operations/.locks"))
        .map_err(storage)?
    {
        for name in locks.entry_names().map_err(storage)? {
            let name = name
                .to_str()
                .ok_or_else(|| storage("non-Unicode Java operation lock"))?;
            if Uuid::parse_str(name).map_or(true, |id| id.to_string() != name) {
                return Err(storage("unknown Java operation lock scope"));
            }
            let lock = locks.open_relative(Path::new(name)).map_err(storage)?;
            entries(&lock, &[], &[".sonata-access.lock"])?;
        }
    }
    if let Some(managed) = base.open_optional(Path::new("managed")).map_err(storage)? {
        for name in managed.entry_names().map_err(storage)? {
            let package = managed.open_relative(Path::new(&name)).map_err(storage)?;
            for name in package.entry_names().map_err(storage)? {
                let generation = package.open_relative(Path::new(&name)).map_err(storage)?;
                old_tree(&generation, Duration::ZERO)?;
            }
        }
    }
    let Some(bytes) = scope.open_optional(Path::new("bytes")).map_err(storage)? else {
        return Ok(());
    };
    entries(
        &bytes,
        &["objects", "aliases", "staging", ".sonata-gc"],
        &[".sonata-access.lock", ".sonata-store.lock"],
    )?;
    for (parent, child) in [("objects", "sha256"), ("aliases", "sha1")] {
        if let Some(directory) = bytes.open_optional(Path::new(parent)).map_err(storage)? {
            entries(&directory, &[child], &[])?;
        }
    }
    if let Some(intents) = bytes
        .open_optional(Path::new(".sonata-gc"))
        .map_err(storage)?
    {
        intents.recover_cleanup().map_err(storage)?;
        for name in intents.entry_names().map_err(storage)? {
            if name == CAPTURE {
                intents.open_relative(Path::new(&name)).map_err(storage)?;
                continue;
            }
            let (file, observation) = open_observed(&intents, &name)?;
            let intent: DeleteIntent =
                serde_json::from_slice(&read_open_regular(&file, 4096).map_err(storage)?)
                    .map_err(storage)?;
            intent.validate().map_err(storage)?;
            if name != format!("{}.json", intent.sha256).as_str() {
                return Err(storage("unknown Java archive deletion intent"));
            }
            observation
                .verify(&intents, &name, &file)
                .map_err(storage)?;
        }
    }
    if let Some(objects) = bytes
        .open_optional(Path::new("objects/sha256"))
        .map_err(storage)?
    {
        for name in objects.entry_names().map_err(storage)? {
            let prefix = name
                .to_str()
                .ok_or_else(|| storage("non-Unicode Java archive shard"))?;
            if !hash(prefix, 2) {
                return Err(storage("unknown Java archive shard"));
            }
            let shard = objects.open_relative(Path::new(&name)).map_err(storage)?;
            for name in shard.entry_names().map_err(storage)? {
                let digest = name
                    .to_str()
                    .ok_or_else(|| storage("non-Unicode Java archive object"))?;
                if !hash(digest, 64) || !digest.starts_with(prefix) {
                    return Err(storage("unknown Java archive object"));
                }
                let (file, observation) = open_observed(&shard, &name)?;
                file.metadata()
                    .map_err(storage)?
                    .modified()
                    .map_err(storage)?
                    .elapsed()
                    .map_err(storage)?;
                observation.verify(&shard, &name, &file).map_err(storage)?;
            }
        }
    }
    if let Some(aliases) = bytes
        .open_optional(Path::new("aliases/sha1"))
        .map_err(storage)?
    {
        aliases.recover_cleanup().map_err(storage)?;
        for entry in aliases.entry_names().map_err(storage)? {
            let name = entry
                .to_str()
                .ok_or_else(|| storage("non-Unicode Java archive alias"))?;
            let (file, observation) = open_observed(&aliases, &entry)?;
            let body = read_open_regular(&file, 64).map_err(storage)?;
            if !hash(name, 40) || !std::str::from_utf8(&body).is_ok_and(|body| hash(body, 64)) {
                return Err(storage("unknown Java archive alias"));
            }
            observation
                .verify(&aliases, &entry, &file)
                .map_err(storage)?;
        }
    }
    Ok(())
}

fn open_observed(directory: &Directory, name: &OsStr) -> Result<(fs::File, FileObservation)> {
    let file = directory.open_file(name).map_err(storage)?;
    let observation = FileObservation::read(&file).map_err(storage)?;
    Ok((file, observation))
}

fn hash(value: &str, length: usize) -> bool {
    files::hash_valid(value, length) && value == value.to_ascii_lowercase()
}

fn entries(directory: &Directory, directories: &[&str], regular: &[&str]) -> Result<()> {
    for name in directory.entry_names().map_err(storage)? {
        let allowed = match directory.entry_kind(&name).map_err(storage)? {
            EntryKind::Directory => directories.iter().any(|known| name == *known),
            EntryKind::Regular => regular.iter().any(|known| name == *known),
            EntryKind::Link => false,
        };
        if !allowed {
            return Err(storage("unknown Java collection layout"));
        }
    }
    Ok(())
}

fn checkpoint(_root: &Path, _phase: &'static str) {
    #[cfg(test)]
    async_std::task::block_on(tests::checkpoint(_root, _phase));
}

#[cfg(test)]
mod tests;
