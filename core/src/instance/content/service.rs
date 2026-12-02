//! Сценарии конкретного экземпляра: каталог → план → фоновая установка.
//! HTTP и нормализация находятся в crate::instance::content::catalog, SQL — в storage.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{api::*, install, recovery, storage};
use crate::utils::jobs::history::History;
use crate::{
    data::{db::Database, layout::LauncherPaths, ownership::LayoutLease},
    instance::content::{
        catalog::{types::*, ContentCatalog},
        error::{BusyReason, ContentError, ContentInitError, Result, StalePlanReason},
        model::{ProjectKey, Provider},
        resolve::catalog_plan,
        store::ObjectStore,
    },
    instance::{
        activity::InstanceActivity, model::InstanceId, registry::InstanceRegistry,
        service::InstanceService,
    },
    utils::{download::transfer::Cancel, files},
};
use futures::FutureExt;
use uuid::Uuid;

const ACTIVE_LIMIT: usize = 128;
const HISTORY_LIMIT: usize = 128;
const HISTORY_TTL: Duration = Duration::from_secs(3600);
const PLAN_TTL: Duration = Duration::from_secs(300);
const PLAN_LIMIT: usize = 32;
/// Несколько превью одного экземпляра допустимы (устаревшие отсекаются
/// проверкой сигнатур при установке), но GUI перепланирует очередь на каждое
/// изменение, поэтому хранить больше нескольких последних бессмысленно.
const PLAN_LIMIT_PER_INSTANCE: usize = 4;

fn evict_oldest<T>(
    plans: &mut HashMap<Uuid, T>,
    created_of: &impl Fn(&T) -> Instant,
    filter: impl Fn(&T) -> bool,
) {
    if let Some(oldest) = plans
        .iter()
        .filter(|(_, stored)| filter(stored))
        .min_by_key(|(_, stored)| created_of(stored))
        .map(|(id, _)| *id)
    {
        plans.remove(&oldest);
    }
}

/// Сохраняет новый план, соблюдая инварианты хранилища:
/// - у экземпляра хранятся только `PLAN_LIMIT_PER_INSTANCE` последних планов;
/// - при общем переполнении (много экземпляров) вытесняется самый старый
///   план, а не отклоняется новый — он нужнее пользователю.
fn admit_plan<T>(
    plans: &mut HashMap<Uuid, T>,
    id: Uuid,
    plan: T,
    instance_of: impl Fn(&T) -> InstanceId,
    created_of: impl Fn(&T) -> Instant,
) {
    let instance = instance_of(&plan);
    plans.retain(|_, stored| created_of(stored).elapsed() < PLAN_TTL);
    while plans
        .values()
        .filter(|stored| instance_of(stored) == instance)
        .count()
        >= PLAN_LIMIT_PER_INSTANCE
    {
        evict_oldest(plans, &created_of, |stored| instance_of(stored) == instance);
    }
    while plans.len() >= PLAN_LIMIT {
        evict_oldest(plans, &created_of, |_| true);
    }
    plans.insert(id, plan);
}

fn terminal_phase(error: Option<&ContentError>, previous: ContentPhase) -> ContentPhase {
    match error {
        None => ContentPhase::Completed,
        Some(error) if error.is_cancelled() && previous == ContentPhase::Downloading => {
            ContentPhase::Cancelled
        }
        Some(_) => ContentPhase::Failed,
    }
}

struct StoredPlan {
    preview: InstallPreview,
    releases: Vec<install::PlannedRelease>,
    signature: String,
    registered_signature: String,
    compatibility: Compatibility,
    created: Instant,
}
struct Job {
    snapshot: ContentJobSnapshot,
    cancel: Cancel,
    created: Instant,
    completed: Option<Instant>,
}

impl Job {
    #[cfg(test)]
    fn retained_at(&self, now: Instant) -> bool {
        self.snapshot.active()
            || self.completed.is_none_or(|completed| {
                now.saturating_duration_since(completed) < Duration::from_secs(3600)
            })
    }

    fn finish(&mut self, phase: ContentPhase, error: Option<Arc<ContentError>>) {
        self.snapshot.phase = phase;
        self.snapshot.error = error.as_ref().map(ToString::to_string);
        self.snapshot.cause = error;
        self.completed = Some(Instant::now());
        self.snapshot.finished_at = Some(chrono::Utc::now());
    }
}

struct Jobs {
    active: HashMap<Uuid, Job>,
    history: History<Uuid, Job>,
}

struct TerminalGuard {
    jobs: Arc<Mutex<Jobs>>,
    id: Uuid,
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.jobs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .finish(
                self.id,
                ContentPhase::Failed,
                Some(Arc::new(ContentError::WorkerPanicked)),
            );
    }
}

impl Jobs {
    fn new() -> Self {
        Self {
            active: HashMap::new(),
            history: History::new(HISTORY_LIMIT, HISTORY_TTL),
        }
    }

    fn admit(&mut self, id: Uuid, job: Job) -> Result<()> {
        if self.active.len() >= ACTIVE_LIMIT {
            return Err(BusyReason::ActiveLimit(ACTIVE_LIMIT).into());
        }
        self.active.insert(id, job);
        Ok(())
    }

    fn finish(&mut self, id: Uuid, phase: ContentPhase, error: Option<Arc<ContentError>>) {
        if let Some(mut job) = self.active.remove(&id) {
            job.finish(phase, error);
            self.history.push(id, job);
        }
    }

    fn latest(&mut self, instance: InstanceId) -> Option<ContentJobSnapshot> {
        self.history.prune();
        self.active
            .values()
            .chain(self.history.records().map(|record| &record.value))
            .filter(|job| job.snapshot.instance_id == instance)
            .max_by_key(|job| job.created)
            .map(|job| job.snapshot.clone())
    }
}

/// Add-only content publication with forward recovery after a process crash.
///
/// `Completed` is not a promise of power-loss durability: filesystem directory
/// entries and SQLite are not committed as one transaction. See the publication
/// contract in `docs/publication-contract.md`. External writers may cause a
/// recovery conflict; recovery never replaces their differing bytes.
pub struct InstanceContentService {
    operations: Arc<crate::data::registry::operation::OperationRegistry>,
    catalog: ContentCatalog,
    instances: Arc<InstanceRegistry>,
    activity: Arc<InstanceActivity>,
    mod_index: Arc<super::index::ModIndex>,
    paths: Arc<LauncherPaths>,
    db: Arc<Database>,
    store: Arc<ObjectStore>,
    plans: Arc<Mutex<HashMap<Uuid, StoredPlan>>>,
    jobs: Arc<Mutex<Jobs>>,
    tasks: crate::utils::jobs::supervisor::Tasks,
    _layout_lease: Arc<LayoutLease>,
}

impl InstanceContentService {
    #[cfg(test)]
    pub(crate) async fn new(
        db: Arc<Database>,
        paths: Arc<LauncherPaths>,
        instances: Arc<InstanceService>,
        curseforge_key: Option<String>,
        operations: Arc<crate::data::registry::operation::OperationRegistry>,
    ) -> std::result::Result<Self, ContentInitError> {
        let lease = Arc::new(LayoutLease::acquire(&paths)?);
        instances
            .tasks()
            .spawn(
                "content bootstrap",
                None,
                Self::initialize(db, paths, instances, curseforge_key, operations, lease),
            )?
            .await?
    }

    pub(crate) async fn initialize(
        db: Arc<Database>,
        paths: Arc<LauncherPaths>,
        instances: Arc<InstanceService>,
        curseforge_key: Option<String>,
        operations: Arc<crate::data::registry::operation::OperationRegistry>,
        lease: Arc<LayoutLease>,
    ) -> std::result::Result<Self, ContentInitError> {
        let registry = instances.get_registry();
        let activity = instances.activity();
        let tasks = instances.tasks();
        let store = Arc::new(lease.content_store());
        let maintenance = store.try_maintenance()?;
        let cleanup_db = db.clone();
        async_std::task::spawn(async move {
            // Do not admit an uncatalogued new writer to a previously complete
            // store. Unknown/ephemeral DBs durably disable GC inside attach.
            super::retention::attach(&cleanup_db, &maintenance).await?;
            #[cfg(test)]
            if let Some(operation) = storage::preparation_checkpoint(&cleanup_db).await? {
                super::install::checkpoints::wait(operation, "cleanup").await;
            }
            storage::clear_abandoned_preparations(&cleanup_db, &maintenance).await
        })
        .await?;
        let scratch_store = store.clone();
        async_std::task::spawn_blocking(move || match scratch_store.sweep_staging() {
            Ok(removed) if removed > 0 => {
                tracing::info!(removed, "cleaned up abandoned content imports")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "could not sweep content import staging"),
        })
        .await;
        super::staging::sweep_stale(lease.instances_directory().clone()).await;
        match recovery::recover_at(&db, &paths, &registry, None, &store, Some(&lease)).await {
            Ok(failures) => {
                for failure in failures {
                    tracing::error!(
                        instance = %failure.instance,
                        operation = %failure.operation,
                        error = %failure.error,
                        "content recovery requires attention"
                    );
                }
            }
            Err(error) => tracing::error!(%error, "could not load pending content publications"),
        }
        storage::clear_completed(&db, None).await?;
        if let Err(error) = super::store::legacy::detach_registered_links(
            db.clone(),
            paths.clone(),
            activity.clone(),
            store.clone(),
            lease.clone(),
            &tasks,
        )
        .await
        {
            tracing::warn!(%error, "could not migrate registered hardlinks");
        }
        let collection_store = store.clone();
        if crate::maintenance::automatic(&db)
            .await
            .map_err(|error| ContentInitError::Ownership(Box::new(error)))?
        {
            async_std::task::spawn(async move {
                match super::retention::collect(
                    collection_store,
                    std::time::Duration::from_secs(7 * 24 * 60 * 60),
                )
                .await
                {
                    Ok(removed) if removed > 0 => {
                        tracing::info!(removed, "collected unreferenced content objects")
                    }
                    Ok(_) => {}
                    Err(error) => tracing::debug!(%error, "content collection deferred"),
                }
            })
            .await;
        }
        let plans = Arc::new(Mutex::new(HashMap::<Uuid, StoredPlan>::new()));
        let jobs = Arc::new(Mutex::new(Jobs::new()));
        let weak_plans = Arc::downgrade(&plans);
        let weak_jobs = Arc::downgrade(&jobs);
        let stop = Cancel::default();
        let stopped = stop.clone();
        tasks
            .spawn("content history pruning", Some(stop), async move {
                loop {
                    if stopped
                        .run(async_std::task::sleep(Duration::from_secs(60)))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    let (Some(plans), Some(jobs)) = (weak_plans.upgrade(), weak_jobs.upgrade())
                    else {
                        break;
                    };
                    plans
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .retain(|_, plan| plan.created.elapsed() < PLAN_TTL);
                    jobs.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .history
                        .prune();
                }
            })
            .map_err(ContentInitError::Task)?;
        Ok(Self {
            operations,
            catalog: ContentCatalog::new(curseforge_key),
            instances: registry,
            mod_index: instances.mod_index(),
            activity,
            paths: paths.clone(),
            db,
            store,
            plans,
            jobs,
            tasks,
            _layout_lease: lease,
        })
    }

    async fn context(&self, instance: InstanceId) -> Result<(PathBuf, Compatibility)> {
        let record = self
            .instances
            .get(instance)
            .await
            .map_err(ContentError::from)?;
        if matches!(
            record.loader,
            crate::modloader::model::LoaderKind::Vanilla
                | crate::modloader::model::LoaderKind::Cleanroom
        ) {
            return Err(ContentError::Invalid(
                "automatic mod installation is unsupported for this loader".into(),
            ));
        }
        let relative = std::path::Path::new(&record.dir);
        files::relative(relative)?;
        let root = self.paths.instances().join(relative);
        Ok((
            root,
            Compatibility {
                minecraft: record.version.clone(),
                loader: record.loader.as_str().into(),
            },
        ))
    }

    fn open_instance_directory(&self, root: &Path) -> Result<Arc<files::directory::Directory>> {
        self._layout_lease
            .open_instance_directory(root)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ContentError::MissingInstanceDirectory {
                        path: root.to_owned(),
                    }
                } else {
                    error.into()
                }
            })
    }

    pub fn has_curseforge_key(&self) -> bool {
        self.catalog.has_curseforge_key()
    }

    pub async fn instance_compatibility(&self, instance: InstanceId) -> Result<Compatibility> {
        let (_, compatibility) = self.context(instance).await?;
        Ok(compatibility)
    }

    pub async fn search(
        &self,
        instance: InstanceId,
        provider: Provider,
        query: &str,
        offset: u32,
    ) -> Result<SearchPage> {
        let (_, compatibility) = self.context(instance).await?;
        self.catalog
            .search(provider, query, offset, &compatibility)
            .await
    }

    pub async fn search_filtered(
        &self,
        instance: InstanceId,
        search: &SearchQuery,
    ) -> Result<SearchPage> {
        let (_, instance_compatibility) = self.context(instance).await?;
        self.catalog
            .search_filtered(search, &instance_compatibility)
            .await
    }

    pub async fn project_details(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ProjectDetails> {
        self.catalog.project_details(provider, project_id).await
    }

    pub async fn compatible_project_versions(
        &self,
        instance: InstanceId,
        project: &ProjectKey,
    ) -> Result<Vec<ReleaseSummary>> {
        let (_, compatibility) = self.context(instance).await?;
        self.catalog
            .version_summaries(project, &compatibility)
            .await
    }

    pub async fn installed_projects(
        &self,
        instance: InstanceId,
    ) -> Result<Vec<InstalledModProject>> {
        let (root, _) = self.context(instance).await?;
        let directory = self.open_instance_directory(&root)?;
        let snapshot = super::inventory::snapshot_in(directory).await?;
        let registered = storage::registered_mods(&self.db, instance).await?;
        let verified = storage::verified_paths(&registered, &snapshot);
        let mut out = Vec::new();
        for (entry, path) in registered.into_iter().zip(verified) {
            let Some(path) = path else {
                continue;
            };
            let enabled = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"));
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            out.push(InstalledModProject {
                project: entry.project(),
                release_id: entry.release_id,
                file_name,
                enabled,
            });
        }
        Ok(out)
    }

    pub async fn plan_install(
        &self,
        instance: InstanceId,
        roots: Vec<ProjectKey>,
    ) -> Result<InstallPreview> {
        self.plan_install_selected(
            instance,
            roots.into_iter().map(InstallSelection::from).collect(),
        )
        .await
    }

    pub async fn plan_install_selected(
        &self,
        instance: InstanceId,
        selections: Vec<InstallSelection>,
    ) -> Result<InstallPreview> {
        self.plan_selected_with_catalog(instance, selections, &self.catalog, false, Cancel::new())
            .await
    }

    pub async fn plan_install_partial(
        &self,
        instance: InstanceId,
        selections: Vec<InstallSelection>,
        cancel: Cancel,
    ) -> Result<InstallPreview> {
        self.plan_selected_with_catalog(instance, selections, &self.catalog, true, cancel)
            .await
    }

    #[cfg(test)]
    pub(super) async fn plan_install_with_catalog(
        &self,
        instance: InstanceId,
        roots: Vec<ProjectKey>,
        catalog: &impl catalog_plan::ReleaseCatalog,
    ) -> Result<InstallPreview> {
        self.plan_selected_with_catalog(
            instance,
            roots.into_iter().map(InstallSelection::from).collect(),
            catalog,
            false,
            Cancel::new(),
        )
        .await
    }

    pub(super) async fn plan_selected_with_catalog(
        &self,
        instance: InstanceId,
        selections: Vec<InstallSelection>,
        catalog: &impl catalog_plan::ReleaseCatalog,
        partial: bool,
        cancel: Cancel,
    ) -> Result<InstallPreview> {
        use crate::instance::content::model::DependencyKind;
        use std::collections::{HashSet, VecDeque};

        cancel.check()?;
        let roots: Vec<_> = selections
            .iter()
            .map(|selection| selection.project.clone())
            .collect();

        storage::ensure_no_pending(&self.db, instance).await?;
        let (root, compatibility) = self.context(instance).await?;
        let directory = self.open_instance_directory(&root)?;
        let snapshot = super::inventory::snapshot_in(directory.clone()).await?;
        let registered = storage::registered_mods(&self.db, instance).await?;
        let registered_signature = storage::registered_signature(&registered)?;
        let verified = storage::verified_paths(&registered, &snapshot);
        let owners: HashMap<_, _> = registered
            .iter()
            .zip(verified.iter().copied())
            .filter_map(|(entry, path)| path.map(|path| (path, entry)))
            .collect();
        let mut installed: HashMap<ProjectKey, super::model::Candidate> = HashMap::new();
        let mut installed_entries: HashMap<ProjectKey, (&storage::RegisteredMod, String)> =
            HashMap::new();
        for (entry, path) in registered.iter().zip(verified) {
            let Some(path) = path else {
                continue;
            };
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
            {
                continue;
            }
            let project = entry.project();
            let candidate = super::model::Candidate {
                key: super::model::ReleaseKey {
                    project: project.clone(),
                    release_id: entry.release_id.clone(),
                },
                dependencies: entry.dependencies()?,
            };
            if let Some(previous) = installed.get(&project) {
                if previous.key.release_id != entry.release_id
                    || previous.dependencies != candidate.dependencies
                {
                    return Err(ContentError::Invalid(
                        "multiple active releases or conflicting metadata of the same project"
                            .into(),
                    ));
                }
                continue;
            }
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            installed.insert(project.clone(), candidate);
            installed_entries.insert(project, (entry, file_name));
        }

        let timeout_secs = 90_u64.saturating_add((selections.len() as u64 / 4).min(210));
        let deadline = Duration::from_secs(timeout_secs);
        let resolve_fut = async {
            if partial {
                Box::pin(catalog_plan::resolve_partial_with_installed(
                    catalog,
                    &selections,
                    &compatibility,
                    installed.clone(),
                    &cancel,
                ))
                .await
            } else {
                Box::pin(catalog_plan::resolve_with_installed(
                    catalog,
                    &selections,
                    &compatibility,
                    installed.clone(),
                ))
                .await
            }
        };
        let resolved = Box::pin(cancel.run(async_std::future::timeout(deadline, resolve_fut)))
            .await?
            .map_err(|_| ContentError::Timeout(deadline))??;

        let all_releases = resolved.releases;
        let metadata = resolved.metadata;
        let issues = resolved.issues;
        let issue_projects: HashSet<ProjectKey> =
            issues.iter().map(|i| i.project.clone()).collect();

        // Collect all dependency edges among newly resolved releases and installed seeds
        // reachable from the user-selected roots.
        let mut forward_deps: HashMap<ProjectKey, Vec<ProjectKey>> = HashMap::new();
        for release in &all_releases {
            let mut deps = Vec::new();
            for dep in &release.dependencies {
                if dep.kind == DependencyKind::Required && !deps.contains(&dep.project) {
                    deps.push(dep.project.clone());
                }
            }
            forward_deps.insert(release.key.project.clone(), deps);
        }
        for (proj, cand) in &installed {
            let mut deps = Vec::new();
            for dep in &cand.dependencies {
                if dep.kind == DependencyKind::Required && !deps.contains(&dep.project) {
                    deps.push(dep.project.clone());
                }
            }
            forward_deps.entry(proj.clone()).or_insert(deps);
        }

        let mut reachable_from_roots = HashSet::new();
        let mut bfs: VecDeque<ProjectKey> = roots
            .iter()
            .filter(|r| !issue_projects.contains(*r))
            .cloned()
            .collect();
        while let Some(node) = bfs.pop_front() {
            if !reachable_from_roots.insert(node.clone()) {
                continue;
            }
            if let Some(children) = forward_deps.get(&node) {
                for child in children {
                    bfs.push_back(child.clone());
                }
            }
        }

        let mut reverse_deps: HashMap<ProjectKey, Vec<ProjectKey>> = HashMap::new();
        for parent in &reachable_from_roots {
            if let Some(children) = forward_deps.get(parent) {
                for child in children {
                    let parents = reverse_deps.entry(child.clone()).or_default();
                    if !parents.contains(parent) {
                        parents.push(parent.clone());
                    }
                }
            }
        }

        let mut items = Vec::new();
        for (project, (entry, file_name)) in &installed_entries {
            if !roots.contains(project) || issue_projects.contains(project) {
                continue;
            }
            let meta = metadata.get(project);
            let cas = super::store::storage::preview_stats_by_sha256(
                &self.db,
                &self.store,
                &entry.object_sha256,
                entry.size_bytes.max(0) as u64,
            )
            .await?;
            items.push(PreviewItem {
                title: meta
                    .map(|m| m.title.clone())
                    .unwrap_or_else(|| project.project_id.clone()),
                version_number: entry.release_id.clone(),
                author: meta
                    .map(|m| m.author.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| project.provider.slug().to_owned()),
                summary: meta.map(|m| m.summary.clone()).unwrap_or_default(),
                icon_url: meta.and_then(|m| m.icon_url.clone()),
                file_name: file_name.clone(),
                project: project.clone(),
                release_id: entry.release_id.clone(),
                is_root: true,
                dependencies: forward_deps.get(project).cloned().unwrap_or_default(),
                required_by: reverse_deps.get(project).cloned().unwrap_or_default(),
                size_bytes: entry.size_bytes.max(0) as u64,
                already_installed: true,
                cas,
            });
        }

        let mut names = HashSet::new();
        let mut releases = Vec::new();
        let scan_dir = directory.clone();
        let existing_mod_names: Option<(
            Arc<files::directory::Directory>,
            HashSet<std::ffi::OsString>,
            HashSet<String>,
        )> = async_std::task::spawn_blocking(move || -> Result<_> {
            let Some(mods) = scan_dir.open_optional(std::path::Path::new("mods"))? else {
                return Ok(None);
            };
            let raw_entries = mods.entry_names()?;
            let lower_entries: HashSet<String> = raw_entries
                .iter()
                .map(|e| e.to_string_lossy().to_lowercase())
                .collect();
            let entries: HashSet<std::ffi::OsString> = raw_entries.into_iter().collect();
            Ok(Some((mods, entries, lower_entries)))
        })
        .await?;

        for release in all_releases {
            cancel.check()?;
            files::portable_name::validate_file_name(&release.file.file_name)?;
            // Переносимое консервативное ограничение для создаваемых имён.
            if !names.insert(release.file.file_name.to_lowercase()) {
                return Err(ContentError::Invalid(
                    "different projects create the same file name".into(),
                ));
            }
            let relative = std::path::Path::new("mods").join(&release.file.file_name);
            let already_installed = match &existing_mod_names {
                Some((mods_dir, entry_set, lower_set))
                    if lower_set.contains(&release.file.file_name.to_lowercase()) =>
                {
                    let exact_name_present =
                        entry_set.contains(std::ffi::OsStr::new(&release.file.file_name));
                    let archive = release.file.clone();
                    let mods_arc = Arc::clone(mods_dir);
                    let instance_directory = directory.clone();
                    let check_cancel = cancel.clone();
                    async_std::task::spawn_blocking(move || -> Result<bool> {
                        use std::{ffi::OsStr, io, path::Path};
                        let name = OsStr::new(&archive.file_name);
                        let opened = match mods_arc.open_file(name) {
                            Ok(opened) => opened,
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                                return Ok(false);
                            }
                            Err(error) => return Err(error.into()),
                        };
                        if !exact_name_present {
                            return Err(ContentError::AmbiguousBinding {
                                path: Path::new("mods").join(name),
                            });
                        }
                        let (actual, stamp) =
                            files::digest::digest_open_file(&opened, &check_cancel, |_, _| Ok(()))?;
                        let Some(fresh_mods) =
                            instance_directory.open_optional(Path::new("mods"))?
                        else {
                            return Ok(false);
                        };
                        super::file_evidence::FileEvidence::new(
                            fresh_mods,
                            archive.file_name.clone(),
                            opened,
                            stamp,
                        )?;
                        if !archive.matches(&actual) {
                            return Err(ContentError::Invalid(format!(
                                "{} already exists with different bytes",
                                archive.file_name
                            )));
                        }
                        Ok(true)
                    })
                    .await?
                }
                _ => false,
            };
            let owner = owners.get(relative.as_path()).copied();
            if owner.is_some_and(|entry| {
                entry.project() != release.key.project || entry.release_id != release.key.release_id
            }) {
                return Err(ContentError::Invalid(
                    "the destination is already registered to another release".into(),
                ));
            }
            let existing = owners
                .values()
                .any(|entry| entry.project() == release.key.project);
            if existing && !already_installed {
                return Err(ContentError::Invalid(
                    "another release of the project is already installed".into(),
                ));
            }
            let cas = super::store::storage::preview_stats(
                &self.db,
                &self.store,
                release.file.sha1.as_deref(),
                release.file.sha512.as_deref(),
                release.file.size_bytes,
                already_installed,
            )
            .await?;
            let project = &release.key.project;
            let meta = metadata.get(project);
            items.push(PreviewItem {
                title: meta
                    .map(|m| m.title.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| release.title.clone()),
                version_number: release.display_version().to_owned(),
                author: meta
                    .map(|m| m.author.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| project.provider.slug().to_owned()),
                summary: meta.map(|m| m.summary.clone()).unwrap_or_default(),
                icon_url: meta.and_then(|m| m.icon_url.clone()),
                file_name: release.file.file_name.clone(),
                project: project.clone(),
                release_id: release.key.release_id.clone(),
                is_root: roots.contains(project),
                dependencies: forward_deps.get(project).cloned().unwrap_or_default(),
                required_by: reverse_deps.get(project).cloned().unwrap_or_default(),
                size_bytes: release.file.size_bytes,
                already_installed,
                cas,
            });
            if !already_installed
                || owner.is_none_or(|entry| std::path::Path::new(&entry.relative_path) != relative)
            {
                releases.push(install::PlannedRelease {
                    release,
                    adopt_existing: already_installed,
                });
            }
        }
        if super::inventory::snapshot_in(directory).await?.signature != snapshot.signature {
            return Err(ContentError::StalePlan(StalePlanReason::InventoryChanged));
        }
        let current = storage::registered_mods(&self.db, instance).await?;
        if storage::registered_signature(&current)? != registered_signature {
            return Err(ContentError::StalePlan(
                StalePlanReason::RegisteredContentChanged,
            ));
        }
        let signature = snapshot.signature;
        let root_count = items.iter().filter(|i| i.is_root).count();
        let dependency_count = items
            .iter()
            .filter(|i| !i.is_root && reachable_from_roots.contains(&i.project))
            .count();
        let reused_bytes = items.iter().map(|i| i.cas.reused_bytes).sum();
        let download_bytes = items.iter().map(|i| i.cas.additional_bytes).sum();

        let preview = InstallPreview {
            id: Uuid::new_v4(),
            instance_id: instance,
            root_count,
            dependency_count,
            download_bytes,
            reused_bytes,
            items,
            issues,
        };
        let mut plans = self
            .plans
            .lock()
            .map_err(|_| ContentError::Invalid("Plan lock poisoned".into()))?;
        admit_plan(
            &mut plans,
            preview.id,
            StoredPlan {
                preview: preview.clone(),
                releases,
                signature,
                registered_signature,
                compatibility,
                created: Instant::now(),
            },
            |plan| plan.preview.instance_id,
            |plan| plan.created,
        );
        Ok(preview)
    }

    pub fn start_install(self: &Arc<Self>, plan_id: Uuid) -> Result<Uuid> {
        let mut plans = self
            .plans
            .lock()
            .map_err(|_| ContentError::Invalid("Plan lock poisoned".into()))?;
        plans.retain(|_, plan| plan.created.elapsed() < PLAN_TTL);
        let plan = plans
            .get(&plan_id)
            .ok_or(ContentError::StalePlan(StalePlanReason::Expired))?;
        if !plan.preview.issues.is_empty() {
            return Err(ContentError::Invalid(
                "remove incompatible mods from the installation plan before installing".into(),
            ));
        }
        if plan.releases.is_empty() {
            return Err(ContentError::Invalid(
                "all selected files are already installed".into(),
            ));
        }
        let instance = plan.preview.instance_id;
        let activity = self
            .activity
            .reserve_content_change(instance)
            .map_err(ContentError::from)?;
        let cancel = Cancel::default();
        let ticket = self
            .tasks
            .admit("content installation", Some(cancel.clone()))?;
        let id = Uuid::new_v4();
        use crate::data::registry::operation::message::stage::OperationStage;
        let operation = self
            .operations
            .begin_for(
                format!("instance.content.install:{}", instance.get()),
                vec![
                    OperationStage::DownloadContent,
                    OperationStage::PublishContent,
                ],
                crate::operations::OperationSubject::ContentInstall {
                    instance,
                    installation: id,
                },
            )
            .owned_worker();
        let operation_id = operation.id();
        {
            let mut jobs = self
                .jobs
                .lock()
                .map_err(|_| ContentError::Invalid("Job lock poisoned".into()))?;
            jobs.admit(
                id,
                Job {
                    snapshot: ContentJobSnapshot {
                        operation_id,
                        id,
                        instance_id: instance,
                        phase: ContentPhase::Downloading,
                        completed_files: 0,
                        total_files: plan.releases.len(),
                        error: None,
                        cause: None,
                        finished_at: None,
                    },
                    cancel: cancel.clone(),
                    created: Instant::now(),
                    completed: None,
                },
            )?;
        }
        let plan = plans
            .remove(&plan_id)
            .ok_or(ContentError::StalePlan(StalePlanReason::Expired))?;
        drop(plans);
        let service = self.clone();
        ticket.spawn(async move {
            // Job владеет activity, а не GUI Task: закрытие страницы не даёт
            // запустить игру посередине установки и не теряет результат.
            let _activity = activity;
            let _terminal = TerminalGuard { jobs: service.jobs.clone(), id };
            use crate::data::registry::operation::message::status::Outcome;
            operation.start_stage_determinable(OperationStage::DownloadContent);
            #[cfg(test)]
            install::checkpoints::wait(plan.preview.id, "starting-install").await;
            let result = std::panic::AssertUnwindSafe(service.execute_plan(id, plan, &cancel, &operation)).catch_unwind().await
                .unwrap_or_else(|_| Err(ContentError::WorkerPanicked));
            let mut error = result.err().map(Arc::new);
            if error.is_some() {
                // Ensure any orphaned 'preparing' row (e.g. from worker panic or transient
                // discard failure) is released before recovery checks so the instance and
                // global CAS GC are never permanently locked out.
                if let Err(discard_error) = storage::discard_preparation(&service.db, id).await {
                    tracing::warn!(%id, %discard_error, "could not discard preparation after worker error");
                }
                match recovery::recover_at(
                    &service.db,
                    &service.paths,
                    &service.instances,
                    Some(instance),
                    &service.store,
                    Some(&service._layout_lease),
                )
                .await
                {
                    Ok(failures) => {
                        if let Some(failure) = failures.into_iter().next() {
                            error = Some(Arc::new(failure.error));
                        } else if storage::operation_completed(&service.db, id)
                            .await
                            .unwrap_or(false)
                        {
                            error = None;
                        }
                    }
                    Err(recovery_error) => error = Some(Arc::new(recovery_error)),
                }
            }
            let mut phase = terminal_phase(error.as_deref(), ContentPhase::Publishing);
            if let Ok(mut jobs) = service.jobs.lock() {
                if let Some(job) = jobs.active.get(&id) {
                    phase = terminal_phase(error.as_deref(), job.snapshot.phase);
                    jobs.finish(id, phase, error.clone());
                }
            }
            let outcome = if error.is_none() {
                Outcome::Completed
            } else if phase == ContentPhase::Cancelled {
                Outcome::Cancelled
            } else {
                Outcome::Failed
            };
            operation.finish(outcome);
            if error.is_none() {
                if let Err(cleanup_error) = storage::clear_completed(&service.db, Some(id)).await {
                    tracing::warn!(error = %cleanup_error, "completed content journal cleanup failed");
                }
            }
        });
        Ok(id)
    }

    async fn execute_plan(
        &self,
        id: Uuid,
        plan: StoredPlan,
        cancel: &Cancel,
        operation: &crate::data::registry::operation::handle::OperationHandle,
    ) -> Result<()> {
        use crate::data::registry::operation::message::{
            stage::{OperationStage, StageResult},
            status::Outcome,
        };
        let started = Instant::now();
        let publish_started = Mutex::new(Instant::now());
        let (root, compatibility) = self.context(plan.preview.instance_id).await?;
        // Context повторно получен, но установка не меняет версию/loader.
        // Под тем же activity lease другие сценарии не могут менять экземпляр.
        if compatibility != plan.compatibility {
            return Err(ContentError::StalePlan(
                StalePlanReason::CompatibilityChanged,
            ));
        }
        storage::ensure_no_pending(&self.db, plan.preview.instance_id).await?;
        let directory = self.open_instance_directory(&root)?;
        let snapshot = super::inventory::snapshot_in(directory).await?;
        if snapshot.signature != plan.signature {
            return Err(ContentError::StalePlan(StalePlanReason::InventoryChanged));
        }
        let registered = storage::registered_mods(&self.db, plan.preview.instance_id).await?;
        if storage::registered_signature(&registered)? != plan.registered_signature {
            return Err(ContentError::StalePlan(
                StalePlanReason::RegisteredContentChanged,
            ));
        }
        storage::reconcile_registered_mods(&self.db, plan.preview.instance_id, &snapshot).await?;
        self.mod_index
            .watch(&self.db, &self.activity, plan.preview.instance_id, &root);
        let result = install::execute(
            self.db.clone(),
            self.store.clone(),
            plan.preview.instance_id,
            &root,
            id,
            &plan.releases,
            &plan.signature,
            cancel,
            |done, publishing| {
                if publishing {
                    operation.complete_stage(StageResult {
                        stage: OperationStage::DownloadContent,
                        status: Outcome::Completed,
                        duration_secs: started.elapsed().as_secs_f64(),
                        error: None,
                    });
                    if let Ok(mut started) = publish_started.lock() {
                        *started = Instant::now();
                    }
                    operation.start_stage_determinable(OperationStage::PublishContent);
                } else {
                    operation.update_stage(
                        OperationStage::DownloadContent,
                        done,
                        plan.releases.len(),
                        None,
                    );
                }
                if let Ok(mut jobs) = self.jobs.lock() {
                    if let Some(job) = jobs.active.get_mut(&id) {
                        job.snapshot.completed_files = done;
                        if publishing {
                            job.snapshot.phase = ContentPhase::Publishing;
                        }
                    }
                }
            },
        )
        .await;
        if result.is_ok() {
            operation.complete_stage(StageResult {
                stage: OperationStage::PublishContent,
                status: Outcome::Completed,
                duration_secs: publish_started
                    .lock()
                    .map(|started| started.elapsed().as_secs_f64())
                    .unwrap_or(0.0),
                error: None,
            });
        }
        result
    }

    /// Lists publications that must be recovered before launch or reinstall.
    pub async fn pending_recovery(&self, instance: InstanceId) -> Result<Vec<String>> {
        Ok(storage::pending(&self.db, Some(instance))
            .await?
            .into_iter()
            .map(|pending| pending.id)
            .collect())
    }

    /// Tries recovery again after the user resolves a conflicting local file.
    pub async fn retry_recovery(self: &Arc<Self>, instance: InstanceId) -> Result<()> {
        let activity = self
            .activity
            .reserve_content_change(instance)
            .map_err(ContentError::from)?;
        let service = Arc::clone(self);

        // A caller dropping its future must not release the lease mid-publication.
        self.tasks
            .spawn("content recovery", None, async move {
                let _activity = activity;
                let failures = recovery::recover_at(
                    &service.db,
                    &service.paths,
                    &service.instances,
                    Some(instance),
                    &service.store,
                    Some(&service._layout_lease),
                )
                .await?;
                storage::clear_completed_for_instance(&service.db, instance).await?;
                match failures.into_iter().next() {
                    Some(failure) => Err(failure.error),
                    None => Ok(()),
                }
            })
            .map_err(ContentError::Task)?
            .await
            .map_err(ContentError::Task)?
    }

    /// Stops recovery of one pending installation and keeps all files in place.
    pub async fn abandon_recovery(&self, instance: InstanceId, operation: &str) -> Result<()> {
        let activity = self
            .activity
            .reserve_content_change(instance)
            .map_err(ContentError::from)?;
        let db = self.db.clone();
        let operation = operation.to_owned();
        self.tasks
            .spawn("content abandon recovery", None, async move {
                let _activity = activity;
                storage::abandon(&db, instance, &operation).await
            })
            .map_err(ContentError::Task)?
            .await
            .map_err(ContentError::Task)?
    }

    pub fn cancel(&self, id: Uuid) -> Result<()> {
        let jobs = self
            .jobs
            .lock()
            .map_err(|_| ContentError::Invalid("Job lock poisoned".into()))?;
        if jobs.history.records().any(|record| record.id == id) {
            return Ok(());
        }
        let job = jobs.active.get(&id).ok_or(ContentError::JobNotFound(id))?;
        if job.snapshot.phase == ContentPhase::Downloading {
            job.cancel.cancel();
        }
        Ok(())
    }

    pub fn latest_job(&self, instance: InstanceId) -> Option<ContentJobSnapshot> {
        self.jobs.lock().ok()?.latest(instance)
    }

    #[cfg(test)]
    pub(super) fn stored_plan_count(&self) -> usize {
        self.plans.lock().unwrap().len()
    }
}

#[cfg(test)]
mod plan_store_tests {
    use super::*;

    type Entry = (InstanceId, Instant);

    fn admit(plans: &mut HashMap<Uuid, Entry>, instance: i64, created: Instant) -> Uuid {
        let id = Uuid::new_v4();
        admit_plan(plans, id, (instance.into(), created), |e| e.0, |e| e.1);
        id
    }

    #[test]
    fn replanning_one_instance_keeps_only_its_latest_plans() {
        let base = Instant::now();
        let mut plans = HashMap::new();
        let other = admit(&mut plans, 2, base);
        let mut ids = Vec::new();
        for step in 1..=(PLAN_LIMIT * 2) as u64 {
            ids.push(admit(&mut plans, 1, base + Duration::from_millis(step)));
        }
        assert_eq!(plans.len(), PLAN_LIMIT_PER_INSTANCE + 1);
        assert!(plans.contains_key(&other));
        for id in &ids[ids.len() - PLAN_LIMIT_PER_INSTANCE..] {
            assert!(plans.contains_key(id));
        }
    }

    #[test]
    fn overflow_across_instances_evicts_the_oldest_plan_instead_of_failing() {
        let mut plans = HashMap::new();
        let base = Instant::now();
        let oldest = admit(&mut plans, 0, base);
        for instance in 1..PLAN_LIMIT as i64 {
            admit(
                &mut plans,
                instance,
                base + Duration::from_millis(instance as u64),
            );
        }
        assert_eq!(plans.len(), PLAN_LIMIT);
        let newest = admit(&mut plans, PLAN_LIMIT as i64, base + Duration::from_secs(1));
        assert_eq!(plans.len(), PLAN_LIMIT);
        assert!(!plans.contains_key(&oldest));
        assert!(plans.contains_key(&newest));
    }

    #[test]
    fn expired_plans_are_dropped_on_admission() {
        let mut plans = HashMap::new();
        let Some(expired_at) = Instant::now().checked_sub(PLAN_TTL + Duration::from_secs(1)) else {
            return;
        };
        let expired = admit(&mut plans, 1, expired_at);
        admit(&mut plans, 2, Instant::now());
        assert!(!plans.contains_key(&expired));
        assert_eq!(plans.len(), 1);
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn terminal_outcome_uses_failure_cause_not_a_cancelled_token_and_history_keeps_cause() {
        let cancel = Cancel::default();
        cancel.cancel();
        let cause = Arc::new(ContentError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "cancelled",
        )));
        assert_eq!(
            terminal_phase(Some(&cause), ContentPhase::Downloading),
            ContentPhase::Failed
        );
        let cancelled = ContentError::from(crate::utils::cancellation::Cancelled);
        assert_eq!(
            terminal_phase(Some(&cancelled), ContentPhase::Downloading),
            ContentPhase::Cancelled
        );
        assert_eq!(
            terminal_phase(Some(&cancelled), ContentPhase::Publishing),
            ContentPhase::Failed
        );
        assert_eq!(
            terminal_phase(None, ContentPhase::Publishing),
            ContentPhase::Completed
        );
        let mut jobs = Jobs::new();
        let job = job(Instant::now());
        let id = job.snapshot.id;
        jobs.admit(id, job).unwrap();
        jobs.finish(id, ContentPhase::Failed, Some(cause.clone()));
        let snapshot = jobs.latest(1.into()).unwrap();
        assert!(Arc::ptr_eq(snapshot.cause.as_ref().unwrap(), &cause));
        assert_eq!(snapshot.error, Some(cause.to_string()));
    }

    fn job(created: Instant) -> Job {
        let operations =
            crate::data::registry::operation::OperationRegistry::new(crate::bus::EventBus::new(1));
        let operation = operations.begin("fixture".into(), vec![]);
        Job {
            snapshot: ContentJobSnapshot {
                operation_id: operation.id(),
                id: Uuid::new_v4(),
                instance_id: 1.into(),
                phase: ContentPhase::Downloading,
                completed_files: 0,
                total_files: 1,
                error: None,
                cause: None,
                finished_at: None,
            },
            created,
            cancel: Cancel::default(),
            completed: None,
        }
    }

    #[test]
    fn long_installation_has_full_completion_ttl_for_every_terminal_phase() {
        for phase in [
            ContentPhase::Completed,
            ContentPhase::Failed,
            ContentPhase::Cancelled,
        ] {
            let now = Instant::now();
            let mut job = job(now - Duration::from_secs(7200));
            assert!(job.retained_at(now));
            assert!(job.snapshot.finished_at.is_none());
            job.finish(
                phase,
                Some(Arc::new(ContentError::Invalid("fixture".into()))),
            );
            let completed = job.completed.unwrap();
            assert!(job.snapshot.finished_at.is_some());
            assert!(job.retained_at(completed + Duration::from_secs(3599)));
            assert!(!job.retained_at(completed + Duration::from_secs(3600)));
            assert!(job.created < completed);
        }
    }

    #[test]
    fn full_completed_ring_never_rejects_new_active_jobs_and_active_limit_is_independent() {
        let mut jobs = Jobs::new();
        for _ in 0..1000 {
            let job = job(Instant::now());
            let id = job.snapshot.id;
            jobs.admit(id, job).unwrap();
            jobs.finish(id, ContentPhase::Completed, None);
        }
        assert_eq!(jobs.history.records().count(), HISTORY_LIMIT);
        for _ in 0..ACTIVE_LIMIT {
            let job = job(Instant::now());
            jobs.admit(job.snapshot.id, job).unwrap();
        }
        let extra = job(Instant::now());
        assert!(jobs.admit(extra.snapshot.id, extra).is_err());
        let id = *jobs.active.keys().next().unwrap();
        jobs.finish(id, ContentPhase::Cancelled, None);
        let extra = job(Instant::now());
        jobs.admit(extra.snapshot.id, extra).unwrap();
        assert_eq!(jobs.history.records().count(), HISTORY_LIMIT);
    }

    #[test]
    fn latest_preserves_creation_order_when_an_older_job_finishes_last() {
        let mut jobs = Jobs::new();
        let old = job(Instant::now() - Duration::from_secs(7200));
        let old_id = old.snapshot.id;
        let new = job(Instant::now());
        let new_id = new.snapshot.id;
        jobs.admit(old_id, old).unwrap();
        jobs.admit(new_id, new).unwrap();
        jobs.finish(new_id, ContentPhase::Completed, None);
        jobs.finish(old_id, ContentPhase::Failed, None);
        assert_eq!(jobs.latest(1.into()).unwrap().id, new_id);
        assert_eq!(jobs.active.len(), 0);
    }
}
