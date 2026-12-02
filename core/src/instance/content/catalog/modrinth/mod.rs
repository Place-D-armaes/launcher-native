mod dto;
pub(super) use dto::Version as VersionResponse;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::{cache::CatalogCache, types::*};
use crate::{
    instance::content::{
        error::{ContentError, Result},
        model::{Dependency, DependencyKind, ProjectKey, Provider, ReleaseKey},
    },
    utils::download::json,
};

const MODRINTH_API_BASE: &str = "https://api.modrinth.com/v2/";
const BATCH_CHUNK_SIZE: usize = 100;

pub struct Modrinth {
    client: json::JsonClient,
    base_url: String,
    cache: Arc<CatalogCache>,
}

impl Modrinth {
    pub fn new() -> Self {
        Self::with_cache(Arc::new(CatalogCache::default()))
    }

    pub(super) fn with_cache(cache: Arc<CatalogCache>) -> Self {
        Self {
            client: json::JsonClient::default(),
            base_url: MODRINTH_API_BASE.to_owned(),
            cache,
        }
    }

    #[cfg(test)]
    pub(super) fn with_base_url_and_cache(
        base_url: impl Into<String>,
        cache: Arc<CatalogCache>,
    ) -> Self {
        Self {
            client: json::JsonClient::default(),
            base_url: base_url.into(),
            cache,
        }
    }

    fn request(&self, url: surf::Url) -> Result<surf::RequestBuilder> {
        Ok(self.client.get(url)?)
    }

    fn endpoint(&self, path: &[&str]) -> Result<surf::Url> {
        build_url(&self.base_url, path)
    }

    #[cfg(test)]
    fn url(path: &[&str]) -> Result<surf::Url> {
        build_url(MODRINTH_API_BASE, path)
    }

    pub async fn search(
        &self,
        query: &str,
        offset: u32,
        compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        let search_query =
            SearchQuery::compatible_for(Provider::Modrinth, query, offset, compatibility.clone());
        self.search_filtered(&search_query, compatibility).await
    }

    pub async fn search_filtered(
        &self,
        search: &SearchQuery,
        instance_compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        let mut url = self.endpoint(&["search"])?;
        let facets = build_facets(search);
        url.query_pairs_mut()
            .append_pair("query", &search.query)
            .append_pair("facets", &facets)
            .append_pair("limit", "20")
            .append_pair("offset", &search.offset.to_string());
        let response: dto::Search = json::get(self.request(url)?).await?;
        let mut projects: Vec<CatalogProject> = response
            .hits
            .into_iter()
            .map(|hit| map_hit(hit, &search.filter_compatibility, instance_compatibility))
            .collect();
        if search.compatible_first {
            projects.sort_by_key(|p| !(p.compatible_with_filter && p.compatible_with_instance));
        }
        Ok(SearchPage {
            offset: search.offset,
            total: response.total_hits,
            projects,
            warning: None,
        })
    }

    pub async fn project_details(&self, project_id: &str) -> Result<ProjectDetails> {
        let project_url = self.endpoint(&["project", project_id])?;
        let versions_url = self.endpoint(&["project", project_id, "version"])?;
        let members_url = self.endpoint(&["project", project_id, "members"])?;

        let (project_res, versions_res, members_res) = futures::join!(
            json::get::<dto::Project>(self.request(project_url)?),
            json::get::<Vec<dto::Version>>(self.request(versions_url)?),
            json::get::<Vec<dto::TeamMember>>(self.request(members_url)?),
        );
        let project = project_res?;
        let mut versions = versions_res.unwrap_or_default();
        versions.sort_by(|left, right| right.date_published.cmp(&left.date_published));
        let author = members_res
            .ok()
            .map(|members| {
                members
                    .into_iter()
                    .map(|m| m.user.username)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown".into());

        let gallery = project
            .gallery
            .into_iter()
            .filter(|img| img.url.starts_with("https://"))
            .map(|img| GalleryItem {
                thumbnail_url: Some(img.url.clone()),
                url: img
                    .raw_url
                    .filter(|u| u.starts_with("https://"))
                    .unwrap_or(img.url),
                title: img.title,
                description: img.description,
            })
            .collect();

        let version_summaries = versions.into_iter().take(40).map(release_summary).collect();

        Ok(ProjectDetails {
            key: project_key(Provider::Modrinth, project.id),
            title: project.title,
            summary: project.description,
            body: project.body,
            author,
            icon_url: project.icon_url.filter(|u| u.starts_with("https://")),
            downloads: project.downloads,
            follows: Some(project.followers),
            gallery,
            versions: version_summaries,
        })
    }

    pub(super) async fn projects_metadata(
        &self,
        ids: &[String],
        budget: &super::RequestBudget,
    ) -> Result<HashMap<ProjectKey, ProjectMetadata>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut out = HashMap::with_capacity(ids.len());
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            let key = project_key(Provider::Modrinth, id.clone());
            if let Some(cached) = self.cache.get_metadata(&key) {
                out.insert(key, cached);
            } else {
                missing.push(id.clone());
            }
        }
        for chunk in missing.chunks(BATCH_CHUNK_SIZE) {
            let mut url = self.endpoint(&["projects"])?;
            url.query_pairs_mut()
                .append_pair("ids", &serde_json::to_string(chunk)?);
            let projects: Vec<dto::Project> = budget.get(self.request(url)?).await?;
            for project in projects {
                let key = project_key(Provider::Modrinth, project.id);
                let meta = ProjectMetadata {
                    key: key.clone(),
                    title: project.title,
                    summary: project.description,
                    author: String::new(),
                    icon_url: project.icon_url.filter(|u| u.starts_with("https://")),
                };
                self.cache.put_metadata(meta.clone());
                out.insert(key, meta);
            }
        }
        Ok(out)
    }

    pub async fn releases(
        &self,
        project: &str,
        compatibility: &Compatibility,
    ) -> Result<Vec<CatalogRelease>> {
        self.releases_bounded(project, compatibility, &mut super::RequestBudget::default())
            .await
    }

    pub(super) async fn releases_bounded(
        &self,
        project: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<CatalogRelease>> {
        let versions = self.version_records(project, compatibility, budget).await?;
        self.normalize_releases(versions, compatibility, budget)
            .await
    }

    pub(super) async fn version_summaries(
        &self,
        project: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<ReleaseSummary>> {
        let mut versions = self.version_records(project, compatibility, budget).await?;
        versions
            .retain(|version| compatible(version, compatibility) && download_file(version).is_ok());
        versions.sort_by(|left, right| right.date_published.cmp(&left.date_published));
        Ok(versions.into_iter().map(release_summary).collect())
    }

    async fn version_records(
        &self,
        project: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<dto::Version>> {
        let mut url = self.endpoint(&["project", project, "version"])?;
        url.query_pairs_mut()
            .append_pair(
                "game_versions",
                &serde_json::json!([compatibility.minecraft]).to_string(),
            )
            .append_pair(
                "loaders",
                &serde_json::json!([compatibility.loader]).to_string(),
            );
        budget.get(self.request(url)?).await
    }

    async fn prefetch_versions(&self, ids: &[String], budget: &super::RequestBudget) -> Result<()> {
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            if budget.cached_modrinth_version(id).is_none()
                && self.cache.get_modrinth_version(id).is_none()
            {
                missing.push(id.clone());
            }
        }
        for chunk in missing.chunks(BATCH_CHUNK_SIZE) {
            let mut url = self.endpoint(&["versions"])?;
            url.query_pairs_mut()
                .append_pair("ids", &serde_json::to_string(chunk)?);
            let fetched: Vec<dto::Version> = budget.get(self.request(url)?).await?;
            let mut returned = HashSet::with_capacity(fetched.len());
            for version in fetched {
                let id = version.id.clone();
                returned.insert(id.clone());
                let arc = Arc::new(version);
                self.cache
                    .put_modrinth_version(id.clone(), Some(arc.clone()));
                budget.remember_modrinth_version(id, Some(arc));
            }
            for requested in chunk {
                if !returned.contains(requested) {
                    self.cache.put_modrinth_version(requested.clone(), None);
                    budget.remember_modrinth_version(requested.clone(), None);
                }
            }
        }
        Ok(())
    }

    async fn normalize_releases(
        &self,
        mut versions: Vec<dto::Version>,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<CatalogRelease>> {
        versions.retain(|version| compatible(version, compatibility));
        versions.sort_by(|left, right| {
            channel_rank(&left.version_type)
                .cmp(&channel_rank(&right.version_type))
                .then_with(|| right.date_published.cmp(&left.date_published))
        });
        let candidates: Vec<dto::Version> = versions.into_iter().take(64).collect();
        let mut pinned_ids = Vec::new();
        for version in candidates.iter().take(24) {
            if version.dependencies.len() <= 64 {
                for dep in &version.dependencies {
                    if !matches!(dep.dependency_type.as_str(), "optional" | "embedded") {
                        if let Some(exact) = &dep.version_id {
                            pinned_ids.push(exact.clone());
                        }
                    }
                }
            }
        }
        if !pinned_ids.is_empty() {
            self.prefetch_versions(&pinned_ids, budget).await?;
        }

        let mut releases = Vec::new();
        for version in candidates {
            match self.normalize(&version, compatibility, budget).await {
                Ok(release) => releases.push(release),
                Err(ContentError::CandidateUnavailable(reason)) => {
                    tracing::debug!(%reason, "skipping unavailable Modrinth release")
                }
                Err(error) => return Err(error),
            }
            if releases.len() == 16 {
                break;
            }
        }
        Ok(releases)
    }

    pub async fn exact_release(
        &self,
        release: &str,
        compatibility: &Compatibility,
    ) -> Result<CatalogRelease> {
        self.exact_release_bounded(release, compatibility, &mut super::RequestBudget::default())
            .await
    }

    pub(super) async fn exact_release_bounded(
        &self,
        release: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<CatalogRelease> {
        let version = self.version(release, budget).await?;
        if !compatible(&version, compatibility) {
            return Err(ContentError::CandidateUnavailable(format!(
                "exact dependency {} is incompatible with the instance",
                version.name
            )));
        }
        self.normalize(&version, compatibility, budget).await
    }

    async fn version(&self, id: &str, budget: &super::RequestBudget) -> Result<Arc<dto::Version>> {
        let unavailable =
            || ContentError::CandidateUnavailable(format!("Modrinth release {id} was not found"));
        if let Some(cached) = budget.cached_modrinth_version(id) {
            return cached.ok_or_else(unavailable);
        }
        if let Some(cached) = self.cache.get_modrinth_version(id) {
            return cached.ok_or_else(unavailable);
        }
        let result: Result<dto::Version> = budget
            .get(self.request(self.endpoint(&["version", id])?)?)
            .await;
        match result {
            Ok(version) if version.id == id => {
                let version = Arc::new(version);
                self.cache
                    .put_modrinth_version(id.to_owned(), Some(version.clone()));
                budget.remember_modrinth_version(id.to_owned(), Some(version.clone()));
                Ok(version)
            }
            Ok(_) => Err(ContentError::Invalid(
                "Modrinth returned a different exact release".into(),
            )),
            Err(ContentError::Http(404)) => {
                self.cache.put_modrinth_version(id.to_owned(), None);
                budget.remember_modrinth_version(id.to_owned(), None);
                Err(unavailable())
            }
            Err(error) => Err(error),
        }
    }

    async fn normalize(
        &self,
        version: &dto::Version,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<CatalogRelease> {
        if version.dependencies.len() > 64 {
            return Err(ContentError::CandidateUnavailable(
                "release dependency count exceeds the limit".into(),
            ));
        }
        let file = download_file(version)?;
        let mut dependencies = Vec::new();
        for dependency in &version.dependencies {
            let kind = match dependency.dependency_type.as_str() {
                "required" => DependencyKind::Required,
                "optional" => DependencyKind::Optional,
                "incompatible" => DependencyKind::Incompatible,
                "embedded" => DependencyKind::Embedded,
                other => DependencyKind::Unknown(other.to_owned()),
            };
            if matches!(kind, DependencyKind::Embedded | DependencyKind::Optional) {
                continue;
            }
            let (project, exact_release) = if let Some(project) = &dependency.project_id {
                let exact = match (&dependency.version_id, &kind) {
                    (Some(exact), DependencyKind::Required) => {
                        // Modrinth authors frequently clone releases across loaders,
                        // leaving `version_id` pointing at a Fabric build while
                        // `project_id` identifies the cross-loader dependency.
                        // Keep the exact pin when that version actually matches the
                        // instance compatibility; otherwise resolve by `project_id`.
                        match self.version(exact, budget).await {
                            Ok(target)
                                if target.project_id == *project
                                    && compatible(&target, compatibility) =>
                            {
                                Some(exact.clone())
                            }
                            Ok(_) | Err(ContentError::CandidateUnavailable(_)) => None,
                            Err(error) => return Err(error),
                        }
                    }
                    (exact, _) => exact.clone(),
                };
                (project.clone(), exact)
            } else if let Some(exact) = &dependency.version_id {
                let target = match self.version(exact, budget).await {
                    Ok(target) => target,
                    Err(ContentError::CandidateUnavailable(_))
                        if matches!(kind, DependencyKind::Incompatible) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if matches!(kind, DependencyKind::Required) && !compatible(&target, compatibility) {
                    return Err(ContentError::CandidateUnavailable(format!(
                        "{} requires {}, which is incompatible with Minecraft {} ({})",
                        version.name, target.name, compatibility.minecraft, compatibility.loader
                    )));
                }
                (target.project_id.clone(), Some(exact.clone()))
            } else {
                return Err(ContentError::CandidateUnavailable(
                    "dependency has neither project_id nor version_id".into(),
                ));
            };
            dependencies.push(Dependency {
                project: project_key(Provider::Modrinth, project),
                exact_release,
                kind,
            });
        }
        Ok(CatalogRelease {
            key: ReleaseKey {
                project: project_key(Provider::Modrinth, version.project_id.clone()),
                release_id: version.id.clone(),
            },
            title: version.name.clone(),
            version_number: version.version_number.clone(),
            dependencies,
            file,
        })
    }
}

fn build_facets(search: &SearchQuery) -> String {
    let mut groups: Vec<Vec<String>> = vec![vec!["project_type:mod".into()]];
    if !search.show_incompatible {
        if !search.filter_compatibility.minecraft.is_empty() {
            groups.push(vec![format!(
                "versions:{}",
                search.filter_compatibility.minecraft
            )]);
        }
        if !search.filter_compatibility.loader.is_empty() {
            groups.push(vec![format!(
                "categories:{}",
                search.filter_compatibility.loader.to_ascii_lowercase()
            )]);
        }
    }
    if search.environment.client {
        groups.push(vec![
            "client_side:required".into(),
            "client_side:optional".into(),
        ]);
    }
    if search.environment.server {
        groups.push(vec![
            "server_side:required".into(),
            "server_side:optional".into(),
        ]);
    }
    if !search.categories.is_empty() {
        let or_group = search
            .categories
            .iter()
            .map(|c| format!("categories:{}", c.modrinth_slug()))
            .collect();
        groups.push(or_group);
    }
    serde_json::to_string(&groups).unwrap_or_else(|_| "[[\"project_type:mod\"]]".into())
}

fn build_url(base: &str, path: &[&str]) -> Result<surf::Url> {
    let mut url =
        surf::Url::parse(base).map_err(|_| ContentError::Invalid("Invalid API base URL".into()))?;
    url.path_segments_mut()
        .map_err(|_| ContentError::Invalid("Invalid API base URL".into()))?
        .pop_if_empty()
        .extend(path.iter().copied());
    Ok(url)
}

const KNOWN_PLATFORMS: &[&str] = &[
    "fabric",
    "forge",
    "neoforge",
    "quilt",
    "liteloader",
    "rift",
    "modloader",
    "datapack",
    "bukkit",
    "spigot",
    "paper",
    "purpur",
    "sponge",
    "velocity",
    "bungeecord",
    "waterfall",
    "folia",
];

fn hit_matches(hit: &dto::Hit, compatibility: &Compatibility) -> bool {
    let loader = compatibility.loader.to_ascii_lowercase();
    let version_ok = compatibility.minecraft.is_empty()
        || (!hit.versions.is_empty() && hit.versions.iter().any(|v| v == &compatibility.minecraft));
    let loader_ok = loader.is_empty()
        || (!hit.categories.is_empty()
            && hit
                .categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&loader)));
    let not_server_only = !matches!(hit.client_side.as_deref(), Some("unsupported"));
    version_ok && loader_ok && not_server_only
}

/// Multi-loader Modrinth hits expose flat `versions` and `categories` arrays across all
/// historical releases, so `(version, loader)` pair existence must be verified against
/// actual project versions.
fn needs_release_verification(hit: &dto::Hit) -> bool {
    let platform_count = hit
        .categories
        .iter()
        .filter(|cat| {
            KNOWN_PLATFORMS
                .iter()
                .any(|known| cat.eq_ignore_ascii_case(known))
        })
        .count();
    let server_leaning = matches!(hit.client_side.as_deref(), Some("optional"))
        && matches!(hit.server_side.as_deref(), Some("required"));
    platform_count > 1 || server_leaning
}

fn map_hit(
    hit: dto::Hit,
    filter_compat: &Compatibility,
    instance_compat: &Compatibility,
) -> CatalogProject {
    let compatible_with_filter = hit_matches(&hit, filter_compat);
    let compatible_with_instance = hit_matches(&hit, instance_compat);
    let verify =
        (compatible_with_filter || compatible_with_instance) && needs_release_verification(&hit);
    let incompatibility = if compatible_with_filter && compatible_with_instance {
        None
    } else if !compatible_with_filter {
        Some(IncompatibilityReason::FilterMismatch)
    } else {
        Some(IncompatibilityReason::InstanceMismatch)
    };
    let key = project_key(Provider::Modrinth, hit.project_id);
    let icon_url = hit.icon_url.filter(|u| u.starts_with("https://"));
    let variant = ProviderVariant {
        key: key.clone(),
        compatible_with_filter,
        compatible_with_instance,
        incompatibility: incompatibility.clone(),
        needs_verification: verify,
        downloads: hit.downloads,
        follows: hit.follows,
        icon_url: icon_url.clone(),
    };
    CatalogProject {
        key,
        title: hit.title,
        summary: hit.description,
        author: hit.author,
        downloads: hit.downloads,
        slug: hit.slug,
        icon_url,
        follows: hit.follows,
        categories: hit.categories,
        compatible_with_filter,
        compatible_with_instance,
        incompatibility,
        variants: vec![variant],
    }
}

fn release_summary(version: dto::Version) -> ReleaseSummary {
    ReleaseSummary {
        id: version.id,
        version_number: version
            .version_number
            .unwrap_or_else(|| version.name.clone()),
        name: version.name,
        changelog: version.changelog,
        date_published: version.date_published,
        channel: version.version_type,
        game_versions: version.game_versions,
        loaders: version.loaders,
    }
}

fn download_file(version: &dto::Version) -> Result<DownloadFile> {
    let selected = select_file(&version.files).ok_or_else(|| {
        ContentError::CandidateUnavailable(format!("{} has no installable JAR", version.name))
    })?;
    let file = DownloadFile {
        file_name: selected.filename.clone(),
        url: selected.url.clone(),
        size_bytes: selected.size,
        sha1: selected.hashes.sha1.clone(),
        sha512: selected.hashes.sha512.clone(),
    };
    file.validate()?;
    Ok(file)
}

fn channel_rank(version_type: &str) -> Option<u8> {
    match version_type {
        "release" => Some(0),
        "beta" => Some(1),
        "alpha" => Some(2),
        _ => None,
    }
}

fn compatible(version: &dto::Version, compatibility: &Compatibility) -> bool {
    !matches!(
        version.environment.as_deref(),
        Some("server_only" | "dedicated_server_only")
    ) && channel_rank(&version.version_type).is_some()
        && version.game_versions.contains(&compatibility.minecraft)
        && version
            .loaders
            .iter()
            .any(|loader| loader.eq_ignore_ascii_case(&compatibility.loader))
}

fn select_file(files: &[dto::File]) -> Option<&dto::File> {
    let installable = |file: &&dto::File| {
        file.filename.to_ascii_lowercase().ends_with(".jar")
            && !matches!(
                file.file_type.as_deref(),
                Some("sources-jar" | "dev-jar" | "javadoc-jar" | "signature")
            )
    };
    files
        .iter()
        .filter(installable)
        .find(|file| file.primary)
        .or_else(|| files.iter().find(installable))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[async_std::test]
    async fn a_release_with_an_unresolvable_dependency_does_not_hide_alternatives() {
        let version = serde_json::json!({
            "id": "valid", "project_id": "project", "name": "Example",
            "version_type": "release", "date_published": "2026-01-01",
            "game_versions": ["1.21.1"], "loaders": ["fabric"],
            "files": [{
                "filename": "mod.jar", "url": "https://example.invalid/mod.jar",
                "size": 3, "primary": true, "hashes": {"sha512": "a".repeat(128)}
            }]
        });
        let mut invalid = version.clone();
        invalid["id"] = serde_json::json!("invalid");
        invalid["date_published"] = serde_json::json!("2026-01-03");
        invalid["dependencies"] = serde_json::json!([{"dependency_type": "required"}]);
        let versions = serde_json::from_value(serde_json::json!([invalid, version])).unwrap();
        let compatibility = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        let releases = Modrinth::new()
            .normalize_releases(
                versions,
                &compatibility,
                &mut super::super::RequestBudget::default(),
            )
            .await
            .unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].key.release_id, "valid");
    }

    #[async_std::test]
    async fn release_channels_rank_before_publication_date() {
        let versions = [
            ("alpha", "2026-01-05"),
            ("beta", "2026-01-03"),
            ("release", "2026-01-01"),
            ("beta", "2026-01-04"),
            ("unknown", "2026-01-06"),
        ]
        .into_iter()
        .map(|(channel, date)| {
            serde_json::from_value(serde_json::json!({
                "id": date, "project_id": "project", "name": "Example",
                "version_type": channel, "date_published": date,
                "game_versions": ["1.21"], "loaders": ["neoforge"],
                "files": [{
                    "filename": "mod.jar", "url": "https://example.invalid/mod.jar",
                    "size": 3, "primary": true, "hashes": {"sha512": "a".repeat(128)}
                }]
            }))
            .unwrap()
        })
        .collect();
        let releases = Modrinth::new()
            .normalize_releases(
                versions,
                &Compatibility {
                    minecraft: "1.21".into(),
                    loader: "neoforge".into(),
                },
                &mut super::super::RequestBudget::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            releases
                .iter()
                .map(|release| release.key.release_id.as_str())
                .collect::<Vec<_>>(),
            ["2026-01-01", "2026-01-04", "2026-01-03", "2026-01-05"]
        );
    }

    #[test]
    fn sources_are_never_installed_as_the_primary_mod() {
        let files: Vec<dto::File> = serde_json::from_value(serde_json::json!([
            {"filename":"sources.jar","url":"https://cdn.modrinth.com/sources.jar","size":1,"primary":true,"file_type":"sources-jar","hashes":{}},
            {"filename":"mod.jar","url":"https://cdn.modrinth.com/mod.jar","size":2,"primary":false,"file_type":null,"hashes":{}}
        ])).unwrap();
        assert_eq!(select_file(&files).unwrap().filename, "mod.jar");
    }

    #[test]
    fn url_segments_cannot_escape_into_a_query_or_another_host() {
        let url = Modrinth::url(&["project", "a/b?token=bad", "version"]).unwrap();
        assert_eq!(url.host_str(), Some("api.modrinth.com"));
        assert_eq!(Modrinth::url(&["search"]).unwrap().path(), "/v2/search");
        assert!(url.query().is_none());
    }

    #[test]
    fn show_incompatible_omits_version_facets_and_marks_hit_compatibility() {
        let compat = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        let mut query =
            SearchQuery::compatible_for(Provider::Modrinth, "sodium", 0, compat.clone());
        assert!(build_facets(&query).contains("versions:1.21.1"));
        assert!(build_facets(&query).contains("categories:fabric"));

        query.show_incompatible = true;
        query.categories = vec![ModCategory::Optimization, ModCategory::Utility];
        query.environment.client = true;
        let facets = build_facets(&query);
        assert!(!facets.contains("versions:1.21.1"));
        assert!(facets.contains("categories:optimization"));
        assert!(facets.contains("client_side:required"));

        let hit: dto::Hit = serde_json::from_value(serde_json::json!({
            "project_id": "AANobbMI",
            "slug": "sodium",
            "title": "Sodium",
            "description": "Fast renderer",
            "author": "jellysquid3",
            "downloads": 1000,
            "follows": 50,
            "icon_url": "https://cdn.modrinth.com/icon.webp",
            "categories": ["fabric", "optimization"],
            "versions": ["1.20.1"]
        }))
        .unwrap();
        let mapped = map_hit(hit, &compat, &compat);
        assert!(!mapped.compatible_with_filter);
        assert!(!mapped.compatible_with_instance);
        assert!(mapped.preferred_addable_key().is_none());
    }
}
