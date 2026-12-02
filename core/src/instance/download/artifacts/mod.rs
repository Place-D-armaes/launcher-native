use crate::instance::init::model::InstalledArtifact;
use crate::{
    data::registry::operation::message::stage::OperationStage,
    instance::{
        download::{
            http,
            transfer::{self, Cancel},
        },
        rules::{self, RuleContext},
    },
    utils::{
        download::destination::Destination,
        files::{
            self,
            directory::{Directory, FileObservation},
        },
        maven::MavenCoordinate,
        object_store::{ObjectStore, OwnedImportBatch},
        url,
    },
};

pub mod error;
use error::{ArtifactError, ArtifactVerificationPhase, Result};

#[cfg(test)]
mod tests;
use futures::{stream, StreamExt, TryFutureExt, TryStreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub fn host() -> RuleContext<'static> {
    RuleContext::host()
}

#[derive(Clone)]
pub struct Wanted {
    pub path: PathBuf,
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub classpath: bool,
    pub native: bool,
}

fn descriptor(
    value: &Value,
    coordinate: &str,
    repository: Option<&str>,
    classpath: bool,
    native: bool,
) -> Result<Wanted> {
    let maven = MavenCoordinate::parse(coordinate)?;
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| maven.path());

    files::relative(&path)?;

    let url = value
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| repository.and_then(|base| url::relative_url(base, &path).ok()));
    let sha1 = value
        .get("sha1")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if sha1
        .as_ref()
        .is_some_and(|hash| !files::hash_valid(hash, 40))
    {
        return Err(ArtifactError::Invalid("invalid artifact hash".into()));
    }

    Ok(Wanted {
        path,
        url,
        sha1,
        classpath,
        native,
    })
}

pub fn parse(manifest: &mut Value, maven_files: &[Value]) -> Result<Vec<Wanted>> {
    parse_for_platform(manifest, maven_files, &host())
}

fn parse_for_platform(
    manifest: &mut Value,
    maven_files: &[Value],
    context: &RuleContext<'_>,
) -> Result<Vec<Wanted>> {
    let mut result = Vec::new();
    let mut excludes = serde_json::Map::new();

    for (field, cp) in [("libraries", true), ("mavenFiles", false)] {
        let values = if field == "libraries" {
            manifest
                .get(field)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        } else {
            maven_files.to_vec()
        };

        for library in values {
            let prism = library.get(crate::version::rules::PRISM_RULES) == Some(&Value::Bool(true));
            if let Some(rules) = library.get("rules") {
                let values = rules
                    .as_array()
                    .ok_or_else(|| ArtifactError::Invalid("library rules must be array".into()))?;
                let allowed = if prism {
                    crate::version::rules::prism_rules_allow(values, context)?
                } else {
                    rules::rules_allow(values, context)?
                };
                if !allowed {
                    continue;
                }
            }

            let name = library
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ArtifactError::Invalid("library has no Maven coordinate".into()))?;

            let repo = library.get("url").and_then(Value::as_str);
            let downloads = library.get("downloads");

            if let Some(artifact) = downloads.and_then(|d| d.get("artifact")) {
                result.push(descriptor(artifact, name, None, cp, false)?);
            } else if downloads.is_none() {
                result.push(descriptor(
                    &json!({}),
                    name,
                    Some(repo.unwrap_or("https://libraries.minecraft.net/")),
                    cp,
                    false,
                )?);
            }

            if let Some(natives) = library.get("natives").and_then(Value::as_object) {
                let native = if prism {
                    natives
                        .get(&crate::version::rules::prism_classifier(context))
                        .or_else(|| {
                            crate::version::rules::prism_os_matches(context.os, context)
                                .then(|| natives.get(context.os))
                                .flatten()
                        })
                } else {
                    natives.get(context.os)
                };
                if let Some(native) = native.and_then(Value::as_str) {
                    let classifier = native.replace(
                        "${arch}",
                        if matches!(
                            crate::utils::platform::Arch::parse(context.arch),
                            crate::utils::platform::Arch::X86 | crate::utils::platform::Arch::Arm
                        ) {
                            "32"
                        } else {
                            "64"
                        },
                    );

                    let value = downloads
                        .and_then(|d| d.get("classifiers"))
                        .and_then(|c| c.get(&classifier))
                        .ok_or_else(|| {
                            ArtifactError::Unsupported(format!(
                                "missing native classifier: {classifier}"
                            ))
                        })?;

                    let m = MavenCoordinate::parse(name)?;
                    let coordinate = format!(
                        "{}:{}:{}:{}@{}",
                        m.group, m.artifact, m.version, classifier, m.extension
                    );

                    let wanted = descriptor(value, &coordinate, None, false, true)?;

                    excludes.insert(
                        wanted.path.to_string_lossy().into_owned(),
                        library
                            .pointer("/extract/exclude")
                            .cloned()
                            .unwrap_or(json!(["META-INF/"])),
                    );

                    result.push(wanted);
                }
            }
        }
    }

    if let Some(main) = manifest.get("mainJar") {
        let name = main
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ArtifactError::Invalid("mainJar has no name".into()))?;

        let value = main.pointer("/downloads/artifact").unwrap_or(&Value::Null);
        result.push(descriptor(value, name, None, true, false)?);
    } else if let Some(client) = manifest.pointer("/downloads/client") {
        let version = manifest
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ArtifactError::Invalid("missing MC id".into()))?;

        result.push(descriptor(
            client,
            &format!("com.mojang:minecraft:{version}:client"),
            None,
            true,
            false,
        )?);
    }

    if let Some(logging) = manifest.pointer("/logging/client/file") {
        let id = logging
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ArtifactError::Invalid("logging file id missing".into()))?;
        files::portable_name::validate_file_name(id)
            .map_err(|_| ArtifactError::Invalid("unsafe logging file id".into()))?;

        let mut entry = descriptor(logging, "org.sonata:logging:1", None, false, false)?;
        entry.path = PathBuf::from("sonata-logging").join(id);

        files::relative(&entry.path)?;
        result.push(entry);
    }

    manifest["_sonata_native_excludes"] = Value::Object(excludes);

    let mut indices = HashMap::new();
    let mut unique: Vec<Wanted> = Vec::new();

    for wanted in result {
        if let Some(index) = indices.get(&wanted.path).copied() {
            let old: &mut Wanted = &mut unique[index];
            if let (Some(old_sha1), Some(new_sha1)) = (&old.sha1, &wanted.sha1) {
                if !old_sha1.eq_ignore_ascii_case(new_sha1) {
                    return Err(ArtifactError::Invalid(
                        "different hashes for same artifact path".into(),
                    ));
                }
            }

            old.classpath |= wanted.classpath;
            old.native |= wanted.native;

            if old.sha1.is_none() {
                old.sha1 = wanted.sha1;
            }

            if old.url.is_none() {
                old.url = wanted.url;
            }
        } else {
            indices.insert(wanted.path.clone(), unique.len());
            unique.push(wanted);
        }
    }

    Ok(unique)
}

pub async fn hydrate(
    wanted: &[Wanted],
    root: &Path,
    blobs: &Path,
    cancel: &Cancel,
    op: &crate::data::registry::operation::handle::OperationHandle,
) -> Result<()> {
    cancel.check()?;
    if !root.exists() && wanted.iter().all(|item| item.url.is_none()) {
        op.update_stage(OperationStage::DownloadLibs, 0, 0, None);
        return Ok(());
    }
    let root = root.to_owned();
    let directory = async_std::task::spawn_blocking(move || Directory::ensure_path(&root)).await?;
    hydrate_in(
        wanted,
        &directory,
        Arc::new(ObjectStore::child_of(blobs)?),
        cancel,
        op,
    )
    .await
    .map(|_| ())
}

pub(crate) async fn hydrate_in(
    wanted: &[Wanted],
    root: &Arc<Directory>,
    blobs: Arc<ObjectStore>,
    cancel: &Cancel,
    op: &crate::data::registry::operation::handle::OperationHandle,
) -> Result<HashMap<PathBuf, String>> {
    use crate::data::registry::operation::message::{
        stage::OperationStage,
        target::{FileStatus, ProcessTarget},
    };

    let wanted: Vec<_> = wanted
        .iter()
        .filter(|item| item.url.is_some() || root.path().join(&item.path).is_file())
        .cloned()
        .collect();

    let total = wanted.len();
    let mut completed = 0;

    op.update_stage(OperationStage::DownloadLibs, 0, total, None);

    // Lazily acquire one shared CAS admission + OwnedDirectory for all library
    // placements in this hydration pass so cache hits/imports do not create and
    // fsync a staging directory per artifact.
    let shared_batch: Arc<async_std::sync::Mutex<Option<Arc<OwnedImportBatch>>>> =
        Arc::new(async_std::sync::Mutex::new(None));

    let hydrated = stream::iter(wanted.iter().cloned().map(|wanted| {
        let root = root.to_owned();
        let blobs = blobs.clone();
        let batch_slot = shared_batch.clone();
        let cancel = cancel.clone();

        let path_key = wanted.path.clone();
        let name = wanted.path.to_string_lossy().into_owned();
        let work = async move {
            cancel.check()?;
            let check = root.clone();
            let relative = wanted.path.clone();
            let hash = wanted.sha1.clone();
            let token = cancel.clone();
            let cached = async_std::task::spawn_blocking(move || -> std::io::Result<bool> {
                let file = check.open_entry_file(&relative);
                match hash {
                    Some(hash) => files::matches_open_file(file, &hash, &token),
                    None => match file {
                        Ok(_) => Ok(true),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                        Err(error) => Err(error),
                    },
                }
            })
            .await?;
            cancel.check()?;
            if cached {
                return Ok(wanted.sha1.clone());
            }
            if let Some(url) = wanted.url {
                let sidecar = if wanted.sha1.is_none() {
                    let mut checksum_url = http_types::Url::parse(&url)
                        .map_err(|e| ArtifactError::Invalid(e.to_string()))?;
                    checksum_url.set_path(&format!("{}.sha1", checksum_url.path()));

                    let fetched = cancel
                        .run(http::get_bytes(checksum_url.as_str(), 4096))
                        .await?
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .and_then(|body| body.split_whitespace().next().map(str::to_owned))
                        .filter(|hash| files::hash_valid(hash, 40));
                    if fetched.is_none() && !cfg!(test) {
                        return Err(ArtifactError::Invalid(format!(
                            "missing verified SHA-1 checksum for artifact {}",
                            wanted.path.display()
                        )));
                    }
                    fetched
                } else {
                    None
                };

                let batch = {
                    let mut guard = batch_slot.lock().await;
                    if let Some(existing) = guard.as_ref() {
                        existing.clone()
                    } else {
                        let access = blobs.access(&cancel).await;
                        cancel.check()?;
                        let access = access?;
                        let created = Arc::new(
                            async_std::task::spawn_blocking(move || access.begin_import_batch())
                                .await?,
                        );
                        *guard = Some(created.clone());
                        created
                    }
                };

                let placed_hash = transfer::place_in_batch(
                    &url,
                    Destination::Within(root, wanted.path),
                    wanted.sha1.as_deref().or(sidecar.as_deref()),
                    batch,
                    &cancel,
                )
                .await?;
                return Ok(Some(placed_hash));
            }

            Ok::<Option<String>, ArtifactError>(wanted.sha1.clone())
        };
        work.map_ok(move |resolved_sha1| (name, path_key, resolved_sha1))
    }))
    .buffer_unordered(16)
    .inspect_ok(|(name, _, _)| {
        completed += 1;

        op.update_stage(
            OperationStage::DownloadLibs,
            completed,
            total,
            Some(ProcessTarget::file(name.clone(), FileStatus::Downloaded)),
        );
    })
    .try_collect::<Vec<_>>()
    .await;

    // Release the shared OwnedDirectory on a blocking worker before returning.
    let batch = shared_batch.lock().await.take();
    if let Some(batch) = batch {
        async_std::task::spawn_blocking(move || drop(batch)).await;
    }

    let entries = hydrated?;
    let mut resolved = HashMap::new();
    for (_, path, sha1) in entries {
        if let Some(sha1) = sha1 {
            resolved.insert(path, sha1);
        }
    }
    Ok(resolved)
}

pub async fn finish(
    wanted: Vec<Wanted>,
    root: PathBuf,
    op: &crate::data::registry::operation::handle::OperationHandle,
) -> Result<Vec<InstalledArtifact>> {
    if wanted.is_empty() {
        op.update_stage(OperationStage::VerifyFiles, 0, 0, None);
        return Ok(Vec::new());
    }
    let failed_path = root.clone();
    let directory = async_std::task::spawn_blocking(move || {
        Directory::open_beneath(&root, Path::new(""), false)?
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    })
    .await
    .map_err(|source| ArtifactError::Verification {
        path: failed_path,
        phase: ArtifactVerificationPhase::OpenRoot,
        source,
    })?;
    Ok(finish_in(wanted, directory, op, &Cancel::new()).await?.0)
}

pub(crate) struct ArtifactVerification {
    root: Arc<Directory>,
    files: Vec<(PathBuf, FileObservation)>,
}

impl ArtifactVerification {
    pub(crate) fn verify(&self, cancel: &Cancel) -> Result<()> {
        self.root
            .verify_location()
            .map_err(|source| ArtifactError::Verification {
                path: self.root.path().to_owned(),
                phase: ArtifactVerificationPhase::Revalidate,
                source,
            })?;
        for (path, observed) in &self.files {
            cancel.check()?;
            let context = |phase, source| ArtifactError::Verification {
                path: self.root.path().join(path),
                phase,
                source,
            };
            let parent = self
                .root
                .open_entry_parent(path)
                .map_err(|source| context(ArtifactVerificationPhase::OpenParent, source))?;
            let name = path
                .file_name()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            let file = parent
                .open_file(name)
                .map_err(|source| context(ArtifactVerificationPhase::OpenFile, source))?;
            observed
                .verify(&parent, name, &file)
                .map_err(|source| context(ArtifactVerificationPhase::Revalidate, source))?;
        }
        Ok(())
    }
}

pub(crate) async fn finish_in(
    wanted: Vec<Wanted>,
    root: Arc<Directory>,
    op: &crate::data::registry::operation::handle::OperationHandle,
    cancel: &Cancel,
) -> Result<(Vec<InstalledArtifact>, ArtifactVerification)> {
    cancel.check()?;
    let cancel = cancel.clone();
    op.update_stage(OperationStage::VerifyFiles, 0, wanted.len(), None);

    let verified = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = verified.clone();
    let total = wanted.len();

    let work = async_std::task::spawn_blocking(move || {
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Mutex,
        };

        let verify_one =
            |wanted: &Wanted| -> Result<(InstalledArtifact, (PathBuf, FileObservation))> {
                cancel.check()?;
                let path = root.path().join(&wanted.path);
                let context = |phase, source| ArtifactError::Verification {
                    path: path.clone(),
                    phase,
                    source,
                };
                let directory = root
                    .open_entry_parent(&wanted.path)
                    .map_err(|source| context(ArtifactVerificationPhase::OpenParent, source))?;
                let name = wanted
                    .path
                    .file_name()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                let opened = directory
                    .open_file(name)
                    .map_err(|source| context(ArtifactVerificationPhase::OpenFile, source))?;
                let observed = FileObservation::read(&opened)
                    .map_err(|source| context(ArtifactVerificationPhase::Observe, source))?;
                let hashed = files::sha1_open_file(&opened, &cancel);
                cancel.check()?;
                let hash = hashed
                    .map_err(|source| context(ArtifactVerificationPhase::Checksum, source))?;
                observed
                    .verify(&directory, name, &opened)
                    .map_err(|source| context(ArtifactVerificationPhase::Revalidate, source))?;
                let path = directory.path().join(name);

                if let Some(expected) = wanted
                    .sha1
                    .as_deref()
                    .filter(|expected| !expected.eq_ignore_ascii_case(&hash))
                {
                    return Err(ArtifactError::ChecksumMismatch {
                        path,
                        expected: expected.to_owned(),
                        actual: hash,
                    });
                }

                let observation = (wanted.path.clone(), observed);
                let artifact = InstalledArtifact {
                    path: wanted.path.clone(),
                    sha1: hash,
                    classpath: wanted.classpath,
                    native: wanted.native,
                };
                count.fetch_add(1, Ordering::Release);
                Ok((artifact, observation))
            };

        let mut indexed: Vec<(usize, InstalledArtifact, (PathBuf, FileObservation))> =
            if wanted.len() <= 1 {
                let mut single = Vec::with_capacity(wanted.len());
                for (index, item) in wanted.iter().enumerate() {
                    let (artifact, observation) = verify_one(item)?;
                    single.push((index, artifact, observation));
                }
                single
            } else {
                let workers = std::thread::available_parallelism()
                    .map_or(4, |n| n.get())
                    .clamp(1, 16)
                    .min(wanted.len());
                let next = AtomicUsize::new(0);
                let failed = AtomicBool::new(false);
                let first_error: Mutex<Option<ArtifactError>> = Mutex::new(None);
                let chunks: Mutex<
                    Vec<Vec<(usize, InstalledArtifact, (PathBuf, FileObservation))>>,
                > = Mutex::new(Vec::with_capacity(workers));

                std::thread::scope(|scope| {
                    for _ in 0..workers {
                        scope.spawn(|| {
                            let mut local = Vec::new();
                            loop {
                                if failed.load(Ordering::Acquire) {
                                    return;
                                }
                                let index = next.fetch_add(1, Ordering::Relaxed);
                                let Some(item) = wanted.get(index) else {
                                    break;
                                };
                                match verify_one(item) {
                                    Ok((artifact, observation)) => {
                                        local.push((index, artifact, observation));
                                    }
                                    Err(error) => {
                                        failed.store(true, Ordering::Release);
                                        let mut slot = first_error.lock().unwrap();
                                        if slot.is_none() {
                                            *slot = Some(error);
                                        }
                                        return;
                                    }
                                }
                            }
                            chunks.lock().unwrap().push(local);
                        });
                    }
                });

                if let Some(error) = first_error.into_inner().unwrap() {
                    return Err(error);
                }
                let mut combined = Vec::with_capacity(wanted.len());
                for chunk in chunks.into_inner().unwrap() {
                    combined.extend(chunk);
                }
                // Preserve exact manifest classpath order (S07 invariant).
                combined.sort_unstable_by_key(|(index, _, _)| *index);
                combined
            };

        let mut result = Vec::with_capacity(indexed.len());
        let mut observed_files = Vec::with_capacity(indexed.len());
        for (_, artifact, observation) in indexed.drain(..) {
            result.push(artifact);
            observed_files.push(observation);
        }

        Ok::<_, ArtifactError>((
            result,
            ArtifactVerification {
                root,
                files: observed_files,
            },
        ))
    });

    futures::pin_mut!(work);

    loop {
        match futures::future::select(
            work.as_mut(),
            Box::pin(async_std::task::sleep(std::time::Duration::from_millis(50))),
        )
        .await
        {
            futures::future::Either::Left((result, _)) => {
                if result.is_ok() {
                    op.update_stage(OperationStage::VerifyFiles, total, total, None);
                }

                return result;
            }

            futures::future::Either::Right(_) => op.update_stage(
                OperationStage::VerifyFiles,
                verified.load(std::sync::atomic::Ordering::Acquire),
                total,
                None,
            ),
        }
    }
}
