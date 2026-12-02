//! Root-aware upgrade of legacy placement paths. Only paths proven to belong to
//! the admitted library root become relative; external/relocated/invalid paths
//! stay untouched, and continue to defer collection. Never guess a former root.
use super::error::Result;
use crate::{
    data::db::{Database, DbError},
    utils::{
        files::{self, directory::Directory, identity::FileIdentity},
        object_store::{catalog::RootCatalog, ObjectStore},
    },
};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default, Debug)]
pub(super) struct Report {
    pub converted: usize,
    pub unresolved: usize,
}

pub(super) async fn migrate(db: Arc<Database>, configured: PathBuf) -> Result<Report> {
    async_std::task::spawn(async move {
        let maintenance = ObjectStore::new(configured.clone()).try_maintenance()?;
        let owner = db.retention_owner().await.map_err(DbError::from)?;
        if !RootCatalog::covers_at(maintenance.directory(), owner.as_ref())? {
            return Err(io::Error::other("uncatalogued library path migration").into());
        }
        let mut tx = db.pool.begin_with("BEGIN IMMEDIATE").await.map_err(DbError::from)?;
        let mut report = Report::default();
        let mut witnesses = HashMap::new();
        // Both tables participate in the retention gate. The old table remains
        // an upgrade snapshot; normal writes still target instance placements.
        let placements: Vec<(i64, i64, String)> = sqlx::query_as(
            "SELECT instance_id,position,path FROM instance_library_placements",
        ).fetch_all(&mut *tx).await.map_err(DbError::from)?;
        for (instance, position, path) in placements {
            match relative(maintenance.directory(), &configured, Path::new(&path), &mut witnesses) {
                Some(relative) if Path::new(&path).is_absolute() => {
                    sqlx::query("UPDATE instance_library_placements SET path=? WHERE instance_id=? AND position=?")
                        .bind(relative).bind(instance).bind(position)
                        .execute(&mut *tx).await.map_err(DbError::from)?;
                    report.converted += 1;
                }
                Some(_) => {},
                None => report.unresolved += 1,
            }
        }
        let legacy: Vec<(i64, String)> = sqlx::query_as("SELECT id,path FROM libraries")
            .fetch_all(&mut *tx).await.map_err(DbError::from)?;
        for (id, path) in legacy {
            match relative(maintenance.directory(), &configured, Path::new(&path), &mut witnesses) {
                Some(relative) if Path::new(&path).is_absolute() => {
                    sqlx::query("UPDATE libraries SET path=? WHERE id=?").bind(relative).bind(id)
                        .execute(&mut *tx).await.map_err(DbError::from)?;
                    report.converted += 1;
                }
                Some(_) => {},
                None => report.unresolved += 1,
            }
        }
        #[cfg(test)]
        tests::checkpoint(maintenance.root()).await;
        maintenance.directory().verify_location()?;
        for witness in witnesses.values() {
            witness.verify()?;
        }
        tx.commit().await.map_err(DbError::from)?;
        Ok(report)
    }).await
}

fn relative(
    root: &Arc<Directory>,
    configured: &Path,
    path: &Path,
    witnesses: &mut HashMap<String, EntryWitness>,
) -> Option<String> {
    let relative = if path.is_absolute() {
        path.strip_prefix(root.path())
            .or_else(|_| path.strip_prefix(configured))
            .ok()?
    } else {
        if path.to_str()?.contains('\\') {
            return None;
        }
        path
    };
    files::relative(relative).ok()?;
    let names: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<_>>()?;
    if names.iter().any(|name| name.contains('\\')) {
        return None;
    }
    let portable = names.join("/");
    if path.is_absolute() {
        if !witnesses.contains_key(&portable) {
            let witness = EntryWitness::observe(root, relative).ok()?;
            witnesses.insert(portable.clone(), witness);
        }
    } else {
        EntryWitness::observe(root, relative).ok()?;
    }
    Some(portable)
}

struct EntryWitness {
    parent: Arc<Directory>,
    name: OsString,
    file: Option<File>,
}

impl EntryWitness {
    fn observe(root: &Arc<Directory>, relative: &Path) -> io::Result<Self> {
        let mut parent = root.clone();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let name = part.as_os_str();
            if parts.peek().is_none() {
                let file = match parent.open_file(name) {
                    Ok(file) => Some(file),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error),
                };
                let witness = Self {
                    parent,
                    name: name.to_owned(),
                    file,
                };
                witness.verify()?;
                return Ok(witness);
            }
            if let Some(child) = parent.open_optional(Path::new(name))? {
                parent = child;
            } else {
                let witness = Self {
                    parent,
                    name: name.to_owned(),
                    file: None,
                };
                witness.verify()?;
                return Ok(witness);
            }
        }
        Err(io::ErrorKind::InvalidInput.into())
    }

    fn verify(&self) -> io::Result<()> {
        if let Some(file) = &self.file {
            return self
                .parent
                .verify_file(&self.name, FileIdentity::from_handle(file)?);
        }
        match self.parent.entry_identity(&self.name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::other("library path appeared during migration")),
        }
    }
}

#[cfg(test)]
mod tests;
