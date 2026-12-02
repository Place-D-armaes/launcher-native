use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf},
    ptr,
};

use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FileLinkInformation, FileNamesInformation, FileRenameInformation,
            FileRenameInformationEx, NtCreateFile, NtQueryDirectoryFile, NtSetInformationFile,
            FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_INFORMATION_CLASS,
            FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT,
            FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS,
            FILE_SYNCHRONOUS_IO_NONALERT,
        },
    },
    Win32::{
        Foundation::{
            RtlNtStatusToDosError, ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD, HANDLE, NTSTATUS,
            OBJ_CASE_INSENSITIVE, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_INFO_CLASS,
            STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED, STATUS_NO_MORE_FILES,
            STATUS_OBJECT_PATH_SYNTAX_BAD, UNICODE_STRING,
        },
        Storage::FileSystem::{
            FileAttributeTagInfo, FileDispositionInfo, GetFileInformationByHandleEx,
            GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, SetFileInformationByHandle,
            DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
            FILE_DISPOSITION_INFO, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_TRAVERSE, SYNCHRONIZE, VOLUME_NAME_GUID,
        },
        System::{
            Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT},
            SystemServices::IO_REPARSE_TAG_SYMLINK,
            IO::{DeviceIoControl, IO_STATUS_BLOCK},
        },
    },
};

use super::{windows_component, Directory, EntryKind, FileIdentity};

const SHARE_READ_WRITE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const SHARE_ALL: u32 = SHARE_READ_WRITE | FILE_SHARE_DELETE;
const SYMLINK_FLAG_RELATIVE: u32 = 1;

pub(super) fn open_file(directory: &Directory, name: &OsStr) -> io::Result<File> {
    open_at(
        directory,
        name,
        FILE_GENERIC_READ,
        SHARE_ALL,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )
}

pub(super) fn open_lock(directory: &Directory, name: &OsStr) -> io::Result<File> {
    open_at(
        directory,
        name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        SHARE_READ_WRITE,
        FILE_OPEN_IF,
        FILE_NON_DIRECTORY_FILE,
    )
}

pub(super) fn create_file(directory: &Directory, name: &OsStr) -> io::Result<File> {
    open_at(
        directory,
        name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        SHARE_ALL,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE,
    )
}

pub(super) fn create_staged_file(directory: &Directory, name: &OsStr) -> io::Result<File> {
    open_at(
        directory,
        name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_DELETE,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE,
    )
}

pub(super) fn open_staged_file(directory: &Directory, name: &OsStr) -> io::Result<File> {
    open_at(
        directory,
        name,
        FILE_GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_DELETE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )
}

pub(super) fn create_symlink(directory: &Directory, target: &Path, name: &OsStr) -> io::Result<()> {
    let buffer = relative_symlink_data(target)?;
    let file = open_at(
        directory,
        name,
        FILE_GENERIC_WRITE | DELETE,
        0,
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE,
    )?;
    let mut returned = 0;
    // The new file was opened exclusively relative to the retained parent.
    // Install the reparse data on that file, without resolving the name again.
    let result = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if result != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    delete_open(&file).map_err(|cleanup| {
        io::Error::other(format!(
            "could not create archive link ({error}) or remove the incomplete file ({cleanup})"
        ))
    })?;
    drop(file);
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD) => {
            create_local_developer_link(directory, target, name)
        }
        _ => Err(error),
    }
}

fn create_local_developer_link(
    directory: &Directory,
    target: &Path,
    name: &OsStr,
) -> io::Result<()> {
    // CreateSymbolicLinkW can use Developer Mode without the token privilege.
    // Use it only on local NTFS, where a pinned subdirectory keeps each parent
    // nonempty and prevents a reparse point from being set on that parent.
    let mut fs_name = [0u16; 16];
    let read = unsafe {
        GetVolumeInformationByHandleW(
            directory.handle.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if read == 0 || !fs_name[..5].iter().copied().eq("NTFS\0".encode_utf16()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "creating an archive link outside local NTFS requires the Windows symbolic-link privilege",
        ));
    }
    let guard_name = format!(".sonata-link-parent-{}", uuid::Uuid::new_v4());
    let _guard = open_at(
        directory,
        OsStr::new(&guard_name),
        FILE_TRAVERSE | DELETE,
        0,
        FILE_CREATE,
        FILE_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE,
    )?;
    let mut ancestor = Some(directory);
    while let Some(opened) = ancestor {
        require_regular_entry(&opened.handle)?;
        ancestor = opened._parent.as_deref();
    }
    // Pin the spelling to the opened volume, independently of drive-letter
    // aliases. A network share has no volume GUID and cannot use this fallback.
    let mut path = vec![0u16; 32768];
    let length = unsafe {
        GetFinalPathNameByHandleW(
            directory.handle.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = PathBuf::from(OsString::from_wide(&path[..length]));
    if FileIdentity::at(&parent)? != directory.identity()? {
        return Err(io::Error::other("archive link parent changed"));
    }
    std::os::windows::fs::symlink_file(target, parent.join(name))
}

fn relative_symlink_data(target: &Path) -> io::Result<Vec<u8>> {
    const MAX_REPARSE_BYTES: usize = 16 * 1024;
    const HEADER_BYTES: usize = 8;
    const RELATIVE_LINK_FIELDS_BYTES: usize = 12;

    let mut path = Vec::new();
    for component in target.components() {
        match component {
            Component::Normal(name) => windows_component(name)?,
            Component::CurDir | Component::ParentDir => (),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        if !path.is_empty() {
            path.push(u16::from(b'\\'));
        }
        path.extend(component.as_os_str().encode_wide());
        if HEADER_BYTES + RELATIVE_LINK_FIELDS_BYTES + 4 * path.len() > MAX_REPARSE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "archive link target is too long",
            ));
        }
    }
    if path.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }

    // The substitute and print names contain the same relative UTF-16 text.
    // Offsets and lengths are measured in bytes from the start of PathBuffer.
    let name_bytes = (path.len() * size_of::<u16>()) as u16;
    let data_bytes = RELATIVE_LINK_FIELDS_BYTES as u16 + 2 * name_bytes;
    let mut buffer = Vec::with_capacity(HEADER_BYTES + data_bytes as usize);
    buffer.extend(IO_REPARSE_TAG_SYMLINK.to_le_bytes());
    buffer.extend(data_bytes.to_le_bytes());
    buffer.extend(0u16.to_le_bytes()); // Reserved.
    buffer.extend(0u16.to_le_bytes()); // SubstituteNameOffset.
    buffer.extend(name_bytes.to_le_bytes());
    buffer.extend(name_bytes.to_le_bytes()); // PrintNameOffset.
    buffer.extend(name_bytes.to_le_bytes());
    buffer.extend(SYMLINK_FLAG_RELATIVE.to_le_bytes());
    for unit in path.iter().chain(&path) {
        buffer.extend(unit.to_le_bytes());
    }
    Ok(buffer)
}

pub(super) fn read_link(
    directory: &Directory,
    name: &OsStr,
) -> io::Result<(PathBuf, FileIdentity)> {
    windows_component(name)?;
    let file = open_literal_at(
        directory,
        name,
        FILE_GENERIC_READ,
        FILE_SHARE_READ,
        FILE_OPEN,
        0,
    )?;
    let mut buffer = vec![0u8; 16 * 1024];
    let mut returned = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut returned,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let bytes = &buffer[..returned as usize];
    if bytes.len() < 20
        || bytes[0..4] != IO_REPARSE_TAG_SYMLINK.to_le_bytes()
        || bytes[16..20] != SYMLINK_FLAG_RELATIVE.to_le_bytes()
    {
        return Err(io::Error::other("unexpected managed reparse tag or target"));
    }
    let offset = usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    let length = usize::from(u16::from_le_bytes([bytes[10], bytes[11]]));
    if offset % 2 != 0 || length == 0 || length % 2 != 0 {
        return Err(io::Error::other("invalid managed reparse target"));
    }
    let path = bytes
        .get(20 + offset..20 + offset + length)
        .ok_or_else(|| io::Error::other("truncated managed reparse target"))?
        .chunks_exact(2)
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect::<Vec<_>>();
    Ok((
        OsString::from_wide(&path).into(),
        FileIdentity::from_handle(&file)?,
    ))
}

pub(super) fn open_child(directory: &Directory, name: &OsStr, create: bool) -> io::Result<File> {
    let disposition = if create { FILE_CREATE } else { FILE_OPEN };
    open_at(
        directory,
        name,
        FILE_READ_ATTRIBUTES | FILE_TRAVERSE,
        SHARE_READ_WRITE,
        disposition,
        FILE_DIRECTORY_FILE,
    )
}

pub(super) fn publish_file(
    from: &Directory,
    source: &OsStr,
    to: &Directory,
    name: &OsStr,
) -> io::Result<()> {
    let file = open_at(
        from,
        source,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    set_name(&file, from, to, name, FileRenameInformation, 0)
}

pub(super) fn move_owned_file(
    from: &Directory,
    source: &OsStr,
    identity: FileIdentity,
    to: &Directory,
    name: &OsStr,
) -> io::Result<()> {
    let file = open_at(
        from,
        source,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    if FileIdentity::from_handle(&file)? != identity {
        return Err(io::Error::other("file changed before moving"));
    }
    set_name(&file, from, to, name, FileRenameInformation, 0)
}

pub(super) fn publish_directory(
    from: &Directory,
    source: &OsStr,
    identity: FileIdentity,
    to: &Directory,
    name: &OsStr,
) -> io::Result<()> {
    let directory = open_at(
        from,
        source,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_DIRECTORY_FILE,
    )?;
    if FileIdentity::from_handle(&directory)? != identity {
        return Err(io::Error::other("directory changed before publication"));
    }
    set_name(&directory, from, to, name, FileRenameInformation, 0)
}

pub(super) fn replace_file(
    from: &Directory,
    source: &OsStr,
    to: &Directory,
    name: &OsStr,
    identity: Option<FileIdentity>,
) -> io::Result<()> {
    from.verify_location()?;
    to.require_regular_or_missing(name)?;
    let file = open_at(
        from,
        source,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    if let Some(identity) = identity {
        if FileIdentity::from_handle(&file)? != identity {
            return Err(io::Error::other("file changed before replacement"));
        }
    }
    set_name(
        &file,
        from,
        to,
        name,
        FileRenameInformationEx,
        FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
    )
}

pub(super) fn link_file(
    from: &Directory,
    source: &OsStr,
    to: &Directory,
    name: &OsStr,
) -> io::Result<()> {
    let file = open_at(
        from,
        source,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    set_name(&file, from, to, name, FileLinkInformation, 0)
}

fn set_name(
    file: &File,
    from: &Directory,
    to: &Directory,
    name: &OsStr,
    class: FILE_INFORMATION_CLASS,
    flags: u32,
) -> io::Result<()> {
    windows_component(name)?;
    // FILE_RENAME_INFORMATION uses a variable-length WCHAR name immediately
    // after FileNameLength. The launcher caps component names at 200 bytes.
    #[repr(C)]
    struct RenameInformation {
        replace_if_exists: u32,
        root_directory: HANDLE,
        name_bytes: u32,
        name: [u16; 256],
    }
    const _: () = assert!(
        std::mem::offset_of!(RenameInformation, name)
            == std::mem::offset_of!(
                windows_sys::Wdk::Storage::FileSystem::FILE_RENAME_INFORMATION,
                FileName
            )
    );
    let mut info = RenameInformation {
        replace_if_exists: flags,
        root_directory: if ptr::eq(from, to) {
            ptr::null_mut()
        } else {
            to.handle.as_raw_handle()
        },
        name_bytes: 0,
        name: [0; 256],
    };
    let name: Vec<_> = name.encode_wide().collect();
    info.name_bytes = (name.len() * size_of::<u16>()) as u32;
    info.name[..name.len()].copy_from_slice(&name);
    let set = |info: &RenameInformation, class| {
        let mut io_status = IO_STATUS_BLOCK::default();
        // Keep the source, destination and packet live across the synchronous call.
        unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut io_status,
                ptr::from_ref(info).cast(),
                size_of::<RenameInformation>() as u32,
                class,
            )
        }
    };
    let mut status = set(&info, class);
    if status == STATUS_OBJECT_PATH_SYNTAX_BAD && info.root_directory.is_null() {
        // Local NTFS and SMB accept a null RootDirectory for same-directory leaf
        // renames; retry with the held parent handle if an NT layer requires an
        // explicit root handle for relative leaf names.
        info.root_directory = to.handle.as_raw_handle();
        status = set(&info, class);
    }
    if class == FileRenameInformationEx
        && matches!(
            status,
            STATUS_INVALID_INFO_CLASS
                | STATUS_NOT_SUPPORTED
                | STATUS_INVALID_DEVICE_REQUEST
                | STATUS_NOT_IMPLEMENTED
        )
    {
        // The older class can preserve compatibility when the destination has
        // no conflicting handles. It also operates on the same source handle.
        info.replace_if_exists = 1;
        status = set(&info, FileRenameInformation);
    }
    check_status(status)
}

pub(super) fn remove_owned_file(
    directory: &Directory,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    let file = open_at(
        directory,
        name,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    if FileIdentity::from_handle(&file)? != identity {
        return Err(io::Error::other("file changed before deletion"));
    }
    delete_open(&file)
}

pub(super) fn remove_verified_file(
    directory: &Directory,
    name: &OsStr,
    verify: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    // Keep readers compatible and exclude writers and other renames while the
    // verifier reads the file. The disposition applies to this same handle.
    let file = open_at(
        directory,
        name,
        FILE_GENERIC_READ | DELETE,
        FILE_SHARE_READ,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    verify(&file)?;
    delete_open(&file)
}

pub(super) fn remove_empty_child(
    directory: &Directory,
    name: &OsStr,
    identity: FileIdentity,
) -> io::Result<()> {
    let child = open_at(
        directory,
        name,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_DIRECTORY_FILE,
    )?;
    if FileIdentity::from_handle(&child)? != identity {
        return Err(io::Error::other("directory changed before removal"));
    }
    delete_open(&child)
}

pub(super) fn unlink(directory: &Directory, name: &OsStr) -> io::Result<()> {
    let file = open_at(
        directory,
        name,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
    )?;
    delete_open(&file)
}

pub(super) fn entry_kind(directory: &Directory, name: &OsStr) -> io::Result<EntryKind> {
    kind(&open_attributes(directory, name)?)
}

fn kind(file: &File) -> io::Result<EntryKind> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            ptr::from_mut(&mut tag).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return if tag.ReparseTag == IO_REPARSE_TAG_SYMLINK {
            Ok(EntryKind::Link)
        } else {
            Err(io::Error::other("unsupported reparse point"))
        };
    }
    if file.metadata()?.is_dir() {
        Ok(EntryKind::Directory)
    } else {
        Ok(EntryKind::Regular)
    }
}

pub(super) fn remove_link(directory: &Directory, name: &OsStr) -> io::Result<()> {
    windows_component(name)?;
    let file = open_literal_at(
        directory,
        name,
        DELETE | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        FILE_OPEN,
        0,
    )?;
    if kind(&file)? != EntryKind::Link {
        return Err(io::Error::other("link changed during cleanup"));
    }
    delete_open(&file)
}

pub(super) fn entry_names(directory: &Directory) -> io::Result<Vec<OsString>> {
    // Reopening the handle gives concurrent scans independent cursor positions.
    let scan = reopen_handle(
        &directory.handle,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        SHARE_READ_WRITE,
        true,
    )?;
    require_regular_entry(&scan)?;
    let mut aligned = [0u64; 4096];
    let mut names = Vec::new();
    loop {
        let mut status = IO_STATUS_BLOCK::default();
        // The buffer has native alignment and is initialized. The synchronous
        // query may only fill it up to the supplied byte length.
        let buffer = unsafe {
            std::slice::from_raw_parts_mut(aligned.as_mut_ptr().cast::<u8>(), size_of_val(&aligned))
        };
        let result = unsafe {
            NtQueryDirectoryFile(
                scan.as_raw_handle(),
                ptr::null_mut(),
                None,
                ptr::null(),
                &mut status,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                FileNamesInformation,
                false,
                ptr::null(),
                false,
            )
        };
        if result == STATUS_NO_MORE_FILES {
            return Ok(names);
        }
        check_status(result)?;
        let payload = buffer
            .get(..status.Information)
            .filter(|data| !data.is_empty())
            .ok_or_else(|| io::Error::other("invalid directory enumeration length"))?;
        decode_names(payload, &mut names)?;
    }
}

fn decode_names(mut data: &[u8], names: &mut Vec<OsString>) -> io::Result<()> {
    let invalid = || io::Error::other("invalid directory enumeration entry");
    loop {
        let header = data.first_chunk::<12>().ok_or_else(invalid)?;
        let next = u32::from_ne_bytes(header[0..4].try_into().unwrap()) as usize;
        let bytes = u32::from_ne_bytes(header[8..12].try_into().unwrap()) as usize;
        let length = 12usize.checked_add(bytes).ok_or_else(invalid)?;
        if bytes == 0 || bytes % 2 != 0 || (next != 0 && next < length) {
            return Err(invalid());
        }
        let value = data.get(12..length).ok_or_else(invalid)?;
        let wide: Vec<_> = value
            .chunks_exact(2)
            .map(|pair| u16::from_ne_bytes([pair[0], pair[1]]))
            .collect();
        let name = OsString::from_wide(&wide);
        if name != "." && name != ".." {
            names.push(name);
        }
        if next == 0 {
            return Ok(());
        }
        data = data.get(next..).ok_or_else(invalid)?;
    }
}

pub(super) fn open_attributes(directory: &Directory, name: &OsStr) -> io::Result<File> {
    windows_component(name)?;
    open_literal_at(
        directory,
        name,
        FILE_READ_ATTRIBUTES,
        SHARE_ALL,
        FILE_OPEN,
        0,
    )
}

pub(super) fn open_anchor_child(directory: &Directory, name: &OsStr) -> io::Result<File> {
    // Keep the actual volume's spelling and length constraints for configured paths.
    let units: Vec<_> = name.encode_wide().collect();
    if units.is_empty()
        || name == "."
        || name == ".."
        || units.iter().any(|unit| matches!(*unit, 0 | 47 | 58 | 92))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let file = open_literal_at(
        directory,
        name,
        FILE_READ_ATTRIBUTES | FILE_TRAVERSE,
        SHARE_READ_WRITE,
        FILE_OPEN,
        FILE_DIRECTORY_FILE,
    )?;
    require_regular_entry(&file)?;
    Ok(file)
}

fn delete_open(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let result = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            ptr::from_ref(&disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_at(
    directory: &Directory,
    name: &OsStr,
    access: u32,
    sharing: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    windows_component(name)?;
    let file = open_literal_at(directory, name, access, sharing, disposition, options)?;
    require_regular_entry(&file)?;
    Ok(file)
}

pub(crate) fn reopen_handle(
    file: &File,
    access: u32,
    sharing: u32,
    directory: bool,
) -> io::Result<File> {
    // Reopen the held kernel file object directly with an empty relative name.
    // Win32 ReOpenFile unconditionally sets FILE_NON_DIRECTORY_FILE and fails on
    // any directory handle with STATUS_FILE_IS_A_DIRECTORY -> ERROR_ACCESS_DENIED.
    let empty = UNICODE_STRING {
        Length: 0,
        MaximumLength: 0,
        Buffer: ptr::null_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: file.as_raw_handle(),
        ObjectName: &empty,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let kind_option = if directory {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let mut handle = ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut io_status,
            ptr::null(),
            0,
            sharing,
            FILE_OPEN,
            kind_option | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    check_status(status)?;
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn open_literal_at(
    directory: &Directory,
    name: &OsStr,
    access: u32,
    sharing: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    let mut name: Vec<u16> = name.encode_wide().collect();
    let length =
        u16::try_from(name.len() * size_of::<u16>()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.handle.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut handle = ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    // The call is synchronous. The object name, descriptor, held directory
    // and output storage all live until the call returns. No path is reopened.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut io_status,
            ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            sharing,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    check_status(status)?;
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn check_status(status: NTSTATUS) -> io::Result<()> {
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(())
}

pub(super) fn require_regular_entry(file: &File) -> io::Result<()> {
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("directory entry is redirected"));
    }
    Ok(())
}
