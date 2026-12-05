//! Интеграционные проверки локального протокола: реальные SQLite и файлы,
//! но без HTTP/запуска JVM. Каждый тест владеет отдельным временным корнем.
use super::{journal::PublishedFile, recovery, service::InstanceContentService, storage};
use crate::{
    bus::EventBus,
    data::{
        config::Config, db::Database, layout::LauncherPaths, registry::operation::OperationRegistry,
    },
    instance::content::store::{storage as objects, ObjectStore},
    instance::{model::InstanceId, service::InstanceService, settings::service::SettingsService},
    java::service::JavaService,
    modloader::model::{LoaderKind, LoaderSpec},
    utils::cancellation::Cancellation,
};
use std::sync::Arc;

#[path = "crash_tests.rs"]
mod crash_tests;

#[path = "admission_tests.rs"]
mod admission_tests;

#[path = "legacy_tests.rs"]
mod legacy_tests;

#[path = "installed_tests.rs"]
mod installed_tests;

#[async_std::test]
async fn different_launcher_roots_cannot_share_the_same_instances_resource() {
    let fixture = fixture().await;
    let first = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    let other = tempfile::tempdir().unwrap();
    let paths = Arc::new(
        LauncherPaths::resolve(&Config {
            root_override: Some(other.path().into()),
            dirs: crate::data::config::DirOverrides {
                instances: Some(fixture.paths.instances().clone()),
                ..Default::default()
            },
            ..Config::init()
        })
        .await
        .unwrap(),
    );
    assert!(InstanceContentService::new(
        fixture.db.clone(),
        paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone()
    )
    .await
    .is_err());
    drop(first);
    let second = InstanceContentService::new(
        fixture.db.clone(),
        paths,
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    drop(second);
    fixture.operations.tasks.shutdown().await;
}

#[cfg(unix)]
#[async_std::test]
async fn instance_root_aliases_share_the_lifetime_lock_across_distinct_launcher_roots() {
    let fixture = fixture().await;
    let first = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    let other = tempfile::tempdir().unwrap();
    let alias = other.path().join("alias");
    std::os::unix::fs::symlink(fixture.paths.instances(), &alias).unwrap();
    let paths = Arc::new(
        LauncherPaths::resolve(&Config {
            root_override: Some(other.path().into()),
            dirs: crate::data::config::DirOverrides {
                instances: Some(alias),
                ..Default::default()
            },
            ..Config::init()
        })
        .await
        .unwrap(),
    );
    assert!(InstanceContentService::new(
        fixture.db.clone(),
        paths,
        fixture.instances.clone(),
        None,
        fixture.operations.clone()
    )
    .await
    .is_err());
    drop(first);
    fixture.operations.tasks.shutdown().await;
}

struct Fixture {
    _directory: tempfile::TempDir,
    paths: Arc<LauncherPaths>,
    db: Arc<Database>,
    instances: Arc<InstanceService>,
    operations: Arc<OperationRegistry>,
    id: InstanceId,
    root: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    fixture_with_database(false).await
}

#[async_std::test]
async fn publication_reuses_the_binding_for_an_equivalent_historical_path() {
    use std::path::Path;
    let fixture = fixture().await;
    let (operation, files) = prepared(&fixture).await;
    storage::complete(&fixture.db, operation, fixture.id, &files)
        .await
        .unwrap();
    let saved = "mods/./mod.jar";
    sqlx::query("UPDATE instance_content SET relative_path=?, path_key=?")
        .bind(saved)
        .bind(crate::utils::files::path_key(Path::new(saved)))
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM instance_content")
        .fetch_all(&fixture.db.pool)
        .await
        .unwrap();
    let second = uuid::Uuid::new_v4();
    storage::prepare(&fixture.db, second, fixture.id, &files)
        .await
        .unwrap();
    storage::complete(&fixture.db, second, fixture.id, &files)
        .await
        .unwrap();
    let after: Vec<i64> = sqlx::query_scalar("SELECT id FROM instance_content")
        .fetch_all(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(after, ids);
}

#[cfg(any(windows, target_os = "macos"))]
#[async_std::test]
async fn category_binding_respects_actual_case_behavior_of_the_volume() {
    use std::{fs, path::Path};
    let fixture = fixture().await;
    let (operation, files) = prepared(&fixture).await;
    storage::complete(&fixture.db, operation, fixture.id, &files)
        .await
        .unwrap();
    fs::write(fixture.root.join("mods/mod.jar"), b"registered").unwrap();
    let alternate = Path::new("mods/MOD.jar");
    let same_entry = fixture.root.join(alternate).exists();
    if !same_entry {
        fs::write(fixture.root.join(alternate), b"separate").unwrap();
    }
    let directory = crate::utils::files::directory::Directory::open_child_of(&fixture.root, false)
        .unwrap()
        .unwrap();
    let result =
        storage::guard_binding_aliases(&fixture.db, fixture.id, &directory, alternate, None).await;
    assert_eq!(result.is_err(), same_entry);
}

async fn fixture_with_database(persistent: bool) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let paths = Arc::new(
        LauncherPaths::resolve(&Config {
            root_override: Some(directory.path().into()),
            ..Config::init()
        })
        .await
        .unwrap(),
    );
    let url = if persistent {
        format!("sqlite://{}", directory.path().join("crash.db").display())
    } else {
        "sqlite::memory:".into()
    };
    let db = Arc::new(Database::init(&url).await.unwrap());
    let bus = EventBus::new(64);
    let operations = Arc::new(OperationRegistry::new(bus.clone()));
    let java = Arc::new(JavaService::new(
        db.clone(),
        bus.clone(),
        paths.java_runtimes().clone(),
    ));
    let instances = Arc::new(InstanceService::new(
        db.clone(),
        Arc::new(SettingsService::new(db.clone())),
        java,
        operations.clone(),
        paths.clone(),
        Arc::new(crate::instance::launch::gate::AllowAllGate),
        bus,
    ));
    let record = instances
        .create_with_loader(
            "Fixture".into(),
            "1.21.1".into(),
            LoaderSpec {
                kind: LoaderKind::Fabric,
                version: Some("0.16.9".into()),
            },
            "https://example.invalid/unused".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    let root = paths.instances().join(&record.dir);
    std::fs::create_dir_all(root.join("mods")).unwrap();
    Fixture {
        _directory: directory,
        paths,
        db,
        instances,
        operations,
        id: record.id,
        root,
    }
}

async fn prepared(fixture: &Fixture) -> (uuid::Uuid, Vec<PublishedFile>) {
    let source = fixture.root.join("source.jar");
    std::fs::write(&source, b"verified bytes").unwrap();
    let store = ObjectStore::new(fixture.paths.root().join("content-store"));
    let object = store
        .import_file(&source, None, &Cancellation::default())
        .unwrap();
    let object_id = objects::register(&fixture.db, &object).await.unwrap();
    let files = vec![PublishedFile {
        name: "mod.jar".into(),
        sha256: object.digests.sha256,
        object_id,
        provider: super::model::Provider::Modrinth,
        project_id: "project".into(),
        release_id: "version".into(),
        placement: super::journal::Placement::Hardlink,
        dependencies: None,
    }];
    let id = uuid::Uuid::new_v4();
    storage::prepare(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();
    (id, files)
}

async fn cached_release(
    fixture: &Fixture,
) -> (
    Arc<ObjectStore>,
    super::store::StoredObject,
    super::install::PlannedRelease,
) {
    use super::{
        catalog::types::{CatalogRelease, DownloadFile},
        install::PlannedRelease,
        model::{ProjectKey, Provider, ReleaseKey},
    };
    let source = fixture.root.join("source.jar");
    std::fs::write(&source, b"cached mod").unwrap();
    let store = Arc::new(ObjectStore::new(fixture.paths.root().join("content-store")));
    let object = store
        .import_file(&source, None, &Cancellation::default())
        .unwrap();
    objects::register(&fixture.db, &object).await.unwrap();
    let release = PlannedRelease {
        adopt_existing: false,
        release: CatalogRelease {
            key: ReleaseKey {
                project: ProjectKey {
                    provider: Provider::Modrinth,
                    project_id: "cached-project".into(),
                },
                release_id: "cached-release".into(),
            },
            title: "Cached mod".into(),
            version_number: Some("1.0.0".into()),
            file: DownloadFile {
                file_name: "cached.jar".into(),
                url: "https://example.invalid/must-not-download.jar".into(),
                size_bytes: object.digests.size_bytes,
                sha1: Some(object.digests.sha1.clone()),
                sha512: Some(object.digests.sha512.clone()),
            },
            dependencies: vec![],
        },
    };
    (store, object, release)
}

fn content_staging_paths(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".sonata-content-")
        })
        .map(|entry| entry.path())
        .collect()
}

#[async_std::test]
async fn startup_keeps_live_content_staging_and_legacy_unknown_ownership() {
    let fixture = fixture().await;
    let stage = super::staging::ContentStaging::create(&fixture.root).unwrap();
    std::fs::write(stage.files().join("mod.jar"), b"active preparation").unwrap();
    let legacy = fixture.root.join(".sonata-content-legacy");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("mod.jar"), b"unknown preparation").unwrap();
    let _service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    assert_eq!(content_staging_paths(&fixture.root).len(), 2);
    assert_eq!(
        std::fs::read(stage.files().join("mod.jar")).unwrap(),
        b"active preparation"
    );
    assert_eq!(
        std::fs::read(legacy.join("mod.jar")).unwrap(),
        b"unknown preparation"
    );
}

#[async_std::test]
async fn cache_selection_leases_bytes_before_verification_and_blocks_admission() {
    let fixture = fixture().await;
    let (store, object, _) = cached_release(&fixture).await;
    let operation = uuid::Uuid::new_v4();
    storage::begin_preparation(
        &fixture.db,
        operation,
        fixture.id,
        &store.root_key().unwrap(),
    )
    .await
    .unwrap();
    assert!(storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert!(fixture.instances.unregister(fixture.id).await.is_err());
    assert!(storage::pending(&fixture.db, None)
        .await
        .unwrap()
        .is_empty());

    let found = objects::cached_hash(
        &fixture.db,
        Some(&object.digests.sha1),
        Some(&object.digests.sha512),
        object.digests.size_bytes,
        operation,
    )
    .await
    .unwrap();
    assert_eq!(found.as_deref(), Some(object.digests.sha256.as_str()));
    let leased = storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap();
    assert_eq!(leased.len(), 1);
    let object_id = *leased.keys().next().unwrap();
    assert!(sqlx::query("DELETE FROM content_objects WHERE id=?")
        .bind(object_id)
        .execute(&fixture.db.pool)
        .await
        .is_err());

    storage::discard_preparation(&fixture.db, operation)
        .await
        .unwrap();
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
    assert!(!storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert_eq!(std::fs::read(object.path).unwrap(), b"cached mod");
}

#[async_std::test]
async fn leased_registration_rolls_back_without_a_preparing_owner() {
    let fixture = fixture().await;
    let (store, object, _) = cached_release(&fixture).await;
    let operation = uuid::Uuid::new_v4();
    sqlx::query("DELETE FROM content_objects")
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    assert!(
        objects::register_leased(&fixture.db, &object.digests, true, operation)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM content_objects")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);

    storage::begin_preparation(
        &fixture.db,
        operation,
        fixture.id,
        &store.root_key().unwrap(),
    )
    .await
    .unwrap();
    let id = objects::register_leased(&fixture.db, &object.digests, false, operation)
        .await
        .unwrap();
    assert_eq!(
        storage::leased_objects(&fixture.db, operation)
            .await
            .unwrap()
            .get(&id),
        Some(&object.digests.sha256)
    );
    storage::prepare(&fixture.db, operation, fixture.id, &[])
        .await
        .unwrap();
    assert!(
        objects::register_leased(&fixture.db, &object.digests, true, operation)
            .await
            .is_err()
    );
    let state: String = sqlx::query_scalar("SELECT store_state FROM content_objects WHERE id=?")
        .bind(id)
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(state, "external");
}

#[async_std::test]
async fn cancellation_after_staging_releases_preparation_without_publishing() {
    let fixture = fixture().await;
    let (store, object, release) = cached_release(&fixture).await;
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let cancel = Cancellation::default();
    let result = super::install::execute(
        fixture.db.clone(),
        store.clone(),
        fixture.id,
        &fixture.root,
        operation,
        &[release],
        &signature,
        &cancel,
        |_, publishing| {
            assert!(!publishing);
            assert!(store.try_maintenance().is_err());
            cancel.cancel();
        },
    )
    .await;
    assert!(result.is_err());
    assert!(!fixture.root.join("mods/cached.jar").exists());
    assert_eq!(std::fs::read(object.path).unwrap(), b"cached mod");
    assert!(content_staging_paths(&fixture.root).is_empty());
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
    assert!(!storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert!(store.try_maintenance().is_ok());
}

#[async_std::test]
async fn failed_cache_verification_discards_only_preparation() {
    let fixture = fixture().await;
    let (store, object, release) = cached_release(&fixture).await;
    std::fs::write(object.path, b"corrupt").unwrap();
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    assert!(super::install::execute(
        fixture.db.clone(),
        store.clone(),
        fixture.id,
        &fixture.root,
        operation,
        &[release],
        &signature,
        &Default::default(),
        |_, _| {}
    )
    .await
    .is_err());
    assert!(!fixture.root.join("mods/cached.jar").exists());
    assert!(content_staging_paths(&fixture.root).is_empty());
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
    assert!(!storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert!(store.try_maintenance().is_ok());
}

#[async_std::test]
async fn failed_publication_preserves_journal_and_leases_for_recovery() {
    let fixture = fixture().await;
    let (store, _, release) = cached_release(&fixture).await;
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let target = fixture.root.join("mods/cached.jar");
    assert!(super::install::execute(
        fixture.db.clone(),
        store.clone(),
        fixture.id,
        &fixture.root,
        operation,
        &[release],
        &signature,
        &Default::default(),
        |_, publishing| {
            if publishing {
                std::fs::write(&target, b"user file").unwrap();
            }
        }
    )
    .await
    .is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"user file");
    assert!(content_staging_paths(&fixture.root).is_empty());
    assert_eq!(
        storage::leased_objects(&fixture.db, operation)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(storage::pending(&fixture.db, None).await.unwrap().len(), 1);
    // The journal/leases remain roots even though operation admission is released.
    assert!(store.try_maintenance().is_ok());
    storage::discard_preparation(&fixture.db, operation)
        .await
        .unwrap();
    assert!(storage::has_pending(&fixture.db, fixture.id).await.unwrap());

    std::fs::rename(&target, fixture.root.join("preserved.jar")).unwrap();
    assert!(recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None
    )
    .await
    .unwrap()
    .is_empty());
    assert_eq!(std::fs::read(target).unwrap(), b"cached mod");
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
}

#[async_std::test]
async fn cancellation_after_publication_intent_does_not_interrupt_commit() {
    let fixture = fixture().await;
    let (store, _, release) = cached_release(&fixture).await;
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let cancel = Cancellation::default();
    super::install::execute(
        fixture.db.clone(),
        store,
        fixture.id,
        &fixture.root,
        operation,
        &[release],
        &signature,
        &cancel,
        |_, publishing| {
            if publishing {
                cancel.cancel();
            }
        },
    )
    .await
    .unwrap();
    assert!(storage::operation_completed(&fixture.db, operation)
        .await
        .unwrap());
    assert_eq!(
        std::fs::read(fixture.root.join("mods/cached.jar")).unwrap(),
        b"cached mod"
    );
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
}

#[async_std::test]
async fn panic_leaves_preparation_leased_until_startup_with_the_matching_root_lock() {
    use futures::FutureExt;
    let fixture = fixture().await;
    let (store, _, release) = cached_release(&fixture).await;
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let releases = [release];
    let cancel = Cancellation::default();
    let future = super::install::execute(
        fixture.db.clone(),
        store,
        fixture.id,
        &fixture.root,
        operation,
        &releases,
        &signature,
        &cancel,
        |_, _| panic!("simulated worker crash"),
    );
    assert!(std::panic::AssertUnwindSafe(future)
        .catch_unwind()
        .await
        .is_err());
    assert_eq!(
        storage::leased_objects(&fixture.db, operation)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(!fixture.root.join("mods/cached.jar").exists());

    let other_store = ObjectStore::new(fixture.root.join("other-store"));
    let other_operation = uuid::Uuid::new_v4();
    storage::begin_preparation(
        &fixture.db,
        other_operation,
        fixture.id,
        &other_store.root_key().unwrap(),
    )
    .await
    .unwrap();
    let _service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    assert!(storage::leased_objects(&fixture.db, operation)
        .await
        .unwrap()
        .is_empty());
    // A different store could still have a live worker; its preparation remains.
    let operations: Vec<String> =
        sqlx::query_scalar("SELECT id FROM content_operations WHERE state='preparing'")
            .fetch_all(&fixture.db.pool)
            .await
            .unwrap();
    assert_eq!(operations, [other_operation.to_string()]);
}

#[async_std::test]
async fn mutation_lease_prevents_launch_and_loader_install() {
    let fixture = fixture().await;
    let lease = fixture
        .instances
        .activity()
        .reserve_content_change(fixture.id)
        .unwrap();
    assert!(
        matches!(fixture.instances.launch(fixture.id).await, Err(crate::instance::error::InstanceError::Busy(id)) if id == fixture.id)
    );
    assert!(
        matches!(fixture.instances.install(fixture.id).await, Err(crate::instance::error::InstanceError::Busy(id)) if id == fixture.id)
    );
    assert!(fixture
        .instances
        .activity()
        .reserve_content_change(fixture.id)
        .is_err());
    drop(lease);
    assert!(fixture
        .instances
        .activity()
        .reserve_content_change(fixture.id)
        .is_ok());
}

#[async_std::test]
async fn unfinished_publication_blocks_launch_and_install_until_recovery() {
    let fixture = fixture().await;
    let (operation, files) = prepared(&fixture).await;
    sqlx::query("UPDATE content_operations SET recovery_json=? WHERE id=?")
        .bind(serde_json::to_string(&files).unwrap())
        .bind(operation.to_string())
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    assert!(storage::ensure_no_pending(&fixture.db, fixture.id)
        .await
        .is_err());
    use crate::instance::error::InstanceError;
    assert!(matches!(
        fixture.instances.launch(fixture.id).await,
        Err(InstanceError::ContentRecoveryPending(id)) if id == fixture.id
    ));
    assert!(matches!(
        fixture.instances.install(fixture.id).await,
        Err(InstanceError::ContentRecoveryPending(id)) if id == fixture.id
    ));
    assert!(matches!(
        fixture.instances.unregister(fixture.id).await,
        Err(InstanceError::ContentRecoveryPending(id)) if id == fixture.id
    ));
    recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(fixture.root.join("mods/mod.jar")).unwrap(),
        b"verified bytes"
    );
    assert!(storage::operation_completed(&fixture.db, operation)
        .await
        .unwrap());
    storage::ensure_no_pending(&fixture.db, fixture.id)
        .await
        .unwrap();
    // Повторный запуск recovery ничего не дублирует.
    recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None,
    )
    .await
    .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let placement: String = sqlx::query_scalar("SELECT placement FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(placement, "copy");

    let store = super::store::ObjectStore::new(fixture.paths.root().join("content-store"));
    let object_path = store.path_for(&files[0].sha256).unwrap();
    std::fs::write(fixture.root.join("mods/mod.jar"), b"modified locally").unwrap();
    assert_eq!(std::fs::read(object_path).unwrap(), b"verified bytes");

    storage::clear_completed(&fixture.db, Some(operation))
        .await
        .unwrap();
    // История успешно законченной операции не должна навсегда запрещать
    // удаление экземпляра внешним lifecycle-сервисом.
    fixture.instances.unregister(fixture.id).await.unwrap();
    assert!(fixture.root.join("mods/mod.jar").is_file());
}

#[async_std::test]
async fn recovery_never_overwrites_a_changed_user_file() {
    let fixture = fixture().await;
    prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"user changes").unwrap();
    let failures = recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        failures.as_slice(),
        [failure] if matches!(&failure.error, super::error::ContentError::RecoveryConflict { name } if name == "mod.jar")
    ));
    assert_eq!(std::fs::read(target).unwrap(), b"user changes");
    assert!(storage::ensure_no_pending(&fixture.db, fixture.id)
        .await
        .is_err());
}

#[async_std::test]
async fn second_service_cannot_use_the_same_launcher_root() {
    let fixture = fixture().await;
    let first = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    assert!(InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone()
    )
    .await
    .is_err());
    drop(first);
    assert!(InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone()
    )
    .await
    .is_ok());
}

#[test]
fn transfer_and_filesystem_steps_observe_the_same_cancellation_flag() {
    let token = crate::utils::download::transfer::Cancel::default();
    let file_token = token.clone();
    token.cancel();
    assert!(file_token.check().is_err());
}

#[async_std::test]
async fn unreadable_journal_does_not_prevent_other_instances_from_recovering() {
    let fixture = fixture().await;
    let (broken, files) = prepared(&fixture).await;
    let other = fixture
        .instances
        .create(
            "Other".into(),
            "1.21.1".into(),
            "https://example.invalid/unused".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    let update = "UPDATE content_operations SET recovery_json=? WHERE id=?";
    sqlx::query(update)
        .bind(r#"{"version":42,"files":{"future":"format"}}"#)
        .bind(broken.to_string())
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    let valid = uuid::Uuid::new_v4();
    storage::prepare(&fixture.db, valid, other.id, &files)
        .await
        .unwrap();

    let failures = recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].operation, broken.to_string());
    assert!(matches!(
        failures[0].error,
        super::error::ContentError::UnsupportedJournalVersion(42)
    ));
    assert!(storage::operation_completed(&fixture.db, valid)
        .await
        .unwrap());
    assert!(storage::has_pending(&fixture.db, fixture.id).await.unwrap());

    let valid_again = uuid::Uuid::new_v4();
    sqlx::query("DELETE FROM instance_content WHERE instance_id=?")
        .bind(other.id.get())
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    storage::prepare(&fixture.db, valid_again, other.id, &files)
        .await
        .unwrap();
    sqlx::query(update)
        .bind("{")
        .bind(broken.to_string())
        .execute(&fixture.db.pool)
        .await
        .unwrap();
    let failures = recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        Some(other.id),
    )
    .await
    .unwrap();
    assert!(failures.is_empty());
    assert!(storage::operation_completed(&fixture.db, valid_again)
        .await
        .unwrap());
    let placement: String =
        sqlx::query_scalar("SELECT placement FROM instance_content WHERE instance_id=?")
            .bind(other.id.get())
            .fetch_one(&fixture.db.pool)
            .await
            .unwrap();
    assert_eq!(placement, "external");
}

#[async_std::test]
async fn user_can_retry_recovery_after_resolving_a_conflict() {
    let fixture = fixture().await;
    let (id, _) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"user changes").unwrap();

    let service = Arc::new(
        InstanceContentService::new(
            fixture.db.clone(),
            fixture.paths.clone(),
            fixture.instances.clone(),
            None,
            fixture.operations.clone(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        service.pending_recovery(fixture.id).await.unwrap(),
        [id.to_string()]
    );
    assert!(matches!(
        service.retry_recovery(fixture.id).await,
        Err(super::error::ContentError::RecoveryConflict { .. })
    ));
    assert_eq!(std::fs::read(&target).unwrap(), b"user changes");

    std::fs::rename(&target, fixture.root.join("preserved.jar")).unwrap();
    service.retry_recovery(fixture.id).await.unwrap();
    assert!(service
        .pending_recovery(fixture.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(std::fs::read(target).unwrap(), b"verified bytes");
}

#[async_std::test]
async fn recovery_refuses_replacement_after_verifying_published_bytes() {
    use super::install::checkpoints::Pause;

    let fixture = fixture_with_database(true).await;
    let (id, _) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    let original = fixture.root.join("original.jar");
    std::fs::write(&target, b"unresolved conflict").unwrap();

    let service = Arc::new(
        InstanceContentService::new(
            fixture.db.clone(),
            fixture.paths.clone(),
            fixture.instances.clone(),
            None,
            fixture.operations.clone(),
        )
        .await
        .unwrap(),
    );
    std::fs::write(&target, b"verified bytes").unwrap();
    let mut pause = Pause::new(id, "recovering");
    let replace_entry = async {
        pause.entered().await;
        std::fs::rename(&target, &original).unwrap();
        std::fs::write(&target, b"replacement bytes").unwrap();
        pause.resume();
    };
    let (result, ()) = futures::join!(service.retry_recovery(fixture.id), replace_entry);
    assert!(result.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"replacement bytes");
    assert_eq!(std::fs::read(&original).unwrap(), b"verified bytes");
    assert_eq!(
        service.pending_recovery(fixture.id).await.unwrap(),
        [id.to_string()]
    );
    assert_eq!(
        storage::leased_objects(&fixture.db, id)
            .await
            .unwrap()
            .len(),
        1
    );
    let bindings: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(bindings, 0);

    std::fs::rename(&target, fixture.root.join("replacement.jar")).unwrap();
    std::fs::rename(&original, &target).unwrap();
    service.retry_recovery(fixture.id).await.unwrap();
    assert!(service
        .pending_recovery(fixture.id)
        .await
        .unwrap()
        .is_empty());
    assert!(storage::leased_objects(&fixture.db, id)
        .await
        .unwrap()
        .is_empty());
    let binding: String = sqlx::query_scalar("SELECT placement FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(binding, "external");
    assert_eq!(std::fs::read(&target).unwrap(), b"verified bytes");
    assert_eq!(
        std::fs::read(fixture.root.join("replacement.jar")).unwrap(),
        b"replacement bytes"
    );
}

#[async_std::test]
async fn journal_with_mismatched_object_is_rejected_before_publication() {
    let fixture = fixture().await;
    let (id, mut files) = prepared(&fixture).await;
    files[0].object_id += 1;
    sqlx::query("UPDATE content_operations SET recovery_json=? WHERE id=?")
        .bind(super::journal::encode(&files).unwrap())
        .bind(id.to_string())
        .execute(&fixture.db.pool)
        .await
        .unwrap();

    let failures = recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].operation, id.to_string());
    assert!(!fixture.root.join("mods/mod.jar").exists());
    assert!(storage::has_pending(&fixture.db, fixture.id).await.unwrap());
}

#[async_std::test]
async fn startup_detaches_registered_legacy_links_without_changing_bytes() {
    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let store = ObjectStore::new(fixture.paths.root().join("content-store"));
    let object = store.path_for(&files[0].sha256).unwrap();
    let target = fixture.root.join("mods/mod.jar");
    std::fs::hard_link(&object, &target).unwrap();
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();

    let _service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"verified bytes");
    std::fs::write(&target, b"local changes").unwrap();
    assert_eq!(std::fs::read(&object).unwrap(), b"verified bytes");
    let placement: String = sqlx::query_scalar("SELECT placement FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(placement, "copy");
}

#[async_std::test]
async fn abandoning_conflict_keeps_files_and_releases_only_the_selected_operation() {
    let fixture = fixture().await;
    let (id, _) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"local changes").unwrap();
    let service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();

    assert!(service
        .abandon_recovery(999.into(), &id.to_string())
        .await
        .is_err());
    assert!(storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    let busy = fixture
        .instances
        .activity()
        .reserve_content_change(fixture.id)
        .unwrap();
    assert!(service
        .abandon_recovery(fixture.id, &id.to_string())
        .await
        .is_err());
    drop(busy);
    service
        .abandon_recovery(fixture.id, &id.to_string())
        .await
        .unwrap();
    assert!(!storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert_eq!(std::fs::read(target).unwrap(), b"local changes");
    let leases: i64 =
        sqlx::query_scalar("SELECT count(*) FROM content_object_leases WHERE operation_id=?")
            .bind(id.to_string())
            .fetch_one(&fixture.db.pool)
            .await
            .unwrap();
    assert_eq!(leases, 0);
}

#[async_std::test]
async fn abandoned_caller_keeps_abandon_commit_owned_and_shutdown_waits() {
    let fixture = fixture_with_database(true).await;
    let (id, _) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"local changes").unwrap();
    let service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();
    // Block the durable journal delete while the caller disappears.
    let mut lock = fixture.db.pool.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let operation = id.to_string();
    let mut caller = Box::pin(service.abandon_recovery(fixture.id, &operation));
    assert!(futures::poll!(caller.as_mut()).is_pending());
    drop(caller);
    assert!(fixture
        .instances
        .activity()
        .reserve_content_change(fixture.id)
        .is_err());
    let mut shutdown = Box::pin(fixture.operations.tasks.shutdown());
    assert!(futures::poll!(shutdown.as_mut()).is_pending());
    sqlx::query("ROLLBACK").execute(&mut *lock).await.unwrap();
    drop(lock);
    shutdown.await;
    assert!(!storage::has_pending(&fixture.db, fixture.id).await.unwrap());
    assert_eq!(std::fs::read(target).unwrap(), b"local changes");
    assert!(matches!(
        service.abandon_recovery(fixture.id, &operation).await,
        Err(super::error::ContentError::Task(
            crate::operations::TaskError::ShuttingDown
        ))
    ));
}

#[async_std::test]
async fn database_enforces_publication_journal_state_transitions() {
    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let id_string = id.to_string();
    let update = "UPDATE content_operations SET state=? WHERE id=?";
    assert!(sqlx::query(update)
        .bind("unknown")
        .bind(&id_string)
        .execute(&fixture.db.pool)
        .await
        .is_err());
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();
    assert!(sqlx::query(update)
        .bind("publishing")
        .bind(&id_string)
        .execute(&fixture.db.pool)
        .await
        .is_err());
    assert!(storage::operation_completed(&fixture.db, id).await.unwrap());
}

#[async_std::test]
async fn preparation_can_only_publish_once_for_the_original_instance() {
    let fixture = fixture().await;
    let other = fixture
        .instances
        .create(
            "Other".into(),
            "1.21.1".into(),
            "https://example.invalid/unused".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let store = ObjectStore::new(fixture.paths.root().join("content-store"));
    storage::begin_preparation(
        &fixture.db,
        operation,
        fixture.id,
        &store.root_key().unwrap(),
    )
    .await
    .unwrap();
    assert!(storage::prepare(&fixture.db, operation, other.id, &[])
        .await
        .is_err());
    assert!(storage::complete(&fixture.db, operation, fixture.id, &[])
        .await
        .is_err());
    storage::prepare(&fixture.db, operation, fixture.id, &[])
        .await
        .unwrap();
    assert!(storage::prepare(&fixture.db, operation, fixture.id, &[])
        .await
        .is_err());
    storage::complete(&fixture.db, operation, fixture.id, &[])
        .await
        .unwrap();
    assert!(storage::prepare(&fixture.db, operation, fixture.id, &[])
        .await
        .is_err());
}

#[async_std::test]
async fn removed_registered_mod_does_not_block_publication_at_the_same_path() {
    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"verified bytes").unwrap();
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();

    let project = super::model::ProjectKey {
        provider: super::model::Provider::Modrinth,
        project_id: files[0].project_id.clone(),
    };
    let registered = storage::registered_mods(&fixture.db, fixture.id)
        .await
        .unwrap();
    let present = super::inventory::snapshot(fixture.root.clone())
        .await
        .unwrap();
    assert_eq!(registered[0].project(), project);
    assert!(storage::verified_paths(&registered, &present)[0].is_some());
    std::fs::remove_file(&target).unwrap();
    let missing = super::inventory::snapshot(fixture.root.clone())
        .await
        .unwrap();
    assert!(storage::verified_paths(&registered, &missing)[0].is_none());

    let replacement = uuid::Uuid::new_v4();
    storage::prepare(&fixture.db, replacement, fixture.id, &files)
        .await
        .unwrap();
    assert!(recovery::recover(
        &fixture.db,
        &fixture.paths,
        &fixture.instances.get_registry(),
        None
    )
    .await
    .unwrap()
    .is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), b"verified bytes");
    assert!(storage::operation_completed(&fixture.db, replacement)
        .await
        .unwrap());
}

#[async_std::test]
async fn snapshot_detects_changed_bytes_even_with_the_same_size_and_modified_time() {
    let fixture = fixture().await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"aaaa").unwrap();
    let modified = std::fs::metadata(&target).unwrap().modified().unwrap();
    let before = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();

    std::fs::write(&target, b"bbbb").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&target)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&target).unwrap().modified().unwrap(),
        modified
    );
    let after = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    assert_ne!(before, after);
}

#[async_std::test]
async fn adoption_records_verified_local_mod_without_downloading_or_replacing_it() {
    use super::{
        catalog::types::{CatalogRelease, DownloadFile},
        install::PlannedRelease,
        model::{ProjectKey, Provider, ReleaseKey},
    };
    let fixture = fixture().await;
    let bytes = b"local mod";
    let target = fixture.root.join("mods/local.jar");
    std::fs::write(&target, bytes).unwrap();
    let signature = super::inventory::signature(fixture.root.clone())
        .await
        .unwrap();
    let (hashes, stamp) =
        crate::utils::files::digest::digest_file(&target, &Cancellation::default(), |_| {})
            .unwrap();
    let operation = uuid::Uuid::new_v4();
    let store = Arc::new(ObjectStore::new(fixture.paths.root().join("content-store")));
    super::install::execute(
        fixture.db.clone(),
        store.clone(),
        fixture.id,
        &fixture.root,
        operation,
        &[PlannedRelease {
            adopt_existing: true,
            release: CatalogRelease {
                key: ReleaseKey {
                    project: ProjectKey {
                        provider: Provider::Modrinth,
                        project_id: "project".into(),
                    },
                    release_id: "version".into(),
                },
                title: "Local mod".into(),
                version_number: Some("1.0.0".into()),
                file: DownloadFile {
                    file_name: "local.jar".into(),
                    url: "https://example.invalid/unreachable.jar".into(),
                    size_bytes: hashes.size_bytes,
                    sha1: Some(hashes.sha1),
                    sha512: Some(hashes.sha512),
                },
                dependencies: vec![],
            },
        }],
        &signature,
        &Default::default(),
        |_, _| {},
    )
    .await
    .unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    let after =
        crate::utils::files::digest::FileStamp::from_metadata(&std::fs::metadata(&target).unwrap());
    assert_eq!(stamp, after);
    assert!(!store.path_for(&hashes.sha256).unwrap().exists());
    let row: (String, String, String) = sqlx::query_as(
        "SELECT i.placement, p.release_id, p.match_evidence FROM instance_content i
         JOIN content_provider_files p ON p.id=i.preferred_provider_file_id WHERE i.instance_id=?",
    )
    .bind(fixture.id.get())
    .fetch_one(&fixture.db.pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        ("external".into(), "version".into(), "verified_hash".into())
    );
}

#[async_std::test]
async fn migration_detaches_a_modified_link_and_clears_stale_provenance() {
    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let store = ObjectStore::new(fixture.paths.root().join("content-store"));
    let object = store.path_for(&files[0].sha256).unwrap();
    let target = fixture.root.join("mods/mod.jar");
    std::fs::hard_link(&object, &target).unwrap();
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();
    std::fs::write(&target, b"modified").unwrap();
    let _service = InstanceContentService::new(
        fixture.db.clone(),
        fixture.paths.clone(),
        fixture.instances.clone(),
        None,
        fixture.operations.clone(),
    )
    .await
    .unwrap();

    let row: (String, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT placement, object_id, preferred_provider_file_id FROM instance_content",
    )
    .fetch_one(&fixture.db.pool)
    .await
    .unwrap();
    assert_eq!(row, ("external".into(), None, None));
    assert_eq!(std::fs::read(&target).unwrap(), b"modified");
    std::fs::write(&target, b"another change").unwrap();
    assert_eq!(std::fs::read(object).unwrap(), b"modified");
}

#[async_std::test]
async fn reconcile_tracks_disabled_renames_and_marks_a_removed_file_missing() {
    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"verified bytes").unwrap();
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();
    let disabled = fixture.root.join("mods/moved.jar.disabled");
    std::fs::rename(target, &disabled).unwrap();
    let snapshot = super::inventory::snapshot(fixture.root.clone())
        .await
        .unwrap();
    storage::reconcile_registered_mods(&fixture.db, fixture.id, &snapshot)
        .await
        .unwrap();

    let row: (String, bool, String) =
        sqlx::query_as("SELECT relative_path, mod_enabled, presence FROM instance_content")
            .fetch_one(&fixture.db.pool)
            .await
            .unwrap();
    assert_eq!(
        std::path::Path::new(&row.0),
        std::path::Path::new("mods").join("moved.jar.disabled")
    );
    assert!(!row.1);
    assert_eq!(row.2, "present");

    std::fs::remove_file(disabled).unwrap();
    let snapshot = super::inventory::snapshot(fixture.root.clone())
        .await
        .unwrap();
    storage::reconcile_registered_mods(&fixture.db, fixture.id, &snapshot)
        .await
        .unwrap();
    let presence: String = sqlx::query_scalar("SELECT presence FROM instance_content")
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(presence, "missing");
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[async_std::test]
async fn registered_mods_are_reconciled_before_launch_and_on_filesystem_notifications() {
    use std::time::Duration;

    let fixture = fixture().await;
    let (id, files) = prepared(&fixture).await;
    let target = fixture.root.join("mods/mod.jar");
    std::fs::write(&target, b"verified bytes").unwrap();
    storage::complete(&fixture.db, id, fixture.id, &files)
        .await
        .unwrap();

    let activity = fixture.instances.activity();
    let index = fixture.instances.mod_index();
    let _launch = activity.reserve_launch(fixture.id).unwrap();
    // No watcher is active yet. The launch gate still detects a removed mod.
    std::fs::remove_file(&target).unwrap();
    index
        .before_launch(&fixture.db, &activity, fixture.id, fixture.root.clone())
        .await
        .unwrap();
    let query = "SELECT presence FROM instance_content";
    let status: String = sqlx::query_scalar(query)
        .fetch_one(&fixture.db.pool)
        .await
        .unwrap();
    assert_eq!(status, "missing");
    drop(_launch);

    // The background index updates SQLite from a native notification.
    std::fs::write(&target, b"verified bytes").unwrap();
    async_std::future::timeout(Duration::from_secs(5), async {
        loop {
            let presence: String = sqlx::query_scalar(query)
                .fetch_one(&fixture.db.pool)
                .await
                .unwrap();
            if presence == "present" {
                break;
            }
            async_std::task::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[async_std::test]
async fn scan_projection_reports_a_checked_path_only_when_the_instance_directory_exists() {
    let fixture = fixture().await;
    let record = fixture
        .instances
        .get_registry()
        .get(fixture.id)
        .await
        .unwrap();
    assert!(record.to_scan_msg().data.integrity.instance_path.is_none());
    let scan = crate::instance::scan::inspect(&record, &fixture.paths).await;
    assert_eq!(
        scan.data.integrity.instance_path.as_deref(),
        fixture.root.to_str()
    );

    std::fs::remove_dir(fixture.root.join("mods")).unwrap();
    std::fs::remove_dir(&fixture.root).unwrap();
    let scan = crate::instance::scan::inspect(&record, &fixture.paths).await;
    assert!(scan.data.integrity.instance_path.is_none());
}

#[cfg(unix)]
#[async_std::test]
async fn held_layout_recovery_refuses_a_replaced_content_store() {
    let f = fixture_with_database(true).await;
    let service = Arc::new(
        InstanceContentService::new(
            f.db.clone(),
            f.paths.clone(),
            f.instances.clone(),
            None,
            f.operations.clone(),
        )
        .await
        .unwrap(),
    );
    let (operation, _) = prepared(&f).await;
    let store = f.paths.root().join("content-store");
    let original = f.paths.root().join("original-content-store");
    let replacement = f.paths.root().join("replacement-store");
    std::fs::rename(&store, &original).unwrap();
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join("keep"), b"replacement").unwrap();

    assert!(service.retry_recovery(f.id).await.is_err());
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 1);
    assert_eq!(
        service.pending_recovery(f.id).await.unwrap(),
        [operation.to_string()]
    );
    assert_eq!(
        storage::leased_objects(&f.db, operation)
            .await
            .unwrap()
            .len(),
        1
    );

    std::fs::rename(&store, &replacement).unwrap();
    std::fs::rename(&original, &store).unwrap();
    service.retry_recovery(f.id).await.unwrap();
    assert_eq!(
        std::fs::read(f.root.join("mods/mod.jar")).unwrap(),
        b"verified bytes"
    );
    assert_eq!(
        std::fs::read(replacement.join("keep")).unwrap(),
        b"replacement"
    );
    assert!(service.pending_recovery(f.id).await.unwrap().is_empty());
}

#[async_std::test]
async fn reconcile_preserves_the_binding_when_verified_relocation_changes() {
    let f = fixture_with_database(true).await;
    let (id, files) = prepared(&f).await;
    let target = f.root.join("mods/moved.jar");
    let saved = f.root.join("saved.jar");
    std::fs::write(&target, b"verified bytes").unwrap();
    storage::complete(&f.db, id, f.id, &files).await.unwrap();
    let before: (String, bool, String) =
        sqlx::query_as("SELECT relative_path, mod_enabled, presence FROM instance_content")
            .fetch_one(&f.db.pool)
            .await
            .unwrap();
    let snapshot = super::inventory::snapshot(f.root.clone()).await.unwrap();

    std::fs::rename(&target, &saved).unwrap();
    std::fs::write(&target, b"replacement").unwrap();
    assert!(storage::reconcile_registered_mods(&f.db, f.id, &snapshot)
        .await
        .is_err());
    let after: (String, bool, String) =
        sqlx::query_as("SELECT relative_path, mod_enabled, presence FROM instance_content")
            .fetch_one(&f.db.pool)
            .await
            .unwrap();
    assert_eq!(after, before);
    assert_eq!(std::fs::read(&target).unwrap(), b"replacement");
    assert_eq!(std::fs::read(&saved).unwrap(), b"verified bytes");

    std::fs::rename(&target, f.root.join("replacement.jar")).unwrap();
    std::fs::rename(&saved, &target).unwrap();
    let fresh = super::inventory::snapshot(f.root.clone()).await.unwrap();
    storage::reconcile_registered_mods(&f.db, f.id, &fresh)
        .await
        .unwrap();
    let relative: String = sqlx::query_scalar("SELECT relative_path FROM instance_content")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(
        std::path::Path::new(&relative),
        std::path::Path::new("mods/moved.jar")
    );
}

#[async_std::test]
async fn plan_preview_exposes_dependency_graph_edges_and_live_cas_reuse_metrics() {
    use super::{
        catalog::{
            types::{CatalogRelease, Compatibility, DownloadFile, ProjectMetadata},
            RequestBudget,
        },
        model::{Dependency, DependencyKind, ProjectKey, Provider, ReleaseKey},
        resolve::catalog_plan::ReleaseCatalog,
    };
    use std::collections::HashMap;

    struct GraphCasCatalog {
        cached_sha1: String,
        cached_size: u64,
    }

    impl ReleaseCatalog for GraphCasCatalog {
        async fn choices(
            &self,
            project: &ProjectKey,
            _exact: Option<&str>,
            _compatibility: &Compatibility,
            _budget: &RequestBudget,
        ) -> super::error::Result<Vec<CatalogRelease>> {
            match project.project_id.as_str() {
                "cannon" => Ok(vec![CatalogRelease {
                    key: ReleaseKey {
                        project: project.clone(),
                        release_id: "rel-cannon".into(),
                    },
                    title: "Create: Big Cannons 1.2.0".into(),
                    version_number: Some("1.2.0".into()),
                    file: DownloadFile {
                        file_name: "cannon.jar".into(),
                        url: "https://example.invalid/cannon.jar".into(),
                        size_bytes: 500,
                        sha1: Some("a".repeat(40)),
                        sha512: None,
                    },
                    dependencies: vec![Dependency {
                        project: ProjectKey {
                            provider: Provider::Modrinth,
                            project_id: "create-lib".into(),
                        },
                        exact_release: None,
                        kind: DependencyKind::Required,
                    }],
                }]),
                "create-lib" => Ok(vec![CatalogRelease {
                    key: ReleaseKey {
                        project: project.clone(),
                        release_id: "rel-lib".into(),
                    },
                    title: "Create Lib".into(),
                    version_number: Some("0.5.1".into()),
                    file: DownloadFile {
                        file_name: "create-lib.jar".into(),
                        url: "https://example.invalid/create-lib.jar".into(),
                        size_bytes: self.cached_size,
                        sha1: Some(self.cached_sha1.clone()),
                        sha512: None,
                    },
                    dependencies: vec![],
                }]),
                _ => Err(super::error::ContentError::Http(404)),
            }
        }

        async fn project_metadata(
            &self,
            projects: &[ProjectKey],
            _budget: &RequestBudget,
        ) -> super::error::Result<HashMap<ProjectKey, ProjectMetadata>> {
            let mut map = HashMap::new();
            for p in projects {
                map.insert(
                    p.clone(),
                    ProjectMetadata {
                        key: p.clone(),
                        title: format!("Title:{}", p.project_id),
                        summary: format!("Summary:{}", p.project_id),
                        author: "AuthorX".into(),
                        icon_url: Some("https://cdn.modrinth.com/icon.png".into()),
                    },
                );
            }
            Ok(map)
        }
    }

    let f = fixture().await;
    let service = Arc::new(
        InstanceContentService::new(
            f.db.clone(),
            f.paths.clone(),
            f.instances.clone(),
            None,
            f.operations.clone(),
        )
        .await
        .unwrap(),
    );

    // Pre-populate CAS with create-lib bytes and simulate 1 shared instance placement.
    let lib_source = f.root.join("seed-lib.jar");
    std::fs::write(&lib_source, b"shared-cas-library-bytes").unwrap();
    let store = ObjectStore::new(f.paths.root().join("content-store"));
    let stored = store
        .import_file(&lib_source, None, &Cancellation::default())
        .unwrap();
    let object_id = objects::register(&f.db, &stored).await.unwrap();
    let other_instance = f
        .instances
        .create_with_loader(
            "Other".into(),
            "1.21.1".into(),
            LoaderSpec {
                kind: LoaderKind::Fabric,
                version: Some("0.16.0".into()),
            },
            "https://example.invalid/manifest".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO instance_content(instance_id,object_id,kind,relative_path,path_key,mod_enabled,placement,presence)
         VALUES(?,?,'mod','mods/create-lib.jar',?,1,'hardlink','present')",
    )
    .bind(other_instance.id.get())
    .bind(object_id)
    .bind(crate::utils::files::path_key(std::path::Path::new("mods/create-lib.jar")))
    .execute(&f.db.pool)
    .await
    .unwrap();

    let root_key = ProjectKey {
        provider: Provider::Modrinth,
        project_id: "cannon".into(),
    };
    let dep_key = ProjectKey {
        provider: Provider::Modrinth,
        project_id: "create-lib".into(),
    };

    let preview = service
        .plan_install_with_catalog(
            f.id,
            vec![root_key.clone()],
            &GraphCasCatalog {
                cached_sha1: stored.digests.sha1.clone(),
                cached_size: stored.digests.size_bytes,
            },
        )
        .await
        .unwrap();

    assert_eq!(preview.root_count, 1);
    assert_eq!(preview.dependency_count, 1);
    assert_eq!(preview.reused_bytes, stored.digests.size_bytes);
    assert_eq!(preview.download_bytes, 500);

    let cannon = preview
        .items
        .iter()
        .find(|i| i.project == root_key)
        .unwrap();
    assert!(cannon.is_root);
    assert_eq!(cannon.dependencies, vec![dep_key.clone()]);
    assert_eq!(cannon.title, "Title:cannon");
    assert_eq!(cannon.version_number, "1.2.0");
    assert!(!cannon.cas.in_cas);
    assert_eq!(cannon.cas.additional_bytes, 500);

    let lib = preview.items.iter().find(|i| i.project == dep_key).unwrap();
    assert!(!lib.is_root);
    assert_eq!(lib.required_by, vec![root_key]);
    assert!(lib.cas.in_cas);
    assert_eq!(lib.cas.reused_bytes, stored.digests.size_bytes);
    assert_eq!(lib.cas.additional_bytes, 0);
    assert_eq!(lib.cas.shared_count, 1);

    drop(service);
    f.operations.tasks.shutdown().await;
}

#[async_std::test]
async fn sequential_replanning_beyond_plan_limit_keeps_only_the_latest_plans() {
    use super::{
        catalog::{
            types::{CatalogRelease, Compatibility, DownloadFile, ProjectMetadata},
            RequestBudget,
        },
        error::{ContentError, StalePlanReason},
        model::{ProjectKey, Provider, ReleaseKey},
        resolve::catalog_plan::ReleaseCatalog,
    };
    use std::collections::HashMap;

    struct FlatCatalog;

    impl ReleaseCatalog for FlatCatalog {
        async fn choices(
            &self,
            project: &ProjectKey,
            _exact: Option<&str>,
            _compatibility: &Compatibility,
            _budget: &RequestBudget,
        ) -> super::error::Result<Vec<CatalogRelease>> {
            let id = &project.project_id;
            Ok(vec![CatalogRelease {
                key: ReleaseKey {
                    project: project.clone(),
                    release_id: format!("rel-{id}"),
                },
                title: id.clone(),
                version_number: Some("1.0.0".into()),
                file: DownloadFile {
                    file_name: format!("{id}.jar"),
                    url: format!("https://example.invalid/{id}.jar"),
                    size_bytes: 10,
                    sha1: None,
                    sha512: None,
                },
                dependencies: vec![],
            }])
        }

        async fn project_metadata(
            &self,
            _projects: &[ProjectKey],
            _budget: &RequestBudget,
        ) -> super::error::Result<HashMap<ProjectKey, ProjectMetadata>> {
            Ok(HashMap::new())
        }
    }

    let f = fixture().await;
    let service = Arc::new(
        InstanceContentService::new(
            f.db.clone(),
            f.paths.clone(),
            f.instances.clone(),
            None,
            f.operations.clone(),
        )
        .await
        .unwrap(),
    );

    // GUI перепланирует всю очередь после каждого добавленного мода.
    let mut roots = Vec::new();
    let mut first_plan = None;
    let mut last_plan = None;
    for index in 0..48 {
        roots.push(ProjectKey {
            provider: Provider::Modrinth,
            project_id: format!("mod-{index}"),
        });
        let preview = service
            .plan_install_with_catalog(f.id, roots.clone(), &FlatCatalog)
            .await
            .unwrap_or_else(|error| panic!("replan #{index} failed: {error}"));
        assert_eq!(preview.root_count, index + 1);
        first_plan.get_or_insert(preview.id);
        last_plan = Some(preview.id);
    }
    assert_eq!(service.stored_plan_count(), 4);

    let superseded = service.start_install(first_plan.unwrap());
    assert!(matches!(
        superseded,
        Err(ContentError::StalePlan(StalePlanReason::Expired))
    ));
    assert_ne!(first_plan, last_plan);

    drop(service);
    f.operations.tasks.shutdown().await;
}
