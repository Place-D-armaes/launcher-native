use std::{
    collections::HashSet,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    java::{model::JavaRuntime, policy::JavaPolicy, select},
    modloader::error::{ModloaderError, Result},
    utils::{cancellation::Cancellation, files::directory::Directory, maven::MavenCoordinate},
};

use super::model::Processor;

pub(super) async fn select_for_processors<'a>(
    processors: &[Processor],
    libraries: &Arc<Directory>,
    game_java: &JavaPolicy,
    runtimes: &'a [Arc<JavaRuntime>],
    cancel: &Cancellation,
) -> Result<&'a JavaRuntime> {
    let archives = processors
        .iter()
        .filter(|step| step.applies_to_client())
        .flat_map(|step| std::iter::once(&step.jar).chain(&step.classpath))
        .map(|coordinate| Ok(MavenCoordinate::parse(coordinate)?.path()))
        .collect::<Result<HashSet<PathBuf>>>()?;

    let token = cancel.clone();
    let libraries = libraries.clone();
    let minimum = async_std::task::spawn_blocking(move || {
        let mut minimum = 8;
        for jar in archives {
            token.check()?;
            let archive = libraries.open_entry_file(&jar)?;
            minimum = minimum.max(minimum_jar_java(
                archive,
                &libraries.path().join(jar),
                &token,
            )?);
        }
        Ok::<_, ModloaderError>(minimum)
    })
    .await?;

    cancel.check()?;
    let host = select::host_arch();
    // Prefer the game's declared Java versions whenever they satisfy the
    // processor bytecode floor, avoiding unnecessary fallback to legacy Java 8
    // runtimes when modern installers omit explicit SHA-1 output pins.
    let preferred = JavaPolicy {
        majors: game_java
            .majors
            .iter()
            .copied()
            .filter(|major| *major >= minimum)
            .collect(),
        allow_newer: false,
    };
    if !preferred.majors.is_empty() {
        if let Some((runtime, _)) = select::pick_with_policy(runtimes, &preferred, host) {
            return Ok(runtime);
        }
    }

    select::pick_with_policy(
        runtimes,
        &JavaPolicy {
            majors: vec![minimum],
            allow_newer: true,
        },
        host,
    )
    .map(|(runtime, _)| runtime)
    .ok_or(ModloaderError::ProcessorJavaUnavailable { minimum })
}

fn minimum_jar_java(archive: File, path: &Path, cancel: &Cancellation) -> Result<u32> {
    let mut jar = zip::ZipArchive::new(archive).map_err(|error| {
        ModloaderError::Invalid(format!(
            "cannot read processor classpath {}: {error}",
            path.display()
        ))
    })?;
    if jar.len() > 100_000 {
        return Err(ModloaderError::Invalid(format!(
            "processor classpath archive has too many entries: {}",
            path.display()
        )));
    }

    let mut minimum = 8;
    for index in 0..jar.len() {
        cancel.check()?;
        let mut entry = jar.by_index(index).map_err(|error| {
            ModloaderError::Invalid(format!(
                "cannot read processor classpath {}: {error}",
                path.display()
            ))
        })?;
        // Classpath launch ignores module descriptors. Multi-release overrides
        // are only selected by Java versions that can already load them.
        if !entry.name().ends_with(".class")
            || entry.name() == "module-info.class"
            || entry.name().starts_with("META-INF/versions/")
        {
            continue;
        }
        let mut header = [0u8; 8];
        entry.read_exact(&mut header)?;
        if header[..4] != [0xca, 0xfe, 0xba, 0xbe] {
            return Err(ModloaderError::Invalid(format!(
                "invalid class header in {}: {}",
                path.display(),
                entry.name()
            )));
        }
        let minor = u16::from_be_bytes([header[4], header[5]]);
        let major = u16::from_be_bytes([header[6], header[7]]);
        if major < 45 || minor == u16::MAX {
            return Err(ModloaderError::Unsupported(format!(
                "unsupported class version {major}.{minor} in {}: {}",
                path.display(),
                entry.name()
            )));
        }
        minimum = minimum.max(u32::from(major) - 44);
    }
    Ok(minimum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(root: &Path, coordinate: &str, entries: &[(&str, u16)]) {
        let path = root.join(MavenCoordinate::parse(coordinate).unwrap().path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut jar = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, major) in entries {
            jar.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            jar.write_all(&[0xca, 0xfe, 0xba, 0xbe, 0, 0]).unwrap();
            jar.write_all(&major.to_be_bytes()).unwrap();
        }
        jar.finish().unwrap();
    }

    fn runtime(major: u32) -> Arc<JavaRuntime> {
        Arc::new(JavaRuntime {
            id: i64::from(major),
            major,
            version: major.to_string(),
            arch: None,
            exec_path: "java".into(),
            home_path: String::new(),
            vendor: None,
            source: Default::default(),
        })
    }

    fn game_java(major: u32) -> JavaPolicy {
        JavaPolicy {
            majors: vec![major],
            allow_newer: false,
        }
    }

    #[async_std::test]
    async fn hashed_processor_outputs_prefer_the_game_java() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        jar(root, "example:main:1", &[("example/Main.class", 52)]);
        let maven = Directory::open(root).unwrap();
        let steps: Vec<Processor> = serde_json::from_value(serde_json::json!([{
            "jar": "example:main:1",
            "outputs": {"output.jar": "0".repeat(40)},
        }]))
        .unwrap();
        let runtimes = [runtime(11), runtime(17), runtime(21)];
        let policy = game_java(17);
        let cancel = Cancellation::new();

        let selected = select_for_processors(&steps, &maven, &policy, &runtimes, &cancel)
            .await
            .unwrap();
        assert_eq!(selected.major, 17);
        let fallback = select_for_processors(&steps, &maven, &policy, &runtimes[..1], &cancel)
            .await
            .unwrap();
        assert_eq!(fallback.major, 11);

        jar(root, "example:main:1", &[("example/Main.class", 65)]);
        let newer = select_for_processors(&steps, &maven, &policy, &runtimes, &cancel)
            .await
            .unwrap();
        assert_eq!(newer.major, 21);
    }

    #[cfg(unix)]
    #[async_std::test]
    async fn processor_runtime_reads_only_regular_classpath_entries() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        jar(root, "example:stored:1", &[("example/Main.class", 52)]);
        let stored = root.join(MavenCoordinate::parse("example:stored:1").unwrap().path());
        let entry = root.join(MavenCoordinate::parse("example:main:1").unwrap().path());
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&stored, &entry).unwrap();
        let steps: Vec<Processor> =
            serde_json::from_value(serde_json::json!([{"jar": "example:main:1"}])).unwrap();
        let maven = Directory::open(root).unwrap();
        let runtimes = [runtime(8)];
        let result = select_for_processors(
            &steps,
            &maven,
            &game_java(8),
            &runtimes,
            &Cancellation::new(),
        )
        .await;

        assert!(matches!(result, Err(ModloaderError::Io(_))));
        assert!(stored.is_file());
    }

    #[async_std::test]
    async fn chooses_nearest_runtime_supported_by_processor_and_dependencies() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        jar(
            root,
            "example:main:1",
            &[
                ("example/Main.class", 52),
                ("module-info.class", 65),
                ("META-INF/versions/21/example/Main.class", 65),
            ],
        );
        jar(root, "example:dep:1", &[("example/Dependency.class", 61)]);
        let steps: Vec<Processor> = serde_json::from_value(serde_json::json!([
            {"jar": "example:main:1", "classpath": ["example:dep:1"]},
            {"jar": "example:unavailable:1", "sides": ["server"]}
        ]))
        .unwrap();
        let cancel = Cancellation::new();
        let maven = Directory::open(root).unwrap();
        let runtimes = [runtime(8), runtime(17), runtime(21)];
        let selected = select_for_processors(&steps, &maven, &game_java(8), &runtimes, &cancel)
            .await
            .unwrap();
        assert_eq!(selected.major, 17);
        assert!(matches!(
            select_for_processors(&steps, &maven, &game_java(8), &runtimes[..1], &cancel).await,
            Err(ModloaderError::ProcessorJavaUnavailable { minimum: 17 })
        ));

        // Even without pinned outputs (e.g. NeoForge 1.20), Java 8-compiled
        // processor jars prefer the game's Java 17 over a legacy Java 8 JRE.
        jar(root, "example:dep:1", &[("example/Dependency.class", 52)]);
        let unpinned = select_for_processors(&steps, &maven, &game_java(17), &runtimes, &cancel)
            .await
            .unwrap();
        assert_eq!(unpinned.major, 17);
    }
}
