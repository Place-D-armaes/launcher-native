use super::{Directory, EntryKind, FileIdentity};
use crate::utils::files::digest::FileStamp;
use std::{ffi::OsStr, fs, io, sync::Arc};

impl Directory {
    pub(crate) fn move_child_to(
        &self,
        child: Arc<Self>,
        destination: &Arc<Self>,
        name: &OsStr,
    ) -> io::Result<Arc<Self>> {
        let source = self.verify_child(&child)?.to_owned();
        let witness = child.move_witness()?;
        drop(child);
        let identity = FileIdentity::from_handle(&witness)?;
        self.publish_directory(&source, identity, destination, name)?;
        match destination.child(name) {
            Ok(published) if published.identity()? == identity => Ok(published),
            _ => {
                #[cfg(unix)]
                destination
                    .move_file_exclusive(name, self, &source)
                    .map_err(|error| {
                        io::Error::other(format!(
                            "could not restore moved directory {name:?}: {error}"
                        ))
                    })?;
                Err(io::Error::other("moved directory changed"))
            }
        }
    }

    /// The caller establishes ownership before opening a tree for cleanup.
    /// Every mutation is made from an opened parent. Keep the owner's state
    /// and allow replay when an entry cannot be verified or removed.
    pub(crate) fn remove_child_tree(&self, child: Arc<Self>) -> io::Result<()> {
        self.remove_tree(child, None)
    }

    pub(crate) fn remove_marked_tree(
        &self,
        child: Arc<Self>,
        name: &OsStr,
        file: fs::File,
        stamp: FileStamp,
    ) -> io::Result<()> {
        self.remove_tree(child, Some((name, file, stamp)))
    }

    fn remove_tree(
        &self,
        child: Arc<Self>,
        marker: Option<(&OsStr, fs::File, FileStamp)>,
    ) -> io::Result<()> {
        let name = self.verify_child(&child)?;
        #[cfg(unix)]
        {
            if let Some((marker_name, file, stamp)) = &marker {
                verify_marker(&child, marker_name, file, stamp)?;
            }
            super::cleanup_capture::run(self, name, child.identity()?, |scope, payload| {
                let captured = scope.child(payload)?;
                scope.remove_tree_direct(
                    captured,
                    marker,
                    || super::cleanup_capture::prepared_to_remove_empty(scope),
                    || {
                        #[cfg(test)]
                        super::cleanup_capture::checkpoint(self, "empty");
                    },
                )
            })
        }
        #[cfg(not(unix))]
        {
            let _ = name;
            self.remove_tree_direct(child, marker, || Ok(()), || ())
        }
    }

    fn remove_tree_direct(
        &self,
        child: Arc<Self>,
        mut marker: Option<(&OsStr, fs::File, FileStamp)>,
        before_marker: impl FnOnce() -> io::Result<()>,
        after_marker: impl FnOnce(),
    ) -> io::Result<()> {
        self.verify_child(&child)?;
        child.recover_cleanup()?;
        let mut before_marker = Some(before_marker);
        let mut after_marker = Some(after_marker);
        let mut pending = vec![(child.raw_entry_names()?.into_iter(), child)];
        while let Some((_, owner_directory)) = pending.first() {
            if let Some((name, file, stamp)) = &marker {
                verify_marker(owner_directory, name, file, stamp)?;
            }
            let root = pending.len() == 1;
            let Some((entries, directory)) = pending.last_mut() else {
                break;
            };
            if let Some(name) = entries.next() {
                if root && marker.as_ref().is_some_and(|(entry, _, _)| *entry == name) {
                    continue;
                }
                match directory.entry_kind(&name)? {
                    EntryKind::Directory => {
                        let child = directory.child(&name)?;
                        child.recover_cleanup()?;
                        pending.push((child.raw_entry_names()?.into_iter(), child));
                    }
                    EntryKind::Regular => directory.remove_regular(&name)?,
                    EntryKind::Link => directory.remove_link(&name)?,
                }
                continue;
            }
            let Some((entries, empty)) = pending.pop() else {
                break;
            };
            drop(entries);
            if root {
                before_marker.take().expect("one cleanup root")()?;
                if let Some((name, owner, stamp)) = marker.take() {
                    let expected = FileIdentity::from_handle(&owner)?;
                    empty.remove_verified_file(name, |file| {
                        if FileIdentity::from_handle(file)? != expected
                            || FileStamp::from_metadata(&file.metadata()?) != stamp
                        {
                            return Err(io::Error::other("ownership marker changed"));
                        }
                        Ok(())
                    })?;
                }
                after_marker.take().expect("one cleanup root")();
            }
            let parent = pending.last().map_or(self, |(_, parent)| parent.as_ref());
            parent.remove_empty_child_direct(empty)?;
        }
        Ok(())
    }

    pub(crate) fn remove_regular(&self, name: &OsStr) -> io::Result<()> {
        self.remove_verified_file(name, |_| Ok(()))
    }

    pub(crate) fn remove_verified_file(
        &self,
        name: &OsStr,
        verify: impl FnOnce(&fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(windows)]
        {
            self.verify_location()?;
            super::windows::remove_verified_file(self, name, verify)
        }
        #[cfg(not(windows))]
        {
            let file = self.open_file(name)?;
            verify(&file)?;
            self.verify_file(name, FileIdentity::from_handle(&file)?)?;
            self.unlink(name)
        }
    }

    pub(crate) fn remove_captured_file(
        &self,
        name: &OsStr,
        verify: impl FnOnce(&fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            let file = self.open_file(name)?;
            let identity = FileIdentity::from_handle(&file)?;
            super::cleanup_capture::run(self, name, identity, |scope, payload| {
                let captured = scope.open_file(payload)?;
                if FileIdentity::from_handle(&captured)? != identity {
                    return Err(io::Error::other("file changed before cleanup"));
                }
                let stamp = FileStamp::from_metadata(&captured.metadata()?);
                verify(&captured)?;
                if FileStamp::from_metadata(&captured.metadata()?) != stamp {
                    return Err(io::Error::other("file changed during cleanup verification"));
                }
                scope.unlink(payload)
            })
        }
        #[cfg(not(unix))]
        self.remove_verified_file(name, verify)
    }

    pub(crate) fn remove_empty_child(&self, child: Arc<Self>) -> io::Result<()> {
        #[cfg(unix)]
        {
            let name = self.verify_child(&child)?;
            super::cleanup_capture::run(self, name, child.identity()?, |scope, payload| {
                let captured = scope.child(payload)?;
                captured.recover_cleanup()?;
                if !captured.entry_names()?.is_empty() {
                    return Err(io::ErrorKind::DirectoryNotEmpty.into());
                }
                scope.remove_tree_direct(
                    captured,
                    None,
                    || super::cleanup_capture::prepared_to_remove_empty(scope),
                    || (),
                )
            })
        }
        #[cfg(not(unix))]
        self.remove_empty_child_direct(child)
    }

    pub(super) fn remove_empty_child_direct(&self, child: Arc<Self>) -> io::Result<()> {
        let name = self.verify_child(&child)?.to_owned();
        let witness = child.move_witness()?;
        drop(child);
        self.verify_file(&name, FileIdentity::from_handle(&witness)?)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let name = super::component(&name)?;
            // Invoke unlinkat against the live parent and a single name.
            if unsafe { libc::unlinkat(self.handle.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            super::windows::remove_empty_child(self, &name, FileIdentity::from_handle(&witness)?)
        }
        #[cfg(not(any(unix, windows)))]
        fs::remove_dir(self.path().join(&name))
    }

    fn verify_child<'a>(&self, child: &'a Directory) -> io::Result<&'a OsStr> {
        let path = child.path();
        if path.parent() != Some(self.path()) {
            return Err(io::Error::other("cleanup target is not an opened child"));
        }
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        self.verify_file(name, child.identity()?)?;
        Ok(name)
    }

    fn remove_link(&self, name: &OsStr) -> io::Result<()> {
        self.verify_location()?;
        #[cfg(windows)]
        {
            super::windows::remove_link(self, name)
        }
        #[cfg(not(windows))]
        {
            let identity = self.entry_identity(name)?;
            if self.entry_kind(name)? != EntryKind::Link {
                return Err(io::Error::other("link changed during cleanup"));
            }
            self.verify_file(name, identity)?;
            self.unlink(name)
        }
    }
}

fn verify_marker(
    directory: &Directory,
    name: &OsStr,
    file: &fs::File,
    stamp: &FileStamp,
) -> io::Result<()> {
    directory.verify_file(name, FileIdentity::from_handle(file)?)?;
    if &FileStamp::from_metadata(&file.metadata()?) != stamp {
        return Err(io::Error::other("ownership marker changed"));
    }
    Ok(())
}
