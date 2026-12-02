use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use crate::{
    bus::EventBus,
    data::registry::operation::{
        handle::OperationHandle,
        message::{
            stage::OperationStage,
            status::{LifeCycle, Progress},
            OperationId,
        },
        snapshot::OperationSnapshot,
    },
};

pub mod handle;
pub mod message;
pub mod snapshot;
pub mod subject;
use subject::OperationSubject;

/// Session-local common job identity. Domain UUIDs remain durable installation
/// identities and are deliberately not persisted as event-stream identities.
pub type JobId = OperationId;

use crate::utils::jobs::history::History;
use message::status::Outcome;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OperationResult {
    pub snapshot: OperationSnapshot,
    pub outcome: Outcome,
    pub finished_at: chrono::DateTime<chrono::Utc>,
}

/// An atomic view for initial subscription and event-overflow reconciliation.
/// History is bounded in memory, not a durable journal or a retention pin.
#[derive(Debug, Clone)]
pub struct OperationReconciliation {
    pub active: Vec<OperationSnapshot>,
    pub completed: Vec<OperationResult>,
}

pub(super) struct Records {
    active: HashMap<OperationId, OperationSnapshot>,
    history: History<OperationId, (OperationSnapshot, Outcome)>,
}

pub struct OperationRegistry {
    pub(crate) tasks: crate::utils::jobs::supervisor::Tasks,
    records: Arc<Mutex<Records>>,
    bus: EventBus,
    next_id: AtomicU32,
}

impl OperationRegistry {
    pub fn new(bus: EventBus) -> Self {
        Self::with_history(bus, 128, Duration::from_secs(3600))
    }

    pub fn with_history(bus: EventBus, capacity: usize, ttl: Duration) -> Self {
        Self {
            tasks: Default::default(),
            records: Arc::new(Mutex::new(Records {
                active: HashMap::new(),
                history: History::new(capacity, ttl),
            })),
            bus,
            next_id: AtomicU32::new(0),
        }
    }

    pub fn begin(&self, name: String, stages: Vec<OperationStage>) -> OperationHandle {
        self.begin_with_subject(name, stages, None)
    }

    pub(crate) fn begin_for(
        &self,
        name: String,
        stages: Vec<OperationStage>,
        subject: OperationSubject,
    ) -> OperationHandle {
        self.begin_with_subject(name, stages, Some(subject))
    }

    fn begin_with_subject(
        &self,
        name: String,
        stages: Vec<OperationStage>,
        subject: Option<OperationSubject>,
    ) -> OperationHandle {
        let id = OperationId::new(self.next_id.fetch_add(1, Ordering::Relaxed));
        let start_event =
            message::event::OperationEvent::Start(message::event::OperationStart { stages });

        let mut snapshot = OperationSnapshot {
            id,
            name,
            subject,
            stage: None,
            stages: Vec::new(),
            status: LifeCycle::Started,
            progress: Progress::Indeterminable,
            message: None,
        };
        snapshot.apply(&start_event);

        {
            let mut records = self
                .records
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            records.active.insert(id, snapshot);
            self.bus.publish(message::OperationMessage {
                operation_id: id,
                data: start_event,
            });
        }

        OperationHandle::new(id, self.bus.clone(), Arc::clone(&self.records))
    }

    pub fn snapshot_all(&self) -> Vec<OperationSnapshot> {
        self.reconcile().active
    }

    pub fn reconcile(&self) -> OperationReconciliation {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        records.history.prune();
        OperationReconciliation {
            active: records.active.values().cloned().collect(),
            completed: records
                .history
                .records()
                .map(|record| OperationResult {
                    snapshot: record.value.0.clone(),
                    outcome: record.value.1.clone(),
                    finished_at: record.finished_at,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
