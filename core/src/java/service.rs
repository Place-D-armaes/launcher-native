use std::{collections::HashSet, path::PathBuf, sync::Arc};

use async_std::sync::Mutex;

use crate::{
    bus::EventBus,
    data::{db::Database, state},
    java::{
        discovery::{self, DiscoveryContext},
        error::JavaResult,
        model::{JavaEvent, JavaRuntime, NewJavaRuntime},
        registry::JavaRegistry,
        storage::{DbJavaStore, JavaStore},
    },
};

pub const DEFAULT_JAVAREG_CACHE_SIZE: usize = 100;

pub struct JavaService {
    db: Arc<Database>,
    registry: Arc<JavaRegistry>,
    bus: EventBus,
    own_runtimes: PathBuf,
    pub managed: Arc<super::managed::ManagedJavaService>,
    /// Held for the whole search. Auto-selection waits on it too, so an
    /// instance installed during the first-run search sees its results.
    discovery: Mutex<()>,
    paths_initialized: Mutex<bool>,
    tasks: crate::utils::jobs::supervisor::Tasks,
}

impl JavaService {
    pub(crate) fn new(db: Arc<Database>, bus: EventBus, own_runtimes: PathBuf) -> Self {
        let operations = Arc::new(crate::data::registry::operation::OperationRegistry::new(
            bus.clone(),
        ));
        Self::with_operations(db, bus, own_runtimes, operations)
    }

    pub(crate) fn with_operations(
        db: Arc<Database>,
        bus: EventBus,
        own_runtimes: PathBuf,
        operations: Arc<crate::data::registry::operation::OperationRegistry>,
    ) -> Self {
        let store: Arc<dyn JavaStore> =
            Arc::new(DbJavaStore::at(Arc::clone(&db), own_runtimes.clone()));
        let tasks = operations.tasks.clone();

        Self {
            db: db.clone(),
            registry: Arc::new(JavaRegistry::new(store, DEFAULT_JAVAREG_CACHE_SIZE)),
            bus,
            managed: Arc::new(
                super::managed::ManagedJavaService::at(own_runtimes.clone(), db)
                    .with_operations(operations),
            ),
            own_runtimes,
            discovery: Mutex::new(()),
            paths_initialized: Mutex::new(false),
            tasks,
        }
    }

    /// Upgrades proven internal SQL paths, then attempts conservative published
    /// home/archive GC. External Java stays external; an incomplete roots gate
    /// defers collection rather than treating migration as ownership proof.
    pub async fn initialize(&self) -> JavaResult<()> {
        let _ticket = self.tasks.admit("initialize Java runtime paths", None)?;
        self.initialize_retained().await
    }

    async fn initialize_retained(&self) -> JavaResult<()> {
        let mut initialized = self.paths_initialized.lock().await;
        if !*initialized {
            super::managed::retention::attach(Some(self.db.clone()), self.own_runtimes.clone())
                .await
                .map_err(|error| crate::data::db::DbError::InvalidInput(error.diagnostic()))?;
            let report =
                super::storage::paths::migrate(self.db.clone(), self.own_runtimes.clone()).await?;
            tracing::debug!(
                converted = report.converted,
                unresolved = report.unresolved,
                "managed Java SQL path upgrade"
            );
            if crate::maintenance::automatic(&self.db).await? {
                if self.own_runtimes.join(".managed/operations").exists()
                    || self.own_runtimes.join(".managed/staging").exists()
                    || self.own_runtimes.join(".managed/bytes/staging").exists()
                {
                    if let Err(error) = self.managed.initialize().await {
                        tracing::debug!(error = %error.diagnostic(), "managed Java recovery before GC deferred");
                    }
                }
                match super::managed::gc::collect(
                    self.own_runtimes.clone(),
                    std::time::Duration::from_secs(7 * 24 * 60 * 60),
                )
                .await
                {
                    Ok((homes, archives)) => {
                        tracing::debug!(
                            homes,
                            archives,
                            "managed Java published retention completed"
                        )
                    }
                    Err(error) => {
                        tracing::debug!(error = %error.diagnostic(), "managed Java retention gate deferred")
                    }
                }
            }
            *initialized = true;
        }
        Ok(())
    }

    pub async fn validate_managed(
        &self,
        id: uuid::Uuid,
    ) -> super::managed::Result<Arc<JavaRuntime>> {
        self.managed
            .validate_with(
                id,
                Arc::new(ManagedRegistrar {
                    registry: self.registry.clone(),
                    bus: self.bus.clone(),
                }),
            )
            .await
    }

    pub(crate) async fn retain_runtime(
        &self,
        cancel: &crate::utils::cancellation::Cancellation,
    ) -> std::io::Result<super::managed::process::JavaUse> {
        super::managed::process::JavaRetention::new(self.db.clone(), self.own_runtimes.clone())
            .begin(cancel)
            .await
    }

    pub(crate) fn get_registry(&self) -> Arc<JavaRegistry> {
        Arc::clone(&self.registry)
    }

    pub async fn list_all(&self) -> JavaResult<Vec<Arc<JavaRuntime>>> {
        self.registry.list_all().await
    }

    pub async fn is_external_already_registerd(&self, exec_path: &PathBuf) -> JavaResult<bool> {
        Ok(self.registry.exists_by_exec_path(exec_path).await?)
    }

    pub async fn init_external(&self, new_java: NewJavaRuntime) -> JavaResult<Arc<JavaRuntime>> {
        let _ticket = self.tasks.admit("register external Java runtime", None)?;
        self.init_external_retained(new_java).await
    }

    pub(crate) async fn init_external_retained(
        &self,
        new_java: NewJavaRuntime,
    ) -> JavaResult<Arc<JavaRuntime>> {
        let res = self.registry.register(new_java).await;

        match res {
            Ok(rec) => {
                self.bus.publish(JavaEvent::ListChanged);
                Ok(rec)
            }
            Err(e) => Err(e),
        }
    }

    /// The first-run search: does nothing once it has completed on this
    /// install. Returns how many runtimes it registered.
    pub async fn ensure_discovered(&self) -> JavaResult<usize> {
        let _ticket = self
            .tasks
            .admit("discover Java runtimes on first run", None)?;
        self.ensure_discovered_retained().await
    }

    pub(crate) async fn ensure_discovered_retained(&self) -> JavaResult<usize> {
        self.initialize_retained().await?;
        let _guard = self.discovery.lock().await;

        self.registry.backfill_major().await?;

        if state::get_flag(&self.db, state::JAVA_DISCOVERY_DONE).await? {
            return Ok(0);
        }

        let added = self.discover_locked(false).await?;
        state::set_flag(&self.db, state::JAVA_DISCOVERY_DONE).await?;

        Ok(added)
    }

    /// Searches again whatever the flag says: the user asked for it.
    pub async fn rediscover(&self) -> JavaResult<usize> {
        let _ticket = self.tasks.admit("rediscover Java runtimes", None)?;
        self.rediscover_retained().await
    }

    pub(crate) async fn rediscover_retained(&self) -> JavaResult<usize> {
        self.initialize_retained().await?;
        let _guard = self.discovery.lock().await;
        self.discover_locked(true).await
    }

    /// Resolves once no search is running.
    pub async fn wait_discovery(&self) {
        drop(self.discovery.lock().await);
    }

    async fn discover_locked(&self, requested: bool) -> JavaResult<usize> {
        let java_use = self
            .retain_runtime(&crate::utils::cancellation::Cancellation::new())
            .await
            .map_err(super::error::JavaError::Io)?;
        let result = self.discover_retained(requested, &java_use).await;
        java_use.finish(true);
        result
    }

    async fn discover_retained(
        &self,
        requested: bool,
        java_use: &super::managed::process::JavaUse,
    ) -> JavaResult<usize> {
        let cx = DiscoveryContext::system(self.own_runtimes.clone());
        let retained = java_use.clone();
        let candidates = async_std::task::spawn_blocking(move || {
            let _retained = retained;
            discovery::candidates(&cx)
        })
        .await;

        let mut fresh = Vec::with_capacity(candidates.len());
        for path in candidates {
            if !self.registry.exists_by_exec_path(&path).await? {
                fresh.push(path);
            }
        }

        let found = discovery::probe_all_retained(fresh, java_use).await;

        // A JDK the user added by another path (a symlink, `/usr/bin/java`)
        // is the same runtime: skip it by its home.
        let known_homes: HashSet<String> = self
            .registry
            .list_all()
            .await?
            .iter()
            .map(|j| j.home_path.clone())
            .collect();

        let new: Vec<NewJavaRuntime> = found
            .into_iter()
            .filter(|d| {
                d.home_path
                    .as_ref()
                    .is_none_or(|h| !known_homes.contains(h.to_string_lossy().as_ref()))
            })
            .map(NewJavaRuntime::from)
            .collect();

        let added = self.registry.register_many(new).await?.len();

        tracing::info!(added, requested, "java discovery finished");

        if added > 0 {
            self.bus.publish(JavaEvent::ListChanged);
        }
        self.bus
            .publish(JavaEvent::DiscoveryFinished { added, requested });

        Ok(added)
    }
}

struct ManagedRegistrar {
    registry: Arc<JavaRegistry>,
    bus: EventBus,
}

#[async_trait::async_trait]
impl super::managed::registrar::RuntimeRegistrar for ManagedRegistrar {
    async fn runtime(&self, id: i64) -> super::managed::Result<Option<Arc<JavaRuntime>>> {
        // Preserve refreshed-query semantics rather than serving a stale cache.
        Ok(self
            .registry
            .list_all()
            .await
            .map_err(|error| {
                super::managed::ManagedJavaError::caused_by(
                    super::managed::ManagedJavaErrorKind::Registration,
                    error,
                )
            })?
            .into_iter()
            .find(|runtime| runtime.id == id))
    }

    async fn register_managed(
        &self,
        detected: super::utils::DetectedJavaRuntime,
    ) -> super::managed::Result<Arc<JavaRuntime>> {
        let exec = detected.exec_path.clone();
        let existing = self
            .registry
            .list_all()
            .await
            .map_err(|error| {
                super::managed::ManagedJavaError::caused_by(
                    super::managed::ManagedJavaErrorKind::Registration,
                    error,
                )
            })?
            .into_iter()
            .find(|runtime| std::path::Path::new(&runtime.exec_path) == exec);
        if let Some(runtime) = existing {
            return Ok(runtime);
        }
        let mut new = NewJavaRuntime::from(detected);
        new.source = super::model::JavaSource::Managed;
        self.registry.register(new).await.map_err(|error| {
            super::managed::ManagedJavaError::caused_by(
                super::managed::ManagedJavaErrorKind::Registration,
                error,
            )
        })
    }

    fn validation_committed(&self, _runtime: &JavaRuntime) {
        self.bus.publish(JavaEvent::ListChanged);
    }
}
