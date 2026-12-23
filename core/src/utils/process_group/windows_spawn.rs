//! Suspended process creation with an explicit AppContainer and handle allowlist.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, PipeWriter},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    process::{Command, ExitStatus},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::SECURITY_CAPABILITIES,
    System::Threading::*,
};

pub(super) struct RawChild {
    process: OwnedHandle,
    _thread: OwnedHandle,
    pid: u32,
}
impl RawChild {
    pub(super) fn spawn(
        command: &Command,
        stdout: &PipeWriter,
        stderr: &PipeWriter,
        capabilities: &SECURITY_CAPABILITIES,
    ) -> io::Result<Self> {
        if capabilities.AppContainerSid.is_null() || capabilities.CapabilityCount != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "processor requires an AppContainer SID without ambient capabilities",
            ));
        }
        let program_path = dunce::simplified(std::path::Path::new(command.get_program()));
        if !program_path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "processor executable must be absolute",
            ));
        }
        let program = wide(program_path.as_os_str())?;
        let mut line = quote(program_path.as_os_str())?;
        for arg in command.get_args() {
            line.push(32);
            line.extend(quote(arg)?);
        }
        line.push(0);
        // The caller has explicitly cleared its environment. Only its approved
        // entries are copied; never inherit ambient launcher credentials.
        let mut entries = command
            .get_envs()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .collect::<Vec<_>>();
        for (key, _) in &entries {
            if key.is_empty()
                || !key
                    .as_encoded_bytes()
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "processor environment keys must be explicit ASCII identifiers",
                ));
            }
        }
        entries.sort_by_key(|(k, _)| k.to_string_lossy().to_ascii_uppercase());
        let mut environment = Vec::new();
        for (key, value) in entries {
            let key = wide(key)?;
            let value = wide(value)?;
            if key[..key.len() - 1].contains(&61) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            environment.extend_from_slice(&key[..key.len() - 1]);
            environment.push(61);
            environment.extend_from_slice(&value);
        }
        environment.push(0);
        if environment.len() == 1 {
            environment.push(0);
        }
        let cwd = command
            .get_current_dir()
            .map(|p| wide(dunce::simplified(p).as_os_str()))
            .transpose()?;
        let stdin = File::open("NUL")?;
        let handles = [
            inherit(stdin.as_raw_handle())?,
            inherit(stdout.as_raw_handle())?,
            inherit(stderr.as_raw_handle())?,
        ];
        let list = handles
            .iter()
            .map(AsRawHandle::as_raw_handle)
            .collect::<Vec<_>>();
        let mut attributes = Attributes::new(2)?;
        attributes.set(
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            list.as_ptr().cast(),
            size_of_val(list.as_slice()),
        )?;
        attributes.set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            ptr::from_ref(capabilities).cast(),
            size_of::<SECURITY_CAPABILITIES>(),
        )?;
        tracing::info!(
            program = %program_path.display(),
            cwd = ?command.get_current_dir(),
            "spawning processor in AppContainer (without LPAC opt-out)"
        );
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = list[0];
        startup.StartupInfo.hStdOutput = list[1];
        startup.StartupInfo.hStdError = list[2];
        startup.lpAttributeList = attributes.pointer();
        let mut result = PROCESS_INFORMATION::default();
        if let Err(error) = checked(unsafe {
            CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment.as_ptr().cast(),
                cwd.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                &startup.StartupInfo,
                &mut result,
            )
        }) {
            tracing::error!(
                program = %program_path.display(),
                %error,
                "CreateProcessW failed for AppContainer processor"
            );
            return Err(error);
        }
        tracing::info!(
            pid = result.dwProcessId,
            program = %program_path.display(),
            "spawned AppContainer processor"
        );
        // CreateProcess returns two owned, valid handles. No fallible operation
        // occurs before this owner takes responsibility for the suspended child.
        Ok(Self {
            process: unsafe { OwnedHandle::from_raw_handle(result.hProcess) },
            _thread: unsafe { OwnedHandle::from_raw_handle(result.hThread) },
            pid: result.dwProcessId,
        })
    }
    pub(super) fn id(&self) -> u32 {
        self.pid
    }
    pub(super) fn kill(&mut self) -> io::Result<()> {
        if matches!(self.try_wait(), Ok(Some(_))) {
            return Ok(());
        }
        checked(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                checked(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
                use std::os::windows::process::ExitStatusExt;
                Ok(Some(ExitStatus::from_raw(code)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}
impl AsRawHandle for RawChild {
    fn as_raw_handle(&self) -> HANDLE {
        self.process.as_raw_handle()
    }
}
impl Drop for RawChild {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}
fn inherit(handle: HANDLE) -> io::Result<OwnedHandle> {
    let mut duplicate = ptr::null_mut();
    let current = unsafe { GetCurrentProcess() };
    checked(unsafe {
        DuplicateHandle(
            current,
            handle,
            current,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate) })
}
fn checked(value: windows_sys::core::BOOL) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut value = value.encode_wide().collect::<Vec<_>>();
    if value.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    value.push(0);
    Ok(value)
}
fn quote(value: &OsStr) -> io::Result<Vec<u16>> {
    let value = wide(value)?;
    let mut result = vec![34];
    let mut slashes = 0;
    for &unit in &value[..value.len() - 1] {
        if unit == 92 {
            slashes += 1;
            continue;
        }
        if unit == 34 {
            result.extend(std::iter::repeat_n(92, slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n(92, slashes));
        }
        slashes = 0;
        result.push(unit);
    }
    result.extend(std::iter::repeat_n(92, slashes * 2));
    result.push(34);
    Ok(result)
}
struct Attributes {
    storage: Vec<usize>,
    initialized: bool,
}
impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &mut bytes);
        }
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut this = Self {
            storage: vec![0; bytes.div_ceil(size_of::<usize>())],
            initialized: false,
        };
        checked(unsafe {
            InitializeProcThreadAttributeList(this.pointer(), count, 0, &mut bytes)
        })?;
        this.initialized = true;
        Ok(this)
    }
    fn pointer(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
    fn set(
        &mut self,
        attribute: usize,
        value: *const core::ffi::c_void,
        size: usize,
    ) -> io::Result<()> {
        checked(unsafe {
            UpdateProcThreadAttribute(
                self.pointer(),
                0,
                attribute,
                value,
                size,
                ptr::null_mut(),
                ptr::null(),
            )
        })
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { DeleteProcThreadAttributeList(self.pointer()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn argument_quoting_preserves_empty_whitespace_quotes_and_trailing_slashes() {
        for (input, expected) in [
            ("", "\"\""),
            ("two words", "\"two words\""),
            ("a\"b", "\"a\\\"b\""),
            ("end\\", "\"end\\\\\""),
        ] {
            assert_eq!(
                String::from_utf16(&quote(OsStr::new(input)).unwrap()).unwrap(),
                expected
            );
        }
        assert!(quote(OsStr::new("embedded\0nul")).is_err());
    }
    #[test]
    fn sandbox_creation_rejects_missing_security_identity_before_process_creation() {
        let (_, writer) = std::io::pipe().unwrap();
        let error = RawChild::spawn(
            &Command::new("C:\\missing.exe"),
            &writer,
            &writer,
            &SECURITY_CAPABILITIES::default(),
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    #[test]
    fn quoted_arguments_round_trip_through_the_windows_parser() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
        let expected = vec![
            OsString::from("C:\\sandbox\\java.exe"),
            OsString::from(""),
            OsString::from("input with spaces"),
            OsString::from("quoted\"value"),
            OsString::from("directory with spaces\\"),
            OsString::from("unicode-🦀"),
            OsString::from_wide(&[0xd800]),
        ];
        let mut command = Vec::new();
        for arg in &expected {
            if !command.is_empty() {
                command.push(32);
            }
            command.extend(quote(arg).unwrap());
        }
        command.push(0);
        let mut count = 0;
        let parsed = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
        assert!(!parsed.is_null());
        struct Parsed(*mut *mut u16);
        impl Drop for Parsed {
            fn drop(&mut self) {
                unsafe {
                    LocalFree(self.0.cast());
                }
            }
        }
        let parsed = Parsed(parsed);
        assert_eq!(count as usize, expected.len());
        let actual = unsafe { std::slice::from_raw_parts(parsed.0, count as usize) }
            .iter()
            .map(|arg| {
                let mut length = 0;
                while unsafe { *arg.add(length) } != 0 {
                    length += 1;
                    assert!(length < 32768);
                }
                OsString::from_wide(unsafe { std::slice::from_raw_parts(*arg, length) })
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }
}
