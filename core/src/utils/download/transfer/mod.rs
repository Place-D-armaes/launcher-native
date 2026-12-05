pub mod error;
use super::{
    destination::{Destination, Target},
    error::DownloadError as StreamError,
    stream::{self, Length, Stream},
};
use crate::{
    utils::download::transfer::error::{DownloadError, Result},
    utils::files,
    utils::object_store::{ObjectStore, OwnedImportBatch},
};
#[cfg(test)]
use async_std::fs;
use async_std::task;
#[cfg(test)]
use sha1::Digest;
use sha1::Sha1;
use std::{
    ffi::OsStr,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(test)]
mod tests;

pub use crate::utils::cancellation::Cancellation as Cancel;

#[cfg(test)]
pub(crate) async fn download(
    url: &str,
    destination: &Path,
    expected: Option<&str>,
    cancel: &Cancel,
) -> Result<String> {
    download_in(url, destination.to_owned().into(), expected, cancel).await
}

pub(crate) async fn download_in(
    url: &str,
    destination: Destination,
    expected: Option<&str>,
    cancel: &Cancel,
) -> Result<String> {
    download_in_sized(url, destination, expected, None, cancel).await
}

pub(crate) async fn download_in_sized(
    url: &str,
    destination: Destination,
    expected: Option<&str>,
    expected_size: Option<u64>,
    cancel: &Cancel,
) -> Result<String> {
    validate_hash(expected)?;
    cancel.check()?;
    let target = Arc::new(task::spawn_blocking(move || destination.bind()).await?);
    download_to(url, target, expected, expected_size, cancel).await
}

fn validate_hash(expected: Option<&str>) -> Result<()> {
    if let Some(hash) = expected {
        if !files::hash_valid(hash, 40) {
            return Err(DownloadError::Invalid("invalid SHA-1".into()));
        }
    }
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
#[async_std::test]
async fn download_declines_a_cached_file_in_a_redirected_directory() {
    let scope = tempfile::tempdir().unwrap();
    let parent = scope.path().join("libraries");
    let other = scope.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("library.jar"), b"keep these bytes").unwrap();
    let digest = files::sha1_file(&other.join("library.jar")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, &parent).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&parent)
        .arg(&other)
        .status()
        .unwrap()
        .success());

    let result = download(
        "unused-url",
        &parent.join("library.jar"),
        Some(&digest),
        &Cancel::new(),
    )
    .await;

    assert!(matches!(result, Err(DownloadError::Io(_))));
    assert_eq!(
        std::fs::read(other.join("library.jar")).unwrap(),
        b"keep these bytes"
    );
}

async fn download_to(
    url: &str,
    target: Arc<Target>,
    expected: Option<&str>,
    expected_size: Option<u64>,
    cancel: &Cancel,
) -> Result<String> {
    cancel.check()?;
    if let Some(hash) = expected {
        let expected = hash.to_owned();
        let token = cancel.clone();
        let check = target.clone();
        let cached = task::spawn_blocking(move || check.matches(&expected, &token)).await;
        cancel.check()?;
        if cached? {
            return Ok(hash.to_owned());
        }
    }

    const MAX_ATTEMPTS: u32 = 3;
    for attempt in 1..=MAX_ATTEMPTS {
        cancel.check()?;

        let result = async {
            const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
            let (mut response, final_url) = stream::response(
                url,
                crate::utils::download::https_only(),
                Some("SonataLauncher/0.1"),
                cancel,
            )
            .await
            .map_err(map_stream_error)?;
            let directory = target.clone();
            let (temporary, mut output) = task::spawn_blocking(move || directory.stage()).await?;
            let length = expected_size
                .map(|size| Length::Exact(size.min(MAX_ARTIFACT_BYTES)))
                .unwrap_or(Length::UpTo(MAX_ARTIFACT_BYTES));
            let hash = Stream {
                url: final_url.as_str(),
                destination: &temporary.path,
                length,
                cancel,
            }
            .copy::<Sha1>(&mut response, &mut output, &mut vec![0; 64 * 1024], |_| {})
            .await
            .map_err(map_stream_error)?;
            if let Some(expected) =
                expected.filter(|expected| !expected.eq_ignore_ascii_case(&hash))
            {
                return Err(DownloadError::ChecksumMismatch {
                    url: super::http::diagnostic_url(url),
                    expected: expected.into(),
                    actual: hash,
                });
            }

            output.sync_all().await?;
            drop(output);
            cancel.check()?;

            let destination = target.clone();
            let token = cancel.clone();
            task::spawn_blocking(move || -> Result<()> {
                token.check()?;
                temporary.publish(&destination.name)?;
                Ok(())
            })
            .await?;

            Ok(hash)
        }
        .await;

        match result {
            Ok(hash) => return Ok(hash),
            Err(error) => {
                if attempt == MAX_ATTEMPTS || !error.is_retryable() {
                    return Err(error);
                }
                let delay = error.retry_delay(Duration::from_millis(500 * 2u64.pow(attempt - 1)));
                cancel.run(task::sleep(delay)).await?;
            }
        }
    }

    unreachable!("the final attempt always returns")
}

fn map_stream_error(error: StreamError) -> DownloadError {
    match error {
        StreamError::Cancelled(cancelled) => cancelled.into(),
        invalid @ StreamError::InvalidUrl { .. } => DownloadError::Invalid(invalid.to_string()),
        StreamError::Timeout { phase, .. } => DownloadError::Timeout(phase),
        StreamError::SizeLimit { limit, .. } => DownloadError::SizeLimit { limit },
        StreamError::BodyRead { source, .. } | StreamError::FileWrite { source, .. } => {
            source.into()
        }
        other => DownloadError::Network(Box::new(other)),
    }
}

#[cfg(test)]
pub(crate) async fn place(
    url: &str,
    path: &Path,
    expected: Option<&str>,
    blobs: &Path,
    cancel: &Cancel,
) -> Result<String> {
    validate_hash(expected)?;
    cancel.check()?;
    let store = ObjectStore::child_of(blobs)?;
    place_in(url, path.to_owned().into(), expected, &store, cancel).await
}

pub(crate) async fn place_in(
    url: &str,
    destination: Destination,
    expected: Option<&str>,
    store: &ObjectStore,
    cancel: &Cancel,
) -> Result<String> {
    validate_hash(expected)?;
    cancel.check()?;
    let access = store.access(cancel).await;
    cancel.check()?;
    let access = access?;
    let batch = Arc::new(task::spawn_blocking(move || access.begin_import_batch()).await?);
    place_in_batch(url, destination, expected, batch, cancel).await
}

pub(crate) async fn place_in_batch(
    url: &str,
    destination: Destination,
    expected: Option<&str>,
    batch: Arc<OwnedImportBatch>,
    cancel: &Cancel,
) -> Result<String> {
    validate_hash(expected)?;
    cancel.check()?;
    let target = Arc::new(task::spawn_blocking(move || destination.bind()).await?);
    let index = files::sha256(url.as_bytes());
    let had_expected = expected.is_some();
    let cached = if had_expected {
        None
    } else {
        let read_index = index.clone();
        let reader = batch.access().clone();
        // Only consult URL-to-SHA1 index in test fixtures; in production never trust
        // an unverified URL cache entry without an expected digest from trusted metadata.
        if cfg!(test) {
            task::spawn_blocking(move || -> io::Result<String> {
                let urls = reader.directory().open_relative(Path::new("urls"))?;
                let mut hash = String::new();
                urls.open_file(OsStr::new(&read_index))?
                    .take(41)
                    .read_to_string(&mut hash)?;
                Ok(hash)
            })
            .await
            .ok()
            .filter(|value| files::hash_valid(value, 40))
        } else {
            None
        }
    };

    let expected = expected.or(cached.as_deref());

    cancel.check()?;
    if let Some(hash) = expected {
        if !files::hash_valid(hash, 40) {
            return Err(DownloadError::Invalid("invalid SHA-1".into()));
        }
        let batch = batch.clone();
        let target = target.clone();
        let digest = hash.to_owned();
        let cancellation = cancel.clone();
        let placed = task::spawn_blocking(move || -> Result<bool> {
            // Fast single-pass CAS cache hit: reads/hashes once and stages in
            // blobs/staging rather than destination.
            if batch.copy_sha1_into(&digest, &target.directory, &target.name, &cancellation)? {
                return Ok(true);
            }
            let name = digest.to_ascii_lowercase();
            let directory = batch.access().directory();
            if !files::matches_open_file(
                directory.open_file(OsStr::new(&name)),
                &digest,
                &cancellation,
            )? {
                return Ok(false);
            }
            // Read-compatible migration; keep the legacy file for older clients.
            let object = batch.import_open_checked(
                &directory.open_file(OsStr::new(&name))?,
                &cancellation,
                |hashes| {
                    if !hashes.sha1.eq_ignore_ascii_case(&digest) {
                        return Err(DownloadError::Invalid(
                            "legacy blob changed during import".into(),
                        ));
                    }
                    Ok(())
                },
            )?;
            batch.copy_object_into(&object, &target.directory, &target.name, &cancellation)?;
            Ok(true)
        })
        .await;
        match placed {
            Ok(true) => return Ok(hash.into()),
            Ok(false) => {}
            Err(DownloadError::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted => {
                cancel.check()?;
                return Err(error.into());
            }
            Err(error) => return Err(error),
        }
    }

    let hash = download_to(url, target.clone(), expected, None, cancel).await?;

    cache_blob_in_batch(target, batch.clone(), &hash, cancel).await?;

    if had_expected {
        let body = hash.as_bytes().to_vec();
        let token = cancel.clone();
        task::spawn_blocking(move || -> Result<()> {
            token.check()?;
            let urls = batch
                .access()
                .directory()
                .create_relative(Path::new("urls"))?;
            let name = OsStr::new(&index);
            batch.replace_bytes(&urls, name, &body)?;
            Ok(())
        })
        .await?;
    }

    Ok(hash)
}

async fn cache_blob_in_batch(
    source: Arc<Target>,
    batch: Arc<OwnedImportBatch>,
    expected: &str,
    cancel: &Cancel,
) -> Result<()> {
    let expected = expected.to_owned();
    let cancel = cancel.clone();
    task::spawn_blocking(move || -> Result<()> {
        batch.import_open_checked(
            &source.directory.open_file(&source.name)?,
            &cancel,
            |hashes| {
                if !hashes.sha1.eq_ignore_ascii_case(&expected) {
                    return Err(DownloadError::Invalid(
                        "source changed before cache import".into(),
                    ));
                }
                Ok(())
            },
        )?;
        Ok(())
    })
    .await?;
    Ok(())
}

#[cfg(test)]
async fn cache_blob(
    source: Arc<Target>,
    store: crate::utils::object_store::StoreAccess,
    expected: &str,
    cancel: &Cancel,
) -> Result<()> {
    let batch = Arc::new(task::spawn_blocking(move || store.begin_import_batch()).await?);
    cache_blob_in_batch(source, batch, expected, cancel).await
}

pub async fn check_file(path: PathBuf, expected: String) -> Result<()> {
    if !task::spawn_blocking(move || files::matches(&path, &expected)).await? {
        return Err(DownloadError::Invalid(
            "runtime file missing or corrupt; repair installation".into(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    #[async_std::test]
    async fn cancelled_maintenance_wait_does_not_read_the_cache_or_touch_destination() {
        use futures::{pin_mut, poll};
        let temp = tempfile::tempdir().unwrap();
        let blobs = temp.path().join("blobs");
        let store = ObjectStore::new(blobs.clone());
        let maintenance = store.try_maintenance().unwrap();
        let destination = temp.path().join("previous.jar");
        fs::write(&destination, b"previous bytes").await.unwrap();
        let cancel = Cancel::new();
        let place = place("not-a-network-url", &destination, None, &blobs, &cancel);
        pin_mut!(place);
        assert!(poll!(place.as_mut()).is_pending());
        cancel.cancel();
        assert!(place.await.unwrap_err().is_cancelled());
        assert_eq!(fs::read(&destination).await.unwrap(), b"previous bytes");
        assert!(!blobs.join("staging").exists());
        assert!(!blobs.join("urls").exists());
        drop(maintenance);
        assert!(store.try_access().is_ok());
    }

    #[async_std::test]
    async fn cancelled_cache_hit_preserves_existing_destination() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("existing.jar");
        fs::write(&destination, b"previous").await.unwrap();
        let hash = format!("{:x}", Sha1::digest(b"cached"));
        fs::write(temp.path().join(&hash), b"cached").await.unwrap();
        let cancel = Cancel::default();
        cancel.cancel();

        assert!(matches!(
            place(
                "https://example.invalid/file",
                &destination,
                Some(&hash),
                temp.path(),
                &cancel
            )
            .await,
            Err(DownloadError::Cancelled)
        ));
        assert_eq!(fs::read(destination).await.unwrap(), b"previous");
    }

    #[async_std::test]
    async fn corrupt_legacy_blob_is_bypassed_and_shared_store_needs_no_network() {
        let temp = tempfile::tempdir().unwrap();
        let blobs = temp.path().join("blobs");
        fs::create_dir_all(&blobs).await.unwrap();
        let source = temp.path().join("verified.jar");
        fs::write(&source, b"verified content").await.unwrap();
        let hash = files::sha1_file(&source).unwrap();
        let blob = blobs.join(&hash);
        fs::write(&blob, b"corrupt").await.unwrap();
        let access = ObjectStore::new(blobs.clone()).try_access().unwrap();
        cache_blob(
            Arc::new(Destination::from(source).bind().unwrap()),
            access,
            &hash,
            &Cancel::default(),
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&blob).await.unwrap(), b"corrupt");
        let object = ObjectStore::new(blobs.clone())
            .find_sha1(&hash, &Cancel::default())
            .unwrap()
            .unwrap();
        assert!(files::matches(&object.path, &hash).unwrap());
        let destination = temp.path().join("next/library.jar");
        place(
            "not-a-network-url",
            &destination,
            Some(&hash),
            &blobs,
            &Cancel::default(),
        )
        .await
        .unwrap();
        assert!(files::matches(&destination, &hash).unwrap());
    }
}
