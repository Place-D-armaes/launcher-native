use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::instance::content::model::{Candidate, DependencyKind, ProjectKey};

pub use crate::instance::content::api::InstallSelection as Requirement;

const DEFAULT_PARTIAL_DECISION_LIMIT: usize = 65_536;

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ResolveError {
    #[error("content dependency conflict")]
    Conflict,
    #[error("required content release unavailable: {0:?}")]
    MissingRelease(Requirement),
    #[error("content dependency search limit reached")]
    SearchLimit,
    #[error("unsupported content dependency relation")]
    UnsupportedRelation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootFailure {
    MissingRelease(Requirement),
    ConflictWithInstalled(Option<ProjectKey>),
    ConflictWithPeers(Vec<ProjectKey>),
    SelfConflict,
    UnsupportedRelation,
    SearchLimit,
}

#[derive(Debug, Clone)]
pub struct PartialResolution {
    pub selected: HashMap<ProjectKey, Candidate>,
    pub failed_roots: Vec<(ProjectKey, RootFailure)>,
}

pub fn solve(
    roots: &[Requirement],
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    max_decisions: usize,
) -> Result<HashMap<ProjectKey, Candidate>, ResolveError> {
    solve_with_installed(roots, candidates, HashMap::new(), max_decisions)
}

pub(in crate::instance::content) fn solve_with_installed(
    roots: &[Requirement],
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: HashMap<ProjectKey, Candidate>,
    max_decisions: usize,
) -> Result<HashMap<ProjectKey, Candidate>, ResolveError> {
    let seed_reqs = validate_and_extract_installed(&installed)?;
    let mut all_requirements = Vec::with_capacity(roots.len() + seed_reqs.len());
    let mut seen = HashSet::new();
    for req in roots.iter().chain(seed_reqs.iter()) {
        if seen.insert((req.project.clone(), req.exact_release.clone())) {
            all_requirements.push(req.clone());
        }
    }

    solve_exact_set(&all_requirements, candidates, &installed, max_decisions)
}

pub(in crate::instance::content) fn solve_partial_with_installed(
    roots: &[Requirement],
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: HashMap<ProjectKey, Candidate>,
) -> Result<PartialResolution, ResolveError> {
    let seed_reqs = validate_and_extract_installed(&installed)?;

    // Ensure existing installed mods + their mandatory dependencies are internally valid first.
    if !installed.is_empty() {
        solve_exact_set(
            &seed_reqs,
            candidates,
            &installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        )?;
    }

    // Deduplicate roots by project while detecting conflicting duplicate root pins on the same project.
    let mut ordered_roots: Vec<ProjectKey> = Vec::new();
    let mut root_reqs_by_project: HashMap<ProjectKey, Vec<Requirement>> = HashMap::new();
    for req in roots {
        if !root_reqs_by_project.contains_key(&req.project) {
            ordered_roots.push(req.project.clone());
        }
        let list = root_reqs_by_project.entry(req.project.clone()).or_default();
        if !list.contains(req) {
            list.push(req.clone());
        }
    }

    // Fast path: try solving all roots together first.
    let mut combined_reqs = Vec::new();
    let mut seen = HashSet::new();
    for req in roots.iter().chain(seed_reqs.iter()) {
        if seen.insert((req.project.clone(), req.exact_release.clone())) {
            combined_reqs.push(req.clone());
        }
    }
    if let Ok(selected) = solve_exact_set(
        &combined_reqs,
        candidates,
        &installed,
        DEFAULT_PARTIAL_DECISION_LIMIT,
    ) {
        return Ok(PartialResolution {
            selected,
            failed_roots: Vec::new(),
        });
    }

    // Isolate individually broken roots first (missing transitive dep, conflict with installed, etc.).
    let mut failed_roots: Vec<(ProjectKey, RootFailure)> = Vec::new();
    let mut individually_valid: Vec<ProjectKey> = Vec::new();

    for root_proj in &ordered_roots {
        let mut single_reqs = root_reqs_by_project[root_proj].clone();
        for sr in &seed_reqs {
            if !single_reqs.contains(sr) {
                single_reqs.push(sr.clone());
            }
        }
        match solve_exact_set(
            &single_reqs,
            candidates,
            &installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        ) {
            Ok(_) => individually_valid.push(root_proj.clone()),
            Err(err) => {
                let failure = classify_single_root_error(
                    root_proj,
                    &root_reqs_by_project[root_proj],
                    err,
                    candidates,
                    &installed,
                );
                failed_roots.push((root_proj.clone(), failure));
            }
        }
    }

    if individually_valid.is_empty() {
        let base_selected = if installed.is_empty() {
            HashMap::new()
        } else {
            solve_exact_set(
                &seed_reqs,
                candidates,
                &installed,
                DEFAULT_PARTIAL_DECISION_LIMIT,
            )?
        };
        return Ok(PartialResolution {
            selected: base_selected,
            failed_roots,
        });
    }

    // Try all individually valid roots together; if they succeed, we're done!
    let build_reqs = |projects: &[ProjectKey]| -> Vec<Requirement> {
        let mut reqs = Vec::new();
        let mut seen_r = HashSet::new();
        for p in projects {
            for r in &root_reqs_by_project[p] {
                if seen_r.insert((r.project.clone(), r.exact_release.clone())) {
                    reqs.push(r.clone());
                }
            }
        }
        for sr in &seed_reqs {
            if seen_r.insert((sr.project.clone(), sr.exact_release.clone())) {
                reqs.push(sr.clone());
            }
        }
        reqs
    };

    if let Ok(selected) = solve_exact_set(
        &build_reqs(&individually_valid),
        candidates,
        &installed,
        DEFAULT_PARTIAL_DECISION_LIMIT,
    ) {
        return Ok(PartialResolution {
            selected,
            failed_roots,
        });
    }

    // Peer conflict exists among individually valid roots: build maximal compatible subset in queue order
    // and pinpoint conflicting peer(s) for each rejected root.
    let mut accepted: Vec<ProjectKey> = Vec::with_capacity(individually_valid.len());
    let mut latest_selected: HashMap<ProjectKey, Candidate> = if installed.is_empty() {
        HashMap::new()
    } else {
        solve_exact_set(
            &seed_reqs,
            candidates,
            &installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        )?
    };

    for candidate_root in individually_valid {
        let mut trial = accepted.clone();
        trial.push(candidate_root.clone());
        if let Ok(sol) = solve_exact_set(
            &build_reqs(&trial),
            candidates,
            &installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        ) {
            accepted.push(candidate_root);
            latest_selected = sol;
        } else {
            let peers = find_conflicting_peers(
                &candidate_root,
                &accepted,
                &build_reqs,
                candidates,
                &installed,
            );
            failed_roots.push((candidate_root, RootFailure::ConflictWithPeers(peers)));
        }
    }

    // Preserve original root queue order in `failed_roots`.
    let order_index: HashMap<&ProjectKey, usize> = ordered_roots
        .iter()
        .enumerate()
        .map(|(idx, k)| (k, idx))
        .collect();
    failed_roots.sort_by_key(|(k, _)| order_index.get(k).copied().unwrap_or(usize::MAX));

    Ok(PartialResolution {
        selected: latest_selected,
        failed_roots,
    })
}

fn classify_single_root_error(
    root: &ProjectKey,
    root_reqs: &[Requirement],
    err: ResolveError,
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: &HashMap<ProjectKey, Candidate>,
) -> RootFailure {
    match err {
        ResolveError::MissingRelease(req) => RootFailure::MissingRelease(req),
        ResolveError::UnsupportedRelation => RootFailure::UnsupportedRelation,
        ResolveError::SearchLimit => RootFailure::SearchLimit,
        ResolveError::Conflict => {
            if !installed.is_empty()
                && solve_exact_set(
                    root_reqs,
                    candidates,
                    &HashMap::new(),
                    DEFAULT_PARTIAL_DECISION_LIMIT,
                )
                .is_ok()
            {
                let blocker = find_installed_blocker(root, root_reqs, candidates, installed);
                RootFailure::ConflictWithInstalled(blocker)
            } else {
                RootFailure::SelfConflict
            }
        }
    }
}

fn find_installed_blocker(
    _root: &ProjectKey,
    root_reqs: &[Requirement],
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: &HashMap<ProjectKey, Candidate>,
) -> Option<ProjectKey> {
    for (inst_key, inst_cand) in installed {
        let single_installed = HashMap::from([(inst_key.clone(), inst_cand.clone())]);
        if let Ok(seed_reqs) = validate_and_extract_installed(&single_installed) {
            let mut reqs = root_reqs.to_vec();
            for sr in seed_reqs {
                if !reqs.contains(&sr) {
                    reqs.push(sr);
                }
            }
            if solve_exact_set(
                &reqs,
                candidates,
                &single_installed,
                DEFAULT_PARTIAL_DECISION_LIMIT,
            )
            .is_err()
            {
                return Some(inst_key.clone());
            }
        }
    }
    None
}

fn find_conflicting_peers<F>(
    target: &ProjectKey,
    accepted: &[ProjectKey],
    build_reqs: &F,
    candidates: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: &HashMap<ProjectKey, Candidate>,
) -> Vec<ProjectKey>
where
    F: Fn(&[ProjectKey]) -> Vec<Requirement>,
{
    let mut direct_peers = Vec::new();
    for peer in accepted {
        let pair = [peer.clone(), target.clone()];
        if solve_exact_set(
            &build_reqs(&pair),
            candidates,
            installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        )
        .is_err()
        {
            direct_peers.push(peer.clone());
        }
    }
    if !direct_peers.is_empty() {
        return direct_peers;
    }

    // Multi-way conflict: find one minimal conflict witness via deletion filtering.
    let mut subset = accepted.to_vec();
    let mut idx = 0;
    while idx < subset.len() {
        let mut without = subset.clone();
        without.remove(idx);
        let mut trial = without.clone();
        trial.push(target.clone());
        if solve_exact_set(
            &build_reqs(&trial),
            candidates,
            installed,
            DEFAULT_PARTIAL_DECISION_LIMIT,
        )
        .is_err()
        {
            subset = without;
        } else {
            idx += 1;
        }
    }
    subset
}

/// Fixed seeds must obey the same relation policy as newly selected candidates.
/// Stable order keeps bounded search and catalog traversal independent of HashMap order.
pub(super) fn installed_requirements(
    installed: &HashMap<ProjectKey, Candidate>,
) -> Result<Vec<Requirement>, ResolveError> {
    validate_and_extract_installed(installed)
}

fn validate_and_extract_installed(
    installed: &HashMap<ProjectKey, Candidate>,
) -> Result<Vec<Requirement>, ResolveError> {
    if installed
        .iter()
        .any(|(project, candidate)| *project != candidate.key.project)
    {
        return Err(ResolveError::Conflict);
    }
    let mut seeds: Vec<_> = installed.values().collect();
    seeds.sort_by(|left, right| {
        (
            left.key.project.provider.slug(),
            &left.key.project.project_id,
        )
            .cmp(&(
                right.key.project.provider.slug(),
                &right.key.project.project_id,
            ))
    });
    let mut requirements = Vec::new();
    let mut seen = HashSet::new();
    for candidate in &seeds {
        if candidate
            .dependencies
            .iter()
            .any(|dependency| matches!(dependency.kind, DependencyKind::Unknown(_)))
        {
            return Err(ResolveError::UnsupportedRelation);
        }
        for dependency in &candidate.dependencies {
            if dependency.kind == DependencyKind::Required
                && seen.insert((dependency.project.clone(), dependency.exact_release.clone()))
            {
                if let Some(other) = installed.get(&dependency.project) {
                    if dependency
                        .exact_release
                        .as_ref()
                        .is_some_and(|rel| other.key.release_id != *rel)
                    {
                        return Err(ResolveError::Conflict);
                    }
                }
                requirements.push(Requirement {
                    project: dependency.project.clone(),
                    exact_release: dependency.exact_release.clone(),
                });
            }
        }
    }
    if has_incompatibility(installed) {
        return Err(ResolveError::Conflict);
    }
    Ok(requirements)
}

#[derive(Clone)]
struct IndexedCandidate {
    original: Candidate,
    required: Vec<(usize, Option<String>)>,
    incompatible: Vec<(usize, Option<String>)>,
}

fn intern_project(
    key: &ProjectKey,
    project_keys: &mut Vec<ProjectKey>,
    key_to_id: &mut HashMap<ProjectKey, usize>,
) -> usize {
    if let Some(&id) = key_to_id.get(key) {
        id
    } else {
        let id = project_keys.len();
        project_keys.push(key.clone());
        key_to_id.insert(key.clone(), id);
        id
    }
}

fn solve_exact_set(
    requirements: &[Requirement],
    catalog: &HashMap<ProjectKey, Vec<Candidate>>,
    installed: &HashMap<ProjectKey, Candidate>,
    max_decisions: usize,
) -> Result<HashMap<ProjectKey, Candidate>, ResolveError> {
    if requirements.is_empty() {
        return Ok(installed.clone());
    }

    // Collect deterministic project universe reachable from `installed`, `requirements`, and `catalog`.
    let mut project_keys: Vec<ProjectKey> = Vec::new();
    let mut key_to_id: HashMap<ProjectKey, usize> = HashMap::new();

    for req in requirements {
        intern_project(&req.project, &mut project_keys, &mut key_to_id);
    }
    let mut installed_sorted: Vec<_> = installed.keys().collect();
    installed_sorted.sort_by(|a, b| {
        (a.provider.slug(), &a.project_id).cmp(&(b.provider.slug(), &b.project_id))
    });
    for k in installed_sorted {
        intern_project(k, &mut project_keys, &mut key_to_id);
    }

    // BFS over catalog candidates to intern all reachable projects deterministically.
    let mut bfs_idx = 0;
    while bfs_idx < project_keys.len() {
        let pk = project_keys[bfs_idx].clone();
        bfs_idx += 1;
        if let Some(inst) = installed.get(&pk) {
            for dep in &inst.dependencies {
                if matches!(
                    dep.kind,
                    DependencyKind::Required | DependencyKind::Incompatible
                ) {
                    intern_project(&dep.project, &mut project_keys, &mut key_to_id);
                }
            }
        } else if let Some(list) = catalog.get(&pk) {
            for cand in list {
                for dep in &cand.dependencies {
                    if matches!(
                        dep.kind,
                        DependencyKind::Required | DependencyKind::Incompatible
                    ) {
                        intern_project(&dep.project, &mut project_keys, &mut key_to_id);
                    }
                }
            }
        }
    }

    let n = project_keys.len();
    let mut is_installed = vec![false; n];
    let mut top_reqs_by_proj: Vec<Vec<Option<String>>> = vec![Vec::new(); n];
    for req in requirements {
        let pid = key_to_id[&req.project];
        top_reqs_by_proj[pid].push(req.exact_release.clone());
    }

    // Check top-level requirements against installed seeds first.
    for (pk, cand) in installed {
        let pid = key_to_id[pk];
        is_installed[pid] = true;
        for exact in &top_reqs_by_proj[pid] {
            if let Some(ver) = exact {
                if cand.key.release_id != *ver {
                    return Err(ResolveError::Conflict);
                }
            }
        }
    }

    // Build initial domains and track why any project becomes empty (`MissingRelease`, `UnsupportedRelation`, `Conflict`).
    let mut domains: Vec<Vec<IndexedCandidate>> = vec![Vec::new(); n];
    let mut unsupported_for = vec![false; n];
    let mut missing_for: Vec<Option<Requirement>> = vec![None; n];

    for pid in 0..n {
        let pk = &project_keys[pid];
        if let Some(inst_cand) = installed.get(pk) {
            let mut req_edges = Vec::new();
            let mut inc_edges = Vec::new();
            for dep in &inst_cand.dependencies {
                match dep.kind {
                    DependencyKind::Required => {
                        req_edges.push((key_to_id[&dep.project], dep.exact_release.clone()));
                    }
                    DependencyKind::Incompatible => {
                        inc_edges.push((key_to_id[&dep.project], dep.exact_release.clone()));
                    }
                    _ => {}
                }
            }
            domains[pid].push(IndexedCandidate {
                original: inst_cand.clone(),
                required: req_edges,
                incompatible: inc_edges,
            });
            continue;
        }

        let raw = catalog.get(pk).map_or(&[][..], Vec::as_slice);
        // Check if any top-level requirement on `pid` is completely absent from `raw` before multi-pin filtering.
        for exact in &top_reqs_by_proj[pid] {
            let exists_in_raw = raw.iter().any(|c| {
                c.key.project == *pk && exact.as_ref().is_none_or(|ver| c.key.release_id == *ver)
            });
            if !exists_in_raw && missing_for[pid].is_none() {
                missing_for[pid] = Some(Requirement {
                    project: pk.clone(),
                    exact_release: exact.clone(),
                });
            }
        }

        for cand in raw {
            if cand.key.project != *pk {
                continue;
            }
            if !top_reqs_by_proj[pid]
                .iter()
                .all(|exact| exact.as_ref().is_none_or(|ver| cand.key.release_id == *ver))
            {
                continue;
            }
            if cand
                .dependencies
                .iter()
                .any(|d| matches!(d.kind, DependencyKind::Unknown(_)))
            {
                unsupported_for[pid] = true;
                continue;
            }
            // Prune candidates directly incompatible with fixed `installed` seeds.
            let conflicts_with_installed = cand.dependencies.iter().any(|d| {
                matches!(d.kind, DependencyKind::Incompatible)
                    && installed.get(&d.project).is_some_and(|inst| {
                        d.exact_release
                            .as_ref()
                            .is_none_or(|ver| inst.key.release_id == *ver)
                    })
            }) || installed.values().any(|inst| {
                inst.dependencies.iter().any(|d| {
                    matches!(d.kind, DependencyKind::Incompatible)
                        && d.project == *pk
                        && d.exact_release
                            .as_ref()
                            .is_none_or(|ver| cand.key.release_id == *ver)
                })
            });
            if conflicts_with_installed {
                continue;
            }

            let mut req_edges = Vec::new();
            let mut inc_edges = Vec::new();
            let mut seen_req = HashSet::new();
            for dep in &cand.dependencies {
                match dep.kind {
                    DependencyKind::Required => {
                        let target_id = key_to_id[&dep.project];
                        if seen_req.insert((target_id, dep.exact_release.clone())) {
                            req_edges.push((target_id, dep.exact_release.clone()));
                        }
                    }
                    DependencyKind::Incompatible => {
                        inc_edges.push((key_to_id[&dep.project], dep.exact_release.clone()));
                    }
                    _ => {}
                }
            }
            domains[pid].push(IndexedCandidate {
                original: cand.clone(),
                required: req_edges,
                incompatible: inc_edges,
            });
        }
    }

    // Phase 1: Arc Consistency / Dead-Candidate Pruning O(V + E).
    // Build reverse Required dependency index: `dependents[target]` = list of `parent_pid`s.
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for pid in 0..n {
        for cand in &domains[pid] {
            for &(dep_id, _) in &cand.required {
                if !dependents[dep_id].contains(&pid) {
                    dependents[dep_id].push(pid);
                }
            }
        }
    }

    let mut queue: VecDeque<usize> = (0..n).collect();
    let mut in_queue = vec![true; n];

    while let Some(pid) = queue.pop_front() {
        in_queue[pid] = false;
        if is_installed[pid] || domains[pid].is_empty() {
            continue;
        }
        let before = domains[pid].len();
        let mut first_missing: Option<Requirement> = None;
        let mut saw_unsupported = false;

        let mut current = std::mem::take(&mut domains[pid]);
        let snapshot_self = current.clone();
        current.retain(|cand| {
            for (dep_id, exact) in &cand.required {
                let target_domain = if *dep_id == pid {
                    &snapshot_self
                } else {
                    &domains[*dep_id]
                };
                let dep_has_match = target_domain.iter().any(|dc| {
                    exact
                        .as_ref()
                        .is_none_or(|ver| dc.original.key.release_id == *ver)
                });
                if !dep_has_match {
                    if unsupported_for[*dep_id] && target_domain.is_empty() {
                        saw_unsupported = true;
                    } else if first_missing.is_none() {
                        if let Some(child_missing) = &missing_for[*dep_id] {
                            first_missing = Some(child_missing.clone());
                        } else {
                            // Distinguish unavailable exact release in raw catalog from conflict with top-level pin.
                            let dep_pk = &project_keys[*dep_id];
                            let raw_has_exact = catalog
                                .get(dep_pk)
                                .map_or(&[][..], Vec::as_slice)
                                .iter()
                                .any(|raw_c| {
                                    raw_c.key.project == *dep_pk
                                        && exact
                                            .as_ref()
                                            .is_none_or(|ver| raw_c.key.release_id == *ver)
                                });
                            if !raw_has_exact {
                                first_missing = Some(Requirement {
                                    project: dep_pk.clone(),
                                    exact_release: exact.clone(),
                                });
                            }
                        }
                    }
                    return false;
                }
            }
            true
        });
        domains[pid] = current;

        if domains[pid].len() < before {
            if domains[pid].is_empty() {
                if saw_unsupported && missing_for[pid].is_none() {
                    unsupported_for[pid] = true;
                }
                if missing_for[pid].is_none() {
                    missing_for[pid] = first_missing;
                }
            }
            for &parent_id in &dependents[pid] {
                if !in_queue[parent_id] {
                    in_queue[parent_id] = true;
                    queue.push_back(parent_id);
                }
            }
        }
    }

    // Check if any top-level requirement already has an empty domain after Arc Consistency!
    // Respect `max_decisions == 0` when at least one non-installed requirement must be decided.
    let has_unassigned_req = requirements
        .iter()
        .any(|req| !is_installed[key_to_id[&req.project]]);
    if max_decisions == 0 && has_unassigned_req {
        // Still check immediate MissingRelease / UnsupportedRelation? Wait: existing test
        // `decision_limit_is_not_reported_as_conflict` passes 1 valid candidate and `max_decisions = 0`
        // expecting `ResolveError::SearchLimit`!
        let all_top_non_empty = requirements
            .iter()
            .all(|req| !domains[key_to_id[&req.project]].is_empty());
        if all_top_non_empty {
            return Err(ResolveError::SearchLimit);
        }
    }

    for req in requirements {
        let pid = key_to_id[&req.project];
        if domains[pid].is_empty() {
            if unsupported_for[pid] {
                return Err(ResolveError::UnsupportedRelation);
            }
            if let Some(missing) = &missing_for[pid] {
                return Err(ResolveError::MissingRelease(missing.clone()));
            }
            return Err(ResolveError::Conflict);
        }
    }

    // Phase 2: Decompose non-installed reachable projects into weakly connected components
    // over `Required` and `Incompatible` edges. (`installed` seeds have fixed size 1 and
    // were already validated & pruned against all candidates, so they don't couple components!)
    let mut reachable = vec![false; n];
    let mut r_queue: VecDeque<usize> = VecDeque::new();
    for req in requirements {
        let pid = key_to_id[&req.project];
        if !is_installed[pid] && !reachable[pid] {
            reachable[pid] = true;
            r_queue.push_back(pid);
        }
    }
    while let Some(pid) = r_queue.pop_front() {
        for cand in &domains[pid] {
            for &(dep_id, _) in &cand.required {
                if !is_installed[dep_id] && !reachable[dep_id] {
                    reachable[dep_id] = true;
                    r_queue.push_back(dep_id);
                }
            }
        }
    }

    let mut undirected: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut add_edge = |u: usize, v: usize| {
        if u != v && reachable[u] && reachable[v] {
            if !undirected[u].contains(&v) {
                undirected[u].push(v);
            }
            if !undirected[v].contains(&u) {
                undirected[v].push(u);
            }
        }
    };
    for pid in 0..n {
        if !reachable[pid] {
            continue;
        }
        for cand in &domains[pid] {
            for &(dep_id, _) in &cand.required {
                add_edge(pid, dep_id);
            }
            for &(inc_id, _) in &cand.incompatible {
                add_edge(pid, inc_id);
            }
        }
    }

    // Build reverse incompatibility lookup so checking `Incompatible` on assignment is O(deg) not O(|selected|).
    let mut reverse_incompatible: Vec<Vec<(usize, usize, Option<String>)>> = vec![Vec::new(); n];
    for pid in 0..n {
        if !reachable[pid] {
            continue;
        }
        for (c_idx, cand) in domains[pid].iter().enumerate() {
            for (inc_target, exact) in &cand.incompatible {
                if reachable[*inc_target] {
                    reverse_incompatible[*inc_target].push((pid, c_idx, exact.clone()));
                }
            }
        }
    }

    let mut selected_out: HashMap<ProjectKey, Candidate> = installed.clone();
    let mut comp_visited = vec![false; n];
    let mut decisions_left = max_decisions;

    // Iterate components in order of top-level requirements.
    for req in requirements {
        let start = key_to_id[&req.project];
        if is_installed[start] || comp_visited[start] {
            continue;
        }
        let mut comp_nodes = Vec::new();
        let mut cq = VecDeque::from([start]);
        comp_visited[start] = true;
        while let Some(u) = cq.pop_front() {
            comp_nodes.push(u);
            for &v in &undirected[u] {
                if !comp_visited[v] {
                    comp_visited[v] = true;
                    cq.push_back(v);
                }
            }
        }

        let in_comp: HashSet<usize> = comp_nodes.iter().copied().collect();
        let has_any_incompat: Vec<bool> = (0..n)
            .map(|pid| {
                !reverse_incompatible[pid].is_empty()
                    || domains[pid].iter().any(|c| !c.incompatible.is_empty())
            })
            .collect();
        let mut solver = ComponentSolver {
            domains: &domains,
            reverse_incompatible: &reverse_incompatible,
            has_any_incompat: &has_any_incompat,
            is_installed: &is_installed,
            in_comp: &in_comp,
            assigned: vec![None; n],
            reqs_by_pid: vec![Vec::new(); n],
            req_trail: Vec::new(),
            order_queue: Vec::new(),
            decisions_left: &mut decisions_left,
            missing_seen: None,
            project_keys: &project_keys,
            catalog,
        };

        for r in requirements {
            let pid = key_to_id[&r.project];
            if in_comp.contains(&pid) {
                solver.push_req(pid, r.exact_release.clone(), 0);
            }
        }

        match solver.search(1)? {
            Some(()) => {
                for &pid in &comp_nodes {
                    if let Some((c_idx, _)) = solver.assigned[pid] {
                        selected_out.insert(
                            project_keys[pid].clone(),
                            domains[pid][c_idx].original.clone(),
                        );
                    }
                }
            }
            None => {
                if let Some(missing) = solver.missing_seen {
                    return Err(ResolveError::MissingRelease(missing));
                }
                return Err(ResolveError::Conflict);
            }
        }
    }

    Ok(selected_out)
}

#[derive(Clone)]
struct VarPin {
    exact_release: Option<String>,
    introduced_at: usize,
}

struct ComponentSolver<'a> {
    domains: &'a [Vec<IndexedCandidate>],
    reverse_incompatible: &'a [Vec<(usize, usize, Option<String>)>],
    has_any_incompat: &'a [bool],
    is_installed: &'a [bool],
    in_comp: &'a HashSet<usize>,
    /// `assigned[pid] = Some((candidate_idx, decision_level))`
    assigned: Vec<Option<(usize, usize)>>,
    reqs_by_pid: Vec<Vec<VarPin>>,
    /// `(pid, was_first_req_for_pid)` so truncation restores both `reqs_by_pid` and `order_queue`.
    req_trail: Vec<(usize, bool)>,
    order_queue: Vec<usize>,
    decisions_left: &'a mut usize,
    missing_seen: Option<Requirement>,
    project_keys: &'a [ProjectKey],
    catalog: &'a HashMap<ProjectKey, Vec<Candidate>>,
}

impl<'a> ComponentSolver<'a> {
    fn push_req(&mut self, pid: usize, exact_release: Option<String>, introduced_at: usize) {
        let first_for_pid = self.reqs_by_pid[pid].is_empty();
        self.reqs_by_pid[pid].push(VarPin {
            exact_release,
            introduced_at,
        });
        if first_for_pid {
            self.order_queue.push(pid);
        }
        self.req_trail.push((pid, first_for_pid));
    }

    fn truncate_reqs(&mut self, target_trail_len: usize) {
        while self.req_trail.len() > target_trail_len {
            let (pid, was_first) = self.req_trail.pop().unwrap();
            self.reqs_by_pid[pid].pop();
            if was_first {
                let popped = self.order_queue.pop();
                debug_assert_eq!(popped, Some(pid));
            }
        }
    }

    /// Returns `Ok(Some(()))` when solved, or `Ok(None)` after recording conflict levels in `out_conflicts`.
    fn search(&mut self, depth: usize) -> Result<Option<()>, ResolveError> {
        let mut dummy = BTreeSet::new();
        self.search_cbj(depth, &mut dummy)
    }

    fn search_cbj(
        &mut self,
        depth: usize,
        out_conflicts: &mut BTreeSet<usize>,
    ) -> Result<Option<()>, ResolveError> {
        // Select next unassigned required project:
        // 1. Fail-first if any required unassigned project currently has 0 eligible candidates;
        // 2. Unit-propagate if any required unassigned project has an explicit `exact_release` pin;
        // 3. Otherwise follow deterministic requirement order in O(1) without scanning all domains.
        let mut first_unassigned: Option<usize> = None;
        let mut pinned_unassigned: Option<usize> = None;
        let mut dead_unassigned: Option<usize> = None;

        for &pid in &self.order_queue {
            if self.assigned[pid].is_some() {
                continue;
            }
            if first_unassigned.is_none() {
                first_unassigned = Some(pid);
            }
            let has_pin = self.reqs_by_pid[pid]
                .iter()
                .any(|r| r.exact_release.is_some());
            if has_pin || self.has_any_incompat[pid] {
                if !self.has_any_eligible(pid) {
                    dead_unassigned = Some(pid);
                    break;
                }
                if has_pin && pinned_unassigned.is_none() {
                    pinned_unassigned = Some(pid);
                }
            }
        }

        let Some(next_pid) = dead_unassigned.or(pinned_unassigned).or(first_unassigned) else {
            return Ok(Some(()));
        };

        let min_intro_level = self.reqs_by_pid[next_pid]
            .iter()
            .map(|r| r.introduced_at)
            .min()
            .unwrap_or(0);
        let mut conflict_set: BTreeSet<usize> = BTreeSet::new();
        conflict_set.insert(min_intro_level);

        let domain = &self.domains[next_pid];
        let mut any_satisfied_pins = false;

        for (c_idx, cand) in domain.iter().enumerate() {
            // 1. Check active requirements on `next_pid`.
            let mut pin_failed = false;
            for req in &self.reqs_by_pid[next_pid] {
                if let Some(ver) = &req.exact_release {
                    if cand.original.key.release_id != *ver {
                        conflict_set.insert(req.introduced_at);
                        pin_failed = true;
                    }
                }
            }
            if pin_failed {
                continue;
            }
            any_satisfied_pins = true;

            // 2. Check `Incompatible` with already-assigned candidates (both directions).
            let mut inc_failed = false;
            if self.has_any_incompat[next_pid] {
                for (inc_proj, exact) in &cand.incompatible {
                    if let Some((other_c_idx, other_level)) = self.assigned[*inc_proj] {
                        let other_cand = &self.domains[*inc_proj][other_c_idx];
                        if exact
                            .as_ref()
                            .is_none_or(|ver| other_cand.original.key.release_id == *ver)
                        {
                            conflict_set.insert(other_level);
                            inc_failed = true;
                        }
                    }
                }
                for (other_pid, other_c_idx, exact) in &self.reverse_incompatible[next_pid] {
                    if let Some((assigned_c_idx, other_level)) = self.assigned[*other_pid] {
                        if assigned_c_idx == *other_c_idx
                            && exact
                                .as_ref()
                                .is_none_or(|ver| cand.original.key.release_id == *ver)
                        {
                            conflict_set.insert(other_level);
                            inc_failed = true;
                        }
                    }
                }
            }
            if inc_failed {
                continue;
            }

            if *self.decisions_left == 0 {
                return Err(ResolveError::SearchLimit);
            }
            *self.decisions_left -= 1;

            // 3. Forward-check `cand.required` against already-assigned variables before recursing.
            let prev_trail_len = self.req_trail.len();
            let mut forward_conflict: Option<usize> = None;
            for (dep_id, exact) in &cand.required {
                if self.is_installed[*dep_id] {
                    if let Some(ver) = exact {
                        if self.domains[*dep_id][0].original.key.release_id != *ver {
                            forward_conflict = Some(0);
                            break;
                        }
                    }
                    continue;
                }
                if !self.in_comp.contains(dep_id) {
                    continue;
                }
                if let Some((dep_c_idx, dep_level)) = self.assigned[*dep_id] {
                    if let Some(ver) = exact {
                        if self.domains[*dep_id][dep_c_idx].original.key.release_id != *ver {
                            forward_conflict = Some(dep_level);
                            break;
                        }
                    }
                } else {
                    self.push_req(*dep_id, exact.clone(), depth);
                }
            }

            if let Some(conf_level) = forward_conflict {
                self.truncate_reqs(prev_trail_len);
                conflict_set.insert(conf_level);
                continue;
            }

            self.assigned[next_pid] = Some((c_idx, depth));
            let mut child_conflicts = BTreeSet::new();
            let res = self.search_cbj(depth + 1, &mut child_conflicts)?;
            if res.is_some() {
                return Ok(Some(()));
            }

            // Undo trail.
            self.assigned[next_pid] = None;
            self.truncate_reqs(prev_trail_len);

            // Conflict-Directed Backjumping: if child failure did not depend on `depth`,
            // no other candidate of `next_pid` can resolve `child_conflicts`!
            if !child_conflicts.contains(&depth) {
                *out_conflicts = child_conflicts;
                return Ok(None);
            }
            child_conflicts.remove(&depth);
            conflict_set.extend(child_conflicts);
        }

        if !any_satisfied_pins && self.missing_seen.is_none() {
            let pk = &self.project_keys[next_pid];
            let raw = self.catalog.get(pk).map_or(&[][..], Vec::as_slice);
            if let Some(missing_req) = self.reqs_by_pid[next_pid].iter().find(|r| {
                !raw.iter().any(|rc| {
                    rc.key.project == *pk
                        && r.exact_release
                            .as_ref()
                            .is_none_or(|ver| rc.key.release_id == *ver)
                })
            }) {
                self.missing_seen = Some(Requirement {
                    project: pk.clone(),
                    exact_release: missing_req.exact_release.clone(),
                });
            }
        }

        *out_conflicts = conflict_set;
        Ok(None)
    }

    fn has_any_eligible(&self, pid: usize) -> bool {
        let pins = &self.reqs_by_pid[pid];
        let check_inc = self.has_any_incompat[pid];
        self.domains[pid].iter().any(|cand| {
            let pins_ok = pins.iter().all(|req| {
                req.exact_release
                    .as_ref()
                    .is_none_or(|ver| cand.original.key.release_id == *ver)
            });
            if !pins_ok {
                return false;
            }
            if !check_inc {
                return true;
            }
            let fwd_inc = cand.incompatible.iter().any(|(inc_proj, exact)| {
                self.assigned[*inc_proj].is_some_and(|(other_c_idx, _)| {
                    let other_cand = &self.domains[*inc_proj][other_c_idx];
                    exact
                        .as_ref()
                        .is_none_or(|ver| other_cand.original.key.release_id == *ver)
                })
            });
            if fwd_inc {
                return false;
            }
            let rev_inc =
                self.reverse_incompatible[pid]
                    .iter()
                    .any(|(other_pid, other_c_idx, exact)| {
                        self.assigned[*other_pid].is_some_and(|(assigned_c_idx, _)| {
                            assigned_c_idx == *other_c_idx
                                && exact
                                    .as_ref()
                                    .is_none_or(|ver| cand.original.key.release_id == *ver)
                        })
                    });
            !rev_inc
        })
    }
}

fn has_incompatibility(selected: &HashMap<ProjectKey, Candidate>) -> bool {
    selected.values().any(|candidate| {
        candidate.dependencies.iter().any(|dependency| {
            matches!(dependency.kind, DependencyKind::Incompatible)
                && selected.get(&dependency.project).is_some_and(|other| {
                    dependency
                        .exact_release
                        .as_ref()
                        .is_none_or(|release| other.key.release_id == *release)
                })
        })
    })
}

#[cfg(test)]
mod scale_tests {
    use super::*;
    use crate::instance::content::model::{Dependency, Provider, ReleaseKey};

    fn proj(name: &str) -> ProjectKey {
        ProjectKey {
            provider: Provider::Modrinth,
            project_id: name.into(),
        }
    }

    fn cand(name: &str, ver: &str, deps: Vec<Dependency>) -> Candidate {
        Candidate {
            key: ReleaseKey {
                project: proj(name),
                release_id: ver.into(),
            },
            dependencies: deps,
        }
    }

    #[test]
    fn thousand_mods_with_shared_libraries_and_sixteen_versions_each_solve_rapidly() {
        let mut catalog: HashMap<ProjectKey, Vec<Candidate>> = HashMap::new();
        for l in 0..50 {
            let lname = format!("lib-{l}");
            let versions = (0..16)
                .map(|v| cand(&lname, &format!("v{v}"), vec![]))
                .collect();
            catalog.insert(proj(&lname), versions);
        }
        let mut roots = Vec::with_capacity(1000);
        for m in 0..1000 {
            let mname = format!("mod-{m}");
            let lib1 = format!("lib-{}", m % 50);
            let lib2 = format!("lib-{}", (m * 7 + 3) % 50);
            let versions = (0..16)
                .map(|v| {
                    cand(
                        &mname,
                        &format!("v{v}"),
                        vec![
                            Dependency {
                                project: proj(&lib1),
                                exact_release: None,
                                kind: DependencyKind::Required,
                            },
                            Dependency {
                                project: proj(&lib2),
                                exact_release: None,
                                kind: DependencyKind::Required,
                            },
                        ],
                    )
                })
                .collect();
            catalog.insert(proj(&mname), versions);
            roots.push(Requirement {
                project: proj(&mname),
                exact_release: None,
            });
        }

        let start = std::time::Instant::now();
        let solved = solve(&roots, &catalog, 65_536).unwrap();
        assert_eq!(solved.len(), 1050);
        assert!(start.elapsed().as_millis() < 500);
    }

    #[test]
    fn thirty_five_mods_with_broken_transitive_dep_at_tail_never_hits_search_limit() {
        let mut catalog: HashMap<ProjectKey, Vec<Candidate>> = HashMap::new();
        let mut roots = Vec::new();

        for i in 0..34 {
            let name = format!("mod-{i}");
            let versions = (0..16)
                .map(|v| cand(&name, &format!("v{v}"), vec![]))
                .collect();
            catalog.insert(proj(&name), versions);
            roots.push(Requirement {
                project: proj(&name),
                exact_release: None,
            });
        }

        // 35th mod has 16 versions all requiring `broken-lib`, which has 0 compatible releases.
        let broken_versions = (0..16)
            .map(|v| {
                cand(
                    "mod-34",
                    &format!("v{v}"),
                    vec![Dependency {
                        project: proj("broken-lib"),
                        exact_release: None,
                        kind: DependencyKind::Required,
                    }],
                )
            })
            .collect();
        catalog.insert(proj("mod-34"), broken_versions);
        catalog.insert(proj("broken-lib"), vec![]);
        roots.push(Requirement {
            project: proj("mod-34"),
            exact_release: None,
        });

        // Strict `solve` reports the exact `MissingRelease(broken-lib)` in O(V+E) without SearchLimit!
        assert_eq!(
            solve(&roots, &catalog, 4096).unwrap_err(),
            ResolveError::MissingRelease(Requirement {
                project: proj("broken-lib"),
                exact_release: None,
            })
        );

        // Partial `solve_partial_with_installed` keeps all 34 valid mods and isolates `mod-34`!
        let partial = solve_partial_with_installed(&roots, &catalog, HashMap::new()).unwrap();
        assert_eq!(partial.selected.len(), 34);
        assert_eq!(
            partial.failed_roots,
            vec![(
                proj("mod-34"),
                RootFailure::MissingRelease(Requirement {
                    project: proj("broken-lib"),
                    exact_release: None,
                })
            )]
        );
    }

    #[test]
    fn cbj_jumps_over_unrelated_mods_inside_same_connected_component_on_conflict() {
        let mut catalog: HashMap<ProjectKey, Vec<Candidate>> = HashMap::new();
        catalog.insert(
            proj("fabric-api"),
            (0..16)
                .map(|v| cand("fabric-api", &format!("v{v}"), vec![]))
                .collect(),
        );

        let mut roots = Vec::new();
        // 40 mods all connected via `fabric-api`
        for i in 0..40 {
            let name = format!("mod-{i}");
            let mut deps = vec![Dependency {
                project: proj("fabric-api"),
                exact_release: None,
                kind: DependencyKind::Required,
            }];
            if i == 39 {
                deps.push(Dependency {
                    project: proj("mod-0"),
                    exact_release: None,
                    kind: DependencyKind::Incompatible,
                });
            }
            catalog.insert(
                proj(&name),
                (0..16)
                    .map(|v| cand(&name, &format!("v{v}"), deps.clone()))
                    .collect(),
            );
            roots.push(Requirement {
                project: proj(&name),
                exact_release: None,
            });
        }

        // Without CBJ, chronological backtracking across 38 mods takes 16^38 steps -> SearchLimit.
        // With CBJ, conflict jumps directly from mod-39 to mod-0 in <= 300 decisions!
        assert_eq!(
            solve(&roots, &catalog, 4096).unwrap_err(),
            ResolveError::Conflict
        );

        let partial = solve_partial_with_installed(&roots, &catalog, HashMap::new()).unwrap();
        assert_eq!(partial.selected.len(), 40); // 39 valid mods + fabric-api!
        assert_eq!(
            partial.failed_roots,
            vec![(
                proj("mod-39"),
                RootFailure::ConflictWithPeers(vec![proj("mod-0")])
            )]
        );
    }
}
