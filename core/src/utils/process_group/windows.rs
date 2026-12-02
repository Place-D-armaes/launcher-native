//! Windows processor lifetime containment using documented Job Object APIs.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{
            GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
            THREAD_SUSPEND_RESUME,
        },
    },
};

pub(super) struct Job {
    handle: OwnedHandle,
}

impl Job {
    pub(super) fn new() -> io::Result<Self> {
        // A null security descriptor creates a non-inheritable unnamed job.
        let handle = own(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // No breakaway flags are granted, including for descendants.
        checked(unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        Ok(Self { handle })
    }

    pub(super) fn attach_and_resume(&self, child: &super::ProcessorChild) -> io::Result<()> {
        // The caller spawned this child with CREATE_SUSPENDED. No processor
        // instructions execute before assignment succeeds.
        checked(unsafe {
            AssignProcessToJobObject(self.handle.as_raw_handle(), child.as_raw_handle())
        })?;
        let thread = initial_thread(child.id())?;
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        if previous == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        if previous != 1 {
            return Err(io::Error::other(
                "unexpected processor thread suspension state",
            ));
        }
        Ok(())
    }

    pub(super) fn has_members(&self) -> io::Result<bool> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        checked(unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                ptr::from_mut(&mut accounting).cast(),
                size_of_val(&accounting) as u32,
                ptr::null_mut(),
            )
        })?;
        Ok(accounting.ActiveProcesses != 0)
    }

    pub(super) fn kill(&self) -> io::Result<()> {
        checked(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) })
    }
}

fn initial_thread(pid: u32) -> io::Result<OwnedHandle> {
    let snapshot = own(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    checked(unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) })?;
    let mut initial = None;
    loop {
        if entry.th32OwnerProcessID == pid {
            if initial.is_some() {
                return Err(io::Error::other("processor initial thread is ambiguous"));
            }
            let thread = own(unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    entry.th32ThreadID,
                )
            })?;
            let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
            if owner == 0 {
                return Err(io::Error::last_os_error());
            }
            if owner != pid {
                return Err(io::Error::other("processor initial thread changed"));
            }
            initial = Some(thread);
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        if unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
                return Err(error);
            }
            break;
        }
    }
    initial.ok_or_else(|| io::Error::other("processor initial thread is unavailable"))
}

fn checked(success: windows_sys::core::BOOL) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // All callers pass a newly returned owning Win32 handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::process_group::{ProcessGroup, ProcessorChild};
    use async_std::task;
    use std::{
        fs,
        path::Path,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, WAIT_OBJECT_0},
        System::Threading::{
            GetCurrentProcess, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    };

    const WORKER: &str = "utils::process_group::windows::tests::controlled_job_worker";
    const ROLE: &str = "SONATA_PROCESS_GROUP_FIXTURE";
    const ROOT: &str = "SONATA_TEST_CONTROLLED_CHILD";

    fn command(role: &str, root: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", WORKER, "--nocapture"])
            .env(ROLE, role)
            .env(ROOT, root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn controlled_job_worker() {
        let Some(root) = std::env::var_os(ROOT) else {
            return;
        };
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        if role == "leaf" {
            fs::write(root.join("leaf-ready"), b"1").unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        let descendant = command("leaf", &root).spawn().unwrap();
        fs::write(root.join("leaf-pid"), descendant.id().to_string()).unwrap();
        let start = Instant::now();
        while !root.join("leaf-ready").exists() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        fs::write(root.join("leader-ready"), b"1").unwrap();
        if role == "leader-exit" {
            return;
        }
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    async fn ready(root: &Path) {
        let start = Instant::now();
        while !root.join("leader-ready").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "worker did not become ready"
            );
            task::sleep(Duration::from_millis(10)).await;
        }
    }

    fn suspended(role: &str, root: &Path) -> (ProcessGroup, ProcessorChild) {
        let mut command = command(role, root);
        let group = ProcessGroup::prepare(&mut command).unwrap();
        let child = ProcessorChild::spawn(command, Stdio::null(), Stdio::null()).unwrap();
        (group, child)
    }

    fn witness(child: &ProcessorChild) -> OwnedHandle {
        let current = unsafe { GetCurrentProcess() };
        let mut handle = ptr::null_mut();
        checked(unsafe {
            DuplicateHandle(
                current,
                child.as_raw_handle(),
                current,
                &mut handle,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        })
        .unwrap();
        own(handle).unwrap()
    }

    #[test]
    fn suspended_child_is_terminated_when_process_setup_returns_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let mut retained = None;
        let failed: io::Result<()> = (|| {
            let (_group, child) = suspended("leaf", temp.path());
            retained = Some(witness(&child));
            Err(io::Error::other("controlled setup failure"))
        })();
        assert!(failed.is_err());
        assert_eq!(
            unsafe { WaitForSingleObject(retained.unwrap().as_raw_handle(), 10_000) },
            WAIT_OBJECT_0
        );
        assert!(!temp.path().join("leaf-ready").exists());
    }

    #[async_std::test]
    async fn suspended_child_is_terminated_when_process_setup_future_is_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let mut retained = None;
        let mut setup = Box::pin(async {
            let (_group, child) = suspended("leaf", temp.path());
            retained = Some(witness(&child));
            futures::future::pending::<()>().await;
            drop(child);
        });
        assert!(futures::poll!(setup.as_mut()).is_pending());
        drop(setup);
        assert_eq!(
            unsafe { WaitForSingleObject(retained.unwrap().as_raw_handle(), 10_000) },
            WAIT_OBJECT_0
        );
        assert!(!temp.path().join("leaf-ready").exists());
    }

    #[async_std::test]
    async fn processor_job_requires_descendant_exit_after_the_leader_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let (mut group, mut child) = suspended("leader-exit", temp.path());
        assert!(!temp.path().join("leader-ready").exists());
        assert!(!group.job.has_members().unwrap());
        group.attach(&child).unwrap();
        ready(temp.path()).await;
        let status = async_std::future::timeout(Duration::from_secs(10), child.status())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        assert!(
            group.job.has_members().unwrap(),
            "descendant must outlive the leader"
        );
        assert!(group.terminate(Duration::from_secs(10)).await);
        assert!(!group.job.has_members().unwrap());
    }

    #[async_std::test]
    async fn closing_the_processor_job_handle_terminates_its_descendants() {
        let temp = tempfile::tempdir().unwrap();
        let (mut group, mut child) = suspended("leader-wait", temp.path());
        group.attach(&child).unwrap();
        ready(temp.path()).await;
        let pid: u32 = fs::read_to_string(temp.path().join("leaf-pid"))
            .unwrap()
            .parse()
            .unwrap();
        let descendant = own(unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        })
        .unwrap();
        // Exercise the configured kernel kill-on-close limit independently of
        // ProcessGroup::drop's eager TerminateJobObject call.
        group.armed = false;
        drop(group);
        async_std::future::timeout(Duration::from_secs(10), child.status())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 10_000) },
            WAIT_OBJECT_0
        );
    }
}
