use super::*;
use std::fs;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
fn output_directory_command(root: &Path) -> ProcessorCommand {
    let mut command = super::tests::command(root, "exec /bin/mkdir output");
    // This shell fixture invokes one external helper. Declare that exact input
    // just as a real processor declares its classpath, without opening /bin.
    command.classpath.push("/bin/mkdir".into());
    command
}

pub(super) async fn managed_use(root: &std::path::Path) -> crate::java::managed::process::JavaUse {
    let db = std::sync::Arc::new(
        crate::data::db::Database::init("sqlite::memory:")
            .await
            .unwrap(),
    );
    crate::java::managed::process::JavaRetention::new(db, root.to_owned())
        .begin(&Cancellation::new())
        .await
        .unwrap()
}

#[cfg(unix)]
#[async_std::test]
async fn output_read_failure_after_exit_releases_both_processor_pins() {
    use crate::utils::process_pin::allows_cleanup;

    let dir = tempfile::tempdir().unwrap();
    let java_root = dir.path().join("java");
    let java_use = managed_use(&java_root).await;
    let generation = dir.path().join("generation");
    fs::create_dir(&generation).unwrap();

    // The preflight sees a missing output. The successful child then creates a
    // directory at that path so the post-exit checksum read returns an I/O error.
    let mut command = output_directory_command(&generation);
    let output = generation.join("output");
    command.outputs.push(ExpectedOutput {
        parent: command.cwd.clone(),
        name: "output".into(),
        sha1: "0".repeat(40),
    });
    let result = run_retained(command, &Cancellation::new(), |_| {}, Some(&java_use)).await;

    assert!(matches!(
        result,
        Err(ModloaderError::Io(error)) if error.kind() == io::ErrorKind::Other
    ));
    assert!(output.is_dir());
    assert!(!allows_cleanup(&java_root.join(".managed")).unwrap());
    java_use.finish(true);
    assert!(allows_cleanup(&generation).unwrap(), "generation pin");
    assert!(
        allows_cleanup(&java_root.join(".managed")).unwrap(),
        "Java child pin"
    );
}

#[cfg(windows)]
#[async_std::test]
async fn invalid_staged_executable_releases_both_processor_pins() {
    use crate::utils::process_pin::allows_cleanup;
    let temp = tempfile::tempdir().unwrap();
    let root = Directory::open(temp.path()).unwrap();
    let generation = root
        .create_child(std::ffi::OsStr::new("generation"))
        .unwrap();
    let work = generation
        .create_child(std::ffi::OsStr::new("work"))
        .unwrap();
    let maven = generation
        .create_child(std::ffi::OsStr::new("maven"))
        .unwrap();
    let java_root = root.path().join("java");
    let java_use = managed_use(&java_root).await;
    let runtime = java_root.join("runtime");
    fs::create_dir_all(runtime.join("lib")).unwrap();
    fs::create_dir_all(runtime.join("bin")).unwrap();
    fs::write(runtime.join("release"), b"fixture").unwrap();
    let java = runtime.join("bin/java.exe");
    fs::write(&java, b"invalid PE").unwrap();
    let command = ProcessorCommand {
        java,
        main_class: "Main".into(),
        classpath: Vec::new(),
        readable: Vec::new(),
        args: Vec::new(),
        cwd: work.clone(),
        maven,
        log: work.path().join("processor.log"),
        failure_log: None,
        outputs: Vec::new(),
        retention_root: generation.clone(),
    };

    let result = run_retained(command, &Cancellation::new(), |_| {}, Some(&java_use)).await;
    assert!(matches!(
        result,
        Err(ModloaderError::Io(error)) if error.raw_os_error() == Some(193)
    ));
    assert!(!allows_cleanup(&java_root.join(".managed")).unwrap());
    java_use.finish(true);
    assert!(allows_cleanup(&java_root.join(".managed")).unwrap());
    assert!(allows_cleanup(generation.path()).unwrap());
    assert_eq!(generation.entry_names().unwrap().len(), 3);
}
