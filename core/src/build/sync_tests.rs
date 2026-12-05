use std::{fs, path::Path, sync::Arc};

use chrono::{DateTime, Utc};
use httpmock::{Method::GET, MockServer};
use sha2::{Digest, Sha256};

use crate::{
    build::{
        model::{
            BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
            JavaRequirement, LoaderRequirement, SyncState,
        },
        provider::StaticManifestProvider,
        service::BuildService,
        storage::{manifest_document_sha256, BuildStore, DbBuildStore},
        sync,
        verify::Unverified,
    },
    bus::EventBus,
    data::{
        config::Config, db::Database, layout::LauncherPaths, registry::operation::OperationRegistry,
    },
    instance::model::InstanceId,
    modloader::model::LoaderKind,
    utils::{cancellation::Cancellation, files::directory::Directory},
};

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn stamp() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-05-04T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn file(path: &str, bytes: &[u8], url: &str) -> BuildFile {
    BuildFile {
        path: BuildPath::new(path).unwrap(),
        sha256: sha256(bytes),
        size: bytes.len() as u64,
        url: url.to_string(),
    }
}

fn manifest(files: Vec<BuildFile>, generated_at: DateTime<Utc>) -> BuildManifest {
    let bytes = files.iter().map(|file| file.size).sum();
    BuildManifest {
        build: BuildKey::new("pack-1.21").unwrap(),
        game_version: "1.21.4".into(),
        loader: LoaderRequirement {
            kind: LoaderKind::Vanilla,
            version: String::new(),
        },
        java: JavaRequirement {
            majors: vec![21],
            allow_newer: true,
        },
        totals: BuildTotals {
            files: files.len() as u64,
            bytes,
        },
        files,
        cleanup: vec![CleanupRule {
            folder: BuildPath::new("mods").unwrap(),
            strict: true,
        }],
        generated_at,
        signature: None,
    }
}

async fn fixture(
    manifest: &BuildManifest,
) -> (
    tempfile::TempDir,
    Arc<Database>,
    Arc<LauncherPaths>,
    InstanceId,
    Arc<BuildService>,
) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Arc::new(
        LauncherPaths::resolve(&Config {
            root_override: Some(temp.path().into()),
            ..Config::init()
        })
        .await
        .unwrap(),
    );
    let db = Arc::new(Database::init_path(paths.cache_db()).await.unwrap());
    let bus = EventBus::new(64);
    let operations = Arc::new(OperationRegistry::new(bus.clone()));
    let service = Arc::new(BuildService::new(
        db.clone(),
        paths.clone(),
        bus,
        operations,
        None,
        Arc::new(Unverified),
    ));

    sqlx::query(
        "INSERT INTO instances(id,name,dir,version,loader,manifest_url,meta_provider)
         VALUES(1,'Fixture','fixture','1.21.4','vanilla','https://example.invalid','prism')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let instance = InstanceId::from(1);

    let store = DbBuildStore::new(db.clone());
    store
        .attach(
            instance,
            manifest,
            &manifest_document_sha256(manifest).unwrap(),
        )
        .await
        .unwrap();

    (temp, db, paths, instance, service)
}

fn client_root(paths: &LauncherPaths) -> std::path::PathBuf {
    paths.instances().join("fixture")
}

fn write(root: &Path, relative: &str, bytes: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[async_std::test]
async fn sync_downloads_what_the_first_pass_found_incomplete_and_records_only_verified_files() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/mods/a.jar");
        then.status(200).body("alpha");
    });
    server.mock(|when, then| {
        when.method(GET).path("/mods/b.jar");
        then.status(200).body("bravo");
    });
    let files = vec![
        file("mods/a.jar", b"alpha", &server.url("/mods/a.jar")),
        file("mods/b.jar", b"bravo", &server.url("/mods/b.jar")),
        file(
            "config/options.txt",
            b"gamma",
            "https://example.invalid/options.txt",
        ),
    ];
    let manifest = manifest(files, stamp());
    let (temp, db, paths, instance, service) = fixture(&manifest).await;
    let root = client_root(&paths);
    fs::create_dir_all(root.join("mods")).unwrap();
    write(&root, "mods/b.jar", "wrong bytes");
    write(&root, "mods/evil.jar", "foreign");
    write(&root, "config/options.txt", "gamma");
    let provider = StaticManifestProvider(manifest.clone());

    let report = service.sync(instance, &provider).await.unwrap();

    assert_eq!(report.removed_files, 1, "the foreign mod went");
    assert_eq!(report.already_verified, 1, "options.txt already answered");
    assert_eq!(report.downloaded, 2);
    assert_eq!(report.bytes, 10);
    assert!(!root.join("mods/evil.jar").exists());
    assert_eq!(fs::read(root.join("mods/a.jar")).unwrap(), b"alpha");
    assert_eq!(fs::read(root.join("mods/b.jar")).unwrap(), b"bravo");

    let installation = service.installation(instance).await.unwrap().unwrap();
    assert_eq!(installation.state, SyncState::Verified);
    assert_eq!(
        (installation.verified_files, installation.verified_bytes),
        (3, 15)
    );
    assert!(installation.synced_at.is_some());

    let stored: Vec<String> =
        sqlx::query_scalar("SELECT relative_path FROM build_sync_files ORDER BY relative_path")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        vec![
            "config/options.txt".to_string(),
            "mods/a.jar".to_string(),
            "mods/b.jar".to_string()
        ]
    );

    drop(temp);
}

#[async_std::test]
async fn the_gate_refuses_before_a_pass_and_allows_after_the_verified_commit() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/mods/a.jar");
        then.status(200).body("alpha");
    });
    let files = vec![file("mods/a.jar", b"alpha", &server.url("/mods/a.jar"))];
    let manifest = manifest(files, stamp());
    let (_temp, _db, paths, instance, service) = fixture(&manifest).await;
    fs::create_dir_all(client_root(&paths)).unwrap();
    let provider = StaticManifestProvider(manifest.clone());
    let gate = service.launch_gate();

    let refusal = gate
        .allow(instance)
        .await
        .expect("missing is not launchable");
    assert!(refusal.reason.contains("missing"), "{}", refusal.reason);

    service.sync(instance, &provider).await.unwrap();
    assert!(
        gate.allow(instance).await.is_none(),
        "verified is launchable"
    );

    // A later provider revision makes the recorded pass stale even though the
    // install row still says `verified`.
    let mut newer = manifest.clone();
    newer.generated_at = DateTime::parse_from_rfc3339("2026-05-05T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let status = service
        .sync_status(instance, &StaticManifestProvider(newer.clone()))
        .await
        .unwrap();
    assert_eq!(status.state, SyncState::Stale);
    assert_ne!(status.revision, status.current_revision);
    let refusal = gate
        .allow(instance)
        .await
        .expect("a newer served revision is not launchable");
    assert!(
        refusal.reason.contains("verified for"),
        "{}",
        refusal.reason
    );
}

#[async_std::test]
async fn a_failed_download_leaves_the_installation_stale_and_unlaunchable() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/mods/a.jar");
        then.status(200).body("tampered");
    });
    let files = vec![file("mods/a.jar", b"alpha", &server.url("/mods/a.jar"))];
    let manifest = manifest(files, stamp());
    let (_temp, _db, paths, instance, service) = fixture(&manifest).await;
    fs::create_dir_all(client_root(&paths)).unwrap();
    let provider = StaticManifestProvider(manifest.clone());

    let error = service.sync(instance, &provider).await.unwrap_err();
    assert!(error.to_string().contains("build sync"), "{error:?}");
    let installation = service.installation(instance).await.unwrap().unwrap();
    assert_eq!(installation.state, SyncState::Stale);
    assert!(service.launch_gate().allow(instance).await.is_some());
}

#[async_std::test]
async fn verify_distinguishes_missing_mismatched_and_verified_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("client");
    fs::create_dir_all(root.join("mods")).unwrap();
    fs::write(root.join("mods/verified.jar"), "alpha").unwrap();
    fs::write(root.join("mods/wrong.jar"), "not bravo").unwrap();
    let client = Directory::open_child_of(&root, false).unwrap().unwrap();
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin(
        "verify".into(),
        vec![crate::data::registry::operation::message::stage::OperationStage::VerifyFiles],
    );
    let files = vec![
        file("mods/verified.jar", b"alpha", "https://example.invalid/a"),
        file("mods/wrong.jar", b"bravo", "https://example.invalid/b"),
        file("mods/missing.jar", b"charlie", "https://example.invalid/c"),
    ];
    let manifest = manifest(files, stamp());

    let found = sync::verify(
        InstanceId::from(1),
        &client,
        &manifest,
        &op,
        crate::data::registry::operation::message::stage::OperationStage::VerifyFiles,
        &Cancellation::new(),
    )
    .unwrap();

    assert_eq!(found.verified.len(), 1);
    assert_eq!(found.verified[0].path.as_str(), "mods/verified.jar");
    assert_eq!(found.incomplete.len(), 2);
    assert!(found
        .incomplete
        .iter()
        .any(|incomplete| matches!(incomplete, sync::Incomplete::Missing { file } if file.path.as_str() == "mods/missing.jar")));
    assert!(found.incomplete.iter().any(|incomplete| {
        matches!(incomplete, sync::Incomplete::Mismatched { file, .. } if file.path.as_str() == "mods/wrong.jar")
    }));
}
