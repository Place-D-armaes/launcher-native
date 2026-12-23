//! The build subsystem's entry points: what a host asks of a client build.
//!
//! A host attaches a build to an instance through `provision`, reconciles its
//! client directory through `sync`, and asks whether a launch is allowed through
//! the [`crate::instance::launch::gate::LaunchGate`] this service hands out.
//! Nothing here creates a user instance: `BuildService` speaks build keys and
//! manifests, and its only route to an instance is the one `provision` takes.
//!
//! A sync is one admitted worker. It fetches and verifies a manifest, marks the
//! installation `syncing`, makes every strict folder authoritative over its
//! undeclared content, proves each declared file by hashing it, downloads what is
//! absent or wrong, proves the result again, and only then commits `verified` in
//! one SQL transaction. A crash leaves `syncing`, which the gate refuses just as
//! firmly as `stale` or `missing`.

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

use async_trait::async_trait;
use slug::slugify;

use crate::{
    build::{
        cleanup,
        error::{BuildError, BuildResult},
        event::BuildEvent,
        model::{BuildInstallation, BuildKey, BuildManifest, BuildRevision, SyncState},
        provider::ManifestProvider,
        storage::{manifest_document_sha256, BuildStore, DbBuildStore},
        sync::{self, DownloadOnlyStore, DownloadTarget},
        verify::{ManifestVerifier, VerifyError},
    },
    bus::EventBus,
    data::{
        db::{Database, DbError},
        layout::LauncherPaths,
        ownership::LayoutLease,
        registry::operation::{
            message::{stage::OperationStage, status::Outcome},
            subject::OperationSubject,
            OperationRegistry,
        },
    },
    instance::{
        download::sync::{SyncError, Syncer},
        install_jobs::InstallJobs,
        launch::{
            gate::{GateRefusal, LaunchGate},
            identity::LaunchIdentity,
        },
        model::{InstanceId, InstanceRecord},
        service::InstanceService,
    },
    modloader::model::LoaderSpec,
    utils::{
        cancellation::Cancellation, download::destination::Destination, files::directory::Directory,
    },
};

/// What one completed pass did, as a host reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub revision: BuildRevision,
    pub removed_files: usize,
    pub already_verified: usize,
    pub downloaded: usize,
    pub bytes: u64,
}

/// Where one instance stands against the manifest its provider currently serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStatus {
    /// What the database last recorded.
    pub state: SyncState,
    /// The revision the recorded state speaks about.
    pub revision: Option<BuildRevision>,
    /// The revision the provider serves now.
    pub current_revision: Option<BuildRevision>,
}

pub struct BuildService {
    db: Arc<Database>,
    paths: Arc<LauncherPaths>,
    store: Arc<dyn BuildStore>,
    verifier: Arc<dyn ManifestVerifier>,
    operations: Arc<OperationRegistry>,
    lease: Option<Arc<LayoutLease>>,
    jobs: InstallJobs,
    bus: EventBus,
    /// The revision the last `sync_status`/`sync` saw. The gate compares it with
    /// the revision the database recorded and never reaches the network itself.
    observed: Arc<Mutex<HashMap<InstanceId, BuildRevision>>>,
    /// Host opt-in permitting plain HTTP build file downloads instead of HTTPS.
    allow_http: Arc<AtomicBool>,
    /// Set once by bootstrap. `provision` and `deprovision` are the only paths
    /// that need instance creation and removal; a sync does not.
    instances: OnceLock<Arc<InstanceService>>,
}

impl BuildService {
    pub(crate) fn new(
        db: Arc<Database>,
        paths: Arc<LauncherPaths>,
        bus: EventBus,
        operations: Arc<OperationRegistry>,
        lease: Option<Arc<LayoutLease>>,
        verifier: Arc<dyn ManifestVerifier>,
    ) -> Self {
        let store: Arc<dyn BuildStore> = Arc::new(DbBuildStore::new(Arc::clone(&db)));
        Self {
            db,
            paths,
            store,
            verifier,
            operations,
            lease,
            jobs: InstallJobs::default(),
            bus,
            observed: Arc::new(Mutex::new(HashMap::new())),
            allow_http: Arc::new(AtomicBool::new(false)),
            instances: OnceLock::new(),
        }
    }

    /// Enables or disables plain HTTP for build file downloads during `sync`.
    /// Defaults to `false` (HTTPS only unless `SONATA_TEST_ALLOW_LOCAL_HTTP=1`).
    pub fn set_allow_http(&self, allow: bool) {
        self.allow_http.store(allow, Ordering::Release);
    }

    pub fn allow_http(&self) -> bool {
        self.allow_http.load(Ordering::Acquire)
    }

    /// Bootstrap hands the instance service over after both are constructed:
    /// `InstanceService` needs this service's gate, so neither may wait for the
    /// other's constructor. A sync does not use it.
    pub(crate) fn connect_instances(&self, instances: Arc<InstanceService>) {
        let _ = self.instances.set(instances);
    }

    /// Creates the instance a build owns and attaches the manifest to it. A
    /// build key has exactly one installation: calling this again answers the
    /// existing one, or `RequirementChanged` when the build now asks for another
    /// game or loader.
    ///
    /// The host installs the game plumbing (`instances().install(id)`) with the
    /// source this build declares, then reconciles client files through `sync`.
    /// Provision deliberately stops at the association: install performs
    /// network work and reports through its own operation, and a half-finished
    /// install must not look like a provisioned build.
    ///
    /// This is the only path from a build to an instance. `InstanceService` is
    /// reached through the field bootstrap fills in, never through a public
    /// accessor, so a host holding `BuildService` cannot create a user instance
    /// with it.
    pub async fn provision(
        self: &Arc<Self>,
        provider: &dyn ManifestProvider,
        build: &BuildKey,
    ) -> BuildResult<BuildInstallation> {
        let instances = self.instances_required()?;
        let manifest = self.fetch(provider, build).await?;
        let source = provider
            .install_source(&manifest)
            .await
            .map_err(|error| BuildError::Sync(error.to_string()))?;

        let existing_records = instances.list().await?;
        if let Some(installation) = self.installation_for_build(build).await? {
            let record = existing_records
                .iter()
                .find(|record| record.id == installation.instance)
                .ok_or_else(|| {
                    BuildError::Instance(crate::instance::error::InstanceError::NotFound(
                        installation.instance,
                    ))
                })?;
            self.require_same_requirement(record, &manifest)?;
            return Ok(installation);
        }

        // A managed build owns `slugify(build key)`. The creation pipeline would
        // otherwise silently pick a suffixed directory, and the next provision
        // would not find the build where it claims it.
        let claimed = slugify(build.as_str());
        if let Some(record) = existing_records.iter().find(|record| record.dir == claimed) {
            return Err(BuildError::DirConflict {
                instance: record.id,
            });
        }

        let loader = LoaderSpec {
            kind: manifest.loader.kind,
            version: (!manifest.loader.version.trim().is_empty())
                .then(|| manifest.loader.version.clone()),
        };
        let record = instances
            .create_with_loader(
                build.as_str().to_string(),
                manifest.game_version.clone(),
                loader,
                source.manifest_url.clone(),
                source.meta_provider.to_string().to_ascii_lowercase(),
            )
            .await?;

        let document = manifest_document_sha256(&manifest)?;
        if let Err(error) = self.store.attach(record.id, &manifest, &document).await {
            // A concurrent provision may have won the `build_key UNIQUE` race
            // after our existence check. Drop our instance and answer the
            // installation it created; anything else is a real failure.
            let _ = instances.unregister(record.id).await;
            if let Some(installation) = self.installation_for_build(build).await? {
                return Ok(installation);
            }
            return Err(error.into());
        }

        self.bus.publish(BuildEvent::InstallationChanged {
            instance: record.id,
        });
        self.installation_required(record.id).await
    }

    pub async fn installations(&self) -> BuildResult<Vec<BuildInstallation>> {
        self.store
            .installations()
            .await
            .map_err(DbError::from)
            .map_err(Into::into)
    }

    pub async fn installation(
        &self,
        instance: InstanceId,
    ) -> BuildResult<Option<BuildInstallation>> {
        self.store
            .installation(instance)
            .await
            .map_err(DbError::from)
            .map_err(Into::into)
    }

    /// Reconciles one managed instance against the manifest its provider serves.
    pub async fn sync(
        self: &Arc<Self>,
        instance: InstanceId,
        provider: &dyn ManifestProvider,
    ) -> BuildResult<SyncReport> {
        let installation = self.installation_required(instance).await?;
        let cancel = Cancellation::new();
        let job = self
            .jobs
            .begin(instance)
            .map_err(|error| BuildError::Sync(error.to_string()))?;
        let _ticket = self
            .operations
            .tasks
            .admit("build sync", Some(job.cancel.clone()))
            .map_err(BuildError::Task)?;
        let op = self.operations.begin_for(
            "build.sync".into(),
            vec![
                OperationStage::FetchManifest,
                OperationStage::CleanupFiles,
                OperationStage::VerifyFiles,
                OperationStage::DownloadBuild,
            ],
            OperationSubject::BuildSync { instance },
        );

        let result = self
            .sync_manifest(instance, provider, &installation, &op, &cancel)
            .await;

        let outcome = match &result {
            Ok(report) => {
                self.observe(instance, report.revision.clone());
                self.bus.publish(BuildEvent::SyncCompleted {
                    instance,
                    report: report.clone(),
                });
                Outcome::Completed
            }
            Err(error) => {
                // A pass that started must not leave `syncing` behind: the gate
                // would refuse it for the wrong reason forever, and a host needs
                // the state that says "run me again".
                let _ = self.store.mark_stale(instance).await;
                let reason = if cancel.is_cancelled() {
                    "build sync was cancelled".to_string()
                } else {
                    error.to_string()
                };
                self.bus.publish(BuildEvent::SyncFailed {
                    instance,
                    reason: reason.clone(),
                });
                if cancel.is_cancelled() {
                    Outcome::Cancelled
                } else {
                    Outcome::Failed
                }
            }
        };
        op.finish(outcome);

        result
    }

    /// Answers what the provider serves now against what the database recorded.
    /// The fetch is the same verified read a sync performs; nothing is written
    /// except the revision the launch gate later compares against.
    pub async fn sync_status(
        &self,
        instance: InstanceId,
        provider: &dyn ManifestProvider,
    ) -> BuildResult<SyncStatus> {
        let installation = self.installation_required(instance).await?;
        let manifest = self.fetch(provider, &installation.build).await?;
        let current = manifest.revision();
        self.observe(instance, current.clone());

        let state = if installation.revision == current {
            installation.state
        } else {
            SyncState::Stale
        };
        Ok(SyncStatus {
            state,
            revision: Some(installation.revision),
            current_revision: Some(current),
        })
    }

    /// Launches a managed instance with a host identity. The instance service
    /// still consults the gate, so a build that stopped being verified between
    /// the host's last status and this call is refused there.
    pub async fn launch(
        self: &Arc<Self>,
        instance: InstanceId,
        identity: &LaunchIdentity,
    ) -> std::result::Result<(), crate::instance::error::InstanceError> {
        let instances = self.instances.get().ok_or_else(|| {
            crate::instance::error::InstanceError::RunFailed(
                "the build service has no instance service wired".into(),
            )
        })?;
        instances.launch_with(instance, identity).await
    }

    pub fn cancel_sync(&self, instance: InstanceId) {
        self.jobs.cancel(instance);
    }

    /// Drops the attachment and removes the instance it owned. The instance row
    /// is deleted before the attachment can be re-used; the reverse order would
    /// meet the `ON DELETE RESTRICT` this table exists for.
    pub async fn deprovision(&self, instance: InstanceId) -> BuildResult<()> {
        self.store.detach(instance).await?;
        if let Ok(mut observed) = self.observed.lock() {
            observed.remove(&instance);
        }
        let instances = self.instances_required()?;
        instances.unregister(instance).await?;
        self.bus
            .publish(BuildEvent::InstallationChanged { instance });
        Ok(())
    }

    /// The gate bootstrap hands to `InstanceService`. A verified installation
    /// is launchable; anything else — including evidence the gate cannot read —
    /// is refused with the reason a host can show.
    pub(crate) fn launch_gate(self: &Arc<Self>) -> Arc<dyn LaunchGate> {
        Arc::new(BuildGate {
            store: Arc::clone(&self.store),
            observed: Arc::clone(&self.observed),
        })
    }

    async fn sync_manifest(
        &self,
        instance: InstanceId,
        provider: &dyn ManifestProvider,
        installation: &BuildInstallation,
        op: &crate::data::registry::operation::handle::OperationHandle,
        cancel: &Cancellation,
    ) -> BuildResult<SyncReport> {
        let manifest_started = std::time::Instant::now();
        op.start_stage_indeterminable(OperationStage::FetchManifest);
        let manifest = self.fetch(provider, &installation.build).await?;
        op.complete_stage(
            crate::data::registry::operation::message::stage::StageResult {
                status: Outcome::Completed,
                stage: OperationStage::FetchManifest,
                duration_secs: manifest_started.elapsed().as_secs_f64(),
                error: None,
            },
        );

        let client = self.instance_directory(instance).await?;
        let revision = manifest.revision();
        self.bus.publish(BuildEvent::SyncStarted {
            instance,
            revision: revision.clone(),
        });

        let document = manifest_document_sha256(&manifest)?;
        self.store
            .begin_sync(instance, &revision, &document)
            .await?;

        let removed = cleanup::reconcile(
            instance,
            &client,
            &manifest,
            op,
            OperationStage::CleanupFiles,
            cancel,
        )?;

        let first = sync::verify(
            instance,
            &client,
            &manifest,
            op,
            OperationStage::VerifyFiles,
            cancel,
        )?;
        let already_verified = first.verified.len();
        let mut verified = first.verified;
        let mut downloaded = 0usize;
        let mut bytes = 0u64;

        if !first.incomplete.is_empty() {
            downloaded = first.incomplete.len();
            bytes = first
                .incomplete
                .iter()
                .map(|incomplete| incomplete.file().size)
                .sum();
            let targets: Vec<DownloadTarget> = first
                .incomplete
                .iter()
                .map(|incomplete| DownloadTarget::new(incomplete.file()))
                .collect();
            let https_only =
                !self.allow_http.load(Ordering::Acquire) && crate::utils::download::https_only();
            op.start_stage_determinable(OperationStage::DownloadBuild);
            let download_started = std::time::Instant::now();
            Syncer::default()
                .with_https_only(https_only)
                .run_with_cancellation(
                    targets,
                    |target| Destination::Within(client.clone(), target.relative().to_path_buf()),
                    &DownloadOnlyStore,
                    op,
                    OperationStage::DownloadBuild,
                    cancel,
                )
                .await
                .map_err(download_error)?;
            op.complete_stage(
                crate::data::registry::operation::message::stage::StageResult {
                    status: Outcome::Completed,
                    stage: OperationStage::DownloadBuild,
                    duration_secs: download_started.elapsed().as_secs_f64(),
                    error: None,
                },
            );

            // The transfer layer checked each digest on its own; this pass proves
            // the directory as a whole, so a file moved or swapped between the
            // download and the commit is refused rather than recorded.
            let after = sync::verify(
                instance,
                &client,
                &manifest,
                op,
                OperationStage::VerifyFiles,
                cancel,
            )?;
            if !after.incomplete.is_empty() {
                return Err(BuildError::Sync(format!(
                    "{} files are still not what the build declares after download",
                    after.incomplete.len()
                )));
            }
            verified = after.verified;
        } else {
            op.skip_stage(OperationStage::DownloadBuild, None);
        }

        cancel
            .check()
            .map_err(|_| BuildError::Cancelled { instance })?;
        self.store
            .record_verified(&manifest.build, &verified)
            .await?;

        Ok(SyncReport {
            revision,
            removed_files: removed,
            already_verified,
            downloaded,
            bytes,
        })
    }

    fn instances_required(&self) -> BuildResult<&Arc<InstanceService>> {
        self.instances.get().ok_or_else(|| {
            BuildError::Sync("the build service has no instance service wired".into())
        })
    }

    /// A build may be provisioned again only for the game and loader it was
    /// installed on; changing either is a new build, not a silent mutation.
    fn require_same_requirement(
        &self,
        record: &InstanceRecord,
        manifest: &BuildManifest,
    ) -> BuildResult<()> {
        let expected = format!(
            "{} {}{}",
            record.version,
            record.loader,
            record
                .loader_version
                .as_deref()
                .map(|version| format!(" {version}"))
                .unwrap_or_default()
        );
        let found = format!(
            "{} {}{}",
            manifest.game_version,
            manifest.loader.kind,
            if manifest.loader.version.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", manifest.loader.version)
            }
        );
        if expected == found {
            Ok(())
        } else {
            Err(BuildError::RequirementChanged {
                instance: record.id,
                expected,
                found,
            })
        }
    }

    async fn installation_for_build(
        &self,
        build: &BuildKey,
    ) -> BuildResult<Option<BuildInstallation>> {
        Ok(self
            .store
            .installations()
            .await?
            .into_iter()
            .find(|installation| installation.build == *build))
    }

    async fn installation_required(&self, instance: InstanceId) -> BuildResult<BuildInstallation> {
        self.store.installation(instance).await?.ok_or_else(|| {
            BuildError::Db(DbError::NotFound(format!(
                "no build installation recorded for instance {instance}"
            )))
        })
    }

    async fn fetch(
        &self,
        provider: &dyn ManifestProvider,
        build: &BuildKey,
    ) -> BuildResult<BuildManifest> {
        let manifest = provider
            .manifest(build)
            .await
            .map_err(|error| BuildError::Sync(error.to_string()))?;
        if manifest.build != *build {
            return Err(BuildError::Invalid {
                reason: format!(
                    "manifest build key {} does not match requested build {}",
                    manifest.build, build
                ),
            });
        }
        let manifest = match self.verifier.verify(&manifest).await {
            Ok(verified) => verified.manifest().clone(),
            Err(VerifyError::NotConfigured) => return Err(BuildError::VerifierNotConfigured),
            Err(error) => return Err(error.into()),
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Opens the client directory through the layout lease when bootstrap owns
    /// one, and through its configured path otherwise. A build sync never
    /// creates an instance directory: an absent one is the host's mistake.
    async fn instance_directory(&self, instance: InstanceId) -> BuildResult<Arc<Directory>> {
        let dir: Option<String> = sqlx::query_scalar("SELECT dir FROM instances WHERE id = ?")
            .bind(instance)
            .fetch_optional(&self.db.pool)
            .await
            .map_err(DbError::from)?;
        let dir = dir.ok_or_else(|| {
            BuildError::Db(DbError::NotFound(format!(
                "no instance registered for {instance}"
            )))
        })?;
        let root = self.paths.instances().join(Path::new(&dir));
        let directory = match &self.lease {
            Some(lease) => lease.open_instance_directory(&root),
            None => Directory::open_child_of(&root, false).and_then(|directory| {
                directory.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
            }),
        }
        .map_err(|error| BuildError::File(error.into()))?;
        Ok(directory)
    }

    fn observe(&self, instance: InstanceId, revision: BuildRevision) {
        if let Ok(mut observed) = self.observed.lock() {
            observed.insert(instance, revision);
        }
    }
}

fn download_error(error: SyncError) -> BuildError {
    match error {
        SyncError::Cancelled(_) => BuildError::Sync("build sync was cancelled".into()),
        other => BuildError::Sync(other.to_string()),
    }
}

struct BuildGate {
    store: Arc<dyn BuildStore>,
    observed: Arc<Mutex<HashMap<InstanceId, BuildRevision>>>,
}

#[async_trait]
impl LaunchGate for BuildGate {
    async fn allow(&self, instance: InstanceId) -> Option<GateRefusal> {
        match self.store.installation(instance).await {
            // An ordinary instance is not this gate's subject.
            Ok(None) => None,
            Ok(Some(installation)) if installation.state != SyncState::Verified => {
                Some(GateRefusal {
                    reason: format!(
                        "build {} is {}, not verified",
                        installation.build,
                        installation.state.as_str()
                    ),
                })
            }
            Ok(Some(installation)) => {
                let observed = self
                    .observed
                    .lock()
                    .ok()
                    .and_then(|observed| observed.get(&instance).cloned());
                match observed {
                    // No status was requested: the recorded pass is the latest
                    // evidence core has, and nothing contradicts it.
                    None => None,
                    Some(revision) if revision == installation.revision => None,
                    Some(revision) => Some(GateRefusal {
                        reason: format!(
                            "build {} served revision {} but the directory is verified for {}",
                            installation.build,
                            revision.as_str(),
                            installation.revision.as_str()
                        ),
                    }),
                }
            }
            // Failing closed is the contract: a gate that cannot read its
            // evidence refuses the launch.
            Err(error) => Some(GateRefusal {
                reason: format!("could not read the build state: {error}"),
            }),
        }
    }
}
