use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    hash::Hash,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::instance::content::{
    error::Result,
    model::{ProjectKey, Provider},
};

use super::{
    modrinth::VersionResponse,
    types::{CatalogProject, CatalogRelease, Compatibility, ProjectMetadata},
};

const RELEASES_TTL: Duration = Duration::from_secs(600);
const METADATA_TTL: Duration = Duration::from_secs(900);
const MAX_RELEASE_ENTRIES: usize = 4096;
const MAX_EXACT_ENTRIES: usize = 4096;
const MAX_VERSION_ENTRIES: usize = 8192;
const MAX_METADATA_ENTRIES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReleaseCacheKey {
    project: ProjectKey,
    minecraft: String,
    loader: String,
}

impl ReleaseCacheKey {
    fn new(project: &ProjectKey, compatibility: &Compatibility) -> Self {
        Self {
            project: project.clone(),
            minecraft: compatibility.minecraft.clone(),
            loader: compatibility.loader.to_ascii_lowercase(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ExactCacheKey {
    provider: Provider,
    project_id: String,
    release_id: String,
    minecraft: String,
    loader: String,
}

impl ExactCacheKey {
    fn new(
        provider: Provider,
        project_id: &str,
        release_id: &str,
        compatibility: &Compatibility,
    ) -> Self {
        Self {
            provider,
            project_id: project_id.to_owned(),
            release_id: release_id.to_owned(),
            minecraft: compatibility.minecraft.clone(),
            loader: compatibility.loader.to_ascii_lowercase(),
        }
    }
}

#[derive(Clone)]
pub(super) enum CachedExactRelease {
    Found(CatalogRelease),
    Unavailable(String),
}

struct TimedMap<K, V> {
    entries: HashMap<K, (Instant, V)>,
    order: VecDeque<K>,
    capacity: usize,
    ttl: Duration,
}

impl<K: Clone + Eq + Hash, V: Clone> TimedMap<K, V> {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity,
            ttl,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let (stored_at, value) = self.entries.get(key)?;
        if stored_at.elapsed() >= self.ttl {
            self.entries.remove(key);
            return None;
        }
        Some(value.clone())
    }

    fn insert(&mut self, key: K, value: V) {
        let is_new = !self.entries.contains_key(&key);
        self.entries.insert(key.clone(), (Instant::now(), value));
        if is_new {
            self.order.push_back(key);
            while self.entries.len() > self.capacity {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if self
                    .entries
                    .get(&oldest)
                    .is_some_and(|(ts, _)| ts.elapsed() >= self.ttl)
                {
                    self.entries.remove(&oldest);
                } else {
                    self.entries.remove(&oldest);
                }
            }
        }
    }
}

pub(crate) struct CatalogCache {
    releases: Mutex<TimedMap<ReleaseCacheKey, Arc<Vec<CatalogRelease>>>>,
    inflight_releases: Arc<Mutex<HashMap<ReleaseCacheKey, async_broadcast::InactiveReceiver<()>>>>,
    exact_releases: Mutex<TimedMap<ExactCacheKey, CachedExactRelease>>,
    modrinth_versions: Mutex<TimedMap<String, Option<Arc<VersionResponse>>>>,
    metadata: Mutex<TimedMap<ProjectKey, ProjectMetadata>>,
}

impl Default for CatalogCache {
    fn default() -> Self {
        Self {
            releases: Mutex::new(TimedMap::new(MAX_RELEASE_ENTRIES, RELEASES_TTL)),
            inflight_releases: Arc::new(Mutex::new(HashMap::new())),
            exact_releases: Mutex::new(TimedMap::new(MAX_EXACT_ENTRIES, RELEASES_TTL)),
            modrinth_versions: Mutex::new(TimedMap::new(MAX_VERSION_ENTRIES, RELEASES_TTL)),
            metadata: Mutex::new(TimedMap::new(MAX_METADATA_ENTRIES, METADATA_TTL)),
        }
    }
}

struct InFlightGuard {
    map: Arc<Mutex<HashMap<ReleaseCacheKey, async_broadcast::InactiveReceiver<()>>>>,
    key: ReleaseCacheKey,
    _sender: async_broadcast::Sender<()>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

impl CatalogCache {
    /// Coalesces concurrent fetches for the same `(ProjectKey, Compatibility)`.
    /// If a leader task is cancelled or fails, waiting tasks wake up and retry cleanly.
    pub(super) async fn get_or_fetch_releases<F, Fut>(
        &self,
        project: &ProjectKey,
        compatibility: &Compatibility,
        mut fetch: F,
    ) -> Result<Arc<Vec<CatalogRelease>>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Vec<CatalogRelease>>>,
    {
        let key = ReleaseCacheKey::new(project, compatibility);
        loop {
            if let Some(cached) = self
                .releases
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
            {
                return Ok(cached);
            }

            let waiter_or_guard = {
                let mut inflight = self
                    .inflight_releases
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(inactive) = inflight.get(&key) {
                    Err(inactive.activate_cloned())
                } else {
                    let (mut tx, rx) = async_broadcast::broadcast(1);
                    tx.set_overflow(true);
                    inflight.insert(key.clone(), rx.deactivate());
                    Ok(InFlightGuard {
                        map: Arc::clone(&self.inflight_releases),
                        key: key.clone(),
                        _sender: tx,
                    })
                }
            };

            match waiter_or_guard {
                Err(mut rx) => {
                    let _ = rx.recv().await;
                }
                Ok(_guard) => {
                    let fetched = Arc::new(fetch().await?);
                    self.releases
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, Arc::clone(&fetched));
                    return Ok(fetched);
                }
            }
        }
    }

    pub(super) fn get_exact_release(
        &self,
        provider: Provider,
        project_id: &str,
        release_id: &str,
        compatibility: &Compatibility,
    ) -> Option<CachedExactRelease> {
        let key = ExactCacheKey::new(provider, project_id, release_id, compatibility);
        self.exact_releases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
    }

    pub(super) fn put_exact_release(
        &self,
        provider: Provider,
        project_id: &str,
        release_id: &str,
        compatibility: &Compatibility,
        value: CachedExactRelease,
    ) {
        let key = ExactCacheKey::new(provider, project_id, release_id, compatibility);
        self.exact_releases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, value);
    }

    pub(super) fn get_modrinth_version(&self, id: &str) -> Option<Option<Arc<VersionResponse>>> {
        let key = id.to_owned();
        self.modrinth_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
    }

    pub(super) fn put_modrinth_version(&self, id: String, value: Option<Arc<VersionResponse>>) {
        self.modrinth_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, value);
    }

    pub(super) fn get_metadata(&self, key: &ProjectKey) -> Option<ProjectMetadata> {
        self.metadata
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
    }

    pub(super) fn put_metadata(&self, metadata: ProjectMetadata) {
        self.metadata
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(metadata.key.clone(), metadata);
    }

    pub(super) fn put_metadata_from_search(&self, projects: &[CatalogProject]) {
        let mut guard = self.metadata.lock().unwrap_or_else(|e| e.into_inner());
        for project in projects {
            if project.variants.is_empty() {
                guard.insert(
                    project.key.clone(),
                    ProjectMetadata {
                        key: project.key.clone(),
                        title: project.title.clone(),
                        summary: project.summary.clone(),
                        author: project.author.clone(),
                        icon_url: project.icon_url.clone(),
                    },
                );
            } else {
                for variant in &project.variants {
                    guard.insert(
                        variant.key.clone(),
                        ProjectMetadata {
                            key: variant.key.clone(),
                            title: project.title.clone(),
                            summary: project.summary.clone(),
                            author: project.author.clone(),
                            icon_url: variant
                                .icon_url
                                .clone()
                                .or_else(|| project.icon_url.clone()),
                        },
                    );
                }
            }
        }
    }
}
