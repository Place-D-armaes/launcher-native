//! What the build subsystem announces on the bus.
//!
//! A host renders progress from the operation stream; these events carry the
//! durable result — which instance entered or left which sync state, and what a
//! completed pass did. They never carry a manifest body or a URL.

use crate::{build::model::BuildRevision, build::service::SyncReport, instance::model::InstanceId};

#[derive(Debug, Clone)]
pub enum BuildEvent {
    SyncStarted {
        instance: InstanceId,
        revision: BuildRevision,
    },
    SyncCompleted {
        instance: InstanceId,
        report: SyncReport,
    },
    SyncFailed {
        instance: InstanceId,
        reason: String,
    },
    InstallationChanged {
        instance: InstanceId,
    },
}
