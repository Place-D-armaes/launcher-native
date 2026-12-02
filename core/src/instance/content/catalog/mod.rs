//! Общий каталог выбирает адаптер. Wire-DTO и правила API находятся внутри адаптеров.
pub mod cache;
pub mod curseforge;
pub mod modrinth;
pub mod types;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

use futures::StreamExt;

use crate::instance::content::{
    error::{ContentError, Result},
    model::{ProjectKey, Provider},
};
use cache::{CachedExactRelease, CatalogCache};
use types::{
    CatalogProject, CatalogRelease, Compatibility, ProjectDetails, ProjectMetadata, ReleaseSummary,
    SearchPage, SearchQuery, SourceFilter,
};

pub(crate) const DEFAULT_PLAN_REQUESTS: usize = 512;
const MAX_CACHED_MODRINTH_VERSIONS: usize = 32;
const SEARCH_VERIFY_CONCURRENCY: usize = 8;

pub(crate) struct RequestBudget {
    limit: usize,
    remaining: AtomicUsize,
    modrinth_versions: Mutex<VecDeque<(String, Option<Arc<modrinth::VersionResponse>>)>>,
}

impl Default for RequestBudget {
    fn default() -> Self {
        Self::with_limit(DEFAULT_PLAN_REQUESTS)
    }
}

impl RequestBudget {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            remaining: AtomicUsize::new(limit),
            modrinth_versions: Mutex::new(VecDeque::new()),
        }
    }

    fn cached_modrinth_version(&self, id: &str) -> Option<Option<Arc<modrinth::VersionResponse>>> {
        let mut guard = self
            .modrinth_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let position = guard.iter().position(|(key, _)| key == id)?;
        let entry = guard.remove(position)?;
        let response = entry.1.clone();
        guard.push_back(entry);
        Some(response)
    }

    fn remember_modrinth_version(
        &self,
        id: String,
        response: Option<Arc<modrinth::VersionResponse>>,
    ) {
        let mut guard = self
            .modrinth_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.iter().position(|(key, _)| key == &id) {
            guard.remove(pos);
        } else if guard.len() >= MAX_CACHED_MODRINTH_VERSIONS {
            guard.pop_front();
        }
        guard.push_back((id, response));
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        request: surf::RequestBuilder,
    ) -> Result<T> {
        self.charge_request()?;
        Ok(crate::utils::download::json::get(request).await?)
    }

    pub(in crate::instance::content) fn charge_request(&self) -> Result<()> {
        self.remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |rem| rem.checked_sub(1))
            .map(|_| ())
            .map_err(|_| ContentError::CatalogRequestLimit(self.limit))
    }
}

pub struct ContentCatalog {
    modrinth: modrinth::Modrinth,
    curseforge: curseforge::CurseForge,
    cache: Arc<CatalogCache>,
}

impl ContentCatalog {
    pub fn new(curseforge_key: Option<String>) -> Self {
        let cache = Arc::new(CatalogCache::default());
        Self {
            modrinth: modrinth::Modrinth::with_cache(Arc::clone(&cache)),
            curseforge: curseforge::CurseForge::with_cache(curseforge_key, Arc::clone(&cache)),
            cache,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_endpoints(
        modrinth_base: impl Into<String>,
        curseforge_base: impl Into<String>,
        curseforge_key: Option<String>,
    ) -> Self {
        let cache = Arc::new(CatalogCache::default());
        Self {
            modrinth: modrinth::Modrinth::with_base_url_and_cache(
                modrinth_base,
                Arc::clone(&cache),
            ),
            curseforge: curseforge::CurseForge::with_base_url_and_cache(
                curseforge_base,
                curseforge_key,
                Arc::clone(&cache),
            ),
            cache,
        }
    }

    pub fn has_curseforge_key(&self) -> bool {
        self.curseforge.has_key()
    }

    pub async fn search(
        &self,
        provider: Provider,
        query: &str,
        offset: u32,
        compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        let search = SearchQuery::compatible_for(provider, query, offset, compatibility.clone());
        self.search_filtered(&search, compatibility).await
    }

    pub async fn search_filtered(
        &self,
        search: &SearchQuery,
        instance_compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        if search.query.len() > 512 {
            return Err(ContentError::Invalid(
                "search query exceeds the length limit".into(),
            ));
        }
        let mut page = match search.source {
            SourceFilter::Modrinth => {
                self.modrinth
                    .search_filtered(search, instance_compatibility)
                    .await?
            }
            SourceFilter::CurseForge => {
                self.curseforge
                    .search_filtered(search, instance_compatibility)
                    .await?
            }
            SourceFilter::All => {
                let (mr_res, cf_res) = futures::join!(
                    self.modrinth
                        .search_filtered(search, instance_compatibility),
                    self.curseforge
                        .search_filtered(search, instance_compatibility),
                );
                match (mr_res, cf_res) {
                    (Ok(mr), Ok(cf)) => {
                        merge_search_pages(mr, cf, search.offset, search.compatible_first)
                    }
                    (Ok(mut mr), Err(ContentError::MissingCurseForgeKey)) => {
                        mr.warning = Some(
                            "CurseForge API key is not configured; showing Modrinth results only."
                                .into(),
                        );
                        mr
                    }
                    (Ok(mut mr), Err(cf_err)) => {
                        mr.warning = Some(format!(
                            "CurseForge unavailable ({cf_err}); showing Modrinth results."
                        ));
                        mr
                    }
                    (Err(mr_err), Ok(mut cf)) => {
                        cf.warning = Some(format!(
                            "Modrinth unavailable ({mr_err}); showing CurseForge results."
                        ));
                        cf
                    }
                    (Err(mr_err), Err(_)) => return Err(mr_err),
                }
            }
        };

        self.cache.put_metadata_from_search(&page.projects);
        self.verify_search_page(
            &mut page,
            &search.filter_compatibility,
            instance_compatibility,
            search.compatible_first,
        )
        .await;
        Ok(page)
    }

    async fn verify_search_page(
        &self,
        page: &mut SearchPage,
        filter_compat: &Compatibility,
        instance_compat: &Compatibility,
        compatible_first: bool,
    ) {
        let same_compat = filter_compat == instance_compat;
        let mut targets: Vec<(ProjectKey, Compatibility)> = Vec::new();
        let mut seen: HashSet<(ProjectKey, String, String)> = HashSet::new();

        for project in &page.projects {
            for variant in &project.variants {
                if !variant.needs_verification {
                    continue;
                }
                if variant.compatible_with_instance {
                    let sig = (
                        variant.key.clone(),
                        instance_compat.minecraft.clone(),
                        instance_compat.loader.to_ascii_lowercase(),
                    );
                    if seen.insert(sig) {
                        targets.push((variant.key.clone(), instance_compat.clone()));
                    }
                }
                if !same_compat && variant.compatible_with_filter {
                    let sig = (
                        variant.key.clone(),
                        filter_compat.minecraft.clone(),
                        filter_compat.loader.to_ascii_lowercase(),
                    );
                    if seen.insert(sig) {
                        targets.push((variant.key.clone(), filter_compat.clone()));
                    }
                }
            }
        }

        if targets.is_empty() {
            return;
        }

        let results: Vec<((ProjectKey, String, String), Option<bool>)> =
            futures::stream::iter(targets)
                .map(|(key, compat)| async move {
                    let sig = (
                        key.clone(),
                        compat.minecraft.clone(),
                        compat.loader.to_ascii_lowercase(),
                    );
                    let outcome = match self.releases(&key, &compat).await {
                        Ok(releases) => Some(!releases.is_empty()),
                        Err(ContentError::CandidateUnavailable(_) | ContentError::Http(404)) => {
                            Some(false)
                        }
                        // Transient network error: do not falsely mark a mod incompatible.
                        Err(_) => None,
                    };
                    (sig, outcome)
                })
                .buffer_unordered(SEARCH_VERIFY_CONCURRENCY)
                .collect()
                .await;

        let verified: HashMap<(ProjectKey, String, String), bool> = results
            .into_iter()
            .filter_map(|(sig, maybe)| maybe.map(|ok| (sig, ok)))
            .collect();

        if verified.is_empty() {
            return;
        }

        for project in &mut page.projects {
            let mut changed = false;
            for variant in &mut project.variants {
                if !variant.needs_verification {
                    continue;
                }
                let inst_sig = (
                    variant.key.clone(),
                    instance_compat.minecraft.clone(),
                    instance_compat.loader.to_ascii_lowercase(),
                );
                if let Some(&inst_ok) = verified.get(&inst_sig) {
                    variant.compatible_with_instance = inst_ok;
                    if same_compat {
                        variant.compatible_with_filter = inst_ok;
                    }
                    changed = true;
                }
                if !same_compat {
                    let filt_sig = (
                        variant.key.clone(),
                        filter_compat.minecraft.clone(),
                        filter_compat.loader.to_ascii_lowercase(),
                    );
                    if let Some(&filt_ok) = verified.get(&filt_sig) {
                        variant.compatible_with_filter = filt_ok;
                        changed = true;
                    }
                }
                if changed {
                    variant.needs_verification = false;
                    if variant.compatible_with_filter && variant.compatible_with_instance {
                        variant.incompatibility = None;
                    } else if !matches!(
                        variant.incompatibility,
                        Some(types::IncompatibilityReason::DistributionDisabled)
                    ) {
                        variant.incompatibility = Some(if !variant.compatible_with_filter {
                            types::IncompatibilityReason::FilterMismatch
                        } else {
                            types::IncompatibilityReason::InstanceMismatch
                        });
                    }
                }
            }
            if changed {
                project.sync_from_variants();
            }
        }

        if compatible_first {
            page.projects
                .sort_by_key(|p| p.preferred_addable_key().is_none());
        }
    }

    pub async fn project_details(
        &self,
        provider: Provider,
        project_id: &str,
    ) -> Result<ProjectDetails> {
        if project_id.trim().is_empty() || project_id.len() > 128 {
            return Err(ContentError::Invalid("invalid project identifier".into()));
        }
        match provider {
            Provider::Modrinth => self.modrinth.project_details(project_id).await,
            Provider::CurseForge => self.curseforge.project_details(project_id).await,
        }
    }

    pub(crate) async fn projects_metadata(
        &self,
        projects: &[ProjectKey],
        budget: &RequestBudget,
    ) -> Result<HashMap<ProjectKey, ProjectMetadata>> {
        let mut mr_ids = Vec::new();
        let mut cf_ids = Vec::new();
        let mut out = HashMap::with_capacity(projects.len());
        for p in projects {
            if let Some(cached) = self.cache.get_metadata(p) {
                out.insert(p.clone(), cached);
                continue;
            }
            match p.provider {
                Provider::Modrinth => mr_ids.push(p.project_id.clone()),
                Provider::CurseForge => cf_ids.push(p.project_id.clone()),
            }
        }
        if !mr_ids.is_empty() {
            if let Ok(meta) = self.modrinth.projects_metadata(&mr_ids, budget).await {
                out.extend(meta);
            }
        }
        if !cf_ids.is_empty() {
            if let Ok(meta) = self.curseforge.projects_metadata(&cf_ids, budget).await {
                out.extend(meta);
            }
        }
        Ok(out)
    }

    pub async fn releases(
        &self,
        project: &ProjectKey,
        compatibility: &Compatibility,
    ) -> Result<Vec<CatalogRelease>> {
        self.releases_bounded(project, compatibility, &RequestBudget::default())
            .await
    }

    pub(super) async fn version_summaries(
        &self,
        project: &ProjectKey,
        compatibility: &Compatibility,
    ) -> Result<Vec<ReleaseSummary>> {
        let budget = RequestBudget::default();
        match project.provider {
            Provider::Modrinth => {
                self.modrinth
                    .version_summaries(&project.project_id, compatibility, &budget)
                    .await
            }
            Provider::CurseForge => {
                self.curseforge
                    .version_summaries(&project.project_id, compatibility, &budget)
                    .await
            }
        }
    }

    pub(crate) async fn releases_bounded(
        &self,
        project: &ProjectKey,
        compatibility: &Compatibility,
        budget: &RequestBudget,
    ) -> Result<Vec<CatalogRelease>> {
        let releases = self
            .cache
            .get_or_fetch_releases(project, compatibility, || async {
                match project.provider {
                    Provider::Modrinth => {
                        self.modrinth
                            .releases_bounded(&project.project_id, compatibility, budget)
                            .await
                    }
                    Provider::CurseForge => {
                        self.curseforge
                            .releases_bounded(&project.project_id, compatibility, budget)
                            .await
                    }
                }
            })
            .await?;
        Ok((*releases).clone())
    }

    pub async fn exact_release(
        &self,
        provider: Provider,
        project: &str,
        release: &str,
        compatibility: &Compatibility,
    ) -> Result<CatalogRelease> {
        self.exact_release_bounded(
            provider,
            project,
            release,
            compatibility,
            &RequestBudget::default(),
        )
        .await
    }

    pub(crate) async fn exact_release_bounded(
        &self,
        provider: Provider,
        project: &str,
        release: &str,
        compatibility: &Compatibility,
        budget: &RequestBudget,
    ) -> Result<CatalogRelease> {
        if let Some(cached) =
            self.cache
                .get_exact_release(provider, project, release, compatibility)
        {
            return match cached {
                CachedExactRelease::Found(rel) => Ok(rel),
                CachedExactRelease::Unavailable(reason) => {
                    Err(ContentError::CandidateUnavailable(reason))
                }
            };
        }

        let res = match provider {
            Provider::Modrinth => {
                let found = self
                    .modrinth
                    .exact_release_bounded(release, compatibility, budget)
                    .await?;
                if found.key.project.project_id != project {
                    return Err(ContentError::Invalid(
                        "provider returned a release of another project".into(),
                    ));
                }
                Ok(found)
            }
            Provider::CurseForge => {
                self.curseforge
                    .exact_release_bounded(project, release, compatibility, budget)
                    .await
            }
        };

        match &res {
            Ok(found) => {
                self.cache.put_exact_release(
                    provider,
                    project,
                    release,
                    compatibility,
                    CachedExactRelease::Found(found.clone()),
                );
            }
            Err(ContentError::CandidateUnavailable(reason)) => {
                self.cache.put_exact_release(
                    provider,
                    project,
                    release,
                    compatibility,
                    CachedExactRelease::Unavailable(reason.clone()),
                );
            }
            Err(_) => {}
        }
        res
    }
}

fn normalize_identity_token(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(crate) fn merge_search_pages(
    modrinth: SearchPage,
    curseforge: SearchPage,
    offset: u32,
    compatible_first: bool,
) -> SearchPage {
    let mut merged: Vec<CatalogProject> =
        Vec::with_capacity(modrinth.projects.len() + curseforge.projects.len());

    for mr in modrinth.projects {
        merged.push(mr);
    }

    for cf in curseforge.projects {
        let cf_slug = cf.slug.as_deref().map(normalize_identity_token);
        let cf_title = normalize_identity_token(&cf.title);

        let existing = merged.iter_mut().find(|existing| {
            if !cf_title.is_empty() && normalize_identity_token(&existing.title) == cf_title {
                return true;
            }
            if let (Some(left_slug), Some(right_slug)) = (
                existing.slug.as_deref().map(normalize_identity_token),
                cf_slug.as_deref(),
            ) {
                if !left_slug.is_empty() && left_slug == *right_slug {
                    return true;
                }
            }
            false
        });

        if let Some(target) = existing {
            for v in cf.variants {
                if !target.variants.iter().any(|ev| ev.key == v.key) {
                    target.variants.push(v);
                }
            }
            target.downloads = target.downloads.saturating_add(cf.downloads);
            if target.icon_url.is_none() {
                target.icon_url = cf.icon_url;
            }
            target.sync_from_variants();
        } else {
            merged.push(cf);
        }
    }

    if compatible_first {
        merged.sort_by(|left, right| {
            let left_compat = left.preferred_addable_key().is_some();
            let right_compat = right.preferred_addable_key().is_some();
            right_compat
                .cmp(&left_compat)
                .then_with(|| right.downloads.cmp(&left.downloads))
        });
    } else {
        merged.sort_by(|left, right| right.downloads.cmp(&left.downloads));
    }

    SearchPage {
        projects: merged,
        offset,
        total: modrinth.total.max(curseforge.total),
        warning: None,
    }
}

impl From<crate::utils::download::json::JsonRequestError> for ContentError {
    fn from(error: crate::utils::download::json::JsonRequestError) -> Self {
        match error {
            crate::utils::download::json::JsonRequestError::Status(status) => Self::Http(status),
            other => Self::Transport(other),
        }
    }
}

#[cfg(test)]
mod request_budget_tests {
    use super::*;
    use types::{project_key, ProviderVariant};

    #[async_std::test]
    async fn unavailable_version_lookup_reuses_cached_404_without_a_request() {
        let budget = RequestBudget::with_limit(0);
        budget.remember_modrinth_version("missing".into(), None);
        let catalog = ContentCatalog::new(None);
        let game = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        assert!(matches!(
            catalog
                .exact_release_bounded(Provider::Modrinth, "project", "missing", &game, &budget)
                .await,
            Err(ContentError::CandidateUnavailable(_))
        ));
    }

    #[test]
    fn merge_search_pages_combines_matching_projects_with_modrinth_priority() {
        let mr_key = project_key(Provider::Modrinth, "mr-dh");
        let cf_key = project_key(Provider::CurseForge, "508933");
        let mr_page = SearchPage {
            offset: 0,
            total: 1,
            warning: None,
            projects: vec![CatalogProject {
                key: mr_key.clone(),
                title: "Distant Horizons".into(),
                summary: "LOD".into(),
                author: "James_Seibel".into(),
                downloads: 1000,
                slug: Some("distanthorizons".into()),
                icon_url: Some("https://cdn.modrinth.com/dh.webp".into()),
                follows: Some(50),
                categories: vec![],
                compatible_with_filter: true,
                compatible_with_instance: true,
                incompatibility: None,
                variants: vec![ProviderVariant {
                    key: mr_key.clone(),
                    compatible_with_filter: true,
                    compatible_with_instance: true,
                    incompatibility: None,
                    needs_verification: false,
                    downloads: 1000,
                    follows: Some(50),
                    icon_url: None,
                }],
            }],
        };
        let cf_page = SearchPage {
            offset: 0,
            total: 1,
            warning: None,
            projects: vec![CatalogProject {
                key: cf_key.clone(),
                title: "Distant Horizons: A Level of Detail mod".into(),
                summary: "LOD CF".into(),
                author: "James_Seibel".into(),
                downloads: 2000,
                slug: Some("distant-horizons".into()),
                icon_url: None,
                follows: None,
                categories: vec![],
                compatible_with_filter: true,
                compatible_with_instance: true,
                incompatibility: None,
                variants: vec![ProviderVariant {
                    key: cf_key.clone(),
                    compatible_with_filter: true,
                    compatible_with_instance: true,
                    incompatibility: None,
                    needs_verification: false,
                    downloads: 2000,
                    follows: None,
                    icon_url: None,
                }],
            }],
        };
        let merged = merge_search_pages(mr_page, cf_page, 0, true);
        assert_eq!(merged.projects.len(), 1);
        assert_eq!(merged.projects[0].variants.len(), 2);
        assert_eq!(merged.projects[0].preferred_addable_key(), Some(&mr_key));
        assert_eq!(merged.projects[0].downloads, 3000);
    }

    #[async_std::test]
    async fn search_verifies_multiloader_pair_and_respects_curseforge_distribution_and_batch_meta()
    {
        use httpmock::{
            Method::{GET, POST},
            MockServer,
        };

        let server = MockServer::start();
        let mr_base = format!("{}/mr/", server.base_url());
        let cf_base = format!("{}/cf/", server.base_url());

        // Modrinth search returns:
        // 1) `cross-mod`: versions=["1.21.1", "1.20.1"], categories=["fabric", "neoforge"],
        //    but its actual 1.21.1+fabric version list is EMPTY!
        // 2) `integrated-mod`: client_side="optional", server_side="required",
        //    actual 1.21.1+fabric version has environment="server_only_client_optional" -> compatible!
        let _mr_search = server.mock(|when, then| {
            when.method(GET).path("/mr/search");
            then.status(200).json_body(serde_json::json!({
                "total_hits": 2,
                "hits": [
                    {
                        "project_id": "cross-mod",
                        "slug": "cross-mod",
                        "title": "Cross Loader Mod",
                        "description": "1.21.1 only on NeoForge",
                        "author": "DevA",
                        "downloads": 5000,
                        "categories": ["fabric", "neoforge"],
                        "versions": ["1.20.1", "1.21.1"]
                    },
                    {
                        "project_id": "integrated-mod",
                        "slug": "integrated-mod",
                        "title": "Terralith Like Mod",
                        "description": "Works in singleplayer",
                        "author": "DevB",
                        "downloads": 4000,
                        "categories": ["fabric"],
                        "versions": ["1.21.1"],
                        "client_side": "optional",
                        "server_side": "required"
                    }
                ]
            }));
        });

        let _mr_cross_versions = server.mock(|when, then| {
            when.method(GET).path("/mr/project/cross-mod/version");
            then.status(200).json_body(serde_json::json!([]));
        });

        let _mr_integrated_versions = server.mock(|when, then| {
            when.method(GET).path("/mr/project/integrated-mod/version");
            then.status(200).json_body(serde_json::json!([
                {
                    "id": "v-int-1",
                    "project_id": "integrated-mod",
                    "name": "1.0.0",
                    "version_number": "1.0.0",
                    "version_type": "release",
                    "date_published": "2026-01-01T00:00:00Z",
                    "game_versions": ["1.21.1"],
                    "loaders": ["fabric"],
                    "environment": "server_only_client_optional",
                    "files": [{
                        "filename": "integrated.jar",
                        "url": "https://cdn.modrinth.com/integrated.jar",
                        "size": 128,
                        "primary": true,
                        "hashes": { "sha512": "a".repeat(128) }
                    }],
                    "dependencies": []
                }
            ]));
        });

        // CurseForge search returns:
        // 1) `9001`: allowModDistribution = false -> immediately marked DistributionDisabled
        // 2) `9002`: empty latestFilesIndexes -> immediately marked incompatible
        let _cf_search = server.mock(|when, then| {
            when.method(GET).path("/cf/mods/search");
            then.status(200).json_body(serde_json::json!({
                "pagination": { "totalCount": 2 },
                "data": [
                    {
                        "id": 9001,
                        "slug": "locked-cf-mod",
                        "name": "Locked CF Mod",
                        "summary": "No 3rd party downloads",
                        "authors": [{ "name": "AuthorCF" }],
                        "downloadCount": 9000.0,
                        "allowModDistribution": false,
                        "latestFilesIndexes": [
                            { "gameVersion": "1.21.1", "modLoader": 4, "releaseType": 1 }
                        ]
                    },
                    {
                        "id": 9002,
                        "slug": "empty-cf-mod",
                        "name": "Empty Index Mod",
                        "summary": "No files at all",
                        "authors": [{ "name": "AuthorEmpty" }],
                        "downloadCount": 100.0,
                        "latestFilesIndexes": []
                    }
                ]
            }));
        });

        let cf_batch_meta = server.mock(|when, then| {
            when.method(POST).path("/cf/mods");
            then.status(200).json_body(serde_json::json!({
                "data": [
                    {
                        "id": 7001,
                        "name": "Batch Mod 7001",
                        "summary": "From batch POST",
                        "authors": [{ "name": "BatchAuthor" }],
                        "downloadCount": 10.0
                    }
                ]
            }));
        });

        let catalog =
            ContentCatalog::with_test_endpoints(mr_base, cf_base, Some("test-cf-key".into()));
        let compat = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        let query = SearchQuery {
            query: String::new(),
            source: SourceFilter::All,
            offset: 0,
            filter_compatibility: compat.clone(),
            show_incompatible: true,
            compatible_first: true,
            environment: types::EnvironmentFilter::default(),
            categories: Vec::new(),
        };

        let page = catalog.search_filtered(&query, &compat).await.unwrap();
        assert_eq!(page.projects.len(), 4);

        let by_title: HashMap<&str, &CatalogProject> = page
            .projects
            .iter()
            .map(|p| (p.title.as_str(), p))
            .collect();

        // Only `Terralith Like Mod` actually has a downloadable 1.21.1+fabric release!
        let integrated = by_title["Terralith Like Mod"];
        assert!(integrated.preferred_addable_key().is_some());

        let cross = by_title["Cross Loader Mod"];
        assert!(cross.preferred_addable_key().is_none());
        assert!(!cross.compatible_with_instance);

        let locked_cf = by_title["Locked CF Mod"];
        assert!(locked_cf.preferred_addable_key().is_none());
        assert_eq!(
            locked_cf.incompatibility,
            Some(types::IncompatibilityReason::DistributionDisabled)
        );

        let empty_cf = by_title["Empty Index Mod"];
        assert!(empty_cf.preferred_addable_key().is_none());

        // Verify CurseForge batch metadata uses POST /cf/mods (2 chunks for 120 uncached IDs)
        let budget = RequestBudget::default();
        let cf_targets: Vec<ProjectKey> = (7001..7121)
            .map(|id| project_key(Provider::CurseForge, id.to_string()))
            .collect();
        let meta = catalog
            .projects_metadata(&cf_targets, &budget)
            .await
            .unwrap();
        assert_eq!(
            meta.get(&project_key(Provider::CurseForge, "7001"))
                .unwrap()
                .title,
            "Batch Mod 7001"
        );
        cf_batch_meta.assert_hits(2);
    }
}
