use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::utils::{
    files::{
        self,
        directory::{Directory, EntryKind, FileObservation},
        identity::FileIdentity,
    },
    object_store::catalog::read_open_regular,
};

#[cfg(unix)]
mod capture;

const OWNER_EXTENSION: &str = "sonata-owner";

pub(super) struct OwnedEntry {
    directory: Arc<Directory>,
    name: OsString,
    witness: std::fs::File,
}

impl OwnedEntry {
    pub(super) fn new(directory: Arc<Directory>, name: OsString, witness: std::fs::File) -> Self {
        Self {
            directory,
            name,
            witness,
        }
    }

    pub(super) fn publish(&self, name: &OsStr) -> io::Result<()> {
        let identity = FileIdentity::from_handle(&self.witness)?;
        #[cfg(unix)]
        {
            capture::publish(&self.directory, &self.name, identity, name)
        }
        #[cfg(windows)]
        {
            self.directory
                .replace_owned_file(&self.name, name, identity)
        }
        #[cfg(not(any(unix, windows)))]
        {
            self.directory.verify_file(&self.name, identity)?;
            self.directory.require_regular_or_missing(name)?;
            self.directory.replace(&self.name, name)
        }
    }
}

impl Drop for OwnedEntry {
    fn drop(&mut self) {
        let result = FileIdentity::from_handle(&self.witness).and_then(|identity| {
            #[cfg(unix)]
            {
                capture::remove_owned(&self.directory, &self.name, identity)
            }
            #[cfg(windows)]
            {
                self.directory.remove_owned_file(&self.name, identity)
            }
            #[cfg(not(any(unix, windows)))]
            {
                self.directory.verify_file(&self.name, identity)?;
                self.directory.unlink(&self.name)
            }
        });
        if let Err(error) = result {
            if error.kind() != ErrorKind::NotFound {
                tracing::debug!(path = %self.directory.path().join(&self.name).display(), %error, "kept unconfirmed download staging entry");
            }
        }
    }
}

/// A durable marker binds the downloader and the new partial to its parent.
/// A process exit before publication leaves an unconfirmed partial.
pub(crate) struct PartialOwner {
    _marker: OwnedEntry,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PartialRecord {
    version: u32,
    pid: u32,
    parent_identity: String,
    partial_identity: String,
}

impl PartialRecord {
    fn new(parent: &Directory, identity: FileIdentity, pid: u32) -> io::Result<Self> {
        Ok(Self {
            version: 2,
            pid,
            parent_identity: parent.identity()?.storage_key(),
            partial_identity: identity.storage_key(),
        })
    }

    fn verify(&self, parent: &Directory) -> io::Result<bool> {
        let physical_identity =
            self.partial_identity
                .split_once(':')
                .is_some_and(|(device, file)| {
                    files::hash_valid(device, 16) && files::hash_valid(file, 32)
                });
        Ok(self.version == 2
            && self.pid != 0
            && physical_identity
            && parent.identity()?.storage_key() == self.parent_identity)
    }
}

impl PartialOwner {
    #[cfg(test)]
    pub(crate) fn create(partial: &Path) -> std::io::Result<Self> {
        let directory = Directory::open(partial.parent().ok_or(ErrorKind::InvalidInput)?)?;
        let name = partial.file_name().ok_or(ErrorKind::InvalidInput)?;
        let file = directory.open_file(name)?;
        Self::create_in(directory, name, &file)
    }

    pub(super) fn create_in(
        directory: Arc<Directory>,
        partial: &OsStr,
        file: &File,
    ) -> io::Result<Self> {
        let identity = FileIdentity::from_handle(file)?;
        directory.verify_file(partial, identity)?;
        let body = serde_json::to_vec(&PartialRecord::new(
            &directory,
            identity,
            std::process::id(),
        )?)?;
        let name = owner_path(Path::new(partial)).into_os_string();
        let file = directory.with_staged_file(
            |file| {
                file.write_all(&body)?;
                file.sync_all()?;
                file.try_clone()
            },
            |staged, file| {
                directory.verify_file(partial, identity)?;
                staged.publish(&directory, &name)?;
                directory.verify_file(&name, FileIdentity::from_handle(&file)?)?;
                Ok::<_, io::Error>(file)
            },
        )?;
        Ok(Self {
            _marker: OwnedEntry::new(directory, name, file),
        })
    }
}

#[cfg(test)]
pub(super) fn write_test_owner(path: &Path, pid: u32) {
    let directory = Directory::open(path.parent().unwrap()).unwrap();
    let identity = directory.entry_identity(path.file_name().unwrap()).unwrap();
    let record = PartialRecord::new(&directory, identity, pid).unwrap();
    std::fs::write(owner_path(path), serde_json::to_vec(&record).unwrap()).unwrap();
}

fn owner_path(partial: &Path) -> PathBuf {
    let mut path = partial.as_os_str().to_os_string();
    path.push(format!(".{OWNER_EXTENSION}"));
    path.into()
}

/// Collectors may skip the named private area only after every captured
/// entry has been restored or retired.
pub(crate) fn completed_cleanup_scope(parent: &Arc<Directory>, name: &OsStr) -> io::Result<bool> {
    #[cfg(unix)]
    return capture::completed(parent, name);
    #[cfg(not(unix))]
    {
        let _ = (parent, name);
        Ok(false)
    }
}

#[cfg(all(test, unix))]
pub(crate) fn create_test_cleanup_scope(parent: &Arc<Directory>) -> io::Result<Arc<Directory>> {
    capture::create_test_scope(parent)
}

/// Retains unowned/legacy partials and every file with a live or unknown owner.
/// Age is an additional retention threshold, never evidence of abandonment.
pub async fn sweep_partials(root: &Path, min_age: Duration) -> usize {
    sweep_partials_with(root, min_age, crate::utils::process::may_be_alive).await
}

pub(super) async fn sweep_partials_with(
    root: &Path,
    min_age: Duration,
    process_alive: impl Fn(u32) -> bool + Send + 'static,
) -> usize {
    let root = root.to_owned();
    async_std::task::spawn_blocking(move || {
        match root.canonicalize().and_then(|path| Directory::open(&path)) {
            Ok(directory) => sweep_in(directory, min_age, process_alive),
            Err(error) if error.kind() == ErrorKind::NotFound => 0,
            Err(error) => {
                tracing::warn!(path = %root.display(), %error, "sweep: cannot open root");
                0
            }
        }
    })
    .await
}

fn sweep_in(root: Arc<Directory>, min_age: Duration, process_alive: impl Fn(u32) -> bool) -> usize {
    let mut removed = 0usize;
    let mut queue = vec![PathBuf::new()];

    while let Some(relative) = queue.pop() {
        let opened = if relative.as_os_str().is_empty() {
            Ok(root.clone())
        } else {
            root.open_relative(&relative)
        };
        let result = opened.and_then(|directory| {
            directory.recover_cleanup()?;
            #[cfg(unix)]
            capture::restore(&directory)?;
            for name in directory.entry_names()? {
                #[cfg(unix)]
                if capture::is_scope(&name) {
                    continue;
                }
                let result = (|| -> io::Result<()> {
                    match directory.entry_kind(&name)? {
                        EntryKind::Directory => queue.push(relative.join(name)),
                        EntryKind::Regular => {
                            removed += usize::from(sweep_entry(&directory, &name, min_age, &process_alive)?);
                        }
                        EntryKind::Link => (),
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    if error.kind() != ErrorKind::NotFound {
                        tracing::debug!(path = %directory.path().display(), %error, "sweep: kept unverified partial");
                    }
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            if error.kind() != ErrorKind::NotFound {
                tracing::debug!(path = %root.path().join(&relative).display(), %error, "sweep: skipped unverified directory");
            }
        }
    }

    removed
}

fn sweep_entry(
    directory: &Arc<Directory>,
    name: &OsStr,
    min_age: Duration,
    process_alive: &impl Fn(u32) -> bool,
) -> io::Result<bool> {
    let path = Path::new(name);
    let partial_entry = is_partial(path);
    let (partial, marker_name) = if partial_entry {
        (name, owner_path(path).into_os_string())
    } else if path.extension() == Some(OsStr::new(OWNER_EXTENSION)) {
        let Some(partial) = path.file_stem().filter(|stem| is_partial(Path::new(stem))) else {
            return Ok(false);
        };
        if !missing_entry(directory, partial)? {
            return Ok(false);
        }
        (partial, name.to_owned())
    } else {
        return Ok(false);
    };
    let marker = directory.open_file(&marker_name)?;
    let marker_proof = FileObservation::read(&marker)?;
    let record: PartialRecord = serde_json::from_slice(&read_open_regular(&marker, 4096)?)?;
    if !record.verify(directory)? || process_alive(record.pid) {
        return Ok(false);
    }
    marker_proof.verify(directory, &marker_name, &marker)?;
    if !partial_entry {
        remove_marker(
            directory,
            &marker_name,
            &marker,
            &marker_proof,
            &record,
            |file| {
                if !missing_entry(directory, partial)? {
                    return Err(io::Error::other(
                        "download partial appeared during marker cleanup",
                    ));
                }
                if !old_enough(file, min_age)? {
                    return Err(io::Error::other("download owner marker is still fresh"));
                }
                Ok(())
            },
        )?;
        return Ok(false);
    }
    let entry = directory.open_file(name)?;
    #[cfg(not(unix))]
    let witness = FileObservation::read(&entry)?;
    let identity = FileIdentity::from_handle(&entry)?;
    if identity.storage_key() != record.partial_identity {
        return Err(io::Error::other("download partial identity changed"));
    }
    if !old_enough(&entry, min_age)? {
        return Ok(false);
    }
    #[cfg(unix)]
    capture::remove(directory, name, identity, |file| {
        if !old_enough(file, min_age)? {
            return Err(io::Error::other("download partial changed during cleanup"));
        }
        marker_proof.verify(directory, &marker_name, &marker)
    })?;
    #[cfg(not(unix))]
    directory.remove_verified_file(name, |file| {
        witness.verify(directory, name, file)?;
        marker_proof.verify(directory, &marker_name, &marker)
    })?;
    drop(entry);
    if let Err(error) = remove_marker(
        directory,
        &marker_name,
        &marker,
        &marker_proof,
        &record,
        |_| Ok(()),
    ) {
        tracing::debug!(path = %directory.path().join(&marker_name).display(), %error, "sweep: kept owner marker");
    }
    Ok(true)
}

fn remove_marker(
    directory: &Arc<Directory>,
    name: &OsStr,
    marker: &File,
    proof: &FileObservation,
    record: &PartialRecord,
    verify: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    proof.verify(directory, name, marker)?;
    let confirm = |file: &File| {
        let current: PartialRecord = serde_json::from_slice(&read_open_regular(file, 4096)?)?;
        if current != *record {
            return Err(io::Error::other(
                "download ownership marker changed during cleanup",
            ));
        }
        verify(file)
    };
    #[cfg(unix)]
    return capture::remove(directory, name, FileIdentity::from_handle(marker)?, confirm);
    #[cfg(not(unix))]
    directory.remove_verified_file(name, |file| {
        proof.verify(directory, name, file)?;
        confirm(file)
    })
}

fn missing_entry(directory: &Directory, name: &OsStr) -> io::Result<bool> {
    match directory.entry_identity(name) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn old_enough(file: &File, age: Duration) -> io::Result<bool> {
    Ok(file
        .metadata()?
        .modified()?
        .elapsed()
        .is_ok_and(|elapsed| elapsed >= age))
}

pub fn is_partial(path: &Path) -> bool {
    if path.extension() != Some(OsStr::new("part")) {
        return false;
    }

    let Some(name) = path.file_name() else {
        return false;
    };

    if !name.as_encoded_bytes().starts_with(b".") {
        return false;
    }

    let Some(stem) = path.file_stem() else {
        return false;
    };

    Path::new(stem)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
pub(super) fn test_entries(path: &Path) -> Vec<OsString> {
    let directory = Directory::open(path).unwrap();
    directory
        .entry_names()
        .unwrap()
        .into_iter()
        .filter(|name| !completed_cleanup_scope(&directory, name).unwrap())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn partial(root: &Path, name: &str) -> PathBuf {
        root.join(format!(".{name}.0123456789abcdef0123456789abcdef.part"))
    }

    #[test]
    fn partial_crash_writer() {
        let Some(root) = std::env::var_os("SONATA_TEST_PARTIAL_CRASH_ROOT") else {
            return;
        };
        let path = partial(Path::new(&root), "crashed.jar");
        std::fs::write(&path, b"interrupted download").unwrap();
        let _owner = PartialOwner::create(&path).unwrap();
        std::process::exit(73);
    }

    #[cfg(unix)]
    pub(super) fn capture_checkpoint(parent: &Path, name: &OsStr) {
        let phase = if is_partial(Path::new(name)) {
            "partial"
        } else {
            "marker"
        };
        if std::env::var_os("SONATA_TEST_PARTIAL_SWEEP_ROOT").as_deref() == Some(parent.as_os_str())
            && std::env::var("SONATA_TEST_PARTIAL_SWEEP_PHASE")
                .ok()
                .as_deref()
                == Some(phase)
        {
            std::process::exit(74);
        }
    }

    #[cfg(unix)]
    #[test]
    fn partial_sweep_crash_child() {
        let Some(root) = std::env::var_os("SONATA_TEST_PARTIAL_SWEEP_ROOT") else {
            return;
        };
        async_std::task::block_on(sweep_partials_with(
            Path::new(&root),
            Duration::ZERO,
            |_| false,
        ));
        panic!("missed partial cleanup capture checkpoint");
    }

    #[cfg(unix)]
    #[test]
    fn partial_drop_crash_child() {
        let Some(root) = std::env::var_os("SONATA_TEST_PARTIAL_SWEEP_ROOT") else {
            return;
        };
        let root = Path::new(&root);
        let path = partial(root, "drop-replay");
        let directory = Directory::open(root).unwrap();
        let name = path.file_name().unwrap();
        let mut file = directory.create_private_file(name).unwrap();
        file.write_all(b"interrupted drop").unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        write_test_owner(&path, std::process::id());
        drop(OwnedEntry::new(directory, name.into(), file));
        panic!("missed partial drop capture checkpoint");
    }

    #[cfg(unix)]
    #[test]
    fn partial_drop_capture_survives_process_exit() {
        let temp = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "utils::download::sweep::tests::partial_drop_crash_child",
            ])
            .env("SONATA_TEST_PARTIAL_SWEEP_ROOT", temp.path())
            .env("SONATA_TEST_PARTIAL_SWEEP_PHASE", "partial")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(74),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let path = partial(temp.path(), "drop-replay");
        assert!(!path.exists());
        assert!(owner_path(&path).exists());
        assert_eq!(
            async_std::task::block_on(sweep_partials_with(temp.path(), Duration::ZERO, |_| false)),
            1
        );
        assert!(!path.exists());
        assert!(!owner_path(&path).exists());
    }

    #[cfg(unix)]
    #[async_std::test]
    async fn partial_sweep_replays_data_and_marker_captures_after_process_exit() {
        for phase in ["partial", "marker"] {
            let temp = tempfile::tempdir().unwrap();
            let path = partial(temp.path(), "cleanup-replay");
            std::fs::write(&path, b"abandoned download").unwrap();
            write_test_owner(&path, 1);
            let root = temp.path().to_owned();
            let output = async_std::task::spawn_blocking(move || {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "utils::download::sweep::tests::partial_sweep_crash_child",
                    ])
                    .env("SONATA_TEST_PARTIAL_SWEEP_ROOT", root)
                    .env("SONATA_TEST_PARTIAL_SWEEP_PHASE", phase)
                    .output()
                    .unwrap()
            })
            .await;
            assert_eq!(
                output.status.code(),
                Some(74),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(!path.exists());
            assert_eq!(owner_path(&path).exists(), phase == "partial");

            assert_eq!(
                sweep_partials_with(temp.path(), Duration::ZERO, |_| false).await,
                usize::from(phase == "partial")
            );
            assert!(!path.exists());
            assert!(!owner_path(&path).exists());
            assert_eq!(
                sweep_partials_with(temp.path(), Duration::ZERO, |_| false).await,
                0
            );
        }
    }

    #[async_std::test]
    async fn partial_owner_survives_process_exit_and_allows_startup_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        let output = async_std::task::spawn_blocking(move || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "utils::download::sweep::tests::partial_crash_writer",
                    "--nocapture",
                ])
                .env("SONATA_TEST_PARTIAL_CRASH_ROOT", root)
                .output()
                .unwrap()
        })
        .await;
        assert_eq!(
            output.status.code(),
            Some(73),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = partial(temp.path(), "crashed.jar");
        assert!(path.exists());
        assert!(owner_path(&path).exists());
        assert_eq!(sweep_partials(temp.path(), Duration::ZERO).await, 1);
        assert!(test_entries(temp.path()).is_empty());
    }

    #[async_std::test]
    async fn live_downloader_ownership_survives_a_zero_age_sweep() {
        let temp = tempfile::tempdir().unwrap();
        let path = partial(temp.path(), "active.jar");
        std::fs::write(&path, b"still downloading").unwrap();
        let owner = PartialOwner::create(&path).unwrap();
        assert_eq!(sweep_partials(temp.path(), Duration::ZERO).await, 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"still downloading");
        assert!(owner_path(&path).exists());
        drop(owner);
        assert!(!owner_path(&path).exists());
        // Absence of evidence is not evidence of a dead downloader.
        assert_eq!(sweep_partials(temp.path(), Duration::ZERO).await, 0);
        assert!(path.exists());
    }

    #[async_std::test]
    async fn retention_requires_a_confirmed_dead_owner_not_just_age_or_name() {
        let temp = tempfile::tempdir().unwrap();
        for (name, owner) in [
            ("dead", Some("41")),
            ("live", Some("42")),
            ("invalid", Some("bad")),
            ("zero", Some("0")),
            ("legacy", Some("43")),
            ("unowned", None),
        ] {
            let path = partial(temp.path(), name);
            std::fs::write(&path, name).unwrap();
            match name {
                "dead" => write_test_owner(&path, 41),
                "live" => write_test_owner(&path, 42),
                _ => {
                    if let Some(owner) = owner {
                        std::fs::write(owner_path(&path), owner).unwrap();
                    }
                }
            }
        }
        assert_eq!(
            sweep_partials_with(temp.path(), Duration::ZERO, |pid| pid == 42).await,
            1
        );
        assert!(!partial(temp.path(), "dead").exists());
        assert!(!owner_path(&partial(temp.path(), "dead")).exists());
        for name in ["live", "invalid", "zero", "legacy", "unowned"] {
            assert!(partial(temp.path(), name).exists());
        }
        let fresh = partial(temp.path(), "fresh");
        std::fs::write(&fresh, b"bytes").unwrap();
        write_test_owner(&fresh, 41);
        assert_eq!(
            sweep_partials_with(temp.path(), Duration::from_secs(3600), |_| false).await,
            0
        );
        assert!(fresh.exists());
    }

    #[async_std::test]
    async fn orphan_markers_are_removed_only_after_their_owner_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let dead = partial(temp.path(), "dead");
        let live = partial(temp.path(), "live");
        for (path, pid) in [(&dead, 41), (&live, 42)] {
            std::fs::write(path, b"old partial").unwrap();
            write_test_owner(path, pid);
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(
            sweep_partials_with(temp.path(), Duration::ZERO, |pid| pid == 42).await,
            0
        );
        assert!(!owner_path(&dead).exists());
        assert!(owner_path(&live).exists());
    }

    #[async_std::test]
    async fn retention_preserves_a_replaced_partial_even_with_a_dead_owner() {
        let root = tempfile::tempdir().unwrap();
        let path = partial(root.path(), "old.jar");
        let previous = root.path().join("previous");
        std::fs::write(&path, b"old download").unwrap();
        write_test_owner(&path, 41);
        let selected = path.clone();
        let moved = previous.clone();

        let removed = sweep_partials_with(root.path(), Duration::ZERO, move |pid| {
            assert_eq!(pid, 41);
            std::fs::rename(&selected, &moved).unwrap();
            std::fs::write(&selected, b"preserve these bytes").unwrap();
            false
        })
        .await;

        assert_eq!(removed, 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"preserve these bytes");
        assert_eq!(std::fs::read(previous).unwrap(), b"old download");
        assert!(owner_path(&path).exists());
    }

    #[async_std::test]
    async fn partial_replay_preserves_a_different_file_with_the_original_marker() {
        let root = tempfile::tempdir().unwrap();
        let path = partial(root.path(), "owned");
        let backup = root.path().join("saved-partial");
        std::fs::write(&path, b"downloaded prefix").unwrap();
        let _owner = PartialOwner::create(&path).unwrap();
        std::fs::rename(&path, &backup).unwrap();
        std::fs::write(&path, b"unconfirmed partial").unwrap();

        assert_eq!(
            sweep_partials_with(root.path(), Duration::ZERO, |_| false).await,
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"unconfirmed partial");
        assert_eq!(std::fs::read(&backup).unwrap(), b"downloaded prefix");
        assert!(owner_path(&path).exists());

        std::fs::rename(&path, root.path().join("saved-independent")).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(
            sweep_partials_with(root.path(), Duration::ZERO, |_| false).await,
            1
        );
        assert!(!path.exists());
        assert!(!owner_path(&path).exists());
    }

    #[test]
    fn ownership_collision_preserves_an_existing_marker() {
        let temp = tempfile::tempdir().unwrap();
        let path = partial(temp.path(), "collision");
        std::fs::write(&path, b"partial").unwrap();
        let owner = PartialOwner::create(&path).unwrap();
        assert!(PartialOwner::create(&path).is_err());
        assert!(owner_path(&path).exists());
        drop(owner);
    }

    #[cfg(unix)]
    #[async_std::test]
    async fn retention_never_follows_partial_owner_or_directory_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = partial(temp.path(), "linked-owner");
        std::fs::write(&path, b"keep").unwrap();
        let marker = outside.path().join("marker");
        std::fs::write(&marker, b"41").unwrap();
        std::os::unix::fs::symlink(&marker, owner_path(&path)).unwrap();
        let outside_partial = partial(outside.path(), "outside");
        std::fs::write(&outside_partial, b"keep outside").unwrap();
        write_test_owner(&outside_partial, 41);
        std::os::unix::fs::symlink(outside.path(), temp.path().join("external-directory")).unwrap();
        std::os::unix::fs::symlink(&outside_partial, partial(temp.path(), "linked-partial"))
            .unwrap();
        assert_eq!(
            sweep_partials_with(temp.path(), Duration::ZERO, |_| false).await,
            0
        );
        assert!(path.exists());
        assert!(outside_partial.exists());
    }
}
