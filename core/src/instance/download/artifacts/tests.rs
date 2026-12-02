use super::*;
use crate::{
    bus::EventBus,
    data::registry::operation::{message::status::Outcome, OperationRegistry},
    instance::{download::error::DownloadError, rules::RuleError},
    utils::files::FileError,
};

#[async_std::test]
async fn prism_26_3_selects_platform_libraries_before_and_after_profile_serialization() {
    use crate::modloader::{components, repository::Repository};

    let fixture: HashMap<String, Value> =
        serde_json::from_str(include_str!("fixtures/prism-26.3-platforms.json")).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let prepared = components::prism(
        &Repository::new(temp.path().join("metadata")),
        "26.3",
        "https://example.invalid/",
        fixture,
        vec![("net.minecraft".into(), "26.3".into())],
    )
    .await
    .unwrap();

    // These are target-rule fixtures on the current host, not native OS runs.
    for (os, arch, jtracy, freetype, objc) in [
        ("osx", "aarch64", "macos-arm64", "macos-arm64", true),
        ("osx", "x86_64", "macos", "macos", true),
        ("windows", "x86_64", "windows", "windows", false),
        ("windows", "aarch64", "", "windows-arm64", false),
        ("linux", "x86_64", "linux", "linux", false),
    ] {
        let context = RuleContext {
            os,
            arch,
            os_version: "",
            features: HashMap::new(),
        };
        for serialized in [false, true] {
            let mut manifest = if serialized {
                serde_json::from_slice(&serde_json::to_vec(&prepared.manifest).unwrap()).unwrap()
            } else {
                prepared.manifest.clone()
            };
            let wanted =
                parse_for_platform(&mut manifest, &prepared.maven_files, &context).unwrap();
            let paths: Vec<_> = wanted
                .iter()
                .map(|item| item.path.to_string_lossy().replace('\\', "/"))
                .collect();
            let selected = |name: &str| -> Vec<_> {
                paths.iter().filter(|path| path.contains(name)).collect()
            };
            let tracer = selected("com/mojang/jtracy-natives-");
            if jtracy.is_empty() {
                assert!(tracer.is_empty(), "{os}/{arch}: {tracer:?}");
            } else {
                assert_eq!(tracer.len(), 1, "{os}/{arch}: {tracer:?}");
                assert!(tracer[0].contains(&format!("jtracy-natives-{jtracy}/")));
            }
            let font = selected("org/lwjgl/lwjgl-freetype-natives-");
            assert_eq!(font.len(), 1, "{os}/{arch}: {font:?}");
            assert!(font[0].contains(&format!("lwjgl-freetype-natives-{freetype}/")));
            assert_eq!(!selected("ca/weblite/java-objc-bridge/").is_empty(), objc);
            assert!(paths
                .iter()
                .any(|path| path.ends_with("minecraft-26.3-client.jar")));
        }
    }
    assert!(!temp.path().join("metadata").exists());
}

#[test]
fn mojang_os_rules_remain_architecture_independent() {
    let context = RuleContext {
        os: "osx",
        arch: "aarch64",
        os_version: "",
        features: HashMap::new(),
    };
    let mut manifest = json!({"libraries":[{
        "name":"example:universal:1",
        "rules":[{"action":"allow","os":{"name":"osx"}}],
        "downloads":{"artifact":{"url":"https://example.invalid/universal.jar"}}
    }]});
    assert_eq!(
        parse_for_platform(&mut manifest, &[], &context)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn prism_rules_keep_their_source_through_official_and_installer_loader_merges() {
    use crate::modloader::{components, profile};

    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/prism-26.3-platforms.json")).unwrap();
    let mut base = components::Components::default();
    components::apply_prism(&mut base, &fixture["net.minecraft"]).unwrap();
    let extra = json!({
        "inheritsFrom":"26.3",
        "libraries":[{
            "name":"example:loader-universal:1",
            "rules":[{"action":"allow","os":{"name":"osx"}}],
            "downloads":{"artifact":{"url":"https://example.invalid/universal.jar"}}
        }]
    });
    let mut official = profile::merge_official(&base.manifest, &extra, "26.3").unwrap();
    components::apply(&mut base, &extra).unwrap();
    let mut installed = base.manifest;
    let context = RuleContext {
        os: "osx",
        arch: "aarch64",
        os_version: "",
        features: HashMap::new(),
    };
    for manifest in [&mut official, &mut installed] {
        let paths: Vec<_> = parse_for_platform(manifest, &[], &context)
            .unwrap()
            .into_iter()
            .map(|item| item.path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(paths
            .iter()
            .any(|path| path.contains("jtracy-natives-macos-arm64/")));
        assert!(!paths
            .iter()
            .any(|path| path.contains("jtracy-natives-macos/")));
        assert!(paths.iter().any(|path| path.contains("loader-universal/")));
    }
}

#[test]
fn prism_native_maps_prefer_precise_architecture_without_legacy_fallback_on_arm() {
    let mut library = json!({
        "name":"example:native:1",
        "natives":{"osx":"native-intel", "osx-arm64":"native-arm64"},
        "downloads":{"classifiers":{
            "native-intel":{"url":"https://example.invalid/intel.jar"},
            "native-arm64":{"url":"https://example.invalid/arm.jar"}
        }}
    });
    library[crate::version::rules::PRISM_RULES] = json!(true);
    for (arch, expected) in [("aarch64", "native-arm64"), ("x86_64", "native-intel")] {
        let context = RuleContext {
            os: "osx",
            arch,
            os_version: "",
            features: HashMap::new(),
        };
        let wanted =
            parse_for_platform(&mut json!({"libraries":[library.clone()]}), &[], &context).unwrap();
        assert_eq!(wanted.len(), 1);
        assert!(wanted[0].native);
        assert!(!wanted[0].classpath);
        assert!(wanted[0].path.to_string_lossy().contains(expected));
    }
    library["natives"]
        .as_object_mut()
        .unwrap()
        .remove("osx-arm64");
    let context = RuleContext {
        os: "osx",
        arch: "aarch64",
        os_version: "",
        features: HashMap::new(),
    };
    assert!(
        parse_for_platform(&mut json!({"libraries":[library]}), &[], &context)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn malformed_metadata_and_maven_coordinates_have_distinct_errors() {
    let error = parse(&mut json!({"libraries": [{}]}), &[]).err().unwrap();
    assert!(matches!(error, ArtifactError::Invalid(_)));

    let error = parse(&mut json!({"libraries": [{"name": "malformed"}]}), &[])
        .err()
        .unwrap();
    assert!(matches!(error, ArtifactError::Maven(_)));
}

#[test]
fn unsafe_artifact_path_preserves_file_error() {
    let mut manifest = json!({"libraries": [{
        "name": "g:a:1",
        "downloads": {"artifact": {"path": "../escape.jar"}}
    }]});

    let error = parse(&mut manifest, &[]).err().unwrap();

    assert!(matches!(
        error,
        ArtifactError::File(FileError::InvalidPath(_))
    ));
}

#[test]
fn rejects_conflicting_hashes_for_same_artifact() {
    let mut manifest = json!({"libraries": [
        {"name": "g:a:1", "downloads": {"artifact": {"sha1": "0".repeat(40)}}},
        {"name": "g:a:1", "downloads": {"artifact": {"sha1": "1".repeat(40)}}}
    ]});

    let error = parse(&mut manifest, &[]).err().unwrap();

    assert!(matches!(error, ArtifactError::Invalid(message)
        if message == "different hashes for same artifact path"));
}

#[test]
fn library_rule_errors_keep_their_source_types() {
    let mut manifest = json!({"libraries": [{
        "name": "g:a:1",
        "rules": [{"action": "allow", "os": {"version": "["}}]
    }]});

    let error = parse(&mut manifest, &[]).err().unwrap();

    assert!(matches!(error, ArtifactError::Rules(RuleError::Regex(_))));
}

#[async_std::test]
async fn hydration_cancellation_survives_artifact_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("test".into(), vec![OperationStage::DownloadLibs]);
    let cancel = Cancel::default();
    cancel.cancel();
    let wanted = [Wanted {
        path: "client.jar".into(),
        url: Some("not-a-network-url".into()),
        sha1: None,
        classpath: true,
        native: false,
    }];

    let error = hydrate(
        &wanted,
        temp.path(),
        &temp.path().join("blobs"),
        &cancel,
        &op,
    )
    .await
    .unwrap_err();

    assert!(error.is_cancelled());
    assert!(matches!(
        error,
        ArtifactError::Download(DownloadError::Cancelled)
    ));
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    op.finish(Outcome::Cancelled);
}

#[async_std::test]
async fn verification_returns_checksum_details_without_changing_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("client.jar");
    std::fs::write(&path, b"corrupt content").unwrap();
    let actual = files::sha1_file(&path).unwrap();
    let expected_path = std::fs::canonicalize(&path).unwrap();
    let expected = "0".repeat(40);
    let wanted = vec![Wanted {
        path: "client.jar".into(),
        url: None,
        sha1: Some(expected.clone()),
        classpath: true,
        native: false,
    }];
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("test".into(), vec![OperationStage::VerifyFiles]);

    let error = finish(wanted, temp.path().to_path_buf(), &op)
        .await
        .unwrap_err();

    assert!(!error.is_cancelled());
    assert!(matches!(error, ArtifactError::ChecksumMismatch {
        path: failed_path, expected: failed_expected, actual: failed_actual,
    } if failed_path == expected_path && failed_expected == expected && failed_actual == actual));
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt content");
    op.finish(Outcome::Failed);
}

#[async_std::test]
async fn missing_generated_file_retains_its_path_phase_and_io_source() {
    let temp = tempfile::tempdir().unwrap();
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("test".into(), vec![OperationStage::VerifyFiles]);

    let error = finish(
        vec![Wanted {
            path: "missing.jar".into(),
            url: None,
            sha1: None,
            classpath: true,
            native: false,
        }],
        temp.path().to_path_buf(),
        &op,
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("missing.jar"));
    assert!(std::error::Error::source(&error)
        .unwrap()
        .downcast_ref::<std::io::Error>()
        .is_some());
    assert!(
        matches!(error, ArtifactError::Verification { path, phase, source }
        if path == temp.path().canonicalize().unwrap().join("missing.jar")
            && phase == ArtifactVerificationPhase::OpenFile
            && source.kind() == std::io::ErrorKind::NotFound)
    );
    op.finish(Outcome::Failed);
}

#[async_std::test]
async fn final_verification_keeps_artifact_context_after_a_verified_file_disappears() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("library.jar"), b"verified bytes").unwrap();
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("test".into(), vec![OperationStage::VerifyFiles]);
    let root = Directory::open_beneath(temp.path(), Path::new(""), false)
        .unwrap()
        .unwrap();
    let (artifacts, verification) = finish_in(
        vec![Wanted {
            path: "library.jar".into(),
            url: None,
            sha1: None,
            classpath: true,
            native: false,
        }],
        root.clone(),
        &op,
        &Cancel::new(),
    )
    .await
    .unwrap();
    assert_eq!(artifacts.len(), 1);
    std::fs::remove_file(temp.path().join("library.jar")).unwrap();
    let error = verification.verify(&Cancel::new()).unwrap_err();
    assert!(
        matches!(&error, ArtifactError::Verification { path, phase, source }
        if path == &root.path().join("library.jar")
            && *phase == ArtifactVerificationPhase::OpenFile
            && source.kind() == std::io::ErrorKind::NotFound)
    );
    let error = crate::instance::init::error::InitError::from(error);
    assert!(matches!(
        error,
        crate::instance::init::error::InitError::Artifact(_)
    ));
    assert!(error.to_string().contains("library.jar"));
    op.finish(Outcome::Failed);
}

#[async_std::test]
async fn verification_identifies_a_missing_parent_before_opening_the_artifact() {
    let temp = tempfile::tempdir().unwrap();
    let operations = OperationRegistry::new(EventBus::new(16));
    let op = operations.begin("test".into(), vec![OperationStage::VerifyFiles]);
    let error = finish(
        vec![Wanted {
            path: "missing/library.jar".into(),
            url: None,
            sha1: None,
            classpath: true,
            native: false,
        }],
        temp.path().to_owned(),
        &op,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, ArtifactError::Verification { path, phase, source }
        if path.ends_with("missing/library.jar")
            && phase == ArtifactVerificationPhase::OpenParent
            && source.kind() == std::io::ErrorKind::NotFound)
    );
    op.finish(Outcome::Failed);
}

#[async_std::test]
async fn repeated_hydration_reuses_blob_store_without_network_and_keeps_maven_clean() {
    use httpmock::{Method::GET, MockServer};
    use sha1::{Digest, Sha1};

    let server = MockServer::start();
    let temp = tempfile::tempdir().unwrap();
    let blobs_path = temp.path().join("blobs");
    let maven1_path = temp.path().join("gen1/maven");
    let maven2_path = temp.path().join("gen2/maven");
    std::fs::create_dir_all(&maven1_path).unwrap();
    std::fs::create_dir_all(&maven2_path).unwrap();

    let mut wanted = Vec::new();
    let mut mocks = Vec::new();
    let mut bodies = HashMap::new();
    for index in 0..32u32 {
        let body = vec![(index as u8).wrapping_mul(17); 1024 + (index as usize) * 257];
        let hash = format!("{:x}", Sha1::digest(&body));
        let rel = PathBuf::from(format!("org/example/lib{index}/1.0/lib{index}-1.0.jar"));
        let url_path = format!("/org/example/lib{index}/1.0/lib{index}-1.0.jar");
        let mock = server.mock(|when, then| {
            when.method(GET).path(url_path.as_str());
            then.status(200).body(body.clone());
        });
        wanted.push(Wanted {
            path: rel.clone(),
            url: Some(server.url(&url_path)),
            sha1: Some(hash),
            classpath: true,
            native: index % 5 == 0,
        });
        mocks.push(mock);
        bodies.insert(rel, body);
    }

    let operations = OperationRegistry::new(EventBus::new(256));
    let op1 = operations.begin("gen1".into(), vec![OperationStage::DownloadLibs]);
    let blobs = Arc::new(ObjectStore::child_of(&blobs_path).unwrap());
    let maven1 = Directory::open(&maven1_path).unwrap();
    hydrate_in(&wanted, &maven1, blobs.clone(), &Cancel::new(), &op1)
        .await
        .unwrap();
    op1.finish(Outcome::Completed);

    // Every library was downloaded exactly once on first install.
    for mock in &mocks {
        mock.assert_hits(1);
    }

    // Second install into a fresh generation must hit CAS with ZERO HTTP calls.
    let op2 = operations.begin("gen2".into(), vec![OperationStage::DownloadLibs]);
    let maven2 = Directory::open(&maven2_path).unwrap();
    hydrate_in(&wanted, &maven2, blobs.clone(), &Cancel::new(), &op2)
        .await
        .unwrap();
    op2.finish(Outcome::Completed);

    for mock in &mocks {
        mock.assert_hits(1);
    }

    // Check independent copies, clean staging, released admission, and no stray
    // staging or cleanup-capture entries inside maven2.
    assert!(Directory::open(&blobs_path.join("staging"))
        .unwrap()
        .entry_names()
        .unwrap()
        .is_empty());
    assert!(blobs.try_maintenance().is_ok());

    for item in &wanted {
        let p2 = maven2_path.join(&item.path);
        assert_eq!(std::fs::read(&p2).unwrap(), bodies[&item.path]);
        let entries: Vec<_> = std::fs::read_dir(p2.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, [item.path.file_name().unwrap()]);
    }

    // Mutating gen1 must not affect gen2 or blobs.
    std::fs::write(maven1_path.join(&wanted[0].path), b"mutated gen1").unwrap();
    assert_eq!(
        std::fs::read(maven2_path.join(&wanted[0].path)).unwrap(),
        bodies[&wanted[0].path]
    );
}

#[async_std::test]
async fn parallel_verify_files_preserves_manifest_classpath_order_and_rejects_mismatch() {
    use sha1::{Digest, Sha1};

    let temp = tempfile::tempdir().unwrap();
    let mut wanted = Vec::new();
    let mut expected_order = Vec::new();
    for index in 0..64u32 {
        // Vary sizes inversely so later items often finish first in parallel workers.
        let size = if index % 2 == 0 {
            64 * 1024 - (index as usize) * 512
        } else {
            512 + (index as usize) * 128
        };
        let body = vec![(index as u8).wrapping_add(1); size];
        let hash = format!("{:x}", Sha1::digest(&body));
        let rel = PathBuf::from(format!("com/example/pkg{index:02}/lib-{index:02}.jar"));
        let full = temp.path().join(&rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, &body).unwrap();
        wanted.push(Wanted {
            path: rel.clone(),
            url: None,
            sha1: Some(hash.clone()),
            classpath: index % 3 != 0,
            native: index % 7 == 0,
        });
        expected_order.push((rel, hash, index % 3 != 0, index % 7 == 0));
    }

    let root = Directory::open(temp.path()).unwrap();
    let operations = OperationRegistry::new(EventBus::new(128));
    let op = operations.begin("verify".into(), vec![OperationStage::VerifyFiles]);
    let (artifacts, verification) = finish_in(wanted.clone(), root.clone(), &op, &Cancel::new())
        .await
        .unwrap();
    op.finish(Outcome::Completed);

    assert_eq!(artifacts.len(), expected_order.len());
    for (actual, (path, sha1, classpath, native)) in artifacts.iter().zip(&expected_order) {
        assert_eq!(&actual.path, path);
        assert_eq!(&actual.sha1, sha1);
        assert_eq!(actual.classpath, *classpath);
        assert_eq!(actual.native, *native);
    }
    verification.verify(&Cancel::new()).unwrap();

    // Corrupting one library in the middle must fail verification with ChecksumMismatch.
    std::fs::write(temp.path().join(&wanted[31].path), b"corrupted").unwrap();
    let op_fail = operations.begin("verify-fail".into(), vec![OperationStage::VerifyFiles]);
    let error = finish_in(wanted, root, &op_fail, &Cancel::new())
        .await
        .err()
        .expect("corrupted artifact must fail VerifyFiles");
    op_fail.finish(Outcome::Failed);
    assert!(matches!(error, ArtifactError::ChecksumMismatch { .. }));
}
