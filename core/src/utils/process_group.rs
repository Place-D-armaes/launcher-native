//! Process groups for external installer processes.
//!
//! On Unix the processor leads its own process group. Stopping it signals
//! the whole group, and completion is acknowledged only after the group is
//! observed empty, so descendants cannot keep writing after outputs are
//! checked and pins are released. A descendant that leaves the group
//! (`setsid`/`setpgid`) is prevented on Linux by an inherited syscall filter.
//! Other Unix hosts still require a separate containment backend. Windows starts the leader suspended,
//! assigns it to a kill-on-close Job Object, and resumes it only after the
//! assignment. Completion requires that the job has no active processes.

use std::{io, process::Command, time::Duration};

#[cfg(target_os = "linux")]
mod linux;

mod child;
pub(crate) use child::ProcessorChild;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_spawn;

pub(crate) struct ProcessGroup {
    #[cfg(unix)]
    id: libc::pid_t,
    #[cfg(windows)]
    job: windows::Job,
    armed: bool,
}

impl ProcessGroup {
    /// Prepare containment before spawning. A Windows child must remain
    /// suspended until `attach` has assigned it to this group's job.
    pub(crate) fn prepare(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        #[cfg(target_os = "linux")]
        linux::prepare(command)?;
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(
            command,
            windows_sys::Win32::System::Threading::CREATE_SUSPENDED,
        );
        #[cfg(not(any(unix, windows)))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "processor process containment is unavailable",
        ));
        Ok(Self {
            #[cfg(unix)]
            id: 0,
            #[cfg(windows)]
            job: windows::Job::new()?,
            armed: false,
        })
    }

    pub(crate) fn attach(&mut self, child: &ProcessorChild) -> io::Result<()> {
        self.armed = true;
        #[cfg(unix)]
        {
            self.id = child.id() as libc::pid_t;
        }
        #[cfg(windows)]
        self.job.attach_and_resume(child)?;
        Ok(())
    }

    /// Sends SIGKILL to every member. Call before the leader is reaped where
    /// possible: an unreaped leader keeps the group id reserved.
    pub(crate) fn kill(&self) {
        #[cfg(unix)]
        if self.armed {
            if self.id <= 1 {
                return;
            }
            // SAFETY: plain syscall; a negative id addresses the group.
            unsafe {
                libc::kill(-self.id, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if self.armed {
            if let Err(error) = self.job.kill() {
                tracing::warn!(%error, "could not terminate processor job");
            }
        }
    }

    #[cfg(unix)]
    fn has_members(&self) -> bool {
        if self.id <= 1 {
            return false;
        }
        // SAFETY: signal 0 only probes for existence.
        if unsafe { libc::kill(-self.id, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// Kills remaining members and waits until the group is empty. Returns
    /// false when members are still observed after `timeout`; the caller
    /// must then treat the process state as unknown.
    pub(crate) async fn terminate(&mut self, timeout: Duration) -> bool {
        #[cfg(unix)]
        {
            if !self.armed {
                return true;
            }
            let started = std::time::Instant::now();
            loop {
                if !self.has_members() {
                    self.armed = false;
                    return true;
                }
                if started.elapsed() > timeout {
                    return false;
                }
                self.kill();
                async_std::task::sleep(Duration::from_millis(10)).await;
            }
        }
        #[cfg(windows)]
        {
            if !self.armed {
                return true;
            }
            let started = std::time::Instant::now();
            loop {
                match self.job.has_members() {
                    Ok(false) => {
                        self.armed = false;
                        return true;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "cannot confirm processor job completion");
                        return false;
                    }
                    Ok(true) => (),
                }
                if started.elapsed() > timeout {
                    return false;
                }
                self.kill();
                async_std::task::sleep(Duration::from_millis(10)).await;
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = timeout;
            false
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}
