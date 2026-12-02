use std::{ffi::OsStr, fs::File, io, sync::Arc};

use crate::utils::files::{digest::FileStamp, directory::Directory, identity::FileIdentity};

/// Retain the file whose bytes justified a binding until SQL completion.
pub(super) struct FileEvidence {
    directory: Arc<Directory>,
    name: String,
    file: File,
    stamp: FileStamp,
}

impl FileEvidence {
    pub(super) fn new(
        directory: Arc<Directory>,
        name: String,
        file: File,
        stamp: FileStamp,
    ) -> io::Result<Self> {
        let evidence = Self {
            directory,
            name,
            file,
            stamp,
        };
        evidence.verify()?;
        Ok(evidence)
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        self.directory.verify_file(
            OsStr::new(&self.name),
            FileIdentity::from_handle(&self.file)?,
        )?;
        if self.stamp != FileStamp::from_metadata(&self.file.metadata()?) {
            return Err(io::Error::other(format!(
                "content file changed: {}",
                self.name
            )));
        }
        Ok(())
    }
}
