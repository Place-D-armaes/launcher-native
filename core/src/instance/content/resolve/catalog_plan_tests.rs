use super::*;
use crate::instance::content::{
    model::{Dependency, Provider, ReleaseKey},
    resolve::graph::ResolveError,
};
use std::sync::Mutex;

type Lookup = (ProjectKey, Option<String>);

#[derive(Default)]
struct FakeCatalog {
    releases: HashMap<Lookup, Vec<CatalogRelease>>,
    failures: HashMap<Lookup, u16>,
    calls: Mutex<Vec<Lookup>>,
}

impl ReleaseCatalog for FakeCatalog {
    async fn choices(
        &self,
        project: &ProjectKey,
        exact: Option<&str>,
        compatibility: &Compatibility,
        budget: &RequestBudget,
    ) -> Result<Vec<CatalogRelease>> {
        assert_eq!(compatibility.minecraft, "1.21.1");
        assert_eq!(compatibility.loader, "fabric");
        budget.charge_request()?;
        let key = (project.clone(), exact.map(str::to_owned));
        self.calls.lock().unwrap().push(key.clone());
        if let Some(status) = self.failures.get(&key) {
            return Err(ContentError::Http(*status));
        }
        self.releases
            .get(&key)
            .cloned()
            .ok_or(ContentError::Http(404))
    }
}

fn project(name: &str) -> ProjectKey {
    ProjectKey {
        provider: Provider::Modrinth,
        project_id: name.into(),
    }
}

fn required(name: &str, exact: Option<&str>) -> Dependency {
    Dependency {
        project: project(name),
        exact_release: exact.map(str::to_owned),
        kind: DependencyKind::Required,
    }
}

fn release(name: &str, version: &str, dependencies: Vec<Dependency>) -> CatalogRelease {
    CatalogRelease {
        key: ReleaseKey {
            project: project(name),
            release_id: version.into(),
        },
        title: name.into(),
        version_number: Some(version.into()),
        file: DownloadFile {
            file_name: format!("{name}.jar"),
            url: "https://example.invalid/unused.jar".into(),
            size_bytes: 1,
            sha1: Some("0".repeat(40)),
            sha512: None,
        },
        dependencies,
    }
}

fn compatibility() -> Compatibility {
    Compatibility {
        minecraft: "1.21.1".into(),
        loader: "fabric".into(),
    }
}

#[async_std::test]
async fn explicit_root_uses_its_own_dependencies_and_never_switches_releases() {
    let root = project("nanbin");
    let beta = release("nanbin", "beta", vec![required("mtr", None)]);
    let catalog = FakeCatalog {
        releases: HashMap::from([
            (
                (root.clone(), None),
                vec![release("nanbin", "stable", vec![]), beta.clone()],
            ),
            ((root.clone(), Some("beta".into())), vec![beta]),
            (
                (project("mtr"), None),
                vec![release("mtr", "1", vec![required("fabric-api", None)])],
            ),
            (
                (project("fabric-api"), None),
                vec![release("fabric-api", "1", vec![])],
            ),
        ]),
        ..Default::default()
    };

    let automatic = resolve_catalog(
        &catalog,
        std::slice::from_ref(&root),
        &compatibility(),
        HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(automatic[0].key.release_id, "stable");
    assert_eq!(automatic.len(), 1);
    catalog.calls.lock().unwrap().clear();

    let selection = Requirement {
        project: root,
        exact_release: Some("beta".into()),
    };
    let pinned = resolve_with_installed(
        &catalog,
        std::slice::from_ref(&selection),
        &compatibility(),
        HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(pinned.releases.len(), 3);
    assert!(pinned
        .releases
        .iter()
        .any(|release| release.key.release_id == "beta"));
    assert_eq!(
        catalog.calls.lock().unwrap()[0],
        (selection.project.clone(), selection.exact_release.clone())
    );
    assert!(!catalog
        .calls
        .lock()
        .unwrap()
        .contains(&(selection.project.clone(), None)));

    let unavailable = Requirement {
        exact_release: Some("unavailable".into()),
        ..selection
    };
    let result =
        resolve_with_installed(&catalog, &[unavailable], &compatibility(), HashMap::new()).await;
    assert!(
        matches!(result, Err(ContentError::CandidateUnavailable(message)) if message.contains("required version ID: unavailable"))
    );
}

#[async_std::test]
async fn installed_catalog_traverses_exact_and_transitive_edges_without_fetching_seeds() {
    let seed = release(
        "installed",
        "fixed",
        vec![
            required("dependency", Some("1")),
            required("dependency", Some("1")),
        ],
    );
    let catalog = FakeCatalog {
        releases: HashMap::from([
            ((project("root"), None), vec![release("root", "1", vec![])]),
            (
                (project("dependency"), Some("1".into())),
                vec![release(
                    "dependency",
                    "1",
                    vec![required("transitive", None)],
                )],
            ),
            (
                (project("transitive"), None),
                vec![release(
                    "transitive",
                    "1",
                    vec![required("installed", Some("fixed"))],
                )],
            ),
        ]),
        ..Default::default()
    };
    let selected = resolve_catalog(
        &catalog,
        &[project("root")],
        &compatibility(),
        HashMap::from([(project("installed"), seed.candidate())]),
    )
    .await
    .unwrap();
    assert_eq!(selected.len(), 3);
    assert_eq!(
        catalog.calls.lock().unwrap().as_slice(),
        &[
            (project("root"), None),
            (project("dependency"), Some("1".into())),
            (project("transitive"), None),
        ]
    );
    assert!(selected
        .iter()
        .all(|item| item.key.project != project("installed")));
}

#[async_std::test]
async fn installed_catalog_rejects_unknown_relations_before_any_lookup() {
    let mut dependency = required("unknown", None);
    dependency.kind = DependencyKind::Unknown("future".into());
    let seed = release("installed", "fixed", vec![dependency]);
    let catalog = FakeCatalog::default();
    assert!(matches!(
        resolve_catalog(
            &catalog,
            &[project("root")],
            &compatibility(),
            HashMap::from([(project("installed"), seed.candidate())])
        )
        .await,
        Err(ContentError::Incompatible(
            ResolveError::UnsupportedRelation
        ))
    ));
    assert!(catalog.calls.lock().unwrap().is_empty());
}

#[async_std::test]
async fn installed_catalog_keeps_exact_constraints_on_other_fixed_seeds() {
    let a = release("a", "1", vec![required("b", Some("1"))]);
    let b = release("b", "2", vec![]);
    let catalog = FakeCatalog::default();
    assert!(matches!(
        resolve_catalog(
            &catalog,
            &[project("a")],
            &compatibility(),
            HashMap::from([(project("a"), a.candidate()), (project("b"), b.candidate())])
        )
        .await,
        Err(ContentError::Incompatible(ResolveError::Conflict))
    ));
    assert!(catalog.calls.lock().unwrap().is_empty());
}

#[async_std::test]
async fn installed_catalog_identifies_the_missing_exact_dependency() {
    let seed = release("installed", "fixed", vec![required("missing", Some("1"))]);
    let catalog = FakeCatalog::default();
    assert!(matches!(
        resolve_catalog(
            &catalog,
            &[project("installed")],
            &compatibility(),
            HashMap::from([(project("installed"), seed.candidate())])
        )
        .await,
        Err(ContentError::CandidateUnavailable(message))
            if message == "No compatible release found for \"missing\" on Minecraft 1.21.1 (fabric) (required version ID: 1)"
    ));
    assert_eq!(catalog.calls.lock().unwrap().len(), 1);
}

#[async_std::test]
async fn missing_dependency_only_blocks_the_release_that_requires_it() {
    let mut catalog = FakeCatalog {
        releases: HashMap::from([
            (
                (project("root"), None),
                vec![
                    release("root", "stable", vec![required("dependency", None)]),
                    release("root", "beta", vec![]),
                ],
            ),
            ((project("dependency"), None), vec![]),
        ]),
        ..Default::default()
    };
    let roots = [project("root")];
    let selected = resolve_catalog(&catalog, &roots, &compatibility(), HashMap::new())
        .await
        .unwrap();
    assert_eq!(selected[0].key.release_id, "beta");

    catalog
        .releases
        .get_mut(&(project("root"), None))
        .unwrap()
        .pop();
    assert!(matches!(
        resolve_catalog(&catalog, &roots, &compatibility(), HashMap::new()).await,
        Err(ContentError::CandidateUnavailable(message))
            if message == "No compatible release found for \"dependency\" on Minecraft 1.21.1 (fabric)"
    ));
}

#[async_std::test]
async fn an_earlier_exact_lookup_does_not_override_provider_order() {
    let catalog = FakeCatalog {
        releases: HashMap::from([
            (
                (project("root"), None),
                vec![
                    release(
                        "root",
                        "stable",
                        vec![required("missing", None), required("lib", Some("beta"))],
                    ),
                    release("root", "beta", vec![required("lib", None)]),
                ],
            ),
            (
                (project("lib"), Some("beta".into())),
                vec![release("lib", "beta", vec![])],
            ),
            (
                (project("lib"), None),
                vec![
                    release("lib", "stable", vec![]),
                    release("lib", "beta", vec![]),
                ],
            ),
        ]),
        ..Default::default()
    };
    let selected = resolve_catalog(
        &catalog,
        &[project("root")],
        &compatibility(),
        HashMap::new(),
    )
    .await
    .unwrap();
    assert!(selected.iter().any(|release| {
        release.key.project == project("lib") && release.key.release_id == "stable"
    }));
}

#[async_std::test]
async fn installed_catalog_provider_failure_is_not_a_dependency_conflict() {
    let seed = release(
        "installed",
        "fixed",
        vec![required("dependency", Some("1"))],
    );
    let catalog = FakeCatalog {
        failures: HashMap::from([((project("dependency"), Some("1".into())), 503)]),
        ..Default::default()
    };
    assert!(matches!(
        resolve_catalog(
            &catalog,
            &[project("installed")],
            &compatibility(),
            HashMap::from([(project("installed"), seed.candidate())])
        )
        .await,
        Err(ContentError::Http(503))
    ));
}

#[async_std::test]
async fn installed_catalog_enforces_one_shared_request_budget() {
    let deps = (0..513)
        .map(|i| required(&format!("dep-{i}"), None))
        .collect();
    let seed = release("installed", "fixed", deps);
    let catalog = FakeCatalog {
        releases: (0..513)
            .map(|i| {
                let name = format!("dep-{i}");
                ((project(&name), None), vec![release(&name, "1", vec![])])
            })
            .collect(),
        ..Default::default()
    };
    assert!(matches!(
        resolve_catalog(
            &catalog,
            &[project("installed")],
            &compatibility(),
            HashMap::from([(project("installed"), seed.candidate())])
        )
        .await,
        Err(ContentError::CatalogRequestLimit(512))
    ));
    assert_eq!(catalog.calls.lock().unwrap().len(), 512);
}

#[async_std::test]
async fn thousand_roots_scale_budget_and_partial_plan_isolates_broken_mods() {
    let mut releases_map = HashMap::new();
    let mut roots = Vec::with_capacity(1001);
    for i in 0..1000 {
        let name = format!("mod-{i}");
        releases_map.insert((project(&name), None), vec![release(&name, "1", vec![])]);
        roots.push(Requirement::from(project(&name)));
    }
    // 1001st mod requires an unavailable library
    releases_map.insert(
        (project("broken-mod"), None),
        vec![release(
            "broken-mod",
            "1",
            vec![required("missing-lib", None)],
        )],
    );
    releases_map.insert((project("missing-lib"), None), vec![]);
    roots.push(Requirement::from(project("broken-mod")));

    let catalog = FakeCatalog {
        releases: releases_map,
        ..Default::default()
    };
    let cancel = Cancel::default();
    let plan =
        resolve_partial_with_installed(&catalog, &roots, &compatibility(), HashMap::new(), &cancel)
            .await
            .unwrap();
    assert_eq!(plan.releases.len(), 1000);
    assert_eq!(plan.issues.len(), 1);
    assert_eq!(plan.issues[0].project, project("broken-mod"));
    assert!(plan.issues[0].reason.contains("missing-lib"));
}

#[async_std::test]
async fn installed_catalog_backtracks_with_a_later_exact_constraint() {
    let seed = release(
        "installed",
        "fixed",
        vec![required("b", None), required("c", None)],
    );
    let catalog = FakeCatalog {
        releases: HashMap::from([
            (
                (project("b"), None),
                vec![release("b", "2", vec![]), release("b", "1", vec![])],
            ),
            (
                (project("c"), None),
                vec![release("c", "1", vec![required("b", Some("1"))])],
            ),
        ]),
        ..Default::default()
    };
    let selected = resolve_catalog(
        &catalog,
        &[project("installed")],
        &compatibility(),
        HashMap::from([(project("installed"), seed.candidate())]),
    )
    .await
    .unwrap();
    assert_eq!(
        selected
            .iter()
            .find(|r| r.key.project == project("b"))
            .unwrap()
            .key
            .release_id,
        "1"
    );
    assert_eq!(catalog.calls.lock().unwrap().len(), 2);
}

#[async_std::test]
async fn installed_catalog_checks_exact_release_and_project_identity() {
    let seed = release(
        "installed",
        "fixed",
        vec![required("dependency", Some("1"))],
    );
    for invalid in [
        release("dependency", "wrong", vec![]),
        release("wrong-project", "1", vec![]),
    ] {
        let catalog = FakeCatalog {
            releases: HashMap::from([((project("dependency"), Some("1".into())), vec![invalid])]),
            ..Default::default()
        };
        assert!(matches!(
            resolve_catalog(
                &catalog,
                &[project("installed")],
                &compatibility(),
                HashMap::from([(project("installed"), seed.candidate())])
            )
            .await,
            Err(ContentError::Invalid(_))
        ));
    }
}

#[async_std::test]
async fn mixed_provider_roots_resolve_together_in_one_plan() {
    let mr_root = ProjectKey {
        provider: Provider::Modrinth,
        project_id: "sodium".into(),
    };
    let cf_root = ProjectKey {
        provider: Provider::CurseForge,
        project_id: "238222".into(),
    };
    let cf_dep = ProjectKey {
        provider: Provider::CurseForge,
        project_id: "999999".into(),
    };

    let mr_rel = CatalogRelease {
        key: ReleaseKey {
            project: mr_root.clone(),
            release_id: "mr-1".into(),
        },
        title: "Sodium".into(),
        version_number: Some("0.6.0".into()),
        file: DownloadFile {
            file_name: "sodium.jar".into(),
            url: "https://example.invalid/sodium.jar".into(),
            size_bytes: 10,
            sha1: Some("1".repeat(40)),
            sha512: None,
        },
        dependencies: vec![],
    };
    let cf_root_rel = CatalogRelease {
        key: ReleaseKey {
            project: cf_root.clone(),
            release_id: "cf-1".into(),
        },
        title: "JEI".into(),
        version_number: Some("19.0.0".into()),
        file: DownloadFile {
            file_name: "jei.jar".into(),
            url: "https://example.invalid/jei.jar".into(),
            size_bytes: 20,
            sha1: Some("2".repeat(40)),
            sha512: None,
        },
        dependencies: vec![Dependency {
            project: cf_dep.clone(),
            exact_release: None,
            kind: DependencyKind::Required,
        }],
    };
    let cf_dep_rel = CatalogRelease {
        key: ReleaseKey {
            project: cf_dep.clone(),
            release_id: "cf-dep-1".into(),
        },
        title: "Library".into(),
        version_number: Some("1.2.0".into()),
        file: DownloadFile {
            file_name: "library.jar".into(),
            url: "https://example.invalid/library.jar".into(),
            size_bytes: 30,
            sha1: Some("3".repeat(40)),
            sha512: None,
        },
        dependencies: vec![],
    };

    let catalog = FakeCatalog {
        releases: HashMap::from([
            ((mr_root.clone(), None), vec![mr_rel]),
            ((cf_root.clone(), None), vec![cf_root_rel]),
            ((cf_dep.clone(), None), vec![cf_dep_rel]),
        ]),
        ..Default::default()
    };

    let selected = resolve_catalog(
        &catalog,
        &[mr_root, cf_root],
        &compatibility(),
        HashMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(selected.len(), 3);
}
