use crate::data::registry::operation::message::output::{OutputLine, ProcessorOutput};
use crate::utils::{
    download::destination::Destination,
    files::{
        self,
        directory::{Directory, FileObservation},
    },
};
use crate::{
    data::registry::operation::message::stage::OperationStage,
    modloader::{
        archive, components,
        error::{ModloaderError, Result},
        forge::{
            model::ModernInstallProfile,
            mojmaps,
            processor::{self, ExpectedOutput, FailureLogTarget, ProcessorCommand},
            tokens,
        },
    },
    utils::download::transfer::{self, Cancel},
    utils::maven::MavenCoordinate,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::OsStr,
    io::{self, Seek},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct InstallerArchive {
    path: PathBuf,
    sha1: String,
}

pub(super) async fn installer(
    component: &Value,
    work: &Arc<Directory>,
    cancel: &Cancel,
) -> Result<InstallerArchive> {
    let mut installers = Vec::new();

    for value in component
        .get("mavenFiles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = value.get("name").and_then(Value::as_str) {
            if MavenCoordinate::parse(name)?.classifier.as_deref() == Some("installer") {
                installers.push(value);
            }
        }
    }

    if installers.len() != 1 {
        return Err(ModloaderError::Unsupported(
            "component has no unique installer artefact".into(),
        ));
    }

    let descriptor = installers[0]
        .pointer("/downloads/artifact")
        .ok_or_else(|| ModloaderError::Invalid("installer artifact missing".into()))?;
    let url = descriptor
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| ModloaderError::Invalid("installer URL missing".into()))?;
    let hash = descriptor
        .get("sha1")
        .and_then(Value::as_str)
        .ok_or_else(|| ModloaderError::Invalid("installer hash missing".into()))?;

    transfer::download_in(
        url,
        Destination::Within(work.clone(), PathBuf::from(INSTALLER)),
        Some(hash),
        cancel,
    )
    .await?;
    Ok(InstallerArchive {
        path: work.path().join(INSTALLER),
        sha1: hash.to_owned(),
    })
}

const INSTALLER: &str = "installer.jar";

pub struct Prepared {
    pub profile: ModernInstallProfile,
    pub installer: PathBuf,
    pub(crate) extracted: Arc<Directory>,
    pub(crate) mojmaps: HashMap<(String, String), mojmaps::MojmapsSource>,
}

impl Prepared {
    pub fn has_client_processors(&self) -> bool {
        self.profile
            .processors
            .iter()
            .any(|processor| processor.applies_to_client())
    }
}

pub(super) async fn prepare(
    installer: InstallerArchive,
    work: &Arc<Directory>,
    maven: &Arc<Directory>,
    game_version: &str,
    base: &mut components::Components,
    cancel: &Cancel,
) -> Result<Prepared> {
    let InstallerArchive {
        path: installer,
        sha1,
    } = installer;
    let entry = installer
        .strip_prefix(work.path())
        .map_err(|_| ModloaderError::Invalid("installer is outside its work directory".into()))?
        .to_owned();
    let work = work.clone();
    let expected_version = game_version.to_owned();
    let token = cancel.clone();

    let (extracted, profile, mut patch) = async_std::task::spawn_blocking(move || {
        token.check()?;
        let parent = work.open_entry_parent(&entry)?;
        let name = entry
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)
            .map_err(io::Error::from)?;
        let mut file = parent.open_file(name)?;
        let observation = FileObservation::read(&file)?;
        if !files::sha1_open_file(&file, &token)?.eq_ignore_ascii_case(&sha1) {
            return Err(ModloaderError::Invalid(
                "installer archive checksum mismatch".into(),
            ));
        }
        observation.verify(&parent, name, &file)?;
        file.rewind()?;
        let mut zip = zip::ZipArchive::new(file)?;
        let value: Value = serde_json::from_slice(&archive::read_from(
            &mut zip,
            "install_profile.json",
            4 * 1024 * 1024,
        )?)?;
        if value.get("install").is_some() || value.get("versionInfo").is_some() {
            return Err(ModloaderError::Unsupported(
                "legacy installer; use legacy Prism component".into(),
            ));
        }
        let profile: ModernInstallProfile = serde_json::from_value(value)?;
        if profile.spec.is_some_and(|s| s > 1) || profile.minecraft != expected_version {
            return Err(ModloaderError::Unsupported(
                "installer spec or Minecraft version mismatch".into(),
            ));
        }
        let patch: Value = serde_json::from_slice(&archive::read_from(
            &mut zip,
            &profile.json,
            4 * 1024 * 1024,
        )?)?;

        token.check()?;
        let extracted = work.create_child(OsStr::new("installer"))?;
        archive::extract_from(&mut zip, &extracted, &[])?;
        observation.verify(&parent, name, &zip.into_inner())?;
        Ok::<_, ModloaderError>((extracted, profile, patch))
    })
    .await?;

    if patch
        .get("inheritsFrom")
        .and_then(Value::as_str)
        .is_some_and(|v| v != game_version)
    {
        return Err(ModloaderError::Invalid(
            "installer version targets another Minecraft version".into(),
        ));
    }

    // Modern game arguments extend the inherited Minecraft command. Legacy
    // minecraftArguments remains a complete template handled by components::apply.
    patch
        .as_object_mut()
        .ok_or_else(|| ModloaderError::Invalid("version profile is not object".into()))?
        .remove("inheritsFrom");
    components::apply(base, &patch)?;
    base.maven_files.extend(profile.libraries.clone());

    archive::stage_embedded_libraries(&extracted, "maven", maven.clone(), cancel).await?;

    Ok(Prepared {
        profile,
        installer,
        extracted,
        mojmaps: HashMap::new(),
    })
}

#[cfg(test)]
async fn run(
    prepared: Prepared,
    generation: Arc<Directory>,
    maven: Arc<Directory>,
    minecraft: PathBuf,
    java: PathBuf,
    cancel: &Cancel,
    op: &crate::data::registry::operation::handle::OperationHandle,
) -> Result<()> {
    run_retained(
        prepared, generation, maven, minecraft, java, cancel, op, None, None,
    )
    .await
    .map(drop)
}

/// Processors see this directory inside the installer work directory as
/// `ROOT`. The instance game directory is never handed to installer code.
const PROCESSOR_ROOT: &str = "processor-root";

/// `generation` is the held installation generation retained while a
/// processor may run; `maven` is its held Maven directory.
pub(crate) async fn run_retained(
    prepared: Prepared,
    generation: Arc<Directory>,
    maven: Arc<Directory>,
    minecraft: PathBuf,
    java: PathBuf,
    cancel: &Cancel,
    op: &crate::data::registry::operation::handle::OperationHandle,
    java_use: Option<&crate::java::managed::process::JavaUse>,
    failure_logs_dir: Option<PathBuf>,
) -> Result<super::VerifiedOutputs> {
    maven.verify_location()?;
    let libraries = maven.path();
    let libraries_arg = dunce::simplified(libraries);
    let extracted = prepared.extracted.clone();
    let processor_root = async_std::task::spawn_blocking(move || {
        extracted.create_relative(Path::new(PROCESSOR_ROOT))
    })
    .await?;
    let processor_root_arg = dunce::simplified(processor_root.path());
    let mut tokens = HashMap::from([
        ("SIDE".into(), "client".into()),
        (
            "MINECRAFT_VERSION".into(),
            prepared.profile.minecraft.clone(),
        ),
        (
            "MINECRAFT_JAR".into(),
            dunce::simplified(&minecraft).to_string_lossy().into_owned(),
        ),
        (
            "ROOT".into(),
            processor_root_arg.to_string_lossy().into_owned(),
        ),
        (
            "INSTALLER".into(),
            dunce::simplified(&prepared.installer)
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "LIBRARY_DIR".into(),
            libraries_arg.to_string_lossy().into_owned(),
        ),
    ]);

    for (key, side) in &prepared.profile.data {
        let Some(raw) = &side.client else {
            continue;
        };
        if tokens.contains_key(key) {
            return Err(ModloaderError::Invalid(format!(
                "installer data defines reserved token {key}"
            )));
        }

        let value = if raw.starts_with('[') {
            tokens::resolve_argument(raw, &tokens, libraries_arg)?
        } else if raw.starts_with('\'') {
            tokens::expand_tokens(raw, &tokens)?
        } else {
            let path = PathBuf::from(raw.trim_start_matches('/'));

            prepared.extracted.open_entry_file(&path)?;
            dunce::simplified(&prepared.extracted.path().join(path))
                .to_string_lossy()
                .into_owned()
        };

        tokens.insert(key.clone(), value);
    }

    // let total = prepared
    //     .profile
    //     .processors
    //     .iter()
    //     .filter(|step| step.applies_to_client())
    //     .count();

    // let mut completed = 0;
    let mut output_revision = 0_u64;
    let mut verified = HashMap::new();
    let installer_readable = if prepared.installer.is_file() {
        vec![prepared.installer.clone()]
    } else {
        Vec::new()
    };
    let generation_tag = generation
        .path()
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("generation")
        .to_owned();
    let instance_tag = generation
        .path()
        .parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
        .map(str::to_owned);
    // op.update_stage(OperationStage::RunModloaderProcessors, 0, total, None);

    for (index, step) in prepared.profile.processors.into_iter().enumerate() {
        if !step.applies_to_client() {
            continue;
        }

        cancel.check()?;

        let jar = MavenCoordinate::parse(&step.jar)?.path();
        let source = maven.clone();
        let input = jar.clone();
        let mut main_class = async_std::task::spawn_blocking(move || {
            archive::main_class(source.open_entry_file(&input)?)
        })
        .await?;
        let mut classpath = vec![libraries.join(jar)];

        for item in step.classpath {
            classpath.push(libraries.join(MavenCoordinate::parse(&item)?.path()));
        }

        let mut args = step
            .args
            .iter()
            .map(|arg| tokens::resolve_argument(arg, &tokens, libraries_arg))
            .collect::<Result<Vec<_>>>()?;

        let mut outputs = Vec::new();
        let mut output_directories = Vec::new();
        for (path, hash) in step.outputs {
            let path = PathBuf::from(tokens::resolve_argument(&path, &tokens, libraries_arg)?);
            let simplified = dunce::simplified(&path);

            let (root, relative) = if let Ok(relative) = simplified.strip_prefix(libraries_arg) {
                (&maven, relative)
            } else if let Ok(relative) = simplified.strip_prefix(processor_root_arg) {
                (&processor_root, relative)
            } else {
                return Err(ModloaderError::Invalid(
                    "processor output escapes the installation Maven and processor roots".into(),
                ));
            };
            let parent = root.create_entry_parent(relative)?;
            let name = relative.file_name().ok_or_else(|| {
                ModloaderError::Invalid("processor output has no file name".into())
            })?;
            output_directories.push(parent.clone());
            outputs.push(ExpectedOutput {
                parent,
                name: name.to_owned(),
                sha1: tokens::expand_tokens(&hash, &tokens)?,
            });
        }

        let mut publish_output = |lines| {
            output_revision += 1;
            op.output(ProcessorOutput {
                stage: OperationStage::RunModloaderProcessors,
                processor_index: index,
                revision: output_revision,
                lines,
            });
        };
        publish_output(Vec::new());

        if mojmaps::is_installertools_main(&main_class) {
            if let Some(task) = mojmaps::parse_task(&args)? {
                let output_path = PathBuf::from(&task.output);
                let simplified_output = dunce::simplified(&output_path);
                let (target_root, target_relative) = if let Ok(relative) =
                    simplified_output.strip_prefix(libraries_arg)
                {
                    (&maven, relative.to_path_buf())
                } else if let Ok(relative) = simplified_output.strip_prefix(processor_root_arg) {
                    (&processor_root, relative.to_path_buf())
                } else {
                    return Err(ModloaderError::Invalid(
                            "DOWNLOAD_MOJMAPS output escapes the installation Maven and processor roots".into(),
                        ));
                };
                let target_parent = target_root.create_entry_parent(&target_relative)?;
                let target_name = target_relative
                    .file_name()
                    .ok_or_else(|| {
                        ModloaderError::Invalid("DOWNLOAD_MOJMAPS output has no file name".into())
                    })?
                    .to_owned();
                output_directories.push(target_parent.clone());

                for directory in &output_directories {
                    directory.verify_location()?;
                }

                if !outputs.is_empty() {
                    if let Some(step_outputs) =
                        processor::verify_existing_outputs(&outputs, cancel).await?
                    {
                        for output in step_outputs {
                            verified.insert(output.path(), output);
                        }
                        continue;
                    }
                } else if task.skip_if_exists && target_parent.open_file(&target_name).is_ok() {
                    continue;
                }

                let source = prepared
                    .mojmaps
                    .get(&(task.version.clone(), task.side.clone()))
                    .ok_or_else(|| {
                        ModloaderError::Invalid(format!(
                            "missing resolved Mojang mappings for {} ({})",
                            task.version, task.side
                        ))
                    })?;

                if !task.sanitize {
                    publish_output(vec![OutputLine {
                        id: 1,
                        text: format!("Task: DOWNLOAD_MOJMAPS ({} {})", task.version, task.side),
                    }]);
                    transfer::download_in(
                        &source.url,
                        Destination::Within(target_root.clone(), target_relative),
                        Some(&source.sha1),
                        cancel,
                    )
                    .await?;
                    for directory in output_directories {
                        directory.verify_location()?;
                    }
                    if !outputs.is_empty() {
                        let step_outputs = processor::verify_existing_outputs(&outputs, cancel)
                            .await?
                            .ok_or_else(|| {
                                ModloaderError::Processor("output checksum mismatch".into())
                            })?;
                        for output in step_outputs {
                            verified.insert(output.path(), output);
                        }
                    }
                    publish_output(vec![
                        OutputLine {
                            id: 1,
                            text: format!(
                                "Task: DOWNLOAD_MOJMAPS ({} {})",
                                task.version, task.side
                            ),
                        },
                        OutputLine {
                            id: 2,
                            text: format!("Downloaded Mojang mappings for {}", task.version),
                        },
                    ]);
                    continue;
                }

                let raw_name = PathBuf::from(format!("mojmaps-raw-{index}.txt"));
                transfer::download_in(
                    &source.url,
                    Destination::Within(prepared.extracted.clone(), raw_name.clone()),
                    Some(&source.sha1),
                    cancel,
                )
                .await?;
                let raw_path = prepared.extracted.path().join(raw_name);
                let extracted_for_jar = prepared.extracted.clone();
                let sanitizer_jar = async_std::task::spawn_blocking(move || {
                    mojmaps::write_sanitizer_jar(&extracted_for_jar)
                })
                .await?;
                classpath.insert(0, sanitizer_jar);
                main_class = mojmaps::SANITIZER_MAIN_CLASS.to_owned();
                args = vec![
                    dunce::simplified(&raw_path).to_string_lossy().into_owned(),
                    task.output,
                    task.format,
                ];
            }
        }

        for directory in &output_directories {
            directory.verify_location()?;
        }

        let failure_log = failure_logs_dir.as_ref().map(|dir| {
            let file_name = match &instance_tag {
                Some(instance) => {
                    format!("instance-{instance}-{generation_tag}-processor-{index}.log")
                }
                None => format!("{generation_tag}-processor-{index}.log"),
            };
            FailureLogTarget {
                directory: dir.clone(),
                file_name: file_name.into(),
            }
        });

        let step_outputs = processor::run_retained(
            ProcessorCommand {
                java: java.clone(),
                main_class,
                classpath,
                readable: installer_readable.clone(),
                args,
                cwd: prepared.extracted.clone(),
                maven: maven.clone(),
                log: prepared
                    .extracted
                    .path()
                    .join(format!("processor-{index}.log")),
                failure_log,
                outputs,
                retention_root: generation.clone(),
            },
            cancel,
            &mut publish_output,
            java_use,
        )
        .await?;

        for directory in output_directories {
            directory.verify_location()?;
        }
        for output in step_outputs {
            verified.insert(output.path(), output);
        }

        // completed += 1;
        // op.update_stage(
        //     OperationStage::RunModloaderProcessors,
        //     completed,
        //     total,
        //     None,
        // );
    }

    Ok(super::VerifiedOutputs(verified))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[cfg(unix)]
    #[async_std::test]
    async fn processor_events_keep_revision_across_client_steps_and_publish_boundaries() {
        use crate::{
            bus::{event::CoreEvent, EventBus},
            data::registry::operation::{
                message::event::{OperationEvent, OperationUpdate},
                OperationRegistry,
            },
        };
        use std::{io::Write, os::unix::fs::PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        let libraries = temp.path().join("libraries");
        let jar = libraries.join(MavenCoordinate::parse("g:processor:1").unwrap().path());
        std::fs::create_dir_all(jar.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(jar).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMain-Class: example.Processor\n\n")
            .unwrap();
        zip.finish().unwrap();

        let java = temp.path().join("fake-java");
        std::fs::write(&java, "#!/bin/sh\nprintf 'processor output\\n'\n").unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();

        let prepared = Prepared {
            profile: serde_json::from_value(json!({
                "minecraft": "1.20.1", "json": "/version.json",
                "processors": [
                    {"jar": "g:processor:1", "sides": ["client"]},
                    {"jar": "g:processor:1", "sides": ["server"]},
                    {"jar": "g:processor:1", "sides": ["client"]},
                ]
            }))
            .unwrap(),
            installer: temp.path().join("installer.jar"),
            extracted: Directory::ensure_path(&temp.path().join("work")).unwrap(),
            mojmaps: HashMap::new(),
        };
        let bus = EventBus::new(32);
        let mut receiver = bus.subscribe();
        let registry = OperationRegistry::new(bus);
        let op = registry.begin(
            "Install".into(),
            vec![OperationStage::RunModloaderProcessors],
        );
        run(
            prepared,
            Directory::ensure_path(libraries.parent().unwrap()).unwrap(),
            Directory::ensure_path(&libraries).unwrap(),
            temp.path().join("minecraft.jar"),
            java,
            &Cancel::default(),
            &op,
        )
        .await
        .unwrap();

        let mut snapshots = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let CoreEvent::Operation(message) = event {
                if let OperationEvent::Update(OperationUpdate::Output(output)) = message.data {
                    snapshots.push(output);
                }
            }
        }
        assert_eq!(snapshots.len(), 4);
        assert_eq!(
            snapshots
                .iter()
                .map(|output| output.revision)
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            snapshots
                .iter()
                .map(|output| output.processor_index)
                .collect::<Vec<_>>(),
            [0, 0, 2, 2]
        );
        assert!(snapshots[0].lines.is_empty());
        assert!(snapshots[2].lines.is_empty());
        assert_eq!(snapshots[1].lines[0].text, "processor output");
        assert_eq!(snapshots[3].lines[0].text, "processor output");
    }

    #[cfg(unix)]
    #[async_std::test]
    async fn processors_receive_a_private_root_inside_the_installer_work_directory() {
        use crate::data::registry::operation::OperationRegistry;
        use crate::{bus::EventBus, data::registry::operation::message::stage::OperationStage};
        use sha1::Digest;
        use std::{io::Write, os::unix::fs::PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        let libraries = temp.path().join("generation/maven");
        let jar = libraries.join(MavenCoordinate::parse("g:processor:1").unwrap().path());
        std::fs::create_dir_all(jar.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(jar).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMain-Class: example.Processor\n\n")
            .unwrap();
        zip.finish().unwrap();

        let java = temp.path().join("fake-java");
        std::fs::write(
            &java,
            "#!/bin/sh\nfor argument; do root=${output-}; output=$argument; done\nprintf processor > \"$root/marker\"\nprintf artifact > \"$output\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();

        let work = temp.path().join("generation/work/installer");
        let prepare = |root_sha1: String| Prepared {
            profile: serde_json::from_value(json!({
                "minecraft": "1.20.1", "json": "/version.json",
                "processors": [{
                    "jar": "g:processor:1",
                    "sides": ["client"],
                    "args": ["{ROOT}", "[g:generated:1]"],
                    "outputs": {
                        "[g:generated:1]": format!("{:x}", sha1::Sha1::digest(b"artifact")),
                        "{ROOT}/marker": root_sha1,
                    },
                }]
            }))
            .unwrap(),
            installer: temp.path().join("installer.jar"),
            extracted: Directory::ensure_path(&work).unwrap(),
            mojmaps: HashMap::new(),
        };
        let registry = OperationRegistry::new(EventBus::new(8));
        let op = registry.begin(
            "Install".into(),
            vec![OperationStage::RunModloaderProcessors],
        );
        for valid in [true, false] {
            let digest = if valid {
                format!("{:x}", sha1::Sha1::digest(b"processor"))
            } else {
                "0".repeat(40)
            };
            let result = run(
                prepare(digest),
                Directory::ensure_path(libraries.parent().unwrap()).unwrap(),
                Directory::ensure_path(&libraries).unwrap(),
                temp.path().join("minecraft.jar"),
                java.clone(),
                &Cancel::default(),
                &op,
            )
            .await;
            if valid {
                result.unwrap();
            } else {
                assert!(
                    matches!(result, Err(ModloaderError::Processor(message)) if message == "output checksum mismatch")
                );
            }
        }

        assert_eq!(
            std::fs::read(work.join(PROCESSOR_ROOT).join("marker")).unwrap(),
            b"processor"
        );
        let output = libraries.join(MavenCoordinate::parse("g:generated:1").unwrap().path());
        assert_eq!(std::fs::read(output).unwrap(), b"artifact");
        let mut written = Vec::new();
        for entry in walk(temp.path()) {
            if entry.file_name() == Some(std::ffi::OsStr::new("marker")) {
                written.push(entry);
            }
        }
        assert_eq!(written, [work.join(PROCESSOR_ROOT).join("marker")]);
    }

    #[cfg(unix)]
    fn walk(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(walk(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    #[async_std::test]
    async fn profile_data_cannot_change_the_core_installation_roots() {
        use crate::bus::EventBus;
        use crate::data::registry::operation::OperationRegistry;

        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::open(temp.path()).unwrap();
        let work = generation.create_relative(Path::new("work")).unwrap();
        let maven = generation.create_relative(Path::new("maven")).unwrap();
        let registry = OperationRegistry::new(EventBus::new(8));
        let op = registry.begin(
            "Install".into(),
            vec![OperationStage::RunModloaderProcessors],
        );

        for name in ["ROOT", "LIBRARY_DIR"] {
            let prepared = Prepared {
                profile: serde_json::from_value(json!({
                    "minecraft": "1.20.1",
                    "json": "/version.json",
                    "data": {(name): {"client": "'custom'"}},
                }))
                .unwrap(),
                installer: work.path().join("installer.jar"),
                extracted: work.clone(),
                mojmaps: HashMap::new(),
            };
            let result = run(
                prepared,
                generation.clone(),
                maven.clone(),
                maven.path().join("minecraft.jar"),
                work.path().join("java"),
                &Cancel::default(),
                &op,
            )
            .await;
            assert!(
                matches!(result, Err(ModloaderError::Invalid(message)) if message.contains(name))
            );
        }
    }

    #[async_std::test]
    async fn modern_installer_preserves_inherited_game_arguments() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let work = Directory::ensure_path(&temp.path().join("work")).unwrap();
        let jar = work.path().join("installer.jar");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&jar).unwrap());
        for (name, value) in [
            (
                "install_profile.json",
                json!({"spec":1,"minecraft":"1.20.1","json":"/version.json"}),
            ),
            (
                "version.json",
                json!({"inheritsFrom":"1.20.1","mainClass":"example.Bootstrap","arguments":{"game":["--launchTarget","forgeclient"]}}),
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(serde_json::to_string(&value).unwrap().as_bytes())
                .unwrap();
        }
        zip.finish().unwrap();
        let mut base = components::Components {
            manifest: serde_json::json_internal!({
                "libraries": [],"arguments": {
                    "game": ["--username","${auth_player_name}","--gameDir","${game_directory}"],"jvm": []
                }
            }),
            ..Default::default()
        };
        prepare(
            InstallerArchive {
                sha1: files::sha1_file(&jar).unwrap(),
                path: jar,
            },
            &work,
            &Directory::ensure_path(&temp.path().join("maven")).unwrap(),
            "1.20.1",
            &mut base,
            &Cancel::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            base.manifest["arguments"]["game"],
            json!([
                "--username",
                "${auth_player_name}",
                "--gameDir",
                "${game_directory}",
                "--launchTarget",
                "forgeclient"
            ])
        );
    }

    #[cfg(target_os = "linux")]
    #[async_std::test]
    async fn processors_can_read_installer_archive_but_cannot_modify_it() {
        use crate::bus::EventBus;
        use crate::data::registry::operation::OperationRegistry;
        use std::{io::Write, os::unix::fs::PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::ensure_path(&temp.path().join("generation")).unwrap();
        let work = generation.create_child(OsStr::new("work")).unwrap();
        let extracted = work.create_child(OsStr::new("installer")).unwrap();
        let maven = generation.create_child(OsStr::new("maven")).unwrap();

        let installer_jar = work.path().join("installer.jar");
        std::fs::write(&installer_jar, b"immutable installer bytes").unwrap();

        let proc_jar = maven
            .path()
            .join(MavenCoordinate::parse("g:processor:1").unwrap().path());
        std::fs::create_dir_all(proc_jar.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(proc_jar).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMain-Class: example.Processor\n\n")
            .unwrap();
        zip.finish().unwrap();

        let cat = ["/usr/bin/cat", "/bin/cat"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .unwrap();
        let cat_jar = maven
            .path()
            .join(MavenCoordinate::parse("g:cat:1").unwrap().path());
        std::fs::create_dir_all(cat_jar.parent().unwrap()).unwrap();
        std::fs::copy(&cat, &cat_jar).unwrap();
        std::fs::set_permissions(&cat_jar, std::fs::Permissions::from_mode(0o755)).unwrap();

        let java = temp.path().join("fake-java");
        std::fs::write(
            &java,
            format!(
                "#!/bin/sh\nfor arg; do last=$arg; done\n'{cat}' \"$last\" > copied.bin || exit 3\n(printf mutated > \"$last\") 2>/dev/null && exit 4\nexit 0\n",
                cat = cat_jar.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();

        let prepared = Prepared {
            profile: serde_json::from_value(json!({
                "minecraft": "1.20.1",
                "json": "/version.json",
                "processors": [{
                    "jar": "g:processor:1",
                    "classpath": ["g:cat:1"],
                    "sides": ["client"],
                    "args": ["{INSTALLER}"],
                }],
            }))
            .unwrap(),
            installer: installer_jar.clone(),
            extracted: extracted.clone(),
            mojmaps: HashMap::new(),
        };
        let registry = OperationRegistry::new(EventBus::new(8));
        let op = registry.begin(
            "Install".into(),
            vec![OperationStage::RunModloaderProcessors],
        );
        run(
            prepared,
            generation,
            maven.clone(),
            maven.path().join("minecraft.jar"),
            java,
            &Cancel::default(),
            &op,
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read(extracted.path().join("copied.bin")).unwrap(),
            b"immutable installer bytes"
        );
        assert_eq!(
            std::fs::read(&installer_jar).unwrap(),
            b"immutable installer bytes"
        );
    }

    #[cfg(target_os = "linux")]
    #[async_std::test]
    async fn download_mojmaps_runs_natively_and_sanitizes_offline_under_confinement() {
        use crate::bus::EventBus;
        use crate::data::registry::operation::OperationRegistry;
        use sha1::Digest;
        use std::io::Write;

        let javac = Path::new("/usr/bin/javac");
        let java = Path::new("/usr/bin/java");
        if !javac.is_file() || !java.is_file() {
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let generation = Directory::ensure_path(&temp.path().join("generation")).unwrap();
        let work = generation.create_child(OsStr::new("work")).unwrap();
        let extracted = work.create_child(OsStr::new("installer")).unwrap();
        let maven = generation.create_child(OsStr::new("maven")).unwrap();

        let tools_jar = maven.path().join(
            MavenCoordinate::parse("net.minecraftforge:installertools:1.4.3")
                .unwrap()
                .path(),
        );
        std::fs::create_dir_all(tools_jar.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&tools_jar).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(
            b"Manifest-Version: 1.0\nMain-Class: net.minecraftforge.installertools.ConsoleTool\n\n",
        )
        .unwrap();
        zip.finish().unwrap();

        // Build a minimal offline `net.minecraftforge.srgutils.IMappingFile` JAR
        // that strips `#` comment lines when `write(..., Format.TSRG, false)` runs.
        let src_dir = temp.path().join("srgutils-src/net/minecraftforge/srgutils");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("IMappingFile.java"),
            r##"package net.minecraftforge.srgutils;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;

public final class IMappingFile {
    public enum Format { TSRG, TSRG2 }
    private final List<String> lines;
    private IMappingFile(List<String> lines) { this.lines = lines; }
    public static IMappingFile load(InputStream in) throws IOException {
        BufferedReader reader = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8));
        List<String> kept = new ArrayList<String>();
        String line;
        while ((line = reader.readLine()) != null) {
            if (!line.startsWith("#")) kept.add(line);
        }
        return new IMappingFile(kept);
    }
    public void write(Path out, Format format, boolean reversed) throws IOException {
        String body = format.name() + "\n" + String.join("\n", lines) + "\n";
        Files.write(out, body.getBytes(StandardCharsets.UTF_8));
    }
}
"##,
        )
        .unwrap();
        let classes_dir = temp.path().join("srgutils-classes");
        std::fs::create_dir_all(&classes_dir).unwrap();
        let status = std::process::Command::new(javac)
            .args(["--release", "8", "-d"])
            .arg(&classes_dir)
            .arg(src_dir.join("IMappingFile.java"))
            .status()
            .unwrap();
        assert!(status.success());

        let srgutils_jar = maven.path().join(
            MavenCoordinate::parse("net.minecraftforge:srgutils:0.5.10")
                .unwrap()
                .path(),
        );
        std::fs::create_dir_all(srgutils_jar.parent().unwrap()).unwrap();
        let mut srg_zip = zip::ZipWriter::new(std::fs::File::create(&srgutils_jar).unwrap());
        for entry in walk(&classes_dir) {
            let rel = entry
                .strip_prefix(&classes_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            srg_zip
                .start_file(rel, zip::write::SimpleFileOptions::default())
                .unwrap();
            srg_zip.write_all(&std::fs::read(&entry).unwrap()).unwrap();
        }
        srg_zip.finish().unwrap();

        let raw_mappings = "# header comment\nnet.minecraft.Client -> a:\n";
        let raw_sha1 = format!("{:x}", sha1::Sha1::digest(raw_mappings.as_bytes()));
        let expected_sanitized = b"TSRG\nnet.minecraft.Client -> a:\n";
        let sanitized_sha1 = format!("{:x}", sha1::Sha1::digest(expected_sanitized));

        let server = httpmock::MockServer::start();
        let _mock = server.mock(|when, then| {
            when.path("/client.txt");
            then.status(200).body(raw_mappings);
        });

        let mut mojmaps = HashMap::new();
        mojmaps.insert(
            ("1.20.1".into(), "client".into()),
            mojmaps::MojmapsSource {
                url: server.url("/client.txt"),
                sha1: raw_sha1,
            },
        );

        let prepared = Prepared {
            profile: serde_json::from_value(json!({
                "minecraft": "1.20.1",
                "json": "/version.json",
                "data": {
                    "MOJMAPS_PLAIN": {"client": "[net.minecraft:client:1.20.1:mappings@txt]"},
                    "MOJMAPS_TSRG": {"client": "[net.minecraft:client:1.20.1:mappings@tsrg]"},
                    "MOJMAPS_TSRG_SHA": {"client": format!("'{sanitized_sha1}'")},
                },
                "processors": [
                    {
                        "jar": "net.minecraftforge:installertools:1.4.3",
                        "args": [
                            "--task", "DOWNLOAD_MOJMAPS",
                            "--version", "1.20.1",
                            "--side", "{SIDE}",
                            "--output", "{MOJMAPS_PLAIN}"
                        ]
                    },
                    {
                        "jar": "net.minecraftforge:installertools:1.4.3",
                        "classpath": ["net.minecraftforge:srgutils:0.5.10"],
                        "args": [
                            "--task", "DOWNLOAD_MOJMAPS",
                            "--sanitize",
                            "--version", "1.20.1",
                            "--side", "{SIDE}",
                            "--output", "{MOJMAPS_TSRG}"
                        ],
                        "outputs": {
                            "{MOJMAPS_TSRG}": "{MOJMAPS_TSRG_SHA}"
                        }
                    }
                ]
            }))
            .unwrap(),
            installer: work.path().join("installer.jar"),
            extracted,
            mojmaps,
        };

        let registry = OperationRegistry::new(EventBus::new(16));
        let op = registry.begin(
            "Install".into(),
            vec![OperationStage::RunModloaderProcessors],
        );
        run(
            prepared,
            generation,
            maven.clone(),
            maven.path().join("minecraft.jar"),
            java.to_path_buf(),
            &Cancel::default(),
            &op,
        )
        .await
        .unwrap();

        let plain_out = maven.path().join(
            MavenCoordinate::parse("net.minecraft:client:1.20.1:mappings@txt")
                .unwrap()
                .path(),
        );
        let tsrg_out = maven.path().join(
            MavenCoordinate::parse("net.minecraft:client:1.20.1:mappings@tsrg")
                .unwrap()
                .path(),
        );
        assert_eq!(std::fs::read(plain_out).unwrap(), raw_mappings.as_bytes());
        assert_eq!(std::fs::read(tsrg_out).unwrap(), expected_sanitized);
    }
}
