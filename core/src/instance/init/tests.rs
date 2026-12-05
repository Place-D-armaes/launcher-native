use std::sync::Arc;

use super::*;
use crate::utils::files::directory::Directory;
use crate::{
    bus::EventBus,
    data::{
        config::Config,
        db::Database,
        layout::LauncherPaths,
        registry::operation::{
            message::{stage::OperationStage, status::Outcome},
            OperationRegistry,
        },
    },
    instance::{
        download::transfer::Cancel,
        init::{
            error::InitError,
            install::{InstallContext, InstallRequest},
            model::{InstalledArtifact, InstalledProfile},
            workspace::InstallWorkspace,
        },
    },
    modloader::{
        catalog::ModloaderCatalog,
        error::ModloaderError,
        model::{JavaPolicy, LoaderKind, LoaderSpec},
    },
    utils::files,
    version::provider::MetaProvider,
};
use serde_json::json;

async fn install_asset_fixture(
    paths: &LauncherPaths,
    db: Arc<Database>,
    server: &httpmock::MockServer,
    route: &str,
    id: &str,
    body: &str,
    expectation: (usize, String),
) -> Result<InstalledProfile, InitError> {
    let (size, sha1) = expectation;
    let index_path = format!("/{route}/index.json");
    let version_path = format!("/{route}/version.json");
    let _index = server.mock(|when, then| {
        when.path(&index_path);
        then.status(200).body(body);
    });
    let _version = server.mock(|when, then| {
        when.path(&version_path);
        then.status(200).json_body(json!({
            "mainClass": "Fixture",
            "javaVersion": {"majorVersion": 17},
            "arguments": {"game": ["--assetIndex", "${assets_index_name}"]},
            "assetIndex": {"id": id, "url": server.url(index_path), "size": size, "sha1": sha1},
        }));
    });
    let operations = OperationRegistry::new(EventBus::new(32));
    let op = operations.begin("instance.install".into(), vec![]);
    let cancel = Cancel::new();
    let java_use = crate::java::managed::process::JavaRetention::new(
        db.clone(),
        paths.java_runtimes().clone(),
    )
    .begin(&cancel)
    .await
    .unwrap();
    let request = InstallRequest {
        meta_provider: MetaProvider::Mojang,
        manifest_url: server.url(version_path),
        ..vanilla_request()
    };
    let catalog = ModloaderCatalog::new(paths.meta().join("modloader-catalog"));
    let result = install::execute(
        &request,
        &InstallContext {
            paths,
            db,
            catalog: &catalog,
            modloader_java_runtimes: &[],
            java_use: &java_use,
            op: &op,
            cancel: &cancel,
        },
    )
    .await;
    java_use.finish(true);
    op.finish(if result.is_ok() {
        Outcome::Completed
    } else {
        Outcome::Failed
    });
    result
}

fn fixture_sha1(body: &str) -> String {
    use sha1::{Digest, Sha1};
    format!("{:x}", Sha1::digest(body.as_bytes()))
}

#[async_std::test]
async fn asset_index_install_publication_matches_prepared_game_id_after_restart() {
    use crate::{instance::model::InstanceRecord, java::model::JavaRuntime};
    const BODY: &str = "{ \"objects\": {}, \"virtual\": false }\n";
    let (temp, paths, _, _) = empty_installation().await;
    let url = format!("sqlite://{}", temp.path().join("test.sqlite").display());
    let db = Arc::new(Database::init(&url).await.unwrap());
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
         VALUES(1,'test','test','1.20.1','vanilla','fixture','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let server = httpmock::MockServer::start();
    install_asset_fixture(
        &paths,
        db.clone(),
        &server,
        "first",
        "actual-game-id",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    )
    .await
    .unwrap();
    drop(db);
    let db = Arc::new(Database::init(&url).await.unwrap());
    let record = InstanceRecord {
        id: 1.into(),
        name: "test".into(),
        dir: "test".into(),
        version: "1.20.1".into(),
        loader: LoaderKind::Vanilla,
        loader_version: None,
        manifest_url: String::new(),
        meta_provider: "prism".into(),
    };
    let profile = storage::load(&db, record.id).await.unwrap().unwrap();
    let command = crate::instance::launch::resolved::prepare(
        &record,
        &crate::instance::settings::EffectiveSettings {
            java_runtime: Some(1),
            memory_min: 512,
            memory_max: 1024,
            jvm_args: vec![],
        },
        &JavaRuntime {
            id: 1,
            major: 17,
            version: "17".into(),
            arch: None,
            exec_path: "java".into(),
            home_path: String::new(),
            vendor: None,
            source: Default::default(),
        },
        &paths,
        profile.clone(),
        &crate::instance::launch::identity::LaunchIdentity::default(),
    )
    .await
    .unwrap();
    let game_id = &command
        .args
        .windows(2)
        .find(|pair| pair[0] == "--assetIndex")
        .unwrap()[1];
    assert_eq!(game_id, "actual-game-id");
    let published = paths
        .assets()
        .join("indexes")
        .join(format!("{game_id}.json"));
    assert_eq!(std::fs::read(&published).unwrap(), BODY.as_bytes());

    const OTHER: &str = "{\"objects\":{}}";
    for (route, id, size, sha1, succeeds) in [
        (
            "bad-size",
            "actual-game-id",
            OTHER.len() + 1,
            fixture_sha1(OTHER),
            false,
        ),
        (
            "bad-hash",
            "actual-game-id",
            OTHER.len(),
            fixture_sha1("different"),
            false,
        ),
        (
            "conflict",
            "actual-game-id",
            OTHER.len(),
            fixture_sha1(OTHER),
            false,
        ),
        (
            "second",
            "second-game-id",
            OTHER.len(),
            fixture_sha1(OTHER),
            true,
        ),
    ] {
        let result =
            install_asset_fixture(&paths, db.clone(), &server, route, id, OTHER, (size, sha1))
                .await;
        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        assert_eq!(std::fs::read(&published).unwrap(), BODY.as_bytes());
        let current = storage::load(&db, record.id).await.unwrap().unwrap();
        if !succeeds {
            assert_eq!(current.libraries_root, profile.libraries_root);
        } else {
            assert_eq!(
                std::fs::read(paths.assets().join("indexes/second-game-id.json")).unwrap(),
                OTHER.as_bytes()
            );
            assert_ne!(current.libraries_root, profile.libraries_root);
        }
    }
}

#[async_std::test]
async fn asset_index_install_rejects_duplicate_keys_before_persistence() {
    use crate::instance::download::manifest::ManifestError;

    let (_temp, paths, db, _) = empty_installation().await;
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
         VALUES(1,'test','test','1.20.1','vanilla','fixture','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let server = httpmock::MockServer::start();
    for body in [
        r#"{"objects":{"foo":{"hash":"0000000000000000000000000000000000000000"}},"objects":{}}"#,
        r#"{"objects":{"foo":{"hash":"0000000000000000000000000000000000000000"},"foo":{"hash":"0000000000000000000000000000000000000000"}}}"#,
        r#"{"objects":{"foo":{"hash":"0000000000000000000000000000000000000000","hash":"0000000000000000000000000000000000000000"}}}"#,
    ] {
        let result = install_asset_fixture(
            &paths,
            db.clone(),
            &server,
            &format!("bad-{}", body.len()),
            "invalid",
            body,
            (body.len(), fixture_sha1(body)),
        )
        .await;
        assert!(
            matches!(
                result,
                Err(InitError::Manifest(ManifestError::InvalidAssetIndexJson(_)))
            ),
            "{result:?}"
        );
    }
    assert!(storage::load(&db, 1.into()).await.unwrap().is_none());
    assert!(!paths.assets().join("indexes").exists());
}

#[async_std::test]
async fn failed_reinstall_removes_new_generation_and_preserves_published_installation() {
    let temp = tempfile::tempdir().unwrap();
    let paths = LauncherPaths::resolve(&Config {
        root_override: Some(temp.path().to_path_buf()),
        ..Config::init()
    })
    .await
    .unwrap();
    let db = Arc::new(Database::init("sqlite::memory:").await.unwrap());
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,loader_version,manifest_url,meta_provider)
         VALUES(1,'test','test','1.12.2','cleanroom','fixture','https://example.invalid/unused','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    retention::attach(db.clone(), paths.libraries().clone(), Cancel::new())
        .await
        .unwrap();
    let previous_workspace = InstallWorkspace::create(&paths, 1.into()).await.unwrap();
    let previous_runtime = previous_workspace.maven_dir().join("client.jar");

    std::fs::write(&previous_runtime, b"previous runtime").unwrap();
    previous_workspace.cleanup_work().await.unwrap();

    let previous_profile = InstalledProfile {
        format_version: 1,
        minecraft: "1.12.2".into(),
        loader: LoaderSpec {
            kind: LoaderKind::Cleanroom,
            version: Some("fixture".into()),
        },
        manifest: json!({"mainClass": "previous.Main"}),
        java: JavaPolicy {
            majors: vec![21],
            allow_newer: false,
        },
        libraries_root: previous_workspace.relative_maven_dir().to_path_buf(),
        artifacts: vec![InstalledArtifact {
            path: "client.jar".into(),
            sha1: files::sha1_file(&previous_runtime).unwrap(),
            classpath: true,
            native: false,
        }],
        metadata: vec![],
    };

    storage::publish(&db, 1.into(), &previous_profile)
        .await
        .unwrap();

    let stored_before: String =
        sqlx::query_scalar("SELECT profile_json FROM instance_installations WHERE instance_id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();

    // No registered Cleanroom release: fail after creating the new workspace,
    // before any downloads or Java processes can run.
    let catalog = ModloaderCatalog::new(paths.meta().join("modloader-catalog"));
    let operations = OperationRegistry::new(EventBus::new(32));
    let op = operations.begin(
        "instance.install".into(),
        vec![OperationStage::FetchManifest],
    );
    let request = InstallRequest {
        instance_id: 1.into(),
        game_version: "1.12.2".into(),
        manifest_url: "https://example.invalid/unused".into(),
        meta_provider: MetaProvider::Prism,
        loader: previous_profile.loader.clone(),
    };
    let cancel = Cancel::default();
    let java_use = crate::java::managed::process::JavaRetention::new(
        db.clone(),
        paths.java_runtimes().clone(),
    )
    .begin(&cancel)
    .await
    .unwrap();
    let context = InstallContext {
        paths: &paths,
        db: Arc::clone(&db),
        catalog: &catalog,
        modloader_java_runtimes: &[],
        java_use: &java_use,
        op: &op,
        cancel: &cancel,
    };

    let error = install::execute(&request, &context).await.unwrap_err();
    java_use.finish(true);

    assert!(matches!(
        error,
        InitError::Loader(ModloaderError::Invalid(message))
            if message.contains("Cleanroom release is not registered")
    ));
    let stored_after: String =
        sqlx::query_scalar("SELECT profile_json FROM instance_installations WHERE instance_id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored_after, stored_before);
    let profile = storage::load(&db, 1.into()).await.unwrap().unwrap();
    assert_eq!(profile.libraries_root, previous_profile.libraries_root);
    assert_eq!(
        std::fs::read(previous_runtime).unwrap(),
        b"previous runtime"
    );
    let workspace_parent = Directory::open(&paths.libraries().join("instances/1")).unwrap();
    let generations: Vec<_> = workspace_parent
        .entry_names()
        .unwrap()
        .into_iter()
        .map(|name| workspace_parent.path().join(name))
        .collect();
    assert_eq!(
        generations,
        vec![previous_workspace
            .maven_dir()
            .parent()
            .unwrap()
            .to_path_buf()]
    );
    op.finish(Outcome::Failed);
}

#[cfg(unix)]
#[async_std::test]
async fn failed_forge_and_neoforge_output_validation_preserves_the_installed_profile() {
    forge_output_fixture(false).await;
}

#[cfg(unix)]
#[async_std::test]
async fn reinstall_checks_declared_processor_outputs_at_profile_publication() {
    forge_output_fixture(true).await;
}

#[cfg(unix)]
async fn forge_output_fixture(verify_publication: bool) {
    use crate::{java::model::JavaRuntime, modloader::model::MetadataPin};
    use sha1::{Digest, Sha1};
    use std::{
        io::{Cursor, Write},
        os::unix::fs::PermissionsExt,
    };

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    for (kind, uid) in [
        (LoaderKind::Forge, "net.minecraftforge"),
        (LoaderKind::NeoForge, "net.neoforged"),
    ] {
        let (temp, paths, _, mut catalog) = empty_installation().await;
        let db = Arc::new(
            Database::init(&format!(
                "sqlite://{}",
                temp.path().join("fixture.sqlite").display()
            ))
            .await
            .unwrap(),
        );
        sqlx::query("INSERT INTO instances(id,name,dir,version,loader,loader_version,manifest_url,meta_provider)
                     VALUES(1,'test','test','1.20.1',?,'fixture','https://example.invalid/unused','mojang')")
            .bind(kind.as_str()).execute(&db.pool).await.unwrap();
        let request = InstallRequest {
            loader: LoaderSpec {
                kind,
                version: Some("fixture".into()),
            },
            ..vanilla_request()
        };
        retention::attach(db.clone(), paths.libraries().clone(), Cancel::new())
            .await
            .unwrap();
        let previous = InstallWorkspace::create(&paths, 1.into()).await.unwrap();
        let previous_runtime = previous.maven_dir().join("client.jar");
        std::fs::write(&previous_runtime, b"previous runtime").unwrap();
        previous.cleanup_work().await.unwrap();
        storage::publish(
            &db,
            1.into(),
            &InstalledProfile {
                format_version: 1,
                minecraft: request.game_version.clone(),
                loader: request.loader.clone(),
                manifest: json!({"mainClass": "previous.Main"}),
                java: JavaPolicy {
                    majors: vec![17],
                    allow_newer: false,
                },
                libraries_root: previous.relative_maven_dir().to_owned(),
                artifacts: vec![InstalledArtifact {
                    path: "client.jar".into(),
                    sha1: files::sha1_file(&previous_runtime).unwrap(),
                    classpath: true,
                    native: false,
                }],
                metadata: vec![],
            },
        )
        .await
        .unwrap();
        let profile_query = "SELECT profile_json FROM instance_installations WHERE instance_id=1";
        let before: String = sqlx::query_scalar(profile_query)
            .fetch_one(&db.pool)
            .await
            .unwrap();

        let server = httpmock::MockServer::start();
        const ASSETS: &str = r#"{"objects":{}}"#;
        let _assets = server.mock(|when, then| {
            when.path("/assets.json");
            then.status(200).body(ASSETS);
        });
        let _manifest = server.mock(|when, then| {
            when.path("/version.json");
            then.status(200).json_body(json!({
                "mainClass": "fixture.Main", "javaVersion": {"majorVersion": 17},
                "assetIndex": {
                    "id": "fixture-assets", "url": server.url("/assets.json"),
                    "sha1": fixture_sha1(ASSETS), "size": ASSETS.len()
                },
            }));
        });
        let processor = zip(&[(
            "META-INF/MANIFEST.MF",
            b"Manifest-Version: 1.0\nMain-Class: fixture.Processor\n",
        )]);
        let output = if verify_publication {
            "{LIBRARY_DIR}/fixture/generated/1/generated-1.jar"
        } else {
            "{ROOT}/generated.jar"
        };
        let profile = json!({
            "spec": 1, "minecraft": "1.20.1", "json": "/version.json",
            "libraries": [{"name": "fixture:processor:1"}],
            "processors": [{
                "jar": "fixture:processor:1",
                "args": [output],
                "outputs": {(output): fixture_sha1("correct")},
            }],
        });
        let mut patch = json!({"inheritsFrom": "1.20.1", "mainClass": "fixture.Main"});
        if verify_publication {
            patch["libraries"] = json!([{
                "name": "fixture:generated:1",
                "downloads": {"artifact": {}}
            }]);
        }
        let installer = zip(&[
            (
                "install_profile.json",
                &serde_json::to_vec(&profile).unwrap(),
            ),
            ("version.json", &serde_json::to_vec(&patch).unwrap()),
            ("maven/fixture/processor/1/processor-1.jar", &processor),
        ]);
        let sha1 = format!("{:x}", Sha1::digest(&installer));
        let download = server.mock(|when, then| {
            when.path("/installer.jar");
            then.status(200).body(installer.clone());
        });
        let component = json!({
            "mainClass": "io.github.zekerzhayard.forgewrapper.installer.Main",
            "mavenFiles": [{
                "name": "fixture:loader:1:installer",
                "downloads": {"artifact": {"url": server.url("/installer.jar"), "sha1": sha1}},
            }],
        });
        let cache = |url: String, json: serde_json::Value| {
            let bytes = serde_json::to_vec(&json).unwrap();
            files::atomic_write(
                &catalog
                    .repository
                    .cache
                    .join(format!("{}.json", files::sha256(url.as_bytes()))),
                &bytes,
            )
            .unwrap();
            MetadataPin {
                url,
                sha256: files::sha256(&bytes),
            }
        };
        let component_pin = cache(
            format!("https://meta.prismlauncher.org/v1/{uid}/fixture.json"),
            component,
        );
        let index = cache(
            format!("https://meta.prismlauncher.org/v1/{uid}/index.json"),
            json!({
                "formatVersion": 1, "uid": uid,
                "versions": [{"version": "fixture", "sha256": component_pin.sha256,
                              "requires": [{"uid": "net.minecraft", "equals": "1.20.1"}]}],
            }),
        );
        catalog.repository = catalog.repository.pinned(&[component_pin, index]);

        let java = temp.path().join("fixture-java");
        let script = if verify_publication {
            "#!/bin/sh\nfor output; do :; done\nprintf correct > \"$output\"\n"
        } else {
            "#!/bin/sh\nfor output; do :; done\ntest \"${output%/*}\" = \"$PWD/processor-root\" || exit 7\nprintf different > \"$output\"\n"
        };
        std::fs::write(&java, script).unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = Arc::new(JavaRuntime {
            id: 1,
            major: 17,
            version: "17".into(),
            arch: None,
            exec_path: java.to_string_lossy().into_owned(),
            home_path: String::new(),
            vendor: None,
            source: Default::default(),
        });
        let operations = OperationRegistry::new(EventBus::new(32));
        let op = operations.begin("instance.install".into(), vec![]);
        let cancel = Cancel::new();
        let java_use = crate::java::managed::process::JavaRetention::new(
            db.clone(),
            paths.java_runtimes().clone(),
        )
        .begin(&cancel)
        .await
        .unwrap();
        let request = InstallRequest {
            meta_provider: MetaProvider::Mojang,
            manifest_url: server.url("/version.json"),
            ..request
        };
        let context = InstallContext {
            paths: &paths,
            db: db.clone(),
            catalog: &catalog,
            modloader_java_runtimes: &[runtime],
            java_use: &java_use,
            op: &op,
            cancel: &cancel,
        };
        let result = if verify_publication {
            use crate::instance::content::install::checkpoints::Pause;
            let mut pause = Pause::new(install::profile_checkpoint(&paths), "assets-synchronized");
            let inspection = async {
                pause.entered().await;
                let parent = Directory::open(&paths.libraries().join("instances/1")).unwrap();
                let generated = parent
                    .entry_names()
                    .unwrap()
                    .into_iter()
                    .map(|name| {
                        parent
                            .path()
                            .join(name)
                            .join("maven/fixture/generated/1/generated-1.jar")
                    })
                    .find(|path| path.is_file())
                    .unwrap();
                assert_eq!(std::fs::read(&generated).unwrap(), b"correct");
                std::fs::write(generated, b"different").unwrap();
                pause.resume();
            };
            futures::join!(install::execute(&request, &context), inspection).0
        } else {
            install::execute(&request, &context).await
        };
        download.assert();
        if verify_publication {
            assert!(result.is_err(), "{kind:?}: {result:?}");
        } else {
            assert!(
                matches!(result, Err(InitError::Loader(ModloaderError::Processor(ref reason))) if reason == "output checksum mismatch"),
                "{kind:?}: {result:?}"
            );
        }
        let after: String = sqlx::query_scalar(profile_query)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(after, before);
        assert_eq!(
            std::fs::read(&previous_runtime).unwrap(),
            b"previous runtime"
        );
        assert_eq!(
            Directory::open(&paths.libraries().join("instances/1"))
                .unwrap()
                .entry_names()
                .unwrap()
                .len(),
            1
        );
        assert!(!paths.instances().join("test").exists());

        if verify_publication {
            let current = install::execute(&request, &context).await.unwrap();
            let generated = paths
                .libraries()
                .join(&current.libraries_root)
                .join("fixture/generated/1/generated-1.jar");
            assert_eq!(std::fs::read(generated).unwrap(), b"correct");
            assert_ne!(current.libraries_root, previous.relative_maven_dir());
        }
        java_use.finish(true);
        op.finish(if verify_publication {
            Outcome::Completed
        } else {
            Outcome::Failed
        });
    }
}

async fn empty_installation() -> (
    tempfile::TempDir,
    LauncherPaths,
    Arc<Database>,
    ModloaderCatalog,
) {
    let temp = tempfile::tempdir().unwrap();
    let paths = LauncherPaths::resolve(&Config {
        root_override: Some(temp.path().to_path_buf()),
        ..Config::init()
    })
    .await
    .unwrap();
    let db = Arc::new(Database::init("sqlite::memory:").await.unwrap());
    let catalog = ModloaderCatalog::new(paths.meta().join("modloader-catalog"));
    (temp, paths, db, catalog)
}

fn vanilla_request() -> InstallRequest {
    InstallRequest {
        instance_id: 1.into(),
        game_version: "1.20.1".into(),
        manifest_url: "https://example.invalid/unused".into(),
        meta_provider: MetaProvider::Prism,
        loader: LoaderSpec::vanilla(),
    }
}

#[async_std::test]
async fn cancelled_installation_returns_typed_error_without_creating_workspace() {
    let (_temp, paths, db, catalog) = empty_installation().await;
    let operations = OperationRegistry::new(EventBus::new(32));
    let op = operations.begin("instance.install".into(), vec![]);
    let cancel = Cancel::default();
    let java_use = crate::java::managed::process::JavaRetention::new(
        db.clone(),
        paths.java_runtimes().clone(),
    )
    .begin(&cancel)
    .await
    .unwrap();
    cancel.cancel();
    let context = InstallContext {
        paths: &paths,
        db,
        catalog: &catalog,
        modloader_java_runtimes: &[],
        java_use: &java_use,
        op: &op,
        cancel: &cancel,
    };

    let error = install::execute(&vanilla_request(), &context)
        .await
        .unwrap_err();

    assert!(error.is_cancelled());
    java_use.finish(true);
    assert!(matches!(
        error,
        InitError::Download(crate::instance::download::error::DownloadError::Cancelled)
    ));
    assert!(!paths.libraries().exists());
    op.finish(Outcome::Cancelled);
}

#[async_std::test]
async fn database_read_failure_keeps_source_error_and_cleans_new_generation() {
    let (_temp, paths, db, catalog) = empty_installation().await;
    let java_use = crate::java::managed::process::JavaRetention::new(
        db.clone(),
        paths.java_runtimes().clone(),
    )
    .begin(&Cancel::new())
    .await
    .unwrap();
    // Fail the owner/storage read before outputs or metadata requests. No
    // network, assets downloads or Java processes are needed.
    db.pool.close().await;
    let operations = OperationRegistry::new(EventBus::new(32));
    let op = operations.begin("instance.install".into(), vec![]);
    let cancel = Cancel::default();
    let context = InstallContext {
        paths: &paths,
        db,
        catalog: &catalog,
        modloader_java_runtimes: &[],
        java_use: &java_use,
        op: &op,
        cancel: &cancel,
    };

    let error = install::execute(&vanilla_request(), &context)
        .await
        .unwrap_err();

    assert!(!error.is_cancelled());
    java_use.finish(true);
    assert!(matches!(
        error,
        InitError::Db(crate::data::db::DbError::Db(sqlx::Error::PoolClosed))
    ));
    assert!(!paths.libraries().join("instances/1").exists());
    op.finish(Outcome::Failed);
}

#[async_std::test]
async fn reinstall_preserves_the_profile_when_the_published_asset_index_changes() {
    use crate::instance::content::install::checkpoints::Pause;

    const BODY: &str = r#"{"objects":{}}"#;
    let (temp, paths, _, _) = empty_installation().await;
    let db = Arc::new(
        Database::init(&format!(
            "sqlite://{}",
            temp.path().join("profile.sqlite").display()
        ))
        .await
        .unwrap(),
    );
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
         VALUES(1,'test','test','1.20.1','vanilla','fixture','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let server = httpmock::MockServer::start();
    let original = install_asset_fixture(
        &paths,
        db.clone(),
        &server,
        "before",
        "previous-index",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    )
    .await
    .unwrap();
    let current_index = paths.assets().join("indexes/current-index.json");
    let retained = temp.path().join("working-index.json");
    let mut pause = Pause::new(install::profile_checkpoint(&paths), "verified-profile");
    let caller = install_asset_fixture(
        &paths,
        db.clone(),
        &server,
        "reinstall",
        "current-index",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    );
    let inspection = async {
        pause.entered().await;
        std::fs::rename(&current_index, &retained).unwrap();
        std::fs::write(&current_index, b"unconfirmed index").unwrap();
        pause.resume();
    };
    let (failed, ()) = futures::join!(caller, inspection);
    assert!(failed.is_err());
    let current = storage::load(&db, 1.into()).await.unwrap().unwrap();
    assert_eq!(current.libraries_root, original.libraries_root);
    assert_eq!(std::fs::read(&current_index).unwrap(), b"unconfirmed index");
    assert_eq!(
        std::fs::read(paths.assets().join("indexes/previous-index.json")).unwrap(),
        BODY.as_bytes()
    );

    std::fs::rename(&current_index, temp.path().join("preserved-index.json")).unwrap();
    std::fs::rename(&retained, &current_index).unwrap();
    let next = install_asset_fixture(
        &paths,
        db,
        &server,
        "retry",
        "current-index",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    )
    .await
    .unwrap();
    assert_ne!(next.libraries_root, original.libraries_root);
    assert_eq!(std::fs::read(&current_index).unwrap(), BODY.as_bytes());
}

#[cfg(unix)]
#[async_std::test]
async fn installation_keeps_the_assets_root_through_index_publication() {
    use crate::instance::content::install::checkpoints::Pause;

    const BODY: &str = r#"{"objects":{}}"#;
    let (temp, paths, db, _) = empty_installation().await;
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
         VALUES(1,'test','test','1.20.1','vanilla','fixture','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let mut pause = Pause::new(install::profile_checkpoint(&paths), "assets-synchronized");
    let server = httpmock::MockServer::start();
    let caller = install_asset_fixture(
        &paths,
        db.clone(),
        &server,
        "held-assets",
        "held-index",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    );
    let saved = temp.path().join("saved-assets");
    let inspect = async {
        pause.entered().await;
        assert!(paths.assets().join("objects").is_dir());
        std::fs::rename(paths.assets(), &saved).unwrap();
        std::fs::create_dir(paths.assets()).unwrap();
        std::fs::write(paths.assets().join("existing"), b"independent directory").unwrap();
        pause.resume();
    };
    let (result, ()) = futures::join!(caller, inspect);
    assert!(result.is_err());
    assert!(storage::load(&db, 1.into()).await.unwrap().is_none());
    assert_eq!(
        std::fs::read(paths.assets().join("existing")).unwrap(),
        b"independent directory"
    );
    assert!(!paths.assets().join("indexes").exists());
    assert!(saved.join("objects").is_dir());

    std::fs::rename(paths.assets(), temp.path().join("preserved-assets")).unwrap();
    std::fs::rename(&saved, paths.assets()).unwrap();
    install_asset_fixture(
        &paths,
        db.clone(),
        &server,
        "assets-retry",
        "held-index",
        BODY,
        (BODY.len(), fixture_sha1(BODY)),
    )
    .await
    .unwrap();
    assert!(storage::load(&db, 1.into()).await.unwrap().is_some());
    assert_eq!(
        std::fs::read(paths.assets().join("indexes/held-index.json")).unwrap(),
        BODY.as_bytes()
    );
}

#[cfg(unix)]
#[async_std::test]
async fn runtime_blob_store_keeps_the_admitted_libraries_directory() {
    let (temp, paths, _, _) = empty_installation().await;
    let workspace = InstallWorkspace::create(&paths, 1.into()).await.unwrap();
    let store = workspace.open_blob_store().unwrap();
    assert!(store.try_access().is_ok());

    let saved = temp.path().join("saved-libraries");
    std::fs::rename(paths.libraries(), &saved).unwrap();
    std::fs::create_dir_all(paths.libraries().join("blobs")).unwrap();
    std::fs::write(
        paths.libraries().join("blobs/existing"),
        b"independent store",
    )
    .unwrap();

    assert!(store.try_access().is_err());
    assert!(workspace.open_blob_store().is_err());
    assert!(!paths.libraries().join("blobs/.sonata-access.lock").exists());
    assert_eq!(
        std::fs::read(paths.libraries().join("blobs/existing")).unwrap(),
        b"independent store"
    );

    std::fs::rename(paths.libraries(), temp.path().join("preserved-libraries")).unwrap();
    std::fs::rename(&saved, paths.libraries()).unwrap();
    assert!(store.try_access().is_ok());
    workspace.cleanup_failed().await.unwrap();
}

#[cfg(unix)]
#[async_std::test]
async fn failed_processor_persists_readable_log_after_workspace_cleanup() {
    use crate::{java::model::JavaRuntime, modloader::model::MetadataPin};
    use sha1::{Digest, Sha1};
    use std::{
        io::{Cursor, Write},
        os::unix::fs::PermissionsExt,
    };

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    let (temp, paths, _, mut catalog) = empty_installation().await;
    let db = Arc::new(
        Database::init(&format!(
            "sqlite://{}",
            temp.path().join("fixture.sqlite").display()
        ))
        .await
        .unwrap(),
    );
    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,loader_version,manifest_url,meta_provider)
         VALUES(1,'test','test','1.20.1','forge','fixture','https://example.invalid/unused','mojang')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    retention::attach(db.clone(), paths.libraries().clone(), Cancel::new())
        .await
        .unwrap();

    let server = httpmock::MockServer::start();
    const ASSETS: &str = r#"{"objects":{}}"#;
    let _assets = server.mock(|when, then| {
        when.path("/assets.json");
        then.status(200).body(ASSETS);
    });
    let _manifest = server.mock(|when, then| {
        when.path("/version.json");
        then.status(200).json_body(json!({
            "mainClass": "fixture.Main",
            "javaVersion": {"majorVersion": 17},
            "assetIndex": {
                "id": "fixture-assets",
                "url": server.url("/assets.json"),
                "sha1": fixture_sha1(ASSETS),
                "size": ASSETS.len(),
            },
        }));
    });

    let processor = zip(&[(
        "META-INF/MANIFEST.MF",
        b"Manifest-Version: 1.0\nMain-Class: fixture.Processor\n",
    )]);
    let profile = json!({
        "spec": 1,
        "minecraft": "1.20.1",
        "json": "/version.json",
        "libraries": [{"name": "fixture:processor:1"}],
        "processors": [{"jar": "fixture:processor:1"}],
    });
    let patch = json!({"inheritsFrom": "1.20.1", "mainClass": "fixture.Main"});
    let installer = zip(&[
        (
            "install_profile.json",
            &serde_json::to_vec(&profile).unwrap(),
        ),
        ("version.json", &serde_json::to_vec(&patch).unwrap()),
        ("maven/fixture/processor/1/processor-1.jar", &processor),
    ]);
    let sha1 = format!("{:x}", Sha1::digest(&installer));
    let _download = server.mock(|when, then| {
        when.path("/installer.jar");
        then.status(200).body(installer);
    });

    let cache = |url: String, value: serde_json::Value| {
        let bytes = serde_json::to_vec(&value).unwrap();
        files::atomic_write(
            &catalog
                .repository
                .cache
                .join(format!("{}.json", files::sha256(url.as_bytes()))),
            &bytes,
        )
        .unwrap();
        MetadataPin {
            url,
            sha256: files::sha256(&bytes),
        }
    };
    let component_pin = cache(
        "https://meta.prismlauncher.org/v1/net.minecraftforge/fixture.json".into(),
        json!({
            "mainClass": "io.github.zekerzhayard.forgewrapper.installer.Main",
            "mavenFiles": [{
                "name": "fixture:loader:1:installer",
                "downloads": {"artifact": {"url": server.url("/installer.jar"), "sha1": sha1}},
            }],
        }),
    );
    let index_pin = cache(
        "https://meta.prismlauncher.org/v1/net.minecraftforge/index.json".into(),
        json!({
            "formatVersion": 1,
            "uid": "net.minecraftforge",
            "versions": [{
                "version": "fixture",
                "sha256": component_pin.sha256,
                "requires": [{"uid": "net.minecraft", "equals": "1.20.1"}],
            }],
        }),
    );
    catalog.repository = catalog.repository.pinned(&[component_pin, index_pin]);

    let java = temp.path().join("failing-java");
    std::fs::write(
        &java,
        "#!/bin/sh\nprintf 'fatal stacktrace: simulated processor crash\\n' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = Arc::new(JavaRuntime {
        id: 1,
        major: 17,
        version: "17".into(),
        arch: None,
        exec_path: java.to_string_lossy().into_owned(),
        home_path: String::new(),
        vendor: None,
        source: Default::default(),
    });
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("instance.install".into(), vec![]);
    let cancel = Cancel::new();
    let java_use = crate::java::managed::process::JavaRetention::new(
        db.clone(),
        paths.java_runtimes().clone(),
    )
    .begin(&cancel)
    .await
    .unwrap();

    let request = InstallRequest {
        meta_provider: MetaProvider::Mojang,
        manifest_url: server.url("/version.json"),
        loader: LoaderSpec {
            kind: LoaderKind::Forge,
            version: Some("fixture".into()),
        },
        ..vanilla_request()
    };
    let context = InstallContext {
        paths: &paths,
        db: db.clone(),
        catalog: &catalog,
        modloader_java_runtimes: &[runtime],
        java_use: &java_use,
        op: &op,
        cancel: &cancel,
    };

    let err = install::execute(&request, &context).await.unwrap_err();
    java_use.finish(true);
    op.finish(Outcome::Failed);

    let InitError::Loader(ModloaderError::Processor(detail)) = err else {
        panic!("unexpected error: {err:?}");
    };
    assert!(
        !detail.contains("exit exit"),
        "duplicate exit prefix in error: {detail}"
    );
    assert!(
        detail.contains("fatal stacktrace: simulated processor crash"),
        "missing inline tail preview: {detail}"
    );
    assert_eq!(
        Directory::open(&paths.libraries().join("instances/1"))
            .unwrap()
            .entry_names()
            .unwrap()
            .len(),
        0,
        "failed generation directory must be cleaned up"
    );

    let after_log = detail.split("; log ").nth(1).expect("log path segment");
    let log_path_str = after_log.split(": ").next().unwrap();
    let log_path = std::path::Path::new(log_path_str);
    assert!(
        log_path.starts_with(paths.root().join("logs/installer")),
        "unexpected persisted log path: {}",
        log_path.display()
    );
    assert!(
        log_path.is_file(),
        "persisted log path does not exist: {}",
        log_path.display()
    );
    assert_eq!(
        std::fs::read_to_string(log_path).unwrap(),
        "fatal stacktrace: simulated processor crash\n"
    );
}
