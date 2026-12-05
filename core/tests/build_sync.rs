//! A real external consumer of the build subsystem, holding its own provider
//! adapter and the API_SPEC wire shapes.
//!
//! This test proves the contract a project launcher depends on: a provider
//! answers with a manifest, core removes what the strict folders do not declare,
//! fetches what the first pass found missing or wrong, proves the result again,
//! and only then lets a launch through the gate.

use std::{fs, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use httpmock::{Method::GET, MockServer};
use sha2::{Digest, Sha256};
use sonata_launcher_core::{
    account::provider::ProviderError,
    build::{
        error::BuildError,
        model::{
            BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
            JavaRequirement, LoaderRequirement, SyncState,
        },
        provider::{InstallSource, ManifestProvider},
        verify::ManifestVerification,
    },
    instance::{error::InstanceError, launch::identity::LaunchIdentity},
    version::provider::MetaProvider,
    Config, GlobalState,
};

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn stamp() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-15T11:30:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn build_file(path: &str, bytes: &[u8], url: &str) -> BuildFile {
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
        build: BuildKey::new("server1").unwrap(),
        game_version: "1.7.10".into(),
        loader: LoaderRequirement {
            kind: sonata_launcher_core::modloader::model::LoaderKind::Forge,
            version: "10.13.4.1614".into(),
        },
        java: JavaRequirement {
            majors: vec![8],
            allow_newer: true,
        },
        totals: BuildTotals {
            files: files.len() as u64,
            bytes,
        },
        files,
        cleanup: vec![
            CleanupRule {
                folder: BuildPath::new("mods").unwrap(),
                strict: true,
            },
            CleanupRule {
                folder: BuildPath::new("config").unwrap(),
                strict: false,
            },
        ],
        generated_at,
        signature: Some(sonata_launcher_core::build::model::ManifestSignature {
            hex: "a0".repeat(64),
        }),
    }
}

struct ApiAdapter {
    manifest: BuildManifest,
    install_source: InstallSource,
}

#[async_trait]
impl ManifestProvider for ApiAdapter {
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError> {
        if self.manifest.build != *build {
            return Err(ProviderError::Transport(format!(
                "the project API has no build {build}"
            )));
        }
        Ok(self.manifest.clone())
    }

    async fn install_source(
        &self,
        _manifest: &BuildManifest,
    ) -> Result<InstallSource, ProviderError> {
        Ok(self.install_source.clone())
    }
}

fn isolated_config(root: &std::path::Path) -> Config {
    Config {
        root_override: Some(root.to_owned()),
        discover_java_on_startup: false,
        manifest_verification: Some(ManifestVerification::Unverified),
        ..Config::init()
    }
}

#[async_std::test]
async fn a_provider_build_is_reconciled_then_launchable_and_a_new_revision_is_not() {
    // Integration tests link the library without `cfg!(test)`; the download
    // layer stays HTTPS-only unless this explicit test escape hatch is set.
    std::env::set_var(sonata_launcher_core::utils::download::TEST_LOCAL_HTTP, "1");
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
        build_file("mods/a.jar", b"alpha", &server.url("/mods/a.jar")),
        build_file("mods/b.jar", b"bravo", &server.url("/mods/b.jar")),
        build_file(
            "config/options.txt",
            b"gamma",
            "https://example.invalid/options.txt",
        ),
    ];
    let manifest = manifest(files, stamp());
    let provider = ApiAdapter {
        manifest: manifest.clone(),
        install_source: InstallSource {
            meta_provider: MetaProvider::Prism,
            manifest_url: "https://example.invalid/1.7.10.json".into(),
        },
    };

    let root = tempfile::tempdir().unwrap();
    let config = isolated_config(root.path());
    let paths = Arc::new(
        sonata_launcher_core::data::layout::LauncherPaths::resolve(&config)
            .await
            .unwrap(),
    );
    let core = GlobalState::new(config).await.unwrap();
    let builds = core.builds();

    let installation = builds.provision(&provider, &manifest.build).await.unwrap();
    let instance = installation.instance;

    // A build is not a user instance: the only path between them is provision,
    // and the directory it reports is owned by the build key.
    assert_eq!(installation.state, SyncState::Missing);

    // Planting what the server's players would have: a foreign jar the manifest
    // does not declare, a tampered declared file, and one correct file.
    let client = paths.instances().join("server1");
    fs::create_dir_all(client.join("mods")).unwrap();
    fs::create_dir_all(client.join("config")).unwrap();
    fs::write(client.join("mods/evil.jar"), "foreign").unwrap();
    fs::write(client.join("mods/b.jar"), "tampered").unwrap();
    fs::write(client.join("config/options.txt"), "gamma").unwrap();

    let identity = LaunchIdentity::default();
    match core.instances().launch_with(instance, &identity).await {
        Err(InstanceError::LaunchRefused { reason, .. }) => {
            assert!(reason.contains("missing"), "{reason}");
        }
        other => panic!("a build that never synced is not launchable: {other:?}"),
    }

    let report = builds.sync(instance, &provider).await.unwrap();
    assert_eq!(report.removed_files, 1);
    assert_eq!(report.already_verified, 1);
    assert_eq!(report.downloaded, 2);
    assert_eq!(report.bytes, 10);

    assert!(!client.join("mods/evil.jar").exists());
    assert_eq!(fs::read(client.join("mods/a.jar")).unwrap(), b"alpha");
    assert_eq!(fs::read(client.join("mods/b.jar")).unwrap(), b"bravo");
    assert_eq!(
        fs::read(client.join("config/options.txt")).unwrap(),
        b"gamma"
    );

    let recorded = builds.installation(instance).await.unwrap().unwrap();
    assert_eq!(recorded.state, SyncState::Verified);

    // The gate now allows the launch. This fixture has no installed game
    // profile, so the launch itself stops later; what matters is that it is no
    // longer refused for build reasons.
    match core.instances().launch_with(instance, &identity).await {
        Err(InstanceError::LaunchRefused { .. }) => {
            panic!("a verified build was refused by the gate")
        }
        _ => {}
    }

    // A provider that now serves a newer revision makes the recorded pass
    // stale: status says so, and the gate refuses until the host syncs again.
    let mut newer = manifest.clone();
    newer.generated_at = stamp() + chrono::Duration::seconds(1);
    let newer_provider = ApiAdapter {
        manifest: newer.clone(),
        install_source: provider.install_source.clone(),
    };
    let status = builds.sync_status(instance, &newer_provider).await.unwrap();
    assert_eq!(status.state, SyncState::Stale);
    assert_ne!(status.revision, status.current_revision);

    match core.instances().launch_with(instance, &identity).await {
        Err(InstanceError::LaunchRefused { id, reason }) => {
            assert_eq!(id, instance);
            assert!(reason.contains("verified for"), "{reason}");
        }
        other => panic!("a stale build must be refused, got {other:?}"),
    }

    match builds.sync(instance, &newer_provider).await {
        Ok(report) => assert_eq!(report.revision, newer.revision()),
        Err(error) => panic!("the newer revision must reconcile: {error}"),
    }
    match core.instances().launch_with(instance, &identity).await {
        Err(InstanceError::LaunchRefused { .. }) => panic!("the resynced build was refused"),
        _ => {}
    }

    core.shutdown().await;
    drop(paths);
}

#[async_std::test]
async fn a_provider_that_serves_the_wrong_bytes_never_verifies() {
    std::env::set_var(sonata_launcher_core::utils::download::TEST_LOCAL_HTTP, "1");
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/mods/a.jar");
        then.status(200).body("not alpha at all");
    });

    let files = vec![build_file(
        "mods/a.jar",
        b"alpha",
        &server.url("/mods/a.jar"),
    )];
    let manifest = manifest(files, stamp());
    let provider = ApiAdapter {
        manifest: manifest.clone(),
        install_source: InstallSource {
            meta_provider: MetaProvider::Prism,
            manifest_url: "https://example.invalid/1.7.10.json".into(),
        },
    };

    let root = tempfile::tempdir().unwrap();
    let config = isolated_config(root.path());
    let paths = Arc::new(
        sonata_launcher_core::data::layout::LauncherPaths::resolve(&config)
            .await
            .unwrap(),
    );
    let core = GlobalState::new(config).await.unwrap();
    let builds = core.builds();
    let installation = builds.provision(&provider, &manifest.build).await.unwrap();
    let client = paths.instances().join("server1");
    fs::create_dir_all(client.join("mods")).unwrap();

    let error = builds
        .sync(installation.instance, &provider)
        .await
        .unwrap_err();
    assert!(matches!(error, BuildError::Sync(_)), "{error:?}");
    let recorded = builds
        .installation(installation.instance)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorded.state, SyncState::Stale);
    match core
        .instances()
        .launch_with(installation.instance, &LaunchIdentity::default())
        .await
    {
        Err(InstanceError::LaunchRefused { .. }) => {}
        other => panic!("a failed sync must leave the build refused, got {other:?}"),
    }

    core.shutdown().await;
}
