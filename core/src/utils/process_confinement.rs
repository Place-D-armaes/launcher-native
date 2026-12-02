//! OS confinement for external installer processes.
//!
//! On Linux, Landlock limits every write of the process and its descendants
//! to the held writable directories and `/dev/null`,
//! and scopes signals and abstract Unix sockets to the confined tree where
//! the kernel supports it. Processor policy also restricts Linux reads and
//! networking. On macOS, Seatbelt confines processor reads, writes, and
//! networking in compatible mode (allowing child processes within the same
//! sandbox). On Windows, approved inputs are staged under a dedicated LPAC
//! AppContainer identity with protected ACLs and zero network capabilities.
//! Without OS confinement support, execution is refused, never skipped.

use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use super::files::directory::Directory;

/// A prepared confinement; keep it alive until the process group exits.
pub(crate) struct Confinement {
    #[cfg(target_os = "linux")]
    ruleset: Arc<std::os::fd::OwnedFd>,
    #[cfg(target_os = "linux")]
    network: Option<linux::NetworkFilter>,
    #[cfg(target_os = "macos")]
    macos: macos::Prepared,
    #[cfg(windows)]
    windows: windows::Prepared,
}

impl Confinement {
    /// Allows writes only beneath `writable`.
    #[cfg(target_os = "linux")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn writable_beneath(writable: &[&Directory]) -> io::Result<Self> {
        linux::ruleset(writable).map(|ruleset| Self {
            ruleset: Arc::new(ruleset),
            network: None,
        })
    }

    /// Applies the confinement to `command` before spawning.
    #[cfg(target_os = "linux")]
    pub(crate) fn apply(&self, command: &mut Command) -> io::Result<()> {
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        let ruleset = Arc::clone(&self.ruleset);
        let network = self.network.clone();
        // SAFETY: the closure only performs async-signal-safe syscalls on
        // a descriptor held alive by the moved `Arc<OwnedFd>` until spawn returns.
        unsafe {
            command.pre_exec(move || {
                linux::restrict_self(ruleset.as_raw_fd())?;
                if let Some(filter) = &network {
                    filter.apply()?;
                }
                Ok(())
            });
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn apply(&self, command: &mut Command) -> io::Result<()> {
        self.macos.apply(command)
    }

    #[cfg(windows)]
    pub(crate) fn apply(&self, command: &mut Command) -> io::Result<()> {
        self.windows.apply(command)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(crate) fn apply(&self, _command: &mut Command) -> io::Result<()> {
        Ok(())
    }
}

/// Whether `error` reports that this host cannot confine processes.
pub(crate) fn is_unavailable(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, test))]
mod lpac_cleanup;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_identity;

/// Reclaims orphaned processor sandbox staging trees and OS profiles under
/// `libraries/instances/<id>/<generation>` after an abnormal launcher exit.
pub(crate) fn sweep_orphaned_sandboxes(libraries_root: &Path) -> io::Result<usize> {
    #[cfg(windows)]
    {
        lpac_cleanup::sweep_libraries(libraries_root)
    }
    #[cfg(not(windows))]
    {
        let _ = libraries_root;
        Ok(0)
    }
}

/// Reclaims orphaned processor sandbox entries inside a single held generation
/// directory before generation retention checks `known_tree`.
pub(crate) fn sweep_generation_sandboxes(generation: &Arc<Directory>) -> io::Result<usize> {
    #[cfg(windows)]
    {
        lpac_cleanup::sweep_generation(generation)
    }
    #[cfg(not(windows))]
    {
        let _ = generation;
        Ok(0)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn hosts_without_the_minimum_abi_are_refused_not_skipped() {
        for abi in [
            Ok(1),
            Ok(linux::MINIMUM_ABI - 1),
            Err(io::Error::from_raw_os_error(libc::ENOSYS)),
            Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP)),
        ] {
            assert!(is_unavailable(&linux::required(abi).unwrap_err()));
        }
        assert_eq!(
            linux::required(Ok(linux::MINIMUM_ABI)).unwrap(),
            linux::MINIMUM_ABI
        );
    }

    #[test]
    fn confined_processes_write_only_beneath_the_held_directory() {
        let temp = tempfile::tempdir().unwrap();
        let held = temp.path().join("held");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(held.join("nested")).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("existing"), b"original").unwrap();
        let confinement =
            Confinement::writable_beneath(&[&Directory::open(&held).unwrap()]).unwrap();

        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "echo inside > '{held}/nested/file'; \
             echo outside 2>/dev/null > '{elsewhere}/new'; \
             echo changed 2>/dev/null > '{elsewhere}/existing'; \
             mkdir '{elsewhere}/directory' 2>/dev/null; \
             ln -s / '{elsewhere}/link' 2>/dev/null; \
             sh -c \"echo child > '{elsewhere}/descendant'\" 2>/dev/null; \
             echo discarded > /dev/null; exit 0",
            held = held.display(),
            elsewhere = elsewhere.display(),
        ));
        confinement.apply(&mut command).unwrap();
        assert!(command.status().unwrap().success());

        assert_eq!(fs::read(held.join("nested/file")).unwrap(), b"inside\n");
        assert_eq!(fs::read(elsewhere.join("existing")).unwrap(), b"original");
        let mut names: Vec<_> = fs::read_dir(&elsewhere)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["existing"]);
    }

    #[test]
    fn confinement_follows_the_held_directory_not_its_former_path() {
        let temp = tempfile::tempdir().unwrap();
        let held = temp.path().join("held");
        fs::create_dir_all(&held).unwrap();
        let confinement =
            Confinement::writable_beneath(&[&Directory::open(&held).unwrap()]).unwrap();
        fs::rename(&held, temp.path().join("moved")).unwrap();
        fs::create_dir_all(&held).unwrap();

        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "echo path 2>/dev/null > '{}/file'; echo held > '{}/file'",
            held.display(),
            temp.path().join("moved").display()
        ));
        confinement.apply(&mut command).unwrap();
        assert!(command.status().unwrap().success());

        assert!(!held.join("file").exists());
        assert_eq!(fs::read(temp.path().join("moved/file")).unwrap(), b"held\n");
    }

    #[test]
    fn confined_processes_cannot_signal_processes_outside_their_tree() {
        if linux::abi().unwrap() < linux::SCOPE_ABI {
            eprintln!("kernel lacks Landlock scopes; not applicable");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let confinement =
            Confinement::writable_beneath(&[&Directory::open(temp.path()).unwrap()]).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "kill -0 {} 2>/dev/null && exit 1; kill -0 $$",
            std::process::id()
        ));
        confinement.apply(&mut command).unwrap();
        assert!(command.status().unwrap().success());
    }
}

/// Explicit processor input capabilities shared by platform backends.
#[cfg_attr(windows, allow(dead_code))]
pub(super) struct ConfinementPolicy {
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(super) executable: PathBuf,
    pub(super) readable: Vec<PathBuf>,
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(super) writable: Vec<PathBuf>,
}

impl ConfinementPolicy {
    #[cfg_attr(windows, allow(dead_code))]
    fn new(
        executable: &Path,
        classpath: &[PathBuf],
        readable_inputs: &[PathBuf],
        writable: &[&Arc<Directory>],
        _scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        let executable = executable.canonicalize()?;
        let mut readable = vec![executable.clone()];
        #[cfg(unix)]
        if let Some(interpreter) = script_interpreter(&executable)? {
            readable.push(interpreter);
        }
        if let Some(home) = runtime_home(&executable) {
            readable.push(home.clone());
            // Distribution JDKs/JREs (including Java 8 JRE layouts under `jre/`)
            // link specific startup config and security files into /etc. Admit
            // their exact regular-file targets, never an aliased /etc directory.
            for base in [Some(home.as_path()), Some(home.join("jre")).as_deref()]
                .into_iter()
                .flatten()
            {
                if !base.is_dir() {
                    continue;
                }
                for relative in JVM_LINKED_RUNTIME_FILES {
                    let file = base.join(relative);
                    if file.is_file() {
                        readable.push(file.canonicalize()?);
                    }
                }
            }
        }
        for input in classpath.iter().chain(readable_inputs) {
            readable.push(input.canonicalize()?);
        }
        let mut writable_paths = Vec::new();
        for directory in writable {
            directory.verify_location()?;
            // Canonicalize so OS path-matching backends (e.g. macOS Seatbelt
            // across /var -> /private/var) match the kernel's resolved paths.
            writable_paths.push(directory.path().canonicalize()?);
        }
        Ok(Self {
            executable,
            readable,
            writable: writable_paths,
        })
    }
}

#[cfg(unix)]
fn script_interpreter(executable: &Path) -> io::Result<Option<PathBuf>> {
    use std::{io::Read, os::unix::ffi::OsStrExt};
    let mut prefix = [0u8; 256];
    let size = std::fs::File::open(executable)?.read(&mut prefix)?;
    let Some(line) = prefix[..size].strip_prefix(b"#!") else {
        return Ok(None);
    };
    let path = line
        .split(|byte| byte.is_ascii_whitespace())
        .find(|part| !part.is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "processor interpreter is empty",
            )
        })?;
    let path = Path::new(std::ffi::OsStr::from_bytes(path));
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "processor interpreter must be absolute",
        ));
    }
    Ok(Some(path.canonicalize()?))
}

const JVM_LINKED_RUNTIME_FILES: &[&str] = &[
    "lib/jvm.cfg",
    "lib/amd64/jvm.cfg",
    "lib/aarch64/jvm.cfg",
    "lib/i386/jvm.cfg",
    "lib/arm/jvm.cfg",
    "lib/riscv64/jvm.cfg",
    "lib/ppc64le/jvm.cfg",
    "lib/s390x/jvm.cfg",
    "conf/security/java.security",
    "conf/security/java.policy",
    "conf/logging.properties",
    "conf/net.properties",
    "conf/sound.properties",
    "conf/jaxp.properties",
    "conf/security/policy/limited/default_local.policy",
    "conf/security/policy/limited/default_US_export.policy",
    "conf/security/policy/unlimited/default_local.policy",
    "conf/security/policy/unlimited/default_US_export.policy",
    "lib/security/java.security",
    "lib/security/java.policy",
    "lib/security/javaws.policy",
    "lib/security/cacerts",
    "lib/logging.properties",
    "lib/net.properties",
    "lib/sound.properties",
    "lib/calendars.properties",
    "lib/content-types.properties",
    "lib/flavormap.properties",
    "lib/psfontj2d.properties",
    "lib/psfont.properties.ja",
    "lib/images/cursors/cursors.properties",
];

fn runtime_home(executable: &Path) -> Option<PathBuf> {
    if !matches!(executable.file_name()?.to_str()?, "java" | "java.exe") {
        return None;
    }
    let bin = executable.parent()?;
    if bin.file_name()? != "bin" {
        return None;
    }
    let install_dir = bin.parent()?;
    let home = if install_dir.file_name() == Some(std::ffi::OsStr::new("jre")) {
        install_dir
            .parent()
            .filter(|parent| is_jvm_root(parent))
            .unwrap_or(install_dir)
    } else {
        install_dir
    };
    is_jvm_root(home).then(|| home.to_owned())
}

fn is_jvm_root(candidate: &Path) -> bool {
    let has_lib = candidate.join("lib").is_dir() || candidate.join("jre/lib").is_dir();
    let has_marker = candidate.join("release").is_file()
        || candidate.join("lib/modules").is_file()
        || candidate.join("lib/rt.jar").is_file()
        || candidate.join("jre/lib/rt.jar").is_file();
    has_lib && has_marker
}

impl Confinement {
    #[cfg(target_os = "linux")]
    pub(crate) fn for_processor(
        executable: &Path,
        classpath: &[PathBuf],
        readable: &[PathBuf],
        writable: &[&Arc<Directory>],
        scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        let policy =
            ConfinementPolicy::new(executable, classpath, readable, writable, scratch_parent)?;
        Ok(Self {
            ruleset: Arc::new(linux::strict_ruleset(&policy, writable)?),
            network: Some(linux::NetworkFilter::new()?),
        })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn for_processor(
        executable: &Path,
        classpath: &[PathBuf],
        readable: &[PathBuf],
        writable: &[&Arc<Directory>],
        scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        let policy =
            ConfinementPolicy::new(executable, classpath, readable, writable, scratch_parent)?;
        Ok(Self {
            macos: macos::Prepared::new(&policy)?,
        })
    }

    #[cfg(windows)]
    pub(crate) fn for_processor(
        executable: &Path,
        classpath: &[PathBuf],
        readable: &[PathBuf],
        writable: &[&Arc<Directory>],
        scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        Ok(Self {
            windows: windows::Prepared::new(
                executable,
                classpath,
                readable,
                writable,
                scratch_parent,
            )?,
        })
    }

    #[cfg(windows)]
    pub(crate) fn windows_security_capabilities(
        &self,
    ) -> &windows_sys::Win32::Security::SECURITY_CAPABILITIES {
        self.windows.capabilities()
    }

    #[cfg(windows)]
    pub(crate) fn record_child(&mut self, pid: u32) {
        self.windows.record_child(pid);
    }

    #[cfg(windows)]
    pub(crate) fn finish(&mut self, acknowledged: bool) {
        self.windows.finish(acknowledged);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(crate) fn for_processor(
        _executable: &Path,
        _classpath: &[PathBuf],
        _readable: &[PathBuf],
        _writable: &[&Arc<Directory>],
        _scratch_parent: &Arc<Directory>,
    ) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "processor confinement is unavailable on this operating system",
        ))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod strict_tests {
    use super::*;
    use std::{fs, os::fd::AsRawFd};
    const WORKER: &str = "utils::process_confinement::strict_tests::strict_policy_worker";
    #[test]
    fn strict_policy_worker() {
        let Some(root) = std::env::var_os("SONATA_STRICT_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(fs::read(root.join("input/data")).unwrap(), b"approved");
        assert_eq!(
            fs::read(root.join("unrelated/data")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(fs::read(format!(
            "/proc/{}/environ",
            std::env::var("SONATA_FIXTURE_PARENT").unwrap()
        ))
        .is_err());
        let inherited: i32 = std::env::var("SONATA_FIXTURE_DESCRIPTOR")
            .unwrap()
            .parse()
            .unwrap();
        let mut bytes = [0u8; 9];
        assert_eq!(
            unsafe { libc::pread(inherited, bytes.as_mut_ptr().cast(), bytes.len(), 0) },
            -1
        );
        fs::write(root.join("work/output"), b"result").unwrap();
        assert!(fs::write(root.join("input/new"), b"changed").is_err());
        for family in [libc::AF_INET, libc::AF_INET6, libc::AF_UNIX] {
            assert_eq!(unsafe { libc::socket(family, libc::SOCK_STREAM, 0) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        }
        let mut pair = [-1; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) },
            0
        );
        unsafe {
            libc::close(pair[0]);
            libc::close(pair[1]);
        }
        for family in [libc::AF_INET, libc::AF_INET6] {
            assert_eq!(
                unsafe { libc::socketpair(family, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) },
                -1
            );
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        }
        assert_eq!(
            unsafe { libc::syscall(libc::SYS_io_uring_setup, 2u32, std::ptr::null::<u8>()) },
            -1
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
    }
    #[test]
    fn strict_policy_allows_inputs_and_outputs_and_rejects_unrelated_reads_and_network() {
        let root = tempfile::tempdir().unwrap();
        for name in ["input", "work", "unrelated"] {
            fs::create_dir(root.path().join(name)).unwrap();
        }
        fs::write(root.path().join("input/data"), b"approved").unwrap();
        fs::write(root.path().join("unrelated/data"), b"preserved").unwrap();
        let work = Directory::open(&root.path().join("work")).unwrap();
        let inherited = fs::File::open(root.path().join("unrelated/data")).unwrap();
        assert_eq!(
            unsafe { libc::fcntl(inherited.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
        let exe = std::env::current_exe().unwrap();
        let confinement = Confinement::for_processor(
            &exe,
            &[root.path().join("input/data")],
            &[],
            &[&work],
            &work,
        )
        .unwrap();
        let mut command = Command::new(&exe);
        command
            .args(["--exact", WORKER, "--nocapture"])
            .env("SONATA_STRICT_FIXTURE", root.path())
            .env(
                "SONATA_FIXTURE_DESCRIPTOR",
                inherited.as_raw_fd().to_string(),
            )
            .env("SONATA_FIXTURE_PARENT", std::process::id().to_string());
        confinement.apply(&mut command).unwrap();
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read(root.path().join("work/output")).unwrap(),
            b"result"
        );
        assert_eq!(
            fs::read(root.path().join("unrelated/data")).unwrap(),
            b"preserved"
        );
    }
    #[test]
    fn strict_policy_runs_real_java_file_and_network_fixture() {
        let javac = Path::new("/usr/bin/javac");
        if !javac.exists() {
            eprintln!("No Java compiler fixture; native JVM acceptance pending");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("input");
        let work = root.path().join("work");
        fs::create_dir(&input).unwrap();
        fs::create_dir(&work).unwrap();
        fs::write(input.join("approved"), b"approved").unwrap();
        fs::write(root.path().join("unrelated"), b"preserved").unwrap();
        fs::write(input.join("PolicyFixture.java"),r#"import java.nio.file.*;import java.net.*;import java.io.*;
public class PolicyFixture { public static void main(String[] a)throws Exception {
if(!new String(Files.readAllBytes(Paths.get(a[0]))).equals("approved"))throw new AssertionError();
try{Files.readAllBytes(Paths.get(a[1]));throw new AssertionError("unrelated read allowed");}catch(IOException expected){}
try{new Socket("127.0.0.1",9);throw new AssertionError("network allowed");}catch(IOException expected){}
Files.write(Paths.get(a[2]),"result".getBytes("UTF-8"));
Process p=new ProcessBuilder("/bin/sh","-c","exit 0").start();if(p.waitFor()!=0)throw new AssertionError("child runtime");
System.out.println("policy fixture passed");}}
"#).unwrap();
        let compiled = Command::new(javac)
            .args(["-source", "8", "-target", "8"])
            .arg(input.join("PolicyFixture.java"))
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let work = Directory::open(&work).unwrap();
        let mut executed = 0;
        for exe in [
            "/usr/lib/jvm/java-8-openjdk/bin/java",
            "/usr/lib/jvm/java-8-openjdk/jre/bin/java",
            "/usr/lib/jvm/java-8-jre/jre/bin/java",
            "/usr/lib/jvm/java-11-openjdk/bin/java",
            "/usr/lib/jvm/java-17-openjdk/bin/java",
            "/usr/lib/jvm/java-21-openjdk/bin/java",
            "/usr/lib/jvm/java-27-openjdk/bin/java",
            "/usr/bin/java",
        ] {
            let exe = Path::new(exe);
            if !exe.exists() {
                continue;
            }
            let confinement = Confinement::for_processor(
                exe,
                &[input.clone(), PathBuf::from("/bin/sh")],
                &[],
                &[&work],
                &work,
            )
            .unwrap();
            let mut command = Command::new(exe);
            command
                .arg("-XX:-UsePerfData")
                .arg("-cp")
                .arg(&input)
                .arg("PolicyFixture")
                .arg(input.join("approved"))
                .arg(root.path().join("unrelated"))
                .arg(work.path().join("output"));
            confinement.apply(&mut command).unwrap();
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "JVM {}: stdout={}, stderr={}",
                exe.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("policy fixture passed"));
            eprintln!("JVM policy fixture passed: {}", exe.display());
            executed += 1;
        }
        assert!(executed > 0, "no real JVM fixture executed");
        assert_eq!(fs::read(work.path().join("output")).unwrap(), b"result");
    }
}
