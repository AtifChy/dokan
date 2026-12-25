//! Windows elevation queries, protected global-root DACLs, and persist ACEs.
//!
//! Global roots under shared locations such as `%ProgramData%` must be owned by
//! Administrators, SYSTEM, or the current caller and must block non-admin writes.
//! Safety invariants for each Win32 call are documented at its call site.

use std::{ffi::c_void, mem::size_of, os::windows::ffi::OsStrExt, path::Path};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{
                EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, SE_FILE_OBJECT, SET_ACCESS,
                SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
                TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
            },
            CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
            GetSecurityDescriptorControl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
            SECURITY_DESCRIPTOR_CONTROL, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation,
            TokenUser, WinBuiltinAdministratorsSid, WinBuiltinUsersSid, WinLocalSystemSid,
        },
        Storage::FileSystem::{
            DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
            FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{PCWSTR, PWSTR},
};

use super::{StateError, fs::invalid};

const ACE_INHERIT: u32 = 0x1 | 0x2; // OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const MAX_SID_BYTES: usize = 68;
const USERS_MODIFY_MASK: u32 =
    FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | FILE_GENERIC_EXECUTE.0 | DELETE.0;
const USERS_READ_EXEC_MASK: u32 = FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0;
const DANGEROUS_WRITE_MASK: u32 = GENERIC_ALL.0
    | GENERIC_WRITE.0
    | WRITE_DAC.0
    | WRITE_OWNER.0
    | DELETE.0
    | FILE_WRITE_DATA.0
    | FILE_APPEND_DATA.0
    | FILE_WRITE_EA.0
    | FILE_WRITE_ATTRIBUTES.0
    | FILE_DELETE_CHILD.0;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: OwnedHandle exclusively owns the handle returned by OpenProcessToken.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalMem<T>(*mut T);

impl<T> Drop for LocalMem<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: LocalMem exclusively owns allocations returned by Win32 security APIs.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.cast())));
            }
        }
    }
}

struct SidBuf {
    bytes: Vec<u8>,
}

impl SidBuf {
    /// Allocate a well-known SID buffer initialized by CreateWellKnownSid.
    fn well_known(
        kind: windows::Win32::Security::WELL_KNOWN_SID_TYPE,
        path: &Path,
    ) -> Result<Self, StateError> {
        let mut bytes = vec![0u8; MAX_SID_BYTES];
        let mut len = bytes.len() as u32;
        // SAFETY: `bytes` has `len` writable bytes for the output SID.
        let ok = unsafe {
            CreateWellKnownSid(kind, None, Some(PSID(bytes.as_mut_ptr().cast())), &mut len)
        };
        if let Err(source) = ok {
            return Err(win32_error("create well-known SID", path, source));
        }
        bytes.truncate(len as usize);
        Ok(Self { bytes })
    }

    fn as_psid(&self) -> PSID {
        PSID(self.bytes.as_ptr().cast_mut().cast())
    }
}

/// Report whether the current process token is elevated.
pub fn process_is_elevated() -> Result<bool, StateError> {
    let token = open_current_token(Path::new("process"))?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: `elevation` is valid for `size_of::<TOKEN_ELEVATION>()` writable bytes.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .map_err(|source| win32_error("query process elevation", Path::new("process"), source))?;
    Ok(elevation.TokenIsElevated != 0)
}

/// Apply a protected DACL granting SYSTEM and Administrators full control and Users read/execute.
pub fn secure_global_root(path: &Path) -> Result<(), StateError> {
    let system = SidBuf::well_known(WinLocalSystemSid, path)?;
    let admins = SidBuf::well_known(WinBuiltinAdministratorsSid, path)?;
    let users = SidBuf::well_known(WinBuiltinUsersSid, path)?;
    let entries = [
        explicit_access(&system, FILE_ALL_ACCESS.0, SET_ACCESS, ACE_INHERIT),
        explicit_access(&admins, FILE_ALL_ACCESS.0, SET_ACCESS, ACE_INHERIT),
        explicit_access(&users, USERS_READ_EXEC_MASK, SET_ACCESS, ACE_INHERIT),
    ];
    let mut raw_dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: All trustee SID buffers outlive this call and `raw_dacl` receives an owned allocation.
    let status = unsafe { SetEntriesInAclW(Some(&entries), None, &mut raw_dacl) };
    if status != ERROR_SUCCESS {
        return Err(status_error("build global root ACL", path, status));
    }
    let dacl = LocalMem(raw_dacl);
    let wide = wide_path(path);
    // SAFETY: `wide` is null-terminated and `dacl.0` is a valid ACL returned by SetEntriesInAclW.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl.0),
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status_error("apply global root ACL", path, status));
    }
    Ok(())
}

/// Verify ownership, protected inheritance, and absence of non-admin write ACEs on a global root.
pub fn verify_global_root(path: &Path) -> Result<(), StateError> {
    let wide = wide_path(path);
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut raw_sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is null-terminated. `owner` and `dacl` alias memory inside `raw_sd`.
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut raw_sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status_error("inspect global root ACL", path, status));
    }
    let _sd = LocalMem(raw_sd.0);

    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: `raw_sd` is a valid security descriptor owned by `_sd`.
    unsafe { GetSecurityDescriptorControl(raw_sd, &mut control, &mut revision) }
        .map_err(|source| win32_error("read global root descriptor", path, source))?;
    if !SECURITY_DESCRIPTOR_CONTROL(control).contains(SE_DACL_PROTECTED) {
        return Err(invalid(path, "global root permissions are not protected"));
    }

    let system = SidBuf::well_known(WinLocalSystemSid, path)?;
    let admins = SidBuf::well_known(WinBuiltinAdministratorsSid, path)?;
    let current_user = current_user_sid(path)?;
    let owner_trusted = !owner.is_invalid()
        && (same_sid(owner, system.as_psid())
            || same_sid(owner, admins.as_psid())
            || same_sid(owner, current_user_psid(&current_user)));
    if !owner_trusted {
        return Err(invalid(
            path,
            "global root is not owned by Administrators, SYSTEM, or the current user",
        ));
    }

    if dacl.is_null() {
        return Err(invalid(path, "global root has no protecting DACL"));
    }
    let info = acl_size_info(dacl, path)?;
    for index in 0..info.AceCount {
        let ace = allowed_ace(dacl, index, path)?;
        let Some((mask, _, sid)) = ace else {
            continue;
        };
        if (mask & DANGEROUS_WRITE_MASK) != 0
            && !same_sid(sid, system.as_psid())
            && !same_sid(sid, admins.as_psid())
        {
            return Err(invalid(
                path,
                "global root grants write permissions to non-administrative users",
            ));
        }
    }
    Ok(())
}

/// Add an inheritable Users modify ACE to a global package persist directory if not already present.
pub(crate) fn grant_users_write(path: &Path) -> Result<(), StateError> {
    let wide = wide_path(path);
    let mut existing_dacl: *mut ACL = std::ptr::null_mut();
    let mut raw_sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is null-terminated and `existing_dacl` aliases memory inside `raw_sd`.
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut existing_dacl),
            None,
            &mut raw_sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status_error("inspect persist directory ACL", path, status));
    }
    let _sd = LocalMem(raw_sd.0);
    let users = SidBuf::well_known(WinBuiltinUsersSid, path)?;
    if !existing_dacl.is_null() {
        let info = acl_size_info(existing_dacl, path)?;
        for index in 0..info.AceCount {
            if let Some((mask, flags, sid)) = allowed_ace(existing_dacl, index, path)?
                && same_sid(sid, users.as_psid())
                && (mask & USERS_MODIFY_MASK) == USERS_MODIFY_MASK
                && (flags & (ACE_INHERIT as u8)) == (ACE_INHERIT as u8)
            {
                return Ok(());
            }
        }
    }
    let entry = explicit_access(&users, USERS_MODIFY_MASK, GRANT_ACCESS, ACE_INHERIT);
    let mut raw_new_dacl: *mut ACL = std::ptr::null_mut();
    let old = (!existing_dacl.is_null()).then_some(existing_dacl.cast_const());
    // SAFETY: `entry` references `users` which outlives this call, and `old` aliases `_sd`.
    let status = unsafe { SetEntriesInAclW(Some(&[entry]), old, &mut raw_new_dacl) };
    if status != ERROR_SUCCESS {
        return Err(status_error("build persist directory ACL", path, status));
    }
    let new_dacl = LocalMem(raw_new_dacl);
    // SAFETY: `wide` is null-terminated and `new_dacl.0` is a valid ACL allocation.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl.0),
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(status_error("apply persist directory ACL", path, status));
    }
    Ok(())
}

fn explicit_access(
    sid: &SidBuf,
    permissions: u32,
    mode: windows::Win32::Security::Authorization::ACCESS_MODE,
    inheritance: u32,
) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: mode,
        grfInheritance: windows::Win32::Security::ACE_FLAGS(inheritance),
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: windows::Win32::Security::Authorization::NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: PWSTR(sid.as_psid().0.cast()),
        },
    }
}

fn open_current_token(path: &Path) -> Result<OwnedHandle, StateError> {
    let mut handle = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the lifetime of the process.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) }
        .map_err(|source| win32_error("open process token", path, source))?;
    Ok(OwnedHandle(handle))
}

fn current_user_sid(path: &Path) -> Result<Vec<u8>, StateError> {
    let token = open_current_token(path)?;
    let mut needed = 0u32;
    // SAFETY: Passing None queries the required buffer size for TokenUser.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return Err(invalid(path, "cannot determine current user SID size"));
    }
    let mut buffer = vec![0u8; needed as usize];
    // SAFETY: `buffer` holds `needed` writable bytes aligned for byte storage.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            needed,
            &mut needed,
        )
    }
    .map_err(|source| win32_error("query current user SID", path, source))?;
    Ok(buffer)
}

fn current_user_psid(buffer: &[u8]) -> PSID {
    // SAFETY: `buffer` was populated by GetTokenInformation(TokenUser).
    let user = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>()) };
    user.User.Sid
}

fn same_sid(left: PSID, right: PSID) -> bool {
    // SAFETY: Both PSID values point to valid SID structures for the duration of the call.
    unsafe { EqualSid(left, right).is_ok() }
}

fn acl_size_info(dacl: *mut ACL, path: &Path) -> Result<ACL_SIZE_INFORMATION, StateError> {
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` is a non-null ACL owned by the caller's security descriptor.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|source| win32_error("read ACL entries", path, source))?;
    Ok(info)
}

fn allowed_ace(
    dacl: *mut ACL,
    index: u32,
    path: &Path,
) -> Result<Option<(u32, u8, PSID)>, StateError> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: `index` is bounded by `acl_size_info.AceCount` for `dacl`.
    unsafe { GetAce(dacl, index, &mut ptr) }
        .map_err(|source| win32_error("read ACL entry", path, source))?;
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: Every ACE starts with an ACE_HEADER and ACCESS_ALLOWED_ACE_TYPE identifies its layout.
    let header =
        unsafe { std::ptr::read_unaligned(ptr.cast::<windows::Win32::Security::ACE_HEADER>()) };
    if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
        return Ok(None);
    }
    // SAFETY: For ACCESS_ALLOWED_ACE_TYPE, `SidStart` is the inline start of the trustee SID.
    let ace = unsafe { ptr.cast::<ACCESS_ALLOWED_ACE>().as_ref() }
        .ok_or_else(|| invalid(path, "invalid ACL entry pointer"))?;
    let sid = PSID(std::ptr::addr_of!(ace.SidStart).cast_mut().cast());
    Ok(Some((ace.Mask, header.AceFlags, sid)))
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn status_error(
    operation: &'static str,
    path: &Path,
    status: windows::Win32::Foundation::WIN32_ERROR,
) -> StateError {
    let source = std::io::Error::from_raw_os_error(status.0 as i32);
    StateError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

fn win32_error(operation: &'static str, path: &Path, error: windows::core::Error) -> StateError {
    StateError::Io {
        operation,
        path: path.to_owned(),
        source: std::io::Error::from_raw_os_error(error.code().0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreOwnerAccess {
        path: std::path::PathBuf,
    }

    impl Drop for RestoreOwnerAccess {
        fn drop(&mut self) {
            let Ok(user) = current_user_sid(&self.path) else {
                return;
            };
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: FILE_ALL_ACCESS.0,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: windows::Win32::Security::ACE_FLAGS(ACE_INHERIT),
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation:
                        windows::Win32::Security::Authorization::NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                    ptstrName: PWSTR(current_user_psid(&user).0.cast()),
                },
            };
            let mut raw_dacl: *mut ACL = std::ptr::null_mut();
            // SAFETY: `user` outlives the call and the owner retains implicit WRITE_DAC.
            if unsafe { SetEntriesInAclW(Some(&[entry]), None, &mut raw_dacl) } == ERROR_SUCCESS {
                let dacl = LocalMem(raw_dacl);
                let wide = wide_path(&self.path);
                // SAFETY: `wide` is null-terminated and `dacl.0` is valid.
                unsafe {
                    let _ = SetNamedSecurityInfoW(
                        PCWSTR(wide.as_ptr()),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        None,
                        None,
                        Some(dacl.0),
                        None,
                    );
                }
            }
        }
    }

    fn count_users_write_aces(path: &Path) -> usize {
        let wide = wide_path(path);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut raw_sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: Test inspects a temp directory it owns.
        let status = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut dacl),
                None,
                &mut raw_sd,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let _sd = LocalMem(raw_sd.0);
        let users = SidBuf::well_known(WinBuiltinUsersSid, path).unwrap();
        let info = acl_size_info(dacl, path).unwrap();
        (0..info.AceCount)
            .filter(|&index| {
                allowed_ace(dacl, index, path)
                    .unwrap()
                    .is_some_and(|(mask, flags, sid)| {
                        same_sid(sid, users.as_psid())
                            && (mask & USERS_MODIFY_MASK) == USERS_MODIFY_MASK
                            && (flags & (ACE_INHERIT as u8)) == (ACE_INHERIT as u8)
                    })
            })
            .count()
    }

    /// Queries process elevation without asserting whether the test runner is elevated.
    #[test]
    fn process_elevation_query_succeeds() {
        assert!(process_is_elevated().is_ok());
    }

    /// Protected DACLs satisfy verification while default inherited temp dirs are rejected.
    #[test]
    fn secure_and_verify_global_root_on_temp_directory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_owned();
        assert!(verify_global_root(&path).is_err());

        let _restore = RestoreOwnerAccess { path: path.clone() };
        secure_global_root(&path).unwrap();
        verify_global_root(&path).unwrap();
    }

    /// Granting Users modify access on a persist directory is idempotent.
    #[test]
    fn grant_users_write_adds_a_single_ace() {
        let directory = tempfile::tempdir().unwrap();
        let persist = directory.path().join("persist-app");
        std::fs::create_dir(&persist).unwrap();
        grant_users_write(&persist).unwrap();
        assert_eq!(count_users_write_aces(&persist), 1);
        grant_users_write(&persist).unwrap();
        assert_eq!(count_users_write_aces(&persist), 1);
    }
}
