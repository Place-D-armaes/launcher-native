use std::{collections::HashMap, time::Duration};

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::json;
use uuid::Uuid;

use crate::{
    data::layout::LauncherPaths,
    instance::{
        launch::{
            args::offline_uuid,
            identity::{LaunchIdentity, ServerTarget},
            resolved::{prepare, prepare_legacy},
        },
        model::InstanceRecord,
        settings::EffectiveSettings,
    },
    java::model::JavaRuntime,
    modloader::model::{LoaderKind, LoaderSpec},
    utils::secret::SecretString,
    version::rules::RuleContext,
};

fn java() -> JavaRuntime {
    JavaRuntime {
        id: 1,
        major: 17,
        version: "17".into(),
        arch: None,
        exec_path: "java".into(),
        home_path: String::new(),
        vendor: None,
        source: Default::default(),
    }
}

fn settings() -> EffectiveSettings {
    EffectiveSettings {
        java_runtime: Some(1),
        memory_min: 512,
        memory_max: 2048,
        jvm_args: Vec::new(),
    }
}

fn record(version: &str) -> InstanceRecord {
    InstanceRecord {
        id: 1.into(),
        name: "Example".into(),
        dir: "Example".into(),
        version: version.into(),
        loader: LoaderKind::Vanilla,
        loader_version: None,
        manifest_url: String::new(),
        meta_provider: "prism".into(),
    }
}

#[test]
fn the_default_identity_is_the_offline_player() {
    let identity = LaunchIdentity::default();
    assert_eq!(identity.username(), "Player");
    assert_eq!(
        identity.uuid().hyphenated().to_string(),
        offline_uuid("Player")
    );
    assert!(identity.server().is_none());
    assert!(!identity.is_expired(Utc::now() + ChronoDuration::days(3650)));
    assert!(identity.remaining(Utc::now()).is_none());

    let mut variables = HashMap::new();
    let mut context = RuleContext::host();
    identity.apply(&mut variables, &mut context).unwrap();
    assert_eq!(variables["auth_player_name"], "Player");
    assert_eq!(variables["auth_uuid"], offline_uuid("Player"));
    assert!(variables["auth_access_token"].is_empty());
    assert!(variables["auth_session"].is_empty());
}

#[test]
fn a_ticket_fills_the_auth_placeholders_and_never_appears_in_debug() {
    let secret = "session-ticket-that-must-not-render";
    let identity = LaunchIdentity::ticket(
        "Qeatrix",
        Uuid::new_v4(),
        SecretString::new(secret),
        Duration::from_secs(120),
        Some(ServerTarget::new("mc.example.com", 25565).unwrap()),
    );

    let mut variables = HashMap::new();
    let mut context = RuleContext::host();
    identity.apply(&mut variables, &mut context).unwrap();
    assert_eq!(variables["auth_player_name"], "Qeatrix");
    assert_eq!(variables["auth_access_token"], secret);
    assert_eq!(variables["auth_session"], secret);

    let rendered = format!("{identity:?}");
    assert!(!rendered.contains(secret));
    assert!(rendered.contains("<redacted>"));
    assert_eq!(identity.server().unwrap().address(), "mc.example.com:25565");
}

#[test]
fn a_ticket_expires_and_reports_time_left() {
    let now = Utc::now();
    let identity = LaunchIdentity::ticket(
        "Qeatrix",
        Uuid::new_v4(),
        SecretString::new("ticket"),
        Duration::from_secs(90),
        None,
    );

    assert!(!identity.is_expired(now));
    let left = identity.remaining(now).expect("an expiring identity");
    assert!(left <= Duration::from_secs(90));
    assert!(left >= Duration::from_secs(88));
    assert!(identity.is_expired(now + ChronoDuration::seconds(91)));
}

#[test]
fn a_server_target_rejects_whitespace_and_control_characters() {
    for host in ["", "mc example.com", "mc\nexample.com", "mc\texample.com"] {
        assert!(
            ServerTarget::new(host, 25565).is_err(),
            "{host:?} was accepted"
        );
    }
    let v6 = ServerTarget::new("::1", 25565).unwrap();
    assert_eq!(v6.address(), "[::1]:25565");
}

#[async_std::test]
async fn a_legacy_manifest_appends_the_server_once() {
    let temp = tempfile::tempdir().unwrap();
    let paths = LauncherPaths::resolve(&crate::Config {
        root_override: Some(temp.path().into()),
        ..crate::Config::init()
    })
    .await
    .unwrap();
    let rec = record("1.7.10");
    let manifest = json!({
        "assetIndex": {"id": "legacy"},
        "mainClass": "net.minecraft.launchwrapper.Launch",
        "javaVersion": {"majorVersion": 17},
        "minecraftArguments": "--gameDir ${game_directory}"
    });
    let server = ServerTarget::new("mc.example.com", 25565).unwrap();
    let identity = LaunchIdentity::ticket(
        "Qeatrix",
        Uuid::new_v4(),
        SecretString::new("ticket"),
        Duration::from_secs(120),
        Some(server),
    );

    let command = prepare_legacy(
        &rec,
        &settings(),
        &java(),
        &paths,
        manifest,
        Vec::new(),
        &identity,
    )
    .await
    .unwrap();
    let tail = &command.args[command.args.len() - 4..];
    assert_eq!(tail, ["--server", "mc.example.com", "--port", "25565"]);
}

#[async_std::test]
async fn a_modern_manifest_resolves_quick_play_to_the_server_or_to_empty() {
    let temp = tempfile::tempdir().unwrap();
    let paths = LauncherPaths::resolve(&crate::Config {
        root_override: Some(temp.path().into()),
        ..crate::Config::init()
    })
    .await
    .unwrap();
    let rec = record("1.21.1");
    let manifest = json!({
        "assetIndex": {"id": "17"},
        "mainClass": "Example",
        "javaVersion": {"majorVersion": 17},
        "arguments": {
            "game": [
                "--quickPlayMultiplayer", "${quickPlayMultiplayer}"
            ]
        }
    });

    let offline = prepare(
        &rec,
        &settings(),
        &java(),
        &paths,
        crate::instance::init::model::InstalledProfile {
            format_version: 1,
            minecraft: rec.version.clone(),
            loader: LoaderSpec::vanilla(),
            manifest: manifest.clone(),
            java: crate::java::policy::JavaPolicy {
                majors: vec![17],
                allow_newer: false,
            },
            libraries_root: std::path::PathBuf::new(),
            artifacts: Vec::new(),
            metadata: Vec::new(),
        },
        &LaunchIdentity::default(),
    )
    .await
    .unwrap();
    let index = offline
        .args
        .iter()
        .position(|arg| arg == "--quickPlayMultiplayer")
        .expect("the manifest's game argument");
    assert_eq!(offline.args[index + 1], "");

    let identity = LaunchIdentity::ticket(
        "Qeatrix",
        Uuid::new_v4(),
        SecretString::new("ticket"),
        Duration::from_secs(120),
        Some(ServerTarget::new("mc.example.com", 25565).unwrap()),
    );
    let command = prepare(
        &rec,
        &settings(),
        &java(),
        &paths,
        crate::instance::init::model::InstalledProfile {
            format_version: 1,
            minecraft: rec.version.clone(),
            loader: LoaderSpec::vanilla(),
            manifest,
            java: crate::java::policy::JavaPolicy {
                majors: vec![17],
                allow_newer: false,
            },
            libraries_root: std::path::PathBuf::new(),
            artifacts: Vec::new(),
            metadata: Vec::new(),
        },
        &identity,
    )
    .await
    .unwrap();
    let index = command
        .args
        .iter()
        .position(|arg| arg == "--quickPlayMultiplayer")
        .expect("the manifest's game argument");
    assert_eq!(command.args[index + 1], "mc.example.com:25565");
}

#[async_std::test]
async fn a_prism_quick_play_trait_manifest_passes_quick_play_multiplayer() {
    let temp = tempfile::tempdir().unwrap();
    let paths = LauncherPaths::resolve(&crate::Config {
        root_override: Some(temp.path().into()),
        ..crate::Config::init()
    })
    .await
    .unwrap();
    let rec = record("26.3");
    let manifest = json!({
        "assetIndex": {"id": "34"},
        "mainClass": "net.minecraft.client.main.Main",
        "compatibleJavaMajors": [17],
        "+traits": [
            "XR:Initial",
            "feature:is_quick_play_multiplayer"
        ],
        "arguments": {
            "game": ["--username", "${auth_player_name}"],
            "jvm": []
        }
    });
    let identity = LaunchIdentity::ticket(
        "Melicta",
        Uuid::new_v4(),
        SecretString::new("ticket"),
        Duration::from_secs(120),
        Some(
            ServerTarget::new("95.31.3.201", 25565)
                .unwrap()
                .with_name("Ванилла"),
        ),
    );
    let command = prepare(
        &rec,
        &settings(),
        &java(),
        &paths,
        crate::instance::init::model::InstalledProfile {
            format_version: 1,
            minecraft: rec.version.clone(),
            loader: LoaderSpec::vanilla(),
            manifest,
            java: crate::java::policy::JavaPolicy {
                majors: vec![17],
                allow_newer: false,
            },
            libraries_root: std::path::PathBuf::new(),
            artifacts: Vec::new(),
            metadata: Vec::new(),
        },
        &identity,
    )
    .await
    .unwrap();
    let tail = &command.args[command.args.len() - 2..];
    assert_eq!(tail, ["--quickPlayMultiplayer", "95.31.3.201:25565"]);
}
