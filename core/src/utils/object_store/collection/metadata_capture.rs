use super::{Collection, MetadataEntry, CAPTURE, INTENTS};
use crate::utils::files::{self, directory::Directory, identity::FileIdentity};
use std::{ffi::OsStr, fs, io, path::Path, sync::Arc};

impl MetadataEntry<'_> {
    fn slot(self, parent: FileIdentity) -> String {
        let (kind, hash) = match self {
            Self::Alias(hash) => ("alias", hash),
            Self::Intent(hash) => ("intent", hash),
        };
        format!("{kind}-{hash}-{}", parent.storage_key().replace(':', "_"))
    }

    fn checkpoint(self) -> &'static str {
        match self {
            Self::Alias(_) => "alias-captured",
            Self::Intent(_) => "intent-captured",
        }
    }
}

impl Collection {
    pub(super) fn remove_metadata(
        &self,
        directory: &Directory,
        entry: MetadataEntry<'_>,
        verify: impl FnOnce(&fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        let name = entry.name();
        let name = OsStr::new(&name);
        let original = directory.open_file(name)?;
        let original_identity = FileIdentity::from_handle(&original)?;
        let intents = self.directory.open_relative(Path::new(INTENTS))?;
        let capture = match intents.open_optional(Path::new(CAPTURE))? {
            Some(capture) => capture,
            None => intents.create_private_child(OsStr::new(CAPTURE))?,
        };
        capture.require_private()?;
        let slot = entry.slot(directory.identity()?);
        let slot = OsStr::new(&slot);
        directory.move_file_exclusive(name, &capture, slot)?;
        self.checkpoint(entry.checkpoint());
        let result = (|| {
            let file = capture.open_file(slot)?;
            if FileIdentity::from_handle(&file)? != original_identity {
                return Err(io::Error::other("CAS metadata changed before capture"));
            }
            verify(&file)?;
            capture.verify_file(slot, original_identity)?;
            capture.unlink(slot)
        })();
        if let Err(error) = result {
            capture
                .move_file_exclusive(slot, directory, name)
                .map_err(|restore| {
                    io::Error::other(format!(
                        "could not restore unconfirmed CAS metadata: {restore} ({error})"
                    ))
                })?;
            return Err(error);
        }
        Ok(())
    }

    /// Restore a captured name before reading roots and constructing the next
    /// deletion plan. A conflict leaves the live and captured entries intact.
    pub(super) fn restore_metadata_captures(
        &self,
        intents: &Arc<Directory>,
        capture: &Directory,
    ) -> io::Result<()> {
        capture.require_private()?;
        for slot in capture.entry_names()? {
            let Some(text) = slot.to_str() else {
                continue;
            };
            let Some((kind, tail)) = text.split_once('-') else {
                continue; // Object captures have their own replay protocol.
            };
            let (hash, _) = tail
                .split_once('-')
                .ok_or_else(|| io::Error::other("unknown CAS metadata capture"))?;
            let (entry, directory) = match kind {
                "alias" if files::hash_valid(hash, 40) => (
                    MetadataEntry::Alias(hash),
                    self.directory.open_relative(Path::new("aliases/sha1"))?,
                ),
                "intent" if files::hash_valid(hash, 64) => {
                    (MetadataEntry::Intent(hash), intents.clone())
                }
                _ => return Err(io::Error::other("unknown CAS metadata capture")),
            };
            // Canonical spelling also binds replay to the original parent.
            if slot != entry.slot(directory.identity()?).as_str() {
                return Err(io::Error::other(
                    "CAS metadata capture parent or name changed",
                ));
            }
            capture.move_file_exclusive(&slot, &directory, OsStr::new(&entry.name()))?;
        }
        Ok(())
    }
}
