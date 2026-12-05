use std::{
    fs,
    path::Path,
    sync::Arc,
};

use chrono::{DateTime, Utc};
use tempfile::TempDir;

use crate::{
    build::{
        cleanup,
        error::BuildError,
        model::{
            BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
            JavaRequirement, LoaderRequirement,
        },
    },
    bus::EventBus,
    data::registry::operation::{
        handle::OperationHandle, message::stage::OperationStage, OperationRegistry,
    },
    instance::model::InstanceId,
    modloader::model::LoaderKind,
    utils::{cancellation::Cancellation, files::directory::Directory},
};

const STACED_PARTIAL: &str = ".evil.jar.0123456789abcdef0123456789abcdef.part";

fn instance() -> InstanceId {
    InstanceId::from(7)
}

fn client(temp: &TempDir) -> Arc<Directory> {
    let path = temp.path().join("client");
    fs::create_dir_all(&path).unwrap();
    Directory::open_child_of(&path, false).unwrap().unwrap()
}

fn write(root: &Path, relative: &str, bytes: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn exists(root: &Path, relative: &str) -> bool {
    root.join(relative).exists()
}

fn manifest(files: &[&str], cleanup: &[(&str, bool)]) -> BuildManifest {
    BuildManifest {
        build: BuildKey::new("pack-1.21").unwrap(),
        game_version: "1.21.4".into(),
        loader: LoaderRequirement {
            kind: LoaderKind::Fabric,
            version: "0.16.9".into(),
        },
        java: JavaRequirement {
            majors: vec![21],
            allow_newer: true,
        },
        files: files
            .iter()
            .map(|path| BuildFile {
                path: BuildPath::new(*path).unwrap(),
                sha256: "0".repeat(64),
                size: 1,
                url: format!("https://provider.invalid/{path}"),
            })
            .collect(),
        cleanup: cleanup
            .iter()
            .map(|(folder, strict)| CleanupRule {
                folder: BuildPath::new(*folder).unwrap(),
                strict: *strict,
            })
            .collect(),
        totals: BuildTotals {
            files: files.len() as u64,
            bytes: files.len() as u64,
        },
        generated_at: DateTime::parse_from_rfc3339("2026-05-04T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
        signature: None,
    }
}

fn operation() -> OperationHandle {
    OperationRegistry::new(EventBus::new(16)).begin(
        "cleanup".into(),
        vec![OperationStage::CleanupFiles],
    )
}

fn reconcile(
    client: &Arc<Directory>,
    manifest: &BuildManifest,
) -> Result<usize, BuildError> {
    cleanup::reconcile(
        instance(),
        client,
        manifest,
        &operation(),
        OperationStage::CleanupFiles,
        &Cancellation::new(),
    )
}

#[test]
fn strict_folder_loses_foreign_files_and_keeps_declared_ones() {
    let temp = tempdir();
    let root = temp.path().join("client");
    write(&root, "mods/tweaks.jar", "declared");
    write(&root, "mods/evil.jar", "foreign");
    write(&root, "mods/sub/keep.txt", "a folder is not cleanup's to remove");
    write(&root, "mods/.sonata-staging", "core staging");
    write(&root, "mods/.launcher-content.lock", "layout lock");

    let client = client(&temp);
    let manifest = manifest(&["mods/tweaks.jar", "mods/Core.jar"], &[("mods", true)]);
    let removed = reconcile(&client, &manifest).unwrap();

    assert_eq!(removed, 1);
    assert!(exists(&root, "mods/tweaks.jar"));
    assert!(!exists(&root, "mods/evil.jar"));
    assert!(exists(&root, "mods/sub/keep.txt"));
    assert!(exists(&root, "mods/.sonata-staging"));
    assert!(exists(&root, "mods/.launcher-content.lock"));
}

#[test]
fn staged_partial_downloads_and_core_markers_survive_a_strict_pass() {
    let temp = tempdir();
    let root = temp.path().join("client");
    write(&root, "mods/tweaks.jar", "declared");
    write(&root, &format!("mods/{STACED_PARTIAL}"), "in flight");

    let client = client(&temp);
    let manifest = manifest(&["mods/tweaks.jar"], &[("mods", true)]);
    let removed = reconcile(&client, &manifest).unwrap();

    assert_eq!(removed, 0);
    assert!(exists(&root, &format!("mods/{STACED_PARTIAL}")));
}

#[test]
fn a_non_strict_folder_is_never_touched() {
    let temp = tempdir();
    let root = temp.path().join("client");
    write(&root, "config/options.txt", "declared");
    write(&root, "config/foreign.toml", "left alone");

    let client = client(&temp);
    let manifest = manifest(&["config/options.txt"], &[("config", false)]);
    let removed = reconcile(&client, &manifest).unwrap();

    assert_eq!(removed, 0);
    assert!(exists(&root, "config/foreign.toml"));
}

#[test]
fn a_missing_strict_folder_is_not_an_error() {
    let temp = tempdir();
    let client = client(&temp);
    let manifest = manifest(&["mods/tweaks.jar"], &[("mods", true)]);

    let removed = reconcile(&client, &manifest).unwrap();

    assert_eq!(removed, 0);
}

#[test]
fn a_case_fold_collision_is_refused_before_anything_is_removed() {
    let temp = tempdir();
    let root = temp.path().join("client");
    write(&root, "mods/Core.jar", "declared");
    write(&root, "mods/core.jar", "collides once folded");
    write(&root, "mods/evil.jar", "foreign");

    let client = client(&temp);
    let manifest = manifest(&["mods/Core.jar"], &[("mods", true)]);
    let error = reconcile(&client, &manifest).unwrap_err();

    assert!(
        matches!(error, BuildError::Unreconcilable { .. }),
        "{error:?}"
    );
    assert!(exists(&root, "mods/evil.jar"));
    assert!(exists(&root, "mods/Core.jar"));
    assert!(exists(&root, "mods/core.jar"));
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_is_refused_and_never_followed() {
    let temp = tempdir();
    let root = temp.path().join("client");
    write(&root, "mods/tweaks.jar", "declared");
    write(&root, "mods/evil.jar", "foreign");
    let outside = temp.path().join("outside");
    write(&outside, "secret.txt", "outside the client directory");
    std::os::unix::fs::symlink(&outside, root.join("mods/link")).unwrap();

    let client = client(&temp);
    let manifest = manifest(&["mods/tweaks.jar"], &[("mods", true)]);
    let error = reconcile(&client, &manifest).unwrap_err();

    assert!(
        matches!(error, BuildError::Unreconcilable { .. }),
        "{error:?}"
    );
    assert!(exists(&root, "mods/link"));
    assert!(exists(&root, "mods/evil.jar"));
    assert!(exists(&outside, "secret.txt"));
}

fn tempdir() -> TempDir {
    tempfile::tempdir().unwrap()
}
