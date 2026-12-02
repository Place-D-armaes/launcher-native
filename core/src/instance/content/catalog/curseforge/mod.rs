mod dto;
pub mod mapping;

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::{cache::CatalogCache, types::*};
use crate::instance::content::{
    error::{ContentError, Result},
    model::{Dependency, ProjectKey, Provider, ReleaseKey},
};
use crate::utils::download::json;

const CURSEFORGE_API_BASE: &str = "https://api.curseforge.com/v1/";
const BATCH_CHUNK_SIZE: usize = 100;

pub struct CurseForge {
    client: json::JsonClient,
    key: Option<String>,
    base_url: String,
    cache: Arc<CatalogCache>,
}

impl CurseForge {
    pub fn new(key: Option<String>) -> Self {
        Self::with_cache(key, Arc::new(CatalogCache::default()))
    }

    pub(super) fn with_cache(key: Option<String>, cache: Arc<CatalogCache>) -> Self {
        Self {
            client: json::JsonClient::default(),
            key: key
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            base_url: CURSEFORGE_API_BASE.to_owned(),
            cache,
        }
    }

    #[cfg(test)]
    pub(super) fn with_base_url_and_cache(
        base_url: impl Into<String>,
        key: Option<String>,
        cache: Arc<CatalogCache>,
    ) -> Self {
        Self {
            client: json::JsonClient::default(),
            key: key
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            base_url: base_url.into(),
            cache,
        }
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    fn validated_key(&self) -> Result<&str> {
        let key = self
            .key
            .as_deref()
            .ok_or(ContentError::MissingCurseForgeKey)?;
        if !key.bytes().all(|byte| (0x21..=0x7E).contains(&byte)) {
            return Err(ContentError::Invalid(
                "CurseForge API key must contain printable ASCII characters only".into(),
            ));
        }
        Ok(key)
    }

    fn request(&self, url: surf::Url) -> Result<surf::RequestBuilder> {
        let key = self.validated_key()?;
        Ok(self.client.get(url)?.header("x-api-key", key))
    }

    fn post_request(
        &self,
        url: surf::Url,
        body: &impl serde::Serialize,
    ) -> Result<surf::RequestBuilder> {
        let key = self.validated_key()?;
        Ok(self.client.post_json(url, body)?.header("x-api-key", key))
    }

    fn endpoint(&self, path: &[&str]) -> surf::Url {
        build_url(&self.base_url, path)
    }

    #[cfg(test)]
    fn url(path: &[&str]) -> surf::Url {
        build_url(CURSEFORGE_API_BASE, path)
    }

    pub async fn search(
        &self,
        query: &str,
        offset: u32,
        compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        let search_query =
            SearchQuery::compatible_for(Provider::CurseForge, query, offset, compatibility.clone());
        self.search_filtered(&search_query, compatibility).await
    }

    pub async fn search_filtered(
        &self,
        search: &SearchQuery,
        instance_compatibility: &Compatibility,
    ) -> Result<SearchPage> {
        let mut url = self.endpoint(&["mods", "search"]);
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("gameId", "432")
                .append_pair("classId", "6")
                .append_pair("searchFilter", &search.query)
                .append_pair("index", &search.offset.to_string())
                .append_pair("pageSize", "20");

            if !search.show_incompatible {
                if !search.filter_compatibility.minecraft.is_empty() {
                    pairs.append_pair("gameVersion", &search.filter_compatibility.minecraft);
                }
                if !search.filter_compatibility.loader.is_empty() {
                    pairs.append_pair(
                        "modLoaderType",
                        loader_id(&search.filter_compatibility.loader)?,
                    );
                }
            }

            let category_ids: Vec<u32> = search
                .categories
                .iter()
                .copied()
                .filter_map(mapping::category_id)
                .collect();
            if category_ids.len() == 1 {
                pairs.append_pair("categoryId", &category_ids[0].to_string());
            } else if category_ids.len() > 1 {
                pairs.append_pair("categoryIds", &serde_json::to_string(&category_ids)?);
            }
        }

        let response: dto::Search = json::get(self.request(url)?).await?;
        let mut projects: Vec<CatalogProject> = response
            .data
            .into_iter()
            .map(|project| {
                map_project(
                    project,
                    &search.filter_compatibility,
                    instance_compatibility,
                )
            })
            .collect();
        if search.compatible_first {
            projects.sort_by_key(|p| !(p.compatible_with_filter && p.compatible_with_instance));
        }

        Ok(SearchPage {
            offset: search.offset,
            total: response.pagination.total_count,
            projects,
            warning: None,
        })
    }

    pub async fn project_details(&self, mod_id: &str) -> Result<ProjectDetails> {
        let mod_url = self.endpoint(&["mods", mod_id]);
        let desc_url = self.endpoint(&["mods", mod_id, "description"]);
        let mut files_url = self.endpoint(&["mods", mod_id, "files"]);
        files_url.query_pairs_mut().append_pair("pageSize", "30");

        let (mod_res, desc_res, files_res) = futures::join!(
            json::get::<dto::Response<dto::Project>>(self.request(mod_url)?),
            json::get::<dto::Response<String>>(self.request(desc_url)?),
            json::get::<dto::Response<Vec<dto::File>>>(self.request(files_url)?),
        );

        let project = mod_res?.data;
        let body = desc_res
            .map(|r| mapping::html_to_plain_text(&r.data))
            .unwrap_or_else(|_| project.summary.clone());
        let mut files = files_res.map(|r| r.data).unwrap_or_default();
        files.sort_by(|a, b| b.file_date.cmp(&a.file_date));

        let author = project
            .authors
            .into_iter()
            .map(|a| a.name)
            .collect::<Vec<_>>()
            .join(", ");
        let icon_url = extract_logo(project.logo);

        let gallery = project
            .screenshots
            .into_iter()
            .filter_map(|shot| {
                let full = shot.url.filter(|u| u.starts_with("https://"))?;
                let thumb = shot
                    .thumbnail_url
                    .filter(|u| u.starts_with("https://"))
                    .or_else(|| Some(full.clone()));
                Some(GalleryItem {
                    url: full,
                    thumbnail_url: thumb,
                    title: shot.title,
                    description: shot.description,
                })
            })
            .collect();

        let versions = files.into_iter().map(release_summary).collect();

        Ok(ProjectDetails {
            key: project_key(Provider::CurseForge, project.id.to_string()),
            title: project.name,
            summary: project.summary,
            body,
            author: if author.is_empty() {
                "Unknown".into()
            } else {
                author
            },
            icon_url,
            downloads: project.download_count.max(0.0) as u64,
            follows: project.thumbs_up_count,
            gallery,
            versions,
        })
    }

    pub(super) async fn projects_metadata(
        &self,
        ids: &[String],
        budget: &super::RequestBudget,
    ) -> Result<HashMap<ProjectKey, ProjectMetadata>> {
        let mut out = HashMap::new();
        let mut missing_numeric = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            let key = project_key(Provider::CurseForge, id.clone());
            if let Some(cached) = self.cache.get_metadata(&key) {
                out.insert(key, cached);
            } else if let Ok(numeric) = id.parse::<u64>() {
                missing_numeric.push(numeric);
            }
        }
        for chunk in missing_numeric.chunks(BATCH_CHUNK_SIZE) {
            let url = self.endpoint(&["mods"]);
            let body = serde_json::json!({ "modIds": chunk });
            let response: Result<dto::Response<Vec<dto::Project>>> =
                budget.get(self.post_request(url, &body)?).await;
            if let Ok(resp) = response {
                for p in resp.data {
                    let key = project_key(Provider::CurseForge, p.id.to_string());
                    let author = p
                        .authors
                        .into_iter()
                        .map(|a| a.name)
                        .collect::<Vec<_>>()
                        .join(", ");
                    let meta = ProjectMetadata {
                        key: key.clone(),
                        title: p.name,
                        summary: p.summary,
                        author,
                        icon_url: extract_logo(p.logo),
                    };
                    self.cache.put_metadata(meta.clone());
                    out.insert(key, meta);
                }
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
        available_releases(
            self.compatible_files(project, compatibility, budget)
                .await?,
        )
    }

    pub(super) async fn version_summaries(
        &self,
        project: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<ReleaseSummary>> {
        let mut files = self
            .compatible_files(project, compatibility, budget)
            .await?;
        files.retain(|file| download_file(file).is_ok());
        files.sort_by(|left, right| right.file_date.cmp(&left.file_date));
        Ok(files.into_iter().map(release_summary).collect())
    }

    async fn compatible_files(
        &self,
        project: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<Vec<dto::File>> {
        let mut versions = Vec::new();
        for page in 0..MAX_FILE_PAGES {
            let files = self
                .files_page(project, compatibility, page, budget)
                .await?;
            let done = files.len() < FILE_PAGE_SIZE;
            versions.extend(
                files
                    .into_iter()
                    .filter(|file| eligible(file, project, compatibility)),
            );
            if done {
                break;
            }
        }
        Ok(versions)
    }

    pub async fn exact_release(
        &self,
        project: &str,
        release: &str,
        compatibility: &Compatibility,
    ) -> Result<CatalogRelease> {
        self.exact_release_bounded(
            project,
            release,
            compatibility,
            &mut super::RequestBudget::default(),
        )
        .await
    }

    pub(super) async fn exact_release_bounded(
        &self,
        project: &str,
        release: &str,
        compatibility: &Compatibility,
        budget: &super::RequestBudget,
    ) -> Result<CatalogRelease> {
        // Only the filtered files endpoint confirms loader compatibility.
        for page in 0..MAX_FILE_PAGES {
            let files = self
                .files_page(project, compatibility, page, budget)
                .await?;
            let done = files.len() < FILE_PAGE_SIZE;
            if let Some(file) = files
                .into_iter()
                .find(|file| file.id.to_string() == release)
            {
                if eligible(&file, project, compatibility) {
                    return normalize(file);
                }
                break;
            }
            if done {
                break;
            }
        }
        Err(ContentError::CandidateUnavailable(format!(
            "CurseForge release {release} could not be confirmed for {} on {}",
            compatibility.loader, compatibility.minecraft
        )))
    }

    async fn files_page(
        &self,
        project: &str,
        compatibility: &Compatibility,
        page: usize,
        budget: &super::RequestBudget,
    ) -> Result<Vec<dto::File>> {
        let url = files_url_with_base(&self.base_url, project, compatibility, page)?;
        let response: dto::Response<Vec<dto::File>> = budget.get(self.request(url)?).await?;
        Ok(response.data)
    }
}

const MAX_FILE_PAGES: usize = 4;
const FILE_PAGE_SIZE: usize = 50;

fn release_summary(file: dto::File) -> ReleaseSummary {
    let mut loaders = Vec::new();
    let mut game_versions = Vec::new();
    for version in file.game_versions {
        if loader_num(&version).is_some() {
            loaders.push(version);
        } else if version.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            game_versions.push(version);
        }
    }
    ReleaseSummary {
        id: file.id.to_string(),
        version_number: file.file_name,
        name: file.display_name,
        changelog: None,
        date_published: file.file_date,
        channel: match file.release_type {
            1 => "release",
            2 => "beta",
            3 => "alpha",
            _ => "",
        }
        .into(),
        game_versions,
        loaders,
    }
}

fn extract_logo(logo: Option<dto::Logo>) -> Option<String> {
    logo.and_then(|l| {
        l.thumbnail_url
            .filter(|u| u.starts_with("https://"))
            .or_else(|| l.url.filter(|u| u.starts_with("https://")))
    })
}

fn release_channel_rank(release_type: u32) -> Option<u8> {
    match release_type {
        1 => Some(0), // Release
        2 => Some(1), // Beta
        3 => Some(2), // Alpha
        _ => None,
    }
}

fn build_url(base: &str, path: &[&str]) -> surf::Url {
    let mut url = surf::Url::parse(base).unwrap();
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .extend(path.iter().copied());
    url
}

fn confirmed_in_latest_files(project: &dto::Project, compatibility: &Compatibility) -> bool {
    let mod_id = project.id.to_string();
    project.latest_files.iter().any(|file| {
        eligible(file, &mod_id, compatibility)
            && (compatibility.loader.is_empty()
                || file
                    .game_versions
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(&compatibility.loader)))
            && download_file(file).is_ok()
    })
}

fn project_matches(project: &dto::Project, compatibility: &Compatibility) -> bool {
    if project.allow_mod_distribution == Some(false) {
        return false;
    }
    if confirmed_in_latest_files(project, compatibility) {
        return true;
    }
    if project.latest_files_indexes.is_empty() {
        return false;
    }
    let expected_loader = loader_num(&compatibility.loader);
    if !compatibility.loader.is_empty() && expected_loader.is_none() {
        return false;
    }
    project.latest_files_indexes.iter().any(|idx| {
        let version_ok =
            compatibility.minecraft.is_empty() || idx.game_version == compatibility.minecraft;
        let loader_ok = match expected_loader {
            Some(expected) => idx.mod_loader == Some(expected),
            None => true,
        };
        let release_ok = idx
            .release_type
            .is_none_or(|rt| release_channel_rank(rt).is_some());
        version_ok && loader_ok && release_ok
    })
}

fn index_matches_ignoring_distribution(
    project: &dto::Project,
    compatibility: &Compatibility,
) -> bool {
    let expected_loader = loader_num(&compatibility.loader);
    if !compatibility.loader.is_empty() && expected_loader.is_none() {
        return false;
    }
    project.latest_files_indexes.iter().any(|idx| {
        let version_ok =
            compatibility.minecraft.is_empty() || idx.game_version == compatibility.minecraft;
        let loader_ok = match expected_loader {
            Some(expected) => idx.mod_loader == Some(expected),
            None => true,
        };
        version_ok && loader_ok
    })
}

fn map_project(
    project: dto::Project,
    filter_compat: &Compatibility,
    instance_compat: &Compatibility,
) -> CatalogProject {
    let distribution_disabled = project.allow_mod_distribution == Some(false);
    let compatible_with_filter = project_matches(&project, filter_compat);
    let compatible_with_instance = project_matches(&project, instance_compat);

    let confirmed_filter =
        !compatible_with_filter || confirmed_in_latest_files(&project, filter_compat);
    let confirmed_instance =
        !compatible_with_instance || confirmed_in_latest_files(&project, instance_compat);
    let needs_verification = (compatible_with_filter || compatible_with_instance)
        && !(confirmed_filter && confirmed_instance);

    let incompatibility = if compatible_with_filter && compatible_with_instance {
        None
    } else if distribution_disabled
        && (index_matches_ignoring_distribution(&project, instance_compat)
            || index_matches_ignoring_distribution(&project, filter_compat))
    {
        Some(IncompatibilityReason::DistributionDisabled)
    } else if !compatible_with_filter {
        Some(IncompatibilityReason::FilterMismatch)
    } else {
        Some(IncompatibilityReason::InstanceMismatch)
    };

    let key = project_key(Provider::CurseForge, project.id.to_string());
    let downloads = project.download_count.max(0.0) as u64;
    let icon_url = extract_logo(project.logo);
    let variant = ProviderVariant {
        key: key.clone(),
        compatible_with_filter,
        compatible_with_instance,
        incompatibility: incompatibility.clone(),
        needs_verification,
        downloads,
        follows: project.thumbs_up_count,
        icon_url: icon_url.clone(),
    };
    CatalogProject {
        key,
        title: project.name,
        summary: project.summary,
        author: project
            .authors
            .into_iter()
            .map(|author| author.name)
            .collect::<Vec<_>>()
            .join(", "),
        downloads,
        slug: project.slug,
        icon_url,
        follows: project.thumbs_up_count,
        categories: project.categories.into_iter().map(|c| c.name).collect(),
        compatible_with_filter,
        compatible_with_instance,
        incompatibility,
        variants: vec![variant],
    }
}

#[cfg(test)]
fn files_url(project: &str, compatibility: &Compatibility, page: usize) -> Result<surf::Url> {
    files_url_with_base(CURSEFORGE_API_BASE, project, compatibility, page)
}

fn files_url_with_base(
    base: &str,
    project: &str,
    compatibility: &Compatibility,
    page: usize,
) -> Result<surf::Url> {
    let mut url = build_url(base, &["mods", project, "files"]);
    url.query_pairs_mut()
        .append_pair("gameVersion", &compatibility.minecraft)
        .append_pair("modLoaderType", loader_id(&compatibility.loader)?)
        .append_pair("pageSize", &FILE_PAGE_SIZE.to_string())
        .append_pair("index", &(page * FILE_PAGE_SIZE).to_string());
    Ok(url)
}

fn eligible(file: &dto::File, project: &str, compatibility: &Compatibility) -> bool {
    file.mod_id.to_string() == project
        && release_channel_rank(file.release_type).is_some()
        && file.is_server_pack != Some(true)
        && file.game_versions.contains(&compatibility.minecraft)
}

fn available_releases(mut versions: Vec<dto::File>) -> Result<Vec<CatalogRelease>> {
    versions.sort_by(|left, right| {
        release_channel_rank(left.release_type)
            .cmp(&release_channel_rank(right.release_type))
            .then_with(|| right.file_date.cmp(&left.file_date))
    });
    let mut releases = Vec::new();
    for candidate in versions {
        match normalize(candidate) {
            Ok(release) => releases.push(release),
            Err(ContentError::CandidateUnavailable(reason)) => {
                tracing::debug!(%reason, "skipping unavailable CurseForge file")
            }
            Err(error) => return Err(error),
        }
        if releases.len() == 16 {
            break;
        }
    }
    Ok(releases)
}

fn loader_num(loader: &str) -> Option<u32> {
    match loader.to_ascii_lowercase().as_str() {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    }
}

fn loader_id(loader: &str) -> Result<&'static str> {
    match loader.to_ascii_lowercase().as_str() {
        "forge" => Ok("1"),
        "fabric" => Ok("4"),
        "quilt" => Ok("5"),
        "neoforge" => Ok("6"),
        _ => Err(ContentError::Invalid(format!(
            "CurseForge automatic selection for {loader} is not supported yet"
        ))),
    }
}

fn download_file(file: &dto::File) -> Result<DownloadFile> {
    let url = file
        .download_url
        .clone()
        .filter(|value| !value.is_empty())
        .filter(|_| file.is_available)
        .ok_or_else(|| {
            ContentError::CandidateUnavailable(format!(
                "{}: author or provider does not allow automatic installation",
                file.display_name
            ))
        })?;
    let download = DownloadFile {
        file_name: file.file_name.clone(),
        url,
        size_bytes: file.file_length,
        sha1: file
            .hashes
            .iter()
            .find(|hash| hash.algo == 1)
            .map(|hash| hash.value.clone()),
        sha512: None,
    };
    download.validate()?;
    Ok(download)
}

fn normalize(file: dto::File) -> Result<CatalogRelease> {
    let download = download_file(&file)?;
    const MAX_DEPENDENCIES: usize = 64;
    let dependencies: Vec<Dependency> = file
        .dependencies
        .into_iter()
        .filter_map(|dependency| {
            let kind = mapping::dependency_kind(dependency.relation_type);
            if matches!(
                kind,
                crate::instance::content::model::DependencyKind::Optional
                    | crate::instance::content::model::DependencyKind::Embedded
                    | crate::instance::content::model::DependencyKind::Tool
                    | crate::instance::content::model::DependencyKind::Include
            ) {
                return None;
            }
            Some(Dependency {
                project: project_key(Provider::CurseForge, dependency.mod_id.to_string()),
                exact_release: None,
                kind,
            })
        })
        .collect();
    if dependencies.len() > MAX_DEPENDENCIES {
        return Err(ContentError::CandidateUnavailable(
            "release declares too many dependencies".into(),
        ));
    }
    Ok(CatalogRelease {
        key: ReleaseKey {
            project: project_key(Provider::CurseForge, file.mod_id.to_string()),
            release_id: file.id.to_string(),
        },
        title: file.display_name.clone(),
        version_number: Some(file.display_name),
        dependencies,
        file: download,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compatible_file_listing_confirms_loader_and_skips_unavailable_releases() {
        let compatibility = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        let url = files_url("2", &compatibility, 1).unwrap();
        assert_eq!(url.path(), "/v1/mods/2/files");
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params.get("modLoaderType").unwrap(), "4");
        assert_eq!(params.get("gameVersion").unwrap(), "1.21.1");
        assert_eq!(params.get("index").unwrap(), "50");

        let file = serde_json::json!({
            "id": 1, "modId": 2, "displayName": "Example", "fileName": "mod.jar",
            "releaseType": 1, "isAvailable": true, "fileDate": "2026-01-01",
            "fileLength": 3, "downloadUrl": "https://example.invalid/mod.jar",
            "gameVersions": ["1.21.1"], "hashes": [{"algo": 1, "value": "a".repeat(40)}]
        });
        let mut unavailable = file.clone();
        unavailable["id"] = serde_json::json!(3);
        unavailable["downloadUrl"] = serde_json::Value::Null;
        let mut beta = file.clone();
        beta["id"] = serde_json::json!(4);
        beta["releaseType"] = serde_json::json!(2);
        beta["fileDate"] = serde_json::json!("2026-01-02");
        let mut alpha = beta.clone();
        alpha["id"] = serde_json::json!(5);
        alpha["releaseType"] = serde_json::json!(3);
        let versions = [alpha, beta, unavailable, file.clone()]
            .into_iter()
            .map(|value| serde_json::from_value(value).unwrap())
            .filter(|file| eligible(file, "2", &compatibility))
            .collect();
        let releases = available_releases(versions).unwrap();
        assert_eq!(
            releases
                .iter()
                .map(|release| release.key.release_id.as_str())
                .collect::<Vec<_>>(),
            ["1", "4", "5"]
        );

        let mut server = file;
        server["isServerPack"] = serde_json::json!(true);
        assert!(!eligible(
            &serde_json::from_value(server).unwrap(),
            "2",
            &compatibility
        ));
    }

    #[test]
    fn unsupported_loader_does_not_silently_become_forge() {
        assert!(loader_id("cleanroom").is_err());
    }
    #[test]
    fn absent_key_is_an_explicit_error_without_network() {
        let provider = CurseForge::new(None);
        assert_eq!(
            CurseForge::url(&["mods", "search"]).path(),
            "/v1/mods/search"
        );
        assert!(matches!(
            provider.request(CurseForge::url(&["mods"])),
            Err(ContentError::MissingCurseForgeKey)
        ));
    }
    #[test]
    fn disabled_distribution_never_invents_a_cdn_url() {
        let file: dto::File = serde_json::from_value(serde_json::json!({
            "id":1,"modId":2,"displayName":"Mod","fileName":"mod.jar","releaseType":1,
            "isAvailable":true,"fileDate":"2026-01-01","fileLength":3,"downloadUrl":null,
            "gameVersions":["1.21.1"],"hashes":[],"dependencies":[]
        }))
        .unwrap();
        assert!(normalize(file).is_err());
    }

    #[test]
    fn project_index_compatibility_evaluates_game_version_and_loader() {
        let project: dto::Project = serde_json::from_value(serde_json::json!({
            "id": 238222,
            "slug": "jei",
            "name": "Just Enough Items (JEI)",
            "summary": "Item viewer",
            "authors": [{"name": "mezz"}],
            "downloadCount": 120000.0,
            "latestFilesIndexes": [
                {"gameVersion": "1.21.1", "modLoader": 1, "releaseType": 1}
            ]
        }))
        .unwrap();
        let fabric = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "fabric".into(),
        };
        let forge = Compatibility {
            minecraft: "1.21.1".into(),
            loader: "forge".into(),
        };
        assert!(!project_matches(&project, &fabric));
        assert!(project_matches(&project, &forge));
    }
}
