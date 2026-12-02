//! Dedicated profile and protected ACLs for owned processor copies only.
use crate::utils::files::{directory::Directory, identity::FileIdentity};
use std::{
    fs::File,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{LocalFree, HANDLE},
    Security::{
        self, Authorization::*, Isolation::*, TokenUser, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_CAPABILITIES,
        SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        DELETE, FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
        WRITE_DAC,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

#[derive(Clone, Copy)]
pub(super) enum Access {
    ReadExecute,
    Modify,
}

pub(super) struct Identity {
    profile: String,
    sid: PSID,
    owner: Vec<usize>,
    capabilities: SECURITY_CAPABILITIES,
    removed: bool,
}
// The SID allocations are immutable and owned for the complete borrowed
// capability lifetime; mutation/deallocation requires exclusive &mut ownership.
unsafe impl Send for Identity {}
unsafe impl Sync for Identity {}
impl Identity {
    pub(super) fn new() -> io::Result<Self> {
        let owner = owner_sid()?;
        let profile = format!("Sonata.Processors.{}", uuid::Uuid::new_v4().simple());
        let name = wide(&profile);
        let mut sid = ptr::null_mut();
        hresult(unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                ptr::null(),
                0,
                &mut sid,
            )
        })?;
        if sid.is_null() {
            let _ = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
            return Err(io::Error::other("AppContainer returned no SID"));
        }
        Ok(Self {
            profile,
            sid,
            owner,
            capabilities: SECURITY_CAPABILITIES {
                AppContainerSid: sid,
                Capabilities: ptr::null_mut(),
                CapabilityCount: 0,
                Reserved: 0,
            },
            removed: false,
        })
    }
    pub(super) fn profile_name(&self) -> &str {
        &self.profile
    }
    pub(super) fn capabilities(&self) -> &SECURITY_CAPABILITIES {
        &self.capabilities
    }
    /// The caller must prove that this profile has no possibly-live process.
    pub(super) fn cleanup_after_exit(&mut self) -> io::Result<()> {
        if !self.removed {
            delete_profile_if_present(&self.profile)?;
            self.removed = true;
        }
        Ok(())
    }
    pub(super) fn grant_directory(&self, directory: &Directory, access: Access) -> io::Result<()> {
        let witness = directory.move_witness()?;
        self.grant(&witness, access, true)
    }
    pub(super) fn grant_file(&self, file: &File, access: Access) -> io::Result<()> {
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("sandbox input is not a regular file"));
        }
        self.grant(file, access, false)
    }
    fn grant(&self, file: &File, access: Access, directory: bool) -> io::Result<()> {
        let expected = FileIdentity::from_handle(file)?;
        // Reopen the held kernel file object directly, never a mutable pathname.
        let reopened_file = crate::utils::files::directory::reopen_handle(
            file,
            WRITE_DAC | READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            directory,
        )?;
        if FileIdentity::from_handle(&reopened_file)? != expected {
            return Err(io::Error::other("sandbox ACL target identity changed"));
        }
        let owner = unsafe { &*(self.owner.as_ptr().cast::<TOKEN_USER>()) }
            .User
            .Sid;
        let inheritance = if directory {
            SUB_CONTAINERS_AND_OBJECTS_INHERIT
        } else {
            Security::NO_INHERITANCE
        };
        let permissions = match access {
            Access::ReadExecute => FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            Access::Modify => {
                FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE
            }
        };
        let entries = [
            entry(owner, FILE_ALL_ACCESS, inheritance, TRUSTEE_IS_USER),
            entry(self.sid, permissions, inheritance, TRUSTEE_IS_GROUP),
        ];
        let mut acl = ptr::null_mut();
        win32(unsafe {
            SetEntriesInAclW(
                entries.len() as u32,
                entries.as_ptr(),
                ptr::null(),
                &mut acl,
            )
        })?;
        let acl = OwnedAcl(acl);
        win32(unsafe {
            SetSecurityInfo(
                reopened_file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl.0,
                ptr::null(),
            )
        })
    }
}
impl Drop for Identity {
    fn drop(&mut self) {
        unsafe {
            Security::FreeSid(self.sid);
        }
    }
}
struct OwnedAcl(*mut ACL);
impl Drop for OwnedAcl {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0.cast());
        }
    }
}
fn entry(sid: PSID, permissions: u32, inheritance: u32, kind: TRUSTEE_TYPE) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: SET_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: kind,
            ptstrName: sid.cast(),
        },
    }
}
fn owner_sid() -> io::Result<Vec<usize>> {
    let mut token: HANDLE = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut bytes = 0;
    unsafe {
        Security::GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut bytes,
        );
    }
    if bytes < size_of::<TOKEN_USER>() as u32 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        Security::GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
fn win32(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
pub(super) fn delete_profile_if_present(profile: &str) -> io::Result<()> {
    let code = unsafe { DeleteAppContainerProfile(wide(profile).as_ptr()) };
    if code >= 0 || code as u32 == 0x8007_0002 {
        Ok(())
    } else {
        hresult(code)
    }
}

fn hresult(code: i32) -> io::Result<()> {
    if code >= 0 {
        Ok(())
    } else if matches!(
        code as u32,
        0x8000_4001 // E_NOTIMPL
            | 0x8007_0032 // HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED)
            | 0x8007_0078 // HRESULT_FROM_WIN32(ERROR_CALL_NOT_IMPLEMENTED)
    ) {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("AppContainer profile API unsupported ({code:#x})"),
        ))
    } else {
        Err(io::Error::other(format!(
            "AppContainer profile operation failed ({code:#x})"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct TestIdentity(Identity);
    impl Drop for TestIdentity {
        fn drop(&mut self) {
            let _ = self.0.cleanup_after_exit();
        }
    }
    fn package_mask(file: &File, identity: &Identity) -> u32 {
        let mut acl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        win32(unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut acl,
                ptr::null_mut(),
                &mut descriptor,
            )
        })
        .unwrap();
        struct Descriptor(Security::PSECURITY_DESCRIPTOR);
        impl Drop for Descriptor {
            fn drop(&mut self) {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
        let descriptor = Descriptor(descriptor);
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            unsafe {
                Security::GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision)
            },
            0
        );
        assert_ne!(control & Security::SE_DACL_PROTECTED, 0);
        let mut info = Security::ACL_SIZE_INFORMATION::default();
        assert_ne!(
            unsafe {
                Security::GetAclInformation(
                    acl,
                    ptr::from_mut(&mut info).cast(),
                    size_of_val(&info) as u32,
                    Security::AclSizeInformation,
                )
            },
            0
        );
        assert_eq!(info.AceCount, 2);
        let mut found = None;
        for index in 0..info.AceCount {
            let mut ace = ptr::null_mut();
            assert_ne!(unsafe { Security::GetAce(acl, index, &mut ace) }, 0);
            let ace = unsafe { &*ace.cast::<Security::ACCESS_ALLOWED_ACE>() };
            let sid = ptr::from_ref(&ace.SidStart).cast_mut().cast();
            if unsafe { Security::EqualSid(sid, identity.sid) } != 0 {
                assert!(found.is_none());
                found = Some(ace.Mask);
            }
        }
        found.unwrap()
    }
    #[test]
    fn profile_caps_and_protected_copy_acl_do_not_grant_unrelated_write_permissions() {
        let root = tempfile::tempdir().unwrap();
        let identity = TestIdentity(Identity::new().unwrap());
        assert_eq!(identity.0.capabilities().CapabilityCount, 0);
        assert!(!identity.0.capabilities().AppContainerSid.is_null());
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(root.path().join("owned-input"))
            .unwrap();
        identity.0.grant_file(&file, Access::ReadExecute).unwrap();
        let mask = package_mask(&file, &identity.0);
        assert_eq!(
            mask & (windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA
                | windows_sys::Win32::Storage::FileSystem::FILE_APPEND_DATA
                | WRITE_DAC
                | windows_sys::Win32::Storage::FileSystem::WRITE_OWNER
                | DELETE),
            0
        );
        identity.0.grant_file(&file, Access::Modify).unwrap();
        let mask = package_mask(&file, &identity.0);
        assert_ne!(
            mask & windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA,
            0
        );
        assert_eq!(
            mask & (WRITE_DAC | windows_sys::Win32::Storage::FileSystem::WRITE_OWNER),
            0
        );

        let root_dir = Directory::open(root.path()).unwrap();
        let owned_dir = root_dir
            .create_child(std::ffi::OsStr::new("owned-dir"))
            .unwrap();
        identity
            .0
            .grant_directory(&owned_dir, Access::ReadExecute)
            .unwrap();
        let dir_witness = owned_dir.move_witness().unwrap();
        let dir_mask = package_mask(&dir_witness, &identity.0);
        assert_eq!(
            dir_mask
                & (windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA
                    | windows_sys::Win32::Storage::FileSystem::FILE_APPEND_DATA
                    | WRITE_DAC
                    | windows_sys::Win32::Storage::FileSystem::WRITE_OWNER
                    | DELETE),
            0
        );
        identity
            .0
            .grant_directory(&owned_dir, Access::Modify)
            .unwrap();
        let dir_mask = package_mask(&dir_witness, &identity.0);
        assert_ne!(
            dir_mask & windows_sys::Win32::Storage::FileSystem::FILE_WRITE_DATA,
            0
        );
        assert_eq!(
            dir_mask & (WRITE_DAC | windows_sys::Win32::Storage::FileSystem::WRITE_OWNER),
            0
        );
    }
}
