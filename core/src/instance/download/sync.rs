use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use async_std::task::{self, JoinHandle};
use async_trait::async_trait;
use futures::{stream::FuturesUnordered, StreamExt};
use thiserror::Error;

use crate::{
    data::{
        db::DbError,
        registry::operation::{
            handle::OperationHandle,
            message::{
                stage::OperationStage,
                target::{FileStatus, ProcessTarget},
            },
        },
    },
    utils::{
        cancellation::{Cancellation, Cancelled},
        download::{
            buffer::BufferPool, destination::Destination, error::DownloadError, Download,
            Downloadable,
        },
    },
};

pub const DEFAULT_CONCURRENT_TASKS_COUNT: usize = 100;
pub const DEFAULT_BUFFERS_SIZE: usize = 16 * 1024; // 16 KiB each

pub const MAX_ATTEMPTS: usize = 3;

pub const RETRY_BACKOFF: Duration = Duration::from_millis(500);

#[derive(Debug, Error)]
pub enum SyncError {
    #[error(transparent)]
    Cancelled(#[from] Cancelled),

    #[error(transparent)]
    Store(#[from] DbError),

    #[error("{failed} of {total} downloads failed; first error: {first}")]
    DownloadsFailed {
        failed: usize,
        total: usize,
        #[source]
        first: DownloadError,
    },
}

#[async_trait]
pub trait SyncBatch<T>: Send + Sync {
    /// Imports a freshly downloaded item into the store before progress
    /// advances, allowing CAS hashing/staging to overlap with network I/O.
    async fn on_downloaded(&self, item: &T) -> Result<(), DbError>;

    /// Commits all downloaded items to the backing database.
    async fn finish(&self, items: &[T]) -> Result<(), DbError>;
}

#[async_trait]
pub trait SyncStore<T>: Send + Sync {
    async fn cached(&self, wanted: &[T]) -> Result<HashSet<String>, DbError>;
    async fn register(&self, items: &[T]) -> Result<(), DbError>;

    /// Optional per-sync batch session for overlapping CAS imports with
    /// concurrent downloads.
    async fn begin_batch(&self) -> Result<Option<Arc<dyn SyncBatch<T>>>, DbError> {
        Ok(None)
    }
}

#[derive(Debug)]
pub struct SyncOutcome<T> {
    pub cached: Vec<T>,
    pub downloaded: Vec<T>,
}

impl<T> SyncOutcome<T> {
    pub fn all(&self) -> impl Iterator<Item = &T> {
        self.cached.iter().chain(self.downloaded.iter())
    }
}

pub struct Syncer {
    concurrency: usize,
    buffers: Arc<BufferPool>,
    https_only: bool,
}

impl Default for Syncer {
    fn default() -> Self {
        Self::new(DEFAULT_CONCURRENT_TASKS_COUNT, DEFAULT_BUFFERS_SIZE)
            .expect("default download buffer count and size are positive")
    }
}

impl Syncer {
    pub fn new(concurrency: usize, buffer_size: usize) -> std::io::Result<Self> {
        Ok(Self {
            concurrency,
            buffers: Arc::new(BufferPool::new(concurrency, buffer_size)?),
            https_only: crate::utils::download::https_only(),
        })
    }

    pub(crate) fn with_https_only(mut self, https_only: bool) -> Self {
        self.https_only = https_only;
        self
    }

    pub async fn run<T, F>(
        &self,
        wanted: Vec<T>,
        save_path: F,
        store: &dyn SyncStore<T>,
        op: &OperationHandle,
        stage: OperationStage,
    ) -> Result<SyncOutcome<T>, SyncError>
    where
        T: Downloadable + Clone + Send + Sync + 'static,
        F: Fn(&T) -> PathBuf,
    {
        self.run_with_cancellation(
            wanted,
            |item| save_path(item).into(),
            store,
            op,
            stage,
            &Cancellation::new(),
        )
        .await
    }

    pub(crate) async fn run_with_cancellation<T, F>(
        &self,
        wanted: Vec<T>,
        save_path: F,
        store: &dyn SyncStore<T>,
        op: &OperationHandle,
        stage: OperationStage,
        cancel: &Cancellation,
    ) -> Result<SyncOutcome<T>, SyncError>
    where
        T: Downloadable + Clone + Send + Sync + 'static,
        F: Fn(&T) -> Destination,
    {
        cancel.check()?;
        let wanted = dedup_by_destination(wanted);
        let total = wanted.len();

        let known = store.cached(&wanted).await;
        cancel.check()?;
        let known = known?;
        let (cached, missing): (Vec<T>, Vec<T>) = wanted
            .into_iter()
            .partition(|item| known.contains(&item.cache_key()));

        let cached_count = cached.len();

        op.update_stage(stage.clone(), cached_count, total, None);

        let mut downloaded: Vec<T> = Vec::with_capacity(missing.len());
        let mut failures: Vec<DownloadError> = Vec::new();
        let mut store_error: Option<DbError> = None;
        let batch = if !missing.is_empty() {
            store.begin_batch().await?
        } else {
            None
        };

        let mut queue: VecDeque<_> = missing
            .into_iter()
            .map(|item| (item, 0, Duration::ZERO))
            .collect();
        let mut futures = FuturesUnordered::new();

        loop {
            while !cancel.is_cancelled()
                && store_error.is_none()
                && futures.len() < self.concurrency
            {
                let Some((item, attempt, delay)) = queue.pop_front() else {
                    break;
                };

                futures.push(self.spawn_attempt(
                    save_path(&item),
                    item,
                    attempt,
                    delay,
                    cancel.clone(),
                    batch.clone(),
                ));
            }

            let Some((item, attempt, outcome)) = futures.next().await else {
                break;
            };

            match outcome {
                AttemptOutcome::Ok => {
                    let name = item.get_name().clone();
                    downloaded.push(item);

                    op.update_stage(
                        stage.clone(),
                        cached_count + downloaded.len(),
                        total,
                        Some(ProcessTarget::file(name, FileStatus::Downloaded)),
                    );
                }
                AttemptOutcome::Store(err) => {
                    if store_error.is_none() {
                        store_error = Some(err);
                    }
                }
                AttemptOutcome::Download(e) => {
                    let done = attempt + 1;

                    if e.is_transient() && done < MAX_ATTEMPTS {
                        tracing::warn!(
                            name = %item.get_name(),
                            attempt = done,
                            error = %e,
                            "download failed, retrying"
                        );

                        let delay = e.retry_delay(RETRY_BACKOFF * 2u32.pow(attempt as u32));
                        queue.push_back((item, done, delay));
                        continue;
                    }

                    tracing::warn!(name = %item.get_name(), attempts = done, error = %e, "download failed");
                    failures.push(e);
                }
            }
        }

        if let Some(error) = store_error {
            drop(batch);
            cancel.check()?;
            return Err(SyncError::Store(error));
        }

        if !downloaded.is_empty() {
            if let Some(batch) = &batch {
                batch.finish(&downloaded).await?;
            } else {
                store.register(&downloaded).await?;
            }
        }
        drop(batch);

        cancel.check()?;
        let failed = failures.len();

        if let Some(first) = failures.into_iter().next() {
            return Err(SyncError::DownloadsFailed {
                failed,
                total,
                first,
            });
        }

        Ok(SyncOutcome { cached, downloaded })
    }

    fn spawn_attempt<T>(
        &self,
        save_path: Destination,
        item: T,
        attempt: usize,
        delay: Duration,
        cancel: Cancellation,
        batch: Option<Arc<dyn SyncBatch<T>>>,
    ) -> JoinHandle<(T, usize, AttemptOutcome)>
    where
        T: Downloadable + Clone + Send + Sync + 'static,
    {
        let fallback = item.clone();
        let download = Download::to(save_path, item, Arc::clone(&self.buffers))
            .with_https_only(self.https_only);

        task::spawn(async move {
            if !delay.is_zero() {
                if let Err(cancelled) = cancel.run(task::sleep(delay)).await {
                    return (
                        fallback,
                        attempt,
                        AttemptOutcome::Download(cancelled.into()),
                    );
                }
            }

            match download.download_with_cancellation(&cancel).await {
                Ok(item) => {
                    if let Some(batch) = batch {
                        if let Err(err) = batch.on_downloaded(&item).await {
                            return (item, attempt, AttemptOutcome::Store(err));
                        }
                    }
                    (item, attempt, AttemptOutcome::Ok)
                }
                Err(e) => (fallback, attempt, AttemptOutcome::Download(e)),
            }
        })
    }
}

enum AttemptOutcome {
    Ok,
    Download(DownloadError),
    Store(DbError),
}

#[cfg(test)]
mod tests;

fn dedup_by_destination<T: Downloadable>(items: Vec<T>) -> Vec<T> {
    let mut seen: HashSet<String> = HashSet::new();

    items
        .into_iter()
        .filter(|item| seen.insert(item.cache_key()))
        .collect()
}
