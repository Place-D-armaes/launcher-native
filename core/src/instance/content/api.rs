//! DTO сценариев экземпляра. Здесь нет сетевых DTO провайдеров.
pub use crate::utils::cancellation::Cancellation as PlanCancellation;
use crate::{instance::content::model::ProjectKey, instance::model::InstanceId};
pub use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallSelection {
    pub project: ProjectKey,
    pub exact_release: Option<String>,
}

impl From<ProjectKey> for InstallSelection {
    fn from(project: ProjectKey) -> Self {
        Self {
            project,
            exact_release: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CasPreviewStats {
    pub in_cas: bool,
    pub reused_bytes: u64,
    pub additional_bytes: u64,
    pub shared_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModProject {
    pub project: ProjectKey,
    pub release_id: String,
    pub file_name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanIssueKind {
    IncompatibleMod,
    MissingDependency { dependency: ProjectKey },
    ConflictingMods { peers: Vec<ProjectKey> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanIssue {
    pub project: ProjectKey,
    pub title: String,
    pub reason: String,
    pub kind: PlanIssueKind,
}

#[derive(Debug, Clone)]
pub struct InstallPreview {
    pub id: Uuid,
    pub instance_id: InstanceId,
    pub items: Vec<PreviewItem>,
    pub issues: Vec<PlanIssue>,
    pub root_count: usize,
    pub dependency_count: usize,
    pub download_bytes: u64,
    pub reused_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct PreviewItem {
    pub title: String,
    pub version_number: String,
    pub author: String,
    pub summary: String,
    pub icon_url: Option<String>,
    pub file_name: String,
    pub project: ProjectKey,
    pub release_id: String,
    pub is_root: bool,
    pub dependencies: Vec<ProjectKey>,
    pub required_by: Vec<ProjectKey>,
    pub size_bytes: u64,
    pub already_installed: bool,
    pub cas: CasPreviewStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentPhase {
    Downloading,
    Publishing,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct ContentJobSnapshot {
    pub operation_id: crate::data::registry::operation::message::OperationId,
    pub id: Uuid,
    pub instance_id: InstanceId,
    pub phase: ContentPhase,
    pub completed_files: usize,
    pub total_files: usize,
    pub error: Option<String>,
    /// Typed in-memory cause for callers; error is only a diagnostic projection.
    pub cause: Option<std::sync::Arc<super::error::ContentError>>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ContentJobSnapshot {
    pub fn outcome(&self) -> Option<crate::data::registry::operation::message::status::Outcome> {
        use crate::data::registry::operation::message::status::Outcome;
        match self.phase {
            ContentPhase::Completed => Some(Outcome::Completed),
            ContentPhase::Cancelled => Some(Outcome::Cancelled),
            ContentPhase::Failed => Some(Outcome::Failed),
            ContentPhase::Downloading | ContentPhase::Publishing => None,
        }
    }
    pub fn active(&self) -> bool {
        matches!(
            self.phase,
            ContentPhase::Downloading | ContentPhase::Publishing
        )
    }
}
