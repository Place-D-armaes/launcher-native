use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
};

use super::Directory;

const CREATE_RULESET_VERSION: libc::c_uint = 1;
const RULE_PATH_BENEATH: libc::c_uint = 1;
pub(super) const MINIMUM_ABI: i64 = 3;
pub(super) const SCOPE_ABI: i64 = 6;

const WRITE_FILE: u64 = 1 << 1;
const TRUNCATE: u64 = 1 << 14;
/// Every right that creates, changes, links, renames or removes a file.
pub(super) const WRITE_ACCESS: u64 = WRITE_FILE
    | 1 << 4 // REMOVE_DIR
    | 1 << 5 // REMOVE_FILE
    | 1 << 6 // MAKE_CHAR
    | 1 << 7 // MAKE_DIR
    | 1 << 8 // MAKE_REG
    | 1 << 9 // MAKE_SOCK
    | 1 << 10 // MAKE_FIFO
    | 1 << 11 // MAKE_BLOCK
    | 1 << 12 // MAKE_SYM
    | 1 << 13 // REFER
    | TRUNCATE;
const SCOPES: u64 = 1 << 0 /* ABSTRACT_UNIX_SOCKET */ | 1 << 1 /* SIGNAL */;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

fn unavailable(detail: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("process confinement requires Landlock ABI {MINIMUM_ABI} or later: {detail}"),
    )
}

pub(super) fn required(abi: io::Result<i64>) -> io::Result<i64> {
    match abi {
        Ok(abi) if abi >= MINIMUM_ABI => Ok(abi),
        Ok(abi) => Err(unavailable(format!("kernel reports ABI {abi}"))),
        Err(error) => Err(unavailable(error.to_string())),
    }
}

pub(super) fn abi() -> io::Result<i64> {
    // SAFETY: the version query takes no attribute pointer.
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn add(ruleset: &OwnedFd, parent: BorrowedFd<'_>, allowed_access: u64) -> io::Result<()> {
    let rule = PathBeneathAttr {
        allowed_access,
        parent_fd: parent.as_raw_fd(),
    };
    // SAFETY: `rule` is a valid path-beneath attribute for this call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &rule as *const PathBeneathAttr,
            0u32,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn ruleset(writable: &[&Directory]) -> io::Result<OwnedFd> {
    let abi = required(abi())?;
    let attr = RulesetAttr {
        handled_access_fs: WRITE_ACCESS,
        handled_access_net: 0,
        scoped: if abi >= SCOPE_ABI { SCOPES } else { 0 },
    };
    // SAFETY: `attr` is valid for its full size; unknown tail fields are zero.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel returned a new close-on-exec descriptor we own.
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    for directory in writable {
        add(&ruleset, directory.as_fd(), WRITE_ACCESS)?;
    }
    let null = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open("/dev/null")?;
    add(&ruleset, null.as_fd(), WRITE_FILE | TRUNCATE)?;
    Ok(ruleset)
}

/// Runs in the forked child; async-signal-safe.
pub(super) fn restrict_self(ruleset: RawFd) -> io::Result<()> {
    // Mark every non-stdio inherited descriptor close-on-exec, including any
    // library descriptor that the launcher did not itself create. The spawn
    // error pipe and ruleset remain usable until exec. Linux 5.11 added this
    // flag, before the minimum kernel supporting our Landlock ABI.
    if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: plain syscalls without memory arguments.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

const EXECUTE: u64 = 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const READ_ACCESS: u64 = EXECUTE | READ_FILE | READ_DIR;

pub(super) fn strict_ruleset(
    policy: &super::ConfinementPolicy,
    writable: &[&std::sync::Arc<Directory>],
) -> io::Result<OwnedFd> {
    let abi = required(abi())?;
    let attr = RulesetAttr {
        handled_access_fs: WRITE_ACCESS | READ_ACCESS,
        handled_access_net: 0,
        scoped: if abi >= SCOPE_ABI { SCOPES } else { 0 },
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    for directory in writable {
        add(&ruleset, directory.as_fd(), WRITE_ACCESS | READ_ACCESS)?;
    }
    for path in &policy.readable {
        add_read_path(&ruleset, path)?;
    }
    for path in [
        "/usr/lib",
        "/usr/lib64",
        "/lib",
        "/lib64",
        "/usr/share/locale",
        "/usr/share/zoneinfo",
        "/usr/share/fonts",
        "/etc/fonts",
        "/etc/ld.so.cache",
        "/etc/localtime",
        "/etc/timezone",
        "/etc/nsswitch.conf",
        "/etc/passwd",
        "/etc/hosts",
        "/proc/cpuinfo",
        "/proc/meminfo",
        "/proc/cgroups",
        "/proc/sys/kernel/osrelease",
        "/sys/devices/system/cpu",
        "/dev/random",
        "/dev/urandom",
    ] {
        let path = std::path::Path::new(path);
        match path.symlink_metadata() {
            Ok(_) => add_read_path(&ruleset, path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    let null = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open("/dev/null")?;
    add(&ruleset, null.as_fd(), READ_FILE | WRITE_FILE | TRUNCATE)?;
    Ok(ruleset)
}
fn add_read_path(ruleset: &OwnedFd, path: &std::path::Path) -> io::Result<()> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)?;
    let access = if file.metadata()?.is_dir() {
        READ_ACCESS
    } else {
        READ_FILE | EXECUTE
    };
    add(ruleset, file.as_fd(), access)
}

#[derive(Clone)]
pub(super) struct NetworkFilter {
    filter: Vec<libc::sock_filter>,
}
impl NetworkFilter {
    pub(super) fn new() -> io::Result<Self> {
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xc000003e;
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xc00000b7;
        #[cfg(target_arch = "x86")]
        const ARCH: u32 = 0x40000003;
        #[cfg(target_arch = "arm")]
        const ARCH: u32 = 0x40000028;
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm"
        )))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "network confinement ABI unavailable",
        ));
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "arm"
        ))]
        {
            let statement = |code, k| libc::sock_filter {
                code,
                jt: 0,
                jf: 0,
                k,
            };
            let mut filter = vec![
                statement(0x20, 4),
                libc::sock_filter {
                    code: 0x15,
                    jt: 1,
                    jf: 0,
                    k: ARCH,
                },
                statement(0x06, libc::SECCOMP_RET_KILL_PROCESS),
                statement(0x20, 0),
            ];
            #[cfg(target_arch = "x86_64")]
            {
                filter.push(libc::sock_filter {
                    code: 0x45,
                    jt: 0,
                    jf: 1,
                    k: 0x40000000,
                });
                filter.push(statement(0x06, libc::SECCOMP_RET_KILL_PROCESS));
            }
            // Anonymous local socket pairs are used by JVM NIO for its
            // pre-close descriptor. They have no externally addressable peer.
            filter.push(libc::sock_filter {
                code: 0x15,
                jt: 0,
                jf: 4,
                k: libc::SYS_socketpair as u32,
            });
            filter.push(statement(0x20, 16));
            filter.push(libc::sock_filter {
                code: 0x15,
                jt: 1,
                jf: 0,
                k: libc::AF_UNIX as u32,
            });
            filter.push(statement(
                0x06,
                libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
            ));
            filter.push(statement(0x06, libc::SECCOMP_RET_ALLOW));
            const DENIED: &[libc::c_long] = &[
                libc::SYS_socket,
                libc::SYS_connect,
                libc::SYS_bind,
                libc::SYS_sendto,
                libc::SYS_sendmsg,
                libc::SYS_sendmmsg,
                libc::SYS_io_uring_setup,
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
                libc::SYS_pidfd_getfd,
                libc::SYS_kill,
                libc::SYS_pidfd_open,
                libc::SYS_pidfd_send_signal,
                libc::SYS_rt_sigqueueinfo,
                libc::SYS_rt_tgsigqueueinfo,
                libc::SYS_shmget,
                libc::SYS_shmat,
                libc::SYS_msgget,
                libc::SYS_semget,
                libc::SYS_mq_open,
                #[cfg(target_arch = "x86")]
                libc::SYS_socketcall,
            ];
            for syscall in DENIED {
                filter.push(libc::sock_filter {
                    code: 0x15,
                    jt: 0,
                    jf: 1,
                    k: *syscall as u32,
                });
                filter.push(statement(
                    0x06,
                    libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
                ));
            }
            filter.push(statement(0x06, libc::SECCOMP_RET_ALLOW));
            Ok(Self { filter })
        }
    }
    // The filter is built and cloned before fork. Only a syscall is issued here.
    pub(super) fn apply(&self) -> io::Result<()> {
        let program = libc::sock_fprog {
            len: self.filter.len() as u16,
            filter: self.filter.as_ptr().cast_mut(),
        };
        if unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &program as *const libc::sock_fprog,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
