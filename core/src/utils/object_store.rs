//! Neutral immutable byte store. Roles, placements and provider provenance live
//! in domain repositories. Digest aliases are lookup hints, not semantic IDs.
use std::{
    ffi::OsStr,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::utils::{
    cancellation::Cancellation,
    files::{
        digest::{digest_open_file, FileDigests},
        directory::Directory,
        identity::FileIdentity,
        owned_directory::{self, OwnedDirectory},
    },
};

const IMPORT_PREFIX: &str = "import-";

mod access;
pub(crate) mod catalog;
pub(crate) mod collection;
pub(crate) use access::{StoreAccess, StoreLock, StoreMaintenance};

pub(crate) struct ObjectStore {
    root: PathBuf,
    /// Configured location; an alias here is followed once when opening.
    anchor: PathBuf,
    /// Launcher-owned subpath below the anchor, opened without following links.
    beneath: PathBuf,
    directory: Option<Arc<Directory>>,
}

impl ObjectStore {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// A store at a launcher-owned subpath of a configured root. The configured
    /// root may be an alias; no component of `relative` may redirect.
    pub(crate) fn beneath(anchor: &Path, relative: &Path) -> io::Result<Self> {
        crate::utils::files::relative(relative).map_err(io::Error::other)?;
        Ok(Self {
            root: anchor.join(relative),
            anchor: anchor.to_owned(),
            beneath: relative.to_owned(),
            directory: None,
        })
    }

    /// Opens (creating when asked) the store root through the anchor. Returns
    /// the resolved root path and its held directory.
    fn open_root(
        &self,
        create: bool,
    ) -> io::Result<
        Option<(
            PathBuf,
            std::sync::Arc<crate::utils::files::directory::Directory>,
        )>,
    > {
        if let Some(directory) = &self.directory {
            directory.verify_location()?;
            return Ok(Some((directory.path().to_owned(), directory.clone())));
        }
        let directory = Directory::open_beneath(&self.anchor, &self.beneath, create)?;
        Ok(directory.map(|directory| (directory.path().to_owned(), directory)))
    }

    /// A launcher-owned store directory directly below its configured parent.
    pub(crate) fn child_of(path: &Path) -> io::Result<Self> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => Self::beneath(parent, Path::new(name)),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    fn create_root(
        &self,
    ) -> io::Result<(
        PathBuf,
        std::sync::Arc<crate::utils::files::directory::Directory>,
    )> {
        self.open_root(true)?
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_and_cancelled_imports_remove_their_owned_staging() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::write(&source, b"bytes").unwrap();
        let store = ObjectStore::new(temp.path().join("store"));
        assert!(store
            .import_file(&source, Some(&"0".repeat(64)), &Cancellation::new())
            .is_err());
        let cancel = Cancellation::new();
        cancel.cancel();
        assert!(store.import_file(&source, None, &cancel).is_err());
        assert_eq!(
            Directory::open(&store.root.join("staging"))
                .unwrap()
                .entry_names()
                .unwrap()
                .len(),
            0
        );
        assert!(!store.root.join("objects").exists());
    }

    const CRASH_ROOT: &str = "SONATA_TEST_IMPORT_CRASH_ROOT";

    #[test]
    fn import_crash_writer() {
        let Some(root) = std::env::var_os(CRASH_ROOT).map(PathBuf::from) else {
            return;
        };
        let store = ObjectStore::new(root.join("store"));
        let _: io::Result<StoredObject> =
            store.import_checked(&root.join("source"), &Cancellation::new(), |_| {
                std::process::exit(73)
            });
        panic!("missed import crash checkpoint");
    }

    #[test]
    fn process_exit_allows_import_staging_cleanup_without_collecting_bytes_or_live_owners() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::write(&source, b"published bytes").unwrap();
        let store = ObjectStore::new(temp.path().join("store"));
        let object = store
            .import_file(&source, None, &Cancellation::new())
            .unwrap();
        let staging = store.root.join("staging");
        let live = OwnedDirectory::create(&staging, IMPORT_PREFIX).unwrap();
        fs::write(live.path().join("data"), b"active import").unwrap();
        let legacy = staging.join("legacy-unmarked-file");
        fs::write(&legacy, b"unknown ownership").unwrap();
        fs::write(&source, b"incomplete import").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "utils::object_store::tests::import_crash_writer",
                "--nocapture",
            ])
            .env(CRASH_ROOT, temp.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(73), "{output:?}");
        assert_eq!(
            Directory::open(&staging)
                .unwrap()
                .entry_names()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(store.sweep_staging().unwrap(), 1);
        assert_eq!(store.sweep_staging().unwrap(), 0);
        assert_eq!(
            Directory::open(&staging)
                .unwrap()
                .entry_names()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            fs::read(live.path().join("data")).unwrap(),
            b"active import"
        );
        assert_eq!(fs::read(legacy).unwrap(), b"unknown ownership");
        assert_eq!(fs::read(&object.path).unwrap(), b"published bytes");
        assert!(store
            .find_sha1(&object.digests.sha1, &Cancellation::new())
            .unwrap()
            .is_some());
    }

    #[cfg(unix)]
    #[test]
    fn store_lock_and_preparation_key_follow_the_actual_root_through_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let actual = temp.path().join("actual");
        let first = ObjectStore::new(actual.clone());
        let lock = first.lock_exclusive().unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        let second = ObjectStore::new(alias);
        assert_eq!(first.root_key().unwrap(), second.root_key().unwrap());
        assert!(second.lock_exclusive().is_err());
        drop(lock);
        assert!(second.lock_exclusive().is_ok());
    }

    #[cfg(unix)]
    fn redirected_store(temp: &Path) -> (ObjectStore, PathBuf) {
        let actual = temp.join("actual");
        fs::create_dir_all(actual.join("owned")).unwrap();
        let configured = temp.join("configured");
        std::os::unix::fs::symlink(&actual, &configured).unwrap();
        let store = ObjectStore::beneath(&configured, Path::new("owned/store")).unwrap();
        // A configured root alias is followed.
        drop(store.try_access().unwrap());
        // A launcher-owned component replaced after the store was resolved.
        let elsewhere = temp.join("elsewhere");
        fs::create_dir_all(elsewhere.join("store/staging/import-1")).unwrap();
        fs::write(elsewhere.join("store/staging/import-1/.sonata-owner"), b"1").unwrap();
        fs::rename(actual.join("owned"), temp.join("previous")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, actual.join("owned")).unwrap();
        (store, elsewhere)
    }

    #[cfg(unix)]
    #[test]
    fn subpath_store_follows_a_configured_alias_but_not_a_redirected_owned_component() {
        let temp = tempfile::tempdir().unwrap();
        let (store, elsewhere) = redirected_store(temp.path());
        let before = tree(&elsewhere);
        assert!(store.try_access().is_err());
        assert!(store.try_maintenance().is_err());
        assert!(store.lock_exclusive().is_err());
        assert!(store.root_key().is_err());
        assert!(store.sweep_staging().is_err());
        assert_eq!(tree(&elsewhere), before);
    }

    #[cfg(unix)]
    fn tree(root: &Path) -> Vec<PathBuf> {
        let mut found = vec![root.to_owned()];
        if root.is_dir() {
            for entry in fs::read_dir(root).unwrap() {
                found.extend(tree(&entry.unwrap().path()));
            }
        }
        found.sort();
        found
    }

    #[test]
    fn aliases_survive_root_relocation_and_never_substitute_unverified_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("library.jar");
        fs::write(&source, b"same bytes in several roles").unwrap();
        let old = temp.path().join("old");
        let store = ObjectStore::new(old.clone());
        let cancel = Cancellation::new();
        let object = store.import_file(&source, None, &cancel).unwrap();
        let moved = temp.path().join("moved");
        fs::rename(old, &moved).unwrap();
        let store = ObjectStore::new(moved);
        let found = store
            .find_sha1(&object.digests.sha1, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(found.digests, object.digests);
        assert_eq!(
            dunce::simplified(&found.path),
            dunce::simplified(&store.path_for(&object.digests.sha256).unwrap())
        );
        fs::write(&found.path, b"corrupt").unwrap();
        assert!(store
            .find_sha1(&object.digests.sha1, &cancel)
            .unwrap()
            .is_none());
        fs::write(
            store.root().join("aliases/sha1").join(&object.digests.sha1),
            "../../outside",
        )
        .unwrap();
        assert!(store
            .find_sha1(&object.digests.sha1, &cancel)
            .unwrap()
            .is_none());
        assert!(store.find_sha1("../invalid", &cancel).is_err());
    }

    #[test]
    fn batch_copy_sha1_verifies_digests_and_rejects_corrupt_cas_without_touching_destination() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.jar");
        fs::write(&source, b"verified library bytes").unwrap();
        let store = ObjectStore::new(temp.path().join("blobs"));
        let cancel = Cancellation::new();
        let object = store.import_file(&source, None, &cancel).unwrap();

        let dest_path = temp.path().join("maven");
        fs::create_dir_all(&dest_path).unwrap();
        let dest = Directory::open(&dest_path).unwrap();

        {
            let access = store.try_access().unwrap();
            let batch = access.begin_import_batch().unwrap();
            assert!(batch
                .copy_sha1_into(&object.digests.sha1, &dest, OsStr::new("lib.jar"), &cancel)
                .unwrap());
        }
        assert_eq!(
            fs::read(dest_path.join("lib.jar")).unwrap(),
            b"verified library bytes"
        );
        // Destination receives only the final file (no cleanup-capture or stray staging files).
        let dest_entries: Vec<_> = fs::read_dir(&dest_path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(dest_entries, [OsStr::new("lib.jar")]);
        assert!(Directory::open(&store.root().join("staging"))
            .unwrap()
            .entry_names()
            .unwrap()
            .is_empty());

        // Destination copy must be independent of CAS.
        fs::write(dest_path.join("lib.jar"), b"modified copy").unwrap();
        assert_eq!(fs::read(&object.path).unwrap(), b"verified library bytes");

        // Corrupt CAS object must return Ok(false) and preserve existing destination bytes.
        fs::write(&object.path, b"corrupt cas bytes").unwrap();
        {
            let access = store.try_access().unwrap();
            let batch = access.begin_import_batch().unwrap();
            assert!(!batch
                .copy_sha1_into(&object.digests.sha1, &dest, OsStr::new("lib.jar"), &cancel)
                .unwrap());
        }
        assert_eq!(
            fs::read(dest_path.join("lib.jar")).unwrap(),
            b"modified copy"
        );
        assert_eq!(fs::read(&object.path).unwrap(), b"corrupt cas bytes");

        // Malformed alias must also fail closed without touching destination.
        fs::write(
            store.root().join("aliases/sha1").join(&object.digests.sha1),
            "../../outside",
        )
        .unwrap();
        {
            let access = store.try_access().unwrap();
            let batch = access.begin_import_batch().unwrap();
            assert!(!batch
                .copy_sha1_into(&object.digests.sha1, &dest, OsStr::new("lib.jar"), &cancel)
                .unwrap());
            assert!(batch
                .copy_sha1_into("../invalid", &dest, OsStr::new("lib.jar"), &cancel)
                .is_err());
        }
        assert_eq!(
            fs::read(dest_path.join("lib.jar")).unwrap(),
            b"modified copy"
        );
        assert!(Directory::open(&store.root().join("staging"))
            .unwrap()
            .entry_names()
            .unwrap()
            .is_empty());
        assert!(store.try_maintenance().is_ok());
    }
}

#[derive(Debug)]
/// A verified bytes snapshot, not a retention pin. A caller using its raw path
/// after this helper returns must retain operation admission (internal flows do)
/// or establish a durable root before a future collector may be enabled.
pub(crate) struct StoredObject {
    pub digests: FileDigests,
    pub path: PathBuf,
}

impl ObjectStore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            anchor: root.clone(),
            root,
            beneath: PathBuf::new(),
            directory: None,
        }
    }

    pub(crate) fn at(directory: Arc<Directory>) -> Self {
        Self {
            directory: Some(directory.clone()),
            ..Self::new(directory.path().to_owned())
        }
    }

    /// Scratch-only retention, safe during other live imports. This never
    /// collects published objects, aliases or legacy files and requires no SQL
    /// roots. Imports from an exited process cannot register or publish later.
    pub(crate) fn sweep_staging(&self) -> io::Result<usize> {
        let Some((_, root)) = self.open_root(false)? else {
            return Ok(0);
        };
        match root.open_optional(Path::new("staging"))? {
            Some(staging) => owned_directory::sweep_in(&staging, &[IMPORT_PREFIX]),
            None => Ok(0),
        }
    }

    pub(crate) fn root_key(&self) -> io::Result<Vec<u8>> {
        let (root, _) = self.create_root()?;
        Ok(crate::utils::files::path_key(&root))
    }

    /// Content service ownership, distinct from the shared admission/exclusive
    /// maintenance barrier. Both follow the actual store through aliases.
    pub(crate) fn lock_exclusive(&self) -> io::Result<StoreLock> {
        let (_, root) = self.create_root()?;
        let lock = root.open_lock(OsStr::new(".sonata-store.lock"))?;
        StoreLock::exclusive(lock)
    }

    /// Pure layout resolution: the returned path neither verifies nor pins bytes.
    pub fn path_for(&self, sha256: &str) -> io::Result<PathBuf> {
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SHA-256",
            ));
        }

        let hash = sha256.to_ascii_lowercase();
        Ok(self
            .root
            .join("objects")
            .join("sha256")
            .join(&hash[..2])
            .join(hash))
    }

    /// Synchronous admission is fail-fast (`WouldBlock` during maintenance).
    /// The returned snapshot does not extend this call's admission lifetime.
    #[cfg(test)]
    pub fn import_file(
        &self,
        source: &Path,
        expected_sha256: Option<&str>,
        cancellation: &Cancellation,
    ) -> io::Result<StoredObject> {
        self.import_checked(source, cancellation, |digests| {
            if expected_sha256
                .is_some_and(|expected| !expected.eq_ignore_ascii_case(&digests.sha256))
            {
                return Err(io::Error::other("source differs from preview"));
            }
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn import_checked<E: From<io::Error>>(
        &self,
        source: &Path,
        cancellation: &Cancellation,
        validate: impl FnOnce(&FileDigests) -> Result<(), E>,
    ) -> Result<StoredObject, E> {
        cancellation.check().map_err(io::Error::from)?;
        self.try_access()?
            .import_checked(source, cancellation, validate)
    }
}

/// Owns one CAS staging directory (`staging/import-<uuid>`) so a batch or
/// concurrent worker pool can import many immutable objects without creating
/// and fsyncing a new staging directory per file. On process crash, the
/// enclosing `OwnedDirectory` is swept by owner-PID recovery.
pub(crate) struct OwnedImportBatch {
    access: StoreAccess,
    staging: OwnedDirectory,
    aliases: std::sync::OnceLock<Arc<Directory>>,
}

impl OwnedImportBatch {
    pub(crate) fn new(access: StoreAccess) -> io::Result<Self> {
        let root = &access.directory;
        let staging =
            OwnedDirectory::create_in(&root.create_child(OsStr::new("staging"))?, IMPORT_PREFIX)?;
        Ok(Self {
            access,
            staging,
            aliases: std::sync::OnceLock::new(),
        })
    }

    pub(crate) fn access(&self) -> &StoreAccess {
        &self.access
    }

    pub(crate) fn import_open_checked<E: From<io::Error>>(
        &self,
        source: &fs::File,
        cancellation: &Cancellation,
        validate: impl FnOnce(&FileDigests) -> Result<(), E>,
    ) -> Result<StoredObject, E> {
        self.access.import_open_in_staging(
            self.staging.directory(),
            Some(&self.aliases),
            source,
            cancellation,
            validate,
        )
    }

    /// Stage small metadata bytes (such as URL-to-SHA1 cache entries) inside
    /// this batch's owned staging directory and atomically replace `name` in
    /// `destination`. Falls back to `destination.with_staged_file` across
    /// filesystems.
    pub(crate) fn replace_bytes(
        &self,
        destination: &Directory,
        name: &OsStr,
        bytes: &[u8],
    ) -> io::Result<()> {
        match self.staging.directory().with_owned_staged_file(
            |file| file.write_all(bytes),
            |staged, ()| staged.replace(destination, name),
        ) {
            Ok(()) => Ok(()),
            Err(error) if is_cross_device(&error) => destination.with_staged_file(
                |file| {
                    file.write_all(bytes)?;
                    file.sync_all()
                },
                |staged, ()| staged.replace(destination, name),
            ),
            Err(error) => Err(error),
        }
    }

    /// Single-pass cache hit: resolves the SHA-1 alias hint, opens the
    /// authoritative CAS object once, copies and hashes it into this batch's
    /// owned staging directory, verifies the CAS object's identity and both
    /// SHA-256 and SHA-1 digests, and atomically replaces `destination/name`.
    ///
    /// Returns `Ok(false)` (leaving `destination` untouched and corrupt CAS
    /// objects intact) when the alias or CAS object is absent or fails digest
    /// verification. Falls back cleanly across filesystems (`EXDEV`).
    pub(crate) fn copy_sha1_into(
        &self,
        sha1: &str,
        destination: &Directory,
        name: &OsStr,
        cancel: &Cancellation,
    ) -> io::Result<bool> {
        cancel.check()?;
        if !crate::utils::files::hash_valid(sha1, 40) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid SHA-1"));
        }
        let alias_relative = Path::new("aliases/sha1").join(sha1.to_ascii_lowercase());
        let alias_file = match self.access.directory.open_entry_file(&alias_relative) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let body = catalog::read_open_regular(&alias_file, 4096)?;
        let Ok(sha256) = std::str::from_utf8(&body) else {
            return Ok(false);
        };
        if !crate::utils::files::hash_valid(sha256, 64) {
            return Ok(false);
        }
        let path = self.access.path_for(sha256)?;
        let relative = path
            .strip_prefix(self.access.root())
            .map_err(io::Error::other)?;
        let object_name = relative.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let opened = self
            .access
            .directory
            .open_entry_parent(relative)
            .and_then(|dir| dir.open_file(object_name).map(|file| (dir, file)));
        let (cas_dir, file) = match opened {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let source_identity = FileIdentity::from_handle(&file)?;

        enum CopyError {
            Io(io::Error),
            CorruptOrMismatch,
            CrossDevice(FileDigests),
        }
        impl From<io::Error> for CopyError {
            fn from(error: io::Error) -> Self {
                Self::Io(error)
            }
        }

        let staged_result: Result<(), CopyError> = self.staging.directory().with_owned_staged_file(
            |output| {
                let (digests, _) =
                    digest_open_file(&file, cancel, |bytes, _| output.write_all(bytes))?;
                cas_dir.verify_file(object_name, source_identity)?;
                if !digests.sha256.eq_ignore_ascii_case(sha256)
                    || !digests.sha1.eq_ignore_ascii_case(sha1)
                {
                    return Err(CopyError::CorruptOrMismatch);
                }
                Ok(digests)
            },
            |staged, digests| {
                cancel.check().map_err(io::Error::from)?;
                match staged.replace(destination, name) {
                    Ok(()) => Ok(()),
                    Err(error) if is_cross_device(&error) => Err(CopyError::CrossDevice(digests)),
                    Err(error) => Err(CopyError::Io(error)),
                }
            },
        );

        match staged_result {
            Ok(()) => Ok(true),
            Err(CopyError::CorruptOrMismatch) => Ok(false),
            Err(CopyError::CrossDevice(digests)) => {
                let object = StoredObject { digests, path };
                self.access
                    .copy_object_into(&object, destination, name, cancel)?;
                Ok(true)
            }
            Err(CopyError::Io(error)) => Err(error),
        }
    }

    /// Copies a verified CAS object into `destination/name` via this batch's
    /// owned staging directory (avoiding per-file fsync and stray staging files
    /// inside `destination`), with cross-filesystem fallback.
    pub(crate) fn copy_object_into(
        &self,
        object: &StoredObject,
        destination: &Directory,
        name: &OsStr,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        let file = self.access.open_object(&object.digests.sha256)?;
        enum CopyError {
            Io(io::Error),
            CrossDevice,
        }
        impl From<io::Error> for CopyError {
            fn from(error: io::Error) -> Self {
                Self::Io(error)
            }
        }
        let result: Result<(), CopyError> = self.staging.directory().with_owned_staged_file(
            |output| {
                let (copied, _) =
                    digest_open_file(&file, cancel, |bytes, _| output.write_all(bytes))?;
                if copied != object.digests {
                    return Err(io::Error::other("CAS object changed before placement").into());
                }
                Ok(())
            },
            |staged, ()| {
                cancel.check().map_err(io::Error::from)?;
                match staged.replace(destination, name) {
                    Ok(()) => Ok(()),
                    Err(error) if is_cross_device(&error) => Err(CopyError::CrossDevice),
                    Err(error) => Err(CopyError::Io(error)),
                }
            },
        );
        match result {
            Ok(()) => Ok(()),
            Err(CopyError::CrossDevice) => {
                self.access
                    .copy_object_into(object, destination, name, cancel)
            }
            Err(CopyError::Io(error)) => Err(error),
        }
    }
}

fn is_cross_device(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EXDEV) {
        return true;
    }
    #[cfg(windows)]
    if error.raw_os_error() == Some(17) {
        return true;
    }
    false
}

impl StoreAccess {
    pub(crate) fn begin_import_batch(&self) -> io::Result<OwnedImportBatch> {
        OwnedImportBatch::new(self.clone())
    }

    pub(crate) fn import_checked<E: From<io::Error>>(
        &self,
        source: &Path,
        cancellation: &Cancellation,
        validate: impl FnOnce(&FileDigests) -> Result<(), E>,
    ) -> Result<StoredObject, E> {
        let parent = source
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = Directory::open_beneath(parent, Path::new(""), false)?
            .ok_or(io::ErrorKind::NotFound)
            .map_err(io::Error::from)?;
        let name = source
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)
            .map_err(io::Error::from)?;
        self.import_open_checked(&directory.open_file(name)?, cancellation, validate)
    }

    pub(crate) fn import_open_checked<E: From<io::Error>>(
        &self,
        source: &fs::File,
        cancellation: &Cancellation,
        validate: impl FnOnce(&FileDigests) -> Result<(), E>,
    ) -> Result<StoredObject, E> {
        cancellation.check().map_err(io::Error::from)?;
        let root = &self.directory;
        let staging =
            OwnedDirectory::create_in(&root.create_child(OsStr::new("staging"))?, IMPORT_PREFIX)?;
        self.import_open_in_staging(staging.directory(), None, source, cancellation, validate)
    }

    fn import_open_in_staging<E: From<io::Error>>(
        &self,
        staging: &Arc<Directory>,
        aliases_cache: Option<&std::sync::OnceLock<Arc<Directory>>>,
        source: &fs::File,
        cancellation: &Cancellation,
        validate: impl FnOnce(&FileDigests) -> Result<(), E>,
    ) -> Result<StoredObject, E> {
        cancellation.check().map_err(io::Error::from)?;
        let root = &self.directory;
        staging.with_owned_staged_file(
            |temporary| {
                let (digests, _) =
                    digest_open_file(source, cancellation, |bytes, _| temporary.write_all(bytes))?;
                validate(&digests)?;
                Ok((digests, FileIdentity::from_handle(temporary)?))
            },
            |temporary, (digests, identity)| {
                collection::require_no_import_captures(root, &digests)?;
                let path = self.path_for(&digests.sha256)?;
                let parent =
                    root.create_relative(&Path::new("objects/sha256").join(&digests.sha256[..2]))?;
                let aliases = match aliases_cache.and_then(|cache| cache.get()) {
                    Some(directory) => directory.clone(),
                    None => {
                        let directory = root.create_relative(Path::new("aliases/sha1"))?;
                        if let Some(cache) = aliases_cache {
                            let _ = cache.set(directory.clone());
                        }
                        directory
                    }
                };
                let name = OsStr::new(&digests.sha256);
                cancellation.check().map_err(io::Error::from)?;
                let existing = match parent.open_file(name) {
                    Ok(file) => Some(file),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                };
                let publish = match existing {
                    Some(_) => Err(io::ErrorKind::AlreadyExists.into()),
                    None => {
                        collection::prepare_reimport(
                            root,
                            temporary.directory(),
                            temporary.name(),
                            &digests,
                            identity,
                        )?;
                        temporary.publish(&parent, name)
                    }
                };
                match publish {
                    Ok(()) => {
                        parent.verify_file(name, identity)?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        let opened = parent.open_file(name)?;
                        let (existing, _) = digest_open_file(&opened, cancellation, |_, _| Ok(()))?;
                        parent.verify_file(name, FileIdentity::from_handle(&opened)?)?;
                        if existing != digests {
                            return Err(io::Error::other("existing CAS object is corrupt").into());
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
                // Stage the 64-byte reconstructible alias inside the caller's
                // owned staging directory and atomically rename into
                // aliases/sha1, avoiding lock contention and per-alias fsync.
                staging.with_owned_staged_file(
                    |file| file.write_all(digests.sha256.as_bytes()),
                    |staged, ()| staged.replace(&aliases, OsStr::new(&digests.sha1)),
                )?;
                Ok(StoredObject { digests, path })
            },
        )
    }
}

impl ObjectStore {
    #[cfg(test)]
    pub(crate) fn find_sha256(
        &self,
        sha256: &str,
        cancel: &Cancellation,
    ) -> io::Result<Option<StoredObject>> {
        self.try_access()?.find_sha256(sha256, cancel)
    }

    #[cfg(test)]
    pub(crate) fn find_sha1(
        &self,
        sha1: &str,
        cancel: &Cancellation,
    ) -> io::Result<Option<StoredObject>> {
        self.try_access()?.find_sha1(sha1, cancel)
    }
}

impl StoreAccess {
    pub(crate) fn find_sha256(
        &self,
        sha256: &str,
        cancel: &Cancellation,
    ) -> io::Result<Option<StoredObject>> {
        cancel.check()?;
        let path = self.path_for(sha256)?;
        let relative = path.strip_prefix(self.root()).map_err(io::Error::other)?;
        let name = relative.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let opened = self
            .directory
            .open_entry_parent(relative)
            .and_then(|directory| directory.open_file(name).map(|file| (directory, file)));
        let (directory, file) = match opened {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let (digests, _) = digest_open_file(&file, cancel, |_, _| Ok(()))?;
        directory.verify_file(name, FileIdentity::from_handle(&file)?)?;
        Ok(digests
            .sha256
            .eq_ignore_ascii_case(sha256)
            .then_some(StoredObject { digests, path }))
    }

    /// A digest alias is a hint. Verify the object before accepting it.
    pub(crate) fn find_sha1(
        &self,
        sha1: &str,
        cancel: &Cancellation,
    ) -> io::Result<Option<StoredObject>> {
        cancel.check()?;
        if !crate::utils::files::hash_valid(sha1, 40) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid SHA-1"));
        }
        let relative = Path::new("aliases/sha1").join(sha1.to_ascii_lowercase());
        let file = match self.directory.open_entry_file(&relative) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let body = catalog::read_open_regular(&file, 4096)?;
        let Ok(sha256) = std::str::from_utf8(&body) else {
            return Ok(None);
        };
        if !crate::utils::files::hash_valid(sha256, 64) {
            return Ok(None);
        }
        Ok(self
            .find_sha256(sha256, cancel)?
            .filter(|object| object.digests.sha1.eq_ignore_ascii_case(sha1)))
    }

    pub(crate) fn copy_object_into(
        &self,
        object: &StoredObject,
        directory: &Directory,
        name: &OsStr,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        let file = self.open_object(&object.digests.sha256)?;
        directory.with_staged_file(
            |output| {
                let (copied, _) =
                    digest_open_file(&file, cancel, |bytes, _| output.write_all(bytes))?;
                if copied != object.digests {
                    return Err(io::Error::other("CAS object changed before placement"));
                }
                output.sync_all()
            },
            |staged, ()| {
                cancel.check()?;
                staged.replace(directory, name)
            },
        )
    }
}
