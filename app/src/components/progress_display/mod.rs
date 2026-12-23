use std::time::{Duration, Instant};

use iced::{futures::stream, Subscription};
use iced_texture_cache::TextureCache;
use sonata_launcher_core::operations::message::{
    event::{OperationEvent, OperationUpdate},
    stage::OperationStage,
    status::{Outcome, Progress},
    OperationId, OperationMessage,
};
use sonata_launcher_core::operations::{message::stage::StageStatus, OperationSnapshot};

mod activity;
mod animate;
mod details;
mod follow_content;
mod paint;
pub mod view;
mod viewport;

#[derive(Debug, Eq, PartialEq)]
pub enum StageState {
    Pending,
    Running {
        since: Instant,
        progress: Option<(usize, usize)>,
    },
    Done(Duration),
    /// Completion recovered without a measured duration.
    DoneUnknown,
    Failed,
    Cancelled,
    Skipped(Option<String>),
}

#[derive(Debug)]
pub struct Stage {
    pub kind: OperationStage,
    pub state: StageState,
    pub last_progress: Option<(usize, usize)>,
    pub icon_texture: TextureCache,
    pub bar_texture: TextureCache,
}

impl Stage {
    pub fn set_progress(&mut self, since: Instant, progress: Option<(usize, usize)>) {
        if progress.is_some() {
            self.last_progress = progress;
        }

        self.state = StageState::Running { since, progress };
    }
}

#[derive(Debug, Default)]
pub struct Stages {
    id: Option<OperationId>,
    items: Vec<Stage>,
    active_start: usize,
    active_end: usize,
    tail: Vec<OperationStage>,
}

impl Stages {
    pub fn operation_id(&self) -> Option<OperationId> {
        self.id
    }

    pub fn items(&self) -> &[Stage] {
        &self.items
    }

    pub fn set_tail(&mut self, tail: &[OperationStage]) {
        self.tail = tail.to_vec();
    }

    pub fn is_awaiting_tail(&self) -> bool {
        !self.tail.is_empty()
    }

    /// Authoritative lifecycle recovery. Keep cache identities and locally
    /// observed durations; a snapshot cannot replay timing or processor logs.
    pub fn reconcile(&mut self, snapshot: &OperationSnapshot, now: Instant) {
        if self.id.is_some_and(|id| id != snapshot.id) {
            return;
        }

        self.id = Some(snapshot.id);
        let mut old = std::mem::take(&mut self.items);
        self.items = snapshot
            .stages
            .iter()
            .map(|entry| {
                let mut item = old
                    .iter()
                    .position(|item| item.kind == entry.stage)
                    .map(|index| old.remove(index))
                    .unwrap_or_else(|| Stage {
                        kind: entry.stage,
                        state: StageState::Pending,
                        last_progress: None,
                        icon_texture: TextureCache::new(),
                        bar_texture: TextureCache::new(),
                    });
                let progress = match entry.progress {
                    Progress::Determinable { current, total } => Some((current, total)),
                    Progress::Indeterminable => None,
                };
                if progress.is_some() {
                    item.last_progress = progress;
                }
                item.state = match entry.status {
                    StageStatus::Pending => StageState::Pending,
                    StageStatus::Running => StageState::Running {
                        since: match item.state {
                            StageState::Running { since, .. } => since,
                            _ => now,
                        },
                        progress,
                    },
                    StageStatus::Completed => match item.state {
                        StageState::Done(duration) => StageState::Done(duration),
                        _ => StageState::DoneUnknown,
                    },
                    StageStatus::Skipped => StageState::Skipped(entry.reason.clone()),
                    StageStatus::Failed => StageState::Failed,
                    StageStatus::Cancelled => StageState::Cancelled,
                };
                item
            })
            .collect();
        self.active_start = 0;
        self.active_end = self.items.len();
    }

    pub fn apply(&mut self, msg: &OperationMessage, now: Instant) {
        if let OperationEvent::Start(start) = &msg.data {
            if self.id.is_none() {
                self.id = Some(msg.operation_id);
                self.active_start = 0;
                self.active_end = start.stages.len();
                self.items = start
                    .stages
                    .iter()
                    .chain(self.tail.iter())
                    .map(|&kind| Stage {
                        kind,
                        state: StageState::Pending,
                        last_progress: None,
                        icon_texture: TextureCache::new(),
                        bar_texture: TextureCache::new(),
                    })
                    .collect();
            } else if self.id != Some(msg.operation_id) {
                let tail_start = self.active_end.min(self.items.len());
                self.id = Some(msg.operation_id);
                if !self.tail.is_empty() && start.stages == self.tail {
                    self.active_start = tail_start;
                    self.active_end = (tail_start + start.stages.len()).min(self.items.len());
                    self.tail.clear();
                } else {
                    self.items.truncate(tail_start);
                    let added = start.stages.len();
                    for &kind in start.stages.iter().chain(self.tail.iter()) {
                        self.items.push(Stage {
                            kind,
                            state: StageState::Pending,
                            last_progress: None,
                            icon_texture: TextureCache::new(),
                            bar_texture: TextureCache::new(),
                        });
                    }
                    self.active_start = tail_start;
                    self.active_end = tail_start + added;
                }
            }

            return;
        }

        if self.id != Some(msg.operation_id) {
            return;
        }

        match &msg.data {
            OperationEvent::Update(OperationUpdate::Progress {
                stage, progress, ..
            }) => {
                let Some(item) = self.find(*stage) else {
                    return;
                };

                // A queued pre-reconciliation progress message cannot reopen
                // a terminal stage or erase its locally observed duration.
                if !matches!(item.state, StageState::Pending | StageState::Running { .. }) {
                    return;
                }

                let since = match item.state {
                    StageState::Running { since, .. } => since,
                    _ => now,
                };

                let progress = match *progress {
                    Progress::Determinable { current, total } => Some((current, total)),
                    Progress::Indeterminable => None,
                };

                item.set_progress(since, progress);
            }
            OperationEvent::Update(OperationUpdate::Skipped { stage, reason }) => {
                let Some(item) = self.find(*stage) else {
                    return;
                };

                item.state = StageState::Skipped(reason.to_owned());
            }
            OperationEvent::Update(OperationUpdate::Completed(res)) => {
                let Some(item) = self.find(res.stage) else {
                    return;
                };

                if !matches!(item.state, StageState::Pending | StageState::Running { .. }) {
                    return;
                }

                item.state = match res.status {
                    Outcome::Completed => {
                        if res.duration_secs.is_finite() {
                            if let Ok(duration) =
                                Duration::try_from_secs_f64(res.duration_secs.max(0.0))
                            {
                                StageState::Done(duration)
                            } else {
                                StageState::DoneUnknown
                            }
                        } else {
                            StageState::DoneUnknown
                        }
                    }
                    Outcome::Failed => StageState::Failed,
                    Outcome::Cancelled => StageState::Cancelled,
                };
            }
            OperationEvent::Start(_) | OperationEvent::Update(_) => {}
            OperationEvent::Finish(finish) => match finish.outcome {
                Outcome::Completed => {}
                Outcome::Failed => self.interrupt(StageState::Failed),
                Outcome::Cancelled => self.cancel(),
            },
        }
    }

    /// Marks the stage in progress as cancelled. Stages that never started
    /// stay pending: they were not cancelled, they just never ran.
    pub fn cancel(&mut self) {
        self.interrupt(StageState::Cancelled);
    }

    fn interrupt(&mut self, to: StageState) {
        let end = self.active_end.min(self.items.len());
        let start = self.active_start.min(end);
        if let Some(item) = self.items[start..end]
            .iter_mut()
            .find(|item| matches!(item.state, StageState::Running { .. }))
        {
            item.state = to;
        }
    }

    fn find(&mut self, kind: OperationStage) -> Option<&mut Stage> {
        let end = self.active_end.min(self.items.len());
        let start = self.active_start.min(end);
        self.items[start..end]
            .iter_mut()
            .find(|item| item.kind == kind)
    }
}

const TICK: Duration = Duration::from_millis(100);

pub fn ticks() -> Subscription<Instant> {
    Subscription::run(|| {
        stream::unfold((), |()| async {
            async_std::task::sleep(TICK).await;
            Some((Instant::now(), ()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sonata_launcher_core::operations::message::{
        event::OperationStart, stage::StageResult, status::LifeCycle,
    };

    fn msg(op: u32, data: OperationEvent) -> OperationMessage {
        OperationMessage {
            operation_id: serde_json::from_value(serde_json::json!(op)).expect("valid op id"),
            data,
        }
    }

    #[test]
    fn combines_install_and_build_sync_in_order_without_collisions() {
        let mut stages = Stages::default();
        stages.set_tail(&[
            OperationStage::FetchManifest,
            OperationStage::CleanupFiles,
            OperationStage::VerifyFiles,
            OperationStage::DownloadBuild,
        ]);

        let now = Instant::now();
        stages.apply(
            &msg(
                1,
                OperationEvent::Start(OperationStart {
                    stages: vec![
                        OperationStage::FetchManifest,
                        OperationStage::DownloadLibs,
                        OperationStage::DownloadAssets,
                        OperationStage::VerifyFiles,
                    ],
                }),
            ),
            now,
        );

        assert_eq!(stages.items().len(), 8);
        assert!(stages.is_awaiting_tail());

        for kind in [
            OperationStage::FetchManifest,
            OperationStage::DownloadLibs,
            OperationStage::DownloadAssets,
            OperationStage::VerifyFiles,
        ] {
            stages.apply(
                &msg(
                    1,
                    OperationEvent::Update(OperationUpdate::Completed(StageResult {
                        status: Outcome::Completed,
                        stage: kind,
                        duration_secs: 1.5,
                        error: None,
                    })),
                ),
                now,
            );
        }

        // Phase 2 starts (build.sync) with overlapping FetchManifest & VerifyFiles kinds.
        stages.apply(
            &msg(
                2,
                OperationEvent::Start(OperationStart {
                    stages: vec![
                        OperationStage::FetchManifest,
                        OperationStage::CleanupFiles,
                        OperationStage::VerifyFiles,
                        OperationStage::DownloadBuild,
                    ],
                }),
            ),
            now,
        );

        assert_eq!(stages.items().len(), 8);
        assert!(!stages.is_awaiting_tail());

        stages.apply(
            &msg(
                2,
                OperationEvent::Update(OperationUpdate::Progress {
                    stage: OperationStage::DownloadBuild,
                    status: LifeCycle::InProgress,
                    target: None,
                    progress: Progress::Determinable {
                        current: 10,
                        total: 10,
                    },
                }),
            ),
            now,
        );
        stages.apply(
            &msg(
                2,
                OperationEvent::Update(OperationUpdate::Completed(StageResult {
                    status: Outcome::Completed,
                    stage: OperationStage::DownloadBuild,
                    duration_secs: 2.0,
                    error: None,
                })),
            ),
            now,
        );

        // First 4 stages kept their Done(1.5s) state; second FetchManifest stays Pending;
        // last stage DownloadBuild became Done(2.0s).
        assert_eq!(
            stages.items()[0].state,
            StageState::Done(Duration::from_secs_f64(1.5))
        );
        assert_eq!(stages.items()[4].state, StageState::Pending);
        assert_eq!(
            stages.items()[7].state,
            StageState::Done(Duration::from_secs_f64(2.0))
        );
    }
}
