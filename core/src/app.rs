use std::{sync::Arc, time::Duration};

use async_std::task;
use thiserror::Error;

use crate::{
    account::{
        service::AccountService,
        vault::{CredentialVault, KeyringVault},
    },
    build::{
        service::BuildService,
        verify::{
            Ed25519Verifier, ManifestVerification, ManifestVerifier, Unverified, VerifierRefused,
        },
    },
    bus::EventBus,
    data::{
        config::{Config, DEFAULT_EVENTBUS_CAPACITY},
        db::{Database, DbError},
        layout::{LauncherPaths, LauncherPathsError},
        ownership::LayoutLease,
        registry::operation::OperationRegistry,
    },
    instance::{
        options::service::OptionsService, service::InstanceService,
        settings::service::SettingsService,
    },
    java::{
        error::JavaResult,
        model::{JavaRuntime, NewJavaRuntime},
        service::JavaService,
    },
    modloader::catalog::ModloaderCatalog,
    utils::download::sweep::sweep_partials,
    version::catalog::VersionCatalog,
};

/// Store key the OS credential entries for account refresh credentials are made
/// under. It names the launcher, not an account or a credential.
const ACCOUNT_CREDENTIAL_SERVICE: &str = "sonata.launcher.account";

struct LauncherServices {
    content: Arc<crate::instance::content::service::InstanceContentService>,
    java: Arc<JavaService>,
    versions: Arc<VersionCatalog>,
    instances: Arc<InstanceService>,
    modloaders: Arc<crate::modloader::catalog::ModloaderCatalog>,
    options: Arc<OptionsService>,
    accounts: Arc<AccountService>,
    builds: Arc<BuildService>,
}

pub struct GlobalState {
    pub(crate) db: Arc<Database>,
    pub bus: EventBus,
    pub config: Config,
    pub paths: Arc<LauncherPaths>,
    pub(crate) operations: Arc<OperationRegistry>,
    pub(crate) cleanup_lock: Arc<async_std::sync::Mutex<()>>,
    services: LauncherServices,
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error("failed to initialize runtime retention: {0}")]
    RuntimeRetention(#[from] crate::instance::init::error::InitError),

    #[error(transparent)]
    Content(#[from] crate::instance::content::error::ContentInitError),

    #[error("failed to initialize launcher paths: {0}")]
    Paths(#[from] LauncherPathsError),

    #[error("failed to initialize database: {0}")]
    Database(#[from] DbError),

    #[error("failed to initialize Java service: {0}")]
    Java(#[from] crate::java::error::JavaError),

    #[error("failed to configure manifest verification: {0}")]
    ManifestVerification(#[from] crate::build::verify::VerifyError),
}

struct BootstrapReceiver(async_channel::Receiver<Result<GlobalState, AppError>>);

impl Drop for BootstrapReceiver {
    fn drop(&mut self) {
        self.0.close();
        while let Ok(result) = self.0.try_recv() {
            if let Ok(state) = result {
                task::spawn(async move {
                    state.shutdown().await;
                });
            }
        }
    }
}

impl GlobalState {
    /// Atomic active/completed read-only view. Subscribe first, then reconcile;
    /// repeat after overflow. Session IDs are not durable installation IDs.
    pub fn operations(&self) -> crate::operations::OperationReconciliation {
        self.operations.reconcile()
    }
    pub fn content(&self) -> Arc<crate::instance::content::service::InstanceContentService> {
        self.services.content.clone()
    }

    pub async fn new(config: Config) -> Result<Self, AppError> {
        // Startup owns every mutation and its recovery guards through completion
        // even if the host stops awaiting the bootstrap result. If the caller
        // drops this future before bootstrap returns, shut down the newly
        // created state so background workers release LayoutLease cleanly.
        let (tx, rx) = async_channel::bounded(1);
        let rx = BootstrapReceiver(rx);
        task::spawn(async move {
            let result = Self::bootstrap(config).await;
            if let Err(err) = tx.send(result).await {
                if let Ok(state) = err.into_inner() {
                    state.shutdown().await;
                }
            }
        });
        rx.0.recv()
            .await
            .expect("bootstrap task exited without sending result")
    }

    async fn bootstrap(config: Config) -> Result<Self, AppError> {
        let paths = Arc::new(LauncherPaths::resolve(&config).await?);
        let lease = Arc::new(LayoutLease::acquire(&paths)?);

        let db = match config.database_url.as_deref() {
            Some(url) => Arc::new(Database::init_owned(url, &paths, lease.clone()).await?),
            None => {
                Arc::new(Database::init_owned_path(paths.cache_db(), &paths, lease.clone()).await?)
            }
        };
        crate::instance::init::retention::initialize(db.clone(), paths.clone()).await?;
        crate::instance::download::assets::AssetsData::initialize(
            db.clone(),
            paths.assets().clone(),
        )
        .await?;

        let bus = EventBus::new(DEFAULT_EVENTBUS_CAPACITY);
        let operations = Arc::new(OperationRegistry::new(bus.clone()));

        let java_service = Arc::new(JavaService::with_operations(
            Arc::clone(&db),
            bus.clone(),
            paths.java_runtimes().clone(),
            operations.clone(),
        ));
        let java_registry = java_service.get_registry();
        java_service.initialize().await?;

        let settings = Arc::new(SettingsService::new(Arc::clone(&db)));

        // The credential store is chosen, never probed: `vault_status()` is the
        // host's call, and bootstrap must not fail because a keyring is away.
        // The identity service is likewise only wired in: core never asks a
        // provider anything until a host calls `access()` for a token it cannot
        // still use.
        let vault: Arc<dyn CredentialVault> = config
            .credential_vault
            .clone()
            .unwrap_or_else(|| Arc::new(KeyringVault::open(ACCOUNT_CREDENTIAL_SERVICE)));
        let accounts = Arc::new(AccountService::new(
            Arc::clone(&db),
            bus.clone(),
            Arc::clone(&operations),
            vault,
            config.identity_provider.clone(),
        ));

        // A host that never names a verification mode gets a service that
        // refuses every manifest, not a silently trusting one.
        let verifier: Arc<dyn ManifestVerifier> = match config.manifest_verification.as_ref() {
            Some(ManifestVerification::Unverified) => Arc::new(Unverified),
            Some(ManifestVerification::Ed25519 { public_key_hex }) => {
                Arc::new(Ed25519Verifier::from_hex(public_key_hex)?)
            }
            None => Arc::new(VerifierRefused),
        };
        let builds = Arc::new(BuildService::new(
            Arc::clone(&db),
            Arc::clone(&paths),
            bus.clone(),
            Arc::clone(&operations),
            Some(Arc::clone(&lease)),
            verifier,
        ));

        let instance_service = Arc::new(InstanceService::new(
            Arc::clone(&db),
            Arc::clone(&settings),
            Arc::clone(&java_service),
            Arc::clone(&operations),
            Arc::clone(&paths),
            builds.launch_gate(),
            bus.clone(),
        ));
        builds.connect_instances(Arc::clone(&instance_service));

        let instance_registry = instance_service.get_registry();

        let content_service = Arc::new(
            crate::instance::content::service::InstanceContentService::initialize(
                db.clone(),
                paths.clone(),
                instance_service.clone(),
                config.curseforge_api_key.clone(),
                operations.clone(),
                lease.clone(),
            )
            .await?,
        );

        let services = LauncherServices {
            content: content_service,
            java: java_service,
            versions: Arc::new(VersionCatalog::with_cache(
                config.meta_provider,
                paths.meta().join("version-catalog"),
            )),
            instances: instance_service,
            modloaders: Arc::new(crate::modloader::catalog::ModloaderCatalog::new(
                paths.meta().join("modloader-catalog"),
            )),
            options: Arc::new(OptionsService::new(
                Arc::clone(&db),
                instance_registry,
                settings,
                java_registry,
                bus.clone(),
                operations.tasks.clone(),
            )),
            accounts,
            builds,
        };

        // Background workers start only after every fallible bootstrap step.
        {
            let paths = paths.clone();
            let cancel = crate::utils::cancellation::Cancellation::new();
            let token = cancel.clone();
            operations
                .tasks
                .spawn("startup scratch maintenance", Some(cancel), async move {
                    let _lease = lease;
                    if token.is_cancelled() {
                        return;
                    }
                    const STALE_AFTER: Duration = Duration::from_secs(60 * 60);
                    let removed = sweep_partials(paths.libraries(), STALE_AFTER).await
                        + if token.is_cancelled() {
                            0
                        } else {
                            sweep_partials(paths.assets(), STALE_AFTER).await
                        };
                    tracing::debug!(removed, "partial download maintenance complete");
                    if token.is_cancelled() {
                        return;
                    }
                    crate::instance::launch::natives::sweep_stale(paths.instances().clone()).await;
                    if token.is_cancelled() {
                        return;
                    }
                    let blobs = paths.libraries().join("blobs");
                    let libraries = paths.libraries().clone();
                    let blocking_token = token.clone();
                    task::spawn_blocking(move || {
                        if blocking_token.is_cancelled() {
                            return;
                        }
                        let store = crate::utils::object_store::ObjectStore::child_of(&blobs);
                        if let Err(error) = store.and_then(|store| store.sweep_staging()) {
                            tracing::warn!(%error, "runtime scratch maintenance deferred");
                        }
                        if blocking_token.is_cancelled() {
                            return;
                        }
                        if let Err(error) =
                            crate::utils::process_confinement::sweep_orphaned_sandboxes(&libraries)
                        {
                            tracing::warn!(%error, "processor sandbox maintenance deferred");
                        }
                    })
                    .await;
                })
                .expect("bootstrap task admission open");
        }

        // The first-run Java search. In the background: `GlobalState::new`
        // is awaited before the GUI opens its window, and probing a hung
        // candidate takes seconds.
        if config.discover_java_on_startup {
            let java = Arc::clone(&services.java);
            let instances = Arc::clone(&services.instances);
            let cancel = crate::utils::cancellation::Cancellation::new();
            let token = cancel.clone();

            operations
                .tasks
                .spawn("startup Java discovery", Some(cancel), async move {
                    if token.is_cancelled() {
                        return;
                    }
                    match java.ensure_discovered_retained().await {
                        Ok(added) if added > 0 && !token.is_cancelled() => {
                            instances.assign_missing_retained().await;
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "java discovery failed"),
                    }
                })
                .expect("bootstrap task admission open");
        }

        Ok(Self {
            db,
            bus,
            config,
            paths,
            operations,
            cleanup_lock: Arc::new(async_std::sync::Mutex::new(())),
            services,
        })
    }

    /// Registers a runtime the user picked by hand, then gives it to every
    /// instance that has no Java yet and can use this one.
    pub async fn add_java(&self, new: NewJavaRuntime) -> JavaResult<Arc<JavaRuntime>> {
        let _ticket = self.operations.tasks.admit("add Java runtime", None)?;
        let java = self.services.java.init_external_retained(new).await?;
        self.services.instances.assign_missing_retained().await;

        Ok(java)
    }

    /// Searches for installed runtimes again, regardless of the first-run
    /// flag, then retries every instance without a Java — also when nothing
    /// new turned up: one may fit a runtime registered before it was installed.
    pub async fn rediscover_java(&self) -> JavaResult<usize> {
        let _ticket = self
            .operations
            .tasks
            .admit("rediscover and assign Java", None)?;
        let added = self.services.java.rediscover_retained().await?;
        self.services.instances.assign_missing_retained().await;

        Ok(added)
    }

    pub async fn validate_managed_java(
        self: &Arc<Self>,
        id: uuid::Uuid,
    ) -> crate::java::managed::Result<Arc<JavaRuntime>> {
        let core = Arc::clone(self);
        let (tx, rx) = async_channel::bounded(1);
        self.operations
            .tasks
            .spawn("managed Java assignment", None, async move {
                let java = core.java();
                let result = java.validate_managed(id).await;
                if result.is_ok() {
                    core.services.instances.assign_missing_retained().await;
                }
                let _ = tx.send(result).await;
            })
            .map_err(|error| {
                crate::java::managed::ManagedJavaError::caused_by(
                    crate::java::managed::ManagedJavaErrorKind::Shutdown,
                    error,
                )
            })?;
        rx.recv().await.map_err(|e| {
            crate::java::managed::ManagedJavaError::caused_by(
                crate::java::managed::ManagedJavaErrorKind::Validation,
                e,
            )
        })?
    }

    pub fn java(&self) -> Arc<JavaService> {
        Arc::clone(&self.services.java)
    }

    /// Seal worker admission and await cooperative cancellation, commits and
    /// cleanup. Running games are not killed implicitly: stop them explicitly
    /// or await their exit. This does not close shared DB pools underneath users.
    pub async fn shutdown(&self) -> Vec<crate::operations::TaskResult> {
        self.operations.tasks.shutdown().await
    }

    pub fn versions(&self) -> Arc<VersionCatalog> {
        Arc::clone(&self.services.versions)
    }

    pub fn instances(&self) -> Arc<InstanceService> {
        Arc::clone(&self.services.instances)
    }

    pub fn modloaders(&self) -> Arc<ModloaderCatalog> {
        Arc::clone(&self.services.modloaders)
    }

    pub fn options(&self) -> Arc<OptionsService> {
        Arc::clone(&self.services.options)
    }

    pub fn accounts(&self) -> Arc<AccountService> {
        Arc::clone(&self.services.accounts)
    }

    pub fn builds(&self) -> Arc<BuildService> {
        Arc::clone(&self.services.builds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[async_std::test]
    async fn disabling_startup_discovery_does_not_persist_a_done_flag() {
        assert!(Config::init().discover_java_on_startup);
        let root = tempfile::tempdir().unwrap();
        let core = GlobalState::new(Config {
            root_override: Some(root.path().into()),
            discover_java_on_startup: false,
            ..Config::init()
        })
        .await
        .unwrap();
        core.shutdown().await;
        assert!(
            !crate::data::state::get_flag(&core.db, crate::data::state::JAVA_DISCOVERY_DONE)
                .await
                .unwrap()
        );
        // The explicit host action is still available, not replaced by the
        // startup policy. Constructing its future does not probe the host.
        drop(core.rediscover_java());
    }

    #[async_std::test]
    async fn failed_database_bootstrap_does_not_start_background_maintenance() {
        let root = tempfile::tempdir().unwrap();
        let sentinel = root.path().join("libraries/unknown.part");
        std::fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
        std::fs::write(&sentinel, b"user bytes").unwrap();
        let config = Config {
            root_override: Some(root.path().into()),
            database_url: Some(format!("sqlite://{}", root.path().display())),
            ..Config::init()
        };
        assert!(matches!(
            GlobalState::new(config).await,
            Err(AppError::Database(_))
        ));
        assert_eq!(std::fs::read(sentinel).unwrap(), b"user bytes");
    }

    #[test]
    fn root_export_has_the_same_application_type_without_data_owning_composition() {
        let application: Option<GlobalState> = None;
        let _: Option<crate::GlobalState> = application;
        assert!(!include_str!("data/mod.rs").contains("task::spawn"));
    }
}
