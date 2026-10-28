//! Local pipe creation with an explicit DACL and isolated Windows interop.

use std::{ffi::c_void, io, mem::size_of, ptr};

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{PCWSTR, PWSTR},
};

struct Token(HANDLE);
impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: OpenProcessToken transferred this valid handle to Token.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: Conversion APIs return LocalAlloc memory owned by this guard.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

pub(super) fn create(name: &str) -> io::Result<NamedPipeServer> {
    // SAFETY: Each output pointer refers to initialized writable storage. The
    // aligned token buffer outlives the SID conversion, and both LocalAlloc
    // guards outlive CreateNamedPipe, which copies the security descriptor.
    unsafe {
        let mut handle = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle)?;
        let _token = Token(handle);
        let mut required = 0;
        let _ = GetTokenInformation(handle, TokenUser, None, 0, &mut required);
        if required < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0_usize; (required as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            handle,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            required,
            &mut required,
        )?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let _sid = LocalAllocation(sid.0.cast());
        let user_sid = sid.to_string().map_err(io::Error::other)?;
        let descriptor: Vec<u16> = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user_sid})\0")
            .encode_utf16()
            .collect();
        let mut security = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(descriptor.as_ptr()),
            1,
            &mut security,
            None,
        )?;
        let _security = LocalAllocation(security.0);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0,
            bInheritHandle: false.into(),
        };
        ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                format!(r"\\.\pipe\{name}"),
                ptr::from_ref(&attributes).cast_mut().cast(),
            )
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::windows::named_pipe::ClientOptions;

    use super::*;

    #[tokio::test]
    async fn private_pipe_accepts_its_owner_and_rejects_another_first_instance() {
        let root = tempfile::tempdir().unwrap();
        let name = format!(
            "dokan-test-{}",
            root.path().file_name().unwrap().to_string_lossy()
        );
        let server = create(&name).unwrap();
        assert!(create(&name).is_err());
        let client = ClientOptions::new()
            .open(format!(r"\\.\pipe\{name}"))
            .unwrap();
        server.connect().await.unwrap();
        drop(client);
    }
}
