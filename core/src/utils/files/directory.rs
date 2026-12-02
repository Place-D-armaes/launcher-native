use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::identity::FileIdentity;

mod cleanup;
#[cfg(any(unix, windows))]
mod cleanup_capture;
#[cfg(unix)]
mod posix;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::reopen_handle;

/// An opened directory used for publication. On Windows the parent chain
/// stays open without delete sharing for the lifetime of each child.
#[derive(Debug)]
pub(crate) struct Directory {
    handle: File,
    path: PathBuf,
    #[cfg(windows)]
    _parent: Option<Arc<Directory>>,
}

pub(crate) struct StagedFile<'a> {
    directory: &'a Directory,
    name: &'a OsStr,
    identity: FileIdentity,
}

impl StagedFile<'_> {
    pub(crate) fn directory(&self) -> &Directory {
        self.directory
    }

    pub(crate) fn name(&self) -> &OsStr {
        self.name
    }

    pub(crate) fn publish(&self, destination: &Directory, name: &OsStr) -> io::Result<()> {
        self.directory.verify_file(self.name, self.identity)?;
        #[cfg(unix)]
        return self.directory.publish(self.name, destination, name);
        #[cfg(windows)]
        return self
            .directory
            .move_cleanup_entry(self.name, self.identity, destination, name);
        #[cfg(not(any(unix, windows)))]
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn replace(&self, destination: &Directory, name: &OsStr) -> io::Result<()> {
        self.directory.verify_file(self.name, self.identity)?;
        destination.require_regular_or_missing(name)?;
        #[cfg(unix)]
        return self
            .directory
            .replace_file_into(self.name, destination, name);
        #[cfg(windows)]
        return windows::replace_file(
            self.directory,
            self.name,
            destination,
            name,
            Some(self.identity),
        );
        #[cfg(not(any(unix, windows)))]
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Identity and metadata of the open file whose bytes were inspected.
#[derive(Debug)]
pub(crate) struct FileObservation {
    identity: FileIdentity,
    stamp: super::digest::FileStamp,
}

impl FileObservation {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        Ok(Self {
            identity: FileIdentity::from_handle(file)?,
            stamp: super::digest::FileStamp::from_metadata(&file.metadata()?),
        })
    }

    pub(crate) fn verify(
        &self,
        directory: &Directory,
        name: &OsStr,
        file: &File,
    ) -> io::Result<()> {
        if FileIdentity::from_handle(file)? != self.identity
            || super::digest::FileStamp::from_metadata(&file.metadata()?) != self.stamp
        {
            return Err(io::Error::other(format!(
                "verified file changed: {:?}",
                directory.path().join(name)
            )));
        }
        directory.verify_file(name, self.identity)
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum EntryKind {
    Directory,
    Regular,
    Link,
}

#[cfg(unix)]
impl std::os::fd::AsFd for Directory {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.handle.as_fd()
    }
}

impl Directory {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn open(path: &Path) -> io::Result<Arc<Self>> {
        #[cfg(windows)]
        {
            // The configured alias has already been resolved by open_beneath.
            // Keep the whole resolved chain open, including ancestors of the
            // configured directory. Open reparse points themselves at each step.
            let absolute = std::path::absolute(path)?;
            let mut ancestors = absolute.ancestors().collect::<Vec<_>>().into_iter().rev();
            let root = ancestors.next().ok_or(io::ErrorKind::InvalidInput)?;
            let mut directory = Self::open_windows_directory(root)?;
            for path in ancestors {
                let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
                let handle = windows::open_anchor_child(&directory, name)?;
                directory = directory.with_child_handle(name, handle);
            }
            Ok(directory)
        }
        #[cfg(not(windows))]
        {
            let mut options = fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
            }
            let handle = options.open(path)?;
            if !handle.metadata()?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            Ok(Arc::new(Self {
                handle,
                path: path.to_owned(),
            }))
        }
    }

    #[cfg(windows)]
    fn open_windows_directory(path: &Path) -> io::Result<Arc<Self>> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        };
        let handle = fs::OpenOptions::new()
            // An attribute-only handle does not participate in delete sharing.
            .access_mode(FILE_READ_ATTRIBUTES | FILE_TRAVERSE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = handle.metadata()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(format!(
                "publication directory is redirected: {path:?}"
            )));
        }
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Arc::new(Self {
            handle,
            path: path.to_owned(),
            _parent: None,
        }))
    }

    /// Open a launcher-owned `relative` path below a configured `anchor`. The
    /// anchor may be an alias and is resolved once; components of `relative`
    /// are never followed through links. With `create`, missing directories
    /// (including the anchor) are created; otherwise a missing one is `None`.
    pub(crate) fn open_beneath(
        anchor: &Path,
        relative: &Path,
        create: bool,
    ) -> io::Result<Option<Arc<Self>>> {
        if !relative.as_os_str().is_empty() {
            super::relative(relative).map_err(io::Error::other)?;
        }
        if create {
            fs::create_dir_all(anchor)?;
        }
        let anchor = match fs::canonicalize(anchor) {
            Ok(anchor) => Self::open(&anchor)?,
            Err(error) if !create && error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if relative.as_os_str().is_empty() {
            Ok(Some(anchor))
        } else if create {
            anchor.create_relative(relative).map(Some)
        } else {
            anchor.open_optional(relative)
        }
    }

    /// `open_beneath` for a launcher-owned directory directly below its
    /// configured parent.
    pub(crate) fn open_child_of(path: &Path, create: bool) -> io::Result<Option<Arc<Self>>> {
        match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                Self::open_beneath(parent, Path::new(name), create)
            }
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    pub(crate) fn open_relative(self: &Arc<Self>, relative: &Path) -> io::Result<Arc<Self>> {
        super::relative(relative).map_err(io::Error::other)?;
        let mut directory = self.clone();
        for component in relative.components() {
            directory.verify_location()?;
            let child = directory.child(component.as_os_str());
            // Distinguish a missing child from a parent that disappeared while
            // deciding whether the child still protects a record.
            if child
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                directory.verify_location()?;
            }
            directory = child?;
        }
        directory.verify_location()?;
        Ok(directory)
    }

    pub(crate) fn open_optional(
        self: &Arc<Self>,
        relative: &Path,
    ) -> io::Result<Option<Arc<Self>>> {
        match self.open_relative(relative) {
            Ok(directory) => Ok(Some(directory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Resolve a caller-selected directory. Missing descendants are created from
    /// the first openable ancestor. Callers with a known root use create_relative.
    pub(crate) fn ensure_path(path: &Path) -> io::Result<Arc<Self>> {
        let mut base = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let mut missing = Vec::new();
        let mut root = loop {
            match Self::open(base) {
                Ok(root) => break root,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let name = base.file_name().ok_or(error)?;
                    missing.push(name);
                    base = base
                        .parent()
                        .filter(|path| !path.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                }
                Err(error) => return Err(error),
            }
        };
        for name in missing.into_iter().rev() {
            root = root.create_child(name)?;
        }
        Ok(root)
    }

    pub(crate) fn create_relative(self: &Arc<Self>, relative: &Path) -> io::Result<Arc<Self>> {
        super::relative(relative).map_err(io::Error::other)?;
        let mut directory = self.clone();
        for component in relative.components() {
            directory = directory.create_child(component.as_os_str())?;
        }
        Ok(directory)
    }

    pub(crate) fn create_entry_parent(self: &Arc<Self>, entry: &Path) -> io::Result<Arc<Self>> {
        super::relative(entry).map_err(io::Error::other)?;
        match entry.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.create_relative(parent),
            _ => Ok(self.clone()),
        }
    }

    pub(crate) fn open_entry_parent(self: &Arc<Self>, entry: &Path) -> io::Result<Arc<Self>> {
        super::relative(entry).map_err(io::Error::other)?;
        match entry.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.open_relative(parent),
            _ => Ok(self.clone()),
        }
    }

    pub(crate) fn open_entry_file(self: &Arc<Self>, entry: &Path) -> io::Result<File> {
        let directory = self.open_entry_parent(entry)?;
        let name = entry.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        directory.open_file(name)
    }

    pub(crate) fn create_file(&self, name: &OsStr) -> io::Result<File> {
        self.create_file_with_mode(name, 0o666)
    }

    pub(crate) fn create_private_file(&self, name: &OsStr) -> io::Result<File> {
        self.create_file_with_mode(name, 0o600)
    }

    #[cfg(any(unix, windows))]
    fn create_staged_file(&self, name: &OsStr) -> io::Result<File> {
        #[cfg(unix)]
        return self.create_private_file(name);
        #[cfg(windows)]
        {
            self.verify_location()?;
            windows::create_staged_file(self, name)
        }
    }

    #[cfg(any(unix, windows))]
    fn open_staged_file(&self, name: &OsStr) -> io::Result<File> {
        #[cfg(unix)]
        return self.open_file(name);
        #[cfg(windows)]
        {
            self.verify_location()?;
            windows::open_staged_file(self, name)
        }
    }

    pub(crate) fn entry_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        let names = self.raw_entry_names()?;
        #[cfg(any(unix, windows))]
        let names = names
            .into_iter()
            .filter_map(|name| match cleanup_capture::completed(self, &name) {
                Ok(true) => None,
                Ok(false) => Some(Ok(name)),
                Err(error) => Some(Err(error)),
            })
            .collect::<io::Result<_>>()?;
        Ok(names)
    }

    pub(crate) fn recover_cleanup(&self) -> io::Result<()> {
        #[cfg(any(unix, windows))]
        cleanup_capture::recover(self)?;
        Ok(())
    }

    fn raw_entry_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        self.verify_location()?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let names = self.unix_entry_names()?;
        #[cfg(windows)]
        let names = windows::entry_names(self)?;
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        let names = fs::read_dir(&self.path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<_>>()?;
        self.verify_location()?;
        Ok(names)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn unix_entry_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        use std::{
            ffi::{CStr, OsString},
            os::{fd::AsRawFd, unix::ffi::OsStringExt},
        };

        struct Stream(*mut libc::DIR);
        impl Drop for Stream {
            fn drop(&mut self) {
                // fdopendir transferred ownership of this stream and its file descriptor.
                unsafe { libc::closedir(self.0) };
            }
        }

        // Reopen the same directory to give every enumeration its own position.
        let fd = unsafe {
            libc::openat(
                self.handle.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // fdopendir did not take ownership on failure.
            unsafe { libc::close(fd) };
            return Err(error);
        }
        let stream = Stream(stream);
        let mut names = Vec::new();
        loop {
            #[cfg(target_os = "linux")]
            let errno = unsafe { libc::__errno_location() };
            #[cfg(target_os = "macos")]
            let errno = unsafe { libc::__error() };
            // POSIX uses null both at EOF and on error. Only an error sets errno.
            unsafe { *errno = 0 };
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = unsafe { *errno };
                return if error == 0 {
                    Ok(names)
                } else {
                    Err(io::Error::from_raw_os_error(error))
                };
            }
            // The stream owns the current null-terminated name until the next read.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if !matches!(name, b"." | b"..") {
                names.push(OsString::from_vec(name.to_vec()));
            }
        }
    }

    pub(crate) fn open_file(&self, name: &OsStr) -> io::Result<File> {
        self.verify_location()?;
        #[cfg(unix)]
        let file = posix::open_file(self, name)?;
        #[cfg(windows)]
        let file = windows::open_file(self, name)?;
        #[cfg(not(any(unix, windows)))]
        let file: File = {
            let _ = name;
            return Err(io::ErrorKind::Unsupported.into());
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        Ok(file)
    }

    pub(crate) fn open_lock(&self, name: &OsStr) -> io::Result<File> {
        self.verify_location()?;
        #[cfg(unix)]
        let file = posix::open_lock(self, name)?;
        #[cfg(windows)]
        let file = windows::open_lock(self, name)?;
        #[cfg(not(any(unix, windows)))]
        let file: File = {
            let _ = name;
            return Err(io::ErrorKind::Unsupported.into());
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("lock is not a regular file"));
        }
        self.verify_file(name, FileIdentity::from_handle(&file)?)?;
        Ok(file)
    }

    pub(crate) fn verify_file(&self, name: &OsStr, identity: FileIdentity) -> io::Result<()> {
        if self.entry_identity(name)? != identity {
            return Err(io::Error::other(format!(
                "directory entry changed: {:?}",
                self.path.join(name)
            )));
        }
        Ok(())
    }

    pub(crate) fn entry_identity(&self, name: &OsStr) -> io::Result<FileIdentity> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            Ok(FileIdentity::from_stat(&self.entry_stat(name)?))
        }
        #[cfg(windows)]
        {
            FileIdentity::from_handle(&windows::open_attributes(self, name)?)
        }
        #[cfg(not(any(unix, windows)))]
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(unix)]
    fn entry_stat(&self, name: &OsStr) -> io::Result<libc::stat> {
        use std::os::fd::AsRawFd;
        let name = component(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // Resolve this entry from the held parent without following a link.
        let status = unsafe {
            libc::fstatat(
                self.handle.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { stat.assume_init() })
    }

    pub(crate) fn entry_is_directory(&self, name: &OsStr) -> io::Result<bool> {
        match self.entry_kind(name)? {
            EntryKind::Directory => Ok(true),
            EntryKind::Regular => Ok(false),
            EntryKind::Link => Err(io::Error::other("entry is a symbolic link")),
        }
    }

    pub(crate) fn entry_kind(&self, name: &OsStr) -> io::Result<EntryKind> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            match self.entry_stat(name)?.st_mode & libc::S_IFMT {
                libc::S_IFDIR => Ok(EntryKind::Directory),
                libc::S_IFREG => Ok(EntryKind::Regular),
                libc::S_IFLNK => Ok(EntryKind::Link),
                _ => Err(io::Error::other("expected a regular directory entry")),
            }
        }
        #[cfg(windows)]
        {
            windows::entry_kind(self, name)
        }
        #[cfg(not(any(unix, windows)))]
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn require_regular_or_missing(&self, name: &OsStr) -> io::Result<()> {
        self.verify_location()?;
        match self.entry_kind(name) {
            Ok(EntryKind::Regular) => Ok(()),
            Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn create_file_with_mode(&self, name: &OsStr, mode: u32) -> io::Result<File> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            posix::create_file(self, name, mode)
        }
        #[cfg(windows)]
        {
            let _ = mode;
            windows::create_file(self, name)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (name, mode);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub(crate) fn with_staged_file<W, T, E: From<io::Error>>(
        &self,
        write: impl FnOnce(&mut File) -> Result<W, E>,
        publish: impl FnOnce(StagedFile<'_>, W) -> Result<T, E>,
    ) -> Result<T, E> {
        #[cfg(any(unix, windows))]
        return cleanup_capture::with_staged(self, write, publish);
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (write, publish);
            Err(io::Error::from(io::ErrorKind::Unsupported).into())
        }
    }

    /// Stage a private file inside an already-owned scratch directory (such as
    /// `OwnedDirectory`) without creating a nested cleanup-capture lock/proof.
    /// Process-crash recovery is provided by the enclosing `OwnedDirectory`'s
    /// owner-PID sweep; normal return and error paths unlink any unconsumed
    /// staged file directly after verifying its identity.
    pub(crate) fn with_owned_staged_file<W, T, E: From<io::Error>>(
        &self,
        write: impl FnOnce(&mut File) -> Result<W, E>,
        publish: impl FnOnce(StagedFile<'_>, W) -> Result<T, E>,
    ) -> Result<T, E> {
        #[cfg(any(unix, windows))]
        {
            let name = format!(".stage-{}", uuid::Uuid::new_v4().simple());
            let name = OsStr::new(&name);
            let mut file = self.create_staged_file(name)?;
            let identity = FileIdentity::from_handle(&file)?;
            let result = write(&mut file).and_then(|value| {
                self.verify_file(name, identity)?;
                publish(
                    StagedFile {
                        directory: self,
                        name,
                        identity,
                    },
                    value,
                )
            });
            drop(file);
            match self.remove_verified_file(name, |opened| {
                if FileIdentity::from_handle(opened)? != identity {
                    return Err(io::Error::other("staged file identity changed"));
                }
                Ok(())
            }) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    if result.is_ok() {
                        return Err(error.into());
                    }
                    tracing::warn!(
                        parent = %self.path.display(),
                        %error,
                        "kept unconfirmed staged file"
                    );
                }
            }
            result
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (write, publish);
            Err(io::Error::from(io::ErrorKind::Unsupported).into())
        }
    }

    pub(crate) fn write_bytes(&self, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
        self.with_staged_file(
            |file| {
                file.write_all(bytes)?;
                file.sync_all()
            },
            |staged, ()| staged.replace(self, name),
        )
    }

    pub(crate) fn hard_link(&self, source: &OsStr, name: &OsStr) -> io::Result<()> {
        self.link_file(source, self, name)
    }

    pub(crate) fn link_file(
        &self,
        source: &OsStr,
        destination: &Self,
        name: &OsStr,
    ) -> io::Result<()> {
        self.verify_location()?;
        destination.verify_location()?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let source = component(source)?;
            let name = component(name)?;
            if unsafe {
                libc::linkat(
                    self.handle.as_raw_fd(),
                    source.as_ptr(),
                    destination.handle.as_raw_fd(),
                    name.as_ptr(),
                    0,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            windows::link_file(self, source, destination, name)
        }
        #[cfg(not(any(unix, windows)))]
        {
            if Path::new(source).file_name() != Some(source)
                || Path::new(name).file_name() != Some(name)
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            fs::hard_link(self.path.join(source), destination.path.join(name))
        }
    }

    pub(crate) fn read_link(&self, name: &OsStr) -> io::Result<(PathBuf, FileIdentity)> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            let identity = self.entry_identity(name)?;
            let target = posix::read_link(self, name)?;
            self.verify_file(name, identity)?;
            Ok((target, identity))
        }
        #[cfg(windows)]
        {
            let (target, identity) = windows::read_link(self, name)?;
            self.verify_file(name, identity)?;
            Ok((target, identity))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = name;
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub(crate) fn create_symlink(&self, target: &Path, name: &OsStr) -> io::Result<()> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
            let target = std::ffi::CString::new(target.as_os_str().as_bytes())?;
            let name = component(name)?;
            if unsafe { libc::symlinkat(target.as_ptr(), self.handle.as_raw_fd(), name.as_ptr()) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            windows::create_symlink(self, target, name)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (target, name);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    #[cfg(unix)]
    pub(crate) fn set_permissions(&self, permissions: fs::Permissions) -> io::Result<()> {
        self.handle.set_permissions(permissions)
    }

    pub(crate) fn create_child(self: &Arc<Self>, name: &OsStr) -> io::Result<Arc<Self>> {
        self.verify_location()?;
        #[cfg(windows)]
        {
            let handle = match windows::open_child(self, name, true) {
                Ok(handle) => handle,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    windows::open_child(self, name, false)?
                }
                Err(error) => return Err(error),
            };
            Ok(self.with_child_handle(name, handle))
        }
        #[cfg(not(windows))]
        {
            match self.mkdir(name, false) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            self.child(name)
        }
    }

    pub(crate) fn create_private_child(self: &Arc<Self>, name: &OsStr) -> io::Result<Arc<Self>> {
        self.verify_location()?;
        #[cfg(windows)]
        {
            let handle = windows::open_child(self, name, true)?;
            Ok(self.with_child_handle(name, handle))
        }
        #[cfg(not(windows))]
        {
            self.mkdir(name, true)?;
            self.child(name)
        }
    }

    #[cfg(not(windows))]
    fn mkdir(&self, name: &OsStr, private: bool) -> io::Result<()> {
        #[cfg(unix)]
        {
            posix::mkdir(self, name, private)
        }
        #[cfg(not(unix))]
        {
            // Windows inherits the ACL of the trusted scratch root.
            let _ = private;
            if Path::new(name).file_name() != Some(name) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            fs::create_dir(self.path.join(name))
        }
    }

    #[cfg(unix)]
    fn child(&self, name: &OsStr) -> io::Result<Arc<Self>> {
        let handle = posix::open_child(self, name)?;
        Ok(Arc::new(Self {
            handle,
            path: self.path.join(name),
        }))
    }

    #[cfg(windows)]
    fn child(self: &Arc<Self>, name: &OsStr) -> io::Result<Arc<Self>> {
        let handle = windows::open_child(self, name, false)?;
        Ok(self.with_child_handle(name, handle))
    }

    #[cfg(windows)]
    fn with_child_handle(self: &Arc<Self>, name: &OsStr, handle: File) -> Arc<Self> {
        Arc::new(Self {
            handle,
            path: self.path.join(name),
            _parent: Some(self.clone()),
        })
    }

    #[cfg(not(any(unix, windows)))]
    fn child(self: &Arc<Self>, _: &OsStr) -> io::Result<Arc<Self>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn verify_location(&self) -> io::Result<()> {
        let visible = FileIdentity::at(&self.path).map_err(|error| {
            io::Error::other(format!(
                "could not verify directory {:?}: {error}",
                self.path
            ))
        })?;
        if visible != self.identity()? {
            return Err(io::Error::other(format!(
                "publication directory changed: {:?}",
                self.path
            )));
        }
        Ok(())
    }

    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        FileIdentity::from_handle(&self.handle)
    }

    /// Keep the directory identity live across a move. A Windows witness
    /// permits deleting the old name while the directory chain remains pinned.
    pub(crate) fn move_witness(&self) -> io::Result<File> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            let witness = fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&self.path)?;
            if FileIdentity::from_handle(&witness)? != self.identity()? {
                return Err(io::Error::other("directory changed before publication"));
            }
            Ok(witness)
        }
        #[cfg(not(windows))]
        self.handle.try_clone()
    }

    pub(crate) fn unlink(&self, name: &OsStr) -> io::Result<()> {
        self.verify_location()?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let name = component(name)?;
            if unsafe { libc::unlinkat(self.handle.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            windows::unlink(self, name)
        }
        #[cfg(not(any(unix, windows)))]
        {
            if Path::new(name).file_name() != Some(name) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            fs::remove_file(self.path.join(name))
        }
    }

    #[cfg(unix)]
    pub(crate) fn replace_file_into(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        self.verify_location()?;
        destination.verify_location()?;
        let source = component(source)?;
        let name = component(name)?;
        if unsafe {
            libc::renameat(
                self.handle.as_raw_fd(),
                source.as_ptr(),
                destination.handle.as_raw_fd(),
                name.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn replace_owned_file(
        &self,
        source: &OsStr,
        destination: &OsStr,
        identity: FileIdentity,
    ) -> io::Result<()> {
        self.verify_location()?;
        windows::replace_file(self, source, self, destination, Some(identity))
    }

    #[cfg(windows)]
    pub(crate) fn remove_owned_file(&self, name: &OsStr, identity: FileIdentity) -> io::Result<()> {
        self.verify_location()?;
        windows::remove_owned_file(self, name, identity)
    }

    #[cfg(not(any(unix, windows)))]
    pub(crate) fn replace(&self, source: &OsStr, destination: &OsStr) -> io::Result<()> {
        self.verify_location()?;
        if Path::new(source).file_name() != Some(source)
            || Path::new(destination).file_name() != Some(destination)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::rename(self.path.join(source), self.path.join(destination))
    }

    pub(crate) fn publish(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        if Path::new(source).file_name() != Some(source)
            || Path::new(name).file_name() != Some(name)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.verify_location()?;
        destination.verify_location()?;
        self.publish_relative(source, destination, name)
    }

    #[cfg(unix)]
    pub(crate) fn require_private(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;

        self.verify_location()?;
        let metadata = self.handle.metadata()?;
        let caller = unsafe { libc::geteuid() };
        if metadata.uid() != caller || metadata.mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "private directory ownership is unconfirmed",
            ));
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn move_file_exclusive(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        self.verify_location()?;
        destination.verify_location()?;
        if self.rename_exclusive(&component(source)?, destination, &component(name)?)? {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic exclusive file move is unavailable",
        ))
    }

    #[cfg(any(unix, windows))]
    fn move_cleanup_entry(
        &self,
        source: &OsStr,
        identity: FileIdentity,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            self.verify_file(source, identity)?;
            self.move_file_exclusive(source, destination, name)
        }
        #[cfg(windows)]
        {
            self.verify_location()?;
            destination.verify_location()?;
            windows::move_owned_file(self, source, identity, destination, name)
        }
    }

    /// Replace a verified record without overwriting a different predecessor.
    pub(crate) fn replace_verified_record(
        &self,
        name: &OsStr,
        predecessor: FileIdentity,
        replacement: &[u8],
        verify: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(any(unix, windows))]
        return cleanup_capture::replace_record(self, name, predecessor, replacement, verify);

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (name, predecessor, replacement, verify);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Move a staged directory into a vacant name. A platform without an
    /// exclusive directory rename cannot publish a managed installation.
    pub(crate) fn publish_directory(
        &self,
        source: &OsStr,
        identity: FileIdentity,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        self.verify_file(source, identity)?;
        destination.verify_location()?;
        #[cfg(unix)]
        if self.rename_exclusive(&component(source)?, destination, &component(name)?)? {
            return Ok(());
        }
        #[cfg(windows)]
        {
            windows::publish_directory(self, source, identity, destination, name)
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "exclusive directory publication is unavailable",
            ))
        }
    }

    #[cfg(unix)]
    fn publish_relative(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let source = component(source)?;
        let name = component(name)?;
        let from = self.handle.as_raw_fd();
        let to = destination.handle.as_raw_fd();
        if self.rename_exclusive(&source, destination, &name)? {
            return Ok(());
        }
        // linkat fails if the destination exists. The staging owner is
        // responsible for removing the original name after publication.
        if unsafe { libc::linkat(from, source.as_ptr(), to, name.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(unix)]
    fn rename_exclusive(
        &self,
        source: &std::ffi::CStr,
        destination: &Directory,
        name: &std::ffi::CStr,
    ) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let from = self.handle.as_raw_fd();
        let to = destination.handle.as_raw_fd();
        #[cfg(target_os = "linux")]
        {
            let renamed = unsafe {
                libc::renameat2(
                    from,
                    source.as_ptr(),
                    to,
                    name.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            if renamed == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            if !matches!(
                error.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
            ) {
                return Err(error);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let renamed = unsafe {
                libc::renameatx_np(from, source.as_ptr(), to, name.as_ptr(), libc::RENAME_EXCL)
            };
            if renamed == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Unsupported {
                return Err(error);
            }
        }
        let _ = (from, to, source, name);
        Ok(false)
    }

    #[cfg(windows)]
    fn publish_relative(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        windows::publish_file(self, source, destination, name)
    }

    #[cfg(not(any(unix, windows)))]
    fn publish_relative(
        &self,
        source: &OsStr,
        destination: &Directory,
        name: &OsStr,
    ) -> io::Result<()> {
        super::relative(Path::new(source)).map_err(io::Error::other)?;
        super::relative(Path::new(name)).map_err(io::Error::other)?;
        super::publish::publish_new(self.path.join(source), destination.path.join(name))
    }
}

#[cfg(windows)]
fn windows_component(name: &OsStr) -> io::Result<()> {
    let name = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    super::portable_name::validate_file_name(name)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn open_beneath_follows_the_configured_anchor_but_not_owned_components() {
        let temp = tempfile::tempdir().unwrap();
        let actual = temp.path().join("actual");
        fs::create_dir_all(&actual).unwrap();
        let configured = temp.path().join("configured");
        std::os::unix::fs::symlink(&actual, &configured).unwrap();

        let created = Directory::open_beneath(&configured, Path::new("owned/inner"), true)
            .unwrap()
            .unwrap();
        assert!(actual.join("owned/inner").is_dir());
        assert_eq!(
            created.path(),
            actual.canonicalize().unwrap().join("owned/inner")
        );

        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join("inner")).unwrap();
        fs::rename(actual.join("owned"), temp.path().join("previous")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, actual.join("owned")).unwrap();
        for create in [false, true] {
            assert!(
                Directory::open_beneath(&configured, Path::new("owned/inner"), create).is_err()
            );
        }
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
        assert_eq!(fs::read_dir(elsewhere.join("inner")).unwrap().count(), 0);
        assert!(
            Directory::open_beneath(&configured, Path::new("missing"), false)
                .unwrap()
                .is_none()
        );
        assert!(!actual.join("missing").exists());
        assert!(Directory::open_beneath(&configured, Path::new("../escape"), true).is_err());
    }

    #[test]
    fn directory_publication_declines_a_changed_destination() {
        let root = tempfile::tempdir().unwrap();
        let anchor = Directory::open(root.path()).unwrap();
        let staged = anchor.create_child(OsStr::new("staged")).unwrap();
        let target = anchor.create_child(OsStr::new("target")).unwrap();
        fs::write(root.path().join("staged/artifact"), b"staged").unwrap();
        fs::rename(root.path().join("target"), root.path().join("previous")).unwrap();
        fs::create_dir(root.path().join("target")).unwrap();
        assert!(staged
            .publish(OsStr::new("artifact"), &target, OsStr::new("artifact"))
            .is_err());
        assert!(!root.path().join("target/artifact").exists());
        assert_eq!(
            fs::read(root.path().join("staged/artifact")).unwrap(),
            b"staged"
        );
    }
}

#[cfg(unix)]
fn component(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    let path = Path::new(name);
    super::relative(path).map_err(io::Error::other)?;
    if path.file_name() != Some(name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    std::ffi::CString::new(name.as_bytes()).map_err(io::Error::other)
}

#[cfg(all(test, any(unix, windows)))]
mod staging_tests {
    use super::*;

    #[test]
    fn staged_file_crash_child() {
        let Some(root) = std::env::var_os("SONATA_TEST_SCRATCH_CLEANUP_ROOT") else {
            return;
        };
        let root = Directory::open(Path::new(&root)).unwrap();
        root.write_bytes(OsStr::new("metadata"), b"new bytes")
            .unwrap();
        panic!("missed staged file checkpoint");
    }

    #[test]
    fn staged_file_is_private_and_recovered_after_process_exit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let metadata = path.join("metadata");
        fs::write(&metadata, b"previous bytes").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "utils::files::directory::staging_tests::staged_file_crash_child",
            ])
            .env("SONATA_TEST_SCRATCH_CLEANUP_ROOT", &path)
            .env("SONATA_TEST_SCRATCH_CLEANUP_PHASE", "staged")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(76),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(fs::read(&metadata).unwrap(), b"previous bytes");
        let directory = Directory::open(&path).unwrap();
        assert_eq!(directory.entry_names().unwrap().len(), 2);
        directory.recover_cleanup().unwrap();
        assert_eq!(directory.entry_names().unwrap(), ["metadata"]);
        directory
            .write_bytes(OsStr::new("metadata"), b"new bytes")
            .unwrap();
        assert_eq!(fs::read(metadata).unwrap(), b"new bytes");
        assert_eq!(directory.entry_names().unwrap(), ["metadata"]);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::Write;

    fn verify_chain(root: &Path, configured: &Path) {
        let parent = root.join("parent");
        let directory = Directory::open_beneath(configured, Path::new("owned"), true)
            .unwrap()
            .unwrap();
        let moved = root.join("moved");
        assert!(fs::rename(&parent, &moved).is_err());
        let staged = OsStr::new("staged.jar");
        let published = OsStr::new("published.jar");
        let mut file = directory.create_file(staged).unwrap();
        file.write_all(b"held bytes").unwrap();
        drop(file);
        directory.publish(staged, &directory, published).unwrap();
        assert_eq!(
            fs::read(parent.join("actual/owned/published.jar")).unwrap(),
            b"held bytes"
        );
        directory.remove_regular(published).unwrap();
        assert!(!parent.join("actual/owned/published.jar").exists());
        assert!(!moved.exists());
        drop(directory);
        fs::rename(&parent, &moved).unwrap();
    }

    #[test]
    fn windows_directory_chain_pins_the_configured_junction_target() {
        let root = tempfile::tempdir().unwrap();
        let actual = root.path().join("parent/actual");
        fs::create_dir_all(&actual).unwrap();
        let alias = root.path().join("configured");
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&alias)
            .arg(&actual)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");

        let error =
            Directory::open_beneath(root.path(), Path::new("configured"), false).unwrap_err();
        assert!(error.to_string().contains("redirected"), "{error}");
        verify_chain(root.path(), &alias);
        fs::remove_dir(&alias).unwrap();
    }

    #[test]
    fn windows_handle_publication_moves_between_held_directories_without_clobbering() {
        let temp = tempfile::tempdir().unwrap();
        let root = Directory::open(temp.path()).unwrap();
        let source = root.create_child(OsStr::new("source")).unwrap();
        let target = root.create_child(OsStr::new("target")).unwrap();
        let name = OsStr::new("file.jar");
        source
            .create_file(name)
            .unwrap()
            .write_all(b"staged")
            .unwrap();
        target
            .create_file(name)
            .unwrap()
            .write_all(b"existing")
            .unwrap();
        assert_eq!(
            source.publish(name, &target, name).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(target.path().join(name)).unwrap(), b"existing");
        target.remove_regular(name).unwrap();
        source.publish(name, &target, name).unwrap();
        assert_eq!(fs::read(target.path().join(name)).unwrap(), b"staged");
        assert!(!source.path().join(name).exists());

        let child_name = OsStr::new("generation");
        let generation = source.create_private_child(child_name).unwrap();
        let identity = generation.identity().unwrap();
        let moved = source
            .move_child_to(generation, &target, child_name)
            .unwrap();
        assert_eq!(moved.identity().unwrap(), identity);
        assert!(!source.path().join(child_name).exists());
    }

    #[test]
    fn windows_handle_replace_and_cleanup_preserve_a_linked_predecessor() {
        let temp = tempfile::tempdir().unwrap();
        let root = Directory::open(temp.path()).unwrap();
        let work = root.create_private_child(OsStr::new("work")).unwrap();
        let original = OsStr::new("asset");
        let witness = OsStr::new("witness");
        work.write_bytes(original, b"previous bytes").unwrap();
        work.link_file(original, &root, witness).unwrap();
        let identity = root.entry_identity(witness).unwrap();
        assert_eq!(work.entry_identity(original).unwrap(), identity);
        work.write_bytes(original, b"new bytes").unwrap();
        assert_ne!(work.entry_identity(original).unwrap(), identity);
        assert_eq!(fs::read(work.path().join(original)).unwrap(), b"new bytes");
        assert_eq!(work.entry_names().unwrap(), [original]);
        root.remove_child_tree(work).unwrap();
        assert!(!root.path().join("work").exists());
        assert_eq!(
            fs::read(root.path().join(witness)).unwrap(),
            b"previous bytes"
        );
    }

    #[test]
    fn windows_verified_delete_blocks_renaming_the_open_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = Directory::open(temp.path()).unwrap();
        let name = OsStr::new("candidate");
        let path = temp.path().join(name);
        let moved = temp.path().join("moved");
        fs::write(&path, b"owned bytes").unwrap();
        let error = root.remove_verified_file(name, |_| Err(io::Error::other("unconfirmed")));
        assert!(error.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"owned bytes");
        root.remove_verified_file(name, |mut file| {
            use std::io::Read;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            assert_eq!(bytes, b"owned bytes");
            assert!(fs::rename(&path, &moved).is_err());
            Ok(())
        })
        .unwrap();
        assert!(!path.exists());
        assert!(!moved.exists());
    }

    #[test]
    fn windows_archive_symlink_never_replaces_an_existing_entry() {
        let temp = tempfile::tempdir().unwrap();
        let root = Directory::open(temp.path()).unwrap();
        let name = OsStr::new("occupied");
        root.write_bytes(name, b"keep these bytes").unwrap();

        let error = root.create_symlink(Path::new("target"), name).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            fs::read(temp.path().join(name)).unwrap(),
            b"keep these bytes"
        );
        assert_eq!(root.entry_names().unwrap(), [name]);
    }

    #[test]
    fn windows_nt_child_and_anchor_directories_enumerate_and_rewrite_catalogues() {
        use crate::utils::object_store::{
            catalog::{DatabaseOwner, RootCatalog},
            ObjectStore,
        };

        let temp = tempfile::tempdir().unwrap();
        let store_path = temp.path().join(".sonata/libraries");
        let store = ObjectStore::new(store_path.clone());

        let first_owner = DatabaseOwner {
            identity: "0123456789abcdef0123456789abcdef".into(),
            path: temp.path().canonicalize().unwrap().join("first.db"),
        };
        let second_owner = DatabaseOwner {
            identity: "fedcba9876543210fedcba9876543210".into(),
            path: temp.path().canonicalize().unwrap().join("second.db"),
        };

        {
            let access = store.try_access().unwrap();
            assert!(!RootCatalog::covers_at(access.directory(), Some(&first_owner)).unwrap());
            assert_eq!(
                access.directory().entry_names().unwrap(),
                [".sonata-access.lock"]
            );
        }
        {
            let maintenance = store.try_maintenance().unwrap();
            RootCatalog::attach(&maintenance, Some(first_owner.clone())).unwrap();
            assert_eq!(
                RootCatalog::owners(&maintenance).unwrap(),
                vec![first_owner.clone()]
            );
            RootCatalog::attach(&maintenance, Some(second_owner.clone())).unwrap();
            assert_eq!(
                RootCatalog::owners(&maintenance).unwrap(),
                vec![first_owner.clone(), second_owner.clone()]
            );
            let mut names = maintenance.directory().entry_names().unwrap();
            names.sort();
            assert_eq!(names, [".sonata-access.lock", ".sonata-roots.json"]);
        }
        {
            let access = store.try_access().unwrap();
            assert!(RootCatalog::covers_at(access.directory(), Some(&first_owner)).unwrap());
            assert!(RootCatalog::covers_at(access.directory(), Some(&second_owner)).unwrap());
        }
    }

    #[test]
    #[ignore = "requires Developer Mode or the Windows Create symbolic links privilege on NTFS"]
    fn windows_archive_symlink_uses_the_open_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = Directory::open(temp.path()).unwrap();
        let child = root.create_child(OsStr::new("archive")).unwrap();
        let link = OsStr::new("link");
        root.write_bytes(OsStr::new("target"), b"archive bytes")
            .unwrap();

        child.create_symlink(Path::new("../target"), link).unwrap();
        assert_eq!(fs::read(child.path().join(link)).unwrap(), b"archive bytes");
        root.remove_child_tree(child).unwrap();
        assert!(root.open_optional(Path::new("archive")).unwrap().is_none());
        assert_eq!(
            fs::read(root.path().join("target")).unwrap(),
            b"archive bytes"
        );
    }

    #[test]
    #[ignore = "requires a disposable writable UNC/SMB test share"]
    fn windows_directory_chain_pins_a_unc_root() {
        use std::path::{Component, Prefix};

        let unc = std::env::var_os("SONATA_NATIVE_UNC_ROOT").expect("set SONATA_NATIVE_UNC_ROOT");
        let unc = Path::new(&unc);
        assert!(matches!(
            unc.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
        ));
        let root = tempfile::tempdir_in(unc).unwrap();
        let actual = root.path().join("parent/actual");
        fs::create_dir_all(&actual).unwrap();
        verify_chain(root.path(), &actual);
    }
}
