//! A real external consumer, not a unit test with crate-private access.
use sonata_launcher_core::{
    instance::{
        error::{InitError, InstanceError, ManifestError},
        launch::identity::LaunchIdentity,
        settings::SettingsPatch,
    },
    java::managed::{ManagedInstallationsReport, ManagedJavaErrorKind},
    operations::{message::OperationId, JobId, OperationReconciliation, TaskResult},
    Config, DbError, GlobalState,
};
use std::path::Path;

fn isolated_config(root: &Path) -> Config {
    Config {
        root_override: Some(root.to_owned()),
        discover_java_on_startup: false,
        ..Config::init()
    }
}

#[async_std::test]
async fn ownership_exported_instance_service_keeps_lifetime_locks() {
    let root = tempfile::tempdir().unwrap();
    let core = GlobalState::new(isolated_config(root.path()))
        .await
        .unwrap();
    core.shutdown().await;
    let instances = core.instances();
    drop(core);
    assert!(GlobalState::new(isolated_config(root.path()))
        .await
        .is_err());
    assert!(instances.list().await.unwrap().is_empty());
    drop(instances);
    let reopened = GlobalState::new(isolated_config(root.path()))
        .await
        .unwrap();
    reopened.shutdown().await;
}

#[async_std::test]
async fn ownership_shared_sqlite_rejects_distinct_layout_in_another_process_and_after_restart() {
    const CHILD: &str = "SONATA_TEST_FOREIGN_ROOT_BOOTSTRAP";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = std::path::PathBuf::from(root);
        let mut config = isolated_config(&root.join("foreign"));
        config.dirs.cache_db = Some(root.join("shared.sqlite"));
        assert!(matches!(
            GlobalState::new(config).await,
            Err(sonata_launcher_core::AppError::Database(
                DbError::LayoutConflict
            ))
        ));
        assert!(!root.join("foreign/assets").exists());
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let mut config = isolated_config(&root.path().join("owner"));
    config.database_url = Some(format!(
        "sqlite://{}",
        root.path().join("shared.sqlite").display()
    ));
    let core = GlobalState::new(config).await.unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(root.path())
        .args([
            "--exact",
            "ownership_shared_sqlite_rejects_distinct_layout_in_another_process_and_after_restart",
            "--nocapture",
        ])
        .env(CHILD, root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    core.shutdown().await;
    drop(core);
    let mut config = isolated_config(&root.path().join("foreign"));
    config.dirs.cache_db = Some(root.path().join("shared.sqlite"));
    assert!(matches!(
        GlobalState::new(config).await,
        Err(sonata_launcher_core::AppError::Database(
            DbError::LayoutConflict
        ))
    ));
    assert!(!root.path().join("foreign/assets").exists());
}

#[async_std::test]
async fn ownership_coincident_launcher_and_instance_roots_open_once() {
    let root = tempfile::tempdir().unwrap();
    let mut config = isolated_config(root.path());
    config.dirs.instances = Some(root.path().join("."));
    let core = GlobalState::new(config).await.unwrap();
    core.shutdown().await;
}

#[async_std::test]
async fn ownership_shutdown_rejects_instance_and_options_mutators() {
    let root = tempfile::tempdir().unwrap();
    let core = GlobalState::new(isolated_config(root.path()))
        .await
        .unwrap();
    let instances = core.instances();
    let create = |name: &str| {
        instances.create(
            name.to_owned(),
            "1.20.1".into(),
            "https://example.invalid/manifest".into(),
            "prism".into(),
        )
    };
    let instance = create("Before shutdown").await.unwrap();
    core.shutdown().await;
    assert!(matches!(
        create("After shutdown").await,
        Err(InstanceError::Task(_))
    ));
    assert!(matches!(
        core.instances().rename(instance.id, "renamed").await,
        Err(InstanceError::Task(_))
    ));
    assert!(matches!(
        core.instances().unregister(instance.id).await,
        Err(InstanceError::Task(_))
    ));
    assert!(matches!(
        core.instances()
            .update_settings(instance.id, &SettingsPatch::default())
            .await,
        Err(InstanceError::Task(_))
    ));
    assert!(core
        .options()
        .patch_settings(instance.id, Default::default())
        .await
        .is_err());
    assert_eq!(core.instances().list().await.unwrap().len(), 1);
}

#[async_std::test]
async fn isolated_consumer_uses_facades_reports_and_cooperative_shutdown() {
    let root = tempfile::tempdir().unwrap();
    let core = GlobalState::new(Config {
        root_override: Some(root.path().into()),
        discover_java_on_startup: false,
        ..Config::init()
    })
    .await
    .unwrap();
    // Subscribe before reconciliation: this is the public observer boundary.
    let _events = core.bus.subscribe();
    let operations: OperationReconciliation = core.operations();
    assert!(operations.active.is_empty());
    let instance = core
        .instances()
        .create(
            "API fixture".into(),
            "1.20.1".into(),
            "https://example.invalid/manifest".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    core.instances()
        .update_settings(
            instance.id,
            &SettingsPatch {
                memory_min: Some(Some(512)),
                memory_max: Some(Some(1024)),
                ..SettingsPatch::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        core.instances()
            .settings(instance.id)
            .await
            .unwrap()
            .memory_max,
        Some(1024)
    );
    assert!(core
        .content()
        .pending_recovery(instance.id)
        .await
        .unwrap()
        .is_empty());
    let report: ManagedInstallationsReport =
        core.java().managed.installations_report().await.unwrap();
    assert!(report.installations.is_empty());
    assert!(report.diagnostics.is_empty());
    let _: Vec<TaskResult> = core.shutdown().await;
    assert!(matches!(
        core.instances().install(instance.id).await,
        Err(InstanceError::Task(_))
    ));
    // Error contracts remain nameable without exposing mutation capabilities.
    let _: InstanceError =
        InitError::Manifest(ManifestError::ManifestMalformed("fixture".into())).into();
    let _: InstanceError = DbError::ResultCorrupted.into();
    let unknown = ManagedJavaErrorKind::Unknown("future_domain_code".into());
    assert_eq!(unknown.as_str(), "future_domain_code");
    fn same_identity(id: JobId) -> OperationId {
        id
    }
    let _ = same_identity;
}

#[async_std::test]
async fn compat_launch_stays_offline_default() {
    let root = tempfile::tempdir().unwrap();
    let core = GlobalState::new(isolated_config(root.path()))
        .await
        .unwrap();
    let instance = core
        .instances()
        .create(
            "Offline fixture".into(),
            "1.20.1".into(),
            "https://example.invalid/manifest".into(),
            "prism".into(),
        )
        .await
        .unwrap();

    // `launch(id)` is the offline default, byte-for-byte: an uninstalled
    // instance fails the same way whether the host names the default identity
    // or lets core supply it.
    let plain = core.instances().launch(instance.id).await;
    let named = core
        .instances()
        .launch_with(instance.id, &LaunchIdentity::default())
        .await;
    assert_eq!(
        format!("{plain:?}"),
        format!("{named:?}"),
        "the default identity must reproduce launch(id) exactly"
    );
    assert!(
        !matches!(plain, Err(InstanceError::LaunchRefused { .. })),
        "the offline default is never refused by an identity check: {plain:?}"
    );
    core.shutdown().await;
}

// --- The unified-launcher compatibility contract -------------------------
//
// A specialized launcher and the unified launcher share this core. These tests
// fail to compile, rather than misbehave at runtime, if an extension changes a
// public shape the unified launcher already depends on.

#[test]
fn compat_accessor_types_stable() {
    use sonata_launcher_core::{
        account::service::AccountService,
        build::service::BuildService,
        instance::{
            content::service::InstanceContentService, options::service::OptionsService,
            service::InstanceService,
        },
        java::service::JavaService,
        modloader::catalog::ModloaderCatalog,
        version::catalog::VersionCatalog,
    };
    use std::sync::Arc;

    let _: fn(&GlobalState) -> Arc<InstanceService> = GlobalState::instances;
    let _: fn(&GlobalState) -> Arc<InstanceContentService> = GlobalState::content;
    let _: fn(&GlobalState) -> Arc<JavaService> = GlobalState::java;
    let _: fn(&GlobalState) -> Arc<VersionCatalog> = GlobalState::versions;
    let _: fn(&GlobalState) -> Arc<ModloaderCatalog> = GlobalState::modloaders;
    let _: fn(&GlobalState) -> Arc<OptionsService> = GlobalState::options;
    let _: fn(&GlobalState) -> Arc<AccountService> = GlobalState::accounts;
    let _: fn(&GlobalState) -> Arc<BuildService> = GlobalState::builds;
    let _: fn(&GlobalState) -> OperationReconciliation = GlobalState::operations;
}

#[allow(dead_code)]
fn compat_instance_record_has_no_new_fields(
    record: sonata_launcher_core::instance::model::InstanceRecord,
    new: sonata_launcher_core::instance::model::NewInstance,
) {
    use sonata_launcher_core::instance::model::{InstanceRecord, NewInstance};

    // No `..`: an added field breaks this pattern and therefore the build.
    let InstanceRecord {
        id: _,
        name: _,
        dir: _,
        version: _,
        loader: _,
        loader_version: _,
        manifest_url: _,
        meta_provider: _,
    } = record;
    let NewInstance {
        name: _,
        dir: _,
        version: _,
        loader: _,
        loader_version: _,
        manifest_url: _,
        meta_provider: _,
    } = new;
}

#[test]
fn compat_enum_extension_is_safe() {
    use sonata_launcher_core::{
        build::event::BuildEvent,
        bus::event::CoreEvent,
        instance::model::InstanceId,
        operations::{message::stage::OperationStage, OperationSubject},
    };

    // Existing consumers match with a wildcard; new variants must never break
    // the exhaustiveness they already relied on.
    let stage = OperationStage::DownloadBuild;
    match stage {
        _ => (),
    }
    let subject = OperationSubject::BuildSync {
        instance: InstanceId::from(1),
    };
    // `InstanceId: Copy` keeps `OperationSubject: Copy`, which callers rely on.
    fn assert_copy<T: Copy>(_: T) {}
    assert_copy(subject);
    let event: CoreEvent = CoreEvent::Build(BuildEvent::InstallationChanged {
        instance: InstanceId::from(1),
    });
    match event {
        _ => (),
    }
}

#[test]
fn compat_config_update_pattern() {
    let config = Config {
        root_override: None,
        discover_java_on_startup: false,
        ..Config::init()
    };
    assert!(!config.discover_java_on_startup);
}

#[async_std::test]
async fn compat_shutdown_refuses_new_mutators() {
    use async_trait::async_trait;
    use chrono::{DateTime, Utc};
    use sonata_launcher_core::{
        account::{
            error::AccountError,
            model::{AccountId, AccountProfile, BanStatus, SessionKind, SessionUpdate},
            provider::ProviderError,
        },
        build::{
            error::BuildError,
            model::{
                BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
                JavaRequirement, LoaderRequirement,
            },
            provider::{InstallSource, ManifestProvider},
            verify::ManifestVerification,
        },
        modloader::model::LoaderKind,
        operations::TaskError,
        version::provider::MetaProvider,
    };

    struct Provider(BuildManifest);

    #[async_trait]
    impl ManifestProvider for Provider {
        async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError> {
            if self.0.build == *build {
                Ok(self.0.clone())
            } else {
                Err(ProviderError::Transport("unknown build".into()))
            }
        }

        async fn install_source(
            &self,
            _manifest: &BuildManifest,
        ) -> Result<InstallSource, ProviderError> {
            Ok(InstallSource {
                meta_provider: MetaProvider::Prism,
                manifest_url: "https://example.invalid/1.7.10.json".into(),
            })
        }
    }

    let manifest = BuildManifest {
        build: BuildKey::new("server1").unwrap(),
        game_version: "1.7.10".into(),
        loader: LoaderRequirement {
            kind: LoaderKind::Forge,
            version: "10.13.4.1614".into(),
        },
        java: JavaRequirement {
            majors: vec![8],
            allow_newer: true,
        },
        totals: BuildTotals { files: 1, bytes: 4 },
        files: vec![BuildFile {
            path: BuildPath::new("mods/a.jar").unwrap(),
            sha256: "0".repeat(64),
            size: 4,
            url: "https://example.invalid/mods/a.jar".into(),
        }],
        cleanup: vec![CleanupRule {
            folder: BuildPath::new("mods").unwrap(),
            strict: true,
        }],
        generated_at: DateTime::parse_from_rfc3339("2026-05-04T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
        signature: None,
    };
    let provider = Provider(manifest.clone());

    let root = tempfile::tempdir().unwrap();
    let mut config = isolated_config(root.path());
    config.manifest_verification = Some(ManifestVerification::Unverified);
    let core = GlobalState::new(config).await.unwrap();
    let installation = core
        .builds()
        .provision(&provider, &manifest.build)
        .await
        .unwrap();

    core.shutdown().await;

    match core.builds().sync(installation.instance, &provider).await {
        Err(BuildError::Task(TaskError::ShuttingDown)) => {}
        other => panic!("expected a shutdown refusal from sync, got {other:?}"),
    }

    let update = SessionUpdate {
        profile: AccountProfile {
            id: AccountId::from(1),
            external_ref: "42".into(),
            username: "Player".into(),
            uuid: uuid::Uuid::nil(),
            role: "PLAYER".into(),
            donate_tier: None,
            avatar_url: None,
            ban: BanStatus::NotBanned,
        },
        kind: SessionKind::Anonymous,
        access: None,
        access_expires_at: None,
        refresh: None,
    };
    match core.accounts().adopt(update).await {
        Err(AccountError::Task(TaskError::ShuttingDown)) => {}
        other => panic!("expected a shutdown refusal from adopt, got {other:?}"),
    }
}
