use chrono::{DateTime, Utc};

use crate::{
    build::{
        error::BuildError,
        model::{
            BuildFile, BuildKey, BuildManifest, BuildPath, BuildTotals, CleanupRule,
            JavaRequirement, LoaderRequirement, ManifestSignature,
        },
        verify::{
            Ed25519Verifier, ManifestVerification, ManifestVerifier, Unverified, VerifyError,
        },
    },
    data::config::Config,
    modloader::model::LoaderKind,
};

/// The public key and the signature of `fixture_manifest()` over its canonical bytes.
/// The secret half of that pair exists only in the signer that produced it.
const PUBLIC_KEY_HEX: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
const SIGNATURE_HEX: &str = "8f9ac2d6d424a2bf431a17912877c5d0ff8cd3c2b1fd8b07734e710b2671db07ba38ae3a1b555f92583dbffdab056db85ae23db875d71c5a10e4a3b68c26d30d";

fn stamp() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-05-04T12:00:00Z")
        .expect("fixture time")
        .with_timezone(&Utc)
}

/// A digest with a letter in it, so uppercasing one is a change.
fn digest(seed: u64) -> String {
    format!("{seed:063x}f")
}

fn file(path: &str, seed: u64, size: u64) -> BuildFile {
    BuildFile {
        path: BuildPath::new(path).expect("fixture path"),
        sha256: digest(seed),
        size,
        url: format!("https://provider.invalid/{path}"),
    }
}

fn fixture_manifest() -> BuildManifest {
    BuildManifest {
        build: BuildKey::new("pack-1.21").expect("fixture key"),
        game_version: "1.21.4".to_string(),
        loader: LoaderRequirement {
            kind: LoaderKind::Fabric,
            version: "0.16.9".to_string(),
        },
        java: JavaRequirement {
            majors: vec![21],
            allow_newer: true,
        },
        files: vec![
            file("mods/tweaks.jar", 1, 2048),
            file("config/options.txt", 2, 512),
            file("mods/Core.jar", 3, 1024),
        ],
        cleanup: vec![CleanupRule {
            folder: BuildPath::new("mods").expect("fixture folder"),
            strict: true,
        }],
        totals: BuildTotals {
            files: 3,
            bytes: 3584,
        },
        generated_at: stamp(),
        signature: None,
    }
}

fn signed() -> BuildManifest {
    let mut manifest = fixture_manifest();
    manifest.signature = Some(ManifestSignature {
        hex: SIGNATURE_HEX.to_string(),
    });
    manifest
}

/// The same manifest as a document that lists its fields in the opposite order.
fn reordered_json(manifest: &BuildManifest) -> String {
    let files: Vec<String> = manifest
        .files
        .iter()
        .map(|entry| {
            format!(
                "{{\"url\":{:?},\"size\":{},\"sha256\":{:?},\"path\":{:?}}}",
                entry.url,
                entry.size,
                entry.sha256,
                entry.path.as_str()
            )
        })
        .collect();
    let cleanup: Vec<String> = manifest
        .cleanup
        .iter()
        .map(|rule| {
            format!(
                "{{\"strict\":{},\"folder\":{:?}}}",
                rule.strict,
                rule.folder.as_str()
            )
        })
        .collect();
    let majors: Vec<String> = manifest
        .java
        .majors
        .iter()
        .map(|major| major.to_string())
        .collect();

    format!(
        "{{\"signature\":null,\"generated_at\":\"2026-05-04T12:00:00Z\",\"totals\":\
         {{\"bytes\":{},\"files\":{}}},\"cleanup\":[{}],\"files\":[{}],\"java\":\
         {{\"allow_newer\":{},\"majors\":[{}]}},\"loader\":{{\"version\":{:?},\"kind\":\"{}\"}},\
         \"game_version\":{:?},\"build\":{:?}}}",
        manifest.totals.bytes,
        manifest.totals.files,
        cleanup.join(","),
        files.join(","),
        manifest.java.allow_newer,
        majors.join(","),
        manifest.loader.version,
        manifest.loader.kind.as_str(),
        manifest.game_version,
        manifest.build.as_str(),
    )
}

fn refused(manifest: &BuildManifest, expected: &str) {
    let error = manifest.validate().expect_err("the manifest was accepted");
    let BuildError::Invalid { reason } = &error else {
        panic!("not a validation refusal: {error:?}");
    };
    assert!(reason.contains(expected), "{reason}");
}

/// A `BuildPath` without its constructor, which is how a deserializer builds one.
fn smuggled(path: &str) -> BuildPath {
    serde_json::from_str::<BuildPath>(&serde_json::to_string(path).expect("fixture path"))
        .expect("fixture path")
}

#[test]
fn a_manifest_a_provider_would_send_is_accepted() {
    fixture_manifest()
        .validate()
        .expect("a well-formed manifest");
}

#[test]
fn config_keeps_verification_unset_and_a_host_sets_it_explicitly() {
    assert!(Config::init().manifest_verification.is_none());

    let config = Config {
        manifest_verification: Some(ManifestVerification::Unverified),
        ..Config::init()
    };
    assert!(matches!(
        config.manifest_verification,
        Some(ManifestVerification::Unverified)
    ));

    let config = Config {
        manifest_verification: Some(ManifestVerification::Ed25519 {
            public_key_hex: PUBLIC_KEY_HEX.to_string(),
        }),
        ..Config::init()
    };
    let Some(ManifestVerification::Ed25519 { public_key_hex }) = &config.manifest_verification
    else {
        panic!("the host chose Ed25519");
    };
    assert_eq!(public_key_hex, PUBLIC_KEY_HEX);
}

#[test]
fn validate_refuses_digests_that_are_not_lowercase_sha256() {
    for sha256 in [
        digest(1).to_uppercase(),
        digest(1).replace("1f", "1F"),
        digest(1).chars().take(63).collect(),
        digest(1) + "0",
        "z".repeat(64),
        String::new(),
    ] {
        let mut manifest = fixture_manifest();
        manifest.files[0].sha256 = sha256;
        refused(&manifest, "64 lowercase hex digits");
    }
}

#[test]
fn validate_refuses_a_path_declared_twice_or_colliding_with_another() {
    let mut manifest = fixture_manifest();
    let duplicate = manifest.files[0].clone();
    manifest.files.push(duplicate);
    manifest.totals.files = manifest.files.len() as u64;
    manifest.totals.bytes += 2048;
    refused(&manifest, "declared twice");

    let mut manifest = fixture_manifest();
    manifest.files[1].path = BuildPath::new("mods/CORE.jar").expect("fixture path");
    refused(&manifest, "collide once case is folded");

    let mut manifest = fixture_manifest();
    manifest.cleanup.push(CleanupRule {
        folder: BuildPath::new("MODS").expect("fixture folder"),
        strict: false,
    });
    refused(&manifest, "cleanup folder");
}

#[test]
fn validate_refuses_totals_that_disagree_with_the_file_list() {
    let mut manifest = fixture_manifest();
    manifest.totals.files = 4;
    refused(&manifest, "4 files and declares 3");

    let mut manifest = fixture_manifest();
    manifest.totals.bytes = 3583;
    refused(&manifest, "3583 bytes and the file list sums to 3584");
}

#[test]
fn validate_refuses_a_manifest_with_no_files() {
    let mut manifest = fixture_manifest();
    manifest.files.clear();
    manifest.totals = BuildTotals { files: 0, bytes: 0 };
    refused(&manifest, "declares no files");
}

#[test]
fn validate_refuses_paths_that_leave_the_client_directory() {
    for path in [
        "/etc/passwd",
        "../escape.jar",
        "mods/../../escape.jar",
        "C:\\Windows\\system32",
        "\\\\fileserver\\share\\mod.jar",
        "mods//tweaks.jar",
        "mods/tweaks.jar/",
        "./mods/tweaks.jar",
        "D:/sonata/mods/tweaks.jar",
        "mods/\u{1}tweaks.jar",
    ] {
        assert!(
            BuildPath::new(path).is_err(),
            "{path} was a legal BuildPath"
        );

        let mut manifest = fixture_manifest();
        manifest.files[0].path = smuggled(path);
        refused(&manifest, "relative to a client directory");

        let mut manifest = fixture_manifest();
        manifest.cleanup[0].folder = smuggled(path);
        refused(&manifest, "relative to a client directory");
    }
}

#[test]
fn validate_refuses_a_loader_and_game_version_that_do_not_fit() {
    let mut manifest = fixture_manifest();
    manifest.loader = LoaderRequirement {
        kind: LoaderKind::Cleanroom,
        version: "0.7".to_string(),
    };
    refused(&manifest, "Cleanroom requires Minecraft 1.12.2");

    let mut manifest = fixture_manifest();
    manifest.loader = LoaderRequirement {
        kind: LoaderKind::Vanilla,
        version: "1.21.4".to_string(),
    };
    refused(&manifest, "vanilla has no loader version");

    let mut manifest = fixture_manifest();
    manifest.loader = LoaderRequirement {
        kind: LoaderKind::Forge,
        version: String::new(),
    };
    refused(&manifest, "choose a loader version");

    let mut manifest = fixture_manifest();
    manifest.loader = LoaderRequirement {
        kind: LoaderKind::Vanilla,
        version: String::new(),
    };
    manifest
        .validate()
        .expect("vanilla declares no loader version");

    assert!(BuildKey::new("a".repeat(65)).is_err());
    assert!(BuildKey::new("").is_err());
    assert!(BuildKey::new("pack 1.21").is_err());
    assert!(BuildKey::new("pack/../1.21").is_err());
    BuildKey::new("pack_1.21-build.final").expect("a key core can store");
}

#[test]
fn revision_ignores_the_order_files_and_json_fields_arrived_in() {
    let expected = fixture_manifest().revision();

    let mut reversed = fixture_manifest();
    reversed.files.reverse();
    assert_eq!(reversed.revision(), expected);

    let mut rotated = fixture_manifest();
    rotated.files.rotate_left(1);
    assert_eq!(rotated.revision(), expected);

    let mut shuffled = fixture_manifest();
    shuffled.cleanup.push(CleanupRule {
        folder: BuildPath::new("scripts").expect("fixture folder"),
        strict: false,
    });
    shuffled.cleanup.reverse();
    let shuffled_revision = shuffled.revision();
    shuffled.cleanup.reverse();
    assert_eq!(shuffled.revision(), shuffled_revision);

    let mut majors = fixture_manifest();
    majors.java.majors = vec![21, 17, 21];
    let mut sorted = fixture_manifest();
    sorted.java.majors = vec![17, 21, 21];
    assert_eq!(majors.revision(), sorted.revision());

    let document = reordered_json(&fixture_manifest());
    let rewritten: BuildManifest = serde_json::from_str(&document).expect("rewritten manifest");
    assert_eq!(rewritten.revision(), expected);
    rewritten.validate().expect("a rewritten manifest");
}

#[test]
fn revision_ignores_where_the_files_are_fetched_from() {
    let expected = fixture_manifest().revision();
    let mut mirror = fixture_manifest();
    for entry in &mut mirror.files {
        entry.url = "https://other.invalid/mirror".to_string();
    }
    assert_eq!(mirror.revision(), expected);
}

#[test]
fn revision_follows_every_fact_it_signs() {
    let expected = fixture_manifest().revision();

    let mut tampered = fixture_manifest();
    tampered.files[0].sha256 = digest(9);
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.files[0].size += 1;
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.files[0].path = BuildPath::new("mods/Tweaks.jar").expect("fixture path");
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.files[0].path = BuildPath::new("mods/nested/tweaks.jar").expect("fixture path");
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.cleanup[0].strict = false;
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.cleanup[0].folder = BuildPath::new("coremods").expect("fixture path");
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.cleanup.clear();
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.generated_at = stamp() + chrono::Duration::seconds(1);
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.game_version = "1.21.5".to_string();
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.build = BuildKey::new("pack-1.20").expect("fixture key");
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.java.allow_newer = false;
    assert_ne!(tampered.revision(), expected);

    let mut tampered = fixture_manifest();
    tampered.java.majors.push(25);
    assert_ne!(tampered.revision(), expected);

    // The signature is not part of the bytes it signs.
    assert_eq!(signed().revision(), expected);
}

#[async_std::test]
async fn unverified_hands_back_any_manifest_it_is_given() {
    let unsigned = fixture_manifest();
    let verified = Unverified
        .verify(&unsigned)
        .await
        .expect("Unverified checks nothing");
    assert_eq!(verified.manifest(), &unsigned);

    let mut tampered = unsigned;
    tampered.files[0].sha256 = digest(9);
    let verified = Unverified
        .verify(&tampered)
        .await
        .expect("Unverified checks nothing");
    assert_eq!(verified.manifest(), &tampered);
}

#[async_std::test]
async fn ed25519_accepts_a_manifest_signed_for_its_key() {
    let verifier = Ed25519Verifier::from_hex(PUBLIC_KEY_HEX).expect("fixture key");
    let manifest = signed();

    manifest.validate().expect("a signed manifest");
    let verified = verifier
        .verify(&manifest)
        .await
        .expect("the signature covers these bytes");
    assert_eq!(verified.manifest(), &manifest);
}

#[async_std::test]
async fn ed25519_refuses_a_tampered_manifest_and_an_unsigned_one() {
    let verifier = Ed25519Verifier::from_hex(PUBLIC_KEY_HEX).expect("fixture key");

    for seed in 0..fixture_manifest().files.len() {
        let mut tampered = signed();
        tampered.files[seed].sha256 = digest(42);
        let error = verifier
            .verify(&tampered)
            .await
            .expect_err("a tampered manifest");
        match &error {
            VerifyError::Invalid { build } => assert_eq!(build.as_str(), "pack-1.21"),
            other => panic!("not a signature refusal: {other:?}"),
        }
    }

    let mut unsigned = signed();
    unsigned.signature = None;
    let error = verifier
        .verify(&unsigned)
        .await
        .expect_err("an unsigned manifest");
    assert!(
        matches!(error, VerifyError::SignatureMissing { .. }),
        "{error:?}"
    );

    for hex in [
        "not hex".to_string(),
        SIGNATURE_HEX[..62].to_string(),
        "".to_string(),
    ] {
        let mut malformed = signed();
        malformed.signature = Some(ManifestSignature { hex });
        assert!(
            matches!(
                verifier
                    .verify(&malformed)
                    .await
                    .expect_err("a malformed signature"),
                VerifyError::Invalid { .. }
            ),
            "the signature was not refused"
        );
    }
}

#[async_std::test]
async fn ed25519_refuses_a_malformed_public_key() {
    for key in ["", "not hex", "deadbeef", SIGNATURE_HEX, &"0".repeat(63)] {
        let error = Ed25519Verifier::from_hex(key).expect_err("a malformed key");
        assert!(matches!(error, VerifyError::Key(_)), "{error:?}");
    }

    Ed25519Verifier::from_hex(PUBLIC_KEY_HEX)
        .expect("a well-formed key")
        .verify(&signed())
        .await
        .expect("the same key accepts the manifest it signed");
}

#[async_std::test]
async fn from_hex_takes_the_key_in_either_case() {
    let manifest = signed();
    let lowered = Ed25519Verifier::from_hex(&PUBLIC_KEY_HEX.to_lowercase()).expect("lowercase key");
    let raised = Ed25519Verifier::from_hex(&PUBLIC_KEY_HEX.to_uppercase()).expect("uppercase key");

    for verifier in [&lowered, &raised] {
        verifier.verify(&manifest).await.expect("the same key");

        let mut tampered = manifest.clone();
        tampered.files[0].size += 1;
        assert!(
            matches!(
                verifier
                    .verify(&tampered)
                    .await
                    .expect_err("a tampered manifest"),
                VerifyError::Invalid { .. }
            ),
            "a different key accepted this manifest"
        );
    }
}
