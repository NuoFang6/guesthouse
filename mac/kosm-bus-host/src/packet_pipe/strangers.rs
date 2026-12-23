// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! For tests: a thread of theirs as somebody whom a pipe should keep out.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{
    CREATE_RESTRICTED_TOKEN_FLAGS, CreateRestrictedToken, DuplicateTokenEx, FreeSid, GetLengthSid,
    GetTokenInformation, PSID, RevertToSelf, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL, TOKEN_USER,
    TokenImpersonation, TokenIntegrityLevel, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};
use windows::core::{BOOL, HSTRING, PWSTR, w};

// In the SDK's securitybaseapi.h, and not in `windows`.
#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateAppContainerToken(
        token: HANDLE,
        capabilities: *const SECURITY_CAPABILITIES,
        contained: *mut HANDLE,
    ) -> BOOL;
}

/// `SE_GROUP_INTEGRITY` of Windows' headers.
const INTEGRITY: u32 = 0x20;

pub struct Stranger {
    token: OwnedHandle,
    /// Its container's SID, if it is in one.
    pub container: String,
}

fn own_token() -> OwnedHandle {
    let mut token = HANDLE::default();
    // SAFETY: there is a place for the handle, which is owned at once.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &raw mut token).unwrap();
        OwnedHandle::from_raw_handle(token.0)
    }
}

/// One that a thread can take on.
fn for_a_thread(token: &OwnedHandle) -> OwnedHandle {
    let (token, mut copy) = (HANDLE(token.as_raw_handle()), HANDLE::default());
    // SAFETY: the token is open, and there is a place for the copy, which is owned at once.
    unsafe {
        DuplicateTokenEx(
            token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenImpersonation,
            &raw mut copy,
        )
        .unwrap();
        OwnedHandle::from_raw_handle(copy.0)
    }
}

impl Stranger {
    /// The user's own, with as little trust as a browser gives the part of it that reads web pages.
    pub fn less_trusted() -> Self {
        let token = for_a_thread(&own_token());
        let mut low = PSID::default();
        // SAFETY: the SID's text is a true one, and the SID is freed after its only use.
        unsafe {
            ConvertStringSidToSidW(w!("S-1-16-4096"), &raw mut low).unwrap();
            let label =
                TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: low, Attributes: INTEGRITY } };
            let size = size_of_val(&label) as u32 + GetLengthSid(low);
            let token = HANDLE(token.as_raw_handle());
            SetTokenInformation(token, TokenIntegrityLevel, (&raw const label).cast(), size).unwrap();
            LocalFree(Some(HLOCAL(low.0)));
        }
        Self { token, container: String::new() }
    }

    /// The user's own, in the container of this name.
    pub fn contained(name: &str) -> Self {
        let (mut contained, mut text) = (HANDLE::default(), PWSTR::null());
        // SAFETY: the container's SID outlives the calls that take it, and is freed as Windows says. The new
        // handle is owned at once, and the text is copied before it is freed.
        unsafe {
            let sid = DeriveAppContainerSidFromAppContainerName(&HSTRING::from(name)).unwrap();
            let capabilities = SECURITY_CAPABILITIES { AppContainerSid: sid, ..Default::default() };
            let own = own_token();
            let own = HANDLE(own.as_raw_handle());
            CreateAppContainerToken(own, &raw const capabilities, &raw mut contained).ok().unwrap();
            ConvertSidToStringSidW(sid, &raw mut text).unwrap();
            let container = text.to_string().unwrap();
            LocalFree(Some(HLOCAL(text.0.cast())));
            FreeSid(sid);
            Self { token: for_a_thread(&OwnedHandle::from_raw_handle(contained.0)), container }
        }
    }

    /// Another user, as far as access lists go: this one only counts where something is denied to them.
    pub fn somebody_else() -> Self {
        let own = own_token();
        let (own, mut other) = (HANDLE(own.as_raw_handle()), HANDLE::default());
        let (mut user, mut size) = ([0_u64; 16], 0);
        // SAFETY: the buffer is as long as said, and holds the user's SID as long as it is used. The new
        // handle is owned at once.
        unsafe {
            let buffer = user.as_mut_ptr();
            GetTokenInformation(
                own,
                TokenUser,
                Some(buffer.cast()),
                size_of_val(&user) as u32,
                &raw mut size,
            )
            .unwrap();
            let user = SID_AND_ATTRIBUTES { Sid: (*buffer.cast::<TOKEN_USER>()).User.Sid, Attributes: 0 };
            let flags = CREATE_RESTRICTED_TOKEN_FLAGS(0);
            CreateRestrictedToken(own, flags, Some(&[user]), None, None, &raw mut other).unwrap();
            let other = OwnedHandle::from_raw_handle(other.0);
            Self { token: for_a_thread(&other), container: String::new() }
        }
    }

    /// Does this as that one.
    pub fn does<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                // SAFETY: the thread took on a token below.
                unsafe { RevertToSelf().unwrap() };
            }
        }
        // SAFETY: the token is open and one for threads.
        unsafe { SetThreadToken(None, Some(HANDLE(self.token.as_raw_handle()))).unwrap() };
        let _back = Back;
        work()
    }
}
