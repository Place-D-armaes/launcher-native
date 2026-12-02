//! Fail-closed crash recovery for orphaned Windows LPAC staging trees and OS profiles.
//!
//! Normal processor completion deletes the AppContainer profile and staging
//! directory after the Job Object confirms zero active processes. If the
//! launcher terminates abnormally while a processor is active, the staging tree
//! (`.sonata-lpac-<uuid>`) remains inside the generation directory with its
//! `.sonata-owner`, `profile`, and optional `child` markers. Startup and
//! generation GC reclaim the OS profile first, and remove the staging directory
//! only after OS profile deletion succeeds and every recorded process/pin is
//! confirmed dead.

use crate::utils::{
    files::{digest::FileStamp, directory::Directory, identity::FileIdentity},
    object_store::catalog::read_open_regular,
    process, process_pin,
};
use std::{ffi::OsStr, fs, io, path::Path, sync::Arc};

const STAGING_PREFIX: &str = ".sonata-lpac-";
const OWNER: &str = ".sonata-owner";
const PROFILE: &str = "profile";
const CHILD: &str = "child";
const PROFILE_PREFIX: &str = "Sonata.Processors.";

#[cfg(windows)]
pub(super) fn sweep_libraries(libraries_root: &Path) -> io::Result<usize> {
    sweep_libraries_with(
        libraries_root,
        &process::may_be_alive,
        &super::windows_identity::delete_profile_if_present,
    )
}

#[cfg(windows)]
pub(super) fn sweep_generation(generation: &Arc<Directory>) -> io::Result<usize> {
    sweep_generation_with(
        generation,
        &process::may_be_alive,
        &super::windows_identity::delete_profile_if_present,
    )
}

pub(super) fn sweep_libraries_with(
    libraries_root: &Path,
    process_alive: &impl Fn(u32) -> bool,
    delete_profile: &impl Fn(&str) -> io::Result<()>,
) -> io::Result<usize> {
    match fs::symlink_metadata(libraries_root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    }
    let libraries = Directory::open(libraries_root)?;
    let Some(instances) = libraries.open_optional(Path::new("instances"))? else {
        return Ok(0);
    };
    let mut removed = 0;
    for instance_name in instances.entry_names()? {
        let instance = match instances.open_relative(Path::new(&instance_name)) {
            Ok(directory) => directory,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotADirectory | io::ErrorKind::NotFound
                ) =>
            {
                continue;
            }
            Err(error) => {
                tracing::debug!(%error, "skipped unverified instance directory during sandbox sweep");
                continue;
            }
        };
        for generation_name in instance.entry_names()? {
            let generation = match instance.open_relative(Path::new(&generation_name)) {
                Ok(directory) => directory,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotADirectory | io::ErrorKind::NotFound
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    tracing::debug!(%error, "skipped unverified generation during sandbox sweep");
                    continue;
                }
            };
            match sweep_generation_with(&generation, process_alive, delete_profile) {
                Ok(count) => removed += count,
                Err(error) => {
                    tracing::debug!(
                        path = %generation.path().display(),
                        %error,
                        "deferred orphaned sandbox cleanup for generation"
                    );
                }
            }
        }
    }
    Ok(removed)
}

pub(super) fn sweep_generation_with(
    generation: &Arc<Directory>,
    process_alive: &impl Fn(u32) -> bool,
    delete_profile: &impl Fn(&str) -> io::Result<()>,
) -> io::Result<usize> {
    generation.verify_location()?;
    generation.recover_cleanup()?;
    // Never touch staging directories or AppContainer profiles while any
    // process pin on this generation is still live or indeterminate.
    if !process_pin::allows_cleanup_open(generation, process_alive)? {
        return Ok(0);
    }

    let mut removed = 0;
    for name in generation.entry_names()? {
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name_str.strip_prefix(STAGING_PREFIX) else {
            continue;
        };
        if uuid::Uuid::parse_str(suffix).map_or(true, |uuid| uuid.to_string() != suffix) {
            continue;
        }
        let path = generation.path().join(&name);
        let result = sweep_staging_entry(generation, &name, process_alive, delete_profile);
        match result {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "could not clean orphaned processor sandbox"
                );
            }
        }
    }
    Ok(removed)
}

fn sweep_staging_entry(
    generation: &Arc<Directory>,
    name: &OsStr,
    process_alive: &impl Fn(u32) -> bool,
    delete_profile: &impl Fn(&str) -> io::Result<()>,
) -> io::Result<bool> {
    let staging = match generation.open_relative(Path::new(name)) {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => return Ok(false),
        Err(error) => return Err(error),
    };
    let marker = staging.open_file(OsStr::new(OWNER))?;
    let stamp = FileStamp::from_metadata(&marker.metadata()?);
    let owner_body = read_open_regular(&marker, 16)?;
    staging.verify_file(OsStr::new(OWNER), FileIdentity::from_handle(&marker)?)?;
    let Some(owner_pid) = process::read_owner_from(owner_body.as_slice()) else {
        return Ok(false);
    };
    if process_alive(owner_pid) {
        return Ok(false);
    }

    let child_body = read_optional_regular(&staging, OsStr::new(CHILD), 16)?;
    if let Some(bytes) = &child_body {
        let Some(child_pid) = process::read_owner_from(bytes.as_slice()) else {
            return Ok(false);
        };
        if process_alive(child_pid) {
            return Ok(false);
        }
    }

    let profile_body = read_optional_regular(&staging, OsStr::new(PROFILE), 256)?;
    match profile_body {
        Some(bytes) => {
            let Some((profile_name, recorded_owner)) = parse_profile(&bytes) else {
                return Ok(false);
            };
            if recorded_owner != owner_pid {
                return Ok(false);
            }
            // Delete the OS profile before removing the staging directory so
            // any failure preserves the marker for replay on the next startup.
            delete_profile(&profile_name)?;
        }
        None => {
            // A child marker without a profile marker is inconsistent; keep it.
            if child_body.is_some() {
                return Ok(false);
            }
        }
    }

    generation.remove_marked_tree(staging, OsStr::new(OWNER), marker, stamp)?;
    Ok(true)
}

fn read_optional_regular(
    directory: &Directory,
    name: &OsStr,
    limit: u64,
) -> io::Result<Option<Vec<u8>>> {
    match directory.open_file(name) {
        Ok(file) => {
            let body = read_open_regular(&file, limit)?;
            directory.verify_file(name, FileIdentity::from_handle(&file)?)?;
            Ok(Some(body))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn parse_profile(bytes: &[u8]) -> Option<(String, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut version = None;
    let mut profile = None;
    let mut owner_pid = None;
    for line in text.lines() {
        let (key, value) = line.split_once('=')?;
        match key {
            "version" if version.is_none() => version = Some(value),
            "profile" if profile.is_none() => profile = Some(value),
            "owner_pid" if owner_pid.is_none() => owner_pid = Some(value),
            _ => return None,
        }
    }
    if version != Some("1") {
        return None;
    }
    let profile = profile?;
    let suffix = profile.strip_prefix(PROFILE_PREFIX)?;
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let pid_text = owner_pid?;
    let pid: u32 = pid_text.parse().ok()?;
    if pid == 0 || pid.to_string() != pid_text {
        return None;
    }
    Some((profile.to_owned(), pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn write_orphan(
        generation: &Arc<Directory>,
        owner_pid: u32,
        profile_name: Option<&str>,
        child_pid: Option<u32>,
    ) -> std::path::PathBuf {
        let name = format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4());
        let staging = generation.create_private_child(OsStr::new(&name)).unwrap();
        staging
            .write_bytes(OsStr::new(OWNER), owner_pid.to_string().as_bytes())
            .unwrap();
        if let Some(profile) = profile_name {
            staging
                .write_bytes(
                    OsStr::new(PROFILE),
                    format!("version=1\nprofile={profile}\nowner_pid={owner_pid}\n").as_bytes(),
                )
                .unwrap();
        }
        if let Some(child) = child_pid {
            staging
                .write_bytes(OsStr::new(CHILD), child.to_string().as_bytes())
                .unwrap();
        }
        staging.path().to_owned()
    }

    fn valid_profile() -> String {
        format!("{PROFILE_PREFIX}{}", uuid::Uuid::new_v4().simple())
    }

    #[test]
    fn dead_orphan_deletes_os_profile_before_removing_staging_tree() {
        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::open(temp.path()).unwrap();
        let profile = valid_profile();
        let stage = write_orphan(&generation, 4242, Some(&profile), Some(4243));
        let deleted = RefCell::new(Vec::new());

        let removed = sweep_generation_with(&generation, &|_| false, &|name| {
            // Directory must still exist while OS profile deletion runs.
            assert!(stage.exists());
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();

        assert_eq!(removed, 1);
        assert_eq!(*deleted.borrow(), vec![profile]);
        assert!(!stage.exists());
    }

    #[test]
    fn live_owner_child_or_generation_pin_preserves_profile_and_staging() {
        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::open(temp.path()).unwrap();
        let profile_a = valid_profile();
        let profile_b = valid_profile();
        let stage_owner = write_orphan(&generation, 1001, Some(&profile_a), Some(1002));
        let stage_child = write_orphan(&generation, 2001, Some(&profile_b), Some(2002));
        let deleted = RefCell::new(Vec::new());

        let removed =
            sweep_generation_with(&generation, &|pid| pid == 1001 || pid == 2002, &|name| {
                deleted.borrow_mut().push(name.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(removed, 0);
        assert!(deleted.borrow().is_empty());
        assert!(stage_owner.exists());
        assert!(stage_child.exists());

        // Active generation pin also blocks cleaning even dead staging trees.
        let profile_c = valid_profile();
        let stage_pinned = write_orphan(&generation, 3001, Some(&profile_c), None);
        let pin = process_pin::ProcessPin::create_in(&generation).unwrap();
        let current_pid = std::process::id();
        let removed = sweep_generation_with(&generation, &|pid| pid == current_pid, &|name| {
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(removed, 0);
        assert!(deleted.borrow().is_empty());
        assert!(stage_pinned.exists());
        pin.abort_before_spawn();
    }

    #[test]
    fn failed_os_profile_deletion_retains_staging_for_replay() {
        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::open(temp.path()).unwrap();
        let profile = valid_profile();
        let stage = write_orphan(&generation, 5001, Some(&profile), Some(5002));

        let removed = sweep_generation_with(&generation, &|_| false, &|_| {
            Err(io::Error::other("simulated profile delete failure"))
        })
        .unwrap();
        assert_eq!(removed, 0);
        assert!(stage.exists());

        // Replay succeeds on the next startup.
        let deleted = RefCell::new(Vec::new());
        let removed = sweep_generation_with(&generation, &|_| false, &|name| {
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(removed, 1);
        assert_eq!(*deleted.borrow(), vec![profile]);
        assert!(!stage.exists());
    }

    #[test]
    fn malformed_foreign_or_mismatched_profile_markers_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::open(temp.path()).unwrap();
        let foreign = write_orphan(&generation, 6001, Some("Other.App.Profile"), None);
        let wrong_version = generation
            .create_private_child(OsStr::new(&format!(
                "{STAGING_PREFIX}{}",
                uuid::Uuid::new_v4()
            )))
            .unwrap();
        wrong_version
            .write_bytes(OsStr::new(OWNER), b"6002")
            .unwrap();
        wrong_version
            .write_bytes(
                OsStr::new(PROFILE),
                format!("version=2\nprofile={}\nowner_pid=6002\n", valid_profile()).as_bytes(),
            )
            .unwrap();
        let mismatch = generation
            .create_private_child(OsStr::new(&format!(
                "{STAGING_PREFIX}{}",
                uuid::Uuid::new_v4()
            )))
            .unwrap();
        mismatch.write_bytes(OsStr::new(OWNER), b"6003").unwrap();
        mismatch
            .write_bytes(
                OsStr::new(PROFILE),
                format!("version=1\nprofile={}\nowner_pid=9999\n", valid_profile()).as_bytes(),
            )
            .unwrap();
        let child_without_profile = write_orphan(&generation, 6004, None, Some(6005));

        let deleted = RefCell::new(Vec::new());
        let removed = sweep_generation_with(&generation, &|_| false, &|name| {
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();

        assert_eq!(removed, 0);
        assert!(deleted.borrow().is_empty());
        assert!(foreign.exists());
        assert!(wrong_version.path().exists());
        assert!(mismatch.path().exists());
        assert!(child_without_profile.exists());
    }

    #[test]
    fn libraries_sweep_cleans_nested_generations_and_ignores_unrelated_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let libraries = Directory::open(temp.path()).unwrap();
        let instances = libraries.create_child(OsStr::new("instances")).unwrap();
        let instance = instances.create_child(OsStr::new("7")).unwrap();
        let generation = instance
            .create_child(OsStr::new(&uuid::Uuid::new_v4().to_string()))
            .unwrap();
        let unrelated = generation.create_child(OsStr::new("maven")).unwrap();
        unrelated
            .write_bytes(OsStr::new("artifact.jar"), b"kept")
            .unwrap();
        let profile = valid_profile();
        let stage = write_orphan(&generation, 7001, Some(&profile), None);
        let pre_profile_crash = write_orphan(&generation, 7002, None, None);

        let deleted = RefCell::new(Vec::new());
        let removed = sweep_libraries_with(temp.path(), &|_| false, &|name| {
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();

        assert_eq!(removed, 2);
        assert_eq!(*deleted.borrow(), vec![profile]);
        assert!(!stage.exists());
        assert!(!pre_profile_crash.exists());
        assert_eq!(
            fs::read(unrelated.path().join("artifact.jar")).unwrap(),
            b"kept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_staging_or_profile_is_never_followed() {
        let temp = tempfile::tempdir().unwrap();
        let decoy = tempfile::tempdir().unwrap();
        let profile = valid_profile();
        fs::write(decoy.path().join(OWNER), b"8001").unwrap();
        fs::write(
            decoy.path().join(PROFILE),
            format!("version=1\nprofile={profile}\nowner_pid=8001\n"),
        )
        .unwrap();
        let link_name = format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4());
        std::os::unix::fs::symlink(decoy.path(), temp.path().join(&link_name)).unwrap();

        let generation = Directory::open(temp.path()).unwrap();
        let deleted = RefCell::new(Vec::new());
        let removed = sweep_generation_with(&generation, &|_| false, &|name| {
            deleted.borrow_mut().push(name.to_owned());
            Ok(())
        })
        .unwrap();

        assert_eq!(removed, 0);
        assert!(deleted.borrow().is_empty());
        assert!(decoy.path().join(OWNER).exists());
    }
}
