use std::{
    collections::HashMap,
    io,
    process::ExitStatus,
    sync::{Arc, Mutex},
};

use async_std::{
    channel::{self, Receiver, Sender},
    io::{BufReader, ReadExt},
    process::Child,
    task,
};
use futures::future::{self, Either};

use crate::{
    bus::EventBus,
    instance::{
        error::{InstanceError, Result},
        event::{InstanceEvent, ProcessStream},
        launch::natives::NativeDirectory,
        model::InstanceId,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    Preparing,
    Running { pid: u32 },
}

struct Entry {
    phase: RunPhase,
    /// `None` while preparing: there is no process to kill yet.
    kill: Option<Sender<()>>,
}

#[derive(Clone)]
pub(crate) struct RunningInstances {
    tasks: crate::utils::jobs::supervisor::Tasks,
    inner: Arc<Mutex<HashMap<InstanceId, Entry>>>,
    bus: EventBus,
    _layout_lease: Option<Arc<crate::data::ownership::LayoutLease>>,
}

impl RunningInstances {
    pub fn new(bus: EventBus) -> Self {
        Self::with_tasks(bus, Default::default())
    }

    pub(crate) fn with_tasks(bus: EventBus, tasks: crate::utils::jobs::supervisor::Tasks) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            bus,
            tasks,
            _layout_lease: None,
        }
    }

    pub(super) fn with_layout_lease(
        mut self,
        lease: Option<Arc<crate::data::ownership::LayoutLease>>,
    ) -> Self {
        self._layout_lease = lease;
        self
    }

    pub fn reserve(&self, id: InstanceId) -> Result<Reservation> {
        let ticket = self
            .tasks
            .admit("game preparation/process", None)
            .map_err(InstanceError::Task)?;
        {
            let mut map = self.inner.lock().unwrap();

            if map.contains_key(&id) {
                return Err(InstanceError::AlreadyRunning(id));
            }

            map.insert(
                id,
                Entry {
                    phase: RunPhase::Preparing,
                    kill: None,
                },
            );
        }

        self.bus.publish(InstanceEvent::PreparingStart(id));

        Ok(Reservation {
            id,
            owner: Some(self.clone()),
            ticket: Some(ticket),
        })
    }

    pub fn snapshot(&self) -> Vec<(InstanceId, RunPhase)> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (*id, entry.phase))
            .collect()
    }

    pub fn phase(&self, id: InstanceId) -> Option<RunPhase> {
        self.inner.lock().unwrap().get(&id).map(|e| e.phase)
    }

    pub fn kill(&self, id: InstanceId) -> Result<()> {
        let tx = self
            .inner
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|e| e.kill.clone())
            .ok_or(InstanceError::NotRunning(id))?;

        let _ = tx.try_send(());

        Ok(())
    }

    fn remove(&self, id: &InstanceId) {
        self.inner.lock().unwrap().remove(&id);
    }
}

pub(crate) struct Reservation {
    id: InstanceId,
    owner: Option<RunningInstances>,
    ticket: Option<crate::utils::jobs::supervisor::Ticket>,
}

impl Reservation {
    pub fn commit(self, child: Child) {
        self.commit_process(child, None, Vec::new());
    }

    pub(crate) fn commit_with_natives(self, child: Child, natives: NativeDirectory) {
        self.commit_process(child, Some(natives), Vec::new());
    }

    pub(crate) fn commit_with_natives_and_secrets(
        self,
        child: Child,
        natives: NativeDirectory,
        secrets: Vec<crate::utils::secret::SecretString>,
    ) {
        self.commit_process(child, Some(natives), secrets);
    }

    fn commit_process(
        mut self,
        mut child: Child,
        natives: Option<NativeDirectory>,
        secrets: Vec<crate::utils::secret::SecretString>,
    ) {
        let owner = self.owner.take().expect("a reservation commits once");
        let id = self.id;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = channel::bounded(1);

        if let Some(entry) = owner.inner.lock().unwrap().get_mut(&id) {
            entry.phase = RunPhase::Running { pid };
            entry.kill = Some(tx);
        }

        owner.bus.publish(InstanceEvent::Started { id, pid });

        // A running game is not force-stopped by launcher shutdown. Its watcher
        // must still confirm exit/cleanup before shutdown reports completion.
        self.ticket
            .take()
            .expect("admitted game preparation")
            .spawn(watch(
                owner, id, child, rx, natives, stdout, stderr, secrets,
            ));
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            owner.remove(&self.id);
            owner.bus.publish(InstanceEvent::LaunchFailed(self.id));
        }
    }
}

enum Wake {
    Exited(io::Result<ExitStatus>),
    Kill,
}

async fn watch(
    owner: RunningInstances,
    id: InstanceId,
    mut child: Child,
    kill: Receiver<()>,
    natives: Option<NativeDirectory>,
    stdout: Option<async_std::process::ChildStdout>,
    stderr: Option<async_std::process::ChildStderr>,
    secrets: Vec<crate::utils::secret::SecretString>,
) {
    let secrets = Arc::new(secrets);
    let stdout_reader = stdout.map(|reader| {
        task::spawn(read_output(
            reader,
            owner.clone(),
            id,
            ProcessStream::Stdout,
            Arc::clone(&secrets),
        ))
    });
    let stderr_reader = stderr.map(|reader| {
        task::spawn(read_output(
            reader,
            owner.clone(),
            id,
            ProcessStream::Stderr,
            Arc::clone(&secrets),
        ))
    });
    let wake = {
        let exited = child.status();
        let killed = async {
            match kill.recv().await {
                Ok(()) => (),
                Err(_) => future::pending().await,
            }
        };

        futures::pin_mut!(exited, killed);

        match future::select(exited, killed).await {
            Either::Left((status, _)) => Wake::Exited(status),
            Either::Right(_) => Wake::Kill,
        }
    };

    let status = match wake {
        Wake::Exited(status) => status,
        Wake::Kill => {
            if let Err(e) = child.kill() {
                tracing::warn!(%id, "failed to kill game process: {e}");
            }

            child.status().await
        }
    };

    for reader in [stdout_reader, stderr_reader].into_iter().flatten() {
        let mut reader = reader;
        if async_std::future::timeout(std::time::Duration::from_secs(2), &mut reader)
            .await
            .is_err()
        {
            let _ = reader.cancel().await;
        }
    }

    if let Some(natives) = natives {
        let exited = status.is_ok();
        task::spawn_blocking(move || natives.finish(exited)).await;
    }

    let code = match status {
        Ok(status) => {
            tracing::info!(%id, %status, "game was stopped");
            status.code()
        }
        Err(e) => {
            tracing::error!(%id, "failed to wait for game process: {e}");
            None
        }
    };

    owner.remove(&id);
    owner.bus.publish(InstanceEvent::Exited { id, code });
}

const MAX_OUTPUT_LINE_BYTES: usize = 4096;
const OUTPUT_TRUNCATION_MARKER: &str = " …[строка обрезана]";

async fn read_output<R>(
    reader: R,
    owner: RunningInstances,
    id: InstanceId,
    stream: ProcessStream,
    secrets: Arc<Vec<crate::utils::secret::SecretString>>,
) where
    R: async_std::io::Read + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    let mut chunk = [0u8; 1024];
    let mut line = Vec::with_capacity(MAX_OUTPUT_LINE_BYTES);
    let mut truncated = false;
    loop {
        let read = match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        for &byte in &chunk[..read] {
            if byte == b'\n' {
                publish_output(&owner, id, stream, &line, truncated, &secrets);
                line.clear();
                truncated = false;
            } else if line.len() < MAX_OUTPUT_LINE_BYTES {
                line.push(byte);
            } else {
                truncated = true;
            }
        }
    }
    if !line.is_empty() || truncated {
        publish_output(&owner, id, stream, &line, truncated, &secrets);
    }
}

fn publish_output(
    owner: &RunningInstances,
    id: InstanceId,
    stream: ProcessStream,
    bytes: &[u8],
    truncated: bool,
    secrets: &[crate::utils::secret::SecretString],
) {
    let mut line = String::from_utf8_lossy(bytes)
        .trim_end_matches('\r')
        .to_owned();
    line.retain(|character| !character.is_control() || character == '\t');
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        let value = secret.expose();
        line = line.replace(value, "<redacted>");
        if truncated && value.len() > 1 {
            // A clipped line could end with a prefix of the ticket. Drop a
            // ticket-sized suffix in O(n) rather than searching every prefix.
            let target = line.len().saturating_sub(value.len() - 1);
            let boundary = (0..=target)
                .rev()
                .find(|index| line.is_char_boundary(*index))
                .unwrap_or(0);
            line.truncate(boundary);
        }
    }
    if truncated {
        line.push_str(OUTPUT_TRUNCATION_MARKER);
    }
    if line.len() > MAX_OUTPUT_LINE_BYTES {
        let content_limit = MAX_OUTPUT_LINE_BYTES - OUTPUT_TRUNCATION_MARKER.len();
        let boundary = (0..=content_limit)
            .rev()
            .find(|index| line.is_char_boundary(*index))
            .unwrap_or(0);
        line.truncate(boundary);
        line.push_str(OUTPUT_TRUNCATION_MARKER);
    }
    owner
        .bus
        .publish(InstanceEvent::Output { id, stream, line });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::event::CoreEvent;
    use crate::utils::process::tests::waiting_child;

    #[async_std::test]
    async fn shutdown_waits_for_admitted_preparation_and_confirmed_process_exit() {
        let tasks = crate::utils::jobs::supervisor::Tasks::default();
        let running = RunningInstances::with_tasks(EventBus::new(8), tasks.clone());
        let reservation = running.reserve(1.into()).unwrap();
        let mut shutdown = Box::pin(tasks.shutdown());
        assert!(futures::poll!(&mut shutdown).is_pending());
        assert!(running.reserve(2.into()).is_err());
        let (_child_root, child) = waiting_child().await;
        reservation.commit(child);
        assert!(futures::poll!(&mut shutdown).is_pending());
        running.kill(1.into()).unwrap();
        async_std::future::timeout(std::time::Duration::from_secs(3), shutdown)
            .await
            .unwrap();
        assert!(running.snapshot().is_empty());
    }

    async fn next_instance_event(rx: &mut async_broadcast::Receiver<CoreEvent>) -> InstanceEvent {
        loop {
            if let CoreEvent::Instance(event) = rx.recv().await.unwrap() {
                return event;
            }
        }
    }

    #[async_std::test]
    async fn a_second_launch_is_refused_until_the_first_reservation_drops() {
        let running = RunningInstances::new(EventBus::new(16));
        let id = InstanceId::from(1);

        let first = running.reserve(id).unwrap();
        assert!(matches!(
            running.reserve(id),
            Err(InstanceError::AlreadyRunning(_))
        ));

        drop(first);
        assert!(running.phase(id).is_none(), "a dropped claim is released");
        assert!(running.reserve(id).is_ok());
    }

    #[async_std::test]
    async fn a_dropped_reservation_reports_a_failed_launch() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let running = RunningInstances::new(bus);
        let id = InstanceId::from(1);

        drop(running.reserve(id).unwrap());

        assert!(matches!(
            next_instance_event(&mut rx).await,
            InstanceEvent::PreparingStart(_)
        ));
        assert!(matches!(
            next_instance_event(&mut rx).await,
            InstanceEvent::LaunchFailed(_)
        ));
    }

    #[async_std::test]
    async fn the_watcher_reports_the_exit_code_and_clears_the_entry() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let running = RunningInstances::new(bus);
        let id = InstanceId::from(1);

        let (child_root, child) = waiting_child().await;
        running.reserve(id).unwrap().commit(child);
        std::fs::write(child_root.path().join("exit"), b"3").unwrap();

        let _ = next_instance_event(&mut rx).await; // Preparing
        assert!(matches!(
            next_instance_event(&mut rx).await,
            InstanceEvent::Started { .. }
        ));
        let exited = async_std::future::timeout(
            std::time::Duration::from_secs(10),
            next_instance_event(&mut rx),
        )
        .await
        .unwrap();
        assert!(matches!(
            exited,
            InstanceEvent::Exited { code: Some(3), .. }
        ));
        assert!(running.snapshot().is_empty());
    }

    #[async_std::test]
    async fn native_directory_survives_running_process_and_is_removed_before_exit_event() {
        let root = tempfile::tempdir().unwrap();
        let mut natives = NativeDirectory::create(root.path()).unwrap();
        let path = natives.as_ref().to_owned();
        std::fs::write(path.join("libtest.so"), b"test").unwrap();
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let running = RunningInstances::new(bus);
        let id = 1.into();
        let (_child_root, child) = waiting_child().await;
        let runtime_pin = crate::utils::process_pin::ProcessPin::create(root.path()).unwrap();
        runtime_pin.before_spawn().unwrap();
        runtime_pin.record_child(child.id());
        natives.retain_runtime(runtime_pin);
        running
            .reserve(id)
            .unwrap()
            .commit_with_natives(child, natives);
        assert!(path.join("libtest.so").exists());
        assert!(!crate::utils::process_pin::allows_cleanup(root.path()).unwrap());
        running.kill(id).unwrap();
        async_std::future::timeout(std::time::Duration::from_secs(3), async {
            while !matches!(
                next_instance_event(&mut rx).await,
                InstanceEvent::Exited { .. }
            ) {}
        })
        .await
        .unwrap();
        assert!(!path.exists());
        assert!(running.phase(id).is_none());
        assert!(crate::utils::process_pin::allows_cleanup(root.path()).unwrap());
    }

    #[async_std::test]
    async fn kill_ends_the_process() {
        let bus = EventBus::new(16);
        let mut rx = bus.subscribe();
        let running = RunningInstances::new(bus);
        let id = InstanceId::from(1);

        let (_child_root, child) = waiting_child().await;
        running.reserve(id).unwrap().commit(child);
        running.kill(id).unwrap();

        async_std::future::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let InstanceEvent::Exited { code, .. } = next_instance_event(&mut rx).await {
                    #[cfg(unix)]
                    assert_eq!(code, None, "killed by a signal, so no exit code");
                    #[cfg(windows)]
                    assert!(code.is_some(), "Windows termination reports an exit code");
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            running.kill(id),
            Err(InstanceError::NotRunning(_))
        ));
    }
}
