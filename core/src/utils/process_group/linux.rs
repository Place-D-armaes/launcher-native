//! Keep the inherited processor group authoritative after initial spawn.
//! The filter is installed after Rust establishes the new process group.
use std::os::unix::process::CommandExt;
use std::{io, process::Command};

const LOAD_WORD_ABSOLUTE: u16 = 0x20;
const JUMP_EQUAL: u16 = 0x15;
const JUMP_SET: u16 = 0x45;
const RETURN: u16 = 0x06;
const KILL_PROCESS: u32 = 0x8000_0000;
const ALLOW: u32 = 0x7fff_0000;
const ERRNO: u32 = 0x0005_0000;

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "x86")]
const ARCH: u32 = 0x4000_0003;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;
#[cfg(target_arch = "arm")]
const ARCH: u32 = 0x4000_0028;

// Legacy clone receives flags directly; namespace creation must not change
// the kernel's group/session assignment without a group-control syscall.
const NAMESPACE_FLAGS: u32 = (libc::CLONE_NEWCGROUP
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWNS
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWUTS) as u32;

fn instruction(code: u16, yes: u8, no: u8, value: u32) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: yes,
        jf: no,
        k: value,
    }
}

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "x86",
    target_arch = "aarch64",
    target_arch = "arm"
))]
fn filter() -> Vec<libc::sock_filter> {
    let mut filter = vec![
        instruction(LOAD_WORD_ABSOLUTE, 0, 0, 4), // seccomp_data.arch
        instruction(JUMP_EQUAL, 1, 0, ARCH),
        instruction(RETURN, 0, 0, KILL_PROCESS),
        instruction(LOAD_WORD_ABSOLUTE, 0, 0, 0), // seccomp_data.nr
    ];
    // x32 shares AUDIT_ARCH_X86_64; reject its syscall namespace explicitly.
    #[cfg(target_arch = "x86_64")]
    filter.extend([
        instruction(JUMP_SET, 0, 1, 0x4000_0000),
        instruction(RETURN, 0, 0, KILL_PROCESS),
    ]);
    for syscall in [
        libc::SYS_setsid,
        libc::SYS_setpgid,
        libc::SYS_unshare,
        libc::SYS_setns,
    ] {
        filter.extend([
            instruction(JUMP_EQUAL, 0, 1, syscall as u32),
            instruction(RETURN, 0, 0, ERRNO | libc::EPERM as u32),
        ]);
    }
    // clone3's flags live behind a pointer, which classic seccomp cannot safely
    // inspect. ENOSYS selects the ordinary libc clone/fork/pthread fallback.
    filter.extend([
        instruction(JUMP_EQUAL, 0, 1, libc::SYS_clone3 as u32),
        instruction(RETURN, 0, 0, ERRNO | libc::ENOSYS as u32),
        instruction(JUMP_EQUAL, 0, 3, libc::SYS_clone as u32),
        instruction(LOAD_WORD_ABSOLUTE, 0, 0, 16), // seccomp_data.args[0], low word
        instruction(JUMP_SET, 0, 1, NAMESPACE_FLAGS),
        instruction(RETURN, 0, 0, ERRNO | libc::EPERM as u32),
        instruction(RETURN, 0, 0, ALLOW),
    ]);
    filter
}

pub(super) fn prepare(command: &mut Command) -> io::Result<()> {
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm"
    )))]
    return Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "processor group filter architecture is unsupported",
    ));
    #[cfg(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm"
    ))]
    {
        let filter = filter();
        // Allocation and filter construction occur before fork. The callback
        // performs only prctl/syscall and constructs an OS error on failure.
        unsafe {
            command.pre_exec(move || {
                let program = libc::sock_fprog {
                    len: filter.len() as u16,
                    filter: filter.as_ptr().cast_mut(),
                };
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::syscall(libc::SYS_seccomp, 1, 0, &program) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::process_group::{ProcessGroup, ProcessorChild};
    use std::{fs, path::Path, process::Stdio, time::Duration};

    const WORKER: &str = "utils::process_group::linux::tests::controlled_group_worker";
    const ROLE: &str = "SONATA_GROUP_FILTER_FIXTURE";
    const ROOT: &str = "SONATA_TEST_CONTROLLED_CHILD";

    fn worker(role: &str, root: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", WORKER, "--nocapture"])
            .env(ROLE, role)
            .env(ROOT, root);
        command
    }

    #[test]
    fn controlled_group_worker() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
        let before = unsafe { libc::getpgrp() };
        if role == "control" {
            assert!(unsafe { libc::setsid() } > 0);
            return;
        }
        if role == "parent" {
            let status = worker("descendant", &root).status().unwrap();
            assert!(status.success());
            assert_eq!(unsafe { libc::getpgrp() }, before);
            fs::write(root.join("parent-group"), before.to_string()).unwrap();
        } else {
            assert_ne!(
                unsafe { libc::getpid() },
                before,
                "test requires a non-leader descendant"
            );
            assert_eq!(unsafe { libc::setsid() }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            assert_eq!(unsafe { libc::setpgid(0, 0) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            assert_namespace_policy();
            assert_eq!(std::thread::spawn(|| 41 + 1).join().unwrap(), 42);
            assert_eq!(unsafe { libc::getpgrp() }, before);
            fs::write(root.join("descendant-group"), before.to_string()).unwrap();
        }
    }

    fn assert_namespace_policy() {
        for (syscall, first, second, expected) in [
            (libc::SYS_unshare, 0usize, 0usize, libc::EPERM),
            (libc::SYS_setns, usize::MAX, 0, libc::EPERM),
            (libc::SYS_clone3, 0, 0, libc::ENOSYS),
        ] {
            assert_eq!(unsafe { libc::syscall(syscall, first, second) }, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(expected));
        }
        for flags in [
            libc::CLONE_NEWPID,
            libc::CLONE_NEWUSER,
            libc::CLONE_NEWPID | libc::CLONE_NEWUSER,
            libc::CLONE_NEWNS,
            libc::CLONE_NEWNET,
            libc::CLONE_NEWCGROUP,
            libc::CLONE_NEWIPC,
            libc::CLONE_NEWUTS,
        ] {
            let result = unsafe {
                libc::syscall(
                    libc::SYS_clone,
                    flags | libc::SIGCHLD,
                    0usize,
                    0usize,
                    0usize,
                    0usize,
                )
            };
            let error = io::Error::last_os_error().raw_os_error();
            if result == 0 {
                unsafe {
                    libc::_exit(0);
                }
            }
            if result > 0 {
                unsafe {
                    libc::waitpid(result as libc::pid_t, std::ptr::null_mut(), 0);
                }
            }
            assert_eq!(result, -1);
            assert_eq!(error, Some(libc::EPERM));
        }
    }

    // Evaluate the actual prepared BPF program independently of host seccomp
    // settings. The real-child test above verifies kernel installation too.
    fn decision(syscall: i64, flags: u32, arch: u32) -> u32 {
        let code = filter();
        let mut pc = 0;
        let mut accumulator = 0;
        loop {
            let instruction = &code[pc];
            match instruction.code {
                LOAD_WORD_ABSOLUTE => {
                    accumulator = match instruction.k {
                        0 => syscall as u32,
                        4 => arch,
                        16 => flags,
                        _ => panic!("unexpected seccomp data offset"),
                    }
                }
                JUMP_EQUAL | JUMP_SET => {
                    let yes = if instruction.code == JUMP_EQUAL {
                        accumulator == instruction.k
                    } else {
                        accumulator & instruction.k != 0
                    };
                    pc += if yes { instruction.jt } else { instruction.jf } as usize;
                }
                RETURN => return instruction.k,
                _ => panic!("unexpected BPF instruction"),
            }
            pc += 1;
        }
    }

    #[test]
    fn namespace_creation_policy_is_independent_of_host_namespace_permissions() {
        let denied = ERRNO | libc::EPERM as u32;
        for syscall in [
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_setsid,
            libc::SYS_setpgid,
        ] {
            assert_eq!(decision(syscall, 0, ARCH), denied);
        }
        assert_eq!(
            decision(libc::SYS_clone3, 0, ARCH),
            ERRNO | libc::ENOSYS as u32
        );
        for flag in [
            libc::CLONE_NEWCGROUP,
            libc::CLONE_NEWIPC,
            libc::CLONE_NEWNET,
            libc::CLONE_NEWNS,
            libc::CLONE_NEWPID,
            libc::CLONE_NEWUSER,
            libc::CLONE_NEWUTS,
        ] {
            assert_eq!(
                decision(libc::SYS_clone, flag as u32 | libc::SIGCHLD as u32, ARCH),
                denied
            );
        }
        for flags in [
            libc::SIGCHLD,
            libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD,
            libc::CLONE_VM
                | libc::CLONE_FS
                | libc::CLONE_FILES
                | libc::CLONE_SIGHAND
                | libc::CLONE_THREAD,
        ] {
            assert_eq!(decision(libc::SYS_clone, flags as u32, ARCH), ALLOW);
        }
        assert_eq!(decision(libc::SYS_execve, 0, ARCH), ALLOW);
        assert_eq!(decision(libc::SYS_clone, 0, ARCH ^ 1), KILL_PROCESS);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            decision(libc::SYS_clone | 0x4000_0000, 0, ARCH),
            KILL_PROCESS
        );
    }

    #[async_std::test]
    async fn processor_group_filter_survives_fork_and_exec_without_blocking_child_work() {
        let root = tempfile::tempdir().unwrap();
        let mut command = worker("parent", root.path());
        let mut group = ProcessGroup::prepare(&mut command).unwrap();
        let mut child = ProcessorChild::spawn(command, Stdio::null(), Stdio::null()).unwrap();
        let pid = child.id();
        group.attach(&child).unwrap();
        let status = async_std::future::timeout(Duration::from_secs(10), child.status())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(root.path().join("parent-group")).unwrap(),
            pid.to_string()
        );
        assert_eq!(
            fs::read_to_string(root.path().join("descendant-group")).unwrap(),
            pid.to_string()
        );
        assert!(group.terminate(Duration::from_secs(5)).await);
    }

    #[test]
    fn group_filter_is_confined_to_the_prepared_child() {
        let root = tempfile::tempdir().unwrap();
        let before = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) };
        let mut command = Command::new("/bin/true");
        let _prepared = ProcessGroup::prepare(&mut command).unwrap();
        assert_eq!(
            unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) },
            before
        );
        assert!(worker("control", root.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());
    }
}
