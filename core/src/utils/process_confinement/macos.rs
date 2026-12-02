//! Seatbelt policy for an external installer. The fixed system helper enters
//! the sandbox before exec; neither a shell nor an unconfined fallback is used.
//!
//! sandbox-exec is deprecated by Apple, but remains the shipped mechanism for
//! applying a custom Seatbelt policy to an arbitrary external JVM. Its absence
//! is an unsupported-host error. Native profile/JVM compatibility is tested on
//! macOS separately from portable policy construction.
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use super::ConfinementPolicy;

const HELPER: &str = "/usr/bin/sandbox-exec";

// Do not add a broad home, /etc, /private or /usr/local grant. JVM distribution
// files and classpath inputs come from the explicit per-operation policy.
const SYSTEM_READ_DIRS: &[&str] = &[
    "/System/Library",
    "/usr/lib",
    "/System/Cryptexes/OS/usr/lib",
    "/System/Cryptexes/OS/System/Library",
    "/System/Volumes/Preboot/Cryptexes/OS/usr/lib",
    "/System/Volumes/Preboot/Cryptexes/OS/System/Library",
    "/usr/share/locale",
    "/usr/share/icu",
    "/usr/share/zoneinfo.default",
    "/private/var/db/dyld",
    "/private/var/db/timezone",
];
const SYSTEM_READ_FILES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    // CoreFoundation's public identity fallback, not the credential database.
    "/private/etc/passwd",
];
// In particular do not permit process-argument/environment sysctls. Hardware
// and OS values needed by the runtime are named individually.
const SYSTEM_SYSCTLS: &[&str] = &[
    "hw.activecpu",
    "hw.availcpu",
    "hw.busfrequency_compat",
    "hw.byteorder",
    "hw.cachelinesize",
    "hw.cachelinesize_compat",
    "hw.cpufrequency",
    "hw.cpufrequency_compat",
    "hw.cpufamily",
    "hw.cputype",
    "hw.cpusubtype",
    "hw.logicalcpu",
    "hw.logicalcpu_max",
    "hw.machine",
    "hw.memsize",
    "hw.ncpu",
    "hw.pagesize",
    "hw.pagesize_compat",
    "hw.physicalcpu",
    "hw.physicalcpu_max",
    "hw.tbfrequency_compat",
    "hw.vectorunit",
    "kern.argmax",
    "kern.hostname",
    "kern.maxfilesperproc",
    "kern.osproductversion",
    "kern.osrelease",
    "kern.ostype",
    "kern.osversion",
    "kern.secure_kernel",
    "kern.usrstack64",
    "kern.version",
    "sysctl.proc_cputype",
    "vm.swapusage",
];

#[derive(Debug)]
pub(super) struct Prepared {
    profile: String,
    parameters: Vec<(String, PathBuf)>,
    executable: PathBuf,
    single_process: bool,
}

impl Prepared {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) fn new(policy: &ConfinementPolicy) -> io::Result<Self> {
        let metadata = fs::metadata(HELPER).map_err(|error| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("macOS Seatbelt helper unavailable: {error}"),
            )
        })?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "macOS Seatbelt helper is not a regular executable",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "macOS Seatbelt helper is not executable",
                ));
            }
        }
        Self::policy(&policy.executable, &policy.readable, &policy.writable)
    }

    /// Optional contract for processors that need JVM threads but no OS child.
    /// Compatible mode (`new`) is the default; single-process mode is retained
    /// as an explicit opt-in policy.
    #[allow(dead_code)]
    pub(super) fn new_single_process(policy: &ConfinementPolicy) -> io::Result<Self> {
        Self::new(policy).map(Self::without_subprocesses)
    }

    #[allow(dead_code)]
    fn without_subprocesses(mut self) -> Self {
        self.profile = self
            .profile
            .replace("(allow process-fork)", "(deny process-fork)");
        self.single_process = true;
        self
    }

    #[allow(dead_code)]
    pub(super) fn is_single_process(&self) -> bool {
        self.single_process
    }

    pub(super) fn policy(
        executable: &Path,
        readable: &[PathBuf],
        writable: &[PathBuf],
    ) -> io::Result<Self> {
        let mut profile = String::from(
            "(version 1)\n(deny default)\n(deny network*)\n\
             (allow process-fork)\n\
             (allow file-read-metadata)\n\
             (allow signal (target self))\n\
             (allow mach-task-name (target self))\n\
             (allow process-info-pidinfo (target self))\n",
        );
        profile.push_str("(allow sysctl-read");
        for name in SYSTEM_SYSCTLS {
            profile.push_str(&format!(" (sysctl-name \"{name}\")"));
        }
        profile.push_str(")\n");
        let mut parameters = Vec::new();
        for path in readable {
            let is_dir = fs::metadata(path)?.is_dir();
            grant(&mut profile, &mut parameters, path, is_dir, false);
        }
        // Explicit executable read permission is needed for dyld/code loading.
        grant(&mut profile, &mut parameters, executable, false, false);
        for path in SYSTEM_READ_DIRS {
            grant(&mut profile, &mut parameters, Path::new(path), true, false);
        }
        for path in SYSTEM_READ_FILES {
            grant(&mut profile, &mut parameters, Path::new(path), false, false);
        }
        // JVM/processor output and temporary files share the approved staging
        // roots. Read access here is needed to inspect generated intermediates.
        for path in writable {
            grant(&mut profile, &mut parameters, path, true, true);
        }
        profile.push_str("(allow file-write-data (literal \"/dev/null\"))\n");
        Ok(Self {
            profile,
            parameters,
            executable: executable.to_owned(),
            single_process: false,
        })
    }

    /// Call before assigning stdio. The production caller supplies an already
    /// cleared environment, which remains cleared after replacing the command.
    pub(super) fn apply(&self, command: &mut Command) -> io::Result<()> {
        if fs::canonicalize(command.get_program())? != self.executable {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sandbox executable differs from the approved processor",
            ));
        }
        let args: Vec<OsString> = command.get_args().map(Into::into).collect();
        let current_dir = command.get_current_dir().map(Path::to_owned);
        let env: Vec<(OsString, Option<OsString>)> = command
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(Into::into)))
            .collect();
        let mut sandbox = Command::new(HELPER);
        sandbox.arg("-p").arg(&self.profile);
        for (name, path) in &self.parameters {
            let mut binding = OsString::from(name);
            binding.push("=");
            binding.push(path);
            sandbox.arg("-D").arg(binding);
        }
        sandbox
            .arg("--")
            .arg(&self.executable)
            .args(args)
            .env_clear();
        for (key, value) in env {
            if let Some(value) = value {
                sandbox.env(key, value);
            }
        }
        if let Some(directory) = current_dir {
            sandbox.current_dir(directory);
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::process::CommandExt;
            let single_process = self.single_process;
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let max_fd = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
                limit.rlim_cur.min(4096) as libc::c_int
            } else {
                4096
            };
            // SAFETY: only async-signal-safe syscalls (`fcntl`, `setsid`) run
            // after fork. Marking non-stdio descriptors close-on-exec keeps
            // Rust's spawn error pipe usable until exec while ensuring no
            // inherited descriptor survives into the sandboxed child.
            unsafe {
                sandbox.pre_exec(move || {
                    for fd in 3..max_fd {
                        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    }
                    if single_process && libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(not(target_os = "macos"))]
        if self.single_process {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "single-process Seatbelt requires macOS",
            ));
        }
        *command = sandbox;
        Ok(())
    }
}

fn grant(
    profile: &mut String,
    parameters: &mut Vec<(String, PathBuf)>,
    path: &Path,
    directory: bool,
    writable: bool,
) {
    let name = format!("SONATA_PATH_{}", parameters.len());
    let filter = if directory { "subpath" } else { "literal" };
    let operations = if writable {
        "file-read* file-map-executable process-exec file-write*"
    } else {
        "file-read* file-map-executable process-exec"
    };
    // Paths are argv parameter values, never parsed as SBPL source text.
    profile.push_str(&format!(
        "(allow {operations} ({filter} (param \"{name}\")))\n"
    ));
    parameters.push((name, path.to_owned()));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Inputs {
        executable: PathBuf,
        readable: Vec<PathBuf>,
        writable: Vec<PathBuf>,
    }

    fn fixture() -> (tempfile::TempDir, Inputs) {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime");
        let work = root.path().join("work with spaces");
        fs::create_dir(&runtime).unwrap();
        fs::create_dir(&work).unwrap();
        let executable = runtime.join("java");
        fs::write(&executable, b"fixture").unwrap();
        let library = root.path().join(if cfg!(windows) {
            "library (name).jar"
        } else {
            "library\"(name).jar"
        });
        fs::write(&library, b"classpath").unwrap();
        let policy = Inputs {
            executable,
            readable: vec![runtime, library],
            writable: vec![work],
        };
        (root, policy)
    }

    #[test]
    fn profile_keeps_paths_in_parameters_and_denies_network_without_default_grants() {
        let (_root, policy) = fixture();
        let prepared =
            Prepared::policy(&policy.executable, &policy.readable, &policy.writable).unwrap();
        assert!(prepared
            .profile
            .starts_with("(version 1)\n(deny default)\n(deny network*)"));
        assert!(!prepared.profile.contains("allow default"));
        assert!(!prepared.profile.contains("allow network"));
        assert!(!prepared.profile.contains("(allow sysctl-read)"));
        assert!(!prepared.profile.contains("procargs"));
        for path in policy.readable.iter().chain(&policy.writable) {
            assert!(!prepared.profile.contains(path.to_str().unwrap()));
            assert!(prepared.parameters.iter().any(|(_, actual)| actual == path));
        }
        assert!(prepared
            .profile
            .contains("(literal (param \"SONATA_PATH_1\"))"));
        assert!(prepared.profile.contains("file-write* (subpath"));
        assert!(!prepared
            .parameters
            .iter()
            .any(|(_, path)| path == Path::new("/etc")
                || path == Path::new("/private")
                || path == Path::new("/System")
                || path == Path::new("/System/Volumes")
                || path == Path::new("/System/Volumes/Data")
                || path == Path::new("/Users")
                || path == Path::new("/")
                || path == Path::new("/usr/local")));
    }

    #[test]
    fn wrapper_preserves_arguments_directory_and_only_explicit_environment() {
        let (_root, mut policy) = fixture();
        policy.executable = fs::canonicalize(&policy.executable).unwrap();
        let prepared =
            Prepared::policy(&policy.executable, &policy.readable, &policy.writable).unwrap();
        let mut command = Command::new(&policy.executable);
        command
            .args(["-cp", "one two.jar", "Fixture"])
            .current_dir(&policy.writable[0])
            .env_clear()
            .env("TMPDIR", &policy.writable[0]);
        prepared.apply(&mut command).unwrap();
        assert_eq!(command.get_program(), HELPER);
        let args: Vec<_> = command.get_args().map(OsString::from).collect();
        assert_eq!(
            &args[args.len() - 4..],
            [
                OsString::from(&policy.executable),
                "-cp".into(),
                "one two.jar".into(),
                "Fixture".into()
            ]
        );
        assert_eq!(
            command.get_current_dir(),
            Some(policy.writable[0].as_path())
        );
        assert_eq!(command.get_envs().count(), 1);
    }

    #[test]
    fn optional_single_process_policy_denies_children_without_changing_default() {
        let (_root, policy) = fixture();
        let ordinary =
            Prepared::policy(&policy.executable, &policy.readable, &policy.writable).unwrap();
        assert!(!ordinary.is_single_process());
        assert!(ordinary.profile.contains("(allow process-fork)"));
        let strict = ordinary.without_subprocesses();
        assert!(strict.is_single_process());
        assert!(strict.profile.contains("(deny process-fork)"));
        assert!(!strict.profile.contains("(allow process-fork)"));
    }

    #[test]
    fn processor_policy_builds_compatible_seatbelt_profile_with_canonical_roots() {
        let root = tempfile::tempdir().unwrap();
        let root_dir = crate::utils::files::directory::Directory::open(root.path()).unwrap();
        let generation = root_dir
            .create_child(std::ffi::OsStr::new("generation"))
            .unwrap();
        let work = generation
            .create_child(std::ffi::OsStr::new("work"))
            .unwrap();
        let maven = generation
            .create_child(std::ffi::OsStr::new("maven"))
            .unwrap();
        let jdk = root.path().join("jdk");
        fs::create_dir_all(jdk.join("bin")).unwrap();
        fs::create_dir_all(jdk.join("lib")).unwrap();
        fs::write(jdk.join("release"), b"JAVA_VERSION=\"21\"\n").unwrap();
        let java = jdk.join("bin/java");
        fs::write(&java, b"fixture").unwrap();
        let jar = root.path().join("installer.jar");
        fs::write(&jar, b"jar").unwrap();

        let policy =
            ConfinementPolicy::new(&java, &[jar.clone()], &[], &[&work, &maven], &generation)
                .unwrap();
        let prepared =
            Prepared::policy(&policy.executable, &policy.readable, &policy.writable).unwrap();
        assert!(!prepared.is_single_process());
        assert!(prepared.profile.contains("(allow process-fork)"));
        assert!(prepared.profile.contains("(allow file-read-metadata)"));
        assert!(prepared.profile.contains("(deny network*)"));
        assert!(prepared
            .parameters
            .iter()
            .any(|(_, path)| path == &fs::canonicalize(&jdk).unwrap()));
        assert!(prepared
            .parameters
            .iter()
            .any(|(_, path)| path == &fs::canonicalize(&jar).unwrap()));
        assert!(prepared
            .parameters
            .iter()
            .any(|(_, path)| path == &fs::canonicalize(work.path()).unwrap()));
        assert!(prepared
            .parameters
            .iter()
            .any(|(_, path)| path == &fs::canonicalize(maven.path()).unwrap()));

        #[cfg(not(target_os = "macos"))]
        {
            let err = Prepared::new(&policy).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn controlled_macos_worker() {
        let Some(root) = std::env::var_os("SONATA_MACOS_SANDBOX_WORKER") else {
            return;
        };
        let root = PathBuf::from(root);
        println!("sonata-macos-stdout");
        eprintln!("sonata-macos-stderr");
        assert_eq!(fs::read(root.join("input.jar")).unwrap(), b"approved input");
        assert!(fs::read(root.join("unrelated/private.txt")).is_err());
        assert!(fs::read(root.join("work/alias")).is_err());
        assert!(fs::write(root.join("unrelated/new.txt"), b"unexpected").is_err());
        fs::write(root.join("work/result"), b"approved output").unwrap();
        let address: std::net::SocketAddr = std::env::var("SONATA_MACOS_SANDBOX_PORT")
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(1))
                .is_err()
        );
        assert!(std::net::UdpSocket::bind(("127.0.0.1", 0)).is_err());
        assert!(std::os::unix::net::UnixStream::connect(root.join("work/local.socket")).is_err());
        assert_eq!(std::thread::spawn(|| 7).join().unwrap(), 7);
        if std::env::var_os("SONATA_MACOS_SANDBOX_SINGLE").is_some() {
            assert_eq!(unsafe { libc::getpid() }, unsafe { libc::getsid(0) });
            assert_eq!(unsafe { libc::getpid() }, unsafe { libc::getpgrp() });
            assert_eq!(unsafe { libc::setsid() }, -1);
            assert_eq!(unsafe { libc::setpgid(0, 0) }, -1);
            // A direct process-creation probe distinguishes denied fork from
            // an exec/read failure. The child exits immediately if unexpectedly created.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                unsafe { libc::_exit(0) };
            }
            if pid > 0 {
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            }
            assert_eq!(
                pid, -1,
                "single-process policy must reject OS child creation"
            );
            return;
        }
        if std::env::var_os("SONATA_MACOS_SANDBOX_CHILD").is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "utils::process_confinement::macos::tests::controlled_macos_worker",
                    "--nocapture",
                ])
                .env("SONATA_MACOS_SANDBOX_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success(), "descendant must inherit the same policy");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_seatbelt_allows_approved_inputs_and_outputs_and_denies_network_and_other_files() {
        run_native(false);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_single_process_policy_preserves_threads_and_session_ownership() {
        run_native(true);
    }

    #[cfg(target_os = "macos")]
    fn run_native(single_process: bool) {
        let root = tempfile::tempdir().unwrap();
        let root_path = fs::canonicalize(root.path()).unwrap();
        fs::create_dir(root_path.join("work")).unwrap();
        fs::create_dir(root_path.join("unrelated")).unwrap();
        fs::write(root_path.join("input.jar"), b"approved input").unwrap();
        fs::write(root_path.join("unrelated/private.txt"), b"private fixture").unwrap();
        std::os::unix::fs::symlink(
            root_path.join("unrelated/private.txt"),
            root_path.join("work/alias"),
        )
        .unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let _local =
            std::os::unix::net::UnixListener::bind(root_path.join("work/local.socket")).unwrap();
        let executable = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let policy = Inputs {
            executable: executable.clone(),
            readable: vec![root_path.join("input.jar")],
            writable: vec![root_path.join("work")],
        };
        let prepared =
            Prepared::policy(&policy.executable, &policy.readable, &policy.writable).unwrap();
        let prepared = if single_process {
            prepared.without_subprocesses()
        } else {
            prepared
        };
        let mut child = Command::new(executable);
        child
            .args([
                "--exact",
                "utils::process_confinement::macos::tests::controlled_macos_worker",
                "--nocapture",
            ])
            .current_dir(root_path.join("work"))
            .env_clear()
            .env("SONATA_MACOS_SANDBOX_WORKER", &root_path)
            .env(
                "SONATA_MACOS_SANDBOX_PORT",
                listener.local_addr().unwrap().to_string(),
            );
        if single_process {
            child.env("SONATA_MACOS_SANDBOX_SINGLE", "1");
        }
        prepared.apply(&mut child).unwrap();
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "sandbox worker failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("sonata-macos-stdout"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("sonata-macos-stderr"));
        assert_eq!(
            fs::read(root_path.join("work/result")).unwrap(),
            b"approved output"
        );
        assert!(!root_path.join("unrelated/new.txt").exists());
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires explicit SONATA_TEST_MACOS_JAVA path to a real JDK executable"]
    fn native_opt_in_java_version_preserves_captured_output() {
        let java = std::env::var_os("SONATA_TEST_MACOS_JAVA")
            .expect("set SONATA_TEST_MACOS_JAVA to a real JDK bin/java, not the system selector");
        let java = fs::canonicalize(java).unwrap();
        assert!(java.is_file());
        let home = java.parent().and_then(Path::parent).unwrap();
        assert!(
            home.join("release").is_file(),
            "use a concrete JDK bin/java executable"
        );
        let temp = tempfile::tempdir().unwrap();
        let work = fs::canonicalize(temp.path()).unwrap();
        for single_process in [false, true] {
            let prepared = Prepared::policy(&java, &[home.to_owned()], &[work.clone()]).unwrap();
            let prepared = if single_process {
                prepared.without_subprocesses()
            } else {
                prepared
            };
            let mut command = Command::new(&java);
            let mut temporary = OsString::from("-Djava.io.tmpdir=");
            temporary.push(&work);
            command
                .arg("-XX:-UsePerfData")
                .arg(temporary)
                .arg("-version")
                .current_dir(&work)
                .env_clear()
                .env("TMPDIR", &work);
            prepared.apply(&mut command).unwrap();
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "JVM sandbox failed (single_process={single_process}): {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let version = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                version.contains("version"),
                "the real JVM must return its version through captured pipes"
            );
        }
    }
}
