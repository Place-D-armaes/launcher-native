use std::fmt;

use crate::instance::content::model::{Candidate, ProjectKey, Provider, ReleaseKey};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SourceFilter {
    #[default]
    All,
    Modrinth,
    CurseForge,
}

impl SourceFilter {
    pub const ALL: [Self; 3] = [Self::All, Self::Modrinth, Self::CurseForge];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "All Sources",
            Self::Modrinth => "Modrinth",
            Self::CurseForge => "CurseForge",
        }
    }
}

impl fmt::Display for SourceFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ModCategory {
    Adventure,
    Cursed,
    Decoration,
    Economy,
    Food,
    Library,
    Magic,
    Management,
    Mobs,
    Optimization,
    Social,
    Storage,
    Technology,
    Transportation,
    Utility,
    WorldGeneration,
}

impl ModCategory {
    pub const ALL: [Self; 16] = [
        Self::Adventure,
        Self::Cursed,
        Self::Decoration,
        Self::Economy,
        Self::Food,
        Self::Library,
        Self::Magic,
        Self::Management,
        Self::Mobs,
        Self::Optimization,
        Self::Social,
        Self::Storage,
        Self::Technology,
        Self::Transportation,
        Self::Utility,
        Self::WorldGeneration,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Adventure => "Adventure",
            Self::Cursed => "Cursed",
            Self::Decoration => "Decoration",
            Self::Economy => "Economy",
            Self::Food => "Food",
            Self::Library => "Library",
            Self::Magic => "Magic",
            Self::Management => "Management",
            Self::Mobs => "Mobs",
            Self::Optimization => "Optimization",
            Self::Social => "Social",
            Self::Storage => "Storage",
            Self::Technology => "Technology",
            Self::Transportation => "Transportation",
            Self::Utility => "Utility",
            Self::WorldGeneration => "World Generation",
        }
    }

    pub const fn modrinth_slug(self) -> &'static str {
        match self {
            Self::Adventure => "adventure",
            Self::Cursed => "cursed",
            Self::Decoration => "decoration",
            Self::Economy => "economy",
            Self::Food => "food",
            Self::Library => "library",
            Self::Magic => "magic",
            Self::Management => "management",
            Self::Mobs => "mobs",
            Self::Optimization => "optimization",
            Self::Social => "social",
            Self::Storage => "storage",
            Self::Technology => "technology",
            Self::Transportation => "transportation",
            Self::Utility => "utility",
            Self::WorldGeneration => "worldgen",
        }
    }
}

impl fmt::Display for ModCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnvironmentFilter {
    pub client: bool,
    pub server: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub query: String,
    pub source: SourceFilter,
    pub offset: u32,
    pub filter_compatibility: Compatibility,
    pub show_incompatible: bool,
    pub compatible_first: bool,
    pub environment: EnvironmentFilter,
    pub categories: Vec<ModCategory>,
}

impl SearchQuery {
    pub fn compatible_for(
        provider: Provider,
        query: &str,
        offset: u32,
        compatibility: Compatibility,
    ) -> Self {
        Self {
            query: query.to_owned(),
            source: match provider {
                Provider::Modrinth => SourceFilter::Modrinth,
                Provider::CurseForge => SourceFilter::CurseForge,
            },
            offset,
            filter_compatibility: compatibility,
            show_incompatible: false,
            compatible_first: true,
            environment: EnvironmentFilter::default(),
            categories: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IncompatibilityReason {
    FilterMismatch,
    InstanceMismatch,
    DistributionDisabled,
    UnresolvableDependency(String),
}

impl IncompatibilityReason {
    pub fn tooltip(&self) -> &str {
        match self {
            Self::FilterMismatch => "Not available for the selected Minecraft version or modloader",
            Self::InstanceMismatch => {
                "Incompatible with this instance's Minecraft version or modloader"
            }
            Self::DistributionDisabled => {
                "Author disabled third-party launcher downloads on CurseForge"
            }
            Self::UnresolvableDependency(reason) => reason.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderVariant {
    pub key: ProjectKey,
    pub compatible_with_filter: bool,
    pub compatible_with_instance: bool,
    #[serde(default)]
    pub incompatibility: Option<IncompatibilityReason>,
    #[serde(default)]
    pub needs_verification: bool,
    pub downloads: u64,
    pub follows: Option<u64>,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogProject {
    pub key: ProjectKey,
    pub title: String,
    pub summary: String,
    pub author: String,
    pub downloads: u64,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub follows: Option<u64>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default = "default_true")]
    pub compatible_with_filter: bool,
    #[serde(default = "default_true")]
    pub compatible_with_instance: bool,
    #[serde(default)]
    pub incompatibility: Option<IncompatibilityReason>,
    #[serde(default)]
    pub variants: Vec<ProviderVariant>,
}

const fn default_true() -> bool {
    true
}

impl CatalogProject {
    /// Returns variants eligible to be queued into the target instance,
    /// ordered by auto-priority (Modrinth first, then CurseForge).
    pub fn addable_variants(&self) -> Vec<&ProviderVariant> {
        if !self.compatible_with_filter || !self.compatible_with_instance {
            return Vec::new();
        }
        let mut eligible: Vec<_> = self
            .variants
            .iter()
            .filter(|v| v.compatible_with_filter && v.compatible_with_instance)
            .collect();
        eligible.sort_by_key(|v| match v.key.provider {
            Provider::Modrinth => 0u8,
            Provider::CurseForge => 1u8,
        });
        eligible
    }

    /// Returns the primary auto-prioritized ProjectKey when addable to queue.
    pub fn preferred_addable_key(&self) -> Option<&ProjectKey> {
        if let Some(first) = self.addable_variants().first() {
            Some(&first.key)
        } else if self.variants.is_empty()
            && self.compatible_with_filter
            && self.compatible_with_instance
        {
            Some(&self.key)
        } else {
            None
        }
    }

    /// Recomputes project-level compatibility flags, primary key, and tooltip reason from `variants`.
    pub fn sync_from_variants(&mut self) {
        if self.variants.is_empty() {
            if self.compatible_with_filter && self.compatible_with_instance {
                self.incompatibility = None;
            } else if self.incompatibility.is_none() {
                self.incompatibility = Some(if !self.compatible_with_filter {
                    IncompatibilityReason::FilterMismatch
                } else {
                    IncompatibilityReason::InstanceMismatch
                });
            }
            return;
        }

        let has_addable = self
            .variants
            .iter()
            .any(|v| v.compatible_with_filter && v.compatible_with_instance);
        self.compatible_with_filter = self.variants.iter().any(|v| v.compatible_with_filter);
        self.compatible_with_instance = self.variants.iter().any(|v| v.compatible_with_instance);

        if has_addable {
            self.incompatibility = None;
            if let Some(preferred) = self.preferred_addable_key().cloned() {
                self.key = preferred;
            }
        } else {
            self.compatible_with_instance =
                self.compatible_with_instance && !self.compatible_with_filter;
            let dist_disabled = self.variants.iter().any(|v| {
                matches!(
                    v.incompatibility,
                    Some(IncompatibilityReason::DistributionDisabled)
                )
            });
            self.incompatibility = if dist_disabled {
                Some(IncompatibilityReason::DistributionDisabled)
            } else if !self.compatible_with_filter {
                Some(IncompatibilityReason::FilterMismatch)
            } else {
                Some(IncompatibilityReason::InstanceMismatch)
            };
        }
    }

    pub fn incompatibility_tooltip(&self) -> &str {
        if let Some(reason) = &self.incompatibility {
            reason.tooltip()
        } else if !self.compatible_with_filter {
            IncompatibilityReason::FilterMismatch.tooltip()
        } else {
            IncompatibilityReason::InstanceMismatch.tooltip()
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchPage {
    pub projects: Vec<CatalogProject>,
    pub offset: u32,
    pub total: u64,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMetadata {
    pub key: ProjectKey,
    pub title: String,
    pub summary: String,
    pub author: String,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GalleryItem {
    pub url: String,
    pub thumbnail_url: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseSummary {
    pub id: String,
    pub name: String,
    pub version_number: String,
    pub changelog: Option<String>,
    pub date_published: String,
    #[serde(default)]
    pub channel: String,
    pub game_versions: Vec<String>,
    pub loaders: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectDetails {
    pub key: ProjectKey,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub author: String,
    pub icon_url: Option<String>,
    pub downloads: u64,
    pub follows: Option<u64>,
    pub gallery: Vec<GalleryItem>,
    pub versions: Vec<ReleaseSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadFile {
    pub file_name: String,
    pub url: String,
    pub size_bytes: u64,
    pub sha1: Option<String>,
    pub sha512: Option<String>,
}

impl DownloadFile {
    pub(crate) fn validate(&self) -> crate::instance::content::error::Result<()> {
        use crate::{instance::content::error::ContentError, utils::files};

        let invalid = |reason: &str| {
            ContentError::CandidateUnavailable(format!("{}: {reason}", self.file_name))
        };
        if !self.file_name.to_ascii_lowercase().ends_with(".jar")
            || files::portable_name::validate_file_name(&self.file_name).is_err()
        {
            return Err(invalid("invalid mod file name"));
        }
        if (self.sha1.is_none() && self.sha512.is_none())
            || self
                .sha1
                .as_ref()
                .is_some_and(|hash| !files::hash_valid(hash, 40))
            || self
                .sha512
                .as_ref()
                .is_some_and(|hash| !files::hash_valid(hash, 128))
        {
            return Err(invalid("missing or invalid checksum"));
        }
        let url = surf::Url::parse(&self.url).map_err(|_| invalid("invalid download URL"))?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(invalid("download requires HTTPS without credentials"));
        }
        if self.size_bytes > 2 * 1024 * 1024 * 1024 {
            return Err(invalid("file exceeds installation limit of 2 GiB"));
        }
        Ok(())
    }

    /// Наличие хотя бы одного ожидаемого hash обязательно. Проверяются все
    /// предоставленные алгоритмы, а не только первый подходящий.
    pub fn matches(&self, actual: &crate::utils::files::digest::FileDigests) -> bool {
        self.size_bytes == actual.size_bytes
            && (self.sha1.is_some() || self.sha512.is_some())
            && self
                .sha1
                .as_ref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(&actual.sha1))
            && self
                .sha512
                .as_ref()
                .is_none_or(|expected| expected.eq_ignore_ascii_case(&actual.sha512))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_available_hashes_and_size_are_checked() {
        let actual = crate::utils::files::digest::FileDigests {
            sha256: "local".into(),
            sha1: "abc".into(),
            sha512: "def".into(),
            size_bytes: 3,
        };
        let mut file = DownloadFile {
            file_name: "mod.jar".into(),
            url: "https://example.invalid/mod.jar".into(),
            size_bytes: 3,
            sha1: None,
            sha512: Some("DEF".into()),
        };
        assert!(file.matches(&actual));
        file.sha1 = Some("bad".into());
        assert!(!file.matches(&actual));
        file.sha1 = Some("ABC".into());
        assert!(file.matches(&actual));
        file.size_bytes = 4;
        assert!(!file.matches(&actual));
        file.size_bytes = 3;
        file.sha1 = None;
        file.sha512 = None;
        assert!(!file.matches(&actual));
    }

    #[test]
    fn preferred_addable_key_prioritizes_modrinth_and_respects_compatibility() {
        let mr = project_key(Provider::Modrinth, "dh-mr");
        let cf = project_key(Provider::CurseForge, "12345");
        let mut project = CatalogProject {
            key: cf.clone(),
            title: "Distant Horizons".into(),
            summary: "LOD mod".into(),
            author: "James_Seibel".into(),
            downloads: 100,
            slug: Some("distant-horizons".into()),
            icon_url: None,
            follows: Some(10),
            categories: vec![],
            compatible_with_filter: true,
            compatible_with_instance: true,
            incompatibility: None,
            variants: vec![
                ProviderVariant {
                    key: cf.clone(),
                    compatible_with_filter: true,
                    compatible_with_instance: true,
                    incompatibility: None,
                    needs_verification: false,
                    downloads: 100,
                    follows: None,
                    icon_url: None,
                },
                ProviderVariant {
                    key: mr.clone(),
                    compatible_with_filter: true,
                    compatible_with_instance: true,
                    incompatibility: None,
                    needs_verification: false,
                    downloads: 90,
                    follows: Some(10),
                    icon_url: None,
                },
            ],
        };
        assert_eq!(project.preferred_addable_key(), Some(&mr));
        assert_eq!(project.addable_variants().len(), 2);

        // If Modrinth is incompatible with the instance, CurseForge becomes preferred.
        project.variants[1].compatible_with_instance = false;
        assert_eq!(project.preferred_addable_key(), Some(&cf));
        assert_eq!(project.addable_variants().len(), 1);

        // If overall incompatible, nothing is addable.
        project.compatible_with_filter = false;
        assert_eq!(project.preferred_addable_key(), None);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogRelease {
    pub key: ReleaseKey,
    pub title: String,
    #[serde(default)]
    pub version_number: Option<String>,
    pub file: DownloadFile,
    pub dependencies: Vec<crate::instance::content::model::Dependency>,
}

impl CatalogRelease {
    pub fn candidate(&self) -> Candidate {
        Candidate {
            key: self.key.clone(),
            dependencies: self.dependencies.clone(),
        }
    }

    pub fn display_version(&self) -> &str {
        self.version_number
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or(&self.title)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compatibility {
    pub minecraft: String,
    pub loader: String,
}

pub fn project_key(provider: Provider, project_id: impl Into<String>) -> ProjectKey {
    ProjectKey {
        provider,
        project_id: project_id.into(),
    }
}
