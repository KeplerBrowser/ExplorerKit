//! Native Windows reauthentication. Keep the system response opaque and local
//! to this worker. A successful prompt alone proves nothing about identity.

use super::{Error, HWND};
use std::{ffi::c_void, mem::size_of, ptr};
use windows::{
    core::{w, Owned, PSTR},
    Win32::{
        Foundation::{HANDLE, LUID},
        Security::{
            AllocateLocallyUniqueId,
            Authentication::Identity::{
                LsaConnectUntrusted, LsaDeregisterLogonProcess, LsaFreeReturnBuffer, LsaLogonUser,
                LSA_STRING, SECURITY_LOGON_TYPE,
            },
            Credentials::{
                CredUIPromptForWindowsCredentialsW, CREDUIWIN_ENUMERATE_CURRENT_USER,
                CREDUIWIN_SECURE_PROMPT, CREDUI_INFOW,
            },
            EqualSid, GetTokenInformation, TokenUser, QUOTA_LIMITS, SECURITY_MAX_SID_SIZE,
            TOKEN_QUERY, TOKEN_SOURCE, TOKEN_USER,
        },
        System::{
            Com::CoTaskMemFree,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
};
use zeroize::Zeroize;

struct Response {
    data: *mut c_void,
    length: u32,
}

impl Drop for Response {
    fn drop(&mut self) {
        if !self.data.is_null() {
            // SAFETY: CredUI returns one writable COM allocation of this size.
            unsafe {
                std::slice::from_raw_parts_mut(self.data.cast::<u8>(), self.length as usize)
                    .zeroize();
                CoTaskMemFree(Some(self.data));
            }
        }
    }
}

pub(super) fn verify(window: HWND, current: &dyn Fn() -> Result<(), Error>) -> Result<(), Error> {
    let info = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: window,
        pszCaptionText: w!("ExplorerKit saved passwords"),
        pszMessageText: w!("Confirm your Windows sign-in to access saved passwords."),
        ..Default::default()
    };
    let mut package = 0;
    let mut response = Response {
        data: ptr::null_mut(),
        length: 0,
    };
    // SAFETY: The caller checked the foreground owner. All inputs outlive
    // this call. Never offer to save credentials or request a generic secret.
    let status = unsafe {
        CredUIPromptForWindowsCredentialsW(
            Some(&info),
            0,
            &mut package,
            None,
            0,
            &mut response.data,
            &mut response.length,
            None,
            CREDUIWIN_ENUMERATE_CURRENT_USER | CREDUIWIN_SECURE_PROMPT,
        )
    };
    if status != 0 || response.data.is_null() || response.length == 0 {
        return Err(Error::Unavailable);
    }
    current()?;
    let signed_in = authenticate(package, &response)?;
    drop(response);
    let mut process = HANDLE::default();
    // SAFETY: Request query access only. The successful call transfers ownership.
    let process = unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut process)
            .map_err(|_| Error::Unavailable)?;
        Owned::new(process)
    };
    same_user(*process, *signed_in)
}

fn authenticate(package: u32, response: &Response) -> Result<Owned<HANDLE>, Error> {
    let mut name = *b"ExplorerKit\0";
    let origin = LSA_STRING {
        Length: (name.len() - 1) as u16,
        MaximumLength: name.len() as u16,
        Buffer: PSTR(name.as_mut_ptr()),
    };
    let mut source = TOKEN_SOURCE {
        SourceName: (*b"ExplrKit").map(|b| b as i8),
        ..Default::default()
    };
    let mut lsa = HANDLE::default();
    let mut token = HANDLE::default();
    let mut profile = ptr::null_mut();
    // SAFETY: All structures stay live through this synchronous OS call.
    // Pass the unmodified CredUI package and buffer directly to Windows.
    unsafe {
        AllocateLocallyUniqueId(&mut source.SourceIdentifier).map_err(|_| Error::Unavailable)?;
        if LsaConnectUntrusted(&mut lsa).0 != 0 {
            return Err(Error::Unavailable);
        }
        let status = LsaLogonUser(
            lsa,
            &origin,
            SECURITY_LOGON_TYPE::Interactive,
            package,
            response.data,
            response.length,
            None,
            &source,
            &mut profile,
            &mut 0,
            &mut LUID::default(),
            &mut token,
            &mut QUOTA_LIMITS::default(),
            &mut 0,
        );
        let _ = LsaDeregisterLogonProcess(lsa);
        if status.0 != 0 {
            return Err(Error::Unavailable);
        }
        if !profile.is_null() {
            let _ = LsaFreeReturnBuffer(profile);
        }
        Ok(Owned::new(token))
    }
}

// Windows can offer a different account even with ENUMERATE_CURRENT_USER.
// TokenUser places a SID after the header, with a pointer into the same buffer.
fn same_user(process: HANDLE, signed_in: HANDLE) -> Result<(), Error> {
    #[repr(C)]
    struct User {
        header: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut users = [process, signed_in].map(|_| User {
        header: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    });
    // SAFETY: Both buffers are aligned and remain in place through EqualSid.
    unsafe {
        for (token, user) in [process, signed_in].into_iter().zip(&mut users) {
            GetTokenInformation(
                token,
                TokenUser,
                Some(ptr::from_mut(user).cast()),
                size_of::<User>() as u32,
                &mut 0,
            )
            .map_err(|_| Error::Unavailable)?;
        }
        EqualSid(users[0].header.User.Sid, users[1].header.User.Sid).map_err(|_| Error::Unavailable)
    }
}
