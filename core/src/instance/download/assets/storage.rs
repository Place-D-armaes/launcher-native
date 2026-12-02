use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use async_trait::async_trait;
use sqlx::{QueryBuilder, Sqlite};

use crate::{
    data::db::{Database, DbError},
    instance::download::{
        assets::AssetInfo,
        sync::{SyncBatch, SyncStore},
    },
    utils::{
        cancellation::Cancellation,
        files::{
            self,
            directory::{Directory, FileObservation},
        },
        object_store::{ObjectStore, OwnedImportBatch, StoreAccess},
    },
};

const INSERT_CHUNK: usize = 300;
const MAX_PARALLEL_WORKERS: usize = 16;

fn worker_budget(items: usize) -> usize {
    let cpus = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(1, MAX_PARALLEL_WORKERS);
    items.clamp(1, cpus)
}

pub struct DbAssetStore {
    db: Arc<Database>,
    objects: PathBuf,
    directory: Option<Arc<Directory>>,
    cancel: Cancellation,
}

struct VerifiedPlacements {
    objects: Arc<Directory>,
    _access: StoreAccess,
    files: HashMap<String, FileObservation>,
}

impl VerifiedPlacements {
    fn verify(&self, cancel: &Cancellation) -> io::Result<()> {
        self.objects.verify_location()?;
        let entries: Vec<(&String, &FileObservation)> = self.files.iter().collect();
        if entries.len() <= 64 {
            for (hash, observed) in entries {
                cancel.check()?;
                verify_one(&self.objects, hash, observed)?;
            }
            return Ok(());
        }
        let workers = worker_budget(entries.len());
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let first_error: Mutex<Option<io::Error>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    if failed.load(Ordering::Acquire) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some((hash, observed)) = entries.get(index) else {
                        return;
                    };
                    if let Err(error) = cancel
                        .check()
                        .map_err(io::Error::from)
                        .and_then(|()| verify_one(&self.objects, hash, observed))
                    {
                        failed.store(true, Ordering::Release);
                        let mut slot = first_error.lock().unwrap();
                        if slot.is_none() {
                            *slot = Some(error);
                        }
                        return;
                    }
                });
            }
        });
        if let Some(error) = first_error.into_inner().unwrap() {
            return Err(error);
        }
        Ok(())
    }
}

fn verify_one(objects: &Arc<Directory>, hash: &str, observed: &FileObservation) -> io::Result<()> {
    let shard = objects.open_relative(Path::new(&hash[..2]))?;
    let name = OsStr::new(hash);
    observed.verify(&shard, name, &shard.open_file(name)?)
}

impl DbAssetStore {
    #[cfg(test)]
    pub fn new(db: Arc<Database>, objects: PathBuf, cancel: Cancellation) -> Self {
        Self {
            db,
            objects,
            directory: None,
            cancel,
        }
    }

    pub(super) fn at(db: Arc<Database>, directory: Arc<Directory>, cancel: Cancellation) -> Self {
        Self {
            db,
            objects: directory.path().to_owned(),
            directory: Some(directory),
            cancel,
        }
    }

    async fn open_store(&self) -> Result<(Arc<Directory>, StoreAccess), DbError> {
        let objects = match &self.directory {
            Some(directory) => directory.clone(),
            None => {
                let objects = self.objects.clone();
                async_std::task::spawn_blocking(move || {
                    Directory::open_child_of(&objects, true)?
                        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
                })
                .await
                .map_err(bytes_error)?
            }
        };
        let cancel = self.cancel.clone();
        super::retention::attach(self.db.clone(), &objects, cancel.clone()).await?;
        let root = objects
            .open_relative(Path::new(".sonata-cas"))
            .map_err(bytes_error)?;
        let access = ObjectStore::at(root)
            .access(&cancel)
            .await
            .map_err(bytes_error)?;
        Ok((objects, access))
    }

    /// Minecraft's SHA-1 layout is a placement, not the authoritative byte store.
    /// Collection requires the complete owner/SQL/index/placement roots gate,
    /// never SQL rows or aliases alone. Callers do not retain a raw CAS path.
    async fn bytes(
        &self,
        items: Vec<AssetInfo>,
        require_all: bool,
    ) -> Result<VerifiedPlacements, DbError> {
        let (objects, access) = self.open_store().await?;
        let cancel = self.cancel.clone();
        async_std::task::spawn_blocking(move || {
            #[cfg(test)]
            tests::checkpoint(access.root(), "admitted");
            let found = materialize_many(&objects, &access, &items, require_all, &cancel)?;
            Ok(VerifiedPlacements {
                objects,
                _access: access,
                files: found,
            })
        })
        .await
        .map_err(bytes_error)
    }
}

fn materialize_many(
    objects: &Arc<Directory>,
    access: &StoreAccess,
    items: &[AssetInfo],
    require_all: bool,
    cancel: &Cancellation,
) -> io::Result<HashMap<String, FileObservation>> {
    if items.is_empty() {
        return Ok(HashMap::new());
    }
    if items.len() == 1 {
        let batch = access.begin_import_batch()?;
        let mut found = HashMap::with_capacity(1);
        cancel.check().map_err(io::Error::from)?;
        if let Some(observed) = materialize(objects, &batch, &items[0], cancel)? {
            found.insert(items[0].hash().clone(), observed);
            #[cfg(test)]
            tests::checkpoint(access.root(), "imported");
        } else if require_all {
            return Err(missing_or_corrupt(&items[0]));
        }
        return Ok(found);
    }

    let workers = worker_budget(items.len());
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<io::Error>> = Mutex::new(None);
    let shards: Mutex<Vec<Vec<(String, FileObservation)>>> =
        Mutex::new(Vec::with_capacity(workers));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let batch = match access.begin_import_batch() {
                    Ok(batch) => batch,
                    Err(error) => {
                        record_error(&failed, &first_error, error);
                        return;
                    }
                };
                let mut local = Vec::new();
                loop {
                    if failed.load(Ordering::Acquire) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(asset) = items.get(index) else {
                        break;
                    };
                    if let Err(error) = cancel.check().map_err(io::Error::from) {
                        record_error(&failed, &first_error, error);
                        return;
                    }
                    match materialize(objects, &batch, asset, cancel) {
                        Ok(Some(observed)) => {
                            local.push((asset.hash().clone(), observed));
                            #[cfg(test)]
                            tests::checkpoint(access.root(), "imported");
                        }
                        Ok(None) if require_all => {
                            record_error(&failed, &first_error, missing_or_corrupt(asset));
                            return;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            record_error(&failed, &first_error, error);
                            return;
                        }
                    }
                }
                shards.lock().unwrap().push(local);
            });
        }
    });

    if let Some(error) = first_error.into_inner().unwrap() {
        return Err(error);
    }
    let mut found = HashMap::with_capacity(items.len());
    for chunk in shards.into_inner().unwrap() {
        found.extend(chunk);
    }
    Ok(found)
}

fn record_error(failed: &AtomicBool, slot: &Mutex<Option<io::Error>>, error: io::Error) {
    failed.store(true, Ordering::Release);
    let mut guard = slot.lock().unwrap();
    if guard.is_none() {
        *guard = Some(error);
    }
}

fn missing_or_corrupt(asset: &AssetInfo) -> io::Error {
    io::Error::other(format!(
        "downloaded asset {} is missing or corrupt",
        asset.hash()
    ))
}

pub(super) fn bytes_error(error: io::Error) -> DbError {
    DbError::InvalidInput(format!("asset byte store: {error}"))
}

enum ImportValidation {
    Io(io::Error),
    Mismatch,
}

impl From<io::Error> for ImportValidation {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn observe_placement(
    shard: &Directory,
    hash: &str,
    cancel: &Cancellation,
) -> io::Result<Option<(File, FileObservation)>> {
    let name = OsStr::new(hash);
    let file = match shard.open_file(name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let observed = FileObservation::read(&file)?;
    let actual = files::sha1_open_file(&file, cancel)?;
    observed.verify(shard, name, &file)?;
    Ok(actual
        .eq_ignore_ascii_case(hash)
        .then_some((file, observed)))
}

fn materialize(
    objects: &Arc<Directory>,
    batch: &OwnedImportBatch,
    asset: &AssetInfo,
    cancel: &Cancellation,
) -> io::Result<Option<FileObservation>> {
    let access = batch.access();
    let shard_name = &asset.hash[..2];
    let name = OsStr::new(&asset.hash);
    let shard = objects.open_optional(Path::new(shard_name))?;
    if let Some(shard) = &shard {
        let placement = match shard.open_file(name) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let Some(file) = placement {
            let observed = FileObservation::read(&file)?;
            if let Some(object) = access.find_sha1(asset.hash(), cancel)? {
                let actual = files::sha1_open_file(&file, cancel)?;
                observed.verify(shard, name, &file)?;
                if actual.eq_ignore_ascii_case(asset.hash()) {
                    return Ok(Some(observed));
                }
                // Placement bytes were modified; repair from the verified CAS object.
                access.copy_object_into(&object, shard, name, cancel)?;
                return observe_placement(shard, asset.hash(), cancel)?
                    .map(|(_, observed)| observed)
                    .map(Some)
                    .ok_or_else(|| io::Error::other("published asset placement changed"));
            }
            // Not in CAS yet: hash and stage into CAS in a single read pass.
            match batch.import_open_checked(&file, cancel, |digests| {
                if !digests.sha1.eq_ignore_ascii_case(asset.hash()) {
                    return Err(ImportValidation::Mismatch);
                }
                Ok(())
            }) {
                Ok(_) => {
                    observed.verify(shard, name, &file)?;
                    return Ok(Some(observed));
                }
                Err(ImportValidation::Mismatch) => return Ok(None),
                Err(ImportValidation::Io(error)) => return Err(error),
            }
        }
    }
    let Some(object) = access.find_sha1(asset.hash(), cancel)? else {
        return Ok(None);
    };
    let shard = match shard {
        Some(shard) => shard,
        None => objects.create_child(OsStr::new(shard_name))?,
    };
    access.copy_object_into(&object, &shard, name, cancel)?;
    observe_placement(&shard, asset.hash(), cancel)?
        .map(|(_, observed)| observed)
        .map(Some)
        .ok_or_else(|| io::Error::other("published asset placement changed"))
}

struct Permit {
    release: async_channel::Sender<()>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let _ = self.release.try_send(());
    }
}

struct AssetSyncBatch {
    db: Arc<Database>,
    objects: Arc<Directory>,
    batch: Arc<OwnedImportBatch>,
    cancel: Cancellation,
    permits_rx: async_channel::Receiver<()>,
    permits_tx: async_channel::Sender<()>,
    verified: Arc<Mutex<HashMap<String, FileObservation>>>,
}

impl AssetSyncBatch {
    fn new(
        db: Arc<Database>,
        objects: Arc<Directory>,
        batch: OwnedImportBatch,
        cancel: Cancellation,
    ) -> Self {
        let concurrency = worker_budget(MAX_PARALLEL_WORKERS);
        let (permits_tx, permits_rx) = async_channel::bounded(concurrency);
        for _ in 0..concurrency {
            let _ = permits_tx.try_send(());
        }
        Self {
            db,
            objects,
            batch: Arc::new(batch),
            cancel,
            permits_rx,
            permits_tx,
            verified: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl SyncBatch<AssetInfo> for AssetSyncBatch {
    async fn on_downloaded(&self, item: &AssetInfo) -> Result<(), DbError> {
        self.cancel
            .run(self.permits_rx.recv())
            .await
            .map_err(|cancelled| bytes_error(cancelled.into()))?
            .map_err(|_| bytes_error(io::Error::other("asset import pool closed")))?;
        let permit = Permit {
            release: self.permits_tx.clone(),
        };
        let objects = self.objects.clone();
        let batch = self.batch.clone();
        let cancel = self.cancel.clone();
        let asset = item.clone();
        let verified = self.verified.clone();
        async_std::task::spawn_blocking(move || {
            let _permit = permit;
            let observed = materialize(&objects, &batch, &asset, &cancel)?
                .ok_or_else(|| missing_or_corrupt(&asset))?;
            verified
                .lock()
                .unwrap()
                .insert(asset.hash().clone(), observed);
            Ok::<(), io::Error>(())
        })
        .await
        .map_err(bytes_error)
    }

    async fn finish(&self, items: &[AssetInfo]) -> Result<(), DbError> {
        let mut files = std::mem::take(&mut *self.verified.lock().unwrap());
        let remaining: Vec<AssetInfo> = items
            .iter()
            .filter(|asset| !files.contains_key(asset.hash()))
            .cloned()
            .collect();
        if !remaining.is_empty() {
            let objects = self.objects.clone();
            let access = self.batch.access().clone();
            let cancel = self.cancel.clone();
            let extra = async_std::task::spawn_blocking(move || {
                materialize_many(&objects, &access, &remaining, true, &cancel)
            })
            .await
            .map_err(bytes_error)?;
            files.extend(extra);
        }
        let placements = VerifiedPlacements {
            objects: self.objects.clone(),
            _access: self.batch.access().clone(),
            files,
        };
        commit_registered(&self.db, items, placements, &self.cancel).await
    }
}

async fn commit_registered(
    db: &Database,
    items: &[AssetInfo],
    placements: VerifiedPlacements,
    cancel: &Cancellation,
) -> Result<(), DbError> {
    let mut transaction = db.pool.begin().await?;
    for chunk in items.chunks(INSERT_CHUNK) {
        let mut qb: QueryBuilder<Sqlite> =
            QueryBuilder::new("INSERT INTO assets (name, hash, url) ");

        qb.push_values(chunk, |mut row, asset| {
            row.push_bind(asset.name().clone())
                .push_bind(asset.hash().clone())
                .push_bind(asset.url().clone());
        });

        qb.push(" ON CONFLICT(hash) DO NOTHING");

        qb.build().execute(&mut *transaction).await?;
    }
    let cancel = cancel.clone();
    async_std::task::spawn_blocking(move || placements.verify(&cancel))
        .await
        .map_err(bytes_error)?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests;

#[async_trait]
impl SyncStore<AssetInfo> for DbAssetStore {
    async fn cached(&self, wanted: &[AssetInfo]) -> Result<HashSet<String>, DbError> {
        Ok(self
            .bytes(wanted.to_vec(), false)
            .await?
            .files
            .into_keys()
            .collect())
    }

    async fn begin_batch(&self) -> Result<Option<Arc<dyn SyncBatch<AssetInfo>>>, DbError> {
        let (objects, access) = self.open_store().await?;
        let batch = async_std::task::spawn_blocking(move || access.begin_import_batch())
            .await
            .map_err(bytes_error)?;
        Ok(Some(Arc::new(AssetSyncBatch::new(
            self.db.clone(),
            objects,
            batch,
            self.cancel.clone(),
        ))))
    }

    async fn register(&self, items: &[AssetInfo]) -> Result<(), DbError> {
        let placements = self.bytes(items.to_vec(), true).await?;
        commit_registered(&self.db, items, placements, &self.cancel).await
    }
}
