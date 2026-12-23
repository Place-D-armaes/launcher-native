use super::output::{OutputCapture, OutputTail};
use crate::data::registry::operation::message::output::OutputLine;
use crate::modloader::error::{ModloaderError, Result};
use crate::utils::process_confinement::{self, Confinement};
use crate::utils::process_group::{ProcessGroup, ProcessorChild};
use crate::utils::{
    cancellation::Cancellation,
    files::{
        self,
        directory::{Directory, FileObservation},
    },
};
use async_std::task;
#[cfg(all(test, unix))]
use std::fs;
use std::{
    ffi::OsString,
    fs::File,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct ExpectedOutput {
    pub parent: Arc<Directory>,
    pub name: OsString,
    pub sha1: String,
}

#[derive(Clone)]
pub(super) struct FailureLogTarget {
    pub directory: PathBuf,
    pub file_name: OsString,
}

pub(super) struct ProcessorCommand {
    pub java: PathBuf,
    pub main_class: String,
    pub classpath: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    pub args: Vec<String>,
    pub cwd: Arc<Directory>,
    pub maven: Arc<Directory>,
    pub log: PathBuf,
    pub failure_log: Option<FailureLogTarget>,
    pub outputs: Vec<ExpectedOutput>,
    /// Entire generation, not just the extracted processor work directory.
    pub retention_root: Arc<Directory>,
}

/// Private temporary directory created inside the processor work directory.
const PROCESSOR_TEMP: &str = "tmp";

/// Variables a JVM needs to start, initialize AppContainer environment
/// extensions on Windows, and decode non-ASCII paths. Everything else,
/// including JVM option injection variables, is not inherited.
#[cfg(windows)]
const INHERITED_ENVIRONMENT: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "USERPROFILE",
    "LOCALAPPDATA",
];
#[cfg(not(windows))]
const INHERITED_ENVIRONMENT: &[&str] = &["LANG", "LC_ALL", "LC_CTYPE"];

fn confine_environment(command: &mut std::process::Command, temporary: &std::path::Path) {
    let temporary = dunce::simplified(temporary);
    command.env_clear();
    for name in INHERITED_ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in ["TMPDIR", "TMP", "TEMP"] {
        command.env(name, temporary);
    }
}

fn java_temporary_property(temporary: &std::path::Path) -> std::ffi::OsString {
    let mut property = std::ffi::OsString::from("-Djava.io.tmpdir=");
    property.push(dunce::simplified(temporary));
    property
}

#[derive(Debug)]
pub(super) struct VerifiedOutput {
    parent: Arc<Directory>,
    name: OsString,
    file: File,
    observation: FileObservation,
}

impl VerifiedOutput {
    pub(super) fn path(&self) -> PathBuf {
        self.parent.path().join(&self.name)
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        self.observation
            .verify(&self.parent, &self.name, &self.file)
    }
}

fn verify_outputs(
    outputs: &[ExpectedOutput],
    cancel: &Cancellation,
) -> Result<Option<Vec<VerifiedOutput>>> {
    let inspected = (|| {
        let mut verified = Vec::with_capacity(outputs.len());
        for output in outputs {
            if !files::hash_valid(&output.sha1, 40) {
                return Err(ModloaderError::Invalid(
                    "invalid processor output SHA-1".into(),
                ));
            }
            let file = match output.parent.open_file(&output.name) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let observation = FileObservation::read(&file)?;
            let hash = files::sha1_open_file(&file, cancel)?;
            observation.verify(&output.parent, &output.name, &file)?;
            if !hash.eq_ignore_ascii_case(&output.sha1) {
                return Ok(None);
            }
            verified.push(VerifiedOutput {
                parent: output.parent.clone(),
                name: output.name.clone(),
                file,
                observation,
            });
        }
        Ok(Some(verified))
    })();
    if cancel.is_cancelled() {
        return Err(ModloaderError::Cancelled);
    }
    inspected
}

pub(super) async fn verify_existing_outputs(
    outputs: &[ExpectedOutput],
    cancel: &Cancellation,
) -> Result<Option<Vec<VerifiedOutput>>> {
    let outputs = outputs.to_vec();
    let token = cancel.clone();
    task::spawn_blocking(move || verify_outputs(&outputs, &token)).await
}

#[cfg(test)]
pub async fn run(
    command: ProcessorCommand,
    cancel: &Cancellation,
    on_output: impl FnMut(Vec<OutputLine>) + Send,
) -> Result<()> {
    run_retained(command, cancel, on_output, None)
        .await
        .map(drop)
}

pub(super) async fn run_retained(
    command: ProcessorCommand,
    cancel: &Cancellation,
    on_output: impl FnMut(Vec<OutputLine>) + Send,
    java_use: Option<&crate::java::managed::process::JavaUse>,
) -> Result<Vec<VerifiedOutput>> {
    run_with_log_limit(command, cancel, on_output, java_use, 32 * 1024 * 1024).await
}

async fn run_with_log_limit(
    command: ProcessorCommand,
    cancel: &Cancellation,
    mut on_output: impl FnMut(Vec<OutputLine>) + Send,
    java_use: Option<&crate::java::managed::process::JavaUse>,
    log_limit: u64,
) -> Result<Vec<VerifiedOutput>> {
    if cancel.is_cancelled() {
        return Err(ModloaderError::Cancelled);
    }

    if !command.outputs.is_empty() {
        let outputs = command.outputs.clone();
        let token = cancel.clone();
        if let Some(outputs) =
            task::spawn_blocking(move || verify_outputs(&outputs, &token)).await?
        {
            return Ok(outputs);
        }
    }

    let cwd = command.cwd.clone();
    let log = command.log.strip_prefix(cwd.path()).map_err(|_| {
        ModloaderError::Invalid("processor log is outside the work directory".into())
    })?;
    let log_directory = cwd.create_entry_parent(log)?;
    let log_name = log
        .file_name()
        .ok_or_else(|| ModloaderError::Invalid("processor log has no name".into()))?
        .to_owned();

    let (mut capture, stdout, stderr) =
        OutputCapture::open_in(&log_directory, &log_name, log_limit)?;

    let mut tail = match task::spawn_blocking(move || {
        log_directory
            .open_file(&log_name)
            .map(OutputTail::from_file)
    })
    .await
    {
        Ok(tail) => Some(tail),
        Err(error) => {
            tracing::warn!(%error, "cannot read processor output");
            None
        }
    };

    let classpath = std::env::join_paths(command.classpath.iter().map(|p| dunce::simplified(p)))
        .map_err(|e| ModloaderError::Invalid(e.to_string()))?;

    let temporary = cwd.create_relative(std::path::Path::new(PROCESSOR_TEMP))?;
    #[cfg(not(windows))]
    let prepared_confinement = Confinement::for_processor(
        &command.java,
        &command.classpath,
        &command.readable,
        &[&cwd, &command.maven],
        &command.retention_root,
    );
    #[cfg(windows)]
    let prepared_confinement = {
        let (java, classpath, readable) = (
            command.java.clone(),
            command.classpath.clone(),
            command.readable.clone(),
        );
        let (work, maven) = (cwd.clone(), command.maven.clone());
        let generation = command.retention_root.clone();
        task::spawn_blocking(move || {
            Confinement::for_processor(&java, &classpath, &readable, &[&work, &maven], &generation)
        })
        .await
    };
    let confinement = prepared_confinement.map_err(|error| {
        if process_confinement::is_unavailable(&error) {
            ModloaderError::ProcessorConfinementUnavailable(error.to_string())
        } else {
            error.into()
        }
    })?;
    #[cfg(windows)]
    let mut confinement = confinement;
    let pin = crate::utils::process_pin::ProcessPin::create_in(&command.retention_root)?;
    let java_pin = match java_use.map(|java_use| java_use.child_pin()).transpose() {
        Ok(pin) => pin,
        Err(error) => {
            pin.abort_before_spawn();
            return Err(error.into());
        }
    };
    let pins: Vec<_> = std::iter::once(&pin).chain(java_pin.iter()).collect();
    crate::utils::process_pin::prepare_spawn(std::path::Path::new(&command.java), &pins)?;
    tracing::info!(
        java = %command.java.display(),
        main_class = %command.main_class,
        cwd = %cwd.path().display(),
        classpath_entries = command.classpath.len(),
        "launching modloader processor"
    );
    let mut process = std::process::Command::new(dunce::simplified(&command.java));
    confine_environment(&mut process, temporary.path());
    process
        .arg(java_temporary_property(temporary.path()))
        .arg("-cp")
        .arg(classpath)
        .arg(&command.main_class)
        .args(&command.args)
        .current_dir(dunce::simplified(cwd.path()));
    if let Err(error) = confinement.apply(&mut process) {
        for pin in &pins {
            pin.abort_before_spawn();
        }
        return Err(error.into());
    }
    let mut group = match ProcessGroup::prepare(&mut process) {
        Ok(group) => group,
        Err(error) => {
            for pin in &pins {
                pin.abort_before_spawn();
            }
            return Err(error.into());
        }
    };
    #[cfg(not(windows))]
    let mut child = match ProcessorChild::spawn(process, stdout, stderr) {
        Ok(child) => child,
        Err(error) => {
            crate::utils::process_pin::abort_all_before_spawn(&pins);
            drop(confinement);
            return Err(error.into());
        }
    };
    #[cfg(not(windows))]
    drop(confinement);
    #[cfg(windows)]
    let mut child = match ProcessorChild::spawn_confined(
        process,
        stdout,
        stderr,
        confinement.windows_security_capabilities(),
    ) {
        Ok(child) => child,
        Err(error) => {
            // The raw adapter takes ownership immediately when CreateProcess succeeds.
            for pin in &pins {
                pin.abort_before_spawn();
            }
            task::spawn_blocking(move || drop(confinement)).await;
            return Err(error.into());
        }
    };
    #[cfg(windows)]
    confinement.record_child(child.id());
    pin.record_child(child.id());
    if let Some(pin) = &java_pin {
        pin.record_child(child.id());
    }
    if let Err(error) = group.attach(&child) {
        group.kill();
        let exited = match child.try_status() {
            Ok(Some(_)) => true,
            _ => {
                let _ = child.kill();
                matches!(
                    async_std::future::timeout(DESCENDANT_EXIT_TIMEOUT, child.status()).await,
                    Ok(Ok(_))
                )
            }
        };
        let acknowledged = group.terminate(DESCENDANT_EXIT_TIMEOUT).await && exited;
        #[cfg(windows)]
        {
            confinement.finish(acknowledged);
            task::spawn_blocking(move || drop(confinement)).await;
        }
        pin.finish(acknowledged);
        if let Some(pin) = &java_pin {
            pin.finish(acknowledged);
        }
        return Err(error.into());
    }
    let outputs = command.outputs.clone();
    let mut process_exited = false;
    let result = run_child(
        command,
        child,
        &group,
        cancel,
        &mut on_output,
        &mut tail,
        &mut capture,
        &mut process_exited,
    )
    .await;
    // Descendants must be gone before outputs are trusted or pins released.
    let descendants_gone = group.terminate(DESCENDANT_EXIT_TIMEOUT).await;
    let result = match result {
        Ok(()) if !descendants_gone => Err(ModloaderError::Processor(
            "processor descendants did not exit".into(),
        )),
        result => result,
    };
    let acknowledged = process_exited && descendants_gone;
    #[cfg(windows)]
    {
        confinement.finish(acknowledged);
        task::spawn_blocking(move || drop(confinement)).await;
    }
    let finish = move || {
        pin.finish(acknowledged);
        if let Some(pin) = &java_pin {
            pin.finish(acknowledged);
        }
    };
    if result.is_err() || outputs.is_empty() {
        finish();
        return result.map(|()| Vec::new());
    }

    let token = cancel.clone();
    // The worker keeps the pins through its last read, even if the caller drops.
    task::spawn_blocking(move || {
        let result = verify_outputs(&outputs, &token).and_then(|verified| {
            verified.ok_or_else(|| ModloaderError::Processor("output checksum mismatch".into()))
        });
        finish();
        result
    })
    .await
}

/// How long the process group may take to empty after SIGKILL.
const DESCENDANT_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

async fn run_child(
    command: ProcessorCommand,
    mut child: ProcessorChild,
    group: &ProcessGroup,
    cancel: &Cancellation,
    on_output: &mut (impl FnMut(Vec<OutputLine>) + Send),
    tail: &mut Option<OutputTail>,
    capture: &mut OutputCapture,
    process_exited: &mut bool,
) -> Result<()> {
    let started = Instant::now();

    loop {
        let status = child.try_status();
        let finished = !matches!(&status, Ok(None));
        *process_exited = matches!(&status, Ok(Some(_)));
        let drained = match capture.drain(if finished { 1024 * 1024 } else { 64 * 1024 }) {
            Ok(bytes) => bytes,
            Err(error) => {
                if !*process_exited {
                    group.kill();
                }
                if !*process_exited && child.kill().is_ok() {
                    *process_exited = child.status().await.is_ok();
                }
                return Err(error.into());
            }
        };
        poll_output(tail, finished, on_output).await;

        if let Some(status) = status? {
            if !status.success() {
                let log_path = match &command.failure_log {
                    Some(target) => {
                        match capture.persist_copy(&target.directory, &target.file_name) {
                            Ok(persisted) => persisted,
                            Err(error) => {
                                tracing::warn!(%error, "could not persist failed processor log");
                                command.log.clone()
                            }
                        }
                    }
                    None => command.log.clone(),
                };
                let preview = tail
                    .as_ref()
                    .map(|reader| format_tail_preview(reader.last_lines()))
                    .unwrap_or_default();
                tracing::error!(
                    %status,
                    elapsed_secs = started.elapsed().as_secs_f64(),
                    log = %log_path.display(),
                    %preview,
                    "modloader processor exited with non-zero status"
                );
                return Err(ModloaderError::Processor(if preview.is_empty() {
                    format!("{status}; log {}", log_path.display())
                } else {
                    format!("{status}; log {}: {preview}", log_path.display())
                }));
            }

            tracing::info!(
                main_class = %command.main_class,
                elapsed_secs = started.elapsed().as_secs_f64(),
                "modloader processor completed"
            );
            break;
        }

        let cancelled = cancel.is_cancelled();
        if cancelled || started.elapsed() > Duration::from_secs(15 * 60) {
            group.kill();
            let killed = child.kill();
            if killed.is_ok() {
                *process_exited = child.status().await.is_ok();
            }
            if let Err(error) = capture.drain(1024 * 1024) {
                tracing::warn!(%error, "could not drain processor output after stop");
            }
            poll_output(tail, true, on_output).await;
            killed?;

            return Err(if cancelled {
                ModloaderError::Cancelled
            } else {
                ModloaderError::Processor("processor timed out".into())
            });
        }

        if drained > 0 {
            task::yield_now().await;
        } else {
            let _ = cancel.run(task::sleep(Duration::from_millis(10))).await;
        }
    }

    Ok(())
}

fn format_tail_preview(lines: &[OutputLine]) -> String {
    const MAX_PREVIEW_CHARS: usize = 512;
    let joined = lines
        .iter()
        .map(|line| line.text.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    if joined.chars().count() <= MAX_PREVIEW_CHARS {
        joined
    } else {
        let mut truncated: String = joined.chars().take(MAX_PREVIEW_CHARS).collect();
        truncated.push('…');
        truncated
    }
}

async fn poll_output(
    tail: &mut Option<OutputTail>,
    finished: bool,
    on_output: &mut (impl FnMut(Vec<OutputLine>) + Send),
) {
    let Some(mut reader) = tail.take() else {
        return;
    };
    let (reader, result) = task::spawn_blocking(move || {
        let result = reader.poll(finished);
        (reader, result)
    })
    .await;

    match result {
        Ok(snapshot) => {
            *tail = Some(reader);
            if let Some(lines) = snapshot {
                on_output(lines);
            }
        }
        Err(error) => {
            // Diagnostic preview failures must not fail an installation.
            tracing::warn!(%error, "cannot read processor output");
        }
    }
}

#[cfg(all(test, unix))]
#[path = "processor_tests.rs"]
mod tests;

#[cfg(all(test, any(unix, windows)))]
#[path = "processor_retention_tests.rs"]
mod retention_tests;

#[cfg(all(test, windows))]
mod environment_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn windows_confined_environment_retains_appcontainer_profile_vars_and_simplifies_temp() {
        assert!(INHERITED_ENVIRONMENT.contains(&"USERPROFILE"));
        assert!(INHERITED_ENVIRONMENT.contains(&"LOCALAPPDATA"));
        assert!(INHERITED_ENVIRONMENT.contains(&"SystemRoot"));

        let verbatim_temp = Path::new(r"\\?\C:\Users\Алексей\.sonata\work\tmp");
        let mut cmd = std::process::Command::new("java.exe");
        cmd.env("JAVA_TOOL_OPTIONS", "-javaagent:bad.jar");
        confine_environment(&mut cmd, verbatim_temp);

        let envs: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|v| (k.to_string_lossy().into_owned(), v.to_owned())))
            .collect();
        assert!(!envs.contains_key("JAVA_TOOL_OPTIONS"));
        assert_eq!(
            envs.get("TMP").and_then(|v| v.to_str()),
            Some(r"C:\Users\Алексей\.sonata\work\tmp")
        );
        assert_eq!(
            java_temporary_property(verbatim_temp).to_str(),
            Some(r"-Djava.io.tmpdir=C:\Users\Алексей\.sonata\work\tmp")
        );
    }
}
