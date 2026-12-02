//! Own the processor's OS child before any asynchronous registration can fail.
use std::{
    io,
    process::{Command, ExitStatus, Stdio},
};

pub(crate) struct ProcessorChild {
    #[cfg(windows)]
    inner: WindowsChild,
    #[cfg(not(windows))]
    inner: async_std::process::Child,
}

impl ProcessorChild {
    pub(crate) fn spawn(
        command: Command,
        stdout: impl Into<Stdio>,
        stderr: impl Into<Stdio>,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        let inner = {
            let mut command = command;
            WindowsChild::Standard(
                command
                    .stdin(Stdio::null())
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn()?,
            )
        };
        #[cfg(not(windows))]
        let inner = {
            async_std::process::Command::from(command)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr)
                .kill_on_drop(true)
                .spawn()?
        };
        // In particular, Windows has no fallible reaper registration between
        // CreateProcess returning and this kill-on-drop guard taking ownership.
        Ok(Self { inner })
    }

    #[cfg(windows)]
    pub(crate) fn spawn_confined(
        command: Command,
        stdout: std::io::PipeWriter,
        stderr: std::io::PipeWriter,
        security: &windows_sys::Win32::Security::SECURITY_CAPABILITIES,
    ) -> io::Result<Self> {
        Ok(Self {
            inner: WindowsChild::Confined(super::windows_spawn::RawChild::spawn(
                &command, &stdout, &stderr, security,
            )?),
        })
    }

    pub(crate) fn id(&self) -> u32 {
        self.inner.id()
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        self.inner.kill()
    }

    pub(crate) fn try_status(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(windows)]
        return self.inner.try_wait();
        #[cfg(not(windows))]
        self.inner.try_status()
    }

    pub(crate) async fn status(&mut self) -> io::Result<ExitStatus> {
        #[cfg(windows)]
        loop {
            if let Some(status) = self.inner.try_wait()? {
                return Ok(status);
            }
            async_std::task::sleep(std::time::Duration::from_millis(10)).await;
        }
        #[cfg(not(windows))]
        self.inner.status().await
    }
}

#[cfg(windows)]
impl std::os::windows::io::AsRawHandle for ProcessorChild {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        std::os::windows::io::AsRawHandle::as_raw_handle(&self.inner)
    }
}

#[cfg(windows)]
impl Drop for ProcessorChild {
    fn drop(&mut self) {
        // Killing alone does not acknowledge exit; the caller keeps pins until
        // status and the complete job's accounting have confirmed completion.
        let _ = self.inner.kill();
    }
}

#[cfg(windows)]
enum WindowsChild {
    Standard(std::process::Child),
    Confined(super::windows_spawn::RawChild),
}
#[cfg(windows)]
impl WindowsChild {
    fn id(&self) -> u32 {
        match self {
            Self::Standard(c) => c.id(),
            Self::Confined(c) => c.id(),
        }
    }
    fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Standard(c) => c.kill(),
            Self::Confined(c) => c.kill(),
        }
    }
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Standard(c) => c.try_wait(),
            Self::Confined(c) => c.try_wait(),
        }
    }
}
#[cfg(windows)]
impl std::os::windows::io::AsRawHandle for WindowsChild {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        use std::os::windows::io::AsRawHandle;
        match self {
            Self::Standard(c) => c.as_raw_handle(),
            Self::Confined(c) => c.as_raw_handle(),
        }
    }
}
