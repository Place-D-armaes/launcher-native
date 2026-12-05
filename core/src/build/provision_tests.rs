use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::{
    account::provider::ProviderError,
    build::{
        error::BuildError,
        model::{
            BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule, JavaRequirement,
            LoaderRequirement, SyncState,
        },
        provider::{InstallSource, ManifestProvider},
        service::BuildService,
        storage::DbBuildStore,
        verify::Unverified,
    },
    bus::EventBus,
    data::{
        db::Database, db::DbError, layout::LauncherPaths, registry::operation::OperationRegistry,
    },
    instance::{
        error::InstanceError, launch::gate::AllowAllGate, service::InstanceService,
        settings::service::SettingsService,
    },
    java::service::JavaService,
    modloader::model::LoaderKind,
};

struct FixtureProvider {
    manifest: BuildManifest,
    manifest_url: String,
}

#[async_trait]
impl ManifestProvider for FixtureProvider {
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError> {
        if self.manifest.build != *build {
            return Err(ProviderError::Transport(format!(
                "no manifest held for build {build}"
            )));
        }
        Ok(self.manifest.clone())
    }

    async fn install_source(
        &self,
        _manifest: &BuildManifest,
    ) -> Result<InstallSource, ProviderError> {
        Ok(InstallSource {
            meta_provider: crate::version::provider::MetaProvider::Prism,
            manifest_url: self.manifest_url.clone(),
        })
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    db: Arc<Database>,
    paths: Arc<LauncherPaths>,
    instances: Arc<InstanceService>,
    builds: Arc<BuildService>,
}

fn fixture_manifest(game_version: &str, loader: LoaderKind, loader_version: &str) -> BuildManifest {
    BuildManifest {
        build: BuildKey::new("server1").unwrap(),
        game_version: game_version.into(),
        loader: LoaderRequirement {
            kind: loader,
            version: loader_version.into(),
        },
        java: JavaRequirement {
            majors: vec![8],
            allow_newer: true,
        },
        totals: BuildTotals { files: 1, bytes: 4 },
        files: vec![crate::build::model::BuildFile {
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
    }
}

async fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let paths = Arc::new(
        LauncherPaths::resolve(&crate::Config {
            root_override: Some(temp.path().into()),
            ..crate::Config::init()
        })
        .await
        .unwrap(),
    );
    let db = Arc::new(Database::init_path(paths.cache_db()).await.unwrap());
    let bus = EventBus::new(64);
    let operations = Arc::new(OperationRegistry::new(bus.clone()));
    let java = Arc::new(JavaService::new(
        Arc::clone(&db),
        bus.clone(),
        paths.java_runtimes().clone(),
    ));
    let instances = Arc::new(InstanceService::new(
        Arc::clone(&db),
        Arc::new(SettingsService::new(Arc::clone(&db))),
        java,
        Arc::clone(&operations),
        Arc::clone(&paths),
        Arc::new(AllowAllGate),
        bus.clone(),
    ));
    let builds = Arc::new(BuildService::new(
        Arc::clone(&db),
        Arc::clone(&paths),
        bus,
        operations,
        None,
        Arc::new(Unverified),
    ));
    builds.connect_instances(Arc::clone(&instances));
    Fixture {
        _temp: temp,
        db,
        paths,
        instances,
        builds,
    }
}

async fn row_count(db: &Database, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[async_std::test]
async fn provision_creates_one_instance_and_records_the_attachment() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };

    let installation = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();

    let record = fixture
        .instances
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|record| record.id == installation.instance)
        .expect("the instance provision created");
    assert_eq!(record.name, "server1");
    assert_eq!(record.dir, "server1");
    assert_eq!(record.version, "1.7.10");
    assert_eq!(record.loader, LoaderKind::Forge);
    assert_eq!(record.loader_version.as_deref(), Some("10.13.4.1614"));
    assert_eq!(record.manifest_url, "https://example.invalid/1.7.10.json");
    assert_eq!(record.meta_provider, "prism");

    assert_eq!(installation.build, manifest.build);
    assert_eq!(installation.state, SyncState::Missing);
    assert_eq!(record.id, installation.instance);

    assert_eq!(row_count(&fixture.db, "instances").await, 1);
    assert_eq!(row_count(&fixture.db, "instances_settings").await, 1);
    assert_eq!(row_count(&fixture.db, "instances_overview").await, 1);
    assert_eq!(row_count(&fixture.db, "build_installations").await, 1);

    // Provision records the association; installing the game plumbing creates
    // the client directory, so provisioning alone leaves no half-built folder.
    assert!(!fixture.paths.instances().join("server1").exists());
}

#[async_std::test]
async fn provisioning_the_same_build_twice_returns_the_existing_installation() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };

    let first = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();
    let second = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();

    assert_eq!(first.instance, second.instance);
    assert_eq!(row_count(&fixture.db, "instances").await, 1);
}

#[async_std::test]
async fn an_update_that_moves_the_game_or_loader_is_refused() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };
    let installation = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();

    let moved = fixture_manifest("1.20.1", LoaderKind::NeoForge, "21.1.72");
    let provider = FixtureProvider {
        manifest: moved.clone(),
        manifest_url: "https://example.invalid/1.20.1.json".into(),
    };
    match fixture.builds.provision(&provider, &moved.build).await {
        Err(BuildError::RequirementChanged {
            instance,
            expected,
            found,
        }) => {
            assert_eq!(instance, installation.instance);
            assert!(
                expected.contains("1.7.10") && expected.contains("Forge"),
                "{expected}"
            );
            assert!(
                found.contains("1.20.1") && found.contains("NeoForge"),
                "{found}"
            );
        }
        other => panic!("expected RequirementChanged, got {other:?}"),
    }
}

#[async_std::test]
async fn a_user_instance_holding_the_build_directory_blocks_provision() {
    let fixture = fixture().await;
    // An ordinary instance, created by the host, already owns `server1`.
    fixture
        .instances
        .create(
            "server1".into(),
            "1.7.10".into(),
            "fixture".into(),
            "prism".into(),
        )
        .await
        .unwrap();
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };

    match fixture.builds.provision(&provider, &manifest.build).await {
        Err(BuildError::DirConflict { instance }) => {
            assert_eq!(instance, crate::instance::model::InstanceId::from(1));
        }
        other => panic!("expected DirConflict, got {other:?}"),
    }
    assert_eq!(row_count(&fixture.db, "instances").await, 1);
    assert_eq!(row_count(&fixture.db, "build_installations").await, 0);
}

#[async_std::test]
async fn a_managed_instance_cannot_be_unregistered_around_its_build() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };
    let installation = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();

    match fixture.instances.unregister(installation.instance).await {
        Err(InstanceError::DB(DbError::ForeignKey(_))) => {}
        other => panic!("expected a foreign-key refusal, got {other:?}"),
    }
    assert_eq!(row_count(&fixture.db, "instances").await, 1);

    // Deprovision is the only route out: it drops the attachment first.
    fixture
        .builds
        .deprovision(installation.instance)
        .await
        .unwrap();
    assert_eq!(row_count(&fixture.db, "instances").await, 0);
    assert_eq!(row_count(&fixture.db, "build_installations").await, 0);
}

#[async_std::test]
async fn deprovision_leaves_the_build_installation_readable_as_gone() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };
    let installation = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();
    fixture
        .builds
        .deprovision(installation.instance)
        .await
        .unwrap();

    assert!(fixture
        .builds
        .installation(installation.instance)
        .await
        .unwrap()
        .is_none());
    assert!(fixture.builds.installations().await.unwrap().is_empty());
    // Deprovision owns rows; a directory an install created is left for the
    // host to reclaim, exactly as for an ordinary instance.
    assert!(!fixture.paths.instances().join("server1").exists());
}

#[async_std::test]
async fn a_manifest_that_never_validated_never_creates_an_instance() {
    let fixture = fixture().await;
    let mut invalid = fixture_manifest("1.7.10", LoaderKind::Forge, "");
    invalid.files.push(crate::build::model::BuildFile {
        path: BuildPath::new("mods/a.jar").unwrap(),
        sha256: "not-a-digest".into(),
        size: 1,
        url: "https://example.invalid/a.jar".into(),
    });
    let provider = FixtureProvider {
        manifest: invalid.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };

    assert!(matches!(
        fixture.builds.provision(&provider, &invalid.build).await,
        Err(BuildError::Invalid { .. })
    ));
    assert_eq!(row_count(&fixture.db, "instances").await, 0);
    assert_eq!(row_count(&fixture.db, "build_installations").await, 0);
}

#[async_std::test]
async fn a_syncing_build_cannot_be_launched_by_the_gate() {
    let fixture = fixture().await;
    let manifest = fixture_manifest("1.7.10", LoaderKind::Forge, "10.13.4.1614");
    let provider = FixtureProvider {
        manifest: manifest.clone(),
        manifest_url: "https://example.invalid/1.7.10.json".into(),
    };
    let installation = fixture
        .builds
        .provision(&provider, &manifest.build)
        .await
        .unwrap();
    let refusal = fixture
        .builds
        .launch_gate()
        .allow(installation.instance)
        .await
        .expect("missing is not launchable");
    assert!(refusal.reason.contains("missing"), "{}", refusal.reason);
}
