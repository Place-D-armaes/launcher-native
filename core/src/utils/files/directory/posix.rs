use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
};

use super::{component, Directory};

pub(super) fn open_file(directory: &Directory, name: &OsStr) -> io::Result<File> {
    let name = component(name)?;
    let fd = unsafe {
        libc::openat(
            directory.handle.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // openat returned a new descriptor owned by this file.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn read_link(directory: &Directory, name: &OsStr) -> io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let name = component(name)?;
    let mut bytes = vec![0u8; 4096];
    let size = unsafe {
        libc::readlinkat(
            directory.handle.as_raw_fd(),
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    let size = size as usize;
    if size == bytes.len() {
        return Err(io::Error::other("relative link target exceeds bound"));
    }
    bytes.truncate(size);
    Ok(std::ffi::OsString::from_vec(bytes).into())
}

pub(super) fn open_lock(directory: &Directory, name: &OsStr) -> io::Result<File> {
    let name = component(name)?;
    let fd = unsafe {
        libc::openat(
            directory.handle.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o666u32,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // The descriptor was opened from a live parent and is now owned by File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn create_file(directory: &Directory, name: &OsStr, mode: u32) -> io::Result<File> {
    let name = component(name)?;
    let fd = unsafe {
        libc::openat(
            directory.handle.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            // The variadic argument uses C integer promotion even
            // on platforms where mode_t is narrower than an int.
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // openat returned a new descriptor owned by this file.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) fn mkdir(directory: &Directory, name: &OsStr, private: bool) -> io::Result<()> {
    let name_bytes = component(name)?;
    let mode = if private { 0o700 } else { 0o777 };
    if unsafe { libc::mkdirat(directory.handle.as_raw_fd(), name_bytes.as_ptr(), mode) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn open_child(directory: &Directory, name: &OsStr) -> io::Result<File> {
    let name_bytes = component(name)?;
    // The caller owns the parent descriptor. openat returns a new fd.
    let fd = unsafe {
        libc::openat(
            directory.handle.as_raw_fd(),
            name_bytes.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
