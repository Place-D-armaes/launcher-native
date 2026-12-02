//! HTTP-обогащение графа отделено от чистого солвера зависимостей.
use crate::{
    instance::content::{
        api::{PlanIssue, PlanIssueKind},
        catalog::{types::*, ContentCatalog, RequestBudget},
        error::{ContentError, Result},
        model::{Candidate, DependencyKind, ProjectKey},
        resolve::graph::{self, Requirement, ResolveError, RootFailure},
    },
    utils::download::transfer::Cancel,
};
use futures::StreamExt;
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_ROOT_SELECTION: usize = 4096;
const MIN_PLAN_BUDGET: usize = 512;
const MAX_PLAN_BUDGET: usize = 16_384;
const BUDGET_PER_ROOT: usize = 8;
const WAVE_CONCURRENCY: usize = 10;
const STRICT_SOLVER_DECISIONS: usize = 65_536;

// A private seam for deterministic traversal tests; production still uses the bounded adapters.
pub(in crate::instance::content) trait ReleaseCatalog {
    async fn choices(
        &self,
        project: &ProjectKey,
        exact: Option<&str>,
        compatibility: &Compatibility,
        budget: &RequestBudget,
    ) -> Result<Vec<CatalogRelease>>;

    async fn project_metadata(
        &self,
        _projects: &[ProjectKey],
        _budget: &RequestBudget,
    ) -> Result<HashMap<ProjectKey, ProjectMetadata>> {
        Ok(HashMap::new())
    }
}

impl ReleaseCatalog for ContentCatalog {
    async fn choices(
        &self,
        project: &ProjectKey,
        exact: Option<&str>,
        compatibility: &Compatibility,
        budget: &RequestBudget,
    ) -> Result<Vec<CatalogRelease>> {
        if let Some(exact) = exact {
            self.exact_release_bounded(
                project.provider,
                &project.project_id,
                exact,
                compatibility,
                budget,
            )
            .await
            .map(|release| vec![release])
        } else {
            self.releases_bounded(project, compatibility, budget).await
        }
    }

    async fn project_metadata(
        &self,
        projects: &[ProjectKey],
        budget: &RequestBudget,
    ) -> Result<HashMap<ProjectKey, ProjectMetadata>> {
        self.projects_metadata(projects, budget).await
    }
}

pub(in crate::instance::content) struct ResolvedPlan {
    pub releases: Vec<CatalogRelease>,
    pub metadata: HashMap<ProjectKey, ProjectMetadata>,
    pub issues: Vec<PlanIssue>,
}

pub async fn resolve(
    catalog: &ContentCatalog,
    roots: &[ProjectKey],
    compatibility: &Compatibility,
) -> Result<Vec<CatalogRelease>> {
    Ok(resolve_with_installed(
        catalog,
        &roots
            .iter()
            .cloned()
            .map(Requirement::from)
            .collect::<Vec<_>>(),
        compatibility,
        HashMap::new(),
    )
    .await?
    .releases)
}

#[cfg(test)]
async fn resolve_catalog(
    catalog: &impl ReleaseCatalog,
    roots: &[ProjectKey],
    compatibility: &Compatibility,
    installed: HashMap<ProjectKey, Candidate>,
) -> Result<Vec<CatalogRelease>> {
    Ok(resolve_with_installed(
        catalog,
        &roots
            .iter()
            .cloned()
            .map(Requirement::from)
            .collect::<Vec<_>>(),
        compatibility,
        installed,
    )
    .await?
    .releases)
}

struct FetchedGraph {
    releases: HashMap<ProjectKey, Vec<CatalogRelease>>,
    direct_root_errors: HashMap<ProjectKey, String>,
    budget: RequestBudget,
}

async fn fetch_release_graph(
    catalog: &impl ReleaseCatalog,
    roots: &[Requirement],
    compatibility: &Compatibility,
    installed: &HashMap<ProjectKey, Candidate>,
    strict_roots: bool,
    cancel: &Cancel,
) -> Result<FetchedGraph> {
    if roots.is_empty() || roots.len() > MAX_ROOT_SELECTION {
        return Err(ContentError::Invalid(format!(
            "root selection must contain 1 to {MAX_ROOT_SELECTION} projects"
        )));
    }

    let mut queue: VecDeque<(ProjectKey, Option<String>)> = roots
        .iter()
        .map(|root| (root.project.clone(), root.exact_release.clone()))
        .collect();
    for requirement in graph::installed_requirements(installed)? {
        queue.push_back((requirement.project, requirement.exact_release));
    }

    let mut visited = HashSet::new();
    let mut releases: HashMap<ProjectKey, Vec<CatalogRelease>> = HashMap::new();
    let mut direct_root_errors: HashMap<ProjectKey, String> = HashMap::new();
    let budget_limit = roots
        .len()
        .saturating_mul(BUDGET_PER_ROOT)
        .clamp(MIN_PLAN_BUDGET, MAX_PLAN_BUDGET);
    let budget = RequestBudget::with_limit(budget_limit);

    while !queue.is_empty() {
        cancel.check()?;

        let mut wave = Vec::new();
        while let Some((project, exact)) = queue.pop_front() {
            if installed.contains_key(&project) {
                continue;
            }
            if !visited.insert((project.clone(), exact.clone())) {
                continue;
            }
            if exact.as_ref().is_some_and(|id| {
                releases.get(&project).is_some_and(|available| {
                    available
                        .iter()
                        .any(|release| release.key.release_id == *id)
                })
            }) {
                continue;
            }
            wave.push((project, exact));
        }

        if wave.is_empty() {
            break;
        }

        let wave_results: Vec<_> = futures::stream::iter(wave)
            .map(|(project, exact)| {
                let budget_ref = &budget;
                Box::pin(async move {
                    let res = catalog
                        .choices(&project, exact.as_deref(), compatibility, budget_ref)
                        .await;
                    (project, exact, res)
                })
            })
            .buffered(WAVE_CONCURRENCY)
            .collect()
            .await;

        cancel.check()?;

        for (project, exact, res) in wave_results {
            let is_unpinned_root = exact.is_none()
                && roots
                    .iter()
                    .any(|root| root.project == project && root.exact_release.is_none());
            let is_matching_exact_root = exact.is_some()
                && roots
                    .iter()
                    .any(|root| root.project == project && root.exact_release == exact);
            let is_any_root = roots.iter().any(|root| root.project == project);

            let choices = match res {
                Ok(found) if found.is_empty() && is_unpinned_root => {
                    if strict_roots {
                        return Err(missing_release_error(
                            catalog,
                            Requirement {
                                project,
                                exact_release: None,
                            },
                            compatibility,
                            &budget,
                        )
                        .await);
                    }
                    releases.entry(project).or_default();
                    continue;
                }
                Ok(found) => found,
                Err(error @ ContentError::CandidateUnavailable(_)) if is_matching_exact_root => {
                    if strict_roots {
                        return Err(error);
                    }
                    direct_root_errors
                        .entry(project.clone())
                        .or_insert_with(|| error.to_string());
                    releases.entry(project).or_default();
                    continue;
                }
                Err(ContentError::CandidateUnavailable(reason)) if exact.is_some() => {
                    tracing::debug!(%reason, "skipping unavailable exact release");
                    continue;
                }
                Err(ContentError::CandidateUnavailable(reason)) if !strict_roots && is_any_root => {
                    direct_root_errors.entry(project.clone()).or_insert(reason);
                    releases.entry(project).or_default();
                    continue;
                }
                Err(ContentError::Http(404)) if exact.is_some() || !is_any_root => continue,
                Err(ContentError::Http(404)) if !strict_roots && is_any_root => {
                    releases.entry(project).or_default();
                    continue;
                }
                Err(error) => return Err(error),
            };

            let versions = releases.entry(project.clone()).or_default();
            let previously_fetched = if exact.is_none() {
                std::mem::take(versions)
            } else {
                Vec::new()
            };
            for release in choices {
                if exact
                    .as_ref()
                    .is_some_and(|id| release.key.release_id != *id)
                {
                    return Err(ContentError::Invalid(
                        "provider returned a different exact release".into(),
                    ));
                }
                if release.key.project != project {
                    return Err(ContentError::Invalid(
                        "provider returned a release of another project".into(),
                    ));
                }
                for dependency in &release.dependencies {
                    if dependency.kind == DependencyKind::Required {
                        queue.push_back((
                            dependency.project.clone(),
                            dependency.exact_release.clone(),
                        ));
                    }
                }
                if !versions.iter().any(|existing| existing.key == release.key) {
                    versions.push(release);
                }
            }
            // A prior exact lookup must not move that release ahead of the provider's ranking.
            for release in previously_fetched {
                if !versions.iter().any(|existing| existing.key == release.key) {
                    versions.push(release);
                }
            }
        }
    }

    Ok(FetchedGraph {
        releases,
        direct_root_errors,
        budget,
    })
}

pub(in crate::instance::content) async fn resolve_with_installed(
    catalog: &impl ReleaseCatalog,
    roots: &[Requirement],
    compatibility: &Compatibility,
    installed: HashMap<ProjectKey, Candidate>,
) -> Result<ResolvedPlan> {
    let cancel = Cancel::default();
    let fetched =
        fetch_release_graph(catalog, roots, compatibility, &installed, true, &cancel).await?;
    let releases = fetched.releases;
    let budget = fetched.budget;

    let candidates: HashMap<ProjectKey, Vec<Candidate>> = releases
        .iter()
        .map(|(key, list)| {
            (
                key.clone(),
                list.iter().map(CatalogRelease::candidate).collect(),
            )
        })
        .collect();
    let requirements = roots.to_vec();
    let installed_projects: HashSet<_> = installed.keys().cloned().collect();
    let solved = async_std::task::spawn_blocking(move || {
        graph::solve_with_installed(
            &requirements,
            &candidates,
            installed,
            STRICT_SOLVER_DECISIONS,
        )
    })
    .await;
    let selected = match solved {
        Ok(selected) => selected,
        Err(ResolveError::MissingRelease(requirement)) => {
            return Err(missing_release_error(catalog, requirement, compatibility, &budget).await);
        }
        Err(error) => return Err(ContentError::Incompatible(error)),
    };

    let (result, metadata_targets) =
        extract_planned_releases(roots, selected, &installed_projects, &releases, &[]);
    let metadata = catalog
        .project_metadata(&metadata_targets, &budget)
        .await
        .unwrap_or_default();

    Ok(ResolvedPlan {
        releases: result,
        metadata,
        issues: Vec::new(),
    })
}

pub(in crate::instance::content) async fn resolve_partial_with_installed(
    catalog: &impl ReleaseCatalog,
    roots: &[Requirement],
    compatibility: &Compatibility,
    installed: HashMap<ProjectKey, Candidate>,
    cancel: &Cancel,
) -> Result<ResolvedPlan> {
    let fetched =
        fetch_release_graph(catalog, roots, compatibility, &installed, false, cancel).await?;
    cancel.check()?;

    let releases = fetched.releases;
    let direct_root_errors = fetched.direct_root_errors;
    let budget = fetched.budget;

    let candidates: HashMap<ProjectKey, Vec<Candidate>> = releases
        .iter()
        .map(|(key, list)| {
            (
                key.clone(),
                list.iter().map(CatalogRelease::candidate).collect(),
            )
        })
        .collect();
    let requirements = roots.to_vec();
    let installed_projects: HashSet<_> = installed.keys().cloned().collect();

    let partial = async_std::task::spawn_blocking(move || {
        graph::solve_partial_with_installed(&requirements, &candidates, installed)
    })
    .await;

    let partial = match partial {
        Ok(outcome) => outcome,
        Err(ResolveError::MissingRelease(requirement)) => {
            return Err(missing_release_error(catalog, requirement, compatibility, &budget).await);
        }
        Err(error) => return Err(ContentError::Incompatible(error)),
    };

    cancel.check()?;

    let mut extra_meta_targets = Vec::new();
    for (root_proj, failure) in &partial.failed_roots {
        extra_meta_targets.push(root_proj.clone());
        match failure {
            RootFailure::MissingRelease(req) => extra_meta_targets.push(req.project.clone()),
            RootFailure::ConflictWithInstalled(Some(inst)) => extra_meta_targets.push(inst.clone()),
            RootFailure::ConflictWithPeers(peers) => {
                extra_meta_targets.extend(peers.iter().cloned())
            }
            _ => {}
        }
    }

    let (result, metadata_targets) = extract_planned_releases(
        roots,
        partial.selected,
        &installed_projects,
        &releases,
        &extra_meta_targets,
    );

    let metadata = catalog
        .project_metadata(&metadata_targets, &budget)
        .await
        .unwrap_or_default();

    let title_of = |key: &ProjectKey| -> String {
        metadata
            .get(key)
            .map(|m| m.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| key.project_id.clone())
    };

    let mut issues = Vec::with_capacity(partial.failed_roots.len());
    for (root_proj, failure) in partial.failed_roots {
        let root_title = title_of(&root_proj);
        if let Some(direct_reason) = direct_root_errors.get(&root_proj) {
            issues.push(PlanIssue {
                project: root_proj,
                title: root_title,
                reason: direct_reason.clone(),
                kind: PlanIssueKind::IncompatibleMod,
            });
            continue;
        }

        let (reason, kind) = match failure {
            RootFailure::MissingRelease(req) if req.project == root_proj => {
                let version_suffix = req
                    .exact_release
                    .map_or_else(String::new, |id| format!(" (version {id})"));
                (
                    format!(
                        "No compatible release found for \"{root_title}\" on Minecraft {} ({}){version_suffix}",
                        compatibility.minecraft, compatibility.loader
                    ),
                    PlanIssueKind::IncompatibleMod,
                )
            }
            RootFailure::MissingRelease(req) => {
                let dep_title = title_of(&req.project);
                let version_suffix = req
                    .exact_release
                    .map_or_else(String::new, |id| format!(" (required version {id})"));
                (
                    format!(
                        "Requires \"{dep_title}\", which has no compatible release for Minecraft {} ({}){version_suffix}",
                        compatibility.minecraft, compatibility.loader
                    ),
                    PlanIssueKind::MissingDependency {
                        dependency: req.project,
                    },
                )
            }
            RootFailure::ConflictWithInstalled(Some(blocker)) => {
                let blocker_title = title_of(&blocker);
                (
                    format!("Incompatible with installed mod \"{blocker_title}\""),
                    PlanIssueKind::IncompatibleMod,
                )
            }
            RootFailure::ConflictWithInstalled(None) => (
                "Incompatible with an already installed mod in this instance".into(),
                PlanIssueKind::IncompatibleMod,
            ),
            RootFailure::ConflictWithPeers(peers) => {
                let names: Vec<String> = peers
                    .iter()
                    .map(|p| format!("\"{}\"", title_of(p)))
                    .collect();
                let reason = if names.is_empty() {
                    "Conflicts with another queued mod in the installation plan".into()
                } else {
                    format!("Incompatible with {}", names.join(", "))
                };
                (reason, PlanIssueKind::ConflictingMods { peers })
            }
            RootFailure::SelfConflict => (
                "Internal dependency conflict among this mod's required libraries".into(),
                PlanIssueKind::IncompatibleMod,
            ),
            RootFailure::UnsupportedRelation => (
                "Uses an unsupported dependency relation".into(),
                PlanIssueKind::IncompatibleMod,
            ),
            RootFailure::SearchLimit => (
                "Dependency graph is too complex to resolve".into(),
                PlanIssueKind::IncompatibleMod,
            ),
        };

        issues.push(PlanIssue {
            project: root_proj,
            title: root_title,
            reason,
            kind,
        });
    }

    Ok(ResolvedPlan {
        releases: result,
        metadata,
        issues,
    })
}

fn extract_planned_releases(
    roots: &[Requirement],
    selected: HashMap<ProjectKey, Candidate>,
    installed_projects: &HashSet<ProjectKey>,
    releases: &HashMap<ProjectKey, Vec<CatalogRelease>>,
    extra_metadata_targets: &[ProjectKey],
) -> (Vec<CatalogRelease>, Vec<ProjectKey>) {
    let mut result = Vec::new();
    let mut seen_meta = HashSet::new();
    let mut metadata_targets = Vec::new();

    for root in roots {
        if seen_meta.insert(root.project.clone()) {
            metadata_targets.push(root.project.clone());
        }
    }
    for extra in extra_metadata_targets {
        if seen_meta.insert(extra.clone()) {
            metadata_targets.push(extra.clone());
        }
    }

    for candidate in selected.into_values() {
        if seen_meta.insert(candidate.key.project.clone()) {
            metadata_targets.push(candidate.key.project.clone());
        }
        if installed_projects.contains(&candidate.key.project) {
            continue;
        }
        let release = releases
            .get(&candidate.key.project)
            .and_then(|versions| versions.iter().find(|release| release.key == candidate.key))
            .unwrap();
        result.push(release.clone());
    }
    result.sort_by(|left, right| left.file.file_name.cmp(&right.file.file_name));
    (result, metadata_targets)
}

async fn missing_release_error(
    catalog: &impl ReleaseCatalog,
    requirement: Requirement,
    compatibility: &Compatibility,
    budget: &RequestBudget,
) -> ContentError {
    let project = requirement.project;
    let title = catalog
        .project_metadata(std::slice::from_ref(&project), budget)
        .await
        .ok()
        .and_then(|mut metadata| metadata.remove(&project))
        .map_or(project.project_id, |metadata| metadata.title);
    let version = requirement
        .exact_release
        .map_or_else(String::new, |id| format!(" (required version ID: {id})"));
    ContentError::CandidateUnavailable(format!(
        "No compatible release found for \"{title}\" on Minecraft {} ({}){version}",
        compatibility.minecraft, compatibility.loader
    ))
}

#[cfg(test)]
#[path = "catalog_plan_tests.rs"]
mod tests;
