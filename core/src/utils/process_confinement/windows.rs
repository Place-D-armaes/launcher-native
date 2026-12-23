//! Private runtime and classpath copies for a dedicated LPAC identity.

use super::{
    runtime_home,
    windows_identity::{Access, Identity},
};
use crate::utils::files::{
    directory::{Directory, EntryKind},
    owned_directory::OwnedDirectory,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use windows_sys::Win32::{
    Security::SECURITY_CAPABILITIES,
    Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
};

pub(super) const STAGING_PREFIX: &str = ".sonata-lpac-";

pub(super) struct Prepared {
    identity: Identity,
    staging: OwnedDirectory,
    executable: PathBuf,
    classpath: OsString,
    possibly_live: bool,
}

impl Prepared {
    pub(super) fn new(
        executable: &Path,
        classpath: &[PathBuf],
        readable: &[PathBuf],
        writable: &[&Arc<Directory>],
        scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        scratch_parent.verify_location()?;
        for directory in writable {
            directory.verify_location()?;
            if directory.path() == scratch_parent.path()
                || !directory.path().starts_with(scratch_parent.path())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "processor writable directories must be below the retained generation",
                ));
            }
            check_writable_tree(directory)?;
        }
        let mut readable_files = Vec::with_capacity(readable.len());
        for input in readable {
            let input = std::path::absolute(input)?;
            if input == scratch_parent.path() || !input.starts_with(scratch_parent.path()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "processor readable inputs must be below the retained generation",
                ));
            }
            let (source, name) = source_entry(&input)?;
            if source.entry_kind(name)? != EntryKind::Regular {
                return Err(redirected_entry());
            }
            let file = source.open_file(name)?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if info.nNumberOfLinks != 1 {
                return Err(redirected_entry());
            }
            readable_files.push(file);
        }
        // Open every source ancestor without following reparse points.
        let executable = std::path::absolute(executable)?;
        let (parent, name) = source_entry(&executable)?;
        parent.open_file(name)?;
        let runtime = runtime_home(&executable).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "processor Java must reside in a complete runtime with a release file",
            )
        })?;
        let source_runtime = Directory::open(&runtime)?;
        let relative_java = executable
            .strip_prefix(&runtime)
            .map_err(io::Error::other)?;

        let staging = OwnedDirectory::create_in(scratch_parent, STAGING_PREFIX)?;
        let identity = Identity::new()?;
        let mut prepared = Self {
            identity,
            staging,
            executable: PathBuf::new(),
            classpath: OsString::new(),
            possibly_live: false,
        };
        let root = prepared.staging.directory();
        // Record the profile name durably before any ACL mutations or copies so
        // startup recovery can delete the OS profile if this process crashes.
        root.write_bytes(
            OsStr::new("profile"),
            format!(
                "version=1\nprofile={}\nowner_pid={}\n",
                prepared.identity.profile_name(),
                std::process::id()
            )
            .as_bytes(),
        )?;

        // Grant ReadExecute only on the runtime/classpath subtrees, keeping the
        // staging root metadata (`.sonata-owner`, `profile`, `child`) private.
        let staged_runtime = root.create_child(OsStr::new("runtime"))?;
        copy_tree(&prepared.identity, &source_runtime, &staged_runtime)?;
        staged_runtime.open_entry_file(relative_java)?;
        prepared.executable =
            dunce::simplified(&staged_runtime.path().join(relative_java)).to_path_buf();
        tracing::info!(
            profile = prepared.identity.profile_name(),
            source_runtime = %source_runtime.path().display(),
            staged_executable = %prepared.executable.display(),
            classpath_count = classpath.len(),
            readable_count = readable.len(),
            writable_count = writable.len(),
            "prepared Windows AppContainer staging for processor"
        );

        let staged_classpath = root.create_child(OsStr::new("classpath"))?;
        prepared
            .identity
            .grant_directory(&staged_classpath, Access::ReadExecute)?;
        let mut entries = Vec::with_capacity(classpath.len());
        for (index, input) in classpath.iter().enumerate() {
            let (source, name) = source_entry(input)?;
            let slot = staged_classpath.create_child(OsStr::new(&index.to_string()))?;
            prepared
                .identity
                .grant_directory(&slot, Access::ReadExecute)?;
            copy_entry(&prepared.identity, &source, name, &slot)?;
            entries.push(dunce::simplified(&slot.path().join(name)).to_path_buf());
        }
        prepared.classpath = std::env::join_paths(entries).map_err(io::Error::other)?;
        if classpath.is_empty() {
            // Java interprets an empty classpath as the working directory.
            prepared.classpath = dunce::simplified(staged_classpath.path())
                .as_os_str()
                .to_owned();
        }

        for directory in writable {
            prepared
                .identity
                .grant_directory(directory, Access::Modify)?;
        }
        for file in &readable_files {
            prepared.identity.grant_file(file, Access::ReadExecute)?;
        }
        Ok(prepared)
    }

    pub(super) fn apply(&self, command: &mut Command) -> io::Result<()> {
        let mut args = command.get_args();
        let temporary = args.next().ok_or(io::ErrorKind::InvalidInput)?;
        if args.next() != Some(OsStr::new("-cp")) || args.next().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "processor command is missing its classpath option",
            ));
        }
        let mut staged = Command::new(&self.executable);
        staged.env_clear();
        staged.envs(
            command
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        if let Some(directory) = command.get_current_dir() {
            staged.current_dir(dunce::simplified(directory));
        }
        staged
            .arg(temporary)
            .arg("-cp")
            .arg(&self.classpath)
            .args(args);
        *command = staged;
        Ok(())
    }

    pub(super) fn capabilities(&self) -> &SECURITY_CAPABILITIES {
        self.identity.capabilities()
    }

    pub(super) fn record_child(&mut self, pid: u32) {
        self.possibly_live = true;
        if let Err(error) = self
            .staging
            .directory()
            .write_bytes(OsStr::new("child"), pid.to_string().as_bytes())
        {
            tracing::warn!(%error, pid, "could not record sandbox child identity");
        }
    }

    pub(super) fn finish(&mut self, acknowledged: bool) {
        if acknowledged {
            self.possibly_live = false;
        }
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if self.possibly_live {
            self.staging.retain();
        } else if let Err(error) = self.identity.cleanup_after_exit() {
            self.staging.retain();
            tracing::warn!(%error, "could not remove processor AppContainer profile");
        }
    }
}

fn source_entry(path: &Path) -> io::Result<(Arc<Directory>, &OsStr)> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    Ok((Directory::open(parent)?, name))
}

fn copy_tree(
    identity: &Identity,
    source: &Arc<Directory>,
    target: &Arc<Directory>,
) -> io::Result<()> {
    identity.grant_directory(target, Access::ReadExecute)?;
    for name in source.entry_names()? {
        copy_entry(identity, source, &name, target)?;
    }
    Ok(())
}

fn copy_entry(
    identity: &Identity,
    source: &Arc<Directory>,
    name: &OsStr,
    target: &Arc<Directory>,
) -> io::Result<()> {
    match source.entry_kind(name)? {
        EntryKind::Directory => {
            let source = source.open_relative(Path::new(name))?;
            let target = target.create_child(name)?;
            copy_tree(identity, &source, &target)
        }
        EntryKind::Regular => {
            let mut input = source.open_file(name)?;
            let mut output = target.create_private_file(name)?;
            io::copy(&mut input, &mut output)?;
            identity.grant_file(&output, Access::ReadExecute)
        }
        EntryKind::Link => Err(redirected_entry()),
    }
}

// Granting access to an existing hard link would authorize the other names of
// that file as well. Writable trees must contain only independent regular files.
fn check_writable_tree(directory: &Arc<Directory>) -> io::Result<()> {
    for name in directory.entry_names()? {
        match directory.entry_kind(&name)? {
            EntryKind::Directory => {
                check_writable_tree(&directory.open_relative(Path::new(&name))?)?
            }
            EntryKind::Regular => {
                let file: File = directory.open_file(&name)?;
                let mut info = BY_HANDLE_FILE_INFORMATION::default();
                if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                if info.nNumberOfLinks != 1 {
                    return Err(redirected_entry());
                }
            }
            EntryKind::Link => return Err(redirected_entry()),
        }
    }
    Ok(())
}

fn redirected_entry() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "processor sandbox tree contains a redirected entry",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::process_group::{ProcessGroup, ProcessorChild};
    use std::{fs, net::TcpListener, time::Duration};

    const WORKER_ENV: &str = "SONATA_LPAC_FIXTURE";
    const WORKER: &str = "utils::process_confinement::windows::tests::lpac_worker";

    #[test]
    fn lpac_worker() {
        let Some(fixture) = std::env::var_os(WORKER_ENV) else {
            return;
        };
        let fixture = PathBuf::from(fixture);
        let staged_input = PathBuf::from(std::env::var_os("SONATA_LPAC_INPUT").unwrap());
        assert_eq!(fs::read(&staged_input).unwrap(), b"approved");
        assert_eq!(
            fs::write(&staged_input, b"overwritten").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::read(fixture.join("unrelated")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(fs::write(fixture.join("outside"), b"escaped").is_err());
        fs::write(fixture.join("generation/work/allowed"), b"work").unwrap();
        fs::write(fixture.join("generation/maven/allowed"), b"maven").unwrap();
        let server: std::net::SocketAddr = std::env::var("SONATA_LPAC_SERVER")
            .unwrap()
            .parse()
            .unwrap();
        assert!(std::net::TcpStream::connect_timeout(&server, Duration::from_secs(2)).is_err());
        assert!(std::env::var_os("PATH").is_none());
    }

    fn fixture(
        root: &Path,
    ) -> (
        Arc<Directory>,
        Arc<Directory>,
        Arc<Directory>,
        PathBuf,
        PathBuf,
    ) {
        let root = Directory::open_beneath(root, Path::new(""), true)
            .unwrap()
            .unwrap();
        let generation = root.create_child(OsStr::new("generation")).unwrap();
        let work = generation.create_child(OsStr::new("work")).unwrap();
        let maven = generation.create_child(OsStr::new("maven")).unwrap();
        let runtime = root.create_child(OsStr::new("jdk")).unwrap();
        runtime.create_child(OsStr::new("lib")).unwrap();
        runtime
            .write_bytes(OsStr::new("release"), b"fixture")
            .unwrap();
        let bin = runtime.create_child(OsStr::new("bin")).unwrap();
        let java = bin.path().join("java.exe");
        let jar = root.path().join("input.jar");
        fs::write(&jar, b"approved").unwrap();
        fs::write(root.path().join("unrelated"), b"private").unwrap();
        (generation, work, maven, java, jar)
    }

    #[async_std::test]
    async fn native_lpac_allows_only_staged_and_writable_inputs_and_releases_after_job_exit() {
        let root = tempfile::tempdir().unwrap();
        let (generation, work, maven, java, jar) = fixture(root.path());
        fs::copy(std::env::current_exe().unwrap(), &java).unwrap();
        let mut prepared =
            Prepared::new(&java, &[jar.clone()], &[], &[&work, &maven], &generation).unwrap();
        let stage = prepared.staging.directory().path().to_owned();
        assert!(!stage.starts_with(work.path()));
        assert!(!prepared.executable.to_string_lossy().contains(r"\\?\"));
        assert!(!prepared.classpath.to_string_lossy().contains(r"\\?\"));
        let staged_input = std::env::split_paths(&prepared.classpath).next().unwrap();
        fs::write(&jar, b"source changed").unwrap();
        assert_eq!(fs::read(&staged_input).unwrap(), b"approved");
        assert_eq!(prepared.capabilities().CapabilityCount, 0);

        // The production rewrite stages the JVM and classpath and preserves
        // the remaining arguments. Run the native test binary in its staged
        // location with the test harness arguments to exercise the OS policy.
        let mut command = Command::new(&java);
        command
            .args(["-Djava.io.tmpdir=fixture", "-cp", "old", "Main"])
            .current_dir(work.path())
            .env("SONATA_LPAC_EXPLICIT", "retained");
        prepared.apply(&mut command).unwrap();
        assert_eq!(command.get_program(), prepared.executable.as_os_str());
        assert_eq!(
            command.get_args().nth(2),
            Some(prepared.classpath.as_os_str())
        );
        assert_eq!(command.get_args().nth(3), Some(OsStr::new("Main")));
        assert_eq!(
            command.get_current_dir(),
            Some(dunce::simplified(work.path()))
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let temporary = work.create_child(OsStr::new("tmp")).unwrap();
        let simplified_temp = dunce::simplified(temporary.path());
        let mut command = Command::new(&prepared.executable);
        command
            .args(["--exact", WORKER, "--nocapture"])
            .current_dir(dunce::simplified(work.path()))
            .env_clear()
            .env(WORKER_ENV, dunce::simplified(root.path()))
            .env("SONATA_LPAC_INPUT", &staged_input)
            .env(
                "SONATA_LPAC_SERVER",
                listener.local_addr().unwrap().to_string(),
            );
        for name in [
            "SystemRoot",
            "SystemDrive",
            "windir",
            "USERPROFILE",
            "LOCALAPPDATA",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        for name in ["TMPDIR", "TMP", "TEMP"] {
            command.env(name, simplified_temp);
        }
        let mut group = ProcessGroup::prepare(&mut command).unwrap();
        let (mut out, stdout) = io::pipe().unwrap();
        let (mut err, stderr) = io::pipe().unwrap();
        let mut child =
            ProcessorChild::spawn_confined(command, stdout, stderr, prepared.capabilities())
                .unwrap();
        prepared.record_child(child.id());
        assert!(stage.join("child").is_file());
        group.attach(&child).unwrap();
        let status = async_std::future::timeout(Duration::from_secs(15), child.status()).await;
        let acknowledged =
            group.terminate(Duration::from_secs(5)).await && matches!(&status, Ok(Ok(_)));
        prepared.finish(acknowledged);
        drop(child);
        drop(prepared);
        assert!(acknowledged);
        let mut output = String::new();
        use std::io::Read;
        out.read_to_string(&mut output).unwrap();
        err.read_to_string(&mut output).unwrap();
        assert!(status.unwrap().unwrap().success(), "{output}");
        assert!(output.contains("1 passed"), "{output}");
        assert!(!stage.exists());
        assert!(!root.path().join("outside").exists());
    }

    #[test]
    fn preparation_rolls_back_owned_staging_after_missing_input() {
        let root = tempfile::tempdir().unwrap();
        let (generation, work, maven, java, jar) = fixture(root.path());
        fs::write(&java, b"fixture runtime").unwrap();
        let missing = root.path().join("missing.jar");
        let result = Prepared::new(
            &java,
            &[jar.clone(), missing],
            &[],
            &[&work, &maven],
            &generation,
        );
        assert!(result.is_err());
        assert!(!generation
            .entry_names()
            .unwrap()
            .iter()
            .any(|name| { name.to_string_lossy().starts_with(STAGING_PREFIX) }));
        assert_eq!(fs::read(jar).unwrap(), b"approved");
    }

    #[test]
    fn writable_hard_links_are_rejected_before_profile_creation() {
        let root = tempfile::tempdir().unwrap();
        let (generation, work, maven, java, jar) = fixture(root.path());
        fs::hard_link(&jar, work.path().join("redirected")).unwrap();
        let Err(error) = Prepared::new(&java, &[], &[], &[&work, &maven], &generation) else {
            panic!("writable hard link was accepted");
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read(jar).unwrap(), b"approved");
    }
}
